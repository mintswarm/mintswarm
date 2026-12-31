//! The keeper's land operation against the fake tracker: every case the retired Python landing
//! script's selftest checked, the cases of `resolve-threads.sh`, and the thread resolution the
//! maintainer's decision on #876 adds. Cases check reason classes and the writes the fake
//! recorded, never another program's wording; they also pin the operation's own detail sentences
//! where a sentence carries a count, such as how many threads are unresolved.
//!
//! Where each retired case went:
//!
//! - The landing script's two sections of `.mintswarm/dogfood/github/selftest.sh`, plain and
//!   `--glossary`: each `check "..."` that ran the script on a fixture is the row of
//!   [`land_py_cases`] or [`glossary_cases`] whose name is the check's name (its `refused: `
//!   prefix dropped, and the script's name written `the land operation`), or the test named
//!   after it below. The pull-read counts ("after reading pulls/100 six times", "it
//!   read pulls/90 three times", the comments, reviews, inline comments, check runs and statuses
//!   read twice) are the scripted reads of [`changes_during_the_checks_refuse`], which apply only
//!   when the operation reads again. "the check runs and review threads were read over more
//!   than one page", "it asked for the commit's check suites" and "having read pulls/147/comments
//!   over every page" are the GitHub reads' own paging tests (`crates/github/tests/pr_reads.rs`).
//! - The token and config checks ("exactly one access token was minted", the permissions asked
//!   for, the keeper's key and store, every gh call with the keeper's token, the token in no argv
//!   or output, each keeper and bee config refusal, merge.apps at `--base`, a `--base` naming no
//!   revision, no `--base`, a bad or short sha, PR 0, no `--sha`, without `--issue` outside
//!   `--glossary`, "and none of them minted a token", "TMPDIR is empty after" the script, "steers
//!   are read by the keeper config's login" and the kill switch's exit) are in
//!   `crates/server/tests/land.rs`, which runs `mintswarm-server tool land` against the scripted
//!   GitHub; the kill switch's refusal is [`the_kill_switch_refuses_and_merges_nothing`] here.
//! - The facts cases (`pr_merged` and the root of a `Closes #N` PR, a `Refs #N` PR, `--dry-run`
//!   and `--glossary` recording nothing, a failing first call): the wrappers record the facts now
//!   from the subcommand's `merged_at:` and `closes:` lines, which
//!   [`a_merge_reads_back_merged_at_and_what_it_closes`] and the server's output test cover.
//! - "another repository and a work branch other than master": `dev_land` and `dev_refused` are
//!   [`another_repository_and_its_work_branch`]; its base refusal and the conflict naming
//!   `develop` are rows there; the foreign and the case-folded head repository are
//!   [`the_head_repository_is_this_one_ignoring_ascii_case`]; `dev_glossary` and
//!   `dev_glossary_refused` (a Source of `acme/widgets` passed, one of another repository
//!   refused) are [`a_glossary_source_names_this_repository`]; an empty or malformed
//!   `MSW_REPO` is now the subcommand's `--repo` argument, refused in
//!   `crates/server/tests/land.rs`.
//! - "an App rename is a slug edit": the renamed slug against merge.apps at `--base` is in
//!   `crates/server/tests/land.rs`.
//! - `test_resolve_threads` of `.claude/skills/msw-judged-land/selftest.py`: each case is the
//!   test of its name under "resolve-threads" below.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::time::Duration;

use mintswarm_config::{ActionTrust, People};
use mintswarm_core::keeper::checks::{Reason, Refusal};
use mintswarm_core::keeper::land::{
    HEAD_BRANCH_RETRIES, HeadBranch, HeldToken, LandError, Mode, Outcome, Report, Request, closes,
    land,
};
use mintswarm_core::keeper::landing_success::OnWait;
use mintswarm_core::keeper::skipped::LANDING_CHECK;
use mintswarm_core::testing::tracker::{
    FakeCall, FakeChange, FakeMerge, FakeTracker, FakeTrackerError, FakeWrite,
};
use mintswarm_domain::cla::{CommitIdentity, PrCommit};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::{
    Artifact, ChangedFile, CheckRun, CheckState, CheckSuite, CombinedStatus, Comment, Issue, Login,
    Merged, PullDetail, RepoRole, Review, ReviewComment, ReviewThread,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{CheckRunContent, CheckRunState, Token};

const REPO: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
/// The keeper's App slug, the one App of the `merge` row.
const KEEPER_APP: &str = "mintswarm-dev-keeper";
/// The keeper check the `merge` row requires.
const CLA: &str = "mintswarm/cla";
const BEE: &str = "mintswarm-dev-bee[bot]";
const MERGE_TOKEN: &str = "ghs_MergeT0kenForTheKeeper";
const PR: u64 = 90;
const GLOSSARY_PR: u64 = 170;
/// The issue the glossary sources are on.
const SOURCE_ISSUE: u64 = 7;
const OPENED: &str = "2026-11-23T10:00:00Z";
const EARLIER: &str = "2026-11-23T11:00:00Z";
const APPROVED: &str = "2026-11-23T12:00:00Z";
const LATER: &str = "2026-11-23T12:05:00Z";
const STEER: &str = "<!-- mintswarm: steer -->";
const APPROVAL: &str = "<!-- mintswarm: steer approval -->";
/// The record `tool approval-record` prints, a copy of the rules crate's approval-record fixture.
const RECORD: &str = include_str!("fixtures/approval-record/record.md");

fn sha() -> RevId {
    RevId("a".repeat(40))
}

fn other_sha() -> RevId {
    RevId("c".repeat(40))
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn is_bot(name: &str) -> bool {
    name.ends_with("[bot]")
}

fn comment(id: u64, author: &str, body: &str, created: &str, updated: &str) -> Comment {
    Comment {
        id,
        author: login(author),
        author_is_bot: is_bot(author),
        body: body.to_owned(),
        created_at: created.to_owned(),
        updated_at: updated.to_owned(),
        url: format!("https://github.com/{REPO}/issues/{PR}#issuecomment-{id}"),
    }
}

fn inline(id: u64, author: &str, body: &str, created: &str, updated: &str) -> ReviewComment {
    ReviewComment {
        id,
        review: None,
        author: login(author),
        author_is_bot: is_bot(author),
        body: body.to_owned(),
        created_at: created.to_owned(),
        updated_at: updated.to_owned(),
        url: String::new(),
    }
}

fn review(id: u64, author: &str, state: &str, submitted: Option<&str>, body: &str) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: submitted.map(str::to_owned),
        commit: Some(sha()),
        url: String::new(),
        author_is_bot: is_bot(author),
        body: body.to_owned(),
    }
}

fn approval_body(head: &RevId) -> String {
    format!(
        "{STEER}\n{APPROVAL}\nApproved head: {}\n> Approve\n\n_{APPROVED}_\n",
        head.0
    )
}

fn approval(id: u64, created: &str) -> Comment {
    comment(id, KEEPER, &approval_body(&sha()), created, created)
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

fn suite(id: u64, app: &str, runs: u64) -> CheckSuite {
    CheckSuite {
        id,
        app: Some(app.to_owned()),
        status: Some("completed".to_owned()),
        conclusion: Some("success".to_owned()),
        latest_check_runs_count: runs,
    }
}

fn thread(id: &str, resolved: bool, body: Option<&str>) -> ReviewThread {
    ReviewThread {
        id: id.to_owned(),
        resolved,
        // GraphQL names the App without its `[bot]` suffix.
        first_author: body.map(|_| login("mintswarm-dev-bee")),
        first_body: body.map(str::to_owned),
        later_authors: Vec::new(),
    }
}

/// How a spec lands.
#[derive(Clone, Debug)]
enum SpecMode {
    Issue {
        issue: u64,
        address: Vec<u64>,
        review: Vec<u64>,
    },
    /// A glossary PR; `issue_sources` false for a repository that is a source tracker's.
    Glossary { issue_sources: bool },
}

/// Everything the fake is seeded with, and the request.
#[derive(Clone, Debug)]
struct Spec {
    repo: String,
    base: String,
    /// The repository's required CI check names.
    required_ci: Vec<String>,
    pull: PullDetail,
    mode: SpecMode,
    runs: Vec<CheckRun>,
    suites: Vec<CheckSuite>,
    statuses: CombinedStatus,
    threads: Vec<ReviewThread>,
    comments: Vec<Comment>,
    inline: Vec<ReviewComment>,
    reviews: Vec<Review>,
    files: Vec<ChangedFile>,
    sources: Vec<Comment>,
    roles: Vec<(Login, RepoRole)>,
    failing_permissions: Vec<Login>,
    artifacts: Vec<(u64, String)>,
    changes: Vec<FakeChange>,
    merges: Vec<FakeMerge>,
    keeper: String,
    /// The `merge` row of `tracker.actions`.
    merge: ActionTrust,
    dry_run: bool,
}

/// The `merge` row the base config gives: the keeper's App, requiring `mintswarm/cla`.
fn merge_row() -> ActionTrust {
    ActionTrust {
        people: People::None,
        apps: vec![KEEPER_APP.to_owned()],
        required_checks: vec![CLA.to_owned()],
    }
}

/// A factory pull request that passes every guard, approved at its head by the keeper's steer.
fn passing() -> Spec {
    Spec {
        repo: REPO.to_owned(),
        base: "master".to_owned(),
        required_ci: ProjectSetup::new(BranchName("master".to_owned()))
            .expect("a setup")
            .required_ci(),
        pull: PullDetail {
            number: PrNumber(PR),
            url: format!("https://github.com/{REPO}/pull/{PR}"),
            title: format!("feat(agents): land {PR}"),
            state: "open".to_owned(),
            draft: false,
            base: BranchName("master".to_owned()),
            branch: BranchName(format!("mintswarm/{PR}-keeper-land")),
            head: sha(),
            head_repo: Some(REPO.to_owned()),
            labels: vec!["mintswarm".to_owned()],
            mergeable: Some(true),
            mergeable_state: Some("clean".to_owned()),
            merged: false,
            merge_commit: None,
            changed_files: 1,
            author: Some(login(BEE)),
            body: format!("Implements it.\n\nCloses #{PR}\n"),
            created_at: OPENED.to_owned(),
            merged_at: None,
            merged_by: None,
            updated_at: None,
            closed_at: None,
        },
        mode: SpecMode::Issue {
            issue: PR,
            address: Vec::new(),
            review: Vec::new(),
        },
        runs: vec![
            run(1, "gates", Some(7)),
            run(2, "gates (ubuntu)", Some(7)),
            run(3, "gates (macos)", Some(7)),
        ],
        suites: vec![suite(7, "github-actions", 3)],
        statuses: CombinedStatus {
            state: "success".to_owned(),
            total_count: 1,
            statuses: vec![CheckState {
                name: "ci/legacy".to_owned(),
                conclusion: Some("success".to_owned()),
                source: "status".to_owned(),
                app: None,
            }],
        },
        threads: vec![thread("T0", true, None)],
        comments: vec![approval(500, APPROVED)],
        inline: Vec::new(),
        reviews: Vec::new(),
        files: Vec::new(),
        sources: Vec::new(),
        roles: Vec::new(),
        failing_permissions: Vec::new(),
        artifacts: Vec::new(),
        changes: Vec::new(),
        merges: Vec::new(),
        keeper: KEEPER.to_owned(),
        merge: merge_row(),
        dry_run: false,
    }
}

/// A record's body as the keeper posts it, of `kind` (`plan`), with a digest line of `digest`
/// (`Plan`), or none for an empty one.
fn record(kind: &str, title: &str, digest: &str) -> String {
    let line = if digest.is_empty() {
        String::new()
    } else {
        format!("- {digest} sha256: {}", "b".repeat(64))
    };
    format!(
        "<!-- mintswarm: {kind} approved -->\n{STEER}\n**{title} approved** by `zmij`.\n\n- \
         Package: https://github.com/{REPO}/issues/7#issuecomment-700\n{line}\n\nApproved.\n"
    )
}

/// A glossary PR that passes every glossary condition, citing comment `source`.
fn glossary_citing(source: u64) -> Spec {
    let mut spec = passing();
    spec.mode = SpecMode::Glossary {
        issue_sources: true,
    };
    spec.pull.number = PrNumber(GLOSSARY_PR);
    spec.pull.branch = BranchName(format!("mintswarm-glossary/{GLOSSARY_PR}"));
    spec.pull.created_at = "2026-11-23T12:00:00Z".to_owned();
    spec.pull.labels = vec!["mintswarm".to_owned(), "mintswarm:glossary".to_owned()];
    spec.pull.body = format!(
        "<!-- mintswarm: glossary -->\nGlossary changes.\n\nSource: \
         https://github.com/{REPO}/issues/{SOURCE_ISSUE}#issuecomment-{source}\n"
    );
    spec.comments = Vec::new();
    spec.runs = vec![
        run(1, "gates", Some(7)),
        run(2, "no gates: glossary PR", Some(7)),
        run(3, "glossary", Some(11)),
    ];
    spec.suites = vec![
        suite(7, "github-actions", 2),
        suite(11, "github-actions", 1),
    ];
    spec.files = vec![ChangedFile {
        path: ".mintswarm/glossary.yaml".to_owned(),
        previous_path: None,
        status: "modified".to_owned(),
    }];
    let at = "2026-11-23T11:00:00Z";
    spec.sources = vec![
        comment(777, "zmij", "add the term", at, at),
        comment(778, BEE, "relayed", at, at),
        comment(779, "writer", "add the term", at, at),
        comment(780, "Keeper-Of-Terms", "add the term", at, at),
        comment(781, "gone", "add the term", at, at),
        comment(782, KEEPER, &record("plan", "Plan", "Plan"), at, at),
        comment(783, KEEPER, &record("design", "Design", "Design"), at, at),
        comment(784, BEE, &record("plan", "Plan", "Plan"), at, at),
        comment(
            785,
            KEEPER,
            &record("decomposition", "Decomposition", "Decomposition"),
            at,
            at,
        ),
        comment(786, KEEPER, &record("plan", "Plan", ""), at, at),
        comment(787, KEEPER, &record("plan", "Plan", "Design"), at, at),
        comment(
            788,
            KEEPER,
            &format!(
                "{STEER}\nThe maintainer approved the plan.\n- Plan sha256: {}\n",
                "b".repeat(64)
            ),
            at,
            at,
        ),
        comment(
            789,
            KEEPER,
            &record("plan", "Plan", "Plan"),
            "2026-11-23T12:30:00Z",
            "2026-11-23T12:30:00Z",
        ),
        comment(790, KEEPER, RECORD, at, at),
    ];
    spec.roles = vec![
        (login("zmij"), RepoRole::Admin),
        (login("writer"), RepoRole::Write),
        (login("Keeper-Of-Terms"), RepoRole::Maintain),
    ];
    spec.failing_permissions = vec![login("gone")];
    spec
}

fn glossary() -> Spec {
    glossary_citing(777)
}

/// The fake seeded with `spec`.
fn seed(spec: &Spec) -> FakeTracker {
    let fake = FakeTracker::new(login(KEEPER));
    let pr = spec.pull.number.clone();
    let issue = |number: u64| Issue {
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
    };
    fake.add_issue(issue(pr.0));
    for item in &spec.comments {
        fake.add_comment(&IssueNumber(pr.0), item.clone());
    }
    fake.add_issue(issue(SOURCE_ISSUE));
    for source in &spec.sources {
        fake.add_comment(&IssueNumber(SOURCE_ISSUE), source.clone());
    }
    if let SpecMode::Issue { issue: number, .. } = &spec.mode
        && *number != pr.0
    {
        fake.add_issue(issue(*number));
    }
    let artefacts_on = match &spec.mode {
        SpecMode::Issue { issue, .. } => IssueNumber(*issue),
        SpecMode::Glossary { .. } => IssueNumber(pr.0),
    };
    for (number, body) in &spec.artifacts {
        fake.add_artifact(
            &artefacts_on,
            *number,
            Artifact {
                name: format!("artefact {number}"),
                body: body.clone(),
            },
        );
    }
    fake.add_pull(spec.pull.clone());
    fake.set_reviews(&pr, spec.reviews.clone());
    fake.set_review_comments(&pr, spec.inline.clone());
    fake.set_review_threads(&pr, spec.threads.clone());
    fake.set_changed_files(&pr, spec.files.clone());
    fake.set_check_runs(&sha(), spec.runs.clone());
    fake.set_check_suites(&sha(), spec.suites.clone());
    fake.set_statuses(&sha(), spec.statuses.clone());
    for (who, role) in &spec.roles {
        fake.set_role(who.clone(), *role);
    }
    for who in &spec.failing_permissions {
        fake.fail_permission(who.clone());
    }
    fake.script_reads(&pr, spec.changes.clone());
    for merge in &spec.merges {
        fake.script_merge(&pr, merge.clone());
    }
    fake
}

/// Runs the land operation on `spec`, giving its result and the fake.
async fn run_spec(spec: &Spec) -> (Result<Report, LandError<FakeTrackerError>>, FakeTracker) {
    let fake = seed(spec);
    let result = land_on(&fake, spec).await;
    (result, fake)
}

/// Runs the land operation on `spec` against `fake`, already seeded with it.
async fn land_on(fake: &FakeTracker, spec: &Spec) -> Result<Report, LandError<FakeTrackerError>> {
    let base = BranchName(spec.base.clone());
    let keeper = login(&spec.keeper);
    let bee = login(BEE);
    let head = sha();
    let (address, review) = match &spec.mode {
        SpecMode::Issue {
            address, review, ..
        } => (address.clone(), review.clone()),
        SpecMode::Glossary { .. } => (Vec::new(), Vec::new()),
    };
    let mode = match &spec.mode {
        SpecMode::Issue { issue, .. } => Mode::Issue {
            issue: IssueNumber(*issue),
            address: &address,
            review: &review,
        },
        SpecMode::Glossary { issue_sources } => Mode::Glossary {
            issue_sources: *issue_sources,
        },
    };
    let request = Request {
        repo: &spec.repo,
        base: &base,
        required_ci: &spec.required_ci,
        pr: spec.pull.number.clone(),
        sha: &head,
        mode,
        keeper: &keeper,
        bee: &bee,
        merge: &spec.merge,
        dry_run: spec.dry_run,
        retry_delay: Duration::ZERO,
        on_wait: OnWait(&|_| {}),
    };
    let tokens = HeldToken(Token::new(MERGE_TOKEN.to_owned(), u64::MAX));
    land(fake, &tokens, &request).await
}

fn merges(fake: &FakeTracker) -> Vec<FakeWrite> {
    fake.writes()
        .into_iter()
        .filter(|write| matches!(write, FakeWrite::Merge { .. }))
        .collect()
}

fn resolutions(fake: &FakeTracker) -> Vec<(String, String)> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::ResolveThread { thread, body } => Some((thread, body)),
            _ => None,
        })
        .collect()
}

/// What a case expects.
#[derive(Clone, Copy, Debug)]
enum Expect {
    /// Merged once, at the approved sha, as the keeper, with the PR's title and number.
    Merged,
    /// A dry run that passed and merged nothing.
    Passed,
    /// Refused with exactly these reason classes, merging nothing.
    Refused(&'static [Reason]),
}

async fn check_case(name: &str, spec: &Spec, expect: Expect) {
    let (result, fake) = run_spec(spec).await;
    let report = result.unwrap_or_else(|error| panic!("{name}: {error}"));
    match expect {
        Expect::Merged => {
            assert!(
                matches!(report.outcome, Outcome::Merged(_)),
                "{name}: {:?}",
                report.outcome
            );
            let merges = merges(&fake);
            assert_eq!(merges.len(), 1, "{name}");
            let FakeWrite::Merge {
                pr,
                sha: at,
                title,
                message,
                token,
            } = &merges[0]
            else {
                unreachable!()
            };
            assert_eq!(pr, &spec.pull.number, "{name}");
            assert_eq!(at, &sha(), "{name}");
            assert_eq!(
                title,
                &format!("{} (#{})", spec.pull.title, spec.pull.number.0),
                "{name}"
            );
            // No commits are seeded, so the rebuilt list is empty.
            assert_eq!(message, "", "{name}");
            assert_eq!(token.expose(), MERGE_TOKEN, "{name}");
        }
        Expect::Passed => {
            assert_eq!(report.outcome, Outcome::Passed, "{name}");
            assert!(merges(&fake).is_empty(), "{name}");
        }
        Expect::Refused(expected) => {
            let Outcome::Refused(refusals) = &report.outcome else {
                panic!("{name}: {:?}", report.outcome);
            };
            let got: BTreeSet<Reason> = refusals.iter().map(|refusal| refusal.reason).collect();
            let want: BTreeSet<Reason> = expected.iter().copied().collect();
            assert_eq!(got, want, "{name}: {refusals:?}");
            assert!(merges(&fake).is_empty(), "{name}");
        }
    }
}

type Case = (&'static str, fn() -> Spec, Expect);

fn dry(mut spec: Spec) -> Spec {
    spec.dry_run = true;
    spec
}

fn run_mut(spec: &mut Spec, id: u64) -> &mut CheckRun {
    spec.runs
        .iter_mut()
        .find(|run| run.id == id)
        .expect("the run exists")
}

/// The landing script's plain section's cases, each named as its selftest check.
fn land_py_cases() -> Vec<Case> {
    vec![
        (
            "the land operation merges a PR that passes every check and prints the merge commit and merged_by",
            passing,
            Expect::Merged,
        ),
        (
            "--dry-run passes every check",
            || dry(passing()),
            Expect::Passed,
        ),
        (
            "a mergeable that GitHub works out on the third read passes (--dry-run)",
            || {
                let mut spec = dry(passing());
                let known = spec.pull.clone();
                spec.pull.mergeable = None;
                let mut unknown = known.clone();
                unknown.mergeable = None;
                spec.changes = vec![
                    FakeChange::Pull(Box::new(unknown)),
                    FakeChange::Pull(Box::new(known)),
                ];
                spec
            },
            Expect::Passed,
        ),
        (
            "the head moved since the approval",
            || {
                let mut spec = passing();
                spec.pull.head = other_sha();
                spec
            },
            Expect::Refused(&[Reason::HeadNotApproved]),
        ),
        (
            "a failing check run",
            || {
                let mut spec = passing();
                run_mut(&mut spec, 2).conclusion = Some("failure".to_owned());
                spec
            },
            Expect::Refused(&[Reason::RunNotSucceeded]),
        ),
        (
            "a pending check run",
            || {
                let mut spec = passing();
                let run = run_mut(&mut spec, 3);
                run.status = "in_progress".to_owned();
                run.conclusion = None;
                spec
            },
            Expect::Refused(&[Reason::RunNotSucceeded]),
        ),
        (
            "a failing status",
            || {
                let mut spec = passing();
                spec.statuses.statuses[0].conclusion = Some("failure".to_owned());
                spec
            },
            Expect::Refused(&[Reason::StatusNotSucceeded]),
        ),
        (
            "a pending status",
            || {
                let mut spec = passing();
                spec.statuses.statuses[0].conclusion = None;
                spec
            },
            Expect::Refused(&[Reason::StatusNotSucceeded]),
        ),
        (
            "more statuses than one page holds",
            || {
                let mut spec = passing();
                spec.statuses.total_count = 101;
                spec
            },
            Expect::Refused(&[Reason::TooManyStatuses]),
        ),
        (
            // #725 reads this as: no `gates` run.
            "no gates-matrix check run",
            || {
                let mut spec = passing();
                spec.runs.retain(|run| run.name != "gates");
                spec
            },
            Expect::Refused(&[Reason::NoRequiredCiCheck]),
        ),
        (
            "only gates-matrix has run, the gate runs not created yet",
            || {
                let mut spec = passing();
                spec.runs = vec![run(4, "gates-matrix", Some(7))];
                spec.suites[0].status = Some("in_progress".to_owned());
                spec.suites[0].conclusion = None;
                spec.suites[0].latest_check_runs_count = 1;
                spec
            },
            Expect::Refused(&[Reason::NoRequiredCiCheck, Reason::SuiteNotSucceeded]),
        ),
        (
            "gates-matrix alone, even in a completed suite",
            || {
                let mut spec = passing();
                spec.runs = vec![run(4, "gates-matrix", Some(7))];
                spec.suites[0].latest_check_runs_count = 1;
                spec
            },
            Expect::Refused(&[Reason::NoRequiredCiCheck]),
        ),
        (
            "a check suite that concluded failure",
            || {
                let mut spec = passing();
                spec.suites[0].conclusion = Some("failure".to_owned());
                spec
            },
            Expect::Refused(&[Reason::SuiteNotSucceeded]),
        ),
        (
            "the gates-matrix run's check suite is missing",
            || {
                let mut spec = passing();
                spec.suites.clear();
                spec
            },
            Expect::Refused(&[Reason::RequiredCiSuiteMissing]),
        ),
        (
            "a gates-matrix run with no check suite",
            || {
                let mut spec = passing();
                for run in &mut spec.runs {
                    run.suite = None;
                }
                run_mut(&mut spec, 2).app = Some("impostor".to_owned());
                spec
            },
            Expect::Refused(&[Reason::RequiredCiSuiteMissing]),
        ),
        (
            "another App's check suite still running",
            || {
                let mut spec = passing();
                let mut other = suite(10, "other-ci", 1);
                other.status = Some("in_progress".to_owned());
                other.conclusion = None;
                spec.suites.push(other);
                spec
            },
            Expect::Refused(&[Reason::SuiteNotSucceeded]),
        ),
        (
            "a gates-matrix run created by another App",
            || {
                let mut spec = passing();
                run_mut(&mut spec, 1).app = Some("impostor".to_owned());
                spec
            },
            Expect::Refused(&[Reason::NoRequiredCiCheck]),
        ),
        (
            "a gate run in the gates suite created by another App",
            || {
                let mut spec = passing();
                run_mut(&mut spec, 2).app = Some("impostor".to_owned());
                spec
            },
            Expect::Refused(&[Reason::ForeignRequiredCiRun]),
        ),
        (
            "a skipped gate run in the gates workflow's suite",
            || {
                let mut spec = passing();
                run_mut(&mut spec, 3).conclusion = Some("skipped".to_owned());
                spec
            },
            Expect::Refused(&[Reason::RunNotSucceeded]),
        ),
        (
            "a neutral check run",
            || {
                let mut spec = passing();
                run_mut(&mut spec, 3).conclusion = Some("neutral".to_owned());
                spec
            },
            Expect::Refused(&[Reason::RunNotSucceeded]),
        ),
        (
            "a skipped run outside the gates workflow's suite passes, as GitHub counts it (--dry-run)",
            || {
                let mut spec = dry(passing());
                let mut release = run(5, "release build", Some(9));
                release.conclusion = Some("skipped".to_owned());
                spec.runs.push(release);
                spec.suites.push(suite(9, "github-actions", 1));
                spec
            },
            Expect::Passed,
        ),
        (
            "a skipped check suite other than the gates workflow's passes (--dry-run)",
            || {
                let mut spec = dry(passing());
                let mut other = suite(9, "github-actions", 1);
                other.conclusion = Some("skipped".to_owned());
                spec.suites.push(other);
                spec
            },
            Expect::Passed,
        ),
        (
            "the gates workflow's suite concluded skipped",
            || {
                let mut spec = passing();
                spec.suites[0].conclusion = Some("skipped".to_owned());
                spec
            },
            Expect::Refused(&[Reason::SuiteNotSucceeded]),
        ),
        (
            "an unresolved review thread, on the second page",
            || {
                let mut spec = passing();
                spec.threads.push(thread("T1", false, None));
                spec
            },
            Expect::Refused(&[Reason::UnresolvedThreads]),
        ),
        (
            "the PR conflicts",
            || {
                let mut spec = passing();
                spec.pull.mergeable_state = Some("dirty".to_owned());
                spec
            },
            Expect::Refused(&[Reason::Conflict]),
        ),
        (
            "mergeable is still null after the retries",
            || {
                let mut spec = passing();
                spec.pull.mergeable = None;
                spec
            },
            Expect::Refused(&[Reason::MergeabilityUnknown]),
        ),
        (
            "a draft",
            || {
                let mut spec = passing();
                spec.pull.draft = true;
                spec
            },
            Expect::Refused(&[Reason::Draft]),
        ),
        (
            "a closed PR",
            || {
                let mut spec = passing();
                spec.pull.state = "closed".to_owned();
                spec
            },
            Expect::Refused(&[Reason::NotOpen]),
        ),
        (
            "a base other than master",
            || {
                let mut spec = passing();
                spec.pull.base = BranchName("release".to_owned());
                spec
            },
            Expect::Refused(&[Reason::WrongBase]),
        ),
        (
            "a head that is not a mintswarm/* branch",
            || {
                let mut spec = passing();
                spec.pull.branch = BranchName(format!("feat/{PR}-keeper-land"));
                spec
            },
            Expect::Refused(&[Reason::NotFactoryBranch]),
        ),
        (
            "a head in a fork",
            || {
                let mut spec = passing();
                spec.pull.head_repo = Some("someone/mintswarm".to_owned());
                spec
            },
            Expect::Refused(&[Reason::ForkHead]),
        ),
        (
            "the hold label",
            || {
                let mut spec = passing();
                spec.pull.labels.push("hold".to_owned());
                spec
            },
            Expect::Refused(&[Reason::Hold]),
        ),
        (
            // The maintainer's steer on #876: `hold` blocks in any case.
            "the hold label in upper case",
            || {
                let mut spec = passing();
                spec.pull.labels.push("HOLD".to_owned());
                spec
            },
            Expect::Refused(&[Reason::Hold]),
        ),
        (
            "no approval steer",
            || {
                let mut spec = passing();
                spec.comments.clear();
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "a steer naming another sha",
            || {
                let mut spec = passing();
                spec.comments[0].body = approval_body(&other_sha());
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            // A person's comment is a steer that withdraws nothing, but it is no approval.
            "a steer by another author",
            || {
                let mut spec = passing();
                spec.comments[0].author = login("zmij");
                spec.comments[0].author_is_bot = false;
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "a steer without the exact marker line",
            || {
                let mut spec = passing();
                spec.comments[0].body =
                    spec.comments[0]
                        .body
                        .replacen(STEER, &format!("{STEER} approved"), 1);
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "a steer without the approval marker line",
            || {
                let mut spec = passing();
                spec.comments[0].body =
                    spec.comments[0]
                        .body
                        .replacen(&format!("{APPROVAL}\n"), "", 1);
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "the approval lines embedded in a longer bot comment",
            || {
                let mut spec = passing();
                spec.comments[0].body = format!(
                    "Round 2 summary, relaying the stage:\n\n{}\nEnd of the stage output.\n",
                    spec.comments[0].body
                );
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "the approved-head line not third",
            || {
                let mut spec = passing();
                spec.comments[0].body = spec.comments[0].body.replacen(
                    "Approved head: ",
                    "Time: 2026-11-23T12:00:00Z\nApproved head: ",
                    1,
                );
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "a later steer withdraws the approval",
            || {
                let mut spec = passing();
                spec.comments.push(comment(
                    501,
                    KEEPER,
                    &format!("{STEER}\nThe maintainer asked to wait."),
                    LATER,
                    LATER,
                ));
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "a later bot comment with the steer marker on a later line withdraws the approval",
            || {
                let mut spec = passing();
                spec.comments.push(comment(
                    502,
                    KEEPER,
                    &format!("Relayed:\n\n{STEER}\nWait."),
                    LATER,
                    LATER,
                ));
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "a later comment by a person withdraws the approval",
            || {
                let mut spec = passing();
                spec.comments
                    .push(comment(504, "zmij", "wait", LATER, LATER));
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "an approval after an earlier steer, followed by bot comments that are not steers, passes (--dry-run)",
            || {
                let mut spec = dry(passing());
                spec.comments.insert(
                    0,
                    comment(499, KEEPER, &format!("{STEER}\nEarlier."), EARLIER, EARLIER),
                );
                spec.comments.push(comment(
                    505,
                    KEEPER,
                    "<!-- mintswarm: note -->\nA note.",
                    LATER,
                    LATER,
                ));
                spec.comments.push(comment(
                    506,
                    "copilot[bot]",
                    &format!("{STEER}\nNot ours."),
                    LATER,
                    LATER,
                ));
                spec
            },
            Expect::Passed,
        ),
        (
            "a later steer whose marker line has surrounding whitespace withdraws the approval",
            || {
                let mut spec = passing();
                spec.comments.push(comment(
                    508,
                    KEEPER,
                    &format!("  {STEER}\t\nWait."),
                    LATER,
                    LATER,
                ));
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "the latest steer by created_at wins, whatever the comment order",
            || {
                let mut spec = passing();
                spec.comments.insert(
                    0,
                    comment(
                        503,
                        KEEPER,
                        &format!("{STEER}\nWait."),
                        "2026-11-23T13:00:00Z",
                        "2026-11-23T13:00:00Z",
                    ),
                );
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "an approval steer by the keeper lands (--dry-run)",
            || dry(passing()),
            Expect::Passed,
        ),
        (
            "an approval steer by the bee does not count",
            || {
                let mut spec = passing();
                spec.comments[0].author = login(BEE);
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "a later bee comment with the steer marker is not a steer and does not withdraw the approval (--dry-run)",
            || {
                let mut spec = dry(passing());
                spec.comments.push(comment(
                    510,
                    BEE,
                    &format!("{STEER}\nRelayed."),
                    LATER,
                    LATER,
                ));
                spec
            },
            Expect::Passed,
        ),
        (
            "a later review by a person requesting changes withdraws the approval",
            || {
                let mut spec = passing();
                spec.reviews = vec![review(
                    9001,
                    "zmij",
                    "CHANGES_REQUESTED",
                    Some(LATER),
                    "Not like this.",
                )];
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "a later comment-only review by a person withdraws the approval",
            || {
                let mut spec = passing();
                spec.reviews = vec![review(9002, "zmij", "COMMENTED", Some(LATER), "Hold on.")];
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "an earlier review, a pending review and later bot reviews that are not steers pass (--dry-run)",
            || {
                let mut spec = dry(passing());
                spec.reviews = vec![
                    review(9003, "zmij", "APPROVED", Some(EARLIER), ""),
                    review(9004, "zmij", "PENDING", None, "draft"),
                    review(9005, BEE, "COMMENTED", Some(LATER), "Review round summary."),
                    review(9006, "copilot[bot]", "COMMENTED", Some(LATER), STEER),
                ];
                spec
            },
            Expect::Passed,
        ),
        (
            "an earlier comment edited after the approval withdraws it",
            || {
                let mut spec = passing();
                spec.comments
                    .insert(0, comment(498, "zmij", "wait", EARLIER, LATER));
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "an earlier comment edited before the approval passes (--dry-run)",
            || {
                let mut spec = dry(passing());
                spec.comments.insert(
                    0,
                    comment(497, "zmij", "looks good", EARLIER, "2026-11-23T11:30:00Z"),
                );
                spec
            },
            Expect::Passed,
        ),
        (
            "an earlier inline review comment edited after the approval withdraws it",
            || {
                let mut spec = passing();
                spec.inline = vec![inline(9101, "zmij", "Not this way.", EARLIER, LATER)];
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "a later inline review comment withdraws the approval",
            || {
                let mut spec = passing();
                spec.inline = vec![inline(9102, "zmij", "One more thing.", LATER, LATER)];
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "an inline review comment created at the approval's own time withdraws it",
            || {
                let mut spec = passing();
                spec.inline = vec![inline(9105, "zmij", "Same second.", APPROVED, APPROVED)];
                spec
            },
            Expect::Refused(&[Reason::ApprovalWithdrawn]),
        ),
        (
            "an inline comment edited before the approval and a later bot one that is not a steer pass (--dry-run)",
            || {
                let mut spec = dry(passing());
                spec.inline = vec![
                    inline(9103, "zmij", "nit", EARLIER, "2026-11-23T11:30:00Z"),
                    inline(9104, "copilot[bot]", STEER, LATER, "2026-11-23T12:06:00Z"),
                ];
                spec
            },
            Expect::Passed,
        ),
        (
            "GitHub reports the PR not mergeable",
            || {
                let mut spec = passing();
                spec.pull.mergeable = Some(false);
                spec
            },
            Expect::Refused(&[Reason::NotMergeable]),
        ),
        (
            "a head that names another issue is refused before any other check, with no merge call",
            || {
                let mut spec = passing();
                spec.mode = SpecMode::Issue {
                    issue: 396,
                    address: Vec::new(),
                    review: Vec::new(),
                };
                // Every other guard would refuse too; only the issue is named.
                spec.comments.clear();
                spec.pull.draft = true;
                spec
            },
            Expect::Refused(&[Reason::ForeignIssue]),
        ),
        (
            "without --glossary a mintswarm-glossary/* head is refused",
            || {
                let mut spec = glossary();
                spec.mode = SpecMode::Issue {
                    issue: GLOSSARY_PR,
                    address: Vec::new(),
                    review: Vec::new(),
                };
                spec.comments = vec![approval(500, APPROVED)];
                spec
            },
            Expect::Refused(&[Reason::NotFactoryBranch]),
        ),
        (
            "without --glossary a PR carrying the glossary workflow's bailed-out run lands (--dry-run)",
            || {
                let mut spec = dry(passing());
                spec.runs.push(run(6, "glossary", Some(12)));
                spec.suites.push(suite(12, "github-actions", 1));
                spec
            },
            Expect::Passed,
        ),
    ]
}

#[tokio::test]
async fn land_py_refusals_and_landings() {
    for (name, spec, expect) in land_py_cases() {
        check_case(name, &spec(), expect).await;
    }
}

/// The landing script's `--glossary` section's cases, each named as its selftest check.
fn glossary_cases() -> Vec<Case> {
    vec![
        (
            "the land operation --glossary merges a glossary PR with no approval steer",
            glossary,
            Expect::Merged,
        ),
        (
            "without --glossary the same PR needs an approval steer",
            || {
                let mut spec = glossary();
                spec.mode = SpecMode::Issue {
                    issue: GLOSSARY_PR,
                    address: Vec::new(),
                    review: Vec::new(),
                };
                spec.pull.branch = BranchName(format!("mintswarm/{GLOSSARY_PR}-glossary"));
                spec
            },
            Expect::Refused(&[Reason::NoApprovalSteer]),
        ),
        (
            "--glossary refuses a PR that changes a file outside the glossary",
            || {
                let mut spec = glossary();
                spec.files.push(ChangedFile {
                    path: "AGENTS.md".to_owned(),
                    previous_path: None,
                    status: "modified".to_owned(),
                });
                spec
            },
            Expect::Refused(&[Reason::NonGlossaryFile]),
        ),
        (
            "--glossary refuses a rename from outside the glossary",
            || {
                let mut spec = glossary();
                spec.files[0].previous_path = Some("docs/terms.md".to_owned());
                spec.files[0].status = "renamed".to_owned();
                spec
            },
            Expect::Refused(&[Reason::NonGlossaryFile]),
        ),
        (
            "--glossary refuses a PR that changes no file",
            || {
                let mut spec = glossary();
                spec.files.clear();
                spec
            },
            Expect::Refused(&[Reason::NoChangedFiles]),
        ),
        (
            "--glossary refuses a source that a bot wrote",
            || glossary_citing(778),
            Expect::Refused(&[Reason::SourceByBot]),
        ),
        (
            "--glossary refuses a PR a person commented on",
            || {
                let mut spec = glossary();
                spec.comments = vec![comment(
                    600,
                    "zmij",
                    "wait",
                    "2026-11-23T13:00:00Z",
                    "2026-11-23T13:00:00Z",
                )];
                spec
            },
            Expect::Refused(&[Reason::SteerOnGlossaryPr]),
        ),
        (
            "--glossary refuses a PR a person reviewed",
            || {
                let mut spec = glossary();
                spec.reviews = vec![review(9010, "zmij", "COMMENTED", Some(LATER), "Hmm.")];
                spec
            },
            Expect::Refused(&[Reason::SteerOnGlossaryPr]),
        ),
        (
            "--glossary lands a PR without the mintswarm:glossary label: the label is decoration",
            || {
                let mut spec = glossary();
                spec.pull.labels = vec!["mintswarm".to_owned()];
                spec
            },
            Expect::Merged,
        ),
        (
            "--glossary refuses a mintswarm/* head",
            || {
                let mut spec = glossary();
                spec.pull.branch = BranchName(format!("mintswarm/glossary-{GLOSSARY_PR}"));
                spec
            },
            Expect::Refused(&[Reason::NotFactoryBranch]),
        ),
        (
            "--glossary refuses a PR with no glossary run",
            || {
                let mut spec = glossary();
                spec.runs.retain(|run| run.name != "glossary");
                spec.suites.retain(|suite| suite.id != 11);
                spec
            },
            Expect::Refused(&[Reason::NoGlossaryCheck]),
        ),
        (
            "--glossary refuses a glossary run that failed",
            || {
                let mut spec = glossary();
                run_mut(&mut spec, 3).conclusion = Some("failure".to_owned());
                spec.suites[1].conclusion = Some("failure".to_owned());
                spec
            },
            Expect::Refused(&[
                Reason::NoGlossaryCheck,
                Reason::RunNotSucceeded,
                Reason::SuiteNotSucceeded,
            ]),
        ),
        (
            "--glossary refuses a glossary run by another App",
            || {
                let mut spec = glossary();
                run_mut(&mut spec, 3).app = Some("impostor".to_owned());
                spec
            },
            Expect::Refused(&[Reason::NoGlossaryCheck]),
        ),
        (
            // #725 reads this as: no `gates` run.
            "--glossary refuses a PR with no gates-matrix run",
            || {
                let mut spec = glossary();
                spec.runs.retain(|run| run.suite != Some(7));
                spec.suites.retain(|suite| suite.id != 7);
                spec
            },
            Expect::Refused(&[Reason::NoRequiredCiCheck]),
        ),
        (
            "--glossary refuses a body that does not open with the glossary marker",
            || {
                let mut spec = glossary();
                spec.pull.body = format!("Glossary changes.\n{}", spec.pull.body);
                spec
            },
            Expect::Refused(&[Reason::NoGlossaryMarker]),
        ),
        (
            "--glossary refuses a body citing no source, or two",
            || {
                let mut spec = glossary();
                spec.pull.body = format!(
                    "{}Source: https://github.com/{REPO}/issues/7#issuecomment-782\n",
                    spec.pull.body
                );
                spec
            },
            Expect::Refused(&[Reason::SourceNotSingle]),
        ),
        (
            "--glossary on a source tracker's repository refuses a source on an issue",
            || {
                let mut spec = glossary_citing(782);
                spec.mode = SpecMode::Glossary {
                    issue_sources: false,
                };
                spec
            },
            Expect::Refused(&[Reason::SourceNotSingle]),
        ),
        (
            "--glossary on a source tracker's repository refuses an issue's comment cited as a \
             pull request's",
            || {
                let mut spec = glossary_citing(782);
                spec.mode = SpecMode::Glossary {
                    issue_sources: false,
                };
                spec.pull.body = spec.pull.body.replace(
                    &format!("/issues/{SOURCE_ISSUE}#"),
                    &format!("/pull/{SOURCE_ISSUE}#"),
                );
                spec
            },
            Expect::Refused(&[Reason::SourceNotSingle]),
        ),
        (
            "--glossary on a source tracker's repository refuses a source on another pull request \
             than the one cited",
            || {
                let mut spec = glossary_citing(782);
                spec.mode = SpecMode::Glossary {
                    issue_sources: false,
                };
                spec.pull.body = spec.pull.body.replace(
                    &format!("/issues/{SOURCE_ISSUE}#"),
                    &format!("/pull/{SOURCE_ISSUE}#"),
                );
                for source in &mut spec.sources {
                    source.url = format!(
                        "https://github.com/{REPO}/pull/8#issuecomment-{}",
                        source.id
                    );
                }
                spec
            },
            Expect::Refused(&[Reason::SourceNotSingle]),
        ),
        (
            "--glossary on a source tracker's repository lands on a source on a pull request",
            || {
                let mut spec = glossary_citing(782);
                spec.mode = SpecMode::Glossary {
                    issue_sources: false,
                };
                spec.pull.body = spec.pull.body.replace(
                    &format!("/issues/{SOURCE_ISSUE}#"),
                    &format!("/pull/{SOURCE_ISSUE}#"),
                );
                for source in &mut spec.sources {
                    source.url = format!(
                        "https://github.com/{REPO}/pull/{SOURCE_ISSUE}#issuecomment-{}",
                        source.id
                    );
                }
                spec
            },
            Expect::Merged,
        ),
        (
            "--glossary refuses a source comment that does not exist",
            || glossary_citing(999),
            Expect::Refused(&[Reason::SourceUnreadable]),
        ),
        (
            "--glossary refuses a PR not opened by the bee",
            || {
                let mut spec = glossary();
                spec.pull.author = Some(login("zmij"));
                spec
            },
            Expect::Refused(&[Reason::NotOpenedByBee]),
        ),
        (
            "--glossary refuses a source by a person with write permission, though a member",
            || glossary_citing(779),
            Expect::Refused(&[Reason::SourceNotPermitted]),
        ),
        (
            "--glossary lands on a source by a person with maintain permission",
            || glossary_citing(780),
            Expect::Merged,
        ),
        (
            "--glossary refuses a source whose author's permission answers 404",
            || glossary_citing(781),
            Expect::Refused(&[Reason::SourceNotPermitted]),
        ),
        (
            "--glossary lands on the keeper's plan approval record with its digest line",
            || glossary_citing(782),
            Expect::Merged,
        ),
        (
            "--glossary lands on the keeper's design approval record with its digest line",
            || glossary_citing(783),
            Expect::Merged,
        ),
        (
            "--glossary refuses the same record posted by the bee",
            || glossary_citing(784),
            Expect::Refused(&[Reason::SourceByBot]),
        ),
        (
            "--glossary refuses the keeper's decomposition approval record",
            || glossary_citing(785),
            Expect::Refused(&[Reason::SourceNotRecord]),
        ),
        (
            "--glossary refuses a keeper plan record without the digest line",
            || glossary_citing(786),
            Expect::Refused(&[Reason::SourceNotRecord]),
        ),
        (
            "--glossary refuses a keeper plan record whose digest line is a design's",
            || glossary_citing(787),
            Expect::Refused(&[Reason::SourceNotRecord]),
        ),
        (
            "--glossary refuses a keeper comment that is not a record",
            || glossary_citing(788),
            Expect::Refused(&[Reason::SourceNotRecord]),
        ),
        (
            "--glossary refuses a keeper record created after the PR",
            || glossary_citing(789),
            Expect::Refused(&[Reason::SourceNotBefore]),
        ),
        (
            "--glossary lands on the keeper's record as tool approval-record prints it",
            || glossary_citing(790),
            Expect::Merged,
        ),
        (
            "--glossary --dry-run passes and merges nothing",
            || dry(glossary()),
            Expect::Passed,
        ),
    ]
}

#[tokio::test]
async fn glossary_mode_refusals_and_landings() {
    for (name, spec, expect) in glossary_cases() {
        check_case(name, &spec(), expect).await;
    }
}

#[tokio::test]
async fn a_glossary_pr_on_a_keeper_record_reads_no_permission_and_a_persons_source_is_read_as_it_is()
 {
    for source in [782, 783, 790] {
        let (result, fake) = run_spec(&glossary_citing(source)).await;
        assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
        assert_eq!(fake.permission_reads(), 0, "source {source}");
    }
    // The role is seeded for `Keeper-Of-Terms` exactly, so it passes only when read as written.
    // Once at the checks, once at the re-check before the merge.
    let (result, fake) = run_spec(&glossary_citing(780)).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert_eq!(fake.permission_reads(), 2);
}

#[tokio::test]
async fn a_glossary_source_names_this_repository() {
    // dev_glossary: a Source of acme/widgets passes in acme/widgets, compared ignoring case.
    let mut spec = dry(glossary());
    spec.repo = "acme/widgets".to_owned();
    spec.pull.head_repo = Some("acme/widgets".to_owned());
    spec.pull.body = spec.pull.body.replace(REPO, "Acme/Widgets");
    check_case("dev_glossary", &spec, Expect::Passed).await;
    // dev_glossary_refused: a Source of another repository is not counted.
    let mut spec = dry(glossary());
    spec.repo = "acme/widgets".to_owned();
    spec.pull.head_repo = Some("acme/widgets".to_owned());
    check_case(
        "dev_glossary_refused",
        &spec,
        Expect::Refused(&[Reason::SourceNotSingle]),
    )
    .await;
}

#[tokio::test]
async fn another_repository_and_its_work_branch() {
    let develop = || {
        let mut spec = dry(passing());
        spec.repo = "acme/widgets".to_owned();
        spec.base = "develop".to_owned();
        spec.pull.base = BranchName("develop".to_owned());
        spec.pull.head_repo = Some("acme/widgets".to_owned());
        spec
    };
    check_case("dev_land", &develop(), Expect::Passed).await;
    let mut spec = develop();
    spec.pull.base = BranchName("master".to_owned());
    check_case(
        "dev_refused: a PR based on master",
        &spec,
        Expect::Refused(&[Reason::WrongBase]),
    )
    .await;
    let mut spec = develop();
    spec.pull.mergeable_state = Some("dirty".to_owned());
    let (result, _) = run_spec(&spec).await;
    let Outcome::Refused(refusals) = result.unwrap().outcome else {
        panic!("not refused");
    };
    assert!(
        refusals
            .iter()
            .any(|refusal| refusal.reason == Reason::Conflict && refusal.detail.contains("develop")),
        "{refusals:?}"
    );
}

#[tokio::test]
async fn the_head_repository_is_this_one_ignoring_ascii_case() {
    let mut spec = dry(passing());
    spec.pull.head_repo = Some("MintSwarm/MintSwarm".to_owned());
    check_case("the case-folded head repository", &spec, Expect::Passed).await;
    let mut spec = dry(passing());
    spec.pull.head_repo = Some("acme/mintswarm".to_owned());
    check_case(
        "the foreign head repository",
        &spec,
        Expect::Refused(&[Reason::ForkHead]),
    )
    .await;
}

#[tokio::test]
async fn steers_are_read_by_the_keepers_login() {
    let mut spec = passing();
    spec.keeper = "acme-keeper[bot]".to_owned();
    check_case(
        "steers are read by the keeper config's login",
        &spec,
        Expect::Refused(&[Reason::NoApprovalSteer]),
    )
    .await;
}

#[tokio::test]
async fn changes_during_the_checks_refuse() {
    let changed = |change: fn(&mut PullDetail)| {
        let mut spec = passing();
        let mut pull = spec.pull.clone();
        change(&mut pull);
        spec.changes = vec![FakeChange::Pull(Box::new(pull))];
        spec
    };
    check_case(
        "the hold label added during the checks",
        &changed(|pull| pull.labels.push("hold".to_owned())),
        Expect::Refused(&[Reason::Hold, Reason::ChangedDuringChecks]),
    )
    .await;
    check_case(
        "a conflict that appeared during the checks",
        &changed(|pull| pull.mergeable_state = Some("dirty".to_owned())),
        Expect::Refused(&[Reason::Conflict, Reason::ChangedDuringChecks]),
    )
    .await;
    check_case(
        "the title changed during the checks",
        &changed(|pull| pull.title = "feat(agents): something else".to_owned()),
        Expect::Refused(&[Reason::ChangedDuringChecks]),
    )
    .await;
    let mut spec = passing();
    let threads = spec.threads.clone();
    let mut opened = threads.clone();
    opened.push(thread("T9", false, None));
    // The resolution step reads the threads first, the checks second, the re-check third.
    spec.changes = vec![FakeChange::Threads(threads), FakeChange::Threads(opened)];
    check_case(
        "a review thread opened during the checks",
        &spec,
        Expect::Refused(&[Reason::UnresolvedThreads]),
    )
    .await;
    let mut spec = passing();
    let mut comments = spec.comments.clone();
    comments.push(comment(509, "zmij", "wait, not yet", LATER, LATER));
    spec.changes = vec![FakeChange::Comments(comments)];
    check_case(
        "a steer posted during the checks withdraws the approval",
        &spec,
        Expect::Refused(&[Reason::ApprovalWithdrawn]),
    )
    .await;
    let mut spec = passing();
    spec.changes = vec![FakeChange::Reviews(vec![review(
        9007,
        "zmij",
        "CHANGES_REQUESTED",
        Some(LATER),
        "No.",
    )])];
    check_case(
        "a review submitted during the checks withdraws the approval",
        &spec,
        Expect::Refused(&[Reason::ApprovalWithdrawn]),
    )
    .await;
    let mut spec = passing();
    spec.changes = vec![FakeChange::ReviewComments(vec![inline(
        9106, "zmij", "Wait.", LATER, LATER,
    )])];
    check_case(
        "an inline review comment posted during the checks withdraws the approval",
        &spec,
        Expect::Refused(&[Reason::ApprovalWithdrawn]),
    )
    .await;
    let mut spec = passing();
    let mut runs = spec.runs.clone();
    runs[1].status = "in_progress".to_owned();
    runs[1].conclusion = None;
    spec.changes = vec![FakeChange::Runs(sha(), runs)];
    check_case(
        "a check run re-run during the checks",
        &spec,
        Expect::Refused(&[Reason::RunNotSucceeded]),
    )
    .await;
    let mut spec = passing();
    let mut suites = spec.suites.clone();
    suites[0].status = Some("in_progress".to_owned());
    suites[0].conclusion = None;
    spec.changes = vec![FakeChange::Suites(sha(), suites)];
    check_case(
        "a check suite re-run during the checks",
        &spec,
        Expect::Refused(&[Reason::SuiteNotSucceeded]),
    )
    .await;
    let mut spec = passing();
    let mut statuses = spec.statuses.clone();
    statuses.statuses[0].conclusion = Some("failure".to_owned());
    spec.changes = vec![FakeChange::Statuses(sha(), statuses)];
    check_case(
        "a status that failed during the checks",
        &spec,
        Expect::Refused(&[Reason::StatusNotSucceeded]),
    )
    .await;
    let mut spec = passing();
    let mut moved = spec.pull.clone();
    moved.head = other_sha();
    spec.changes = vec![FakeChange::Pull(Box::new(moved))];
    check_case(
        "a head that moved during the checks",
        &spec,
        Expect::Refused(&[Reason::HeadNotApproved, Reason::ChangedDuringChecks]),
    )
    .await;
}

#[tokio::test]
async fn the_kill_switch_refuses_and_merges_nothing() {
    // GitHub refuses the merge once the keeper is off the bypass list.
    let mut spec = passing();
    spec.merges = vec![FakeMerge::NotMergeable];
    let (result, fake) = run_spec(&spec).await;
    assert_eq!(
        result.unwrap().outcome,
        Outcome::Refused(vec![mintswarm_core::keeper::checks::Refusal {
            reason: Reason::NotMergeable,
            detail: "GitHub refused the merge (the keeper may be off the bypass list); nothing \
                     was merged"
                .to_owned(),
        }])
    );
    // One merge call was made, and nothing merged.
    assert_eq!(merges(&fake).len(), 1);
    assert!(!fake.pull(&PrNumber(PR)).unwrap().merged);
}

#[tokio::test]
async fn a_head_that_moves_at_the_merge_refuses_and_merges_nothing() {
    let mut spec = passing();
    spec.merges = vec![FakeMerge::HeadMoved { head: other_sha() }];
    let (result, fake) = run_spec(&spec).await;
    let Outcome::Refused(refusals) = result.unwrap().outcome else {
        panic!("not refused");
    };
    assert_eq!(refusals[0].reason, Reason::HeadNotApproved);
    assert!(!fake.pull(&PrNumber(PR)).unwrap().merged);
}

#[tokio::test]
async fn a_merge_whose_fate_is_unknown_is_read_back() {
    let mut spec = passing();
    spec.merges = vec![FakeMerge::LostButMerged(Merged {
        sha: RevId("f".repeat(40)),
    })];
    let (result, _) = run_spec(&spec).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    let mut spec = passing();
    spec.merges = vec![FakeMerge::Lost { landed: true }];
    let (result, _) = run_spec(&spec).await;
    assert!(matches!(result, Err(LandError::NotMerged { pr: PR })));
    let mut spec = passing();
    spec.merges = vec![FakeMerge::Lost { landed: false }];
    let (result, _) = run_spec(&spec).await;
    assert!(matches!(result, Err(LandError::Merge(_))));
}

#[tokio::test]
async fn a_merge_reads_back_merged_at_and_what_it_closes() {
    let (result, _) = run_spec(&passing()).await;
    let Outcome::Merged(landed) = result.unwrap().outcome else {
        panic!("not merged");
    };
    let merged = &landed.pull;
    assert!(merged.merged);
    assert_eq!(merged.merge_commit, Some(RevId(format!("{PR:040x}"))));
    assert!(closes(&merged.body, &IssueNumber(PR)));
    assert!(!closes("Part of it.\n\nRefs #391", &IssueNumber(391)));
    assert!(closes(
        "Implements it.\r\n\r\n  Closes #391  ",
        &IssueNumber(391)
    ));
    assert!(!closes("Closes #3910", &IssueNumber(391)));
}

fn pr_commit(sha: char, name: &str, email: &str, message: &str) -> PrCommit {
    PrCommit {
        sha: sha.to_string().repeat(40),
        author: CommitIdentity {
            name: Some(name.to_owned()),
            email: Some(email.to_owned()),
            account: None,
        },
        committer: CommitIdentity {
            name: Some("GitHub".to_owned()),
            email: Some("noreply@github.com".to_owned()),
            account: None,
        },
        message: message.to_owned(),
        verified: true,
    }
}

#[tokio::test]
async fn the_squash_sends_the_rebuilt_commit_list_and_the_numbered_title() {
    let spec = passing();
    let fake = seed(&spec);
    fake.set_pull_commits(
        &PrNumber(PR),
        vec![
            pr_commit('1', "Ann", "ann@example.com", "feat(core): one"),
            pr_commit(
                '2',
                "Bob",
                "bob@example.com",
                "fix(core): two\n\nWhy it was wrong.",
            ),
        ],
    );
    let result = land_on(&fake, &spec).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    let merges = merges(&fake);
    let [FakeWrite::Merge { title, message, .. }] = merges.as_slice() else {
        panic!("not one merge: {merges:?}");
    };
    assert_eq!(title, &format!("{} (#{PR})", spec.pull.title));
    assert_eq!(
        message,
        "* feat(core): one\n\n* fix(core): two\n\nWhy it was wrong.\n\n---------\n\n\
         Co-authored-by: Ann <ann@example.com>\nCo-authored-by: Bob <bob@example.com>"
    );
}

#[tokio::test]
async fn a_failed_commit_read_mints_posts_and_merges_nothing() {
    let spec = passing();
    let fake = seed(&spec);
    fake.fail_next_call(FakeCall::ReadPullCommits);
    let result = land_on(&fake, &spec).await;
    assert!(
        matches!(
            result,
            Err(LandError::Tracker(FakeTrackerError::CallFailed(
                FakeCall::ReadPullCommits
            )))
        ),
        "{result:?}"
    );
    assert!(merges(&fake).is_empty());
    assert!(fake.posted_check_runs().is_empty());
}

/// The head branch of [`passing`], and its base.
fn head_ref() -> BranchName {
    passing().pull.branch
}

fn base_ref() -> BranchName {
    passing().pull.base
}

/// Lands [`passing`] on a fake that `prepare` scripts the branch reads of, giving the head
/// branch's fact and the fake.
async fn land_reading_branches(prepare: impl FnOnce(&FakeTracker)) -> (HeadBranch, FakeTracker) {
    let spec = passing();
    let fake = seed(&spec);
    prepare(&fake);
    let report = land_on(&fake, &spec).await.unwrap();
    let Outcome::Merged(landed) = report.outcome else {
        panic!("not merged: {:?}", report.outcome);
    };
    (landed.head_branch, fake)
}

#[tokio::test]
async fn a_head_branch_gone_after_the_merge_is_deleted_once_the_base_reads() {
    let (head_branch, fake) = land_reading_branches(|fake| {
        fake.set_branch_head(&base_ref(), other_sha());
        fake.script_branch_reads(&head_ref(), vec![Ok(sha()), Ok(sha())]);
    })
    .await;
    assert_eq!(head_branch, HeadBranch::Deleted);
    assert_eq!(head_branch.name(), "deleted");
    // Two reads that found it, one that did not, and the confirming one after the base read.
    assert_eq!(fake.branch_reads(&head_ref()), 4);
    assert_eq!(fake.branch_reads(&base_ref()), 1);
}

#[tokio::test]
async fn a_refused_first_head_read_is_no_deletion() {
    let (head_branch, fake) = land_reading_branches(|fake| {
        fake.set_branch_head(&base_ref(), other_sha());
        fake.script_branch_reads(
            &head_ref(),
            vec![Err(RepoReadError::Inaccessible), Ok(sha())],
        );
    })
    .await;
    assert_eq!(head_branch, HeadBranch::Kept(sha()));
    assert_eq!(fake.branch_reads(&head_ref()), 2);
    assert_eq!(fake.branch_reads(&base_ref()), 1);
}

#[tokio::test]
async fn a_head_branch_still_there_is_kept_after_the_bounded_wait() {
    let (head_branch, fake) = land_reading_branches(|fake| {
        fake.set_branch_head(&head_ref(), sha());
        fake.set_branch_head(&base_ref(), other_sha());
    })
    .await;
    assert_eq!(head_branch, HeadBranch::Kept(sha()));
    assert_eq!(head_branch.name(), "kept");
    assert_eq!(fake.branch_reads(&head_ref()), HEAD_BRANCH_RETRIES + 1);
    assert_eq!(fake.branch_reads(&base_ref()), 0);
}

#[tokio::test]
async fn a_gone_head_with_an_unreadable_base_is_unknown() {
    let (head_branch, fake) = land_reading_branches(|_| {}).await;
    assert_eq!(
        head_branch,
        HeadBranch::Unknown(RepoReadError::Inaccessible)
    );
    assert_eq!(head_branch.name(), "unknown");
    assert_eq!(fake.branch_reads(&head_ref()), 1);
    assert_eq!(fake.branch_reads(&base_ref()), 1);
}

#[tokio::test]
async fn a_rate_limited_head_read_is_unknown_and_reads_no_base() {
    let (head_branch, fake) = land_reading_branches(|fake| {
        fake.set_branch_head(&base_ref(), other_sha());
        fake.script_branch_reads(
            &head_ref(),
            vec![Err(RepoReadError::RateLimited { retry_after: None })],
        );
    })
    .await;
    assert!(matches!(
        head_branch,
        HeadBranch::Unknown(ref error) if error.is_rate_limited()
    ));
    assert_eq!(fake.branch_reads(&head_ref()), 1);
    assert_eq!(fake.branch_reads(&base_ref()), 0);
}

#[tokio::test]
async fn a_dry_run_reads_the_pull_request_conversation_through_the_pull_request_read() {
    let (result, fake) = run_spec(&dry(passing())).await;
    assert_eq!(result.unwrap().outcome, Outcome::Passed);
    assert_eq!(fake.pull_conversation_reads(), 1);
}

#[tokio::test]
async fn a_refusal_and_a_dry_run_read_no_branch() {
    let mut refused = passing();
    refused.merges = vec![FakeMerge::NotMergeable];
    let (result, fake) = run_spec(&refused).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Refused(_)));
    assert_eq!(fake.branch_reads(&head_ref()), 0);
    assert_eq!(fake.branch_reads(&base_ref()), 0);
    let (result, fake) = run_spec(&dry(passing())).await;
    assert_eq!(result.unwrap().outcome, Outcome::Passed);
    assert_eq!(fake.branch_reads(&head_ref()), 0);
    assert_eq!(fake.branch_reads(&base_ref()), 0);
}

#[tokio::test]
async fn an_earlier_approval_edited_after_a_later_one_does_not_withdraw_it() {
    let mut spec = passing();
    let mut earlier = approval(499, EARLIER);
    earlier.updated_at = LATER.to_owned();
    spec.comments.insert(0, earlier);
    check_case("two approvals of the sha", &spec, Expect::Merged).await;
}

#[tokio::test]
async fn a_keeper_thread_reply_never_withdraws_the_approval() {
    let mut spec = passing();
    spec.inline = vec![inline(
        9200,
        KEEPER,
        &format!("Fixed in {} (address round 1).", sha().0),
        LATER,
        LATER,
    )];
    check_case("a keeper thread reply", &spec, Expect::Merged).await;
}

// --- answered threads -----------------------------------------------------------------------

const ADDRESS_1: &str = "---\nstatus: complete\nartefact: address\nquestions: []\nreason: ''\n\
    responses:\n\
    \x20 - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }\n\
    \x20 - { finding: F2, response: disputed, detail: It holds. }\n\
    ---\n# Address round 1: the land port\n\n1 fixed, 1 disputed, 0 left.\n";

const ADDRESS_2: &str = "---\nstatus: complete\nartefact: address\nquestions: []\nreason: ''\n\
    responses:\n\
    \x20 - { finding: F4, response: fixed, commit: def5678, detail: Fixed. }\n\
    ---\n# Address round 2: the land port\n";

fn review_round(round: u64, findings: bool) -> String {
    let findings = if findings {
        "findings:\n  - { id: F7, severity: major, location: a.rs, claim: It breaks., evidence: A \
         test., suggested_fix: Fix it. }\n"
    } else {
        "findings: []\n"
    };
    format!(
        "---\nstatus: complete\nartefact: review\nquestions: []\nreason: ''\n{findings}---\n# \
         Review round {round}: the land port\n"
    )
}

fn finding(id: &str, round: u64) -> String {
    format!("🟠 **{id} · major** (round {round}): It breaks.")
}

/// A passing PR with three open bee threads of round 1 (F1 fixed, F2 disputed, F3 unanswered),
/// and the address artefacts given by number.
fn with_threads(address: Vec<u64>, review: Vec<u64>, artifacts: Vec<(u64, String)>) -> Spec {
    let mut spec = passing();
    spec.threads = vec![
        thread("T1", false, Some(&finding("F1", 1))),
        thread("T2", false, Some(&finding("F2", 1))),
        thread("T3", false, Some(&finding("F3", 1))),
    ];
    spec.mode = SpecMode::Issue {
        issue: PR,
        address,
        review,
    };
    spec.artifacts = artifacts;
    spec
}

#[tokio::test]
async fn resolve_threads_without_recorded_address_rounds_leaves_every_thread_open() {
    let spec = with_threads(Vec::new(), Vec::new(), Vec::new());
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert!(report.resolved.is_empty());
    assert!(resolutions(&fake).is_empty());
    let Outcome::Refused(refusals) = report.outcome else {
        panic!("not refused");
    };
    assert_eq!(refusals[0].reason, Reason::UnresolvedThreads);
    assert_eq!(refusals[0].detail, "3 review thread(s) unresolved");
}

#[tokio::test]
async fn resolve_threads_resolves_only_the_fixed_findings_thread_reading_a_recorded_round_once() {
    let spec = with_threads(vec![11, 11], Vec::new(), vec![(11, ADDRESS_1.to_owned())]);
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert_eq!(
        resolutions(&fake),
        [(
            "T1".to_owned(),
            format!("Fixed in {} (address round 1).", sha().0)
        )]
    );
    assert_eq!(fake.artifact_reads(&IssueNumber(PR), 11), 1);
    // F2 (disputed) and F3 (no response) stay open.
    let Outcome::Refused(refusals) = report.outcome else {
        panic!("not refused");
    };
    assert_eq!(refusals[0].detail, "2 review thread(s) unresolved");
    // Resolutions stay when a later guard refuses.
    assert!(fake.threads(&PrNumber(PR))[0].resolved);
}

#[tokio::test]
async fn resolve_threads_leaves_an_unreadable_rounds_threads_open_and_resolves_the_other_rounds() {
    let mut spec = with_threads(
        vec![11, 12],
        Vec::new(),
        vec![
            (
                11,
                ADDRESS_1.replace("artefact: address", "artefact: address\nbogus: 1"),
            ),
            (12, ADDRESS_2.to_owned()),
        ],
    );
    spec.threads
        .push(thread("T4", false, Some(&finding("F4", 2))));
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert_eq!(
        resolutions(&fake)
            .iter()
            .map(|(thread, _)| thread.as_str())
            .collect::<Vec<_>>(),
        ["T4"]
    );
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
}

#[tokio::test]
async fn resolve_threads_skips_an_address_artefact_without_its_title_and_resolves_the_other_rounds()
{
    let mut spec = with_threads(
        vec![11, 12],
        Vec::new(),
        vec![
            (
                11,
                ADDRESS_1.replace("# Address round 1: the land port", "# Something else"),
            ),
            (12, ADDRESS_2.to_owned()),
        ],
    );
    spec.threads
        .push(thread("T4", false, Some(&finding("F4", 2))));
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert_eq!(resolutions(&fake).len(), 1);
    assert_eq!(resolutions(&fake)[0].0, "T4");
    assert!(
        report.skipped[0].contains("# Address round N:"),
        "{:?}",
        report.skipped
    );
}

#[tokio::test]
async fn resolve_threads_skips_a_recorded_number_with_no_artefact_and_resolves_the_rounds_after_it()
{
    let mut spec = with_threads(vec![11, 12], Vec::new(), vec![(12, ADDRESS_2.to_owned())]);
    spec.threads
        .push(thread("T4", false, Some(&finding("F4", 2))));
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert_eq!(resolutions(&fake)[0].0, "T4");
    assert!(
        report.skipped[0].contains("address artefact 11 cannot be read"),
        "{:?}",
        report.skipped
    );
}

#[tokio::test]
async fn a_later_passing_review_round_accepts_the_open_disputes_and_the_pr_lands() {
    let spec = with_threads(
        vec![11],
        vec![21, 22],
        vec![
            (11, ADDRESS_1.to_owned()),
            (21, review_round(1, true)),
            (22, review_round(2, false)),
        ],
    );
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged(_)),
        "{:?}",
        report.outcome
    );
    let resolved = resolutions(&fake);
    assert_eq!(resolved.len(), 3);
    assert_eq!(
        resolved[0].1,
        format!("Fixed in {} (address round 1).", sha().0)
    );
    let accepted = format!(
        "Dispute accepted: review round 2 ([review](https://github.com/{REPO}/issues/{PR}/artifacts/22)) \
         passed without raising it again."
    );
    assert_eq!(resolved[1], ("T2".to_owned(), accepted.clone()));
    assert_eq!(resolved[2], ("T3".to_owned(), accepted));
}

#[tokio::test]
async fn a_review_round_without_a_findings_list_accepts_nothing_and_is_skipped() {
    let no_findings = review_round(2, false).replace("findings: []\n", "");
    let spec = with_threads(Vec::new(), vec![22], vec![(22, no_findings)]);
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert!(resolutions(&fake).is_empty());
    assert!(report.resolved.is_empty());
    assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
    assert!(matches!(report.outcome, Outcome::Refused(_)));
}

#[tokio::test]
async fn a_passing_round_accepts_no_thread_of_its_own_round_or_later() {
    let mut spec = with_threads(Vec::new(), vec![21], vec![(21, review_round(1, false))]);
    // A thread whose round cannot be read is accepted too.
    spec.threads
        .push(thread("T5", false, Some("**F5 · minor** no round")));
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert_eq!(
        resolutions(&fake)
            .iter()
            .map(|(thread, _)| thread.as_str())
            .collect::<Vec<_>>(),
        ["T5"]
    );
    assert!(matches!(report.outcome, Outcome::Refused(_)));
}

#[tokio::test]
async fn only_the_bees_threads_are_resolved() {
    let mut spec = with_threads(vec![11], Vec::new(), vec![(11, ADDRESS_1.to_owned())]);
    spec.threads[0].first_author = Some(login("zmij"));
    let (_, fake) = run_spec(&spec).await;
    assert!(resolutions(&fake).is_empty());
    // The REST form of the login, with `[bot]`, counts too.
    let mut spec = with_threads(vec![11], Vec::new(), vec![(11, ADDRESS_1.to_owned())]);
    spec.threads[0].first_author = Some(login(BEE));
    let (_, fake) = run_spec(&spec).await;
    assert_eq!(resolutions(&fake).len(), 1);
}

#[tokio::test]
async fn a_persons_comment_in_a_bee_thread_keeps_it_open_and_refuses_the_landing() {
    let objecting = |author: Option<&str>| {
        let mut spec = with_threads(
            vec![11],
            vec![22],
            vec![(11, ADDRESS_1.to_owned()), (22, review_round(2, false))],
        );
        spec.threads[0].later_authors = vec![Some(login("mintswarm-dev-bee")), author.map(login)];
        spec
    };
    // T1 is fixed and the passing round accepts the others; T1 alone has the objection. An author
    // GitHub does not name counts as a person.
    for author in [Some("zmij"), None] {
        let (result, fake) = run_spec(&objecting(author)).await;
        assert!(matches!(result.unwrap().outcome, Outcome::Refused(_)));
        let resolved: Vec<_> = resolutions(&fake).into_iter().map(|(id, _)| id).collect();
        assert_eq!(resolved, ["T2", "T3"], "{author:?}");
    }
    // Our own Apps' later comments are no objection.
    let (result, fake) = run_spec(&objecting(Some("mintswarm-dev-keeper"))).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert_eq!(resolutions(&fake).len(), 3);
}

#[tokio::test]
async fn a_refused_thread_write_fails_the_landing_and_writes_nothing_after_it() {
    // GitHub refuses the keeper's resolve of the first answered thread: the landing stops with
    // the tracker's error, before the next thread, any check or the merge.
    let spec = with_threads(
        vec![11],
        vec![22],
        vec![(11, ADDRESS_1.to_owned()), (22, review_round(2, false))],
    );
    let fake = seed(&spec);
    fake.refuse_thread("T1");
    let base = BranchName(spec.base.clone());
    let keeper = login(KEEPER);
    let bee = login(BEE);
    let head = sha();
    let (address, review) = (vec![11], vec![22]);
    let request = Request {
        repo: &spec.repo,
        base: &base,
        required_ci: &spec.required_ci,
        pr: spec.pull.number.clone(),
        sha: &head,
        mode: Mode::Issue {
            issue: IssueNumber(PR),
            address: &address,
            review: &review,
        },
        keeper: &keeper,
        bee: &bee,
        merge: &spec.merge,
        dry_run: false,
        retry_delay: Duration::ZERO,
        on_wait: OnWait(&|_| {}),
    };
    let tokens = HeldToken(Token::new(MERGE_TOKEN.to_owned(), u64::MAX));
    let result = land(&fake, &tokens, &request).await;
    assert!(
        matches!(result, Err(LandError::Tracker(FakeTrackerError::Refused))),
        "{result:?}"
    );
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert!(!fake.pull(&PrNumber(PR)).unwrap().merged);
    assert!(
        fake.threads(&PrNumber(PR))
            .iter()
            .all(|thread| !thread.resolved)
    );
}

#[tokio::test]
async fn a_dry_run_writes_no_thread_and_counts_the_answered_ones_resolved() {
    let mut spec = with_threads(
        vec![11],
        vec![22],
        vec![(11, ADDRESS_1.to_owned()), (22, review_round(2, false))],
    );
    spec.dry_run = true;
    let (result, fake) = run_spec(&spec).await;
    let report = result.unwrap();
    assert_eq!(report.outcome, Outcome::Passed);
    assert_eq!(report.resolved.len(), 3);
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert!(!fake.threads(&PrNumber(PR))[0].resolved);
}

#[tokio::test]
async fn resolution_turning_blocked_clean_lands() {
    let mut spec = with_threads(
        vec![11],
        vec![22],
        vec![(11, ADDRESS_1.to_owned()), (22, review_round(2, false))],
    );
    let clean = spec.pull.clone();
    spec.pull.mergeable_state = Some("blocked".to_owned());
    spec.changes = vec![FakeChange::Pull(Box::new(clean))];
    check_case("blocked turns clean", &spec, Expect::Merged).await;
}

#[tokio::test]
async fn a_mergeable_briefly_null_after_resolution_still_lands() {
    let mut spec = with_threads(
        vec![11],
        vec![22],
        vec![(11, ADDRESS_1.to_owned()), (22, review_round(2, false))],
    );
    let known = spec.pull.clone();
    let mut unknown = known.clone();
    unknown.mergeable = None;
    spec.changes = vec![
        FakeChange::Pull(Box::new(unknown)),
        FakeChange::Pull(Box::new(known)),
    ];
    check_case("mergeable briefly null", &spec, Expect::Merged).await;
}

#[tokio::test]
async fn a_closed_pr_or_a_moved_head_gets_no_thread_write() {
    let answered = || {
        with_threads(
            vec![11],
            vec![22],
            vec![(11, ADDRESS_1.to_owned()), (22, review_round(2, false))],
        )
    };
    let mut spec = answered();
    spec.pull.state = "closed".to_owned();
    let (_, fake) = run_spec(&spec).await;
    assert!(resolutions(&fake).is_empty());
    let mut spec = answered();
    spec.pull.head = other_sha();
    let (result, fake) = run_spec(&spec).await;
    assert!(resolutions(&fake).is_empty());
    let Outcome::Refused(refusals) = result.unwrap().outcome else {
        panic!("not refused");
    };
    assert!(
        refusals
            .iter()
            .any(|refusal| refusal.reason == Reason::HeadNotApproved)
    );
}

#[tokio::test]
async fn land_skips_unrequired_keeper_runs_and_flags_required_ones() {
    let keeper_run = |id: u64, name: &str, conclusion: &str| CheckRun {
        id,
        name: name.to_owned(),
        status: "completed".to_owned(),
        conclusion: Some(conclusion.to_owned()),
        app: Some(KEEPER_APP.to_owned()),
        suite: Some(20),
    };
    let with_keeper_runs = |runs: Vec<CheckRun>| {
        let mut spec = passing();
        let mut keeper_suite = suite(20, KEEPER_APP, u64::try_from(runs.len()).unwrap());
        keeper_suite.conclusion = Some("failure".to_owned());
        spec.runs.extend(runs);
        spec.suites.push(keeper_suite);
        spec
    };
    check_case(
        "a keeper run at failure outside required_checks lands",
        &with_keeper_runs(vec![keeper_run(20, "mintswarm/review", "failure")]),
        Expect::Merged,
    )
    .await;
    check_case(
        "a required keeper run at action_required refuses",
        &with_keeper_runs(vec![
            keeper_run(20, "mintswarm/review", "failure"),
            keeper_run(21, CLA, "action_required"),
        ]),
        Expect::Refused(&[Reason::RunNotSucceeded]),
    )
    .await;
}

/// `names` as a required CI list.
fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// [`passing`] requiring `[ci, gates]`, with a passing `ci` run in its own suite 11.
fn with_ci() -> Spec {
    let mut spec = passing();
    spec.required_ci = names(&["ci", "gates"]);
    spec.runs.push(run(30, "ci", Some(11)));
    spec.suites.push(suite(11, "github-actions", 1));
    spec
}

/// The refusals of `spec`, which must be refused.
async fn refusals(spec: &Spec) -> Vec<Refusal> {
    let (result, fake) = run_spec(spec).await;
    let report = result.expect("the land operation runs");
    assert!(merges(&fake).is_empty());
    match report.outcome {
        Outcome::Refused(refusals) => refusals,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn land_requires_each_listed_required_ci_check() {
    check_case("ci and gates both pass", &with_ci(), Expect::Merged).await;
    let mut missing = with_ci();
    missing.runs.retain(|run| run.name != "ci");
    missing.suites.retain(|suite| suite.id != 11);
    let refused = refusals(&missing).await;
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(refused[0].reason, Reason::NoRequiredCiCheck);
    assert!(refused[0].detail.contains("ci"), "{refused:?}");
    let mut failed = with_ci();
    run_mut(&mut failed, 30).conclusion = Some("failure".to_owned());
    check_case(
        "a failed ci run",
        &failed,
        Expect::Refused(&[Reason::RunNotSucceeded]),
    )
    .await;
    let mut skipped = with_ci();
    let mut release = run(31, "release build", Some(11));
    release.conclusion = Some("skipped".to_owned());
    skipped.runs.push(release);
    check_case(
        "a skipped run in the ci run's suite",
        &skipped,
        Expect::Refused(&[Reason::RunNotSucceeded]),
    )
    .await;
    let mut foreign = with_ci();
    let mut impostor = run(32, "impostor-check", Some(11));
    impostor.app = Some("impostor".to_owned());
    foreign.runs.push(impostor);
    check_case(
        "a foreign run in the ci run's suite",
        &foreign,
        Expect::Refused(&[Reason::ForeignRequiredCiRun]),
    )
    .await;
}

#[tokio::test]
async fn land_refuses_presence_before_suites_whatever_the_list_order() {
    let mut ci_missing = passing();
    ci_missing.required_ci = names(&["ci", "gates"]);
    ci_missing.suites[0].id = 8;
    let reasons: Vec<Reason> = refusals(&ci_missing)
        .await
        .iter()
        .map(|refusal| refusal.reason)
        .collect();
    assert_eq!(
        reasons,
        [Reason::NoRequiredCiCheck, Reason::RequiredCiSuiteMissing]
    );
    let mut gates_missing = passing();
    gates_missing.required_ci = names(&["gates", "ci"]);
    gates_missing.runs.retain(|run| run.name != "gates");
    gates_missing.runs.push(run(30, "ci", Some(11)));
    let reasons: Vec<Reason> = refusals(&gates_missing)
        .await
        .iter()
        .map(|refusal| refusal.reason)
        .collect();
    assert_eq!(
        reasons,
        [Reason::NoRequiredCiCheck, Reason::RequiredCiSuiteMissing]
    );
}

#[tokio::test]
async fn two_gates_runs_in_one_suite_each_report_its_foreign_run() {
    let mut spec = passing();
    spec.runs.push(run(4, "gates", Some(7)));
    run_mut(&mut spec, 2).app = Some("impostor".to_owned());
    let refused = refusals(&spec).await;
    let foreign: Vec<&Refusal> = refused
        .iter()
        .filter(|refusal| refusal.reason == Reason::ForeignRequiredCiRun)
        .collect();
    assert_eq!(foreign.len(), 2, "{refused:?}");
    assert_eq!(foreign[0].detail, foreign[1].detail);
}

#[tokio::test]
async fn land_takes_a_listed_check_alone_without_gates() {
    let mut ci_only = passing();
    ci_only.required_ci = names(&["ci"]);
    ci_only.runs = vec![run(30, "ci", Some(11))];
    ci_only.suites = vec![suite(11, "github-actions", 1)];
    check_case(
        "a passing ci run and no gates run",
        &ci_only,
        Expect::Merged,
    )
    .await;
    let mut gates_only = passing();
    gates_only.required_ci = names(&["ci"]);
    check_case(
        "a gates-only head when ci is required",
        &gates_only,
        Expect::Refused(&[Reason::NoRequiredCiCheck]),
    )
    .await;
}

#[tokio::test]
async fn an_empty_required_ci_requires_no_check_but_judges_every_present_one() {
    let none = |change: fn(&mut Spec)| {
        let mut spec = dry(passing());
        spec.required_ci = Vec::new();
        change(&mut spec);
        spec
    };
    check_case(
        "no CI runs at all",
        &none(|spec| {
            spec.runs.clear();
            spec.suites.clear();
        }),
        Expect::Passed,
    )
    .await;
    check_case(
        "a failed github-actions run",
        &none(|spec| run_mut(spec, 1).conclusion = Some("failure".to_owned())),
        Expect::Refused(&[Reason::RunNotSucceeded]),
    )
    .await;
    check_case(
        "a pending suite",
        &none(|spec| {
            spec.suites[0].status = Some("in_progress".to_owned());
            spec.suites[0].conclusion = None;
        }),
        Expect::Refused(&[Reason::SuiteNotSucceeded]),
    )
    .await;
    check_case(
        "a skipped run and suite",
        &none(|spec| {
            run_mut(spec, 3).conclusion = Some("skipped".to_owned());
            spec.suites[0].conclusion = Some("skipped".to_owned());
        }),
        Expect::Passed,
    )
    .await;
    check_case(
        "a keeper suite still running",
        &none(|spec| {
            let mut keeper = suite(20, KEEPER_APP, 1);
            keeper.status = Some("in_progress".to_owned());
            keeper.conclusion = None;
            spec.suites.push(keeper);
            let mut review = run(20, "mintswarm/review", Some(20));
            review.app = Some(KEEPER_APP.to_owned());
            review.status = "in_progress".to_owned();
            review.conclusion = None;
            spec.runs.push(review);
        }),
        Expect::Passed,
    )
    .await;
}

/// The keeper's own `mintswarm/landing` run on the head, completed with `conclusion`, or still in
/// progress for `None`.
fn keeper_landing(conclusion: Option<&str>) -> CheckRun {
    CheckRun {
        id: 40,
        name: LANDING_CHECK.to_owned(),
        status: if conclusion.is_some() {
            "completed"
        } else {
            "in_progress"
        }
        .to_owned(),
        conclusion: conclusion.map(str::to_owned),
        app: Some(KEEPER_APP.to_owned()),
        suite: Some(41),
    }
}

/// `passing` with the keeper's own `mintswarm/landing` on the head.
fn with_landing(conclusion: Option<&str>) -> Spec {
    let mut spec = passing();
    spec.runs.push(keeper_landing(conclusion));
    spec
}

/// The states of the accepted check run posts, each on the approved head and named
/// `mintswarm/landing`.
fn landing_posts(fake: &FakeTracker) -> Vec<CheckRunState> {
    fake.posted_check_runs()
        .into_iter()
        .map(|post| {
            assert_eq!(post.sha, sha());
            assert_eq!(post.name, LANDING_CHECK);
            post.state
        })
        .collect()
}

/// The index of the one merge call among the fake's writes.
fn merge_index(fake: &FakeTracker) -> usize {
    fake.writes()
        .iter()
        .position(|write| matches!(write, FakeWrite::Merge { .. }))
        .expect("a merge call")
}

#[tokio::test]
async fn a_person_approved_head_at_action_required_or_failure_gets_success_before_the_merge() {
    for conclusion in ["action_required", "failure"] {
        let (result, fake) = run_spec(&with_landing(Some(conclusion))).await;
        assert!(
            matches!(result.unwrap().outcome, Outcome::Merged(_)),
            "{conclusion}"
        );
        assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
        assert!(fake.posted_check_runs()[0].writes_before <= merge_index(&fake));
    }
}

#[tokio::test]
async fn a_head_with_keeper_success_gets_no_post() {
    let (result, fake) = run_spec(&with_landing(Some("success"))).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert!(fake.posted_check_runs().is_empty());
    assert_eq!(merges(&fake).len(), 1);

    // The control: no keeper run, one post.
    let (result, fake) = run_spec(&passing()).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
}

#[tokio::test]
async fn refusals_before_the_post_post_no_check_run() {
    let mut held = passing();
    held.pull.labels.push("hold".to_owned());
    let mut changed = passing();
    let mut pull = changed.pull.clone();
    pull.title = "feat(agents): something else".to_owned();
    changed.changes = vec![FakeChange::Pull(Box::new(pull))];
    for (name, spec) in [("a guard", held), ("ChangedDuringChecks", changed)] {
        let (result, fake) = run_spec(&spec).await;
        assert!(
            matches!(result.unwrap().outcome, Outcome::Refused(_)),
            "{name}"
        );
        assert!(fake.posted_check_runs().is_empty(), "{name}");
        assert!(merges(&fake).is_empty(), "{name}");
    }
    let (_, fake) = run_spec(&dry(passing())).await;
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn a_squash_refused_after_the_post_sets_the_check_back() {
    let earlier = [
        (Some("failure"), CheckRunState::Failure),
        (Some("action_required"), CheckRunState::ActionRequired),
        (None, CheckRunState::InProgress),
    ];
    for refusal in [
        FakeMerge::NotMergeable,
        FakeMerge::HeadMoved { head: other_sha() },
    ] {
        for (conclusion, state) in earlier {
            let mut spec = with_landing(conclusion);
            spec.merges = vec![refusal.clone()];
            let (result, fake) = run_spec(&spec).await;
            assert!(matches!(result.unwrap().outcome, Outcome::Refused(_)));
            assert_eq!(
                landing_posts(&fake),
                vec![CheckRunState::Success, state],
                "{refusal:?} {conclusion:?}"
            );
        }
        // No keeper run before: action_required.
        let mut spec = passing();
        spec.merges = vec![refusal.clone()];
        let (result, fake) = run_spec(&spec).await;
        assert!(matches!(result.unwrap().outcome, Outcome::Refused(_)));
        assert_eq!(
            landing_posts(&fake),
            vec![CheckRunState::Success, CheckRunState::ActionRequired]
        );
    }

    // A restore that fails twice: the refusal's detail says the check stays at success.
    let mut spec = passing();
    spec.merges = vec![FakeMerge::NotMergeable];
    let fake = seed(&spec);
    fake.script_check_posts(vec![None, Some(false), Some(false)]);
    let report = land_on(&fake, &spec).await.unwrap();
    let Outcome::Refused(refusals) = &report.outcome else {
        panic!("not refused: {report:?}");
    };
    assert_eq!(refusals[0].reason, Reason::NotMergeable);
    assert!(refusals[0].detail.contains("stays at success"));
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);

    // A merge that failed and cannot have landed, and one that does not read merged.
    for (lost, expect_merge_error) in [(false, true), (true, false)] {
        let mut spec = passing();
        spec.merges = vec![FakeMerge::Lost { landed: lost }];
        let (result, fake) = run_spec(&spec).await;
        let error = result.unwrap_err();
        if expect_merge_error {
            assert!(matches!(error, LandError::Merge(_)), "{error:?}");
        } else {
            assert!(matches!(error, LandError::NotMerged { .. }), "{error:?}");
        }
        assert_eq!(
            landing_posts(&fake),
            vec![CheckRunState::Success, CheckRunState::ActionRequired]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_says_when_someone_else_changed_the_check_meanwhile() {
    const PAUSE: Duration = Duration::from_secs(600);
    let mut spec = passing();
    spec.merges = vec![FakeMerge::NotMergeable];
    let fake = seed(&spec);
    // The success post lands, and the set-back meets the pause.
    fake.script_check_posts(vec![None]);
    fake.pause_check_posts(PAUSE);
    let theirs = CheckRunContent::new("Landing: yes", "Judged by someone else.");
    let (report, ()) = tokio::join!(land_on(&fake, &spec), async {
        tokio::time::sleep(PAUSE / 2).await;
        fake.put_check_run(&sha(), LANDING_CHECK, CheckRunState::Success, theirs);
    });
    let Outcome::Refused(refusals) = report.unwrap().outcome else {
        panic!("not refused");
    };
    assert_eq!(refusals[0].reason, Reason::NotMergeable);
    assert!(refusals[0].detail.contains("was not set back"));
    assert_eq!(
        landing_posts(&fake),
        vec![CheckRunState::Success, CheckRunState::Success]
    );
}

#[tokio::test]
async fn a_passing_pr_is_merged_after_the_post() {
    let (result, fake) = run_spec(&passing()).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn a_post_that_fails_once_then_lands_still_merges() {
    let spec = passing();
    let fake = seed(&spec);
    fake.script_check_posts(vec![Some(false), None]);
    let report = land_on(&fake, &spec).await.unwrap();
    assert!(matches!(report.outcome, Outcome::Merged(_)));
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn a_post_that_still_fails_refuses_and_asks_for_no_merge() {
    for answers in [vec![Some(false), Some(false)], vec![Some(true)]] {
        let spec = passing();
        let fake = seed(&spec);
        fake.script_check_posts(answers.clone());
        let report = land_on(&fake, &spec).await.unwrap();
        let Outcome::Refused(refusals) = &report.outcome else {
            panic!("{answers:?}: not refused: {report:?}");
        };
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].reason, Reason::LandingCheckNotPosted);
        assert!(merges(&fake).is_empty());
        assert!(fake.posted_check_runs().is_empty());
    }
}

#[tokio::test]
async fn a_pr_that_is_not_a_pipeline_pr_gets_no_post() {
    let mut spec = passing();
    spec.pull.author = Some(login("zmij"));
    let (result, fake) = run_spec(&spec).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert!(fake.posted_check_runs().is_empty());
}

#[tokio::test]
async fn a_glossary_landing_keeps_mintswarm_landing_skipped() {
    let mut spec = glossary();
    spec.runs.push(keeper_landing(Some("skipped")));
    let (result, fake) = run_spec(&spec).await;
    assert!(
        matches!(result.unwrap().outcome, Outcome::Merged(_)),
        "the glossary PR lands"
    );
    assert!(fake.posted_check_runs().is_empty());

    // The control: a pipeline PR landing in issue mode on the same seed posts once.
    let (result, fake) = run_spec(&with_landing(Some("skipped"))).await;
    assert!(matches!(result.unwrap().outcome, Outcome::Merged(_)));
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
}
