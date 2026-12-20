//! The keeper's judged approval against the fake tracker: every refusal before the first write,
//! the order of the writes when every check holds, the dry run, the protected paths, the
//! experimental exemption and each way to lose it, and the cases of the retired landing check of `.claude/skills/msw-judged-land/preconditions.py`.
//!
//! Each case of that check's selftest (`test_landing` and `test_rename` of
//! `.claude/skills/msw-judged-land/selftest.py`) is named in [`RETIRED_CASES`] with the test here
//! that holds it now, and [`every_retired_case_has_its_test`] fails when a case or a test goes
//! missing. The cases are translated, not copied: the old `gh pr checks` buckets are check runs
//! and suites, which the land guards read; a record whose confidence is `true` no longer reads
//! as a landing decision record, so it refuses `RecordTool`; the old `--record-only` pass is the
//! dry run; and the old usage refusal is the policy the base config must give before anything
//! is read.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::time::Duration;

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_config::{Action, ActionTrust, load_repo_config};
use mintswarm_core::keeper::checks::Reason;
use mintswarm_core::keeper::judged::{
    Policy, PolicyError, Report, Request, approve_judged, steer_body,
};
use mintswarm_core::keeper::land::{HeldToken, LandError, Outcome};
use mintswarm_core::keeper::landing_success::OnWait;
use mintswarm_core::keeper::skipped::LANDING_CHECK;
use mintswarm_core::testing::tracker::{FakeChange, FakeTracker, FakeTrackerError, FakeWrite};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::{
    Artifact, ChangedFile, CheckRun, CheckState, CheckSuite, CombinedStatus, Comment, Issue, Login,
    PullDetail, ReviewThread,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CheckRunState, Token};
use serde_json::{Value, json};

const REPO: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const MERGE_TOKEN: &str = "ghs_MergeT0kenForTheKeeper";
const PR: u64 = 90;
/// The landing decision record's artefact number on the issue.
const RECORD: u64 = 7;
/// The address artefact that answers finding F1 fixed.
const ADDRESS: u64 = 11;
const STEER: &str = "<!-- mintswarm: steer -->";
const APPROVAL: &str = "<!-- mintswarm: steer approval -->";
const ADDRESS_1: &str = "---\nstatus: complete\nartefact: address\nquestions: []\nreason: ''\n\
    responses:\n\
    \x20 - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }\n\
    ---\n# Address round 1: the judged landing\n\n1 fixed, 0 disputed, 0 left.\n";

/// Each check name of the retired `test_landing` and `test_rename`, as the base selftest printed
/// it, with the test here that holds the case now.
const RETIRED_CASES: [(&str, &str); 64] = [
    (
        "landing clean record passes",
        "a_passing_pr_is_resolved_approved_steered_and_merged_in_order",
    ),
    (
        "landing waived require-human-components passes",
        "waived_floor_rules_and_hard_triggers_pass",
    ),
    (
        "landing waived credentials trigger passes",
        "waived_floor_rules_and_hard_triggers_pass",
    ),
    ("landing checks hit refuses", "each_refusal_writes_nothing"),
    ("landing review hit refuses", "each_refusal_writes_nothing"),
    ("landing steers hit refuses", "each_refusal_writes_nothing"),
    (
        "landing outside-footprint trigger refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing weakens-safeguard trigger refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing made-up-trigger trigger refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing confidence 79 refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing confidence None refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing confidence True refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing another head refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing another tool refuses",
        "each_refusal_writes_nothing",
    ),
    ("landing no checks refuse", "each_refusal_writes_nothing"),
    (
        "landing a pending check refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing a fail check refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing a non-zero checks status refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing no changed path refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing a change to .claude/skills/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .claude/settings.json refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/config.yaml refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/stages.md refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/pipelines/agents/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/pipelines/fragments/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .claude/agents/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/render-agents.py refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/landing/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/plan-approval/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/decomposition-approval/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/dependencies/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/save-output.py refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/runner-at-base.sh refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/project-setup.py refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/project-setup.yaml refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/core/src/keeper/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/core/src/tracker/github.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/core/src/mint.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/core/src/watch/trust.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/github/src/token.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/github/src/pulls.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/github/src/reads.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/github/src/pull_writes.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/github/src/merges.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/server/src/land.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to crates/server/src/main.rs refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/keeper-gh.sh refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/bot-gh.sh refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/common.sh refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/key-store.sh refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/assign-approvers.py refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/ancestor-decisions.py refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .mintswarm/dogfood/github/reclassify.py refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .github/CODEOWNERS refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to .github/workflows/x.txt refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to AGENTS.md refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing a change to CLAUDE.md refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
    (
        "landing unreadable record refuses",
        "each_refusal_writes_nothing",
    ),
    (
        "landing --record-only clean record passes",
        "a_dry_run_checks_everything_and_writes_nothing",
    ),
    (
        "landing --record-only 79 refuses",
        "a_dry_run_checks_everything_and_writes_nothing",
    ),
    (
        "landing --record-only hit refuses",
        "a_dry_run_checks_everything_and_writes_nothing",
    ),
    (
        "landing --record-only trigger refuses",
        "a_dry_run_checks_everything_and_writes_nothing",
    ),
    (
        "landing usage",
        "a_policy_the_base_config_does_not_give_is_refused",
    ),
    (
        "landing a rename out of a protected path refuses",
        "a_protected_change_lands_only_with_a_safe_verdict",
    ),
];

fn sha() -> RevId {
    RevId("a".repeat(40))
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn record_url() -> String {
    format!("https://github.com/{REPO}/issues/{PR}/artifacts/{RECORD}")
}

/// The judged landing policy of the config crate's conformance fixture, a snapshot of
/// `.mintswarm/config.yaml` that may lag it.
fn policy() -> Policy {
    Policy::from_config(&load_repo_config(REPO_CONFIG).unwrap()).unwrap()
}

/// A conversation comment on the pull request.
fn comment(id: u64, author: &str, bot: bool, body: &str, at: &str) -> Comment {
    Comment {
        id,
        author: login(author),
        author_is_bot: bot,
        body: body.to_owned(),
        created_at: at.to_owned(),
        updated_at: at.to_owned(),
        url: format!("https://github.com/{REPO}/pull/{PR}#issuecomment-{id}"),
    }
}

/// The ci/legacy commit status at `state`.
fn statuses(state: &str) -> CombinedStatus {
    CombinedStatus {
        state: state.to_owned(),
        total_count: 1,
        statuses: vec![CheckState {
            name: "ci/legacy".to_owned(),
            conclusion: Some(state.to_owned()),
            source: "status".to_owned(),
            app: None,
        }],
    }
}

/// The landing floor's rules, `hits` among them hit and the others clean.
fn rules(hits: &[&str]) -> Value {
    let names = [
        "footprint",
        "undeclared-files",
        "undeclared-new-files",
        "size",
        "require-human-paths",
        "require-human-components",
        "protected",
        "checks",
        "review",
        "steers",
        "review-requests",
    ];
    let mut rules: Vec<Value> = names
        .iter()
        .map(|name| {
            let hit = hits.contains(name);
            json!({
                "rule": name,
                "result": if hit { "hit" } else { "clean" },
                "reasons": if hit { vec!["x"] } else { Vec::new() },
            })
        })
        .collect();
    for hit in hits.iter().filter(|hit| !names.contains(hit)) {
        rules.push(json!({"rule": hit, "result": "hit", "reasons": ["x"]}));
    }
    Value::Array(rules)
}

/// A landing decision record of PR [`PR`] at [`sha`] with a clean floor, confidence 92 and no
/// hard trigger, as `landing/decision.py` writes it.
fn record() -> Value {
    let base = "b".repeat(40);
    let agent = json!({
        "harness": "claude", "model": "opus", "effort": "high", "configured_model": "opus",
        "model_given": false, "model_differs": false,
    });
    json!({
        "tool": "mintswarm-landing-decision",
        "version": 5,
        "approval": "landing",
        "subject": {
            "pr": PR,
            "issue": PR,
            "components": ["core"],
            "plan": {"path": "plan.md", "sha256": "c".repeat(64)},
            "base": {"ref": base, "commit": base},
            "head": {"ref": sha().0, "commit": sha().0},
            "config": {"path": ".mintswarm/config.yaml", "commit": base},
        },
        "mode": "shadow",
        "min_confidence": 95,
        "layers": {
            "floor": {
                "status": "usable", "problems": [], "path": "landing-floor.json",
                "sha256": "d".repeat(64), "verdict": "clean", "rules": rules(&[]),
                "not_evaluated": [], "evidence": [],
            },
            "judgement": {
                "status": "usable", "problems": [], "stage": "landing", "path": "landing.md",
                "sha256": "e".repeat(64), "confidence": 92, "band": "likely-safe",
                "hard_triggers": [], "doubts": [], "reasons": ["it does what the plan says"],
            },
        },
        "would_be": "human",
        "effective": "human",
        "reasons": ["mode shadow"],
        "acts": false,
        "inputs": {
            "facts": {"path": "facts.json", "sha256": "f".repeat(64)},
            "approval": {
                "approver": "maintainer", "approved_at": "2026-01-01T00:00:00Z",
                "approval_ref": null, "kickoff_records": [],
            },
        },
        "agents": {"implement": agent, "review": agent, "landing": agent},
    })
}

/// A safe verdict on `subjects`, as the record holds it.
fn safe(subjects: &[&str]) -> Value {
    json!({"subjects": subjects, "result": "safe", "reason": "the check still refuses"})
}

/// An unsafe verdict on `subjects`.
fn unsafe_on(subjects: &[&str]) -> Value {
    json!({"subjects": subjects, "result": "unsafe", "reason": "it drops the check"})
}

fn run(id: u64, name: &str, suite: Option<u64>) -> CheckRun {
    CheckRun {
        id,
        name: name.to_owned(),
        status: "completed".to_owned(),
        conclusion: Some("success".to_owned()),
        app: Some("github-actions".to_owned()),
        suite,
    }
}

fn changed(path: &str, previous: Option<&str>) -> ChangedFile {
    ChangedFile {
        path: path.to_owned(),
        previous_path: previous.map(str::to_owned),
        status: if previous.is_some() {
            "renamed"
        } else {
            "modified"
        }
        .to_owned(),
    }
}

/// Everything the fake is seeded with, and the request.
#[derive(Clone, Debug)]
struct Spec {
    /// The record artefact's body.
    record: String,
    files: Vec<ChangedFile>,
    runs: Vec<CheckRun>,
    suites: Vec<CheckSuite>,
    statuses: CombinedStatus,
    /// The pull request's conversation comments.
    comments: Vec<Comment>,
    dry_run: bool,
    policy: Policy,
    /// The repository's required CI check names.
    required_ci: Vec<String>,
}

/// A pull request that passes every check, with one bee thread an address round answered fixed.
fn passing() -> Spec {
    Spec {
        record: record().to_string(),
        files: vec![changed("crates/runner/src/lib.rs", None)],
        runs: vec![run(1, "gates", Some(7)), run(2, "gates (ubuntu)", Some(7))],
        suites: vec![CheckSuite {
            id: 7,
            app: Some("github-actions".to_owned()),
            status: Some("completed".to_owned()),
            conclusion: Some("success".to_owned()),
            latest_check_runs_count: 2,
        }],
        statuses: statuses("success"),
        comments: Vec::new(),
        dry_run: false,
        policy: policy(),
        required_ci: ProjectSetup::new(BranchName("master".to_owned()))
            .expect("a setup")
            .required_ci(),
    }
}

/// The passing spec with its record changed by `edit`.
fn with_record(edit: impl FnOnce(&mut Value)) -> Spec {
    let mut value = record();
    edit(&mut value);
    Spec {
        record: value.to_string(),
        ..passing()
    }
}

fn seed(spec: &Spec) -> FakeTracker {
    let fake = FakeTracker::new(login(KEEPER));
    let pr = PrNumber(PR);
    fake.add_issue(Issue {
        number: IssueNumber(PR),
        title: String::new(),
        body: String::new(),
        state: "open".to_owned(),
        labels: Vec::new(),
        issue_type: None,
        type_name: None,
        author: login("zmij"),
        author_is_bot: false,
        url: String::new(),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.add_artifact(
        &IssueNumber(PR),
        RECORD,
        Artifact {
            name: "Decision 90 r1".to_owned(),
            body: spec.record.clone(),
        },
    );
    fake.add_artifact(
        &IssueNumber(PR),
        ADDRESS,
        Artifact {
            name: "Address 90 r1".to_owned(),
            body: ADDRESS_1.to_owned(),
        },
    );
    fake.add_pull(PullDetail {
        number: pr.clone(),
        url: format!("https://github.com/{REPO}/pull/{PR}"),
        title: "feat(core): judged landing".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(format!("mintswarm/{PR}-judged-land")),
        head: sha(),
        head_repo: Some(REPO.to_owned()),
        labels: vec!["mintswarm".to_owned()],
        mergeable: Some(true),
        mergeable_state: Some("blocked".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: Some(login(BEE)),
        body: format!("Implements it.\n\nCloses #{PR}\n"),
        created_at: "2026-11-23T10:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    });
    fake.set_reviews(&pr, Vec::new());
    fake.set_review_comments(&pr, Vec::new());
    fake.set_review_threads(
        &pr,
        vec![ReviewThread {
            id: "T1".to_owned(),
            resolved: false,
            first_author: Some(login("mintswarm-dev-bee")),
            first_body: Some("🟠 **F1 · major** (round 1): It breaks.".to_owned()),
            later_authors: Vec::new(),
        }],
    );
    fake.set_changed_files(&pr, spec.files.clone());
    fake.set_check_runs(&sha(), spec.runs.clone());
    fake.set_check_suites(&sha(), spec.suites.clone());
    fake.set_statuses(&sha(), spec.statuses.clone());
    for comment in &spec.comments {
        fake.add_comment(&IssueNumber(PR), comment.clone());
    }
    fake.set_now("2026-11-23T12:00:00Z");
    fake
}

/// The `merge` row of the reference config, as the server reads it at the base.
fn merge_row() -> ActionTrust {
    load_repo_config(REPO_CONFIG)
        .expect("the reference config loads")
        .actions()
        .get(Action::Merge)
        .clone()
}

async fn run_spec(spec: &Spec) -> (Result<Report, LandError<FakeTrackerError>>, FakeTracker) {
    let fake = seed(spec);
    let base = BranchName("master".to_owned());
    let keeper = login(KEEPER);
    let bee = login(BEE);
    let head = sha();
    let address = [ADDRESS];
    let merge = merge_row();
    let request = Request {
        repo: REPO,
        base: &base,
        required_ci: &spec.required_ci,
        pr: PrNumber(PR),
        sha: &head,
        issue: IssueNumber(PR),
        address: &address,
        review: &[],
        record: RECORD,
        policy: &spec.policy,
        keeper: &keeper,
        bee: &bee,
        merge: &merge,
        dry_run: spec.dry_run,
        retry_delay: Duration::ZERO,
        on_wait: OnWait(&|_| {}),
    };
    let tokens = HeldToken(Token::new(MERGE_TOKEN.to_owned(), u64::MAX));
    let result = approve_judged(&fake, &tokens, &request).await;
    (result, fake)
}

/// Asserts that `spec` refuses with exactly the reasons `want` and writes nothing.
async fn refuses(name: &str, spec: &Spec, want: &[Reason]) {
    let (result, fake) = run_spec(spec).await;
    let report = result.unwrap_or_else(|error| panic!("{name}: {error}"));
    let Outcome::Refused(refusals) = &report.outcome else {
        panic!("{name}: {:?}", report.outcome);
    };
    let got: BTreeSet<Reason> = refusals.iter().map(|refusal| refusal.reason).collect();
    let want: BTreeSet<Reason> = want.iter().copied().collect();
    assert_eq!(got, want, "{name}: {refusals:?}");
    assert_eq!(fake.writes(), Vec::new(), "{name}");
    assert!(report.approval.is_none(), "{name}");
    assert!(report.resolved.is_empty(), "{name}");
    assert!(!fake.threads(&PrNumber(PR))[0].resolved, "{name}");
}

#[tokio::test]
async fn a_passing_pr_is_resolved_approved_steered_and_merged_in_order() {
    let (result, fake) = run_spec(&passing()).await;
    let report = result.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged(_)),
        "{:?}",
        report.outcome
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 4, "{writes:?}");
    let FakeWrite::ResolveThread { thread, body } = &writes[0] else {
        panic!("{writes:?}");
    };
    assert_eq!(thread, "T1");
    assert_eq!(body, &format!("Fixed in {} (address round 1).", sha().0));
    let FakeWrite::ApproveReview { pr, sha: at, body } = &writes[1] else {
        panic!("{writes:?}");
    };
    assert_eq!((pr, at), (&PrNumber(PR), &sha()));
    assert!(body.contains(&record_url()), "{body}");
    let FakeWrite::PostComment { issue, body } = &writes[2] else {
        panic!("{writes:?}");
    };
    assert_eq!(issue, &IssueNumber(PR));
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(
        lines[..3],
        [
            STEER,
            APPROVAL,
            format!("Approved head: {}", sha().0).as_str()
        ]
    );
    assert!(body.contains(&record_url()), "{body}");
    assert!(body.contains("approval.landing (threshold 80)"), "{body}");
    assert_eq!(body, &steer_body(&sha(), &policy(), false, &record_url()));
    let FakeWrite::Merge {
        pr, sha: at, token, ..
    } = &writes[3]
    else {
        panic!("{writes:?}");
    };
    assert_eq!((pr, at), (&PrNumber(PR), &sha()));
    assert_eq!(token.expose(), MERGE_TOKEN);
    let approval = report.approval.expect("the approval is reported");
    assert_eq!(approval.review.state, "APPROVED");
    assert_eq!(approval.review.author, login(KEEPER));
    assert_eq!(approval.review.commit, Some(sha()));
    assert_eq!(approval.steer.author, login(KEEPER));
    assert_eq!(report.record_url, record_url());
    assert_eq!(report.resolved.len(), 1);
}

#[tokio::test]
async fn waived_floor_rules_and_hard_triggers_pass() {
    let cases = [
        (
            "a require-human-components hit",
            with_record(|record| {
                record["layers"]["floor"]["rules"] = rules(&["require-human-components"]);
            }),
        ),
        (
            "a require-human-paths hit",
            with_record(|record| {
                record["layers"]["floor"]["rules"] = rules(&["require-human-paths"]);
            }),
        ),
        (
            "an undeclared-files hit",
            with_record(|record| {
                record["layers"]["floor"]["rules"] = rules(&["undeclared-files"]);
            }),
        ),
        (
            "an undeclared-new-files hit",
            with_record(|record| {
                record["layers"]["floor"]["rules"] = rules(&["undeclared-new-files"]);
            }),
        ),
        (
            "a protected hit",
            with_record(|record| {
                record["layers"]["floor"]["rules"] = rules(&["protected"]);
            }),
        ),
        (
            "every waived hit together",
            with_record(|record| {
                record["layers"]["floor"]["rules"] = rules(&[
                    "require-human-paths",
                    "require-human-components",
                    "undeclared-files",
                    "undeclared-new-files",
                    "protected",
                ]);
            }),
        ),
        (
            "a credentials trigger",
            with_record(|record| {
                record["layers"]["judgement"]["hard_triggers"] = json!(["credentials"]);
                record["layers"]["judgement"]["safety_verdicts"] = json!([safe(&["credentials"])]);
            }),
        ),
        (
            "confidence at the threshold",
            with_record(|record| record["layers"]["judgement"]["confidence"] = json!(80)),
        ),
    ];
    for (name, spec) in cases {
        let (result, _) = run_spec(&spec).await;
        let report = result.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(
            matches!(report.outcome, Outcome::Merged(_)),
            "{name}: {:?}",
            report.outcome
        );
    }
}

#[tokio::test]
async fn an_earlier_runs_approval_steer_of_the_head_and_bot_comments_do_not_refuse() {
    // A judged run whose merge refused left its approval steer; a run again lands. A bee's
    // comment is no steer.
    let spec = Spec {
        comments: vec![
            comment(
                504,
                KEEPER,
                true,
                &steer_body(&sha(), &policy(), false, &record_url()),
                "2026-11-23T11:00:00Z",
            ),
            comment(505, BEE, true, "Pushed the fix.", "2026-11-23T11:30:00Z"),
        ],
        ..passing()
    };
    let (result, _) = run_spec(&spec).await;
    let report = result.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged(_)),
        "{:?}",
        report.outcome
    );
}

#[tokio::test]
async fn each_refusal_writes_nothing() {
    let mut cases: Vec<(String, Spec, Vec<Reason>)> = Vec::new();
    let mut add = |name: &str, spec: Spec, reasons: &[Reason]| {
        cases.push((name.to_owned(), spec, reasons.to_vec()));
    };
    // record-tool
    add(
        "another tool",
        with_record(|record| record["tool"] = json!("mintswarm-landing-floor")),
        &[Reason::RecordTool],
    );
    add(
        "version 4",
        with_record(|record| record["version"] = json!(4)),
        &[Reason::RecordTool],
    );
    add(
        "an unreadable record",
        Spec {
            record: "{not json".to_owned(),
            ..passing()
        },
        &[Reason::RecordTool],
    );
    add(
        "confidence true",
        with_record(|record| record["layers"]["judgement"]["confidence"] = json!(true)),
        &[Reason::RecordTool],
    );
    // head-mismatch
    add(
        "another head",
        with_record(|record| record["subject"]["head"]["commit"] = json!("c".repeat(40))),
        &[Reason::RecordHead],
    );
    add(
        "another PR",
        with_record(|record| record["subject"]["pr"] = json!(91)),
        &[Reason::RecordHead],
    );
    // floor-failed
    add(
        "an unusable floor layer",
        with_record(|record| record["layers"]["floor"]["status"] = json!("unusable")),
        &[Reason::FloorFailed],
    );
    add(
        "a rule not evaluated",
        with_record(|record| record["layers"]["floor"]["not_evaluated"] = json!(["checks"])),
        &[Reason::FloorFailed],
    );
    add(
        "no floor rules",
        with_record(|record| record["layers"]["floor"]["rules"] = json!([])),
        &[Reason::FloorFailed],
    );
    // floor-hit
    for hit in ["footprint", "size", "checks", "review", "steers"] {
        add(
            &format!("a {hit} hit"),
            with_record(|record| record["layers"]["floor"]["rules"] = rules(&[hit])),
            &[Reason::FloorHit],
        );
    }
    // hard-trigger
    for trigger in ["outside-footprint", "weakens-safeguard", "made-up-trigger"] {
        add(
            &format!("a {trigger} trigger"),
            with_record(|record| {
                record["layers"]["judgement"]["hard_triggers"] = json!(["credentials", trigger]);
                record["layers"]["judgement"]["safety_verdicts"] = json!([safe(&["credentials"])]);
            }),
            &[Reason::HardTrigger],
        );
    }
    // low-confidence
    add(
        "confidence 79",
        with_record(|record| record["layers"]["judgement"]["confidence"] = json!(79)),
        &[Reason::LowConfidence],
    );
    add(
        "no confidence",
        with_record(|record| record["layers"]["judgement"]["confidence"] = Value::Null),
        &[Reason::LowConfidence],
    );
    add(
        "an unusable judgement",
        with_record(|record| record["layers"]["judgement"]["status"] = json!("unusable")),
        &[Reason::LowConfidence],
    );
    // no-changes
    add(
        "no changed file",
        Spec {
            files: Vec::new(),
            ..passing()
        },
        &[Reason::NoChanges],
    );
    // safety-verdict
    add(
        "a protected path without a verdict",
        Spec {
            files: vec![changed("AGENTS.md", None)],
            ..passing()
        },
        &[Reason::SafetyVerdict],
    );
    // checks-not-green
    add(
        "no gates run",
        Spec {
            runs: Vec::new(),
            suites: Vec::new(),
            ..passing()
        },
        &[Reason::NoRequiredCiCheck],
    );
    let mut pending = passing();
    pending.runs[1].status = "in_progress".to_owned();
    pending.runs[1].conclusion = None;
    add("a pending run", pending, &[Reason::RunNotSucceeded]);
    let mut failed = passing();
    failed.runs[1].conclusion = Some("failure".to_owned());
    add("a failed run", failed, &[Reason::RunNotSucceeded]);
    let mut suite = passing();
    suite.suites[0].conclusion = Some("failure".to_owned());
    add("a failed suite", suite, &[Reason::SuiteNotSucceeded]);
    for state in ["failure", "pending"] {
        add(
            &format!("a {state} commit status"),
            Spec {
                statuses: statuses(state),
                ..passing()
            },
            &[Reason::StatusNotSucceeded],
        );
    }
    // a steer on the PR
    add(
        "a person's comment",
        Spec {
            comments: vec![comment(501, "zmij", false, "hold", "2026-11-23T11:00:00Z")],
            ..passing()
        },
        &[Reason::SteerOnJudgedPr],
    );
    add(
        "a steer the keeper relayed",
        Spec {
            comments: vec![comment(
                502,
                KEEPER,
                true,
                &format!("{STEER}\nWait for the release."),
                "2026-11-23T11:00:00Z",
            )],
            ..passing()
        },
        &[Reason::SteerOnJudgedPr],
    );
    add(
        "a keeper approval steer of another head",
        Spec {
            comments: vec![comment(
                503,
                KEEPER,
                true,
                &format!("{STEER}\n{APPROVAL}\nApproved head: {}\n", "c".repeat(40)),
                "2026-11-23T11:00:00Z",
            )],
            ..passing()
        },
        &[Reason::SteerOnJudgedPr],
    );
    for (name, spec, reasons) in &cases {
        refuses(name, spec, reasons).await;
    }
}

#[tokio::test]
async fn every_refusal_is_listed_at_once() {
    let mut spec = with_record(|record| {
        record["layers"]["judgement"]["confidence"] = json!(10);
        record["layers"]["floor"]["rules"] = rules(&["steers"]);
    });
    spec.files = vec![changed("CLAUDE.md", None)];
    spec.runs = Vec::new();
    spec.suites = Vec::new();
    refuses(
        "four refusals",
        &spec,
        &[
            Reason::LowConfidence,
            Reason::FloorHit,
            Reason::SafetyVerdict,
            Reason::NoRequiredCiCheck,
        ],
    )
    .await;
}

/// The passing spec with `file` as its only change and `verdicts` in its record.
fn changing(file: ChangedFile, verdicts: &Value) -> Spec {
    Spec {
        files: vec![file],
        ..with_record(|record| {
            record["layers"]["judgement"]["safety_verdicts"] = verdicts.clone();
        })
    }
}

/// Asserts that a change of `file`, whose protected path is `path`, is refused without a verdict
/// and with an unsafe one, naming the path, and lands with a safe one.
async fn needs_a_safe_verdict(path: &str, file: &ChangedFile) {
    let judged = [safe(&[path]), unsafe_on(&[path])];
    for (name, verdicts) in [
        ("no verdict", json!([])),
        ("an unsafe verdict", json!([judged[1]])),
        ("a safe and an unsafe verdict", json!(judged)),
        (
            "a safe verdict on another path",
            json!([safe(&["README.md"])]),
        ),
    ] {
        let spec = changing(file.clone(), &verdicts);
        refuses(&format!("{path}: {name}"), &spec, &[Reason::SafetyVerdict]).await;
        let (result, _) = run_spec(&spec).await;
        let Outcome::Refused(refusals) = result.unwrap().outcome else {
            panic!("{path}: {name} not refused");
        };
        assert!(
            refusals.iter().all(|refusal| refusal.detail.contains(path)),
            "{path}: {refusals:?}"
        );
    }
    let (result, _) = run_spec(&changing(
        file.clone(),
        &json!([safe(&["README.md", path])]),
    ))
    .await;
    let outcome = result.unwrap().outcome;
    assert!(matches!(outcome, Outcome::Merged(_)), "{path}: {outcome:?}");
}

#[tokio::test]
async fn a_protected_change_lands_only_with_a_safe_verdict() {
    let globs = policy().protected_paths;
    assert_eq!(globs.len(), 44, "{globs:?}");
    for glob in globs {
        let path = glob.replace("**", "x.txt");
        needs_a_safe_verdict(&path, &changed(&path, None)).await;
        let upper = path.to_uppercase();
        needs_a_safe_verdict(&upper, &changed(&upper, None)).await;
    }
    let old = ".claude/skills/msw-judged-land/preconditions.py";
    needs_a_safe_verdict(old, &changed("p.py", Some(old))).await;
}

#[tokio::test]
async fn a_waived_trigger_lands_only_with_a_safe_verdict() {
    let judged = |triggers: Value, verdicts: Value| {
        with_record(|record| {
            record["layers"]["judgement"]["hard_triggers"] = triggers;
            record["layers"]["judgement"]["safety_verdicts"] = verdicts;
        })
    };
    let waived = ["credentials", "not-revertible", "weakens-safeguard"];
    for trigger in waived {
        let spec = |verdicts: Value| Spec {
            policy: Policy {
                waived_hard_triggers: waived.map(str::to_owned).to_vec(),
                ..policy()
            },
            ..judged(json!([trigger]), verdicts)
        };
        for (name, verdicts) in [
            ("no verdict", json!([])),
            ("an unsafe verdict", json!([unsafe_on(&[trigger])])),
            ("a safe verdict on a path", json!([safe(&["AGENTS.md"])])),
        ] {
            refuses(
                &format!("{trigger}: {name}"),
                &spec(verdicts),
                &[Reason::SafetyVerdict],
            )
            .await;
        }
        let (result, _) = run_spec(&spec(json!([safe(&[trigger])]))).await;
        let outcome = result.unwrap().outcome;
        assert!(
            matches!(outcome, Outcome::Merged(_)),
            "{trigger}: {outcome:?}"
        );
    }
    refuses(
        "an unsafe verdict on a subject that needs none",
        &judged(json!([]), json!([unsafe_on(&["README.md"])])),
        &[Reason::SafetyVerdict],
    )
    .await;
    refuses(
        "an unwaived trigger with a safe verdict",
        &judged(
            json!(["weakens-safeguard"]),
            json!([safe(&["weakens-safeguard"])]),
        ),
        &[Reason::HardTrigger],
    )
    .await;
    let mut unusable = changing(changed("AGENTS.md", None), &json!([safe(&["AGENTS.md"])]));
    unusable.record = unusable.record.replace(
        r#""stage":"landing","status":"usable""#,
        r#""stage":"landing","status":"unusable""#,
    );
    refuses(
        "an unusable judgement's verdict",
        &unusable,
        &[Reason::LowConfidence, Reason::SafetyVerdict],
    )
    .await;
    let mut unreadable = passing();
    unreadable.files = vec![changed("AGENTS.md", None)];
    unreadable.record = "{not json".to_owned();
    refuses(
        "an unreadable record",
        &unreadable,
        &[Reason::RecordTool, Reason::SafetyVerdict],
    )
    .await;
}

/// The policy of the fixture with the experimental folder `lab`.
fn lab_policy() -> Policy {
    Policy {
        experimental_folders: vec!["lab".to_owned()],
        ..policy()
    }
}

/// A pull request wholly in the experimental folder `lab`, one file renamed inside it, with a
/// record changed by `edit`.
fn experimental(edit: impl FnOnce(&mut Value)) -> Spec {
    Spec {
        files: vec![
            changed("lab/a.rs", None),
            changed("lab/b/c.rs", Some("lab/c.rs")),
        ],
        policy: lab_policy(),
        ..with_record(edit)
    }
}

/// A record only the exemption passes: confidence 10, an unwaived hard trigger, and hits on the
/// floor rules the exemption ignores.
fn low(record: &mut Value) {
    record["layers"]["judgement"]["confidence"] = json!(10);
    record["layers"]["judgement"]["hard_triggers"] = json!(["weakens-safeguard"]);
    record["layers"]["floor"]["rules"] = rules(&["size", "footprint"]);
}

/// The reasons [`low`] refuses for without the exemption.
const LOW: [Reason; 3] = [Reason::LowConfidence, Reason::HardTrigger, Reason::FloorHit];

#[tokio::test]
async fn an_experimental_pr_lands_whatever_the_judgement_and_the_other_floor_rules_say() {
    type Edit = fn(&mut Value);
    let edits: [(&str, Edit); 5] = [
        ("a low score, a trigger and two hits", low),
        ("confidence 10", |record| {
            record["layers"]["judgement"]["confidence"] = json!(10);
        }),
        ("an unusable judgement", |record| {
            record["layers"]["judgement"]["status"] = json!("unusable");
            record["layers"]["judgement"]["confidence"] = Value::Null;
        }),
        ("a weakens-safeguard trigger", |record| {
            record["layers"]["judgement"]["hard_triggers"] = json!(["weakens-safeguard"]);
        }),
        ("the diff rules not evaluated", |record| {
            let floor = &mut record["layers"]["floor"];
            floor["not_evaluated"] = json!(["undeclared-files", "size"]);
            let kept = ["footprint", "checks", "review", "steers", "review-requests"];
            let mut kept_rules = rules(&["footprint"]);
            kept_rules
                .as_array_mut()
                .unwrap()
                .retain(|rule| kept.contains(&rule["rule"].as_str().unwrap()));
            floor["rules"] = kept_rules;
        }),
    ];
    for (name, edit) in edits {
        let (result, fake) = run_spec(&experimental(edit)).await;
        let report = result.unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(
            matches!(report.outcome, Outcome::Merged(_)),
            "{name}: {:?}",
            report.outcome
        );
        let approval = report.approval.expect("the approval is reported");
        assert_eq!(approval.review.author, login(KEEPER), "{name}");
        assert_eq!(approval.review.state, "APPROVED", "{name}");
        let bodies: Vec<String> = fake
            .writes()
            .into_iter()
            .filter_map(|write| match write {
                FakeWrite::ApproveReview { body, .. } | FakeWrite::PostComment { body, .. } => {
                    Some(body)
                }
                _ => None,
            })
            .collect();
        assert_eq!(bodies.len(), 2, "{name}: {bodies:?}");
        for body in bodies {
            assert!(body.contains("experimental exemption"), "{name}: {body}");
            assert!(body.contains(&record_url()), "{name}: {body}");
        }
    }
}

#[tokio::test]
async fn a_pr_that_is_not_wholly_experimental_gets_no_exemption() {
    let inside = changed("lab/a.rs", None);
    let cases = [
        (
            "one file outside",
            vec![inside.clone(), changed("crates/runner/src/lib.rs", None)],
        ),
        (
            "a rename out of the folder",
            vec![
                inside.clone(),
                changed("crates/runner/src/a.rs", Some("lab/a2.rs")),
            ],
        ),
        (
            "a rename into the folder",
            vec![inside, changed("lab/b.rs", Some("crates/runner/src/b.rs"))],
        ),
        ("a shared prefix", vec![changed("lab2/a.rs", None)]),
        ("another case", vec![changed("Lab/a.rs", None)]),
    ];
    for (name, files) in cases {
        let spec = Spec {
            files,
            ..experimental(low)
        };
        refuses(name, &spec, &LOW).await;
    }
    let unlisted = Spec {
        policy: policy(),
        ..experimental(low)
    };
    refuses("no listed folder", &unlisted, &LOW).await;
    let empty = Spec {
        files: Vec::new(),
        ..experimental(low)
    };
    let mut want = LOW.to_vec();
    want.push(Reason::NoChanges);
    refuses("no changed file", &empty, &want).await;
}

#[tokio::test]
async fn an_experimental_pr_still_answers_to_everything_else() {
    for rule in ["checks", "review", "steers", "review-requests"] {
        let hit = experimental(|record| record["layers"]["floor"]["rules"] = rules(&[rule]));
        refuses(&format!("a {rule} hit"), &hit, &[Reason::FloorHit]).await;
        let skipped =
            experimental(|record| record["layers"]["floor"]["not_evaluated"] = json!([rule]));
        refuses(
            &format!("{rule} not evaluated"),
            &skipped,
            &[Reason::FloorFailed],
        )
        .await;
        let missing = experimental(|record| {
            record["layers"]["floor"]["rules"]
                .as_array_mut()
                .unwrap()
                .retain(|row| row["rule"] != json!(rule));
        });
        refuses(
            &format!("{rule} without a result"),
            &missing,
            &[Reason::FloorFailed],
        )
        .await;
    }
    let unusable = experimental(|record| record["layers"]["floor"]["status"] = json!("unusable"));
    refuses("an unusable floor layer", &unusable, &[Reason::FloorFailed]).await;
    let head = experimental(|record| {
        record["subject"]["head"]["commit"] = json!("c".repeat(40));
    });
    refuses("another head", &head, &[Reason::RecordHead]).await;
    let mut failed = experimental(low);
    failed.runs[1].conclusion = Some("failure".to_owned());
    refuses("a failed CI run", &failed, &[Reason::RunNotSucceeded]).await;
    let held = Spec {
        comments: vec![comment(501, "zmij", false, "hold", "2026-11-23T11:00:00Z")],
        ..experimental(low)
    };
    refuses("a person's comment", &held, &[Reason::SteerOnJudgedPr]).await;
}

/// An exempt change of the protected file `lab/key/a`, whose record, changed by [`low`], lists the
/// waived `credentials` trigger and holds `verdicts`.
fn protected_experiment(verdicts: Value) -> Spec {
    let mut spec = experimental(|record| {
        low(record);
        let judgement = &mut record["layers"]["judgement"];
        judgement["hard_triggers"] = json!(["weakens-safeguard", "credentials"]);
        judgement["safety_verdicts"] = verdicts;
    });
    spec.policy.protected_paths.push("lab/key/**".to_owned());
    spec.files.push(changed("lab/key/a", None));
    spec
}

#[tokio::test]
async fn a_protected_file_in_an_experimental_folder_lands_only_with_a_safe_verdict() {
    for (name, verdicts) in [
        ("no verdict", json!([])),
        ("a verdict on another file", json!([safe(&["lab/a.rs"])])),
        ("an unsafe verdict", json!([unsafe_on(&["lab/key/a"])])),
        (
            "a safe and an unsafe verdict",
            json!([safe(&["lab/key/a"]), unsafe_on(&["lab/key/a"])]),
        ),
    ] {
        refuses(
            name,
            &protected_experiment(verdicts),
            &[Reason::SafetyVerdict],
        )
        .await;
    }
    // Nothing else of an exempt change's judgement counts, its other verdicts included.
    let covered = json!([safe(&["lab/key/a"]), unsafe_on(&["credentials"])]);
    let (result, _) = run_spec(&protected_experiment(covered)).await;
    let outcome = result.expect("the judged landing runs").outcome;
    assert!(matches!(outcome, Outcome::Merged(_)), "{outcome:?}");
}

#[tokio::test]
async fn a_dry_run_checks_everything_and_writes_nothing() {
    let (result, fake) = run_spec(&Spec {
        dry_run: true,
        ..passing()
    })
    .await;
    let report = result.unwrap();
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(fake.writes(), Vec::new());
    assert!(report.approval.is_none());
    assert_eq!(report.resolved.len(), 1, "the answered thread is counted");
    assert!(!fake.threads(&PrNumber(PR))[0].resolved);
    let failing = [
        (
            "confidence 79",
            with_record(|record| record["layers"]["judgement"]["confidence"] = json!(79)),
            Reason::LowConfidence,
        ),
        (
            "a steers hit",
            with_record(|record| record["layers"]["floor"]["rules"] = rules(&["steers"])),
            Reason::FloorHit,
        ),
        (
            "a weakens-safeguard trigger",
            with_record(|record| {
                record["layers"]["judgement"]["hard_triggers"] = json!(["weakens-safeguard"]);
            }),
            Reason::HardTrigger,
        ),
        (
            "a failed run",
            {
                let mut spec = passing();
                spec.runs[0].conclusion = Some("failure".to_owned());
                spec
            },
            Reason::RunNotSucceeded,
        ),
    ];
    for (name, spec, reason) in failing {
        refuses(
            &format!("dry run, {name}"),
            &Spec {
                dry_run: true,
                ..spec
            },
            &[reason],
        )
        .await;
    }
}

#[tokio::test]
async fn a_policy_the_base_config_does_not_give_is_refused() {
    let load = |text: &str| load_repo_config(text).unwrap();
    let policy = Policy::from_config(&load(REPO_CONFIG)).unwrap();
    assert_eq!(policy.threshold, 80);
    assert_eq!(policy.waived_hard_triggers, ["credentials"]);
    let shadow = REPO_CONFIG.replace("    mode: judged\n", "    mode: shadow\n");
    assert_eq!(
        Policy::from_config(&load(&shadow)),
        Err(PolicyError::NotJudged { mode: "shadow" })
    );
    let knob = "  landing:\n    mode: judged\n    threshold: 80\n";
    assert!(REPO_CONFIG.contains(knob));
    assert_eq!(
        Policy::from_config(&load(&REPO_CONFIG.replace(knob, ""))),
        Err(PolicyError::NoKnob)
    );
    let mut lines: Vec<&str> = REPO_CONFIG.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.trim_start().starts_with("protected_paths:"))
        .unwrap();
    let globs = lines[start + 1..]
        .iter()
        .take_while(|line| line.trim_start().starts_with("- "))
        .count();
    lines.drain(start..=start + globs);
    assert_eq!(
        Policy::from_config(&load(&(lines.join("\n") + "\n"))),
        Err(PolicyError::NoProtectedPaths)
    );
}

#[tokio::test]
async fn a_head_that_moves_after_the_writes_leaves_the_approval_reported() {
    // The head moves after the check pass's read, so the land operation's own read sees another
    // head: it refuses and merges nothing, and the report still carries the review and steer.
    let spec = passing();
    let fake = seed(&spec);
    let mut moved = fake.pull(&PrNumber(PR)).unwrap();
    moved.head = RevId("c".repeat(40));
    fake.script_reads(&PrNumber(PR), vec![FakeChange::Pull(Box::new(moved))]);
    let base = BranchName("master".to_owned());
    let keeper = login(KEEPER);
    let bee = login(BEE);
    let head = sha();
    let address = [ADDRESS];
    let merge = merge_row();
    let request = Request {
        repo: REPO,
        base: &base,
        required_ci: &spec.required_ci,
        pr: PrNumber(PR),
        sha: &head,
        issue: IssueNumber(PR),
        address: &address,
        review: &[],
        record: RECORD,
        policy: &spec.policy,
        keeper: &keeper,
        bee: &bee,
        merge: &merge,
        dry_run: false,
        retry_delay: Duration::ZERO,
        on_wait: OnWait(&|_| {}),
    };
    let tokens = HeldToken(Token::new(MERGE_TOKEN.to_owned(), u64::MAX));
    let report = approve_judged(&fake, &tokens, &request).await.unwrap();
    let Outcome::Refused(refusals) = &report.outcome else {
        panic!("{:?}", report.outcome);
    };
    assert!(
        refusals
            .iter()
            .any(|refusal| refusal.reason == Reason::HeadNotApproved),
        "{refusals:?}"
    );
    assert!(report.approval.is_some());
    assert!(
        !fake
            .writes()
            .iter()
            .any(|write| matches!(write, FakeWrite::Merge { .. }))
    );
}

#[test]
fn every_retired_case_has_its_test() {
    let source = include_str!("keeper_judged.rs");
    let names: BTreeSet<&str> = RETIRED_CASES.iter().map(|(name, _)| *name).collect();
    assert_eq!(names.len(), 64, "the retired cases are 64 distinct names");
    for (case, test) in RETIRED_CASES {
        assert!(
            source.contains(&format!("fn {test}(")),
            "{case}: no test {test} in keeper_judged.rs"
        );
    }
}

#[tokio::test]
async fn a_gates_only_head_is_refused_when_the_repository_requires_ci() {
    let spec = Spec {
        required_ci: vec!["ci".to_owned()],
        ..passing()
    };
    refuses(
        "a gates-only head when ci is required",
        &spec,
        &[Reason::NoRequiredCiCheck],
    )
    .await;
}

/// The keeper's own `mintswarm/landing` run on the head, completed with `conclusion`.
fn keeper_landing(conclusion: &str) -> CheckRun {
    CheckRun {
        id: 40,
        name: LANDING_CHECK.to_owned(),
        status: "completed".to_owned(),
        conclusion: Some(conclusion.to_owned()),
        app: Some("mintswarm-dev-keeper".to_owned()),
        suite: Some(41),
    }
}

#[tokio::test]
async fn a_judged_landing_on_a_head_with_keeper_success_posts_nothing() {
    let mut spec = passing();
    spec.runs.push(keeper_landing("success"));
    let (result, fake) = run_spec(&spec).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn a_judged_landing_without_a_keeper_run_posts_success_before_the_merge() {
    let (result, fake) = run_spec(&passing()).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    let posts = fake.posted_check_runs();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].state, CheckRunState::Success);
    assert_eq!(posts[0].name, LANDING_CHECK);
    let merge = fake
        .writes()
        .iter()
        .position(|write| matches!(write, FakeWrite::Merge { .. }))
        .expect("a merge call");
    assert!(posts[0].writes_before <= merge);
}
