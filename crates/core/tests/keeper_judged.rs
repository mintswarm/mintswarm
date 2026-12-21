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
//! dry run; the old usage refusal is the policy the base config must give before anything is
//! read; and no floor hit is waived, so the old pass of a `require-human-components` hit refuses.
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
    PullDetail, Review, ReviewComment, ReviewThread,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CheckRunState, Token};
use mintswarm_rules::binding::digest;
use serde_json::{Value, json};

const REPO: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const MERGE_TOKEN: &str = "ghs_MergeT0kenForTheKeeper";
const PR: u64 = 90;
/// The issue the pull request is for.
const ISSUE: u64 = 47;
/// The landing decision record's artefact number on the issue.
const RECORD: u64 = 7;
/// The address artefact that answers finding F1 fixed.
const ADDRESS: u64 = 11;
/// When the plan was approved.
const APPROVED_AT: &str = "2026-11-20T09:00:00Z";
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
        "each_refusal_writes_nothing",
    ),
    (
        "landing waived credentials trigger passes",
        "waived_hard_triggers_pass",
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
    format!("https://github.com/{REPO}/issues/{ISSUE}/artifacts/{RECORD}")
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

/// A comment on the issue.
fn on_issue(id: u64, author: &str, bot: bool, body: &str, at: &str) -> Comment {
    Comment {
        url: format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{id}"),
        ..comment(id, author, bot, body, at)
    }
}

/// The keeper's record of the plan's approval, made at `at`.
fn plan_approved(at: &str) -> Comment {
    let body =
        format!("<!-- mintswarm: plan approved -->\n{STEER}\n\n**Plan approved** by `zmij`.");
    on_issue(300, KEEPER, true, &body, at)
}

/// An inline review comment by `author`.
fn inline(id: u64, author: &str, body: &str, at: &str) -> ReviewComment {
    ReviewComment {
        id,
        review: None,
        author: login(author),
        author_is_bot: false,
        body: body.to_owned(),
        created_at: at.to_owned(),
        updated_at: at.to_owned(),
        url: format!("https://github.com/{REPO}/pull/{PR}#discussion_r{id}"),
    }
}

/// A review by `author` in `state`.
fn review(id: u64, author: &str, state: &str, body: &str, at: &str) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: Some(at.to_owned()),
        commit: Some(sha()),
        url: format!("https://github.com/{REPO}/pull/{PR}#pullrequestreview-{id}"),
        author_is_bot: false,
        body: body.to_owned(),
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
        "size",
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
            "issue": ISSUE,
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
                "approver": "maintainer", "approved_at": APPROVED_AT,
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
    /// Its inline review comments.
    inline: Vec<ReviewComment>,
    /// Its reviews.
    reviews: Vec<Review>,
    /// The issue's comments.
    on_issue: Vec<Comment>,
    /// Whether a person's thread on the pull request is open, beside the bee's answered one.
    open_thread: bool,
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
        inline: Vec::new(),
        reviews: Vec::new(),
        on_issue: vec![plan_approved(APPROVED_AT)],
        open_thread: false,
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
    for number in [PR, ISSUE] {
        fake.add_issue(Issue {
            number: IssueNumber(number),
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
    }
    fake.add_artifact(
        &IssueNumber(ISSUE),
        RECORD,
        Artifact {
            name: "Decision 90 r1".to_owned(),
            body: spec.record.clone(),
        },
    );
    fake.add_artifact(
        &IssueNumber(ISSUE),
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
        branch: BranchName(format!("mintswarm/{ISSUE}-judged-land")),
        head: sha(),
        head_repo: Some(REPO.to_owned()),
        labels: vec!["mintswarm".to_owned()],
        mergeable: Some(true),
        mergeable_state: Some("blocked".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: Some(login(BEE)),
        body: format!("Implements it.\n\nCloses #{ISSUE}\n"),
        created_at: "2026-11-23T10:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    });
    fake.set_reviews(&pr, spec.reviews.clone());
    fake.set_review_comments(&pr, spec.inline.clone());
    let thread = |id: &str, resolved: bool, author: &str, body: &str| ReviewThread {
        id: id.to_owned(),
        resolved,
        first_author: Some(login(author)),
        first_body: Some(body.to_owned()),
        later_authors: Vec::new(),
    };
    fake.set_review_threads(
        &pr,
        vec![
            thread(
                "T1",
                false,
                "mintswarm-dev-bee",
                "🟠 **F1 · major** (round 1): It breaks.",
            ),
            thread("T2", !spec.open_thread, "zmij", "Not here."),
        ],
    );
    fake.set_changed_files(&pr, spec.files.clone());
    fake.set_check_runs(&sha(), spec.runs.clone());
    fake.set_check_suites(&sha(), spec.suites.clone());
    fake.set_statuses(&sha(), spec.statuses.clone());
    for comment in &spec.comments {
        fake.add_comment(&IssueNumber(PR), comment.clone());
    }
    for comment in &spec.on_issue {
        fake.add_comment(&IssueNumber(ISSUE), comment.clone());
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
    run_on(seed(spec), spec).await
}

/// Runs the judged landing `spec` asks for on `fake`.
async fn run_on(
    fake: FakeTracker,
    spec: &Spec,
) -> (Result<Report, LandError<FakeTrackerError>>, FakeTracker) {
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
        issue: IssueNumber(ISSUE),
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
async fn waived_hard_triggers_pass() {
    let cases = [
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
        &[Reason::RecordTool, Reason::SteerOnJudgedPr],
    );
    add(
        "confidence true",
        with_record(|record| record["layers"]["judgement"]["confidence"] = json!(true)),
        &[Reason::RecordTool, Reason::SteerOnJudgedPr],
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
    for hit in ["footprint", "size", "checks", "review", "review-requests"] {
        add(
            &format!("a {hit} hit"),
            with_record(|record| record["layers"]["floor"]["rules"] = rules(&[hit])),
            &[Reason::FloorHit],
        );
    }
    add(
        "a steers hit and no recorded steer",
        with_record(|record| record["layers"]["floor"]["rules"] = rules(&["steers"])),
        &[Reason::FloorHit, Reason::SteerOnJudgedPr],
    );
    // a record of an older floor, whose hits on rules the floor no longer has still count
    for hit in [
        "require-human-paths",
        "require-human-components",
        "undeclared-files",
        "undeclared-new-files",
        "protected",
    ] {
        add(
            &format!("an old record's {hit} hit"),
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
        "five refusals",
        &spec,
        &[
            Reason::LowConfidence,
            Reason::FloorHit,
            Reason::SteerOnJudgedPr,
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
        &[
            Reason::RecordTool,
            Reason::SafetyVerdict,
            Reason::SteerOnJudgedPr,
        ],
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
        ("the diff rule not evaluated", |record| {
            let floor = &mut record["layers"]["floor"];
            floor["not_evaluated"] = json!(["size"]);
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
        let mut want = vec![Reason::FloorHit];
        if rule == "steers" {
            want.push(Reason::SteerOnJudgedPr);
        }
        refuses(&format!("a {rule} hit"), &hit, &want).await;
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

// --- the steers given after the plan's approval ---------------------------------------------

/// The steer at `url` with `body`, and `state` for a review, as the record lists it.
fn judged_steer(url: &str, body: &str, state: Option<&str>) -> Value {
    let mut steer = json!({
        "url": url, "author": "zmij", "time": "2026-11-23T11:00:00Z", "edited_at": null,
        "trusted": true, "sha256": digest(body.as_bytes()),
    });
    if let Some(state) = state {
        steer["state"] = json!(state);
    }
    steer
}

/// The URL, the text and the review state of every steer of `spec` a landing judge would be given.
fn live(spec: &Spec) -> Vec<(String, String, Option<String>)> {
    let comments = spec.comments.iter().chain(&spec.on_issue);
    let mut found: Vec<_> = comments
        .filter(|item| item.id != 300)
        .map(|item| (item.url.clone(), item.body.clone(), None))
        .collect();
    let inline = spec.inline.iter();
    found.extend(inline.map(|item| (item.url.clone(), item.body.clone(), None)));
    let reviews = spec.reviews.iter();
    found.extend(reviews.map(|item| {
        (
            item.url.clone(),
            item.body.clone(),
            Some(item.state.clone()),
        )
    }));
    found
}

/// `spec` with its record listing every live steer, hit by the `steers` rule when `hit`, and one
/// verdict of `result` on each.
fn answered(mut spec: Spec, hit: bool, result: &str) -> Spec {
    let found = live(&spec);
    let mut record: Value = serde_json::from_str(&spec.record).unwrap();
    record["inputs"]["steers"] = found
        .iter()
        .map(|(url, body, state)| judged_steer(url, body, state.as_deref()))
        .collect();
    record["layers"]["judgement"]["steer_verdicts"] = found
        .iter()
        .map(|(url, ..)| json!({"steer": url, "result": result, "evidence": "a.rs:3"}))
        .collect();
    if hit {
        for rule in record["layers"]["floor"]["rules"].as_array_mut().unwrap() {
            if rule["rule"] == json!("steers") {
                rule["result"] = json!("hit");
                rule["reasons"] = found.iter().map(|(url, ..)| json!(url)).collect();
            }
        }
    }
    spec.record = record.to_string();
    spec
}

/// `spec` with its record changed by `edit`.
fn edited(mut spec: Spec, edit: impl FnOnce(&mut Value)) -> Spec {
    let mut record: Value = serde_json::from_str(&spec.record).unwrap();
    edit(&mut record);
    spec.record = record.to_string();
    spec
}

const LATER: &str = "2026-11-23T11:00:00Z";
const ASK: &str = "Rename the flag, please.";

/// One steer of each kind: a comment, an inline comment and a review on the pull request, and a
/// comment on the issue, each added to `base`.
fn steer_kinds(base: &Spec) -> Vec<(&'static str, Spec)> {
    let with = |edit: &dyn Fn(&mut Spec)| {
        let mut spec = base.clone();
        edit(&mut spec);
        spec
    };
    vec![
        (
            "a comment",
            with(&|spec| spec.comments.push(comment(501, "zmij", false, ASK, LATER))),
        ),
        (
            "a steer the keeper relayed",
            with(&|spec| {
                let body = format!("{STEER}\n{ASK}");
                spec.comments.push(comment(502, KEEPER, true, &body, LATER));
            }),
        ),
        (
            "an inline comment",
            with(&|spec| spec.inline.push(inline(601, "zmij", ASK, LATER))),
        ),
        (
            "a review",
            with(&|spec| {
                spec.reviews
                    .push(review(701, "zmij", "COMMENTED", ASK, LATER));
            }),
        ),
        (
            "an issue comment",
            with(&|spec| spec.on_issue.push(on_issue(801, "zmij", false, ASK, LATER))),
        ),
    ]
}

#[tokio::test]
async fn followed_steers_land_wherever_they_were_given() {
    for (base, exempt) in [(passing(), false), (experimental(low), true)] {
        for (name, spec) in steer_kinds(&base) {
            let (result, fake) = run_spec(&answered(spec, true, "followed")).await;
            let outcome = result.expect("the judged landing runs").outcome;
            assert!(
                matches!(outcome, Outcome::Merged(_)),
                "{name}, exempt {exempt}: {outcome:?}"
            );
            assert!(
                fake.writes()
                    .iter()
                    .any(|w| matches!(w, FakeWrite::Merge { .. }))
            );
        }
    }
    // a steer whose thread a person has not resolved still stops the landing
    let mut open = passing();
    open.inline.push(inline(601, "zmij", ASK, LATER));
    open.open_thread = true;
    refuses(
        "a followed inline comment in an open thread",
        &answered(open, true, "followed"),
        &[Reason::UnresolvedThreads],
    )
    .await;
    // a plan rejected once, and steered, before it was approved
    let mut earlier = passing();
    earlier.on_issue.extend([
        on_issue(290, "zmij", false, "reject", "2026-11-19T09:00:00Z"),
        on_issue(
            291,
            KEEPER,
            true,
            &format!("<!-- mintswarm: plan rejected -->\n{STEER}\n\nNo."),
            "2026-11-19T09:00:05Z",
        ),
    ]);
    let (result, _) = run_spec(&earlier).await;
    let outcome = result.expect("the judged landing runs").outcome;
    assert!(matches!(outcome, Outcome::Merged(_)), "{outcome:?}");
}

#[tokio::test]
async fn a_steer_that_is_not_settled_never_lands() {
    const ELSEWHERE: &str = "https://github.com/mintswarm/mintswarm/pull/90#issuecomment-999";
    for (base, exempt) in [(passing(), false), (experimental(low), true)] {
        let mut asked = base.clone();
        asked.comments.push(comment(501, "zmij", false, ASK, LATER));
        for hit in [true, false] {
            let mut want = vec![Reason::SteerOnJudgedPr];
            if hit {
                want.push(Reason::FloorHit);
            }
            let label = |name: &str| format!("{name}, hit {hit}, exempt {exempt}");
            for result in ["not_followed", "for_a_person"] {
                refuses(&label(result), &answered(asked.clone(), hit, result), &want).await;
            }
            let silent = edited(answered(asked.clone(), hit, "followed"), |record| {
                record["layers"]["judgement"]["steer_verdicts"] = json!([]);
            });
            refuses(&label("no verdict"), &silent, &want).await;
            for result in ["followed", "not_followed", "for_a_person"] {
                let unlisted = edited(answered(asked.clone(), hit, "followed"), |record| {
                    record["layers"]["judgement"]["steer_verdicts"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({"steer": ELSEWHERE, "result": result, "evidence": "x"}));
                });
                refuses(
                    &label(&format!("{result} on another URL")),
                    &unlisted,
                    &want,
                )
                .await;
            }
            let unusable = edited(answered(asked.clone(), hit, "followed"), |record| {
                record["layers"]["judgement"]["status"] = json!("unusable");
            });
            let mut with_confidence = want.clone();
            if !exempt {
                with_confidence.push(Reason::LowConfidence);
            }
            refuses(&label("an unusable judgement"), &unusable, &with_confidence).await;
            // a record that names no steer: its verdict is on none, and the live one is unread
            let unrecorded = edited(answered(asked.clone(), hit, "followed"), |record| {
                record["inputs"].as_object_mut().unwrap().remove("steers");
            });
            refuses(&label("a record without steers"), &unrecorded, &want).await;
        }
        // a verdict without any steer, and without a hit
        for result in ["followed", "not_followed", "for_a_person"] {
            let alone = edited(base.clone(), |record| {
                record["layers"]["judgement"]["steer_verdicts"] =
                    json!([{"steer": ELSEWHERE, "result": result, "evidence": "x"}]);
            });
            let name = format!("{result} without a steer, exempt {exempt}");
            refuses(&name, &alone, &[Reason::SteerOnJudgedPr]).await;
        }
    }
}

#[tokio::test]
async fn a_steer_the_judge_did_not_read_as_it_stands_never_lands() {
    for (name, spec) in steer_kinds(&passing()) {
        // it arrived after the record
        refuses(&format!("{name}, new"), &spec, &[Reason::SteerOnJudgedPr]).await;
        // it was edited after the record
        let mut later = answered(spec, true, "followed");
        for item in later.comments.iter_mut().chain(&mut later.on_issue) {
            if item.id != 300 {
                item.body.push_str(" And the test.");
            }
        }
        for item in &mut later.inline {
            item.body.push_str(" And the test.");
        }
        for item in &mut later.reviews {
            item.body.push_str(" And the test.");
        }
        refuses(
            &format!("{name}, edited"),
            &later,
            &[Reason::SteerOnJudgedPr],
        )
        .await;
    }
    // on the issue: an older comment edited since, a comment in the approval's own second, a new
    // plan approval, and an edited record of the approval
    let mut old = on_issue(310, "zmij", false, ASK, "2026-11-19T09:00:00Z");
    let mut unread = passing();
    unread.on_issue.push(old.clone());
    let (result, _) = run_spec(&unread).await;
    assert!(
        matches!(result.unwrap().outcome, Outcome::Merged(_)),
        "an old comment"
    );
    old.updated_at = LATER.to_owned();
    let second = on_issue(311, "zmij", false, ASK, APPROVED_AT);
    let again = plan_approved(LATER);
    let mut record = plan_approved(APPROVED_AT);
    record.updated_at = LATER.to_owned();
    for (name, comments) in [
        (
            "an old comment edited later",
            vec![plan_approved(APPROVED_AT), old],
        ),
        (
            "a comment in the same second",
            vec![plan_approved(APPROVED_AT), second],
        ),
        ("a later plan approval", vec![again]),
        ("an edited approval record", vec![record]),
    ] {
        let spec = Spec {
            on_issue: comments,
            ..passing()
        };
        refuses(name, &spec, &[Reason::SteerOnJudgedPr]).await;
    }
    for approved_at in [Value::Null, json!("yesterday")] {
        let spec = with_record(|record| {
            record["inputs"]["approval"]["approved_at"] = approved_at;
        });
        refuses(
            "no readable approval time",
            &spec,
            &[Reason::SteerOnJudgedPr],
        )
        .await;
    }
}

#[tokio::test]
async fn a_withdrawal_never_lands_whatever_its_verdict() {
    let rejection = format!("<!-- mintswarm: plan rejected -->\n{STEER}\n\nNo.");
    for body in [
        "reject",
        "reject the plan\nIt drops the guard.",
        rejection.as_str(),
    ] {
        let bot = body.starts_with('<');
        let author = if bot { KEEPER } else { "zmij" };
        let mut on_pr = passing();
        on_pr.comments.push(comment(501, author, bot, body, LATER));
        let mut issue = passing();
        issue.on_issue.push(on_issue(801, author, bot, body, LATER));
        for (place, spec) in [("PR", on_pr), ("issue", issue)] {
            refuses(
                &format!("{body:?} on the {place}"),
                &answered(spec, true, "followed"),
                &[Reason::SteerOnJudgedPr],
            )
            .await;
        }
    }
    let requested = review(701, "zmij", "CHANGES_REQUESTED", "", "2026-11-23T10:30:00Z");
    let mut open = passing();
    open.reviews = vec![
        requested.clone(),
        review(702, "zmij", "COMMENTED", "Hm.", LATER),
    ];
    refuses(
        "an open request for changes",
        &answered(open, true, "followed"),
        &[Reason::SteerOnJudgedPr],
    )
    .await;
    let mut approved = passing();
    approved.reviews = vec![requested, review(702, "zmij", "APPROVED", "", LATER)];
    let (result, _) = run_spec(&answered(approved, true, "followed")).await;
    let outcome = result.expect("the judged landing runs").outcome;
    assert!(matches!(outcome, Outcome::Merged(_)), "{outcome:?}");
}

/// Runs the judged landing of `first`, which turns into `late` after the read pass `pass`: after 1
/// the guards after the approval see it, after 2 the last check right before the merge does. It
/// must refuse with [`Reason::SteerOnJudgedPr`] once the approval is posted, and merge nothing.
async fn stops_after_pass(name: &str, first: &Spec, late: &Spec, pass: u8) {
    // each read pass reads every listing once
    let listings = |spec: &Spec| {
        vec![
            FakeChange::Comments(spec.comments.clone()),
            FakeChange::ReviewComments(spec.inline.clone()),
            FakeChange::Reviews(spec.reviews.clone()),
        ]
    };
    let on_issue = |spec: &Spec| vec![FakeChange::Comments(spec.on_issue.clone())];
    let fake = seed(first);
    let (pr, issue) = (PrNumber(PR), PrNumber(ISSUE));
    // the approval steer is posted between the passes and stays on the PR
    let mut with_approval = late.clone();
    with_approval.comments.push(own_approval());
    if pass == 1 {
        fake.script_reads(&pr, listings(late));
    } else {
        fake.script_reads(&pr, listings(first));
        fake.script_reads(&issue, on_issue(first));
        fake.script_reads(&pr, listings(&with_approval));
    }
    fake.script_reads(&issue, on_issue(late));
    let (result, fake) = run_on(fake, first).await;
    let report = result.expect("the judged landing runs");
    let Outcome::Refused(refusals) = &report.outcome else {
        panic!("{name}, pass {pass}: {:?}", report.outcome);
    };
    assert!(
        refusals.iter().any(|r| r.reason == Reason::SteerOnJudgedPr),
        "{name}, pass {pass}: {refusals:?}"
    );
    assert!(report.approval.is_some(), "{name}, pass {pass}");
    assert!(
        !fake
            .writes()
            .iter()
            .any(|w| matches!(w, FakeWrite::Merge { .. })),
        "{name}, pass {pass}"
    );
}

/// The approval steer of the head that a judged run posts.
fn own_approval() -> Comment {
    let body = steer_body(&sha(), &policy(), false, &record_url());
    comment(900, KEEPER, true, &body, "2026-11-23T12:00:00Z")
}

#[tokio::test]
async fn a_steer_between_the_approval_and_the_merge_stops_the_merge() {
    for (name, late) in steer_kinds(&passing()) {
        for pass in [1, 2] {
            stops_after_pass(name, &passing(), &late, pass).await;
        }
    }
}

#[tokio::test]
async fn a_steer_taken_back_after_the_judge_read_it_never_lands() {
    let mut taken_back: Vec<(String, Spec, Spec)> = steer_kinds(&passing())
        .into_iter()
        .map(|(name, spec)| {
            let first = answered(spec, true, "followed");
            let late = Spec {
                record: first.record.clone(),
                ..passing()
            };
            (format!("{name}, deleted"), first, late)
        })
        .collect();
    for (state, body) in [
        ("APPROVED", ""),
        ("APPROVED", ASK),
        ("CHANGES_REQUESTED", ASK),
    ] {
        let mut spec = passing();
        spec.reviews.push(review(701, "zmij", state, body, LATER));
        let first = answered(spec, true, "followed");
        let mut late = first.clone();
        "DISMISSED".clone_into(&mut late.reviews[0].state);
        taken_back.push((format!("a review {state} {body:?}, dismissed"), first, late));
    }
    // deleted on the pull request and written again on the issue
    let mut spec = passing();
    spec.comments.push(comment(501, "zmij", false, ASK, LATER));
    let first = answered(spec, true, "followed");
    let mut late = first.clone();
    late.comments.clear();
    late.on_issue.push(on_issue(501, "zmij", false, ASK, LATER));
    taken_back.push(("a comment moved to the issue".to_owned(), first, late));
    for (name, first, late) in taken_back {
        refuses(&name, &late, &[Reason::SteerOnJudgedPr]).await;
        // a request for changes refuses the landing before the first write
        if !name.contains("CHANGES_REQUESTED") {
            for pass in [1, 2] {
                stops_after_pass(&name, &first, &late, pass).await;
            }
        }
    }
}

#[tokio::test]
async fn the_keepers_own_steers_in_the_record_are_not_gone() {
    // facts read after an earlier judged run list its approval steer
    let mut again = passing();
    again.comments.push(own_approval());
    let again = answered(again, true, "followed");
    let (result, _) = run_spec(&again).await;
    let outcome = result.expect("the judged landing runs").outcome;
    assert!(matches!(outcome, Outcome::Merged(_)), "{outcome:?}");
    // once it is deleted the record lists a steer that is there no more
    let deleted = Spec {
        comments: Vec::new(),
        ..again
    };
    refuses("a deleted approval", &deleted, &[Reason::SteerOnJudgedPr]).await;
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
            vec![Reason::LowConfidence],
        ),
        (
            "a steers hit",
            with_record(|record| record["layers"]["floor"]["rules"] = rules(&["steers"])),
            vec![Reason::FloorHit, Reason::SteerOnJudgedPr],
        ),
        (
            "a weakens-safeguard trigger",
            with_record(|record| {
                record["layers"]["judgement"]["hard_triggers"] = json!(["weakens-safeguard"]);
            }),
            vec![Reason::HardTrigger],
        ),
        (
            "a failed run",
            {
                let mut spec = passing();
                spec.runs[0].conclusion = Some("failure".to_owned());
                spec
            },
            vec![Reason::RunNotSucceeded],
        ),
    ];
    for (name, spec, reasons) in failing {
        refuses(
            &format!("dry run, {name}"),
            &Spec {
                dry_run: true,
                ..spec
            },
            &reasons,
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
        issue: IssueNumber(ISSUE),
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
