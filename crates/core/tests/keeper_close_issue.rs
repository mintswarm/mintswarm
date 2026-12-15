//! The keeper's issue close against the fake tracker: a delivered close posts the keyed note and
//! closes as completed, a superseded close closes as not planned, an issue already closed is left
//! alone, every refusal writes nothing, a close that fails after the note is a tracker error and
//! a second run reuses the note, and the record URL's two forms parse.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use mintswarm_core::keeper::close_issue::{
    CloseError, Closing, KEY, Outcome, Refusal, Request, close_issue, record_comment,
};
use mintswarm_core::testing::tracker::{FakeTracker, FakeTrackerError, FakeWrite};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    CheckRun, CheckSuite, CloseReason, CombinedStatus, Comment, CommentReads, Comments, Cursor,
    Issue, IssueRead, IssueState, IssueType, Issues, Login, PullDetail, RequestedReviewers, Review,
    ReviewComment, ReviewThread, Reviews, SubItem, TrackerBase,
};
use mintswarm_domain::vcs::BranchName;

const REPO: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const STEER: &str = "<!-- mintswarm: steer -->";
const NOTE: &str = "<!-- mintswarm: note -->";
/// The issue closed.
const ISSUE: u64 = 570;
/// The issue the record is on, when it is not [`ISSUE`].
const RECORD_ISSUE: u64 = 1371;
/// The delivering pull request.
const PR: u64 = 1688;
/// The replacing issue.
const BY: u64 = 1293;
const RECORD_ID: u64 = 7712;
const WORK: &str = "master";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn issue(number: u64, open: bool) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: if open { "open" } else { "closed" }.to_owned(),
        state_reason: (!open).then(|| "completed".to_owned()),
        labels: Vec::new(),
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: login("maintainer"),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn record_url(on: u64) -> String {
    format!("https://github.com/{REPO}/issues/{on}#issuecomment-{RECORD_ID}")
}

fn record(on: u64, author: &str, body: &str) -> Comment {
    Comment {
        id: RECORD_ID,
        author: login(author),
        author_is_bot: author.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: "2026-12-14T10:00:00Z".to_owned(),
        updated_at: "2026-12-14T10:00:00Z".to_owned(),
        url: record_url(on),
    }
}

fn steer_body() -> String {
    format!("{STEER}\nQuestions and answers from the maintainer in the session.\n")
}

fn merge_sha() -> RevId {
    RevId("b".repeat(40))
}

fn pull(merged: bool, base: &str) -> PullDetail {
    PullDetail {
        number: PrNumber(PR),
        url: format!("https://github.com/{REPO}/pull/{PR}"),
        title: "feat(core): the work".to_owned(),
        state: if merged { "closed" } else { "open" }.to_owned(),
        draft: false,
        base: BranchName(base.to_owned()),
        branch: BranchName(format!("mintswarm/{PR}-work")),
        head: RevId("a".repeat(40)),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: None,
        mergeable_state: None,
        merged,
        merge_commit: merged.then(merge_sha),
        changed_files: 1,
        author: Some(login(BEE)),
        body: String::new(),
        created_at: "2026-12-01T10:00:00Z".to_owned(),
        merged_at: merged.then(|| "2026-12-02T10:00:00Z".to_owned()),
        merged_by: merged.then(|| login(KEEPER)),
        updated_at: None,
        closed_at: None,
    }
}

/// The fake with [`ISSUE`] open, the keeper's steer record on it, [`BY`] and the merged
/// [`PR`] into the work branch.
fn world() -> FakeTracker {
    let fake = FakeTracker::new(login(KEEPER));
    fake.add_issue(issue(ISSUE, true));
    fake.add_issue(issue(BY, true));
    fake.add_comment(&IssueNumber(ISSUE), record(ISSUE, KEEPER, &steer_body()));
    fake.add_pull(pull(true, WORK));
    fake
}

/// Closes [`ISSUE`] with `closing` on the record at `url`.
async fn close<T>(
    tracker: &T,
    closing: &Closing,
    url: &str,
) -> Result<Outcome, CloseError<T::Error>>
where
    T: Issues + CommentReads + Comments + Reviews,
    T::Error: mintswarm_core::tracker::ReadFailure,
{
    let request = Request {
        issue: &IssueNumber(ISSUE),
        repository: REPO,
        record_url: url,
        record_id: RECORD_ID,
        closing,
        work_branch: &BranchName(WORK.to_owned()),
        keeper: &login(KEEPER),
    };
    close_issue(tracker, &request).await
}

fn delivered() -> Closing {
    Closing::Delivered { pr: PrNumber(PR) }
}

fn superseded(by: u64) -> Closing {
    Closing::Superseded {
        by: IssueNumber(by),
    }
}

/// The body of the one comment write in `writes`.
fn posted(writes: &[FakeWrite]) -> String {
    let bodies: Vec<&String> = writes
        .iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. } => Some(body),
            _ => None,
        })
        .collect();
    assert_eq!(bodies.len(), 1, "{writes:?}");
    bodies[0].clone()
}

fn closed_as(writes: &[FakeWrite], reason: CloseReason) -> bool {
    writes.iter().any(|write| {
        *write
            == FakeWrite::SetIssueState {
                issue: IssueNumber(ISSUE),
                state: IssueState::Closed(reason),
            }
    })
}

#[tokio::test]
async fn a_delivered_close_posts_the_keyed_note_and_closes_as_completed() {
    let fake = world();
    let url = record_url(ISSUE);
    let outcome = close(&fake, &delivered(), &url).await.unwrap();
    let Outcome::Closed { reason, comment } = outcome else {
        panic!("not closed: {outcome:?}");
    };
    assert_eq!(reason, CloseReason::Completed);
    let writes = fake.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(matches!(
        &writes[0],
        FakeWrite::PostComment { issue, .. } if issue.0 == ISSUE
    ));
    assert!(
        closed_as(&writes[1..], CloseReason::Completed),
        "{writes:?}"
    );
    let body = posted(&writes);
    assert_eq!(comment.body, body);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines[0], NOTE);
    assert_eq!(lines[1], KEY);
    assert_eq!(KEY, "<!-- mintswarm: issue closed -->");
    assert!(!lines.contains(&STEER), "{body}");
    assert!(body.contains(&url), "{body}");
    assert!(body.contains(&format!("#{PR}")), "{body}");
    assert!(
        body.contains(&format!("https://github.com/{REPO}/pull/{PR}")),
        "{body}"
    );
    assert!(body.contains(&merge_sha().0), "{body}");
    assert!(body.contains(WORK), "{body}");
}

#[tokio::test]
async fn a_superseded_close_closes_as_not_planned_on_a_record_elsewhere() {
    let fake = FakeTracker::new(login(KEEPER));
    fake.add_issue(issue(ISSUE, true));
    fake.add_issue(issue(BY, true));
    fake.add_issue(issue(RECORD_ISSUE, true));
    fake.add_comment(
        &IssueNumber(RECORD_ISSUE),
        record(RECORD_ISSUE, KEEPER, &steer_body()),
    );
    let url = record_url(RECORD_ISSUE);
    let outcome = close(&fake, &superseded(BY), &url).await.unwrap();
    assert!(
        matches!(
            outcome,
            Outcome::Closed {
                reason: CloseReason::NotPlanned,
                ..
            }
        ),
        "{outcome:?}"
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(closed_as(&writes, CloseReason::NotPlanned), "{writes:?}");
    let body = posted(&writes);
    assert!(body.contains(&format!("replaced by #{BY}")), "{body}");
    assert!(
        body.contains(&format!("https://github.com/{REPO}/issues/{BY}")),
        "{body}"
    );
    assert!(body.contains(&url), "{body}");
}

#[tokio::test]
async fn an_issue_already_closed_is_left_alone_with_its_reason() {
    let fake = FakeTracker::new(login(KEEPER));
    fake.add_issue(issue(ISSUE, false));
    fake.add_comment(&IssueNumber(ISSUE), record(ISSUE, KEEPER, &steer_body()));
    fake.add_pull(pull(true, WORK));
    let outcome = close(&fake, &delivered(), &record_url(ISSUE))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        Outcome::AlreadyClosed {
            state_reason: Some("completed".to_owned())
        }
    );
    assert_eq!(fake.writes(), []);
}

/// What a refusal case changes in [`world`], and the refusal it expects.
struct Case {
    name: &'static str,
    closing: Closing,
    url: String,
    record: Option<Comment>,
    pull: Option<PullDetail>,
    expect: fn(&Refusal) -> bool,
}

#[tokio::test]
async fn each_refusal_writes_nothing() {
    let other_url = format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-1");
    let cases = [
        Case {
            name: "a missing comment",
            closing: delivered(),
            url: record_url(ISSUE),
            record: None,
            pull: None,
            expect: |r| matches!(r, Refusal::NoComment { id: RECORD_ID, .. }),
        },
        Case {
            name: "a comment at another URL",
            closing: delivered(),
            url: other_url,
            record: Some(record(ISSUE, KEEPER, &steer_body())),
            pull: None,
            expect: |r| matches!(r, Refusal::OtherUrl { .. }),
        },
        Case {
            name: "a comment by a person",
            closing: delivered(),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, "maintainer", &steer_body())),
            pull: None,
            expect: |r| matches!(r, Refusal::NotKeeper { .. }),
        },
        Case {
            name: "a keeper comment without the steer marker",
            closing: delivered(),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, KEEPER, "Questions and answers.\n")),
            pull: None,
            expect: |r| matches!(r, Refusal::NoSteerMarker { .. }),
        },
        Case {
            name: "a bee comment with the steer marker",
            closing: delivered(),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, BEE, &steer_body())),
            pull: None,
            expect: |r| matches!(r, Refusal::NotKeeper { .. }),
        },
        Case {
            name: "an unmerged pull request",
            closing: delivered(),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, KEEPER, &steer_body())),
            pull: Some(pull(false, WORK)),
            expect: |r| matches!(r, Refusal::NotMerged { pr: PR }),
        },
        Case {
            name: "a pull request merged into another branch",
            closing: delivered(),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, KEEPER, &steer_body())),
            pull: Some(pull(true, "develop")),
            expect: |r| matches!(r, Refusal::OtherBase { pr: PR, .. }),
        },
        Case {
            name: "a missing replacing issue",
            closing: superseded(9999),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, KEEPER, &steer_body())),
            pull: None,
            expect: |r| matches!(r, Refusal::NoSupersedingIssue { by: 9999, .. }),
        },
        Case {
            name: "an issue replaced by itself",
            closing: superseded(ISSUE),
            url: record_url(ISSUE),
            record: Some(record(ISSUE, KEEPER, &steer_body())),
            pull: None,
            expect: |r| matches!(r, Refusal::SupersedesItself { issue: ISSUE }),
        },
    ];
    for case in cases {
        let fake = FakeTracker::new(login(KEEPER));
        fake.add_issue(issue(ISSUE, true));
        fake.add_issue(issue(BY, true));
        if let Some(record) = case.record {
            fake.add_comment(&IssueNumber(ISSUE), record);
        }
        fake.add_pull(case.pull.unwrap_or_else(|| pull(true, WORK)));
        let error = close(&fake, &case.closing, &case.url).await.unwrap_err();
        let CloseError::Refused(refusal) = &error else {
            panic!("{}: not a refusal: {error:?}", case.name);
        };
        assert!((case.expect)(refusal), "{}: {refusal:?}", case.name);
        assert!(
            error.to_string().starts_with("refused: "),
            "{}: {error}",
            case.name
        );
        assert_eq!(fake.writes(), [], "{}", case.name);
    }
}

#[tokio::test]
async fn a_failed_close_after_the_note_is_a_tracker_error_and_a_rerun_reuses_the_note() {
    let fake = world();
    let url = record_url(ISSUE);
    let failing = FailingClose(&fake);
    let error = close(&failing, &delivered(), &url).await.unwrap_err();
    assert!(
        matches!(error, CloseError::Tracker(FakeTrackerError::Refused)),
        "{error:?}"
    );
    let writes = fake.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    let body = posted(&writes);
    let outcome = close(&fake, &delivered(), &url).await.unwrap();
    let Outcome::Closed { comment, .. } = outcome else {
        panic!("not closed: {outcome:?}");
    };
    assert_eq!(comment.body, body);
    let writes = fake.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!(posted(&writes), body);
    assert!(closed_as(&writes, CloseReason::Completed), "{writes:?}");
}

#[test]
fn a_record_url_names_an_issue_or_pull_request_comment() {
    assert_eq!(
        record_comment(
            "https://github.com/Mintswarm/MintSwarm/issues/570#issuecomment-42",
            REPO
        ),
        Some((570, 42))
    );
    assert_eq!(
        record_comment(
            "https://github.com/mintswarm/mintswarm/pull/1688#issuecomment-7",
            REPO
        ),
        Some((1688, 7))
    );
    for bad in [
        "https://github.com/other/repo/issues/570#issuecomment-42",
        "https://github.com/mintswarm/mintswarm/issues/570",
        "https://github.com/mintswarm/mintswarm/issues/570#issuecomment-",
        "https://github.com/mintswarm/mintswarm/issues/570#issuecomment-x1",
        "https://github.com/mintswarm/mintswarm/issues/570#issuecomment-0",
        "https://github.com/mintswarm/mintswarm/issues/x#issuecomment-42",
        "http://github.com/mintswarm/mintswarm/issues/570#issuecomment-42",
    ] {
        assert_eq!(record_comment(bad, REPO), None, "{bad}");
    }
}

/// A tracker passing every call to the fake but [`Issues::set_issue_state`], which fails.
struct FailingClose<'a>(&'a FakeTracker);

impl TrackerBase for FailingClose<'_> {
    type Error = FakeTrackerError;
}

impl Issues for FailingClose<'_> {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        self.0.fetch_ready().await
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        self.0.read_issue(issue, since).await
    }

    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, Self::Error> {
        self.0.create_sub_item(parent, item).await
    }

    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        self.0.set_issue_type(issue, kind).await
    }

    async fn set_issue_state(
        &self,
        _issue: IssueNumber,
        _state: IssueState,
    ) -> Result<(), Self::Error> {
        Err(FakeTrackerError::Refused)
    }
}

impl CommentReads for FailingClose<'_> {
    async fn read_comment(&self, id: u64) -> Result<Option<Comment>, Self::Error> {
        self.0.read_comment(id).await
    }
}

impl Comments for FailingClose<'_> {
    async fn post_comment(&self, issue: IssueNumber, body: String) -> Result<Comment, Self::Error> {
        self.0.post_comment(issue, body).await
    }
}

impl Reviews for FailingClose<'_> {
    async fn read_pull(&self, pr: PrNumber) -> Result<PullDetail, Self::Error> {
        self.0.read_pull(pr).await
    }

    async fn read_reviews(&self, pr: PrNumber) -> Result<Vec<Review>, Self::Error> {
        self.0.read_reviews(pr).await
    }

    async fn read_review_comments(&self, pr: PrNumber) -> Result<Vec<ReviewComment>, Self::Error> {
        self.0.read_review_comments(pr).await
    }

    async fn read_review_threads(&self, pr: PrNumber) -> Result<Vec<ReviewThread>, Self::Error> {
        self.0.read_review_threads(pr).await
    }

    async fn read_requested_reviewers(
        &self,
        pr: PrNumber,
    ) -> Result<RequestedReviewers, Self::Error> {
        self.0.read_requested_reviewers(pr).await
    }

    async fn read_check_runs(&self, sha: RevId) -> Result<Vec<CheckRun>, Self::Error> {
        self.0.read_check_runs(sha).await
    }

    async fn read_check_suites(&self, sha: RevId) -> Result<Vec<CheckSuite>, Self::Error> {
        self.0.read_check_suites(sha).await
    }

    async fn read_statuses(&self, sha: RevId) -> Result<CombinedStatus, Self::Error> {
        self.0.read_statuses(sha).await
    }
}
