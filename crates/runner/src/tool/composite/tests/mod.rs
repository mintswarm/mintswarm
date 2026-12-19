//! The fixture the composites' tests share: a job checkout, a bare `file://` remote standing for
//! GitHub, a bee config and `HOME` of their own, gate slots and kept rounds in directories of
//! their own, and the scripted responder's helpers. A composite runs in-process through its
//! `run_with` on a blocking thread of a multi-thread test runtime, so its own runtime does not
//! nest in the test's. The facts the tools record go to a temporary `MINTSWARM_JOURNAL`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use mintswarm_github::test_fixtures::responder::Request;
use mintswarm_rules::exit::Outcome;
use serde_json::{Value, json};
use tempfile::TempDir;

use mintswarm_config::{CONFIG_FILE, SETUP_FILE};

use super::{Settings, is_saved_document, read_status};
use crate::exec::git::tests::{SETUP_LOCATION, fixture_command, setup_yaml};
use crate::tool::run_gates::Env;

/// The bee's slug and bot user id in the fixtures.
pub(crate) const SLUG: &str = "msw-bee";
pub(crate) const BOT_ID: u64 = 4242;
/// The token in the fixtures' environment.
pub(crate) const TOKEN: &str = "ghs_sh1pFixtureT0ken";
/// The job branch.
pub(crate) const BRANCH: &str = "mintswarm/1-job";
/// The PR's title.
pub(crate) const TITLE: &str = "feat(runner): the job";
/// The saved handoff of the fixture job: its frontmatter with an empty `verification` list.
pub(crate) const HANDOFF: &str = "---\nstatus: complete\nartefact: handoff\nreason: \"\"\n\
                                  verification: []\n---\n# Handoff: the job\n\nDone.\n";

/// A saved review document, which neither ship nor address saves.
pub(crate) const REVIEW: &str = "---\nstatus: complete\nartefact: review\nreason: \"\"\n\
                                 findings: []\n---\n# Review round 1: the job\n";

/// A Claude Code transcript of one assistant message whose text is `document` as the stage
/// returns it, in a `markdown` fence of four backticks.
pub(crate) fn transcript(document: &str) -> String {
    let reply = format!("````markdown\n{document}````\n");
    format!(
        "{{\"type\": \"assistant\", \"message\": {{\"id\": \"msg_1\", \"role\": \"assistant\", \
         \"content\": [{{\"type\": \"text\", \"text\": {}}}]}}}}\n",
        serde_json::to_string(&reply).expect("a string serialises")
    )
}

/// The fixed clock, 2026-12-02 in UTC.
pub(crate) const NOW: u64 = 1_796_220_000;

/// Someone who writes commits.
#[derive(Clone, Copy)]
pub(crate) struct Who {
    pub name: &'static str,
    pub email: &'static str,
}

pub(crate) const ADA: Who = Who {
    name: "Ada Lovelace",
    email: "ada@example.com",
};
pub(crate) const BOT: Who = Who {
    name: "msw-bee[bot]",
    email: "4242+msw-bee[bot]@users.noreply.github.com",
};

/// A config valid for `load_repo_config`, whose one gate runs `gate`, with the state written as a
/// label and the issue status left alone, so the label write is the last request.
pub(crate) fn config(gate: &str) -> String {
    format!(
        "components:
  runner:
    paths: [\"src/**\"]
tracker:
  kinds:
    implementation: {{ issue_type: Task }}
  components:
    source: labels
    label: \"component:{{name}}\"
  state:
    source: labels
    field: msw-state
    label: \"msw-state:{{option}}\"
    status: off
    options:
      - {{ name: none }}
      - {{ name: queued }}
      - {{ name: blocked }}
      - {{ name: planning }}
      - {{ name: awaiting approval }}
      - {{ name: plan approved }}
      - {{ name: implementing }}
      - {{ name: in review }}
      - {{ name: awaiting merge }}
      - {{ name: escalated }}
      - {{ name: done }}
  plan_verdict:
    source: field
    field: msw-plan
    label: \"msw-plan:{{option}}\"
  short_title:
    source: labels
    field: msw-short-title
    label: \"msw-short-title:{{option}}\"
pipeline:
  plan:
    approval:
      mode: human
      limits: {{ files: 10, lines: 500, new_files: 3 }}
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    mode: human
    footprint: {{ lines_factor: 1.5 }}
  gates:
    run:
      - name: check
        command: \"{gate}\"
"
    )
}

/// The fixture's setup file for `acme/widgets` on `master`, with a key on its repository entry
/// that this reader refuses, as a job that adds a setup key leaves it.
pub(crate) fn refused_setup() -> String {
    let setup = setup_yaml("acme/widgets", "master");
    let refused = setup.replace(
        "work_branch: master }",
        "work_branch: master, no_such_key: 1 }",
    );
    assert_ne!(refused, setup);
    refused
}

/// What a run gave.
pub(crate) struct Ran {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    /// The names on the `step <name>: ` lines, in order.
    pub(crate) fn steps(&self) -> Vec<&str> {
        self.stdout
            .lines()
            .filter_map(|line| line.strip_prefix("step "))
            .filter_map(|line| line.split_once(':').map(|(name, _)| name))
            .collect()
    }
}

/// A job: a bare remote holding `master` with the config, the setup file and `status.txt`, a
/// checkout on [`BRANCH`] forked from it, its `origin/master` at the fork, with `src.txt` staged,
/// the job's files, and a bee config.
pub(crate) struct Job {
    pub dir: TempDir,
    pub env: HashMap<String, OsString>,
    /// The commit the job branch forked from.
    pub fork: String,
}

impl Job {
    /// A job whose one gate runs `gate`.
    pub(crate) fn new(gate: &str) -> Job {
        let dir = TempDir::new().expect("a temporary directory");
        let mut job = Job {
            dir,
            env: HashMap::new(),
            fork: String::new(),
        };
        run(
            job.dir.path(),
            &["init", "--quiet", "--bare", "remote.git"],
            ADA,
        );
        std::fs::create_dir_all(job.home()).expect("HOME");
        std::fs::create_dir_all(job.slots()).expect("the slot root");
        std::fs::write(
            job.bee_config(),
            format!(
                r#"{{"app_id": 1, "slug": "{SLUG}", "client_id": "Iv1.fixture", "keychain_service": "mintswarm-bee", "bot_user_id": {BOT_ID}}}"#
            ),
        )
        .expect("the bee config");
        for (name, value) in [
            ("MSW_TOKEN", OsString::from(TOKEN)),
            ("HOME", job.home().into()),
            ("MSW_APP_CONFIG", job.bee_config().into()),
            ("MSW_GATE_SLOTS", "1".into()),
            ("MSW_GATE_WAIT_SECS", "60".into()),
            ("MINTSWARM_JOURNAL", job.journal().into()),
        ] {
            job.env.insert(name.to_owned(), value);
        }
        run(
            job.dir.path(),
            &["init", "--quiet", "-b", "master", "work"],
            ADA,
        );
        let config_path = format!("{SETUP_LOCATION}/{CONFIG_FILE}");
        let setup = setup_yaml("acme/widgets", "master");
        job.fork = job.commit(
            &[
                (config_path.as_str(), Some(config(gate).as_str())),
                (SETUP_FILE, Some(setup.as_str())),
                ("status.txt", Some("bad\n")),
                ("README", Some("hello\n")),
            ],
            ADA,
        );
        let remote = job.remote_url();
        job.git(&["push", "--quiet", &remote, "HEAD:refs/heads/master"]);
        job.git(&["update-ref", "refs/remotes/origin/master", &job.fork]);
        job.git(&["checkout", "--quiet", "-b", BRANCH]);
        job.stage("src.txt", "work\n");
        for (path, text) in [
            (
                ".mintswarm/job/inputs/issue.md",
                "# feat(runner): the job\n",
            ),
            (
                ".mintswarm/job/inputs/artefacts/plan.md",
                "# Plan: the job\n",
            ),
            (".mintswarm/job/saved/handoff.md", HANDOFF),
            (".mintswarm/job/saved/body.md", "The body.\n"),
        ] {
            job.write(path, text);
        }
        job
    }

    pub(crate) fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    pub(crate) fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// The fact journal the tools write to.
    pub(crate) fn journal(&self) -> PathBuf {
        self.dir.path().join("journal")
    }

    /// The facts in the journal, in line order.
    pub(crate) fn facts(&self) -> Vec<mintswarm_domain::facts::Fact> {
        crate::journal::read(&self.journal())
            .expect("the journal reads")
            .flat_map(|day| day.expect("a day file").facts)
            .collect()
    }

    pub(crate) fn bee_config(&self) -> PathBuf {
        self.home().join("bee-app.json")
    }

    pub(crate) fn slots(&self) -> PathBuf {
        self.dir.path().join("slots")
    }

    pub(crate) fn rounds(&self) -> PathBuf {
        self.dir.path().join("rounds")
    }

    pub(crate) fn remote(&self) -> PathBuf {
        self.dir.path().join("remote.git")
    }

    pub(crate) fn remote_url(&self) -> String {
        format!("file://{}", self.remote().display())
    }

    /// `relative` in the checkout.
    pub(crate) fn path(&self, relative: &str) -> PathBuf {
        self.work().join(relative)
    }

    pub(crate) fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        std::fs::write(path, text).expect("the file");
    }

    pub(crate) fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative))
            .unwrap_or_else(|error| panic!("{relative}: {error}"))
    }

    /// Writes `relative` and stages it.
    pub(crate) fn stage(&self, relative: &str, text: &str) {
        self.write(relative, text);
        self.git(&["add", "--", relative]);
    }

    /// Fixture git in the checkout, as Ada; its standard output.
    pub(crate) fn git(&self, args: &[&str]) -> String {
        run(&self.work(), args, ADA)
    }

    /// Writes `files`, stages them and commits as `who`; the new commit's id.
    pub(crate) fn commit(&self, files: &[(&str, Option<&str>)], who: Who) -> String {
        for (path, text) in files {
            match text {
                Some(text) => self.stage(path, text),
                None => {
                    self.git(&["rm", "--quiet", "--", path]);
                }
            }
        }
        run(&self.work(), &["commit", "--quiet", "-m", "change"], who);
        self.head()
    }

    pub(crate) fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// The parent of `commit`.
    pub(crate) fn parent(&self, commit: &str) -> String {
        self.git(&["rev-parse", &format!("{commit}^")])
    }

    /// The number of commits on the job branch.
    pub(crate) fn count(&self) -> String {
        self.git(&["rev-list", "--count", "HEAD"])
    }

    /// Commits `files` on the remote's `master` from a clone of it, as Ada; the new commit.
    pub(crate) fn advance_master(&self, files: &[(&str, &str)]) -> String {
        let other = self.master_clone();
        for (path, text) in files {
            let file = other.join(path);
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("the parent");
            std::fs::write(&file, text).expect("the file");
            run(&other, &["add", "--", path], ADA);
        }
        run(&other, &["commit", "--quiet", "-m", "master moves"], ADA);
        run(&other, &["push", "--quiet", "origin", "HEAD:master"], ADA);
        run(&other, &["rev-parse", "HEAD"], ADA)
    }

    /// Removes `path` from the remote's `master` from a clone of it, as Ada; the new commit.
    pub(crate) fn remove_on_master(&self, path: &str) -> String {
        let other = self.master_clone();
        run(&other, &["rm", "--quiet", "--", path], ADA);
        run(&other, &["commit", "--quiet", "-m", "master drops"], ADA);
        run(&other, &["push", "--quiet", "origin", "HEAD:master"], ADA);
        run(&other, &["rev-parse", "HEAD"], ADA)
    }

    /// The clone of the remote's `master` that [`Job::advance_master`] commits from, made on
    /// first use.
    fn master_clone(&self) -> PathBuf {
        let other = self.dir.path().join("other");
        if !other.exists() {
            run(
                self.dir.path(),
                &[
                    "clone",
                    "--quiet",
                    "--branch",
                    "master",
                    &self.remote().display().to_string(),
                    "other",
                ],
                ADA,
            );
        }
        other
    }

    /// Where `branch` is on the remote, if anywhere.
    pub(crate) fn remote_at(&self, branch: &str) -> Option<String> {
        let output = fixture_command(Some(&self.remote()))
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .output()
            .expect("git runs");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// The command line with `--local-gates --rounds DIR`.
    pub(crate) fn local_gates(&self) -> Vec<String> {
        vec![
            "--local-gates".to_owned(),
            "--rounds".to_owned(),
            self.rounds().display().to_string(),
        ]
    }

    /// Runs a composite's `run_with` with `argv` in the checkout, against the API at `api`, with
    /// the test settings: the `file://` remote, the job's gate slots, no pruning, converter output
    /// dropped and the fixed clock.
    pub(crate) async fn run_tool<F>(&self, api: &str, run_with: F, argv: Vec<OsString>) -> Ran
    where
        F: FnOnce(
                &[OsString],
                &Path,
                Env<'_>,
                &Settings<'_>,
                &mut Vec<u8>,
                &mut Vec<u8>,
            ) -> Outcome
            + Send
            + 'static,
    {
        let env = self.env.clone();
        let cwd = self.work();
        let remote = self.remote_url();
        let slots = self.slots();
        let api = api.to_owned();
        tokio::task::spawn_blocking(move || {
            let lookup = |name: &str| env.get(name).cloned();
            let converter = Stdio::null;
            let clock = || UNIX_EPOCH + Duration::from_secs(NOW);
            let settings = Settings {
                api_base: &api,
                // a work directory without a runner.yaml: the default slot settings
                work_dir: &slots,
                slot_root: &slots,
                cargo_sweep: None,
                converter_output: &converter,
                remote_url: Some(&remote),
                clock: &clock,
            };
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let outcome = run_with(&argv, &cwd, &lookup, &settings, &mut stdout, &mut stderr);
            Ran {
                code: mintswarm_rules::exit::code(&outcome),
                stdout: String::from_utf8(stdout).expect("UTF-8"),
                stderr: String::from_utf8(stderr).expect("UTF-8"),
            }
        })
        .await
        .expect("the run's thread")
    }
}

/// Fixture git in `dir` as `who`; its standard output, trimmed. It must succeed.
pub(crate) fn run(dir: &Path, args: &[&str], who: Who) -> String {
    let output = command(dir, who).args(args).output().expect("git runs");
    assert!(
        output.status.success(),
        "fixture git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8")
        .trim()
        .to_owned()
}

pub(crate) fn command(dir: &Path, who: Who) -> Command {
    let mut command = fixture_command(None);
    command
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", who.name)
        .env("GIT_AUTHOR_EMAIL", who.email)
        .env("GIT_COMMITTER_NAME", who.name)
        .env("GIT_COMMITTER_EMAIL", who.email);
    command
}

/// The issue's artefact list, holding the artefacts named in `names`, numbered from 1.
pub(crate) fn artefacts(names: &[&str]) -> String {
    let listed: Vec<Value> = names
        .iter()
        .zip(1u64..)
        .map(|(name, number)| {
            json!({
                "id": 154_963 + number,
                "number": number,
                "name": name,
                "body": "# An artefact",
                "html_url": format!("https://github.com/acme/widgets/issues/1/artifacts/{number}"),
            })
        })
        .collect();
    Value::from(listed).to_string()
}

/// The issue with these label names, a Task.
pub(crate) fn issue(labels: &[&str]) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({
        "number": 1,
        "node_id": "I_kwDOAcme1",
        "type": { "name": "Task" },
        "labels": labels,
        "status": null,
        "created_at": "2026-12-01T08:00:00Z",
    })
    .to_string()
}

pub(crate) fn methods_and_paths(requests: &[Request]) -> Vec<(String, String)> {
    requests
        .iter()
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect()
}

pub(crate) fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).expect("a JSON body")
}

/// Assert `ran` exited `code`, showing its output otherwise.
pub(crate) fn assert_exit(ran: &Ran, code: u8) {
    assert_eq!(
        ran.code, code,
        "stdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
}

/// Assert that a run stopped at `step` with exit `code`, as the driver's line for the record key
/// `key` says.
pub(crate) fn assert_stopped(ran: &Ran, key: &str, step: &str, code: u8) {
    assert_exit(ran, code);
    assert!(
        ran.stderr
            .contains(&format!("{key}: stopped at step {step} (exit {code})")),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_rename_record_s_original_path_is_not_an_entry() {
    let status = read_status(b"R  new.txt\0?? old name\0?? stray.txt\0 M edited\0");
    assert_eq!(status.staged, 1);
    assert_eq!(status.untracked, vec![b"stray.txt".to_vec()]);
    assert_eq!(status.unstaged, vec![b"edited".to_vec()]);
    let status = read_status(b"UU both\0?? .mintswarm/job/x\0?? a/__pycache__/b.pyc\0");
    assert_eq!(status.unmerged, vec![b"both".to_vec()]);
    assert!(status.untracked.is_empty());
}

#[test]
fn only_a_frontmatter_opening_is_a_saved_document() {
    for saved in [&b"---\nstatus: complete\n---\n# Handoff\n"[..], b"---\n"] {
        assert!(is_saved_document(saved), "{saved:?}");
    }
    for other in [
        &b"# Handoff\n"[..],
        b"#",
        b"{\"type\": \"assistant\"}\n",
        b"---\r\nstatus: complete\n",
        b"----\n",
        b"--- \n",
        b" # Handoff\n",
        b"",
    ] {
        assert!(!is_saved_document(other), "{other:?}");
    }
}
