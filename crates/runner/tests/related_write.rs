//! `mintswarm-runner tool related write`, run in process against the scripted responder in a
//! temporary checkout with a committed config: each link is written once and a second run only
//! reads, a parented existing child is never made a sub-issue, a source tracker's rows send
//! nothing to it, a plan's depends_on rows become blocked-by links on the plan's issue with their
//! `link_changed` facts, and the refusals exit 2 with nothing sent.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::{LinkKind, LinkOp, ProvenanceKind, ProvenanceSource};
use mintswarm_domain::tracker::IssueType;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_rules::exit;
use mintswarm_runner::journal;
use mintswarm_runner::tool::related;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_r3lat1onWr1teT0ken";
/// The setup file the config at `--config-commit` is read through, at that commit.
const SETUP_PATH: &str = ".mintswarm/dogfood/project-setup.yaml";
/// The setup file `--project-setup` names, whose trackers give the source trackers.
const TOOL_SETUP_PATH: &str = "tool-setup.yaml";

/// The setup file: `acme/widgets` on `master`, with both locations at `.mintswarm`.
const SETUP: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: master }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: master, path: .mintswarm }
  settings: { repo: acme/widgets, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// The tracker line of [`SETUP`] a source tracker on `upstream/widgets` is added after.
const HOME_TRACKER: &str = "  - { tracker_key: acme--widgets, repo: acme/widgets }\n";

const CONFIG: &str = "tracker:
  kinds:
    implementation: { issue_type: Task }
    plan: { issue_type: Plan }
    design: { issue_type: Design }
  components:
    source: labels
    label: \"component:{name}\"
components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// What one run gave.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A checkout with the config committed at `base`, a journal directory and the API.
struct Setup {
    _dir: TempDir,
    repo: PathBuf,
    journal: PathBuf,
    base: String,
    api: String,
}

impl Setup {
    fn new(api: &str) -> Setup {
        Setup::with_setup(api, SETUP)
    }

    /// A checkout whose `--project-setup` file is `setup`; the config is read through
    /// [`SETUP`], as a config at the definitions location needs one tracker.
    fn with_setup(api: &str, setup: &str) -> Setup {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".mintswarm/dogfood")).unwrap();
        std::fs::write(repo.join(".mintswarm/config.yaml"), CONFIG).unwrap();
        std::fs::write(repo.join(SETUP_PATH), SETUP).unwrap();
        std::fs::write(repo.join(TOOL_SETUP_PATH), setup).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["-c", "init.defaultBranch=master", "init", "-q"]);
        git(&["add", ".mintswarm/config.yaml", SETUP_PATH]);
        git(&["commit", "-q", "-m", "config"]);
        let base = git(&["rev-parse", "HEAD"]);
        Setup {
            journal: dir.path().join("journal"),
            _dir: dir,
            repo,
            base,
            api: api.to_owned(),
        }
    }

    fn artefact(&self, text: &str) {
        std::fs::write(self.repo.join("artefact.md"), text).unwrap();
    }

    /// The write's full arguments for issue 7.
    fn args(&self) -> Vec<String> {
        [
            "write",
            "--artefact",
            "artefact.md",
            "--repo",
            "acme/widgets",
            "--issue",
            "7",
            "--project-setup",
            TOOL_SETUP_PATH,
            "--config-commit",
            &self.base,
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// Runs `tool related` with `argv`, with `token` in `MSW_TOKEN`, on a blocking thread so the
    /// tool's runtime does not nest in the test's.
    async fn run_as(&self, argv: Vec<String>, token: Option<&'static str>) -> Ran {
        let argv: Vec<OsString> = argv.into_iter().map(OsString::from).collect();
        let (journal, repo, api) = (self.journal.clone(), self.repo.clone(), self.api.clone());
        tokio::task::spawn_blocking(move || {
            let env = move |name: &str| match name {
                "MSW_TOKEN" => token.map(OsString::from),
                "MINTSWARM_JOURNAL" => Some(journal.clone().into_os_string()),
                _ => None,
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let outcome = related::run(&argv, Some(&repo), &repo, &env, &api, &mut out, &mut err);
            Ran {
                code: exit::code(&outcome),
                stdout: String::from_utf8(out).unwrap(),
                stderr: String::from_utf8(err).unwrap(),
            }
        })
        .await
        .unwrap()
    }

    async fn run(&self) -> Ran {
        self.run_as(self.args(), Some(TOKEN)).await
    }

    /// The facts in the journal, in line order; none when it was never written.
    fn facts(&self) -> Vec<Fact> {
        if !self.journal.exists() {
            return Vec::new();
        }
        journal::read(&self.journal)
            .unwrap()
            .flat_map(|day| day.unwrap().facts)
            .collect()
    }
}

/// A plan whose related list is the YAML flow sequence `related`.
fn plan(related: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: plan\nreason: ''\nquestions: []\nfootprint:\n  \
         files: [a.rs]\n  new_files: []\n  estimated_lines: 10\n  production_lines: 5\n  \
         new_dependencies: []\n  external_steps: []\n  gate_changes: []\n  \
         overridden_assumptions: []\nsize: {{ value: S, reasons: [One file.] }}\n\
         related: {related}\nglossary: {{terms: [], remove: []}}\n---\n\
         # Plan: widgets\n\nBody.\n"
    )
}

/// A related row of `relation` on `item`.
fn row(item: &str, relation: &str) -> String {
    format!("{{ item: \"{item}\", relation: {relation}, evidence: \"One needs the other.\" }}")
}

/// A decomposition whose two children are the existing issues `first` and `second`.
fn decomposition(first: u32, second: u32) -> String {
    format!(
        "---\nstatus: complete\nartefact: decomposition\nreason: ''\nquestions: []\nchildren:\n  \
         - key: a\n    kind: implementation\n    title: \"A\"\n    components: [runner]\n    \
         depends_on: []\n    existing: {first}\n  \
         - key: b\n    kind: implementation\n    title: \"B\"\n    components: [runner]\n    \
         depends_on: []\n    existing: {second}\nrelated: []\n---\n# Decomposition: widgets\n\n\
         Body.\n"
    )
}

/// GitHub's reply to a GET of issue `number` of type `type_name`.
fn issue(number: u64, type_name: &str) -> String {
    json!({
        "id": id(number),
        "number": number,
        "type": { "name": type_name },
        "labels": [{ "name": "component:runner" }],
        "created_at": "2026-11-26T12:00:00Z",
    })
    .to_string()
}

/// The database id of issue `number` in the fake tracker.
fn id(number: u64) -> u64 {
    9_000_000 + number
}

/// A blocked-by list naming `numbers` of `acme/widgets`.
fn blockers(numbers: &[u64]) -> String {
    Value::Array(
        numbers
            .iter()
            .map(|&number| {
                json!({
                    "id": id(number),
                    "number": number,
                    "state": "open",
                    "repository_url": "https://api.github.com/repos/acme/widgets",
                })
            })
            .collect(),
    )
    .to_string()
}

fn blocked_by_list(number: u64) -> String {
    format!("/repos/acme/widgets/issues/{number}/dependencies/blocked_by?per_page=100&page=1")
}

fn calls(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

/// Each `link_changed` fact as `(item, kind, link kind, target)`, after checking it is an
/// added, live link from the tool.
fn links(facts: &[Fact]) -> Vec<(String, IssueType, LinkKind, String)> {
    facts
        .iter()
        .map(|fact| {
            let Fact::LinkChanged(changed) = fact else {
                panic!("{fact:?}");
            };
            let attributes = &changed.attributes;
            assert_eq!(attributes.op, LinkOp::Added);
            assert_eq!(attributes.provenance.kind, ProvenanceKind::Live);
            assert_eq!(attributes.provenance.source, ProvenanceSource::Tool);
            assert_eq!(changed.item.components(), ["runner"]);
            (
                changed.item.key().to_string(),
                changed.item.kind(),
                attributes.linked.kind,
                attributes.target.to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_link_is_written_once_and_a_second_run_only_reads() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    setup.artefact(&plan(&format!(
        "[{}, {}, {}]",
        row("#12", "depends_on"),
        row("acme/widgets#13", "depends_on"),
        row("#14", "blocks"),
    )));
    // The reads: #7's and #14's blockers, then each issue a missing link names.
    responder.reply(200, "[]");
    responder.reply(200, "[]");
    responder.reply(200, issue(7, "Plan"));
    responder.reply(200, issue(12, "Task"));
    responder.reply(200, issue(13, "Task"));
    responder.reply(200, issue(14, "Task"));
    for _ in 0..3 {
        responder.reply(201, issue(7, "Plan"));
    }
    let first = setup.run().await;
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(
        first.stdout,
        "#7 blocked by #12: added\n#7 blocked by #13: added\n#14 blocked by #7: added\n\
         related: 3 added, 0 present, 0 skipped\n"
    );
    let requests = responder.requests();
    assert_eq!(
        calls(&requests),
        [
            format!("GET {}", blocked_by_list(7)),
            format!("GET {}", blocked_by_list(14)),
            "GET /repos/acme/widgets/issues/7".to_owned(),
            "GET /repos/acme/widgets/issues/12".to_owned(),
            "GET /repos/acme/widgets/issues/13".to_owned(),
            "GET /repos/acme/widgets/issues/14".to_owned(),
            "POST /repos/acme/widgets/issues/7/dependencies/blocked_by".to_owned(),
            "POST /repos/acme/widgets/issues/7/dependencies/blocked_by".to_owned(),
            "POST /repos/acme/widgets/issues/14/dependencies/blocked_by".to_owned(),
        ]
    );
    assert_eq!(body(&requests[6]), json!({ "issue_id": id(12) }));
    assert_eq!(body(&requests[7]), json!({ "issue_id": id(13) }));
    assert_eq!(body(&requests[8]), json!({ "issue_id": id(7) }));
    assert_eq!(
        links(&setup.facts()),
        [
            (
                "github.com/acme/widgets#7".to_owned(),
                IssueType::Plan,
                LinkKind::BlockedBy,
                "github.com/acme/widgets#12".to_owned()
            ),
            (
                "github.com/acme/widgets#7".to_owned(),
                IssueType::Plan,
                LinkKind::BlockedBy,
                "github.com/acme/widgets#13".to_owned()
            ),
            (
                "github.com/acme/widgets#14".to_owned(),
                IssueType::Implementation,
                LinkKind::BlockedBy,
                "github.com/acme/widgets#7".to_owned()
            ),
        ]
    );

    // The second run reads the links the first wrote and sends nothing else.
    responder.reply(200, blockers(&[12, 13]));
    responder.reply(200, blockers(&[7]));
    let second = setup.run().await;
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(
        second.stdout,
        "#7 blocked by #12: present\n#7 blocked by #13: present\n#14 blocked by #7: present\n\
         related: 0 added, 3 present, 0 skipped\n"
    );
    assert_eq!(
        calls(&responder.requests()[9..]),
        [
            format!("GET {}", blocked_by_list(7)),
            format!("GET {}", blocked_by_list(14)),
        ]
    );
    assert_eq!(setup.facts().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_parentless_existing_child_becomes_a_sub_issue() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    setup.artefact(&decomposition(60, 61));
    responder.reply(404, r#"{"message":"Not Found"}"#);
    responder.reply(200, json!({ "id": id(70), "number": 70 }).to_string());
    responder.reply(200, issue(7, "Plan"));
    responder.reply(200, issue(60, "Task"));
    responder.reply(201, issue(7, "Plan"));
    let ran = setup.run().await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "#61 sub-issue of #7: skipped, has parent #70\n#60 sub-issue of #7: added\n\
         related: 1 added, 0 present, 1 skipped\n"
    );
    let requests = responder.requests();
    assert_eq!(
        calls(&requests),
        [
            "GET /repos/acme/widgets/issues/60/parent",
            "GET /repos/acme/widgets/issues/61/parent",
            "GET /repos/acme/widgets/issues/7",
            "GET /repos/acme/widgets/issues/60",
            "POST /repos/acme/widgets/issues/7/sub_issues",
        ]
    );
    let sent = body(&requests[4]);
    assert_eq!(sent, json!({ "sub_issue_id": id(60) }));
    assert!(sent.get("replace_parent").is_none(), "{sent}");
    assert_eq!(
        links(&setup.facts()),
        [(
            "github.com/acme/widgets#7".to_owned(),
            IssueType::Plan,
            LinkKind::SubIssue,
            "github.com/acme/widgets#60".to_owned()
        )]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_on_a_source_tracker_send_nothing_to_it() {
    let responder = Responder::start().await;
    let setup = Setup::with_setup(
        &responder.base,
        &SETUP.replace(
            HOME_TRACKER,
            &format!(
                "{HOME_TRACKER}  - {{ tracker_key: upstream, repo: upstream/widgets, role: source, \
                 target: acme--widgets }}\n"
            ),
        ),
    );
    setup.artefact(&plan(&format!(
        "[{}, {}, {}]",
        row("upstream/widgets#5", "depends_on"),
        row("Upstream/Widgets#6", "blocks"),
        row("#12", "depends_on"),
    )));
    responder.reply(200, blockers(&[12]));
    let ran = setup.run().await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "depends_on upstream/widgets#5: skipped, on a source tracker\n\
         blocks Upstream/Widgets#6: skipped, on a source tracker\n\
         #7 blocked by #12: present\n\
         related: 0 added, 1 present, 2 skipped\n"
    );
    let requests = responder.requests();
    assert_eq!(calls(&requests), [format!("GET {}", blocked_by_list(7))]);
    assert!(
        requests
            .iter()
            .all(|request| !request.path.to_ascii_lowercase().contains("upstream")),
        "{:?}",
        calls(&requests)
    );
    assert!(setup.facts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_refusals_exit_2_with_nothing_sent() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    setup.artefact(&plan(&format!("[{}]", row("#12", "depends_on"))));
    let without = |flag: &str| -> Vec<String> {
        let args = setup.args();
        let at = args.iter().position(|arg| arg == flag).unwrap();
        args.iter()
            .enumerate()
            .filter(|(i, _)| *i != at && *i != at + 1)
            .map(|(_, arg)| arg.clone())
            .collect()
    };
    let replaced = |flag: &str, value: &str| -> Vec<String> {
        let mut args = setup.args();
        let at = args.iter().position(|arg| arg == flag).unwrap();
        args[at + 1] = value.to_owned();
        args
    };
    let cases: Vec<(&str, Vec<String>, Option<&'static str>)> = vec![
        ("no --repo", without("--repo"), Some(TOKEN)),
        (
            "no --config-commit",
            without("--config-commit"),
            Some(TOKEN),
        ),
        ("a bad repo", replaced("--repo", "widgets"), Some(TOKEN)),
        ("a bad issue", replaced("--issue", "seven"), Some(TOKEN)),
        (
            "no artefact",
            replaced("--artefact", "absent.md"),
            Some(TOKEN),
        ),
        (
            "no setup",
            replaced("--project-setup", "absent.yaml"),
            Some(TOKEN),
        ),
        (
            "a short commit",
            replaced("--config-commit", "abc"),
            Some(TOKEN),
        ),
        ("no token", setup.args(), None),
    ];
    for (case, args, token) in cases {
        let ran = setup.run_as(args, token).await;
        assert_eq!(ran.code, 2, "{case}: {ran:?}");
        assert!(ran.stdout.is_empty(), "{case}: {ran:?}");
        assert!(ran.stderr.starts_with("related: "), "{case}: {ran:?}");
        assert_eq!(ran.stderr.lines().count(), 1, "{case}: {ran:?}");
    }
    // An assessment carries no related list.
    setup.artefact("---\nstatus: failed\nartefact: assessment\nreason: an input is missing\n---\n");
    let ran = setup.run().await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.contains("carries no related list"), "{ran:?}");
    assert!(responder.requests().is_empty());
    assert!(setup.facts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_read_writes_nothing() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    setup.artefact(&plan(&format!(
        "[{}, {}]",
        row("#12", "depends_on"),
        row("#14", "blocks")
    )));
    responder.reply(200, "[]");
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let ran = setup.run().await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(
        ran.stderr
            .starts_with("related: cannot read #14's blockers"),
        "{ran:?}"
    );
    assert!(ran.stdout.is_empty(), "{ran:?}");
    assert!(
        responder
            .requests()
            .iter()
            .all(|request| request.method == "GET")
    );
    assert!(setup.facts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_write_keeps_the_writes_before_it() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    setup.artefact(&plan(&format!(
        "[{}, {}]",
        row("#12", "depends_on"),
        row("#13", "depends_on")
    )));
    responder.reply(200, "[]");
    responder.reply(200, issue(7, "Plan"));
    responder.reply(200, issue(12, "Task"));
    responder.reply(200, issue(13, "Task"));
    responder.reply(201, issue(7, "Plan"));
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let ran = setup.run().await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert_eq!(ran.stdout, "#7 blocked by #12: added\n");
    assert!(
        ran.stderr.starts_with("related: #7 blocked by #13: "),
        "{ran:?}"
    );
    assert_eq!(links(&setup.facts()).len(), 1);
}
