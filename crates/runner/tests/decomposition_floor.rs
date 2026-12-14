//! `tool decomposition-floor` run as the built binary in a sandbox repository, as
//! `decomposition-approval/selftest.py` runs `floor.py`: `noconfig` holds the project setup file
//! alone, which every later commit keeps; the tag
//! `base` holds a config whose components are agents, docs and web; HEAD's config adds `extra` and
//! drops `web`, and so does an uncommitted worktree config; the branch `badcomponents` has
//! `components` as a list.
//!
//! - the clean and the hit run: exit codes, stdout lines and the verdict file, read at the base;
//! - every unusable class: exit 2, no verdict even where a stale one was, one stderr line;
//! - `runs_no_yq_and_no_python`: with only `git` and stubs of `yq`, `python3` and `python` on
//!   `PATH`, the floor gives a verdict and no stub runs.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{env, fs};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const CONFIG: &str = ".mintswarm/config.yaml";
const VERDICT: &str = ".mintswarm/job/outputs/floor.json";

fn real_git() -> PathBuf {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is on PATH")
}

fn config_yaml(components: &[&str], comment: &str) -> String {
    let mut lines = Vec::new();
    if !comment.is_empty() {
        lines.push(format!("# {comment}"));
    }
    lines.push("version: 1".to_owned());
    lines.push("components:".to_owned());
    for name in components {
        lines.push(format!("  {name}:"));
        lines.push("    paths:".to_owned());
        lines.push(format!("      - \"{name}/**\""));
    }
    lines.push("gates:".to_owned());
    lines.push("  run: []".to_owned());
    format!("{}\n", lines.join("\n"))
}

/// The body section of the child `key`.
fn body(key: &str) -> String {
    format!(
        "### {key}\n\n#### Problem\n\nIt is needed.\n\n#### Suggested approach\n\n- Do it.\n\n\
         #### Non-goals\n\n- Nothing else.\n\n#### Acceptance criteria\n\n1. It is done.\n\n"
    )
}

fn decomposition(components: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: decomposition\nreason: \"\"\nchildren:\n  - key: a\n    \
         kind: implementation\n    title: \"A\"\n    components: [{components}]\n    depends_on: []\n  \
         - key: b\n    kind: plan\n    title: \"B\"\n    depends_on: [a]\n    external_waits: [859]\n\
         ---\n# Decomposition: An example\n\n## Children\n\n{}{}## Coverage\n\n\
         | Criterion | Covered by |\n| --- | --- |\n| 1. It works | `a` |\n| 2. It ships | `b` |\n",
        body("a"),
        body("b")
    )
}

const ISSUE: &str = "# An issue\n\n## Acceptance criteria\n\n1. It works.\n2. It ships.\n";

/// The project setup file for the sandbox's repository on `master`, with both locations at the
/// in-tree definitions directory. It is committed first, since the floor reads it at the base.
fn setup() -> String {
    let location = mintswarm_config::DEFINITIONS_DIR;
    format!(
        "project: widgets
repositories:
  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: master }}
trackers:
  - {{ tracker_key: acme--widgets, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: master, path: {location} }}
  settings: {{ repo: acme/widgets, ref: master, path: {location} }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: acme--widgets
"
    )
}

struct Sandbox {
    dir: TempDir,
    repo: PathBuf,
    tmp: PathBuf,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = TempDir::new().expect("a temporary directory");
        let repo = dir.path().join("repo");
        let tmp = dir.path().join("tmpdir");
        fs::create_dir_all(repo.join("cases")).expect("the repository");
        fs::create_dir(&tmp).expect("a TMPDIR");
        let sandbox = Sandbox { dir, repo, tmp };
        sandbox.git(&["init", "-q", "-b", "master"]);
        let setup_file = sandbox.repo.join(mintswarm_config::SETUP_FILE);
        fs::create_dir_all(setup_file.parent().expect("a parent")).expect("the setup directory");
        fs::write(&setup_file, setup()).expect("the setup file");
        sandbox.git(&["add", mintswarm_config::SETUP_FILE]);
        sandbox.git(&["commit", "-q", "-m", "noconfig"]);
        sandbox.git(&["tag", "noconfig"]);
        sandbox.commit_config(&config_yaml(&["agents", "docs", "web"], ""), "base");
        sandbox.git(&["tag", "base"]);
        sandbox.git(&["checkout", "-q", "-b", "badcomponents"]);
        sandbox.commit_config(
            "version: 1\ncomponents:\n  - agents\n  - docs\n",
            "components as a list",
        );
        sandbox.git(&["checkout", "-q", "master"]);
        sandbox.commit_config(&config_yaml(&["agents", "docs", "extra"], ""), "head");
        fs::write(
            sandbox.repo.join(CONFIG),
            config_yaml(&["agents", "docs", "extra"], "uncommitted"),
        )
        .expect("the worktree config");
        sandbox.write("decomposition.md", decomposition("agents, web").as_bytes());
        sandbox.write("extra.md", decomposition("extra").as_bytes());
        sandbox.write("issue.md", ISSUE.as_bytes());
        sandbox.write("not-utf8.md", b"# Decomposition\n\n\xff\xfe\n");
        sandbox
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new(real_git())
            .current_dir(&self.repo)
            .env_clear()
            .envs([
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_AUTHOR_NAME", "Ada"),
                ("GIT_AUTHOR_EMAIL", "ada@example.invalid"),
                ("GIT_COMMITTER_NAME", "Ada"),
                ("GIT_COMMITTER_EMAIL", "ada@example.invalid"),
            ])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim_end()
            .to_owned()
    }

    fn commit_config(&self, text: &str, message: &str) {
        let path = self.repo.join(CONFIG);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the config directory");
        fs::write(&path, text).expect("the config");
        self.git(&["add", CONFIG]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        fs::write(self.repo.join("cases").join(name), bytes).expect("a case");
    }

    fn verdict(&self) -> PathBuf {
        self.repo.join(VERDICT)
    }

    /// The tool on `args` with `PATH` as given, after a stale verdict is written.
    fn run_on(&self, args: &[&str], path: &std::ffi::OsStr) -> Output {
        let verdict = self.verdict();
        fs::create_dir_all(verdict.parent().expect("a parent")).expect("the outputs");
        if !verdict.is_dir() {
            fs::write(&verdict, "{\"stale\": true}\n").expect("a stale verdict");
        }
        Command::new(BIN)
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("TMPDIR", &self.tmp)
            .args(["tool", "decomposition-floor", "--worktree", "."])
            .args(args)
            .output()
            .expect("the tool runs")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_on(args, &env::var_os("PATH").unwrap_or_default())
    }

    fn record(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.verdict()).expect("a verdict"))
            .expect("the verdict is JSON")
    }
}

fn args<'a>(decomposition: &'a str, issue: &'a str, base: &'a str) -> Vec<&'a str> {
    vec![
        "--decomposition",
        decomposition,
        "--issue-document",
        issue,
        "--base",
        base,
    ]
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_clean_run_reads_the_config_at_the_base() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&args("cases/decomposition.md", "cases/issue.md", "base"));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "clean   children-block\nclean   unique-keys\nclean   child-component\n\
         clean   known-components\nclean   depends-on-siblings\nclean   no-cycles\n\
         clean   external-waits\nclean   child-sections\nclean   section-layout\n\
         clean   coverage\nclean   related-questions\nfloor: clean\n"
    );
    assert!(output.stderr.is_empty());
    let record = sandbox.record();
    assert_eq!(record["tool"], "mintswarm-decomposition-floor");
    assert_eq!(record["verdict"], "clean");
    assert_eq!(
        record["base"],
        json!({"ref": "base", "commit": sandbox.git(&["rev-parse", "base^{commit}"])})
    );
    assert_eq!(record["components"], json!(["agents", "docs", "web"]));
    assert_eq!(record["not_evaluated"], json!([]));
    let bytes = fs::read(sandbox.repo.join("cases/decomposition.md")).expect("the decomposition");
    assert_eq!(record["decomposition"]["path"], "cases/decomposition.md");
    assert_eq!(
        record["decomposition"]["sha256"],
        mintswarm_rules::binding::digest(&bytes)
    );
}

#[test]
fn a_hit_run_exits_1() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&args("cases/extra.md", "cases/issue.md", "base"));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let lines = stdout(&output);
    assert!(
        lines.contains(
            "hit     known-components: child 'a': component 'extra' is not in the base config\n"
        ),
        "{lines}"
    );
    assert!(lines.ends_with("floor: hit\n"), "{lines}");
    assert_eq!(sandbox.record()["verdict"], "hit");

    // HEAD's config knows `extra` and not `web`, so the verdicts turn round there.
    let output = sandbox.run(&args("cases/extra.md", "cases/issue.md", "HEAD"));
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert_eq!(
        sandbox.record()["components"],
        json!(["agents", "docs", "extra"])
    );
    let output = sandbox.run(&args("cases/decomposition.md", "cases/issue.md", "HEAD"));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("component 'web' is not in the base config"),
        "{}",
        stdout(&output)
    );
}

/// The base decomposition with `existing: <existing>` on child `b`.
fn with_existing(existing: &str) -> String {
    let base = decomposition("agents, web");
    let waits = "    external_waits: [859]\n";
    assert!(base.contains(waits), "child b has its waits");
    base.replacen(waits, &format!("{waits}    existing: {existing}\n"), 1)
}

#[test]
fn a_child_existing_issue_passes_and_a_bad_one_is_a_block_hit() {
    let sandbox = Sandbox::new();
    sandbox.write("existing.md", with_existing("1299").as_bytes());
    let output = sandbox.run(&args("cases/existing.md", "cases/issue.md", "base"));
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert!(
        stdout(&output).ends_with("floor: clean\n"),
        "{}",
        stdout(&output)
    );

    let refusal = format!(
        "hit     children-block: {}",
        mintswarm_rules::decomposition_floor::NOT_A_DECOMPOSITION
    );
    for (name, existing) in [("zero", "0"), ("negative", "-1"), ("string", "\"x\"")] {
        let file = format!("existing-{name}.md");
        sandbox.write(&file, with_existing(existing).as_bytes());
        let output = sandbox.run(&args(&format!("cases/{file}"), "cases/issue.md", "base"));
        assert_eq!(output.status.code(), Some(1), "{name}: {}", stderr(&output));
        let lines = stdout(&output);
        assert!(lines.contains(&refusal), "{name}: {lines}");
    }
}

#[test]
fn unusable_input_is_exit_2_with_one_line_and_no_verdict() {
    let sandbox = Sandbox::new();
    let noconfig = sandbox.git(&["rev-parse", "noconfig"]);
    let good = [
        "--decomposition",
        "cases/decomposition.md",
        "--issue-document",
        "cases/issue.md",
    ];
    let with = |more: &[&'static str]| -> Vec<String> {
        good.iter()
            .chain(more.iter())
            .map(|s| (*s).to_owned())
            .collect()
    };
    let cases: Vec<(&str, Vec<String>)> = vec![
        ("no arguments", Vec::new()),
        (
            "unknown argument",
            with(&["--base", "base", "--extra", "x"]),
        ),
        (
            "argument twice",
            with(&["--base", "base", "--base", "base"]),
        ),
        ("missing argument", with(&[])),
        ("missing value", with(&["--base"])),
        (
            "empty value",
            [
                "--decomposition",
                "",
                "--issue-document",
                "cases/issue.md",
                "--base",
                "base",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        (
            "value an argument name",
            [
                "--decomposition",
                "--base",
                "--issue-document",
                "cases/issue.md",
                "--base",
                "base",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        ("base starting with -", with(&["--base", "-HEAD"])),
        ("unresolvable base", with(&["--base", "no-such-ref"])),
        ("base without config", {
            let mut args = with(&["--base"]);
            args.push(noconfig.clone());
            args
        }),
        (
            "components not a mapping",
            with(&["--base", "badcomponents"]),
        ),
        (
            "missing decomposition",
            args("cases/none.md", "cases/issue.md", "base")
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ),
        (
            "issue document a directory",
            args("cases/decomposition.md", "cases", "base")
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ),
        (
            "decomposition not UTF-8",
            args("cases/not-utf8.md", "cases/issue.md", "base")
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ),
        (
            "issue document not UTF-8",
            args("cases/decomposition.md", "cases/not-utf8.md", "base")
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ),
    ];
    for (name, case) in cases {
        let argv: Vec<&str> = case.iter().map(String::as_str).collect();
        let output = sandbox.run(&argv);
        let err = stderr(&output);
        assert_eq!(output.status.code(), Some(2), "{name}: {err}");
        assert!(!sandbox.verdict().exists(), "{name}: a verdict is left");
        assert!(output.stdout.is_empty(), "{name}");
        assert_eq!(err.lines().count(), 1, "{name}: {err}");
        assert!(err.starts_with("decomposition-floor: "), "{name}: {err}");
    }
}

#[test]
fn a_stale_verdict_that_cannot_be_deleted_is_exit_2() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.verdict().join("inside")).expect("a directory in its place");
    let output = sandbox.run(&args("cases/decomposition.md", "cases/issue.md", "base"));
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stderr(&output),
        "decomposition-floor: cannot delete the stale verdict .mintswarm/job/outputs/floor.json\n"
    );
    assert!(output.stdout.is_empty());
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("an executable");
}

/// Stands in for the self-test's `unusable yq missing`: with only `git` and failing, logging
/// stubs of `yq`, `python3` and `python` on `PATH`, the floor gives a verdict and no stub runs.
#[test]
fn runs_no_yq_and_no_python() {
    let sandbox = Sandbox::new();
    let bin = sandbox.dir.path().join("bin");
    fs::create_dir(&bin).expect("a bin directory");
    std::os::unix::fs::symlink(real_git(), bin.join("git")).expect("a git link");
    let marker = sandbox.dir.path().join("ran");
    for stub in ["yq", "python3", "python"] {
        script(
            &bin.join(stub),
            &format!("echo {stub} >> '{}'\nexit 1", marker.display()),
        );
    }
    let output = sandbox.run_on(
        &args("cases/decomposition.md", "cases/issue.md", "base"),
        bin.as_os_str(),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.record()["verdict"], "clean");
    assert!(
        !marker.exists(),
        "a stub ran: {:?}",
        fs::read_to_string(&marker)
    );
}
