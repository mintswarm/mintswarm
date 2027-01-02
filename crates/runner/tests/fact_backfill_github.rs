//! `mintswarm-runner tool fact backfill --github`, run in-process through `fact::dispatch` against
//! a scripted local GitHub serving the recorded trail replies (the sub-issue, blocked-by and
//! removal timelines, the pull request window and the branch commits) and `json!` replies for the
//! existing reads, with a temporary journal, a temporary repository whose config is committed at
//! the base, the bee's and the keeper's App configs under a temporary home and a fixed clock.
//!
//! Every journal line is decoded with `proto::otlp`. Refusals are checked by exit class, never by
//! wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::catalogue::{
    ActorKind, DecisionKind, DecisionVerdict, DecisionWhere, Harness, InterventionKind,
    InvokeAgent, Judge, LinkKind, LinkOp, Model, Pr, PrAuthor, ProvenanceSource, Run, RunOutcome,
    Stage, StageResult, SteerKind, SteerVia, Tokens, Trigger,
};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanConcerns, SpanFact, kinds};
use mintswarm_domain::tracker::IssueType;
use mintswarm_github::test_fixtures::reads::{
    BLOCKED_BY_TIMELINE, BRANCH_COMMITS, LINK_REMOVED_TIMELINE, PULLS_WINDOW, SUB_ISSUE_TIMELINE,
};
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::decision_facts::{self, ACTOR_UNKNOWN, DecisionInput, provenance};
use mintswarm_rules::exit;
use mintswarm_rules::trail::{THRESHOLD_FROM_CONFIG, nanos};
use mintswarm_runner::tool::fact;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_tr41lB4ckf1llT0ken";
const ISSUES: &str = "https://github.com/acme/widgets/issues";
const BEE: &str = "widgets-bee[bot]";
const KEEPER: &str = "widgets-keeper[bot]";
const MAINTAINER: &str = "zmij";
/// The reverted pull request's merge commit.
const REVERTED: &str = "abc4b55c386ea47b9cd849cf73468b97c8e9af7c";
/// The reverting commit in the recorded branch commits.
const REVERTING: &str = "1d830ddd9a5f8b45b52b4585fd0521b415ddbca7";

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
  components:
    source: labels
    label: \"component:{name}\"
  ingest:
    trusted:
      labels: [mintswarm]
      authors: [zmij]
components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
      min_confidence: 92
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    min_confidence: 96
    footprint: { lines_factor: 1.5 }
";

/// Noon on 2027-01-02, the clock every run is at.
fn noon() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(nanos("2027-01-02T12:00:00Z").unwrap() / 1_000_000_000)
}

fn origin() -> Origin {
    Origin {
        service_name: "mintswarm-runner".into(),
        service_version: "0.0.0".into(),
        instance_id: "00000000-0000-4000-8000-000000000005".into(),
        host_name: "host.example".into(),
    }
}

fn user(login: &str) -> Value {
    let kind = if login.ends_with("[bot]") {
        "Bot"
    } else {
        "User"
    };
    json!({ "login": login, "type": kind })
}

/// Issue `number` as GitHub serves it, with `body`.
fn issue(number: u64, body: &str) -> Value {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "body": body,
        "state": "open",
        "type": { "name": "Task" },
        "labels": [{ "name": "component:runner" }],
        "user": user(MAINTAINER),
        "html_url": format!("{ISSUES}/{number}"),
        "created_at": "2026-12-01T09:00:00Z",
        "updated_at": "2027-01-02T09:00:00Z",
    })
}

/// A comment on issue or pull request `number`.
fn comment(number: u64, id: u64, author: &str, body: &str, at: &str) -> Value {
    json!({
        "id": id,
        "user": user(author),
        "body": body,
        "created_at": at,
        "updated_at": at,
        "html_url": format!("{ISSUES}/{number}#issuecomment-{id}"),
    })
}

/// Issue 7's body.
const BODY: &str = "A thing.\n\nRegression of #3\n";

const SHADOW: &str = "### Shadow record: plan approval\n\nMode `shadow`: this plan goes to the \
                      maintainer.\n\n- **Confidence:** `Likely safe · 84` (min_confidence 80), \
                      `Every criterion has a test.`\n- **Hard triggers:** none\n";

const QA: &str = "<!-- mintswarm: steer -->\n**Q&A record**\n\n**Question**\n\n> Which?\n\n\
                  **Answer**\n\n> This one.\n";

/// Issue 7's comments: a decomposition package, a plan package, the plan's shadow record, the
/// maintainer's approval, its record, a Q&A record and a relayed steer.
fn comments_7() -> Value {
    json!([
        comment(
            7,
            101,
            BEE,
            "<!-- mintswarm: decomposition approval package -->\nDecomposition sha256: ab\n\n**Confidence: Likely safe, 84 of 100.** Fine.\n",
            "2026-12-08T08:00:00Z"
        ),
        comment(
            7,
            102,
            BEE,
            "<!-- mintswarm: plan approval package -->\nPlan sha256: ab\n\n## Approval package: plan\n",
            "2026-12-08T09:00:00Z"
        ),
        comment(7, 103, BEE, SHADOW, "2026-12-08T09:01:00Z"),
        comment(7, 104, MAINTAINER, "approve", "2026-12-08T10:00:00Z"),
        comment(
            7,
            105,
            BEE,
            "<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: answer 104 -->\n<!-- mintswarm: decided {\"ruling\":\"approved\",\"by\":\"zmij\",\"at\":\"2026-12-08T10:00:00Z\",\"policy\":null} -->\n\n**Plan approved** by `zmij`.",
            "2026-12-08T10:00:30Z"
        ),
        comment(7, 106, BEE, QA, "2026-12-08T11:00:00Z"),
        comment(
            7,
            107,
            BEE,
            "<!-- mintswarm: steer -->\nAlso rename the flag.",
            "2026-12-08T11:30:00Z"
        ),
    ])
}

/// Pull request 2754's comments: its approval package, with the steer marker before its heading.
fn comments_2754() -> Value {
    json!([comment(
        2754,
        201,
        BEE,
        "<!-- mintswarm: steer -->\n## Approval package: pull request\n\n**Please approve this PR \
         or request changes.**\n\n**Confidence: Needs review, 64 of 100.** A protected path.\n\n\
         **Hard triggers:** protected_paths\n",
        "2027-01-02T16:00:00Z",
    )])
}

fn review(id: u64, author: &str, state: &str, at: &str) -> Value {
    json!({
        "id": id,
        "user": user(author),
        "state": state,
        "submitted_at": at,
        "commit_id": "2a094f38262e68cd77f7337a54a2ffd9f242ac3f",
        "html_url": format!("https://github.com/acme/widgets/pull/2754#pullrequestreview-{id}"),
        "body": "",
    })
}

/// Pull request `number` as `GET pulls/{n}` serves it: its recorded listing entry with the
/// fields only the single read carries, and pull request 2753 made a revert of 2707.
fn pull(number: u64) -> Option<Value> {
    let listed: Value = serde_json::from_str(PULLS_WINDOW).unwrap();
    let mut entry = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["number"] == number)?
        .clone();
    entry["merged"] = json!(!entry["merged_at"].is_null());
    entry["changed_files"] = json!(1);
    entry["mergeable"] = Value::Null;
    if number == 2753 {
        entry["title"] = json!("Revert \"feat(runner,docs): the pinned definitions (#2707)\"");
        entry["body"] = json!("Reverts acme/widgets#2707");
    }
    Some(entry)
}

/// The recorded branch commits, the second made the revert of 2707's merge commit.
fn commits() -> String {
    let mut listed: Value = serde_json::from_str(BRANCH_COMMITS).unwrap();
    listed[1]["commit"]["message"] = json!(format!(
        "Revert \"feat(runner,docs): the pinned definitions (#2707)\" (#2753)\n\nThis reverts \
         commit {REVERTED}.\n"
    ));
    listed.to_string()
}

/// The reply to `path`, as the scripted GitHub serves it.
fn route(path: &str) -> String {
    let repo = "/repos/acme/widgets";
    let (base, _) = path.split_once('?').unwrap_or((path, ""));
    let rest = base.strip_prefix(repo).unwrap_or_default();
    let parts: Vec<&str> = rest.trim_start_matches('/').split('/').collect();
    let reply = match parts.as_slice() {
        ["issues", n] => issue(n.parse().unwrap(), if *n == "7" { BODY } else { "" }),
        ["issues", "7", "comments"] => comments_7(),
        ["issues", "2754", "comments"] => comments_2754(),
        ["issues", _, "comments"] => json!([]),
        ["issues", "7", "timeline"] => return SUB_ISSUE_TIMELINE.to_owned(),
        ["issues", "1148", "timeline"] => return BLOCKED_BY_TIMELINE.to_owned(),
        ["issues", "1399", "timeline"] => return LINK_REMOVED_TIMELINE.to_owned(),
        ["issues", _, "timeline"] => json!([]),
        ["pulls"] => return PULLS_WINDOW.to_owned(),
        ["pulls", n] => pull(n.parse().unwrap()).unwrap_or_else(|| json!({})),
        ["pulls", "2754", "reviews"] => json!([
            review(301, MAINTAINER, "APPROVED", "2027-01-02T16:10:00Z"),
            review(302, MAINTAINER, "COMMENTED", "2027-01-02T16:20:00Z"),
            review(303, KEEPER, "APPROVED", "2027-01-02T16:50:00Z"),
        ]),
        ["pulls", _, "reviews"] => json!([]),
        ["commits"] => return commits(),
        ["commits", sha, "pulls"] if *sha == REVERTING => json!([
            { "number": 2753, "base": { "ref": "master" }, "merged_at": "2027-01-02T15:32:30Z" },
        ]),
        ["commits", sha, "pulls"] if *sha == REVERTED => json!([
            { "number": 2707, "base": { "ref": "master" }, "merged_at": "2027-01-02T12:18:19Z" },
        ]),
        ["commits", _, "pulls"] => json!([]),
        _ => json!({ "message": format!("unrouted {path}") }),
    };
    reply.to_string()
}

/// A scripted GitHub: the issue listing first, with GitHub's `Date`, then every other read
/// answered by [`route`].
async fn github() -> Responder {
    let responder = Responder::start().await;
    let listing = json!([issue(7, BODY), issue(1148, ""), issue(1399, "")]);
    responder.reply_with(
        200,
        &[("Date", "Sat, 02 Jan 2027 12:00:00 GMT")],
        listing.to_string(),
    );
    for _ in 0..200 {
        responder.reply_from(200, |requests: &[Request]| {
            route(&requests.last().unwrap().path)
        });
    }
    responder
}

/// What one run gave.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A temporary home with the App configs, a journal, and a repository with its config committed
/// at `base`.
struct Setup {
    dir: TempDir,
    base: String,
}

fn app_config(slug: &str) -> String {
    json!({
        "app_id": 1, "slug": slug, "client_id": "Iv1.fixture",
        "keychain_service": "mintswarm-fixture", "bot_user_id": 7,
    })
    .to_string()
}

impl Setup {
    fn new() -> Setup {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join(".mintswarm/dogfood")).unwrap();
        fs::write(repo.join(".mintswarm/config.yaml"), CONFIG).unwrap();
        fs::write(repo.join(".mintswarm/dogfood/project-setup.yaml"), SETUP).unwrap();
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
        git(&["remote", "add", "origin", "git@github.com:acme/widgets.git"]);
        let base = git(&["rev-parse", "HEAD"]);
        let apps = dir.path().join("home/.config/mintswarm");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("bee-app.json"), app_config("widgets-bee")).unwrap();
        fs::write(apps.join("keeper-app.json"), app_config("widgets-keeper")).unwrap();
        Setup { dir, base }
    }

    fn journal(&self) -> PathBuf {
        self.dir.path().join("journal")
    }

    /// Runs `tool fact` with `argv` against `api`, on a blocking thread so the tool's runtime
    /// does not nest in the test's.
    async fn run(&self, api: &str, argv: &[&str], worktree: bool) -> Ran {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (journal, repo, home, api) = (
            self.journal(),
            self.dir.path().join("repo"),
            self.dir.path().join("home"),
            api.to_owned(),
        );
        tokio::task::spawn_blocking(move || {
            let home_value = home.clone().into_os_string();
            let env = move |name: &str| match name {
                "MSW_TOKEN" => Some(OsString::from(TOKEN)),
                "HOME" => Some(home_value.clone()),
                _ => None,
            };
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let outcome = fact::dispatch(
                &argv,
                &mut &b""[..],
                fact::Context {
                    end: fact::end::Context {
                        journal: Ok(journal),
                        home: Some(home.into_os_string()),
                        claude_config_dir: None,
                    },
                    worktree: worktree.then_some(repo),
                    env: &env,
                    api_base: &api,
                },
                &origin(),
                noon,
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

    /// `backfill --github` over the window from 2027-01-02 against a fresh scripted GitHub.
    async fn backfill(&self, extra: &[&str]) -> Ran {
        let github = github().await;
        let mut argv = vec![
            "backfill",
            "--repo",
            "acme/widgets",
            "--base",
            self.base.as_str(),
            "--since",
            "2027-01-02",
        ];
        argv.extend_from_slice(extra);
        self.run(&github.base, &argv, true).await
    }

    /// Appends `fact` to the journal.
    async fn append(&self, fact: &Fact) {
        let json = serde_json::to_value(fact).unwrap().to_string();
        let ran = self
            .run("http://127.0.0.1:9", &["append", "--json", &json], false)
            .await;
        assert_eq!(ran.code, 0, "{ran:?}");
    }

    fn lines(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.journal()) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .collect();
        files.sort();
        files
            .iter()
            .flat_map(|file| {
                fs::read_to_string(file)
                    .unwrap()
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn facts(&self) -> Vec<Fact> {
        self.lines()
            .iter()
            .map(|line| otlp::decode_line(line).expect("a journal line decodes"))
            .collect()
    }
}

fn item(number: u64) -> Item {
    Item::new(
        format!("github.com/acme/widgets#{number}").parse().unwrap(),
        IssueType::Implementation,
        vec!["runner".to_owned()],
    )
}

/// A live stage run of `stage` on issue `number`, ending at `end`.
fn stage_run(number: u64, stage: Stage, id: &str, end: &str) -> Fact {
    let end = nanos(end).unwrap();
    Fact::StageRun(SpanFact {
        item: item(number),
        start: end - 60_000_000_000,
        end,
        concerns: SpanConcerns {
            local: vec![id.to_owned()],
            parent: None,
        },
        links: Vec::new(),
        attributes: kinds::StageRun {
            provenance: provenance(ProvenanceSource::Tool, Vec::new()),
            run: Run {
                stage,
                harness: Harness::Claude,
                effort: None,
                round: 1,
                id: id.to_owned(),
                trigger: Trigger::Pipeline,
            },
            model: Model {
                provider: "anthropic".to_owned(),
                request_model: "claude-opus-5-5".to_owned(),
            },
            tokens: Tokens::default(),
            result: StageResult::default(),
            operation: InvokeAgent::InvokeAgent,
            agent: "msw-x".to_owned(),
            queued_at: None,
            outcome: RunOutcome::Unknown,
        },
    })
}

/// The journal after one `backfill --github` over the seeded runs.
async fn backfilled() -> (Setup, Ran) {
    let setup = Setup::new();
    setup
        .append(&stage_run(
            7,
            Stage::Assess,
            "assess-1",
            "2026-12-08T08:30:00Z",
        ))
        .await;
    setup
        .append(&stage_run(
            2724,
            Stage::Landing,
            "landing-1",
            "2027-01-02T15:50:00Z",
        ))
        .await;
    let ran = setup
        .backfill(&["--github", "--work-branch", "master"])
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    (setup, ran)
}

fn on(fact: &Fact, number: u64) -> bool {
    fact.item().key().number() == number
}

#[tokio::test]
async fn the_trail_gives_each_kind_reconstructed_from_github() {
    let (setup, ran) = backfilled().await;
    let facts = setup.facts();
    let backfilled: Vec<&Fact> = facts
        .iter()
        .filter(|fact| !matches!(fact, Fact::StageRun(_)))
        .collect();
    assert_eq!(
        ran.stdout.lines().count(),
        backfilled.len(),
        "one line per fact: {ran:?}"
    );
    for fact in &backfilled {
        let attributes = serde_json::to_value(fact).unwrap()["attributes"].clone();
        let provenance = (
            attributes["mintswarm.provenance"].clone(),
            attributes["mintswarm.provenance.source"].clone(),
        );
        assert_eq!(
            provenance,
            (json!("reconstructed"), json!("github")),
            "{fact:?}"
        );
    }

    // The command's decision has the plane decision's id for the same comment and journal.
    let decisions: Vec<&LogFact<kinds::DecisionTaken>> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::DecisionTaken(log) => Some(log),
            _ => None,
        })
        .collect();
    let plan = decisions
        .iter()
        .find(|d| d.attributes.decision.kind == DecisionKind::PlanApproval)
        .unwrap();
    let package = format!("{ISSUES}/7#issuecomment-102");
    let plane = decision_facts::decision(
        &[stage_run(
            7,
            Stage::Assess,
            "assess-1",
            "2026-12-08T08:30:00Z",
        )],
        &DecisionInput {
            kind: DecisionKind::PlanApproval,
            stages: &[Stage::Plan],
            url: Some(format!("{ISSUES}/7#issuecomment-104")),
            place: DecisionWhere::Github,
            request_url: Some(&package),
            time: nanos("2026-12-08T10:00:00Z").unwrap(),
            actor_kind: ActorKind::Human,
            actor: MAINTAINER.to_owned(),
            verdict: DecisionVerdict::Approved,
            source: ProvenanceSource::Plane,
            item: Some(&item(7)),
        },
    )
    .unwrap();
    assert_eq!(
        Fact::DecisionTaken((*plan).clone()).fact_id(),
        plane[0].fact_id()
    );
    assert_eq!(plan.attributes.actor.id.as_deref(), Some(MAINTAINER));

    // The Q&A record's question round, by an unknown actor.
    let round = decisions
        .iter()
        .find(|d| d.attributes.decision.kind == DecisionKind::QuestionRound)
        .unwrap();
    assert_eq!(round.attributes.actor.kind, ActorKind::Human);
    assert_eq!(round.attributes.actor.id, None);
    assert!(
        round
            .attributes
            .provenance
            .gaps
            .as_ref()
            .unwrap()
            .contains(&ACTOR_UNKNOWN.to_owned())
    );

    // One landing decision for the merged factory pull request, from the latest approval: the
    // keeper's, delegated.
    let landings: Vec<_> = decisions
        .iter()
        .filter(|d| d.attributes.decision.kind == DecisionKind::LandingApproval)
        .collect();
    assert_eq!(landings.len(), 1);
    assert_eq!(landings[0].item.key().number(), 2724);
    assert_eq!(
        landings[0].attributes.decision.url.as_deref(),
        Some("https://github.com/acme/widgets/pull/2754#pullrequestreview-303")
    );
    assert_eq!(landings[0].attributes.actor.kind, ActorKind::Delegated);
    assert_eq!(landings[0].attributes.actor.id.as_deref(), Some(KEEPER));
    // The approval record answers the command and adds no decision.
    assert_eq!(decisions.len(), 3, "{decisions:?}");
}

#[tokio::test]
async fn factory_pulls_get_opened_and_merged_with_the_keepers_ids() {
    let (setup, _) = backfilled().await;
    let facts = setup.facts();
    let opened: Vec<u64> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::PrOpened(log) => Some(log.attributes.pr.number),
            _ => None,
        })
        .collect();
    let mut opened = opened;
    opened.sort_unstable();
    // Every factory pull request of the window; the glossary branch's is none.
    assert_eq!(opened, [2707, 2720, 2722, 2754]);
    let merged: Vec<&Fact> = facts
        .iter()
        .filter(|fact| matches!(fact, Fact::PrMerged(_)))
        .collect();
    assert_eq!(merged.len(), 3, "the draft is not merged");
    let keeper = Fact::PrMerged(LogFact {
        item: item(2724),
        time: nanos("2027-01-02T16:53:51Z").unwrap(),
        concerns: None,
        attributes: kinds::PrMerged {
            provenance: provenance(ProvenanceSource::Plane, Vec::new()),
            pr: Pr {
                number: 2754,
                authored_by: PrAuthor::Factory,
            },
        },
    });
    assert!(
        merged
            .iter()
            .any(|fact| fact.fact_id() == keeper.fact_id() && on(fact, 2724))
    );
}

#[tokio::test]
async fn scores_come_from_shadow_records_and_pull_request_packages() {
    let (setup, ran) = backfilled().await;
    let scores: Vec<LogFact<kinds::ConfidenceScored>> = setup
        .facts()
        .into_iter()
        .filter_map(|fact| match fact {
            Fact::ConfidenceScored(log) => Some(log),
            _ => None,
        })
        .collect();
    assert_eq!(scores.len(), 2, "{scores:?}");
    let shadow = scores
        .iter()
        .find(|s| s.attributes.judge == Judge::Plan)
        .unwrap();
    assert_eq!(shadow.concerns.as_ref().unwrap().local, ["assess-1"]);
    assert_eq!(
        (shadow.attributes.value, shadow.attributes.threshold),
        (0.84, 0.8)
    );
    assert_eq!(shadow.attributes.provenance.gaps, None);
    let landing = scores
        .iter()
        .find(|s| s.attributes.judge == Judge::Landing)
        .unwrap();
    assert_eq!(landing.concerns.as_ref().unwrap().local, ["landing-1"]);
    assert_eq!(landing.attributes.threshold, 0.96);
    assert_eq!(
        landing.attributes.hard_triggers.as_deref(),
        Some(&["protected_paths".to_owned()][..])
    );
    assert_eq!(
        landing.attributes.provenance.gaps,
        Some(vec![THRESHOLD_FROM_CONFIG.to_owned()])
    );
    // The decomposition package's score is skipped with its line.
    assert!(
        ran.stderr.lines().any(|line| line.starts_with(&format!(
            "fact backfill: {ISSUES}/7#issuecomment-101: skipped "
        ))),
        "{ran:?}"
    );
}

#[tokio::test]
async fn interventions_are_steers_and_human_reviews_only() {
    let (setup, _) = backfilled().await;
    let interventions: Vec<LogFact<kinds::Intervention>> = setup
        .facts()
        .into_iter()
        .filter_map(|fact| match fact {
            Fact::Intervention(log) => Some(log),
            _ => None,
        })
        .collect();
    // No package, approval record or Q&A record is one.
    assert_eq!(interventions.len(), 2, "{interventions:?}");
    let steer = interventions
        .iter()
        .find(|i| i.attributes.kind == InterventionKind::Steer)
        .unwrap();
    assert_eq!(
        steer.attributes.url.as_deref(),
        Some(format!("{ISSUES}/7#issuecomment-107").as_str())
    );
    assert_eq!(steer.attributes.steer_kind, Some(SteerKind::IssueComment));
    assert_eq!(steer.attributes.steer_via, Some(SteerVia::Marker));
    let review = interventions
        .iter()
        .find(|i| i.attributes.kind == InterventionKind::HumanReview)
        .unwrap();
    assert_eq!(review.item.key().number(), 2724);
    assert_eq!(review.attributes.actor.id.as_deref(), Some(MAINTAINER));
    assert_eq!(
        review.attributes.url.as_deref(),
        Some("https://github.com/acme/widgets/pull/2754#pullrequestreview-302")
    );
}

#[tokio::test]
async fn the_recorded_timelines_give_link_changes_a_removal_among_them() {
    let (setup, _) = backfilled().await;
    let mut links: Vec<(u64, LinkKind, u64, LinkOp)> = setup
        .facts()
        .into_iter()
        .filter_map(|fact| match fact {
            Fact::LinkChanged(log) => Some((
                log.item.key().number(),
                log.attributes.linked.kind,
                log.attributes.target.number(),
                log.attributes.op,
            )),
            _ => None,
        })
        .collect();
    links.sort_by_key(|(item, _, target, _)| (*item, *target));
    assert_eq!(
        links,
        [
            (7, LinkKind::SubIssue, 530, LinkOp::Added),
            (7, LinkKind::SubIssue, 531, LinkOp::Added),
            (7, LinkKind::SubIssue, 532, LinkOp::Added),
            (1148, LinkKind::BlockedBy, 540, LinkOp::Added),
            (1148, LinkKind::BlockedBy, 541, LinkOp::Added),
            (1148, LinkKind::BlockedBy, 541, LinkOp::Removed),
            (1148, LinkKind::BlockedBy, 545, LinkOp::Added),
            (1399, LinkKind::SubIssue, 1475, LinkOp::Added),
            (1399, LinkKind::SubIssue, 1475, LinkOp::Removed),
            (1399, LinkKind::SubIssue, 1476, LinkOp::Removed),
        ]
    );
}

#[tokio::test]
async fn a_revert_commit_and_its_revert_pull_give_one_revert_and_a_line_gives_a_regression() {
    let (setup, _) = backfilled().await;
    let facts = setup.facts();
    let reverts: Vec<&LogFact<kinds::PrReverted>> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::PrReverted(log) => Some(log),
            _ => None,
        })
        .collect();
    assert_eq!(reverts.len(), 1, "{reverts:?}");
    assert_eq!(reverts[0].item.key().number(), 2369);
    assert_eq!(
        (
            reverts[0].attributes.pr.number,
            reverts[0].attributes.revert_pr
        ),
        (2707, 2753)
    );
    let regressions: Vec<(u64, u64)> = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::RegressionLinked(log) => {
                Some((log.item.key().number(), log.attributes.of.number()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(regressions, [(7, 3)]);
}

#[tokio::test]
async fn a_second_run_over_the_window_prints_and_appends_nothing() {
    let (setup, _) = backfilled().await;
    let before = setup.lines();
    let again = setup
        .backfill(&["--github", "--work-branch", "master"])
        .await;
    assert_eq!(again.code, 0, "{again:?}");
    assert_eq!(again.stdout, "", "{again:?}");
    assert_eq!(setup.lines(), before);
}

#[tokio::test]
async fn github_without_a_work_branch_is_refused() {
    let setup = Setup::new();
    let ran = setup.backfill(&["--github"]).await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact backfill: "), "{ran:?}");
    assert!(setup.lines().is_empty());
    let ran = setup.backfill(&["--work-branch", "master"]).await;
    assert_eq!(ran.code, 2, "{ran:?}");
}

#[tokio::test]
async fn a_read_that_fails_writes_nothing() {
    let setup = Setup::new();
    let responder = Responder::start().await;
    responder.reply(500, "{}");
    responder.reply(500, "{}");
    responder.reply(500, "{}");
    responder.reply(500, "{}");
    let ran = setup
        .run(
            &responder.base,
            &[
                "backfill",
                "--repo",
                "acme/widgets",
                "--base",
                setup.base.as_str(),
                "--since",
                "2027-01-02",
                "--github",
                "--work-branch",
                "master",
            ],
            true,
        )
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("fact backfill: "), "{ran:?}");
    assert!(setup.lines().is_empty());
}
