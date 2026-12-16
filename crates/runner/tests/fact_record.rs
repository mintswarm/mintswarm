//! `mintswarm-runner tool fact request`, `decision`, `root` and `append --repo --issue --base`,
//! run in-process through `fact::dispatch` against a temporary journal directory and, for the
//! two that read the tracker, a scripted local GitHub and a temporary repository whose config is
//! committed at the base. Failures are checked by exit class and the stderr prefix, never by
//! wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::{
    ActorKind, DecisionKind, DecisionVerdict, DecisionWhere, ItemOutcome, LinkKind, WaitKind,
};
use mintswarm_domain::facts::ids::SpanKind;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_proto::otlp::Origin;
use mintswarm_rules::exit;
use mintswarm_runner::journal;
use mintswarm_runner::tool::fact;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_f4ctR3cordT0ken";
const PACKAGE: &str = "https://github.com/acme/widgets/issues/7#issuecomment-100";
const APPROVAL: &str = "https://github.com/acme/widgets/issues/7#issuecomment-200";

/// `secs` after 2026-11-26 at noon UTC, as GitHub writes a time.
fn at(secs: u64) -> String {
    mintswarm_domain::time::format_utc_seconds(20_783 * 86_400 + 12 * 3_600 + secs)
}

/// The same time in Unix nanoseconds.
fn nanos(secs: u64) -> u64 {
    (20_783 * 86_400 + 12 * 3_600 + secs) * 1_000_000_000
}

fn origin() -> Origin {
    Origin {
        service_name: "mintswarm-runner".into(),
        service_version: "0.0.0".into(),
        instance_id: "00000000-0000-4000-8000-000000000002".into(),
        host_name: "host.example".into(),
    }
}

/// What one run gave.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn lines(&self) -> Vec<&str> {
        self.stdout.lines().collect()
    }
}

/// A journal directory, a repository with a config committed at `base`, and the API.
struct Setup {
    journal: PathBuf,
    _dir: TempDir,
    repo: PathBuf,
    base: String,
    api: String,
}

/// The setup file the item config is read through: `acme/widgets` on `master`, with both
/// locations at `.mintswarm`.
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

impl Setup {
    fn new(api: &str) -> Setup {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".mintswarm")).unwrap();
        std::fs::write(repo.join(".mintswarm/config.yaml"), CONFIG).unwrap();
        std::fs::create_dir_all(repo.join(".mintswarm/dogfood")).unwrap();
        std::fs::write(repo.join(".mintswarm/dogfood/project-setup.yaml"), SETUP).unwrap();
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
        git(&[
            "add",
            ".mintswarm/config.yaml",
            ".mintswarm/dogfood/project-setup.yaml",
        ]);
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

    /// Runs `tool fact` with `argv` and `stdin`, the journal at `journal`, on a blocking thread so
    /// the tool's runtime does not nest in the test's.
    async fn run_with(&self, journal: &Path, argv: &[&str], stdin: &str) -> Ran {
        // the binary's --worktree: root and append --repo work on the checkout, the rest refuse it
        let checkout = argv.first() == Some(&"root")
            || (argv.first() == Some(&"append") && argv.contains(&"--repo"));
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (journal, repo, api, stdin) = (
            journal.to_owned(),
            self.repo.clone(),
            self.api.clone(),
            stdin.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            let env = |name: &str| (name == "MSW_TOKEN").then(|| OsString::from(TOKEN));
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let outcome = fact::dispatch(
                &argv,
                &mut stdin.as_bytes(),
                fact::Context {
                    end: fact::end::Context {
                        journal: Ok(journal),
                        home: None,
                        claude_config_dir: None,
                    },
                    worktree: checkout.then_some(repo),
                    env: &env,
                    api_base: &api,
                },
                &origin(),
                || UNIX_EPOCH + Duration::from_secs(20_783 * 86_400 + 13 * 3_600),
                &mut out,
                &mut err,
            );
            Ran {
                code: exit::code(&outcome),
                stdout: String::from_utf8(out).unwrap(),
                stderr: String::from_utf8(err).unwrap(),
            }
        })
        .await
        .unwrap()
    }

    async fn run(&self, argv: &[&str]) -> Ran {
        self.run_with(&self.journal.clone(), argv, "").await
    }

    /// Appends `fact` with plain `append`.
    async fn seed(&self, fact: &Value) {
        let ran = self.run(&["append", "--json", &fact.to_string()]).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
    }

    /// The facts in the journal, in line order.
    fn facts(&self) -> Vec<Fact> {
        journal::read(&self.journal)
            .unwrap()
            .flat_map(|day| day.unwrap().facts)
            .collect()
    }
}

fn item(kind: &str) -> Value {
    json!({
        "mintswarm.item.tracker": "github.com",
        "mintswarm.item.repository": "acme/widgets",
        "mintswarm.item.number": 7,
        "mintswarm.item.kind": kind,
        "mintswarm.item.components": ["runner"],
    })
}

fn started(run: &str, stage: &str, secs: u64) -> Value {
    json!({
        "kind": "stage_run_started",
        "item": item("plan"),
        "time": nanos(secs),
        "concerns": { "span": "stage_run", "local": [run] },
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "session",
            "mintswarm.stage": stage,
            "mintswarm.harness": "claude",
            "mintswarm.round": 1,
            "mintswarm.run.id": run,
            "mintswarm.trigger": "pipeline",
        },
    })
}

fn confidence(judge: &str, secs: u64) -> Value {
    json!({
        "kind": "confidence_scored",
        "item": item("plan"),
        "time": nanos(secs),
        "concerns": { "span": "stage_run", "local": ["agent-judge"] },
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "session",
            "mintswarm.judge": judge,
            "mintswarm.confidence.value": 0.82,
            "mintswarm.confidence.band": "likely-safe",
            "mintswarm.confidence.threshold": 0.75,
        },
    })
}

fn request_args(url: &str, secs: u64) -> Vec<String> {
    [
        "request",
        "--repo",
        "acme/widgets",
        "--issue",
        "7",
        "--kind",
        "plan_approval",
        "--stage",
        "plan",
        "--url",
        url,
        "--time",
        &at(secs),
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect()
}

fn decision_args(extra: &[&str], secs: u64) -> Vec<String> {
    let mut args: Vec<String> = [
        "decision",
        "--repo",
        "acme/widgets",
        "--issue",
        "7",
        "--kind",
        "plan_approval",
        "--stage",
        "plan",
        "--url",
        APPROVAL,
        "--time",
        &at(secs),
        "--actor-kind",
        "human",
        "--actor",
        "zmij",
        "--verdict",
        "approved",
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    args
}

fn strs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn request_writes_the_request_and_its_wait_on_the_started_run() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-design", "design", 0)).await;
    setup.seed(&started("agent-plan", "plan", 10)).await;
    let ran = setup.run(&strs(&request_args(PACKAGE, 60))).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    let [
        _,
        _,
        Fact::DecisionRequested(requested),
        Fact::WaitStarted(wait),
    ] = facts.as_slice()
    else {
        panic!("{facts:?}");
    };
    assert_eq!(requested.time, nanos(60));
    assert_eq!(requested.concerns.as_ref().unwrap().local, ["agent-plan"]);
    let decision = &requested.attributes.decision;
    assert_eq!(decision.kind, DecisionKind::PlanApproval);
    assert!(decision.required);
    assert_eq!(decision.place, DecisionWhere::Github);
    assert_eq!(decision.url.as_deref(), Some(PACKAGE));
    assert!(requested.attributes.provenance.gaps.is_none());
    let request_id = facts[2].fact_id().unwrap().to_string();
    let concerns = wait.concerns.as_ref().unwrap();
    assert_eq!(concerns.span, SpanKind::Wait);
    assert_eq!(concerns.local, ["human".to_owned(), request_id.clone()]);
    assert_eq!(wait.time, nanos(60));
    assert_eq!(wait.attributes.wait.kind, WaitKind::Human);
    assert_eq!(
        ran.lines(),
        [
            request_id.as_str(),
            facts[3].fact_id().unwrap().to_string().as_str()
        ]
    );

    // In the session no URL is needed.
    let ran = setup
        .run(&[
            "request",
            "--repo",
            "acme/widgets",
            "--issue",
            "7",
            "--kind",
            "question_round",
            "--stage",
            "plan",
            "--where",
            "session",
        ])
        .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let Some(Fact::DecisionRequested(asked)) = setup.facts().get(4).cloned() else {
        panic!("no second request");
    };
    assert_eq!(asked.attributes.decision.place, DecisionWhere::Session);
    assert_eq!(asked.attributes.decision.url, None);
    // ...but with --where github it is.
    let ran = setup
        .run(&[
            "request",
            "--repo",
            "acme/widgets",
            "--issue",
            "7",
            "--kind",
            "plan_approval",
            "--stage",
            "plan",
        ])
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact request: "), "{}", ran.stderr);
}

#[tokio::test(flavor = "multi_thread")]
async fn request_without_a_started_run_uses_the_placeholder_run() {
    let setup = Setup::new("http://127.0.0.1:9");
    // Nothing for the item: exit 1, nothing written.
    let ran = setup.run(&strs(&request_args(PACKAGE, 60))).await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("fact request: "), "{}", ran.stderr);
    assert!(setup.facts().is_empty());

    // A run of another stage only: the item comes from it, the run is the placeholder.
    setup.seed(&started("agent-design", "design", 0)).await;
    let ran = setup.run(&strs(&request_args(PACKAGE, 60))).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    let Fact::DecisionRequested(requested) = &facts[1] else {
        panic!("{facts:?}");
    };
    assert_eq!(
        requested.concerns.as_ref().unwrap().local,
        ["unrecorded-plan"]
    );
    assert_eq!(
        requested.attributes.provenance.gaps.as_deref(),
        Some(&["run_unrecorded".to_owned()][..])
    );
    assert!(matches!(facts[2], Fact::WaitStarted(_)));
}

#[tokio::test(flavor = "multi_thread")]
async fn decision_writes_the_decision_and_the_human_wait() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-plan", "plan", 0)).await;
    setup.seed(&confidence("landing", 5)).await;
    setup.seed(&confidence("plan", 10)).await;
    let ran = setup.run(&strs(&request_args(PACKAGE, 60))).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let args = decision_args(&["--request-url", PACKAGE], 600);
    let ran = setup.run(&strs(&args)).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    let plan_confidence = facts[2].fact_id().unwrap();
    let request_id = facts[3].fact_id().unwrap().to_string();
    let (Fact::DecisionTaken(taken), Fact::Wait(wait)) = (&facts[5], &facts[6]) else {
        panic!("{facts:?}");
    };
    assert_eq!(taken.time, nanos(600));
    assert_eq!(taken.concerns.as_ref().unwrap().local, ["agent-plan"]);
    assert_eq!(taken.attributes.decision.url.as_deref(), Some(APPROVAL));
    assert_eq!(taken.attributes.actor.kind, ActorKind::Human);
    assert_eq!(taken.attributes.actor.id.as_deref(), Some("zmij"));
    assert_eq!(taken.attributes.verdict, DecisionVerdict::Approved);
    assert_eq!(taken.attributes.confidence_fact, Some(plan_confidence));
    assert_eq!((wait.start, wait.end), (nanos(60), nanos(600)));
    assert_eq!(wait.concerns.local, ["human".to_owned(), request_id]);
    assert_eq!(wait.concerns.parent, None);
    assert_eq!(wait.attributes.wait.kind, WaitKind::Human);
    // The wait span is the one wait_started opened.
    assert_eq!(facts[6].span_id(), facts[4].span_id());
    let printed = [
        facts[5].fact_id().unwrap().to_string(),
        facts[6].span_id().to_string(),
    ];
    assert_eq!(ran.lines(), printed);

    // The same decision again prints the same ids.
    let again = setup.run(&strs(&args)).await;
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(again.stdout, ran.stdout);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_request_url_picks_the_named_request() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-plan", "plan", 0)).await;
    let later = "https://github.com/acme/widgets/issues/7#issuecomment-150";
    assert_eq!(setup.run(&strs(&request_args(PACKAGE, 60))).await.code, 0);
    assert_eq!(setup.run(&strs(&request_args(later, 120))).await.code, 0);
    let ran = setup
        .run(&strs(&decision_args(&["--request-url", PACKAGE], 600)))
        .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let Some(Fact::Wait(wait)) = setup.facts().last().cloned() else {
        panic!("no wait");
    };
    assert_eq!(wait.start, nanos(60));

    // Without the flag, the latest request of the kind.
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-plan", "plan", 0)).await;
    setup.run(&strs(&request_args(PACKAGE, 60))).await;
    setup.run(&strs(&request_args(later, 120))).await;
    setup.run(&strs(&decision_args(&[], 600))).await;
    let Some(Fact::Wait(wait)) = setup.facts().last().cloned() else {
        panic!("no wait");
    };
    assert_eq!(wait.start, nanos(120));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_decision_before_its_request_is_refused() {
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-plan", "plan", 0)).await;
    setup.run(&strs(&request_args(PACKAGE, 600))).await;
    let before = setup.facts().len();
    let ran = setup.run(&strs(&decision_args(&[], 60))).await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact decision: "), "{}", ran.stderr);
    assert_eq!(setup.facts().len(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn decisions_without_a_request_carry_their_gaps_and_no_wait() {
    // A started run of the stage, no request.
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-plan", "plan", 0)).await;
    let ran = setup.run(&strs(&decision_args(&[], 600))).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    assert_eq!(facts.len(), 2);
    let Fact::DecisionTaken(taken) = &facts[1] else {
        panic!("{facts:?}");
    };
    assert_eq!(taken.concerns.as_ref().unwrap().local, ["agent-plan"]);
    assert_eq!(
        taken.attributes.provenance.gaps.as_deref(),
        Some(&["request_unrecorded".to_owned()][..])
    );
    assert_eq!(taken.attributes.confidence_fact, None);
    assert_eq!(ran.lines().len(), 1);

    // No started run either: the placeholder run.
    let setup = Setup::new("http://127.0.0.1:9");
    setup.seed(&started("agent-design", "design", 0)).await;
    let ran = setup.run(&strs(&decision_args(&[], 600))).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    assert_eq!(facts.len(), 2);
    let Fact::DecisionTaken(taken) = &facts[1] else {
        panic!("{facts:?}");
    };
    assert_eq!(taken.concerns.as_ref().unwrap().local, ["unrecorded-plan"]);
    assert_eq!(
        taken.attributes.provenance.gaps.as_deref(),
        Some(&["request_unrecorded".to_owned(), "run_unrecorded".to_owned()][..])
    );
}

/// An issue of type `type_name` as GitHub answers it.
fn issue(type_name: &str) -> String {
    json!({
        "number": 7,
        "type": { "name": type_name },
        "labels": [{ "name": "component:runner" }, { "name": "mintswarm" }],
        "created_at": at(0),
    })
    .to_string()
}

fn root_args(setup: &Setup, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = [
        "root",
        "--repo",
        "acme/widgets",
        "--issue",
        "7",
        "--base",
        &setup.base,
        "--outcome",
        "merged",
        "--end",
        &at(3_600),
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    args
}

#[tokio::test(flavor = "multi_thread")]
async fn root_spans_the_issue_from_creation_to_landing() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue("Task"));
    responder.reply(200, json!({ "number": 3, "title": "parent" }).to_string());
    let ran = setup
        .run(&strs(&root_args(
            &setup,
            &["--landed-by", "42", "--require-kind", "implementation"],
        )))
        .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    let [Fact::ItemRoot(root)] = facts.as_slice() else {
        panic!("{facts:?}");
    };
    assert_eq!((root.start, root.end), (nanos(0), nanos(3_600)));
    assert_eq!(root.attributes.outcome, ItemOutcome::Merged);
    assert_eq!(root.attributes.landed_by, Some(42));
    assert_eq!(root.item.components(), ["runner"]);
    let [link] = root.links.as_slice() else {
        panic!("{:?}", root.links);
    };
    assert_eq!(link.linked.kind, LinkKind::Parent);
    assert_eq!(link.target.item.to_string(), "github.com/acme/widgets#3");
    assert_eq!(link.target.concerns, None);
    assert_eq!(ran.lines(), [facts[0].span_id().to_string().as_str()]);
    let paths: Vec<String> = responder
        .requests()
        .iter()
        .map(|r| r.path.clone())
        .collect();
    assert_eq!(
        paths,
        [
            "/repos/acme/widgets/issues/7",
            "/repos/acme/widgets/issues/7/parent"
        ]
    );

    // A top-level issue has no link.
    responder.reply(200, issue("Task"));
    responder.reply(404, r#"{"message": "Not Found"}"#);
    let ran = setup.run(&strs(&root_args(&setup, &[]))).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let Some(Fact::ItemRoot(root)) = setup.facts().last().cloned() else {
        panic!("no root");
    };
    assert!(root.links.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn root_of_another_kind_is_skipped() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue("Plan"));
    responder.reply(404, r#"{"message": "Not Found"}"#);
    let ran = setup
        .run(&strs(&root_args(
            &setup,
            &["--require-kind", "implementation"],
        )))
        .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "root: skipped (plan)\n");
    assert!(setup.facts().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn append_with_the_issue_fills_the_item() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    responder.reply(200, issue("Task"));
    let merged = json!({
        "kind": "pr_merged",
        "time": nanos(30),
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "tool",
            "mintswarm.pr.number": 42,
            "mintswarm.pr.authored_by": "factory",
        },
    });
    let base = setup.base.clone();
    let ran = setup
        .run(&[
            "append",
            "--repo",
            "acme/widgets",
            "--issue",
            "7",
            "--base",
            &base,
            "--json",
            &merged.to_string(),
        ])
        .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let facts = setup.facts();
    let [Fact::PrMerged(log)] = facts.as_slice() else {
        panic!("{facts:?}");
    };
    assert_eq!(log.item.key().to_string(), "github.com/acme/widgets#7");
    assert_eq!(log.attributes.pr.number, 42);

    // A fact that names its item is refused before any request.
    let mut named = merged.clone();
    named["item"] = item("implementation");
    let sent = responder.requests().len();
    let ran = setup
        .run(&[
            "append",
            "--repo",
            "acme/widgets",
            "--issue",
            "7",
            "--base",
            &base,
            "--json",
            &named.to_string(),
        ])
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(
        ran.stderr.starts_with("fact append: item"),
        "{}",
        ran.stderr
    );
    assert_eq!(responder.requests().len(), sent);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unwritable_journal_fails_every_subcommand() {
    let responder = Responder::start().await;
    let setup = Setup::new(&responder.base);
    setup.seed(&started("agent-plan", "plan", 0)).await;
    setup.run(&strs(&request_args(PACKAGE, 60))).await;
    // A regular file beside the journal stands for one that cannot be written.
    let file = setup.journal.with_file_name("journal-file");
    std::fs::write(&file, "").unwrap();
    for args in [request_args(PACKAGE, 60), decision_args(&[], 600)] {
        let ran = setup.run_with(&file, &strs(&args), "").await;
        assert_ne!(ran.code, 0, "{args:?}");
    }
    responder.reply(200, issue("Task"));
    responder.reply(404, r#"{"message": "Not Found"}"#);
    let ran = setup
        .run_with(&file, &strs(&root_args(&setup, &[])), "")
        .await;
    assert_ne!(ran.code, 0, "{ran:?}");
    assert!(ran.stderr.starts_with("fact root: "), "{}", ran.stderr);
}
