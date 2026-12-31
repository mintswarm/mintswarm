//! The keeper's merge against the fake tracker: one passing world, seeded both into the caller's
//! facts and into the fake, changed one thing per case. The fake's writes and a counting token
//! source show what was posted, minted and merged. Facts that change after the caller's reads
//! show the re-read before any record or mint. Each posted refusal is reported with its comment's
//! id. Cases check write sequences and reason classes, never wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mintswarm_config::{
    AWAITING_MERGE, Action, ActionTable, ActionTrust, People, StateOption, StateSettings,
    StatusMode, Trust,
};
use mintswarm_core::keeper::checks::{Facts, LinkedIssue, Reason};
use mintswarm_core::keeper::evaluate as keeper_evaluate;
use mintswarm_core::keeper::land::{HeadBranch, MergeTokens};
use mintswarm_core::keeper::landing_success::{OnWait, RestoreWait};
use mintswarm_core::keeper::merge::{
    Landed, MergeError, Outcome, Posted, Refusal, Report, Request, latest_approval, merge,
};
use mintswarm_core::keeper::shape::{HeadShape, HeadShapes, MemoryHeadShapes};
use mintswarm_core::keeper::skipped::LANDING_CHECK;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::tracker::{
    FakeCall, FakeChange, FakeMerge, FakeTracker, FakeTrackerError, FakeWrite,
};
use mintswarm_domain::approval::{ApprovalGroup, Eligibility, GroupKey};
use mintswarm_domain::codeowners::Owner;
use mintswarm_domain::field::{FieldRef, FieldSource};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::{
    ChangedFile, CheckRun, CheckState, CheckSuite, CombinedStatus, Comment, Issue, IssueType,
    LabelSetter, Login, Merged, PullDetail, RepoRole, RequestedReviewers, Review, ReviewThread,
    SetBy,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{AssignedEvent, CheckRunContent, CheckRunState, Token};
use mintswarm_rules::render::decision::{
    Marker, RefusalLine, answer_of, merge_ready_head, read, refusal_line,
};

const REPO: &str = "mintswarm/mintswarm";
const OWNER: &str = "zmij";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const KEEPER_APP: &str = "mintswarm-dev-keeper";
const BEE: &str = "mintswarm-dev-bee[bot]";
const PR: u64 = 700;
const ISSUE: u64 = 569;
const TITLE: &str = "feat(core): keeper merge";
const APPROVED_AT: &str = "2026-12-01T10:00:00Z";
const LATER: &str = "2026-12-01T11:00:00Z";

fn sha(c: char) -> RevId {
    RevId(std::iter::repeat_n(c, 40).collect())
}

fn head() -> RevId {
    sha('a')
}

/// The base commit the CODEOWNERS file is read at.
fn base_rev() -> RevId {
    sha('f')
}

/// The `msw-state` role's field.
fn state_field() -> FieldRef {
    FieldRef {
        source: FieldSource::Field {
            name: "msw-state".to_owned(),
        },
        options: vec![AWAITING_MERGE.to_owned(), "implementing".to_owned()],
    }
}

fn pr_url() -> String {
    format!("https://github.com/{REPO}/pull/{PR}")
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// Everything the merge reads, owned.
#[derive(Clone, Debug)]
struct World {
    repo: String,
    base: BranchName,
    required_ci: Vec<String>,
    pull: PullDetail,
    issue: Issue,
    state: String,
    ingest: Trust,
    approve_pr: ActionTrust,
    merge: ActionTrust,
    reviews: Vec<Review>,
    comments: Vec<Comment>,
    threads: Vec<ReviewThread>,
    requested: RequestedReviewers,
    runs: Vec<CheckRun>,
    suites: Vec<CheckSuite>,
    statuses: CombinedStatus,
    groups: Vec<ApprovalGroup>,
    roles: BTreeMap<Login, RepoRole>,
    same_shape: Vec<RevId>,
}

fn review(id: u64, author: &str, state: &str, at: &str, commit: RevId) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: Some(at.to_owned()),
        commit: Some(commit),
        url: format!("{}#pullrequestreview-{id}", pr_url()),
        author_is_bot: author.ends_with("[bot]"),
        body: String::new(),
    }
}

fn person_comment(id: u64, body: &str) -> Comment {
    Comment {
        id,
        author: login(OWNER),
        author_is_bot: false,
        body: body.to_owned(),
        created_at: LATER.to_owned(),
        updated_at: LATER.to_owned(),
        url: format!("{}#issuecomment-{id}", pr_url()),
    }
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

fn thread(id: &str, resolved: bool) -> ReviewThread {
    ReviewThread {
        id: id.to_owned(),
        resolved,
        first_author: None,
        first_body: None,
        later_authors: Vec::new(),
    }
}

/// A pipeline pull request, a `mintswarm/` head by the bee, that passes every guard, approved at
/// the head by its one code owner.
fn passing() -> World {
    World {
        repo: REPO.to_owned(),
        base: BranchName("master".to_owned()),
        required_ci: default_required_ci(),
        pull: PullDetail {
            number: PrNumber(PR),
            url: pr_url(),
            title: TITLE.to_owned(),
            state: "open".to_owned(),
            draft: false,
            base: BranchName("master".to_owned()),
            branch: BranchName(format!("mintswarm/{ISSUE}-keeper-merge")),
            head: head(),
            head_repo: Some(REPO.to_owned()),
            labels: vec!["mintswarm".to_owned()],
            mergeable: Some(true),
            mergeable_state: Some("clean".to_owned()),
            merged: false,
            merge_commit: None,
            changed_files: 5,
            author: Some(login(BEE)),
            body: String::new(),
            created_at: "2026-12-01T09:00:00Z".to_owned(),
            merged_at: None,
            merged_by: None,
            updated_at: None,
            closed_at: None,
        },
        issue: Issue {
            number: IssueNumber(ISSUE),
            title: TITLE.to_owned(),
            body: String::new(),
            state: "open".to_owned(),
            labels: vec!["mintswarm".to_owned()],
            issue_type: None,
            type_name: None,
            author: login(OWNER),
            author_is_bot: false,
            url: format!("https://github.com/{REPO}/issues/{ISSUE}"),
            state_reason: None,
            sub_issues: 0,
            blocked_by: 0,
            assignees: Vec::new(),
            updated_at: None,
            closed_at: None,
        },
        state: AWAITING_MERGE.to_owned(),
        ingest: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![login(OWNER)],
            ..Trust::default()
        },
        approve_pr: ActionTrust {
            people: People::Codeowners,
            apps: Vec::new(),
            required_checks: Vec::new(),
        },
        merge: ActionTrust {
            people: People::None,
            apps: vec![KEEPER_APP.to_owned()],
            required_checks: Vec::new(),
        },
        reviews: vec![review(1, OWNER, "APPROVED", APPROVED_AT, head())],
        comments: Vec::new(),
        threads: vec![thread("T1", true)],
        requested: RequestedReviewers::default(),
        runs: vec![run(1, "gates", Some(7)), run(2, "rust-lint", Some(7))],
        suites: vec![CheckSuite {
            id: 7,
            app: Some("github-actions".to_owned()),
            status: Some("completed".to_owned()),
            conclusion: Some("success".to_owned()),
            latest_check_runs_count: 2,
        }],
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
        groups: vec![ApprovalGroup {
            key: GroupKey::Rule {
                line: 1,
                pattern: "*".to_owned(),
            },
            eligible: Eligibility::Owners(vec![Owner::User(login(OWNER))]),
            paths: vec!["file.rs".to_owned()],
        }],
        roles: BTreeMap::from([(login(OWNER), RepoRole::Admin)]),
        same_shape: Vec::new(),
    }
}

impl World {
    fn facts(&self) -> Facts<'_> {
        Facts {
            repo: &self.repo,
            base: &self.base,
            required_ci: &self.required_ci,
            pull: &self.pull,
            linked: Some(LinkedIssue {
                issue: &self.issue,
                state: Some(&self.state),
                trusted: true,
            }),
            approve_pr: &self.approve_pr,
            merge: &self.merge,
            reviews: &self.reviews,
            comments: &self.comments,
            threads: &self.threads,
            requested: &self.requested,
            checks_at: &self.pull.head,
            runs: &self.runs,
            suites: &self.suites,
            statuses: &self.statuses,
            groups: &self.groups,
            roles: &self.roles,
            same_shape: &self.same_shape,
        }
    }

    /// Seeds the fake with the world as it stands, the PR's conversation comments excepted:
    /// the linked issue with its `msw-state`, the roles, and the base branch's tip with a
    /// CODEOWNERS file whose one rule gives the world's approval group over its changed file.
    fn seed(&self, fake: &FakeTracker) {
        let pr = PrNumber(PR);
        fake.add_issue(self.issue.clone());
        fake.put_field(&self.issue.number, state_field().source, &self.state);
        for (login, role) in &self.roles {
            fake.set_role(login.clone(), *role);
        }
        fake.put_file(&base_rev(), ".github/CODEOWNERS", &format!("* @{OWNER}\n"));
        fake.set_branch_head(&self.base, base_rev());
        fake.set_changed_files(
            &pr,
            vec![ChangedFile {
                path: "file.rs".to_owned(),
                previous_path: None,
                status: "modified".to_owned(),
            }],
        );
        fake.add_pull(self.pull.clone());
        fake.set_reviews(&pr, self.reviews.clone());
        fake.set_review_threads(&pr, self.threads.clone());
        fake.set_requested_reviewers(&pr, self.requested.clone());
        fake.set_check_runs(&self.pull.head, self.runs.clone());
        fake.set_check_suites(&self.pull.head, self.suites.clone());
        fake.set_statuses(&self.pull.head, self.statuses.clone());
    }
}

/// A fake seeded with `world`, with the PR's issue and one assignee the keeper assigned.
fn fake_of(world: &World) -> FakeTracker {
    let fake = FakeTracker::new(login(KEEPER)).with_own_logins(vec![login(KEEPER)]);
    fake.add_issue(Issue {
        number: IssueNumber(PR),
        url: pr_url(),
        ..world.issue.clone()
    });
    for comment in &world.comments {
        fake.add_comment(&IssueNumber(PR), comment.clone());
    }
    fake.seed_assignment(
        &IssueNumber(PR),
        AssignedEvent {
            assignee: login("reviewer"),
            actor: Some(login(KEEPER)),
            assigner: Some(login(KEEPER)),
            app: None,
            created_at: Some(APPROVED_AT.to_owned()),
            id: Some(1),
        },
    );
    world.seed(&fake);
    fake
}

/// A change to the world before the caller's reads.
type WorldChange = Box<dyn Fn(&mut World)>;

/// A change to the fake after the caller's reads.
type FakeChangeFn = Box<dyn Fn(&FakeTracker)>;

/// A token source that counts its mints.
#[derive(Debug, Default)]
struct CountingTokens(AtomicUsize);

impl CountingTokens {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl MergeTokens<FakeTracker> for CountingTokens {
    async fn merge_token(&self) -> Result<Token, FakeTrackerError> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Token::new(format!("ghs_merge{n}"), u64::MAX))
    }
}

/// A token source that fails, as the GitHub tracker's does during the merge client's pause after
/// a rate limit.
struct LimitedTokens;

impl MergeTokens<FakeTracker> for LimitedTokens {
    async fn merge_token(&self) -> Result<Token, FakeTrackerError> {
        Err(FakeTrackerError::RateLimited {
            issue: IssueNumber(PR),
            wait: Some(Duration::from_secs(60)),
        })
    }
}

async fn run_merge(
    fake: &FakeTracker,
    tokens: &impl MergeTokens<FakeTracker>,
    world: &World,
) -> Result<Report, MergeError<FakeTrackerError>> {
    run_merge_with_bees(fake, tokens, world, &[login(BEE)]).await
}

async fn run_merge_with_bees(
    fake: &FakeTracker,
    tokens: &impl MergeTokens<FakeTracker>,
    world: &World,
    bees: &[Login],
) -> Result<Report, MergeError<FakeTrackerError>> {
    let keeper = login(KEEPER);
    let state = state_field();
    let base = base_rev();
    let request = Request {
        facts: world.facts(),
        keeper: &keeper,
        state: &state,
        trust: &world.ingest.clone().into(),
        base_rev: &base,
        retry_delay: Duration::ZERO,
        bees,
        on_wait: OnWait(&|_| {}),
    };
    merge(fake, tokens, &request).await
}

/// `world` with the fake's comments on the PR as its conversation comments, as the next
/// evaluation reads them.
fn reread(world: &World, fake: &FakeTracker) -> World {
    World {
        comments: fake.comments(&IssueNumber(PR)),
        ..world.clone()
    }
}

fn posted(fake: &FakeTracker) -> Vec<String> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. } => Some(body),
            _ => None,
        })
        .collect()
}

fn records(fake: &FakeTracker) -> usize {
    posted(fake)
        .iter()
        .filter(|body| read(body) == Some(Marker::MergeReady))
        .count()
}

fn refusals(fake: &FakeTracker, at: &RevId) -> usize {
    posted(fake)
        .iter()
        .filter(|body| read(body) == Some(Marker::MergeRefused(at.clone())))
        .count()
}

fn merges(fake: &FakeTracker) -> Vec<(RevId, String)> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::Merge { sha, title, .. } => Some((sha, title)),
            _ => None,
        })
        .collect()
}

fn releases(fake: &FakeTracker) -> usize {
    fake.writes()
        .iter()
        .filter(|write| matches!(write, FakeWrite::Release { .. }))
        .count()
}

/// That nothing was recorded, minted or merged.
fn assert_untouched(fake: &FakeTracker, tokens: &CountingTokens) {
    assert_eq!(records(fake), 0, "{:?}", fake.writes());
    assert_eq!(tokens.count(), 0);
    assert!(merges(fake).is_empty(), "{:?}", fake.writes());
}

#[tokio::test]
async fn merge_ready_pr_is_recorded_merged_read_back_and_released() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    let writes = fake.writes();
    assert_eq!(writes.len(), 3, "{writes:?}");
    let FakeWrite::PostComment { body, .. } = &writes[0] else {
        panic!("the record first: {writes:?}");
    };
    assert_eq!(read(body), Some(Marker::MergeReady));
    assert_eq!(merge_ready_head(body), Some(head()));
    let FakeWrite::Merge { sha, title, .. } = &writes[1] else {
        panic!("the merge second: {writes:?}");
    };
    assert_eq!(sha, &head());
    assert_eq!(title, &format!("{TITLE} (#{PR})"));
    assert_eq!(
        writes[2],
        FakeWrite::Release {
            issue: IssueNumber(PR),
            logins: vec![login("reviewer")],
        }
    );
    let pull = fake.pull(&PrNumber(PR)).unwrap();
    assert!(pull.merged);
    assert_eq!(pull.head, head());
    assert!(matches!(report.outcome, Outcome::Merged { head: ref at, .. } if at == &head()));
    assert_eq!(report.posted, vec![Posted::Record]);
    assert_eq!(report.line["evaluator"], "keeper-merge");
    assert_eq!(report.line["outcome"], "merged");
    assert_eq!(tokens.count(), 1);
}

/// The creation time the fake gives the linked issue in the landed cases.
const CREATED_AT: &str = "2026-11-30T09:00:00Z";

/// [`passing`] for an implementation issue whose pull request closes it, with the fake dating
/// the issue's creation and merging at [`LATER`].
fn landing() -> (World, FakeTracker) {
    let mut world = passing();
    world.issue.issue_type = Some(IssueType::Implementation);
    world.pull.body = format!("Summary.\n\nCloses #{ISSUE}\n");
    let fake = fake_of(&world);
    fake.set_created_at(&IssueNumber(ISSUE), CREATED_AT);
    fake.set_now(LATER);
    (world, fake)
}

#[tokio::test]
async fn a_merge_at_the_recorded_head_reports_what_it_landed() {
    let (world, fake) = landing();
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(matches!(report.outcome, Outcome::Merged { .. }));
    assert_eq!(
        report.landed,
        Some(Landed {
            pr: PrNumber(PR),
            merged_at: Some(LATER.to_owned()),
            body: world.pull.body.clone(),
            issue: IssueNumber(ISSUE),
            kind: Some(IssueType::Implementation),
            labels: world.issue.labels.clone(),
            created_at: Some(CREATED_AT.to_owned()),
            review: Some(world.reviews[0].clone()),
        })
    );
}

#[tokio::test]
async fn no_run_but_the_merge_at_the_recorded_head_reports_a_landing() {
    // Not ready on the caller's facts.
    let (mut world, fake) = landing();
    world.threads = vec![thread("T1", false)];
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(matches!(report.outcome, Outcome::NotReady { .. }));
    assert_eq!(report.landed, None);

    // Refused by GitHub after the record.
    let (world, fake) = landing();
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Refused { .. }),
        "{report:?}"
    );
    assert_eq!(report.landed, None);

    // The head moved during the merge.
    let (world, fake) = landing();
    fake.script_merge(&PrNumber(PR), FakeMerge::HeadMoved { head: sha('b') });
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::HeadMoved { .. }),
        "{report:?}"
    );
    assert_eq!(report.landed, None);

    // The completion pass on the merged pull request.
    let (world, fake) = landing();
    let tokens = CountingTokens::default();
    let first = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(first.landed.is_some());
    let merged = World {
        pull: fake.pull(&PrNumber(PR)).unwrap(),
        ..reread(&world, &fake)
    };
    let report = run_merge(&fake, &tokens, &merged).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(report.landed, None);

    // Merged, but at another head than the recorded one.
    let (world, fake) = landing();
    let moved = PullDetail {
        head: sha('b'),
        ..world.pull.clone()
    };
    fake.script_reads(&PrNumber(PR), vec![FakeChange::Pull(Box::new(moved))]);
    fake.script_merge(&PrNumber(PR), FakeMerge::Merged(Merged { sha: sha('e') }));
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::MergedAtOtherHead { .. }),
        "{report:?}"
    );
    assert_eq!(report.landed, None);
}

#[test]
fn the_approver_is_the_latest_approved_review_the_first_of_equals() {
    let early = review(1, "a", "APPROVED", APPROVED_AT, head());
    let late = review(2, "b", "APPROVED", LATER, head());
    let tied = review(3, "c", "APPROVED", LATER, head());
    let changes = review(4, "d", "CHANGES_REQUESTED", "2026-12-02T10:00:00Z", head());
    let reviews = [early.clone(), late.clone(), tied, changes.clone()];
    assert_eq!(latest_approval(&reviews), Some(&late));
    assert_eq!(latest_approval(&[changes]), None);
    let pending = Review {
        submitted_at: None,
        ..early.clone()
    };
    assert_eq!(
        latest_approval(&[pending.clone(), early.clone()]),
        Some(&early)
    );
    assert_eq!(
        latest_approval(std::slice::from_ref(&pending)),
        Some(&pending)
    );
}

#[tokio::test]
async fn one_token_per_merge_call() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(tokens.count(), merges(&fake).len());
    assert_eq!(tokens.count(), 1);

    // A crash after the record: the merge's fate is lost, and the next run merges with no
    // second record.
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.script_merge(&PrNumber(PR), FakeMerge::Lost { landed: false });
    let error = run_merge(&fake, &tokens, &world).await.unwrap_err();
    assert!(matches!(error, MergeError::Merge(_)), "{error:?}");
    assert_eq!(records(&fake), 1);
    let again = reread(&world, &fake);
    let report = run_merge(&fake, &tokens, &again).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(records(&fake), 1, "{:?}", fake.writes());
    assert_eq!(merges(&fake).len(), 2);
    assert_eq!(tokens.count(), merges(&fake).len());
}

#[tokio::test]
async fn no_token_when_not_merge_ready() {
    let cases: Vec<(&str, WorldChange)> = vec![
        (
            "an unresolved thread",
            Box::new(|world| world.threads = vec![thread("T1", false)]),
        ),
        (
            "a hold label",
            Box::new(|world| world.pull.labels.push("hold".to_owned())),
        ),
        (
            "an Approve comment alone",
            Box::new(|world| {
                world.reviews = Vec::new();
                world.comments = vec![person_comment(90, "Approve")];
            }),
        ),
    ];
    for (name, change) in cases {
        let mut world = passing();
        change(&mut world);
        let fake = fake_of(&world);
        let tokens = CountingTokens::default();
        let report = run_merge(&fake, &tokens, &world).await.unwrap();
        assert!(
            matches!(report.outcome, Outcome::NotReady { .. }),
            "{name}: {report:?}"
        );
        assert_untouched(&fake, &tokens);
        assert_eq!(report.line["merge_ready"], false, "{name}");
    }
}

#[tokio::test]
async fn a_bot_approval_alone_puts_no_approval_in_play() {
    let mut world = passing();
    world.reviews = vec![review(1, KEEPER, "APPROVED", APPROVED_AT, head())];
    world.roles = BTreeMap::new();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    let Outcome::NotReady { reasons, refused } = &report.outcome else {
        panic!("not ready: {report:?}");
    };
    assert!(!reasons.is_empty());
    assert!(!refused);
    assert_eq!(refusals(&fake, &head()), 0, "{:?}", fake.writes());
    assert_untouched(&fake, &tokens);

    world
        .reviews
        .push(review(2, OWNER, "APPROVED", LATER, sha('b')));
    let fake = fake_of(&world);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::NotReady { refused: true, .. }),
        "{report:?}"
    );
    assert_eq!(refusals(&fake, &head()), 1, "{:?}", fake.writes());
}

#[tokio::test]
async fn changes_requested_after_reads_refuses_before_record() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    // The approver's own later Request changes review withdraws the approval (#548 decision 10).
    fake.set_reviews(
        &PrNumber(PR),
        vec![
            review(1, OWNER, "APPROVED", APPROVED_AT, head()),
            review(2, OWNER, "CHANGES_REQUESTED", LATER, head()),
        ],
    );
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    let Outcome::Refused {
        reasons, recorded, ..
    } = &report.outcome
    else {
        panic!("refused: {report:?}");
    };
    assert!(!recorded);
    assert!(reasons.contains(&Reason::NotCovered), "{reasons:?}");
    assert_eq!(refusals(&fake, &head()), 1);
    assert_untouched(&fake, &tokens);
    assert_eq!(report.line["merge_ready"], true);
}

#[tokio::test]
async fn facts_failing_after_reads_refuse_before_record() {
    let mut failed = run(2, "rust-lint", Some(7));
    failed.conclusion = Some("failure".to_owned());
    let cases: Vec<(&str, Reason, FakeChangeFn)> = vec![
        (
            "an unresolved thread",
            Reason::UnresolvedThreads,
            Box::new(|fake| fake.set_review_threads(&PrNumber(PR), vec![thread("T1", false)])),
        ),
        (
            "a failed check run",
            Reason::RunNotSucceeded,
            Box::new(move |fake| {
                fake.set_check_runs(&head(), vec![run(1, "gates", Some(7)), failed.clone()]);
            }),
        ),
        (
            "a re-requested review",
            Reason::ReviewRerequested,
            Box::new(|fake| {
                fake.set_requested_reviewers(
                    &PrNumber(PR),
                    RequestedReviewers {
                        users: vec![login(OWNER)],
                        ..RequestedReviewers::default()
                    },
                );
            }),
        ),
        (
            "a hold label",
            Reason::Hold,
            Box::new(|fake| {
                let mut pull = fake.pull(&PrNumber(PR)).unwrap();
                pull.labels.push("hold".to_owned());
                fake.add_pull(pull);
            }),
        ),
        (
            "the issue moved out of awaiting merge",
            Reason::IssueNotAwaitingMerge,
            Box::new(|fake| {
                fake.put_field(&IssueNumber(ISSUE), state_field().source, "implementing");
            }),
        ),
        (
            "the issue lost its trust label",
            Reason::IssueUntrusted,
            Box::new(|fake| {
                let mut issue = passing().issue;
                issue.labels = Vec::new();
                fake.add_issue(issue);
            }),
        ),
        (
            "an outsider set the trust label again",
            Reason::IssueUntrusted,
            Box::new(|fake| label_set_by(fake, ISSUE, Some("stranger"))),
        ),
        (
            "the approver lost write access",
            Reason::NotCovered,
            Box::new(|fake| fake.set_role(login(OWNER), RepoRole::Read)),
        ),
        (
            "the base moved",
            Reason::ChangedDuringChecks,
            Box::new(|fake| {
                fake.put_file(&sha('9'), ".github/CODEOWNERS", &format!("* @{OWNER}\n"));
                fake.set_branch_head(&BranchName("master".to_owned()), sha('9'));
            }),
        ),
        (
            "the base moved to a CODEOWNERS file naming another owner",
            Reason::NotCovered,
            Box::new(|fake| {
                fake.put_file(&sha('9'), ".github/CODEOWNERS", "* @someone\n");
                fake.set_branch_head(&BranchName("master".to_owned()), sha('9'));
            }),
        ),
    ];
    for (name, reason, change) in cases {
        let world = passing();
        let fake = fake_of(&world);
        let tokens = CountingTokens::default();
        change(&fake);
        let report = run_merge(&fake, &tokens, &world).await.unwrap();
        let Outcome::Refused {
            reasons, recorded, ..
        } = &report.outcome
        else {
            panic!("{name}: refused: {report:?}");
        };
        assert!(!recorded, "{name}");
        assert!(reasons.contains(&reason), "{name}: {reasons:?}");
        assert_eq!(refusals(&fake, &head()), 1, "{name}");
        assert_untouched(&fake, &tokens);
    }
}

#[tokio::test]
async fn head_moved_before_merge_is_refused_once() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.move_head(&PrNumber(PR), sha('c'));
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(
        report.outcome,
        Outcome::HeadMoved {
            head: head(),
            recorded: false,
        }
    );
    assert_eq!(refusals(&fake, &head()), 1);
    assert_eq!(posted(&fake).len(), 1);
    assert_untouched(&fake, &tokens);
    assert_eq!(report.line["reasons"][0], "HeadNotApproved");

    // The same facts again, with the refusal among the comments: nothing more.
    let again = reread(&world, &fake);
    run_merge(&fake, &tokens, &again).await.unwrap();
    assert_eq!(posted(&fake).len(), 1);
    assert_untouched(&fake, &tokens);
}

#[tokio::test]
async fn head_moved_during_merge_is_refused_once() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.script_merge(&PrNumber(PR), FakeMerge::HeadMoved { head: sha('c') });
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(
        report.outcome,
        Outcome::HeadMoved {
            head: head(),
            recorded: true,
        }
    );
    assert_eq!(records(&fake), 1);
    assert_eq!(refusals(&fake, &head()), 1);
    assert_eq!(merges(&fake).len(), 1);
    assert_eq!(tokens.count(), 1);
    assert!(!fake.pull(&PrNumber(PR)).unwrap().merged);
    assert_eq!(releases(&fake), 0);

    // A refused call.
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(
        report.outcome,
        Outcome::Refused {
            head: head(),
            reasons: vec![Reason::NotMergeable],
            recorded: true,
        }
    );
    assert_eq!(refusals(&fake, &head()), 1);
    assert_eq!(tokens.count(), 1);
    assert!(!fake.pull(&PrNumber(PR)).unwrap().merged);
    assert_eq!(releases(&fake), 0);
}

#[tokio::test]
async fn refusal_once_per_head_and_reason_set() {
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 1);

    // Same head, same reasons.
    let world = reread(&world, &fake);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(
        report.outcome,
        Outcome::NotReady {
            reasons: vec![Reason::UnresolvedThreads],
            refused: false,
        }
    );
    assert_eq!(refusals(&fake, &head()), 1);

    // Same head, another reason set.
    let mut held = reread(&world, &fake);
    held.pull.labels.push("hold".to_owned());
    run_merge(&fake, &tokens, &held).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 2);

    // Back to the first set: the latest refusal at the head lists the hold, so one more.
    let back = reread(&world, &fake);
    run_merge(&fake, &tokens, &back).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 3);
    let back = reread(&world, &fake);
    run_merge(&fake, &tokens, &back).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 3);

    // A new head.
    let mut moved = reread(&world, &fake);
    moved.pull.head = sha('d');
    run_merge(&fake, &tokens, &moved).await.unwrap();
    assert_eq!(refusals(&fake, &sha('d')), 1);
    assert_eq!(refusals(&fake, &head()), 3);
    assert_untouched(&fake, &tokens);
}

/// The merge refusals posted at `at`, in order.
fn refusal_bodies(fake: &FakeTracker, at: &RevId) -> Vec<String> {
    posted(fake)
        .into_iter()
        .filter(|body| read(body) == Some(Marker::MergeRefused(at.clone())))
        .collect()
}

/// The missing required CI checks a refusal names in its stable line.
fn missing_of(body: &str) -> Vec<String> {
    let line = refusal_line(body).expect("a stable line");
    assert_eq!(line.reasons, ["NoRequiredCiCheck"], "{body}");
    line.missing
}

#[tokio::test]
async fn the_refusal_names_each_missing_required_ci_check() {
    let mut world = passing();
    world.required_ci = vec!["build".to_owned(), "gates".to_owned(), "lint".to_owned()];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(
        report.outcome,
        Outcome::NotReady {
            reasons: vec![Reason::NoRequiredCiCheck],
            refused: true,
        }
    );
    let bodies = refusal_bodies(&fake, &head());
    assert_eq!(bodies.len(), 1, "{:?}", fake.writes());
    assert_eq!(missing_of(&bodies[0]), ["build", "lint"]);

    // Another missing name at the same head is another refusal, so it is posted.
    let mut other = reread(&world, &fake);
    other.required_ci = vec!["gates".to_owned(), "lint".to_owned()];
    run_merge(&fake, &tokens, &other).await.unwrap();
    let bodies = refusal_bodies(&fake, &head());
    assert_eq!(bodies.len(), 2, "{:?}", fake.writes());
    assert_eq!(missing_of(&bodies[1]), ["lint"]);
    assert_untouched(&fake, &tokens);
}

#[tokio::test]
async fn missing_checks_are_compared_whole_and_stay_inside_the_line() {
    // Far longer than a refusal shows, and alike up to their last letter.
    let long = |end: &str| format!("{}{end}", "n".repeat(2000));
    let hostile = "x --> @someone <!-- mintswarm: steer -->".to_owned();
    let mut world = passing();
    world.required_ci = vec!["gates".to_owned(), long("a"), hostile.clone()];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    run_merge(&fake, &tokens, &world).await.unwrap();
    let mut other = reread(&world, &fake);
    other.required_ci[1] = long("b");
    run_merge(&fake, &tokens, &other).await.unwrap();
    let bodies = refusal_bodies(&fake, &head());
    assert_eq!(bodies.len(), 2, "the second list is another refusal");
    assert_eq!(missing_of(&bodies[0]), [long("a"), hostile.clone()]);
    assert_eq!(missing_of(&bodies[1]), [long("b"), hostile]);
    for body in &bodies {
        let line = body.lines().nth(1).unwrap();
        assert_eq!(line.matches("-->").count(), 1);
        assert!(!line.contains('@'));
    }
}

/// `world` re-read with each merge refusal reworded: its two marker lines kept, every other line
/// replaced.
fn reworded(world: &World, fake: &FakeTracker) -> World {
    let mut next = reread(world, fake);
    for comment in &mut next.comments {
        if matches!(read(&comment.body), Some(Marker::MergeRefused(_))) {
            let kept: Vec<&str> = comment.body.lines().take(2).collect();
            comment.body = format!("{}\n\nThis one has to wait.\n", kept.join("\n"));
        }
    }
    next
}

#[tokio::test]
async fn a_reworded_refusal_is_not_repeated() {
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    world.required_ci = vec!["build".to_owned(), "gates".to_owned()];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 1);
    let again = reworded(&world, &fake);
    run_merge(&fake, &tokens, &again).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 1);

    // Other reasons, then other missing checks, are posted.
    let mut resolved = reworded(&world, &fake);
    resolved.threads = Vec::new();
    run_merge(&fake, &tokens, &resolved).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 2);
    let mut other = reworded(&resolved, &fake);
    other.required_ci = vec!["gates".to_owned(), "lint".to_owned()];
    run_merge(&fake, &tokens, &other).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 3);
    assert_untouched(&fake, &tokens);
}

#[tokio::test]
async fn a_reworded_refusal_still_bounds_the_merge() {
    for reason in [Reason::NotMergeable, Reason::LandingCheckNotPosted] {
        let world = passing();
        let fake = fake_of(&world);
        let tokens = CountingTokens::default();
        fake.set_now(AFTER);
        if reason == Reason::NotMergeable {
            fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
        } else {
            fake.script_check_posts(vec![Some(true)]);
        }
        run_merge(&fake, &tokens, &world).await.unwrap();
        assert_eq!(refusals(&fake, &head()), 1);
        let minted = tokens.count();
        let report = run_merge(&fake, &tokens, &reworded(&world, &fake))
            .await
            .unwrap();
        assert_eq!(
            report.outcome,
            Outcome::NotReady {
                reasons: vec![reason],
                refused: false,
            }
        );
        assert_eq!(tokens.count(), minted);
        assert_eq!(refusals(&fake, &head()), 1);
    }
}

/// A merge refusal at [`head`] as the keeper posted it before refusals carried a stable line,
/// listing `lines`.
fn old_refusal_comment(lines: &str) -> Comment {
    let head = head().0;
    Comment {
        author: login(KEEPER),
        author_is_bot: true,
        created_at: AFTER.to_owned(),
        updated_at: AFTER.to_owned(),
        ..person_comment(
            91,
            &format!(
                "<!-- mintswarm: merge refused {head} -->\n\nNot merged at head `{head}`:\n\n{lines}"
            ),
        )
    }
}

#[tokio::test]
async fn refusals_posted_before_the_stable_line_are_recognised() {
    // The two that bound the merge.
    for (reason, lines) in [
        (
            Reason::NotMergeable,
            "- `GitHub reports the pull request not mergeable`\n",
        ),
        (
            Reason::LandingCheckNotPosted,
            "- `the keeper could not set mintswarm/landing to success`\n",
        ),
    ] {
        let mut world = passing();
        world.comments = vec![old_refusal_comment(lines)];
        let fake = fake_of(&world);
        let tokens = CountingTokens::default();
        let report = run_merge(&fake, &tokens, &world).await.unwrap();
        assert_eq!(
            report.outcome,
            Outcome::NotReady {
                reasons: vec![reason],
                refused: false,
            }
        );
        assert_untouched(&fake, &tokens);
    }

    // A repeat, with the line ends GitHub may give back.
    let lines = "- `a required CI check is missing: build, lint`\n\
                 - `a review thread is unresolved`\n";
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    world.required_ci = vec!["build".to_owned(), "gates".to_owned(), "lint".to_owned()];
    let mut old = old_refusal_comment(lines);
    old.body = old.body.trim_end().replace('\n', "\r\n");
    world.comments = vec![old];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 0);

    // Other missing checks are another refusal.
    world.required_ci.pop();
    run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 1);
    assert_eq!(
        refusal_line(&refusal_bodies(&fake, &head())[0]),
        Some(RefusalLine {
            reasons: vec![
                "NoRequiredCiCheck".to_owned(),
                "UnresolvedThreads".to_owned()
            ],
            missing: vec!["build".to_owned()],
        })
    );
}

/// The text of each reason in the refusals posted before they carried a stable line. These are
/// texts of comments that exist: a change to one belongs in what a refusal renders now, not here
/// and not in [`Reason::summary`]. A reason added later needs no entry, since no such comment
/// names it.
const POSTED_SUMMARIES: [(Reason, &str); 51] = [
    (Reason::NoLinkedIssue, "the branch links no issue"),
    (Reason::IssueUntrusted, "the linked issue is not trusted"),
    (
        Reason::IssueNotAwaitingMerge,
        "the linked issue is not awaiting merge",
    ),
    (Reason::NotOpen, "the pull request is not open"),
    (Reason::Draft, "the pull request is a draft"),
    (Reason::WrongBase, "the pull request targets another base"),
    (
        Reason::NotFactoryBranch,
        "the head branch is not a factory branch",
    ),
    (
        Reason::ForkHead,
        "the head branch is not in this repository",
    ),
    (Reason::Hold, "the pull request carries the hold label"),
    (
        Reason::MergeabilityUnknown,
        "GitHub has not worked out whether the pull request is mergeable",
    ),
    (
        Reason::NotMergeable,
        "GitHub reports the pull request not mergeable",
    ),
    (Reason::Conflict, "the pull request conflicts with its base"),
    (
        Reason::ChecksNotAtHead,
        "the checks were read at another commit than the head",
    ),
    (Reason::NoRequiredCiCheck, "a required CI check is missing"),
    (
        Reason::RequiredCiSuiteMissing,
        "a required CI check's suite is missing",
    ),
    (
        Reason::ForeignRequiredCiRun,
        "a run in a required CI check's suite is by another App",
    ),
    (Reason::SuiteNotSucceeded, "a check suite has not succeeded"),
    (Reason::RunNotSucceeded, "a check run has not succeeded"),
    (
        Reason::NoGlossaryCheck,
        "the glossary check has not succeeded",
    ),
    (
        Reason::TooManyStatuses,
        "there are more statuses than one page shows",
    ),
    (
        Reason::StatusNotSucceeded,
        "a commit status has not succeeded",
    ),
    (Reason::UnresolvedThreads, "a review thread is unresolved"),
    (Reason::ReviewRerequested, "a review was requested again"),
    (Reason::ApprovalsNotTrusted, "no approval is trusted"),
    (
        Reason::NotCovered,
        "the approvals do not cover every approval group",
    ),
    (
        Reason::ShapeChanged,
        "an approval was not shown to keep the approved shape",
    ),
    (
        Reason::HeadNotApproved,
        "the head moved since it was checked",
    ),
    (Reason::ForeignIssue, "the head branch names another issue"),
    (Reason::NoApprovalSteer, "no approval steer names the head"),
    (
        Reason::ApprovalWithdrawn,
        "a later steer withdraws the approval",
    ),
    (
        Reason::NotOpenedByBee,
        "the glossary pull request was not opened by the bee",
    ),
    (
        Reason::NoChangedFiles,
        "the glossary pull request changes no file",
    ),
    (
        Reason::NonGlossaryFile,
        "the glossary pull request changes a file outside the glossary",
    ),
    (
        Reason::NoGlossaryMarker,
        "the glossary pull request's body has no glossary marker",
    ),
    (
        Reason::SourceNotSingle,
        "the glossary pull request does not cite exactly one source comment",
    ),
    (
        Reason::SourceUnreadable,
        "the glossary pull request's source comment cannot be read",
    ),
    (
        Reason::SourceNotRecord,
        "the glossary pull request's source is not an approval record",
    ),
    (
        Reason::SourceByBot,
        "the glossary pull request's source was written by another bot",
    ),
    (
        Reason::SourceNotPermitted,
        "the glossary pull request's source author may not approve it",
    ),
    (
        Reason::SourceNotBefore,
        "the glossary pull request's source was not written before it",
    ),
    (
        Reason::SteerOnGlossaryPr,
        "a steer is on the glossary pull request",
    ),
    (
        Reason::SteerOnJudgedPr,
        "a steer on the pull request or its issue is not settled",
    ),
    (
        Reason::RecordTool,
        "the landing decision record does not read as one",
    ),
    (
        Reason::RecordHead,
        "the landing decision record judged another pull request or head",
    ),
    (Reason::FloorFailed, "the landing floor is not usable"),
    (Reason::FloorHit, "a landing floor rule hit"),
    (
        Reason::HardTrigger,
        "the landing judgement holds a hard trigger",
    ),
    (
        Reason::LowConfidence,
        "the landing judgement's confidence is too low",
    ),
    (Reason::NoChanges, "the pull request changes no file"),
    (
        Reason::ChangedDuringChecks,
        "the pull request changed during the checks",
    ),
    (
        Reason::LandingCheckNotPosted,
        "the keeper could not set mintswarm/landing to success",
    ),
];

#[test]
fn the_summaries_are_the_texts_already_posted() {
    for (reason, text) in POSTED_SUMMARIES {
        assert_eq!(reason.summary(), text, "{reason:?}");
    }
}

#[tokio::test]
async fn approve_comment_gets_one_hint() {
    let mut world = passing();
    world.reviews = Vec::new();
    world.comments = vec![person_comment(90, "Approve")];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    let bodies = posted(&fake);
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert_eq!(answer_of(&bodies[0]), Some(90));
    assert!(
        bodies[0].contains(&format!("({}/files)", pr_url())),
        "{}",
        bodies[0]
    );
    assert_eq!(report.posted, vec![Posted::Hint(90)]);
    assert_eq!(report.line["hints"][0], 90);
    assert_eq!(refusals(&fake, &head()), 0);
    assert_untouched(&fake, &tokens);

    let again = reread(&world, &fake);
    run_merge(&fake, &tokens, &again).await.unwrap();
    assert_eq!(posted(&fake).len(), 1);
    assert_untouched(&fake, &tokens);
}

#[tokio::test]
async fn merged_pr_gets_the_hint_and_the_release_only() {
    // A first run merges; the completion pass on the merged PR answers a later Approve.
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    run_merge(&fake, &tokens, &world).await.unwrap();
    fake.add_comment(&IssueNumber(PR), person_comment(91, "Approve"));
    fake.seed_assignment(
        &IssueNumber(PR),
        AssignedEvent {
            assignee: login("later"),
            actor: Some(login(KEEPER)),
            assigner: Some(login(KEEPER)),
            app: None,
            created_at: Some(LATER.to_owned()),
            id: Some(2),
        },
    );
    let before = fake.writes().len();
    let merged = World {
        pull: fake.pull(&PrNumber(PR)).unwrap(),
        ..reread(&world, &fake)
    };
    let report = run_merge(&fake, &tokens, &merged).await.unwrap();
    let writes = &fake.writes()[before..];
    assert_eq!(writes.len(), 2, "{writes:?}");
    let FakeWrite::PostComment { body, .. } = &writes[0] else {
        panic!("the hint first: {writes:?}");
    };
    assert_eq!(answer_of(body), Some(91));
    assert!(matches!(writes[1], FakeWrite::Release { .. }), "{writes:?}");
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(tokens.count(), 1);
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn a_merge_that_may_have_landed_and_did_is_read_back() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let commit = sha('e');
    fake.script_merge(
        &PrNumber(PR),
        FakeMerge::LostButMerged(Merged {
            sha: commit.clone(),
        }),
    );
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(merges(&fake).len(), 1);
    assert_eq!(
        report.outcome,
        Outcome::Merged {
            head: head(),
            merge_commit: Some(commit),
            head_branch: HeadBranch::Deleted,
        }
    );
    assert_eq!(releases(&fake), 1);
}

/// The head branch of [`passing`].
fn head_ref() -> BranchName {
    passing().pull.branch
}

#[tokio::test]
async fn the_line_says_what_became_of_the_head_branch() {
    // Unseeded, the head reads as gone, and the base branch reads: deleted.
    let world = passing();
    let fake = fake_of(&world);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(matches!(
        report.outcome,
        Outcome::Merged {
            head_branch: HeadBranch::Deleted,
            ..
        }
    ));
    assert_eq!(report.line["head_branch"], "deleted");

    // Still there after the wait: kept.
    let world = passing();
    let fake = fake_of(&world);
    fake.set_branch_head(&head_ref(), head());
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert_eq!(report.line["head_branch"], "kept");

    // A read that fails in transport: unknown, and the merge stands.
    let world = passing();
    let fake = fake_of(&world);
    fake.script_branch_reads(
        &head_ref(),
        vec![Err(RepoReadError::Transport(
            "the request failed".to_owned(),
        ))],
    );
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(matches!(report.outcome, Outcome::Merged { .. }));
    assert_eq!(report.line["head_branch"], "unknown");

    // Nothing merged: null, and no branch read.
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    let fake = fake_of(&world);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(matches!(report.outcome, Outcome::NotReady { .. }));
    assert!(report.line["head_branch"].is_null());
    assert_eq!(fake.branch_reads(&head_ref()), 0);
}

#[tokio::test]
async fn the_completion_pass_reads_the_head_branch_once() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.set_branch_head(&head_ref(), head());
    run_merge(&fake, &tokens, &world).await.unwrap();
    let before = fake.branch_reads(&head_ref());
    let merged = World {
        pull: fake.pull(&PrNumber(PR)).unwrap(),
        ..reread(&world, &fake)
    };
    let report = run_merge(&fake, &tokens, &merged).await.unwrap();
    assert_eq!(fake.branch_reads(&head_ref()) - before, 1);
    assert_eq!(
        report.outcome,
        Outcome::Merged {
            head: head(),
            merge_commit: merged.pull.merge_commit.clone(),
            head_branch: HeadBranch::Kept(head()),
        }
    );
    assert_eq!(report.line["head_branch"], "kept");
    assert_eq!(merges(&fake).len(), 1);
}

/// The evaluators' settings the keeper's evaluation reads: the world's repository, trust and
/// rows, the keeper as the plane's login, and `msw-state` as the state field.
fn settings(world: &World, commands_since: Option<&str>) -> Settings {
    Settings {
        repository: world.repo.clone(),
        bot: login(KEEPER),
        peer_logins: Vec::new(),
        trust: world.ingest.clone().into(),
        state: StateSettings {
            source: state_field().source,
            status: StatusMode::Off,
            options: state_field()
                .options
                .into_iter()
                .map(|name| StateOption { name, status: None })
                .collect(),
        },
        actions: ActionTable::default()
            .with(Action::ApprovePr, world.approve_pr.clone())
            .with(Action::Merge, world.merge.clone()),
        commands_since: commands_since.map(str::to_owned),
        sources: Default::default(),
    }
}

async fn run_evaluate(fake: &FakeTracker, settings: &Settings) -> keeper_evaluate::Evaluation {
    run_evaluate_requiring(fake, settings, &default_required_ci()).await
}

/// [`run_evaluate`] with the repository's required CI checks `required_ci`.
async fn run_evaluate_requiring(
    fake: &FakeTracker,
    settings: &Settings,
    required_ci: &[String],
) -> keeper_evaluate::Evaluation {
    run_evaluate_with(fake, settings, required_ci, None).await
}

/// [`run_evaluate_requiring`] reading the approved shape's chain from `head_shapes`.
async fn run_evaluate_with(
    fake: &FakeTracker,
    settings: &Settings,
    required_ci: &[String],
    head_shapes: Option<&dyn HeadShapes>,
) -> keeper_evaluate::Evaluation {
    keeper_evaluate::evaluate(
        fake,
        settings,
        PrNumber(PR),
        &BranchName("master".to_owned()),
        required_ci,
        &[],
        head_shapes,
        Duration::ZERO,
        OnWait(&|_| {}),
    )
    .await
}

/// The required CI checks of a setup that lists none.
fn default_required_ci() -> Vec<String> {
    ProjectSetup::new(BranchName("master".to_owned()))
        .expect("a setup")
        .required_ci()
}

#[tokio::test]
async fn the_evaluation_does_not_merge_a_gates_only_pr_when_ci_is_required() {
    let world = passing();
    let fake = fake_of(&world);
    let evaluation =
        run_evaluate_requiring(&fake, &settings(&world, None), &["ci".to_owned()]).await;
    assert!(!evaluation.retry, "{evaluation:?}");
    assert_eq!(evaluation.line["outcome"], "not_ready", "{evaluation:?}");
    assert!(merges(&fake).is_empty());
}

#[tokio::test]
async fn the_evaluation_merges_a_pr_without_ci_runs_when_none_is_required() {
    let mut world = passing();
    world.runs.clear();
    world.suites.clear();
    let fake = fake_of(&world);
    let evaluation = run_evaluate_requiring(&fake, &settings(&world, None), &[]).await;
    assert_eq!(evaluation.line["outcome"], "merged", "{evaluation:?}");
    assert_eq!(merges(&fake), vec![(head(), format!("{TITLE} (#{PR})"))]);

    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert_eq!(evaluation.line["outcome"], "not_ready", "{evaluation:?}");
    assert!(merges(&fake).is_empty());
}

#[tokio::test]
async fn the_evaluation_merges_a_ready_pr_on_its_own_reads() {
    let world = passing();
    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert!(!evaluation.retry, "{evaluation:?}");
    assert_eq!(evaluation.line["evaluator"], "keeper-merge");
    assert_eq!(evaluation.line["outcome"], "merged", "{evaluation:?}");
    // `merge::read` reads the PR's conversation through the pull request read, once.
    assert_eq!(fake.pull_conversation_reads(), 1);
    assert_eq!(records(&fake), 1);
    assert_eq!(merges(&fake), vec![(head(), format!("{TITLE} (#{PR})"))]);
    assert_eq!(releases(&fake), 1);
}

#[tokio::test]
async fn the_evaluation_skips_a_branch_that_names_no_issue_and_a_missing_pr() {
    let mut world = passing();
    world.pull.branch = BranchName("mintswarm-glossary/merge-ready".to_owned());
    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert!(!evaluation.retry);
    assert_eq!(evaluation.line["outcome"], "skipped", "{evaluation:?}");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());

    let fake = FakeTracker::new(login(KEEPER));
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert!(!evaluation.retry);
    assert_eq!(evaluation.line["outcome"], "skipped", "{evaluation:?}");
}

#[tokio::test]
async fn the_evaluation_refuses_a_pr_a_person_approved_that_is_not_ready() {
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert!(!evaluation.retry);
    assert_eq!(evaluation.line["outcome"], "not_ready", "{evaluation:?}");
    assert_eq!(refusals(&fake, &head()), 1);
    assert!(merges(&fake).is_empty());
}

/// Has `login` set the trusted label of issue `number`; `None` when who set it is unknown.
fn label_set_by(fake: &FakeTracker, number: u64, login: Option<&str>) {
    fake.put_label_setter(
        &IssueNumber(number),
        "mintswarm",
        login.map_or(SetBy::Unknown, |login| {
            SetBy::Known(LabelSetter {
                login: Login(login.to_owned()),
                bot: login.ends_with("[bot]"),
            })
        }),
    );
}

#[tokio::test]
async fn who_set_the_label_decides_a_merge_and_the_issues_author_does_not() {
    for (author, setter, merged) in [
        ("stranger", Some(OWNER), true),
        (OWNER, Some("stranger"), false),
        (OWNER, None, false),
    ] {
        let mut world = passing();
        world.issue.author = login(author);
        let fake = fake_of(&world);
        // The approval is the owner's by its role, whoever wrote the issue.
        label_set_by(&fake, ISSUE, setter);
        let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
        assert_eq!(
            merges(&fake).len(),
            usize::from(merged),
            "by {author}, labelled by {setter:?}: {evaluation:?}"
        );
        assert_eq!(
            evaluation.line["reasons"]
                .as_array()
                .is_some_and(|reasons| reasons.contains(&"IssueUntrusted".into())),
            !merged,
            "{evaluation:?}"
        );
        // The refusal says the way out, and a second evaluation recognises it.
        let bodies = posted(&fake);
        assert_eq!(
            bodies.iter().any(|body| body.contains(
                "the linked issue is not trusted: a trusted actor must set its trusted label"
            )),
            !merged,
            "{bodies:?}"
        );
        if !merged {
            run_evaluate(&fake, &settings(&world, None)).await;
            assert_eq!(posted(&fake), bodies);
        }
    }
}

#[tokio::test]
async fn a_failed_read_of_who_set_the_label_asks_for_a_retry() {
    let world = passing();
    let fake = fake_of(&world);
    fake.fail_next_call(FakeCall::ReadLabelSetters);
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert!(evaluation.retry, "{evaluation:?}");
    assert_eq!(evaluation.line["outcome"], "failed");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[tokio::test]
async fn a_failed_read_asks_for_a_retry() {
    let world = passing();
    let fake = fake_of(&world);
    fake.fail_permission(login(OWNER));
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    assert!(evaluation.retry, "{evaluation:?}");
    assert_eq!(evaluation.line["outcome"], "failed");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[tokio::test]
async fn an_approve_comment_before_approvals_since_gets_no_hint() {
    let mut world = passing();
    world.reviews = Vec::new();
    world.comments = vec![person_comment(90, "Approve")];
    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, Some("2026-12-02T00:00:00Z"))).await;
    assert_eq!(
        evaluation.line["hints"],
        serde_json::json!([]),
        "{evaluation:?}"
    );
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());

    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, Some(APPROVED_AT))).await;
    assert_eq!(
        evaluation.line["hints"],
        serde_json::json!([90]),
        "{evaluation:?}"
    );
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

/// [`passing`] with the keeper's own `mintswarm/landing` on the head.
fn with_landing(conclusion: Option<&str>) -> World {
    let mut world = passing();
    world.runs.push(keeper_landing(conclusion));
    world
}

/// The states of the accepted check run posts, each on the head and named `mintswarm/landing`.
fn landing_posts(fake: &FakeTracker) -> Vec<CheckRunState> {
    fake.posted_check_runs()
        .into_iter()
        .map(|post| {
            assert_eq!(post.sha, head());
            assert_eq!(post.name, LANDING_CHECK);
            post.state
        })
        .collect()
}

/// The index of the first merge call among the fake's writes.
fn merge_index(fake: &FakeTracker) -> usize {
    fake.writes()
        .iter()
        .position(|write| matches!(write, FakeWrite::Merge { .. }))
        .expect("a merge call")
}

/// A time after [`LATER`], for the fake to stamp the keeper's comments with.
const AFTER: &str = "2026-12-01T12:00:00Z";

#[tokio::test]
async fn a_person_approved_head_at_action_required_gets_success_before_the_merge() {
    let world = with_landing(Some("action_required"));
    let fake = fake_of(&world);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
    assert!(fake.posted_check_runs()[0].writes_before <= merge_index(&fake));
    assert_eq!(report.line["landing_check"], "posted");
}

#[tokio::test]
async fn a_person_approved_head_at_failure_gets_success_before_the_merge() {
    let world = with_landing(Some("failure"));
    let fake = fake_of(&world);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
    assert!(fake.posted_check_runs()[0].writes_before <= merge_index(&fake));
}

#[tokio::test]
async fn a_head_with_keeper_success_gets_no_post() {
    let world = with_landing(Some("success"));
    let fake = fake_of(&world);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert!(fake.posted_check_runs().is_empty());
    assert_eq!(report.line["landing_check"], "kept");

    // The control: no keeper run, one post.
    let world = passing();
    let fake = fake_of(&world);
    run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
}

#[tokio::test]
async fn refusals_before_the_post_post_no_check_run() {
    // A guard on the caller's facts.
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    let fake = fake_of(&world);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(matches!(report.outcome, Outcome::NotReady { .. }));
    assert!(fake.posted_check_runs().is_empty());
    assert!(report.line["landing_check"].is_null());

    // A re-evaluation refusal, and ChangedDuringChecks.
    let cases: Vec<(&str, FakeChangeFn)> = vec![
        (
            "a thread opened after the reads",
            Box::new(|fake| fake.set_review_threads(&PrNumber(PR), vec![thread("T1", false)])),
        ),
        (
            "the base moved",
            Box::new(|fake| {
                fake.put_file(&sha('9'), ".github/CODEOWNERS", &format!("* @{OWNER}\n"));
                fake.set_branch_head(&BranchName("master".to_owned()), sha('9'));
            }),
        ),
    ];
    for (name, change) in cases {
        let world = passing();
        let fake = fake_of(&world);
        change(&fake);
        let report = run_merge(&fake, &CountingTokens::default(), &world)
            .await
            .unwrap();
        assert!(
            matches!(
                report.outcome,
                Outcome::Refused {
                    recorded: false,
                    ..
                }
            ),
            "{name}: {report:?}"
        );
        assert!(fake.posted_check_runs().is_empty(), "{name}");
    }

    // The control: the passing world posts once.
    let world = passing();
    let fake = fake_of(&world);
    run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert_eq!(fake.posted_check_runs().len(), 1);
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
        FakeMerge::HeadMoved { head: sha('c') },
    ] {
        for (conclusion, state) in earlier {
            let world = with_landing(conclusion);
            let fake = fake_of(&world);
            fake.script_merge(&PrNumber(PR), refusal.clone());
            let report = run_merge(&fake, &CountingTokens::default(), &world)
                .await
                .unwrap();
            assert!(
                matches!(
                    report.outcome,
                    Outcome::Refused { .. } | Outcome::HeadMoved { .. }
                ),
                "{report:?}"
            );
            assert_eq!(
                landing_posts(&fake),
                vec![CheckRunState::Success, state],
                "{refusal:?} {conclusion:?}"
            );
            assert_eq!(report.line["landing_check"], "restored");
        }
        let world = passing();
        let fake = fake_of(&world);
        fake.script_merge(&PrNumber(PR), refusal.clone());
        run_merge(&fake, &CountingTokens::default(), &world)
            .await
            .unwrap();
        assert_eq!(
            landing_posts(&fake),
            vec![CheckRunState::Success, CheckRunState::ActionRequired]
        );
    }

    // A restore that fails twice.
    let world = passing();
    let fake = fake_of(&world);
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    fake.script_check_posts(vec![None, Some(false), Some(false)]);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert_eq!(report.line["landing_check"], "restore_failed");
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);

    // A merge that failed and cannot have landed, and one that does not read merged.
    for landed in [false, true] {
        let world = passing();
        let fake = fake_of(&world);
        fake.script_merge(&PrNumber(PR), FakeMerge::Lost { landed });
        let error = run_merge(&fake, &CountingTokens::default(), &world)
            .await
            .unwrap_err();
        if landed {
            assert!(matches!(error, MergeError::NotMerged { .. }), "{error:?}");
        } else {
            assert!(matches!(error, MergeError::Merge(_)), "{error:?}");
        }
        assert_eq!(
            landing_posts(&fake),
            vec![CheckRunState::Success, CheckRunState::ActionRequired]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_success_posted_while_the_set_back_waits_stays_in_place() {
    let world = passing();
    let fake = fake_of(&world);
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    // The success post lands, and the set-back meets the pause.
    fake.script_check_posts(vec![None]);
    fake.pause_check_posts(Duration::from_secs(600));
    let theirs = CheckRunContent::new("Landing: yes", "Judged by someone else.");
    let on_wait = |_: &RestoreWait| {
        fake.put_check_run(
            &head(),
            LANDING_CHECK,
            CheckRunState::Success,
            theirs.clone(),
        );
    };
    let (keeper, state, base) = (login(KEEPER), state_field(), base_rev());
    let request = Request {
        facts: world.facts(),
        keeper: &keeper,
        state: &state,
        trust: &world.ingest.clone().into(),
        base_rev: &base,
        retry_delay: Duration::ZERO,
        bees: &[login(BEE)],
        on_wait: OnWait(&on_wait),
    };
    let report = merge(&fake, &CountingTokens::default(), &request)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Refused { .. }),
        "{report:?}"
    );
    assert_eq!(report.line["landing_check"], "left");
    assert_eq!(
        landing_posts(&fake),
        vec![CheckRunState::Success, CheckRunState::Success]
    );
    assert_eq!(fake.posted_check_runs()[1].content, theirs);
}

#[tokio::test]
async fn a_passing_pr_is_merged_after_the_post() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
    assert_eq!(merges(&fake).len(), 1);
    assert_eq!(tokens.count(), 1);
}

#[tokio::test]
async fn a_refused_merge_token_posts_no_check_run_and_asks_for_no_merge() {
    for conclusion in [None, Some("action_required")] {
        let world = with_landing(conclusion);
        let fake = fake_of(&world);
        let error = run_merge(&fake, &LimitedTokens, &world).await.unwrap_err();
        assert!(
            matches!(
                error,
                MergeError::Tracker(FakeTrackerError::RateLimited { .. })
            ),
            "{error:?}"
        );
        assert_eq!(landing_posts(&fake), Vec::new(), "{conclusion:?}");
        assert!(merges(&fake).is_empty(), "{:?}", fake.writes());

        // The same world with a token does post success and merge, so the refusal alone stopped
        // both.
        let fake = fake_of(&world);
        run_merge(&fake, &CountingTokens::default(), &world)
            .await
            .unwrap();
        assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
        assert_eq!(merges(&fake).len(), 1);
    }
}

#[tokio::test]
async fn a_post_that_fails_once_then_lands_still_merges() {
    let world = passing();
    let fake = fake_of(&world);
    fake.script_check_posts(vec![Some(false), None]);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(landing_posts(&fake), vec![CheckRunState::Success]);
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn a_post_that_may_clear_is_an_error_the_queue_retries() {
    let world = passing();
    let fake = fake_of(&world);
    fake.script_check_posts(vec![Some(false), Some(false)]);
    let error = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap_err();
    assert!(matches!(error, MergeError::LandingCheck(_)), "{error:?}");
    assert!(merges(&fake).is_empty());
    assert!(fake.posted_check_runs().is_empty());

    // A long pause of the keeper's writes ends the post unsent, and is no refusal either.
    let world = passing();
    let fake = fake_of(&world);
    fake.pause_check_posts(Duration::from_secs(600));
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        run_merge(&fake, &CountingTokens::default(), &world),
    )
    .await
    .expect("the landing waited out the pause")
    .unwrap_err();
    assert!(matches!(error, MergeError::LandingCheck(_)), "{error:?}");
    assert!(merges(&fake).is_empty());
    assert!(fake.posted_check_runs().is_empty());
    assert_eq!(refusals(&fake, &head()), 0);

    // A refusal for good is a merge refusal.
    let world = passing();
    let fake = fake_of(&world);
    fake.script_check_posts(vec![Some(true)]);
    let report = run_merge(&fake, &CountingTokens::default(), &world)
        .await
        .unwrap();
    assert_eq!(
        report.outcome,
        Outcome::Refused {
            head: head(),
            reasons: vec![Reason::LandingCheckNotPosted],
            recorded: true,
        }
    );
    assert_eq!(report.line["landing_check"], "not_posted");
    assert_eq!(refusals(&fake, &head()), 1);
    assert!(merges(&fake).is_empty());
}

/// `world` re-read, with one more person's approval at the head submitted `at`, seeded into the
/// fake too.
fn approved_again(world: &World, fake: &FakeTracker, id: u64, at: &str) -> World {
    let mut next = reread(world, fake);
    next.reviews.push(review(id, OWNER, "APPROVED", at, head()));
    fake.set_reviews(&PrNumber(PR), next.reviews.clone());
    next
}

/// Runs the loop bound's sequence with `fail` making each attempt fail the same way, and
/// `attempt_posts` the posts each failed attempt adds.
async fn bound_sequence(fail: impl Fn(&FakeTracker), attempt_posts: usize, reason: Reason) {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    // The keeper's refusals are dated after the world's approval.
    fake.set_now(AFTER);

    // Run 1: a failed attempt and its refusal.
    fail(&fake);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Refused { .. }),
        "run 1: {report:?}"
    );
    assert_eq!(refusals(&fake, &head()), 1);
    assert_eq!(fake.posted_check_runs().len(), attempt_posts);
    let merges_after_1 = merges(&fake).len();
    let tokens_after_1 = tokens.count();

    // Run 2: bounded.
    let world = reread(&world, &fake);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert_eq!(
        report.outcome,
        Outcome::NotReady {
            reasons: vec![reason],
            refused: false,
        },
        "run 2"
    );
    assert_eq!(fake.posted_check_runs().len(), attempt_posts);
    assert_eq!(merges(&fake).len(), merges_after_1);
    assert_eq!(tokens.count(), tokens_after_1);

    // Run 3: a newer approval lifts the bound for one attempt, which fails the same way and
    // posts its refusal again, dated after that approval.
    let world = approved_again(&world, &fake, 2, "2026-12-01T13:00:00Z");
    fake.set_now("2026-12-01T14:00:00Z");
    fail(&fake);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Refused { .. }),
        "run 3: {report:?}"
    );
    assert_eq!(refusals(&fake, &head()), 2);
    let bodies: Vec<String> = posted(&fake)
        .into_iter()
        .filter(|body| read(body) == Some(Marker::MergeRefused(head())))
        .collect();
    assert_eq!(bodies[0], bodies[1]);
    assert_eq!(fake.posted_check_runs().len(), 2 * attempt_posts);
    let merges_after_3 = merges(&fake).len();
    assert_eq!(merges_after_3, 2 * merges_after_1);
    let tokens_after_3 = tokens.count();

    // Run 4: bounded again, though run 3's approval is still there.
    let world = reread(&world, &fake);
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::NotReady { .. }),
        "run 4: {report:?}"
    );
    assert_eq!(fake.posted_check_runs().len(), 2 * attempt_posts);
    assert_eq!(merges(&fake).len(), merges_after_3);
    assert_eq!(tokens.count(), tokens_after_3);

    // Run 5: yet another approval, and the attempt merges.
    let world = approved_again(&world, &fake, 3, "2026-12-01T15:00:00Z");
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "run 5: {report:?}"
    );
    assert_eq!(fake.posted_check_runs().len(), 2 * attempt_posts + 1);
    assert_eq!(merges(&fake).len(), merges_after_3 + 1);
}

#[tokio::test]
async fn a_not_mergeable_rollback_is_not_repeated_by_the_next_evaluation() {
    bound_sequence(
        |fake| fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable),
        2,
        Reason::NotMergeable,
    )
    .await;
}

#[tokio::test]
async fn a_post_refused_for_good_is_not_repeated_by_the_next_evaluation() {
    bound_sequence(
        |fake| fake.script_check_posts(vec![Some(true)]),
        0,
        Reason::LandingCheckNotPosted,
    )
    .await;
}

#[tokio::test]
async fn the_bound_leaves_a_pr_that_gets_no_post_to_retry() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.set_now(AFTER);
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    run_merge_with_bees(&fake, &tokens, &world, &[])
        .await
        .unwrap();
    assert_eq!(merges(&fake).len(), 1);
    let world = reread(&world, &fake);
    let report = run_merge_with_bees(&fake, &tokens, &world, &[])
        .await
        .unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(merges(&fake).len(), 2);
    assert!(fake.posted_check_runs().is_empty());
    assert!(report.line["landing_check"].is_null());
}

/// The id of the latest merge refusal at `at` the fake holds on the PR.
fn latest_refusal_id(fake: &FakeTracker, at: &RevId) -> u64 {
    fake.comments(&IssueNumber(PR))
        .iter()
        .rev()
        .find(|comment| read(&comment.body) == Some(Marker::MergeRefused(at.clone())))
        .expect("a refusal was posted")
        .id
}

/// The reasons `outcome` refuses with: [`Reason::HeadNotApproved`] for a moved head.
fn refused_with(outcome: &Outcome) -> Vec<Reason> {
    match outcome {
        Outcome::HeadMoved { .. } => vec![Reason::HeadNotApproved],
        Outcome::Refused { reasons, .. } | Outcome::NotReady { reasons, .. } => reasons.clone(),
        other => panic!("a refusal, not {other:?}"),
    }
}

/// The refusal `report` should carry for the comment `comment` at the head with `reasons`.
fn expected_refusal(world: &World, reasons: Vec<Reason>, comment: u64) -> Refusal {
    Refusal {
        pr: PrNumber(PR),
        url: pr_url(),
        head: head(),
        reasons,
        issue: Some(IssueNumber(ISSUE)),
        branch: world.pull.branch.clone(),
        comment,
    }
}

#[tokio::test]
async fn each_posted_refusal_is_reported_with_its_comment() {
    let cases: Vec<(&str, Reason, WorldChange, FakeChangeFn)> = vec![
        (
            "not ready with an approval in play",
            Reason::UnresolvedThreads,
            Box::new(|world| world.threads = vec![thread("T1", false)]),
            Box::new(|_| {}),
        ),
        (
            "the head moved before the record",
            Reason::HeadNotApproved,
            Box::new(|_| {}),
            Box::new(|fake| fake.move_head(&PrNumber(PR), sha('c'))),
        ),
        (
            "the re-read refuses",
            Reason::NotCovered,
            Box::new(|_| {}),
            Box::new(|fake| {
                fake.set_reviews(
                    &PrNumber(PR),
                    vec![
                        review(1, OWNER, "APPROVED", APPROVED_AT, head()),
                        review(2, OWNER, "CHANGES_REQUESTED", LATER, head()),
                    ],
                );
            }),
        ),
        (
            "the success post refused for good after the record",
            Reason::LandingCheckNotPosted,
            Box::new(|_| {}),
            Box::new(|fake| fake.script_check_posts(vec![Some(true)])),
        ),
        (
            "the head moved during the merge",
            Reason::HeadNotApproved,
            Box::new(|_| {}),
            Box::new(|fake| {
                fake.script_merge(&PrNumber(PR), FakeMerge::HeadMoved { head: sha('c') });
            }),
        ),
        (
            "the merge refused after the record",
            Reason::NotMergeable,
            Box::new(|_| {}),
            Box::new(|fake| fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable)),
        ),
    ];
    for (name, reason, change_world, change_fake) in cases {
        let mut world = passing();
        change_world(&mut world);
        let fake = fake_of(&world);
        change_fake(&fake);
        let tokens = CountingTokens::default();
        let report = run_merge(&fake, &tokens, &world).await.unwrap();
        assert_eq!(refusals(&fake, &head()), 1, "{name}: {:?}", fake.writes());
        let reasons = refused_with(&report.outcome);
        assert!(reasons.contains(&reason), "{name}: {reasons:?}");
        assert_eq!(
            report.refusal,
            Some(expected_refusal(
                &world,
                reasons,
                latest_refusal_id(&fake, &head())
            )),
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_refusal_skipped_as_a_repeat_is_not_reported() {
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let first = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(first.refusal.is_some(), "{first:?}");

    let again = reread(&world, &fake);
    let report = run_merge(&fake, &tokens, &again).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 1);
    assert_eq!(report.refusal, None, "{report:?}");
}

#[tokio::test]
async fn the_repeat_after_a_lifted_bound_is_reported_again() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    fake.set_now(AFTER);
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    let first = run_merge(&fake, &tokens, &world).await.unwrap();
    let first = first.refusal.expect("the first refusal is reported");

    let bounded = reread(&world, &fake);
    let report = run_merge(&fake, &tokens, &bounded).await.unwrap();
    assert_eq!(report.refusal, None, "{report:?}");

    let lifted = approved_again(&bounded, &fake, 2, "2026-12-01T13:00:00Z");
    fake.set_now("2026-12-01T14:00:00Z");
    fake.script_merge(&PrNumber(PR), FakeMerge::NotMergeable);
    let report = run_merge(&fake, &tokens, &lifted).await.unwrap();
    assert_eq!(refusals(&fake, &head()), 2);
    let repeat = report.refusal.expect("the repeat is reported");
    assert_ne!(repeat.comment, first.comment);
    assert_eq!(repeat.comment, latest_refusal_id(&fake, &head()));
    assert_eq!(repeat.reasons, vec![Reason::NotMergeable]);
}

#[tokio::test]
async fn a_merge_reports_no_refusal() {
    let world = passing();
    let fake = fake_of(&world);
    let tokens = CountingTokens::default();
    let report = run_merge(&fake, &tokens, &world).await.unwrap();
    assert!(
        matches!(report.outcome, Outcome::Merged { .. }),
        "{report:?}"
    );
    assert_eq!(report.refusal, None);
}

#[tokio::test]
async fn the_evaluation_passes_the_refusal_out() {
    let mut world = passing();
    world.threads = vec![thread("T1", false)];
    let fake = fake_of(&world);
    let evaluation = run_evaluate(&fake, &settings(&world, None)).await;
    let refusal = evaluation.refusal.expect("the refusal is passed out");
    assert_eq!(refusal.comment, latest_refusal_id(&fake, &head()));
    assert_eq!(refusal.reasons, vec![Reason::UnresolvedThreads]);

    let fake = fake_of(&passing());
    let evaluation = run_evaluate(&fake, &settings(&passing(), None)).await;
    assert_eq!(evaluation.line["outcome"], "merged", "{evaluation:?}");
    assert_eq!(evaluation.refusal, None);
}

/// [`passing`] with the one approval anchored at `sha('c')`, two pushes before the head.
fn approved_two_pushes_back() -> World {
    let mut world = passing();
    world.reviews = vec![review(1, OWNER, "APPROVED", APPROVED_AT, sha('c'))];
    world
}

/// Records the pushes `c` to `b` and `b` to `a` of the world's branch, the second kept as
/// `second_kept` says.
async fn record_pushes(world: &World, shapes: &MemoryHeadShapes, second_kept: bool) {
    for (previous, head, kept) in [(sha('c'), sha('b'), true), (sha('b'), head(), second_kept)] {
        shapes
            .record(HeadShape {
                repository: REPO.to_owned(),
                branch: world.pull.branch.0.clone(),
                head: head.0,
                previous_head: previous.0,
                shape_kept: kept,
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn an_approval_at_an_older_commit_joined_by_kept_heads_merges() {
    let world = approved_two_pushes_back();
    let shapes = MemoryHeadShapes::new();
    record_pushes(&world, &shapes, true).await;
    let fake = fake_of(&world);
    let evaluation = run_evaluate_with(
        &fake,
        &settings(&world, None),
        &default_required_ci(),
        Some(&shapes),
    )
    .await;
    assert_eq!(evaluation.line["outcome"], "merged", "{evaluation:?}");
    assert_eq!(merges(&fake), vec![(head(), format!("{TITLE} (#{PR})"))]);
}

#[tokio::test]
async fn an_approval_at_an_older_commit_behind_a_changed_head_is_refused() {
    let world = approved_two_pushes_back();
    let shapes = MemoryHeadShapes::new();
    record_pushes(&world, &shapes, false).await;
    let fake = fake_of(&world);
    let evaluation = run_evaluate_with(
        &fake,
        &settings(&world, None),
        &default_required_ci(),
        Some(&shapes),
    )
    .await;
    assert_ne!(evaluation.line["outcome"], "merged", "{evaluation:?}");
    assert!(evaluation.refusal.is_some(), "{evaluation:?}");
    assert!(merges(&fake).is_empty());
}

#[tokio::test]
async fn with_no_recorded_heads_an_older_approval_reads_as_without_a_store() {
    let world = approved_two_pushes_back();
    let fake = fake_of(&world);
    let without = run_evaluate(&fake, &settings(&world, None)).await;
    let fake = fake_of(&world);
    let shapes = MemoryHeadShapes::new();
    let empty = run_evaluate_with(
        &fake,
        &settings(&world, None),
        &default_required_ci(),
        Some(&shapes),
    )
    .await;
    assert_eq!(empty.line, without.line);
    assert_eq!(empty.refusal, without.refusal);
    assert_ne!(empty.line["outcome"], "merged", "{empty:?}");
    assert!(merges(&fake).is_empty());
}
