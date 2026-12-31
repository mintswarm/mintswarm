//! The in-memory tracker: seeded reads, recorded writes and the refusals it shares with the
//! GitHub tracker.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::sync::Arc;

use mintswarm_core::intake::{TicketFiler, TicketFilers};
use mintswarm_core::testing::tracker::{
    FakeCall, FakeMerge, FakeTracker, FakeTrackerError, FakeWrite,
};
use mintswarm_core::tracker::Listing;
use mintswarm_domain::cla::{CommitIdentity, PrCommit};
use mintswarm_domain::field::{
    FieldChange, FieldChangeKind, FieldError, FieldFinding, FieldRead, FieldRef, FieldSource,
    FieldValue,
};
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::source_ref::{Neutralised, RepoLocator, SourceRefs, Surface, neutralise};
use mintswarm_domain::tracker::{
    Artifact, ArtifactReads, Assignee, AssignmentReason, Assignments, ChangedFile, CheckRun,
    CheckState, CheckSuite, CodeOwners, Collaborators, CombinedStatus, Comment, CommentEdits,
    Comments, Cursor, Dependency, Direction, FieldHistory, Fields, Issue, IssueType, Issues,
    LabelHistory, LabelSetter, Link, LinkKind, Links, Login, MergeOutcome, Merged, Merges,
    ParentIssue, PullDetail, Reactions, RepoRole, RequestedReviewers, Review, ReviewComment,
    ReviewRequests, ReviewThread, ReviewTimeline, ReviewTimelineEvent, Reviews, SetBy, Statuses,
    SubItem,
};
use mintswarm_domain::tracker::{CloseReason, IssueState as TrackerIssueState, SubIssue};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{
    AssignedEvent, IssueList, IssueQuery, IssueState, Kinds, NOTE_MARKER, Token,
};
use mintswarm_rules::render::decision::refusal;
use mintswarm_rules::render::message::{Messages, Reason};

const BOT: &str = "mintswarm-dev-keeper[bot]";
const ISSUE: IssueNumber = IssueNumber(7);
const KEY: &str = "<!-- mintswarm: blockers open=12 -->";

fn issue(number: u64) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".into(),
        labels: vec!["mintswarm".into()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login("maintainer".into()),
        author_is_bot: false,
        url: format!("https://github.com/acme/widgets/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn comment(id: u64, updated_at: &str) -> Comment {
    Comment {
        id,
        author: Login("maintainer".into()),
        author_is_bot: false,
        body: format!("Comment {id}."),
        created_at: updated_at.into(),
        updated_at: updated_at.into(),
        url: String::new(),
    }
}

fn effort_source() -> FieldSource {
    FieldSource::Field {
        name: "Effort".into(),
    }
}

fn effort() -> FieldRef {
    FieldRef {
        source: effort_source(),
        options: ["S", "M", "L"].map(String::from).to_vec(),
    }
}

fn note(text: &str) -> String {
    format!("{NOTE_MARKER}\n{KEY}\n{text}")
}

fn fake() -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.into())).with_statuses(["Queued", "Done"]);
    fake.add_issue(issue(7));
    fake
}

/// Drives a tracker through every capability the GitHub tracker implements, so the fake is
/// shown at compile time to implement the same traits.
async fn drive<T>(tracker: &T) -> (FieldRead, Option<String>, Comment)
where
    T: Issues
        + Links
        + Fields
        + Statuses
        + Comments
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + Collaborators
        + Reviews
        + CodeOwners
        + FieldHistory
        + Merges<MergeToken = Token>,
{
    tracker.read_field_history(ISSUE, &effort()).await.unwrap();
    tracker.read_check_runs(RevId(HEAD.into())).await.unwrap();
    tracker.read_codeowners(RevId(HEAD.into())).await.unwrap();
    tracker.read_issue(ISSUE, None).await.unwrap();
    tracker.read_parent(ISSUE).await.unwrap();
    tracker
        .read_permission(Login("maintainer".into()))
        .await
        .unwrap();
    tracker.read_links(ISSUE).await.unwrap();
    tracker
        .read_dependencies(ISSUE, Direction::BlockedBy)
        .await
        .unwrap();
    tracker
        .set_field(ISSUE, &effort(), Some("M"))
        .await
        .unwrap();
    tracker.set_status(ISSUE, "Done".into()).await.unwrap();
    let posted = tracker.post_comment(ISSUE, note("Hello.")).await.unwrap();
    (
        tracker.read_field(ISSUE, &effort()).await.unwrap(),
        tracker.read_status(ISSUE).await.unwrap(),
        posted,
    )
}

#[tokio::test]
async fn it_implements_the_capabilities_of_the_github_tracker() {
    let fake = fake();
    let (field, status, posted) = drive(&fake).await;
    assert_eq!(
        field,
        FieldRead::Value(FieldValue {
            field_id: None,
            option_id: None,
            name: "M".into(),
        })
    );
    assert_eq!(status.as_deref(), Some("Done"));
    assert_eq!(posted.author, Login(BOT.into()));
    assert_eq!(fake.comments(&ISSUE), [posted]);
}

#[tokio::test]
async fn seeded_reads_come_back() {
    let fake = fake();
    fake.add_comment(&ISSUE, comment(1, "2026-11-20T08:00:00Z"));
    fake.add_comment(&ISSUE, comment(2, "2026-11-22T08:00:00Z"));
    let links = vec![Link {
        kind: LinkKind::Parent,
        number: 3,
    }];
    fake.set_links(&ISSUE, links.clone());
    let blockers = vec![Dependency {
        repository: "acme/widgets".into(),
        number: IssueNumber(12),
        open: true,
    }];
    fake.set_dependencies(&ISSUE, Direction::BlockedBy, blockers.clone());
    fake.put_field(&ISSUE, effort_source(), "L");
    fake.put_status(&ISSUE, "Queued");

    let read = fake.read_issue(ISSUE, None).await.unwrap();
    assert_eq!(read.issue, issue(7));
    assert_eq!(read.comments.len(), 2);
    assert_eq!(read.cursor, Cursor("2026-11-22T08:00:00Z".into()));
    // `since` is inclusive, as on GitHub.
    let read = fake
        .read_issue(ISSUE, Some(Cursor("2026-11-22T08:00:00Z".into())))
        .await
        .unwrap();
    assert_eq!(read.comments, [comment(2, "2026-11-22T08:00:00Z")]);
    assert_eq!(fake.read_links(ISSUE).await.unwrap(), links);
    assert_eq!(
        fake.read_dependencies(ISSUE, Direction::BlockedBy)
            .await
            .unwrap(),
        blockers
    );
    assert!(
        fake.read_dependencies(ISSUE, Direction::Blocking)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fake.read_field(ISSUE, &effort()).await.unwrap().finding(),
        None
    );
    assert_eq!(
        fake.read_status(ISSUE).await.unwrap().as_deref(),
        Some("Queued")
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn accepted_writes_are_recorded_in_order() {
    let fake = fake();
    fake.set_now("2026-11-26T12:00:00Z");
    fake.set_field(ISSUE, &effort(), Some("M")).await.unwrap();
    fake.set_status(ISSUE, "Done".into()).await.unwrap();
    fake.set_status(ISSUE, "Done".into()).await.unwrap();
    let posted = fake.post_comment(ISSUE, note("One.")).await.unwrap();
    fake.set_field(ISSUE, &effort(), None).await.unwrap();
    assert_eq!(
        fake.writes(),
        [
            FakeWrite::SetField {
                issue: ISSUE,
                field: effort_source(),
                option: Some("M".into()),
            },
            FakeWrite::SetStatus {
                issue: ISSUE,
                status: "Done".into(),
            },
            FakeWrite::SetStatus {
                issue: ISSUE,
                status: "Done".into(),
            },
            FakeWrite::PostComment {
                issue: ISSUE,
                body: note("One."),
            },
            FakeWrite::SetField {
                issue: ISSUE,
                field: effort_source(),
                option: None,
            },
        ]
    );
    assert_eq!(posted.created_at, "2026-11-26T12:00:00Z");
    assert_eq!(fake.field(&ISSUE, &effort_source()), None);
    assert_eq!(fake.status(&ISSUE).as_deref(), Some("Done"));
}

#[tokio::test]
async fn refused_writes_are_not_recorded() {
    let fake = fake();
    assert_eq!(
        fake.set_field(ISSUE, &effort(), Some("XXL")).await,
        Err(FieldError::Field(FieldFinding::OptionUnmapped))
    );
    assert_eq!(
        fake.set_status(ISSUE, "Parked".into()).await,
        Err(FakeTrackerError::UnknownStatus {
            name: "Parked".into()
        })
    );
    assert_eq!(
        fake.post_comment(ISSUE, format!("{NOTE_MARKER}\nNo key."))
            .await,
        Err(FakeTrackerError::Unmarked)
    );
    let recreated = FieldError::Field(FieldFinding::FieldRecreated);
    fake.fail_fields(&ISSUE, recreated.clone());
    assert_eq!(
        fake.set_field(ISSUE, &effort(), Some("M")).await,
        Err(recreated.clone())
    );
    assert_eq!(fake.read_field(ISSUE, &effort()).await, Err(recreated));
    assert!(fake.writes().is_empty());
    assert!(fake.comments(&ISSUE).is_empty());
    assert_eq!(fake.status(&ISSUE), None);
}

#[tokio::test]
async fn a_stored_value_the_map_does_not_list_is_unmapped() {
    let fake = fake();
    fake.put_field(&ISSUE, effort_source(), "Huge");
    assert_eq!(
        fake.read_field(ISSUE, &effort()).await,
        Err(FieldError::Field(FieldFinding::OptionUnmapped))
    );
}

#[tokio::test]
async fn an_unreadable_issue_fails_its_reads() {
    let fake = fake();
    fake.unreadable(&ISSUE);
    let unreadable = FakeTrackerError::Unreadable { issue: ISSUE };
    assert_eq!(fake.read_issue(ISSUE, None).await, Err(unreadable.clone()));
    assert_eq!(fake.read_links(ISSUE).await, Err(unreadable.clone()));
    assert_eq!(
        fake.read_dependencies(ISSUE, Direction::Blocking).await,
        Err(unreadable.clone())
    );
    assert_eq!(fake.read_status(ISSUE).await, Err(unreadable));
    assert!(matches!(
        fake.read_field(ISSUE, &effort()).await,
        Err(FieldError::Transport(_))
    ));
}

#[tokio::test]
async fn an_unknown_issue_is_no_such_issue() {
    let fake = fake();
    assert_eq!(
        fake.read_issue(IssueNumber(99), None).await,
        Err(FakeTrackerError::NoSuchIssue {
            issue: IssueNumber(99)
        })
    );
}

#[tokio::test]
async fn unsupported_operations_are_refused() {
    let fake = fake();
    assert_eq!(
        fake.fetch_ready().await.map(|_| ()).unwrap_err(),
        FakeTrackerError::Unsupported {
            operation: "fetch_ready"
        }
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn set_issue_type_sets_the_stored_type() {
    let fake = fake();
    fake.set_issue_type(ISSUE, IssueType::Plan).await.unwrap();
    let read = fake.read_issue(ISSUE, None).await.unwrap();
    assert_eq!(read.issue.issue_type, Some(IssueType::Plan));
    assert_eq!(
        fake.writes(),
        [FakeWrite::SetIssueType {
            issue: ISSUE,
            kind: IssueType::Plan
        }]
    );
    assert_eq!(
        fake.set_issue_type(IssueNumber(99), IssueType::Plan)
            .await
            .unwrap_err(),
        FakeTrackerError::NoSuchIssue {
            issue: IssueNumber(99)
        }
    );
    assert_eq!(fake.writes().len(), 1);
}

fn artifact(body: &str) -> Artifact {
    Artifact {
        name: "Plan".into(),
        body: body.into(),
    }
}

/// The fake with comment 1 and artifact 1 seeded on the issue.
fn editable() -> FakeTracker {
    let fake = fake();
    fake.add_comment(&ISSUE, comment(1, "2026-11-20T08:00:00Z"));
    fake.add_artifact(&ISSUE, 1, artifact("Version 1."));
    fake
}

#[tokio::test]
async fn reactions_and_edits_are_recorded_in_order() {
    let fake = editable();
    fake.set_now("2026-11-26T12:00:00Z");
    fake.react_plus_one(1).await.unwrap();
    fake.react_plus_one(1).await.unwrap();
    let edited = fake.edit_comment(1, "Edited.".into()).await.unwrap();
    let updated = fake
        .update_artifact(ISSUE, 1, "Version 2.".into())
        .await
        .unwrap();
    assert_eq!(
        fake.writes(),
        [
            FakeWrite::React { comment: 1 },
            FakeWrite::React { comment: 1 },
            FakeWrite::EditComment {
                comment: 1,
                body: "Edited.".into(),
            },
            FakeWrite::UpdateArtifact {
                issue: ISSUE,
                number: 1,
                body: "Version 2.".into(),
            },
        ]
    );
    assert!(fake.reacted(1));
    assert_eq!(edited.body, "Edited.");
    assert_eq!(edited.created_at, "2026-11-20T08:00:00Z");
    assert_eq!(edited.updated_at, "2026-11-26T12:00:00Z");
    assert_eq!(fake.comments(&ISSUE), [edited]);
    assert_eq!(updated, artifact("Version 2."));
    assert_eq!(fake.artifact(&ISSUE, 1), Some(updated));
}

#[tokio::test]
async fn refused_reactions_and_edits_are_not_recorded() {
    let fake = editable();
    fake.refuse_comment(1);
    fake.refuse_artifact(&ISSUE, 1);
    assert_eq!(fake.react_plus_one(1).await, Err(FakeTrackerError::Refused));
    assert_eq!(
        fake.edit_comment(1, "Edited.".into()).await,
        Err(FakeTrackerError::Refused)
    );
    assert_eq!(
        fake.update_artifact(ISSUE, 1, "Version 2.".into()).await,
        Err(FakeTrackerError::Refused)
    );
    assert!(fake.writes().is_empty());
    assert!(!fake.reacted(1));
    assert_eq!(fake.comments(&ISSUE), [comment(1, "2026-11-20T08:00:00Z")]);
    assert_eq!(fake.artifact(&ISSUE, 1), Some(artifact("Version 1.")));
}

#[tokio::test]
async fn unknown_comments_and_artifacts_are_not_found() {
    let fake = editable();
    assert_eq!(
        fake.react_plus_one(99).await,
        Err(FakeTrackerError::NoSuchComment { comment: 99 })
    );
    assert_eq!(
        fake.edit_comment(99, "Edited.".into()).await,
        Err(FakeTrackerError::NoSuchComment { comment: 99 })
    );
    assert_eq!(
        fake.update_artifact(ISSUE, 2, "Version 2.".into()).await,
        Err(FakeTrackerError::NoSuchArtifact {
            issue: ISSUE,
            number: 2
        })
    );
    assert!(fake.writes().is_empty());
    assert!(!fake.reacted(99));
}

#[tokio::test]
async fn permissions_are_the_seeded_roles() {
    let fake = fake();
    fake.set_role(Login("maintainer".into()), RepoRole::Admin);
    assert_eq!(
        fake.read_permission(Login("maintainer".into())).await,
        Ok(RepoRole::Admin)
    );
    assert_eq!(
        fake.read_permission(Login("stranger".into())).await,
        Ok(RepoRole::NoAccess)
    );
}

#[tokio::test]
async fn the_parent_agrees_with_the_links() {
    let fake = fake();
    assert_eq!(fake.read_parent(ISSUE).await, Ok(None));
    fake.set_links(
        &ISSUE,
        vec![
            Link {
                kind: LinkKind::SubItem,
                number: 9,
            },
            Link {
                kind: LinkKind::Parent,
                number: 3,
            },
        ],
    );
    // A parent link to an issue that is not seeded is the fake's not-found error.
    assert_eq!(
        fake.read_parent(ISSUE).await,
        Err(FakeTrackerError::NoSuchIssue {
            issue: IssueNumber(3)
        })
    );
    fake.add_issue(Issue {
        author: Login("helper".into()),
        author_is_bot: true,
        ..issue(3)
    });
    let parent = fake
        .read_links(ISSUE)
        .await
        .unwrap()
        .into_iter()
        .find(|link| link.kind == LinkKind::Parent)
        .map(|link| IssueNumber(link.number));
    assert_eq!(parent, Some(IssueNumber(3)));
    assert_eq!(
        fake.read_parent(ISSUE).await,
        Ok(Some(ParentIssue {
            number: IssueNumber(3),
            author: Some(Login("helper".into())),
            author_is_bot: true,
        }))
    );
}

#[tokio::test]
async fn a_close_then_a_reopen_reads_back_in_the_sub_issues_and_the_dependencies() {
    let fake = fake();
    fake.add_issue(issue(8));
    fake.add_issue(issue(9));
    fake.set_links(
        &ISSUE,
        vec![
            Link {
                kind: LinkKind::SubItem,
                number: 8,
            },
            // A linked child that was not seeded is left out of the listing.
            Link {
                kind: LinkKind::SubItem,
                number: 30,
            },
        ],
    );
    fake.set_links(
        &IssueNumber(8),
        vec![Link {
            kind: LinkKind::Parent,
            number: 7,
        }],
    );
    fake.link_dependency(IssueNumber(9), IssueNumber(8))
        .await
        .unwrap();
    let child = |open: bool, reason: Option<&str>| SubIssue {
        repository: "o/r".to_owned(),
        number: IssueNumber(8),
        open,
        state_reason: reason.map(str::to_owned),
    };
    assert_eq!(
        fake.read_sub_issues(ISSUE).await,
        Ok(vec![child(true, None)])
    );

    fake.set_now("2026-02-01T00:00:00Z");
    let closed = TrackerIssueState::Closed(CloseReason::Completed);
    fake.set_issue_state(IssueNumber(8), closed).await.unwrap();
    assert_eq!(
        fake.read_sub_issues(ISSUE).await,
        Ok(vec![child(false, Some("completed"))])
    );
    let read = fake.read_issue(IssueNumber(8), None).await.unwrap().issue;
    assert_eq!(read.state, "closed");
    assert_eq!(read.closed_at.as_deref(), Some("2026-02-01T00:00:00Z"));
    let blockers = fake
        .read_dependencies(IssueNumber(9), Direction::BlockedBy)
        .await
        .unwrap();
    assert!(blockers.iter().all(|blocker| !blocker.open), "{blockers:?}");

    fake.set_issue_state(IssueNumber(8), TrackerIssueState::Open)
        .await
        .unwrap();
    assert_eq!(
        fake.read_sub_issues(ISSUE).await,
        Ok(vec![child(true, Some("reopened"))])
    );
    let read = fake.read_issue(IssueNumber(8), None).await.unwrap().issue;
    assert_eq!((read.state.as_str(), read.closed_at), ("open", None));
    let blockers = fake
        .read_dependencies(IssueNumber(9), Direction::BlockedBy)
        .await
        .unwrap();
    assert!(blockers.iter().all(|blocker| blocker.open), "{blockers:?}");

    let states: Vec<_> = fake
        .writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::SetIssueState { issue, state } => Some((issue, state)),
            _ => None,
        })
        .collect();
    assert_eq!(
        states,
        [
            (IssueNumber(8), closed),
            (IssueNumber(8), TrackerIssueState::Open)
        ]
    );
    assert_eq!(
        fake.set_issue_state(IssueNumber(31), TrackerIssueState::Open)
            .await,
        Err(FakeTrackerError::NoSuchIssue {
            issue: IssueNumber(31)
        })
    );
}

#[tokio::test]
async fn a_failed_next_field_write_fails_once_and_no_read() {
    let fake = fake();
    fake.put_field(&ISSUE, effort_source(), "S");
    fake.fail_next_field_write(&ISSUE, FieldError::Transport("down".into()));
    assert!(fake.read_field(ISSUE, &effort()).await.is_ok());
    assert!(fake.set_field(ISSUE, &effort(), Some("M")).await.is_err());
    assert!(fake.read_field(ISSUE, &effort()).await.is_ok());
    assert_eq!(fake.set_field(ISSUE, &effort(), Some("M")).await, Ok(()));
    assert_eq!(fake.field(&ISSUE, &effort_source()).as_deref(), Some("M"));
}

const PR: PrNumber = PrNumber(400);
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const MOVED: &str = "89abcdef0123456789abcdef0123456789abcdef";
const MERGE_TOKEN: &str = "ghs_f4keM3rgeT0ken";

fn pull() -> PullDetail {
    PullDetail {
        number: PR,
        url: "https://github.com/acme/widgets/pull/400".into(),
        title: "feat(domain): GitHub REST reads".into(),
        state: "open".into(),
        draft: false,
        base: BranchName("master".into()),
        branch: BranchName("mintswarm/180-rest-reads".into()),
        head: RevId(HEAD.into()),
        head_repo: Some("acme/widgets".into()),
        labels: vec!["mintswarm".into()],
        mergeable: Some(true),
        mergeable_state: Some("clean".into()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: None,
        body: String::new(),
        created_at: "2026-01-01T00:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    }
}

fn with_pull() -> FakeTracker {
    let fake = fake();
    fake.add_pull(pull());
    fake
}

/// `text` neutralised on the squash title surface of a repository that reads from no source,
/// so unchanged.
fn title(text: &str) -> Neutralised {
    let landing = RepoLocator::parse("acme/widgets").unwrap();
    neutralise(text, Surface::SquashTitle, &landing, &SourceRefs::empty())
}

/// `text` neutralised on the squash message surface, unchanged as [`title`] gives a title.
fn message(text: &str) -> Neutralised {
    let landing = RepoLocator::parse("acme/widgets").unwrap();
    neutralise(text, Surface::SquashMessage, &landing, &SourceRefs::empty())
}

fn merge_token() -> Token {
    Token::new(MERGE_TOKEN.to_owned(), u64::MAX)
}

#[tokio::test]
async fn seeded_pr_reads_come_back() {
    let fake = with_pull();
    let head = RevId(HEAD.into());
    let reviews = vec![Review {
        id: 77,
        author: Login("maintainer".into()),
        state: "APPROVED".into(),
        submitted_at: Some("2026-11-25T10:00:00Z".into()),
        commit: Some(head.clone()),
        url: String::new(),
        author_is_bot: false,
        body: "Looks right.".into(),
    }];
    let comments = vec![ReviewComment {
        id: 901,
        review: Some(77),
        author: Login("maintainer".into()),
        author_is_bot: false,
        body: "Nit.".into(),
        created_at: "2026-11-25T10:05:00Z".into(),
        updated_at: "2026-11-25T10:05:00Z".into(),
        url: String::new(),
    }];
    let threads = vec![ReviewThread {
        id: "PRRT_1".into(),
        resolved: false,
        first_author: None,
        first_body: None,
        later_authors: Vec::new(),
    }];
    let requested = RequestedReviewers {
        users: vec![Login("maintainer".into())],
        teams: vec!["reviewers".into()],
        bots: Vec::new(),
    };
    let runs = vec![CheckRun {
        id: 3001,
        name: "rust-test".into(),
        status: "completed".into(),
        conclusion: Some("success".into()),
        app: Some("github-actions".into()),
        suite: Some(2001),
    }];
    let suites = vec![CheckSuite {
        id: 2001,
        app: Some("github-actions".into()),
        status: Some("completed".into()),
        conclusion: Some("success".into()),
        latest_check_runs_count: 1,
    }];
    let status = CombinedStatus {
        state: "success".into(),
        total_count: 1,
        statuses: vec![CheckState {
            name: "mintswarm/gates".into(),
            conclusion: Some("success".into()),
            source: "status".into(),
            app: None,
        }],
    };
    let files = vec![ChangedFile {
        path: "crates/github/src/pulls.rs".into(),
        previous_path: None,
        status: "modified".into(),
    }];
    fake.set_reviews(&PR, reviews.clone());
    fake.set_review_comments(&PR, comments.clone());
    fake.set_review_threads(&PR, threads.clone());
    fake.set_requested_reviewers(&PR, requested.clone());
    fake.set_check_runs(&head, runs.clone());
    fake.set_check_suites(&head, suites.clone());
    fake.set_statuses(&head, status.clone());
    fake.set_changed_files(&PR, files.clone());
    assert_eq!(fake.read_pull(PR).await, Ok(pull()));
    assert_eq!(fake.read_reviews(PR).await, Ok(reviews));
    assert_eq!(fake.read_review_comments(PR).await, Ok(comments));
    assert_eq!(fake.read_review_threads(PR).await, Ok(threads));
    assert_eq!(fake.read_requested_reviewers(PR).await, Ok(requested));
    assert_eq!(fake.read_check_runs(head.clone()).await, Ok(runs));
    assert_eq!(fake.read_check_suites(head.clone()).await, Ok(suites));
    assert_eq!(fake.read_statuses(head).await, Ok(status));
    assert_eq!(fake.read_changed_files(PR).await, Ok(files));
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn unseeded_pr_reads_are_empty_or_no_such_pull() {
    let fake = with_pull();
    let other = RevId(MOVED.into());
    assert_eq!(fake.read_reviews(PR).await, Ok(Vec::new()));
    assert_eq!(
        fake.read_requested_reviewers(PR).await,
        Ok(RequestedReviewers::default())
    );
    assert_eq!(fake.read_check_runs(other.clone()).await, Ok(Vec::new()));
    let status = fake.read_statuses(other).await.unwrap();
    assert_eq!(
        (
            status.state.as_str(),
            status.total_count,
            status.statuses.len()
        ),
        ("pending", 0, 0)
    );
    let unknown = PrNumber(401);
    let no_such = Err(FakeTrackerError::NoSuchPull {
        pr: unknown.clone(),
    });
    assert_eq!(fake.read_pull(unknown.clone()).await.map(|_| ()), no_such);
    assert_eq!(
        fake.read_reviews(unknown.clone()).await.map(|_| ()),
        no_such
    );
    assert_eq!(fake.read_changed_files(unknown).await.map(|_| ()), no_such);
}

#[tokio::test]
async fn codeowners_is_the_first_seeded_of_three_paths_or_none() {
    let fake = fake();
    let head = RevId(HEAD.into());
    assert_eq!(fake.read_codeowners(head.clone()).await, Ok(None));
    fake.put_file(&head, "docs/CODEOWNERS", "* @acme/docs\n");
    fake.put_file(&head, "CODEOWNERS", "* @acme/maintainers\n");
    // Another commit's file and a path outside the three are not read.
    fake.put_file(
        &RevId(MOVED.into()),
        ".github/CODEOWNERS",
        "* @acme/other\n",
    );
    fake.put_file(&head, "src/CODEOWNERS", "* @acme/src\n");
    assert_eq!(
        fake.read_codeowners(head.clone()).await,
        Ok(Some(CodeOwnersFile {
            path: RepoPath(b"CODEOWNERS".to_vec()),
            text: "* @acme/maintainers\n".into(),
        }))
    );
    fake.put_file(&head, ".github/CODEOWNERS", "* @acme/github\n");
    assert_eq!(
        fake.read_codeowners(head)
            .await
            .unwrap()
            .map(|file| file.path),
        Some(RepoPath(b".github/CODEOWNERS".to_vec()))
    );
}

#[tokio::test]
async fn codeowners_at_a_moving_ref_is_refused() {
    let fake = fake();
    for rev in ["master", "0123456", &HEAD.to_uppercase()] {
        fake.put_file(&RevId(rev.into()), "CODEOWNERS", "* @acme/maintainers\n");
        assert_eq!(
            fake.read_codeowners(RevId(rev.into())).await,
            Err(FakeTrackerError::InvalidRev {
                rev: RevId(rev.into())
            })
        );
    }
}

#[tokio::test]
async fn a_merge_at_the_head_succeeds_and_is_recorded_with_its_token() {
    let fake = with_pull();
    let outcome = fake
        .merge(
            &merge_token(),
            PR,
            RevId(HEAD.into()),
            title("Title (#400)"),
            message("* feat(core): one\n\n* fix(core): two"),
        )
        .await;
    let commit = RevId(format!("{:040x}", 400));
    assert_eq!(
        outcome,
        Ok(MergeOutcome::Merged(Merged {
            sha: commit.clone()
        }))
    );
    let merged = fake.pull(&PR).unwrap();
    assert!(merged.merged);
    assert_eq!(merged.state, "closed");
    assert_eq!(merged.merge_commit, Some(commit));
    let writes = fake.writes();
    assert_eq!(writes.len(), 1);
    match &writes[0] {
        FakeWrite::Merge {
            pr,
            sha,
            title,
            message,
            token,
        } => {
            assert_eq!(
                (pr, sha, title.as_str(), message.as_str()),
                (
                    &PR,
                    &RevId(HEAD.into()),
                    "Title (#400)",
                    "* feat(core): one\n\n* fix(core): two"
                )
            );
            assert!(
                token.expose() == MERGE_TOKEN,
                "the merge is not recorded with the token passed in"
            );
        }
        other => panic!("not a merge: {other:?}"),
    }
    // A second merge of the merged pull request is refused.
    assert_eq!(
        fake.merge(
            &merge_token(),
            PR,
            RevId(HEAD.into()),
            title("Title"),
            message("")
        )
        .await,
        Ok(MergeOutcome::NotMergeable)
    );
}

#[test]
fn the_fakes_neutraliser_gives_every_text_back_unchanged() {
    let fake = fake();
    for text in [
        "feat(core): upstream/widgets#3 and #12 (#400)",
        "See https://github.com/upstream/widgets/issues/4.\r\nCo-authored-by: Ann <ann@example.com>",
        "",
    ] {
        for surface in [Surface::SquashTitle, Surface::SquashMessage] {
            assert_eq!(fake.neutralise(text, surface).as_str(), text, "{surface:?}");
        }
    }
}

#[tokio::test]
async fn pull_commits_are_the_seeded_ones() {
    let fake = with_pull();
    assert_eq!(fake.read_pull_commits(PR).await, Ok(Vec::new()));
    let commit = PrCommit {
        sha: "1".repeat(40),
        author: CommitIdentity {
            name: Some("Ann".into()),
            email: Some("ann@example.com".into()),
            account: None,
        },
        committer: CommitIdentity {
            name: None,
            email: None,
            account: None,
        },
        message: "feat(core): one".into(),
        verified: true,
    };
    fake.set_pull_commits(&PR, vec![commit.clone()]);
    assert_eq!(fake.read_pull_commits(PR).await, Ok(vec![commit]));
    assert_eq!(
        fake.read_pull_commits(PrNumber(401)).await,
        Err(FakeTrackerError::NoSuchPull { pr: PrNumber(401) })
    );
    fake.fail_next_call(FakeCall::ReadPullCommits);
    assert_eq!(
        fake.read_pull_commits(PR).await,
        Err(FakeTrackerError::CallFailed(FakeCall::ReadPullCommits))
    );
}

#[tokio::test]
async fn a_head_moved_between_check_and_merge_is_head_moved() {
    let fake = with_pull();
    let checked = fake.read_pull(PR).await.unwrap().head;
    fake.move_head(&PR, RevId(MOVED.into()));
    assert_eq!(
        fake.merge(&merge_token(), PR, checked, title("Title"), message(""))
            .await,
        Ok(MergeOutcome::HeadMoved)
    );
    let pull = fake.pull(&PR).unwrap();
    assert!(!pull.merged);
    assert_eq!(pull.head, RevId(MOVED.into()));
}

#[tokio::test]
async fn a_scripted_refusal_is_not_mergeable() {
    let fake = with_pull();
    fake.script_merge(&PR, FakeMerge::NotMergeable);
    let head = RevId(HEAD.into());
    assert_eq!(
        fake.merge(
            &merge_token(),
            PR,
            head.clone(),
            title("Title"),
            message("")
        )
        .await,
        Ok(MergeOutcome::NotMergeable)
    );
    assert!(!fake.pull(&PR).unwrap().merged);
    // The script is used up: the next merge is answered from the state.
    assert!(matches!(
        fake.merge(&merge_token(), PR, head, title("Title"), message(""))
            .await,
        Ok(MergeOutcome::Merged(_))
    ));
}

#[tokio::test]
async fn a_lost_merge_says_whether_it_may_have_landed() {
    let fake = with_pull();
    fake.script_merge(&PR, FakeMerge::Lost { landed: true });
    fake.script_merge(&PR, FakeMerge::Lost { landed: false });
    let mut landed = Vec::new();
    for _ in 0..2 {
        let error = fake
            .merge(
                &merge_token(),
                PR,
                RevId(HEAD.into()),
                title("Title"),
                message(""),
            )
            .await
            .unwrap_err();
        landed.push(FakeTracker::may_have_landed(&error));
    }
    assert_eq!(landed, [true, false]);
    assert!(!FakeTracker::may_have_landed(
        &FakeTrackerError::NoSuchPull { pr: PR }
    ));
}

#[tokio::test]
async fn scripted_merges_carry_their_effect_on_the_pull_request() {
    let fake = with_pull();
    let head = RevId(HEAD.into());
    let moved = RevId(MOVED.into());
    let commit = RevId("c".repeat(40));
    // A scripted head moved moves the head.
    fake.script_merge(
        &PR,
        FakeMerge::HeadMoved {
            head: moved.clone(),
        },
    );
    assert_eq!(
        fake.merge(
            &merge_token(),
            PR,
            head.clone(),
            title("Title"),
            message("")
        )
        .await,
        Ok(MergeOutcome::HeadMoved)
    );
    let pull = fake.read_pull(PR).await.unwrap();
    assert_eq!((pull.head, pull.merged), (moved.clone(), false));
    // A scripted refusal leaves the pull request as it is.
    fake.script_merge(&PR, FakeMerge::NotMergeable);
    assert_eq!(
        fake.merge(
            &merge_token(),
            PR,
            moved.clone(),
            title("Title"),
            message("")
        )
        .await,
        Ok(MergeOutcome::NotMergeable)
    );
    let pull = fake.read_pull(PR).await.unwrap();
    assert_eq!(
        (pull.head, pull.merged, pull.state.as_str()),
        (moved.clone(), false, "open")
    );
    // A lost merge that did not land leaves it as it is too.
    fake.script_merge(&PR, FakeMerge::Lost { landed: true });
    let error = fake
        .merge(
            &merge_token(),
            PR,
            moved.clone(),
            title("Title"),
            message(""),
        )
        .await
        .unwrap_err();
    assert!(FakeTracker::may_have_landed(&error));
    let pull = fake.read_pull(PR).await.unwrap();
    assert_eq!((pull.merged, pull.merge_commit), (false, None));
    // A lost merge that landed after all is merged on read-back.
    fake.script_merge(
        &PR,
        FakeMerge::LostButMerged(Merged {
            sha: commit.clone(),
        }),
    );
    let error = fake
        .merge(
            &merge_token(),
            PR,
            moved.clone(),
            title("Title"),
            message(""),
        )
        .await
        .unwrap_err();
    assert!(FakeTracker::may_have_landed(&error));
    let pull = fake.read_pull(PR).await.unwrap();
    assert_eq!(
        (pull.merged, pull.state.as_str(), pull.merge_commit),
        (true, "closed", Some(commit.clone()))
    );
    // A scripted merge is merged on read-back, with its commit.
    let fake = with_pull();
    fake.script_merge(
        &PR,
        FakeMerge::Merged(Merged {
            sha: commit.clone(),
        }),
    );
    assert_eq!(
        fake.merge(&merge_token(), PR, head, title("Title"), message(""))
            .await,
        Ok(MergeOutcome::Merged(Merged {
            sha: commit.clone()
        }))
    );
    let pull = fake.read_pull(PR).await.unwrap();
    assert_eq!(
        (pull.merged, pull.state.as_str(), pull.merge_commit),
        (true, "closed", Some(commit))
    );
}

#[tokio::test]
async fn a_scripted_merge_of_an_unknown_pull_request_is_no_such_pull() {
    let fake = with_pull();
    let other = PrNumber(401);
    fake.script_merge(&other, FakeMerge::NotMergeable);
    assert_eq!(
        fake.merge(
            &merge_token(),
            other.clone(),
            RevId(HEAD.into()),
            title("Title"),
            message("")
        )
        .await,
        Err(FakeTrackerError::NoSuchPull { pr: other })
    );
}

#[tokio::test]
async fn an_unmergeable_pull_request_is_not_mergeable_before_its_head_is_checked() {
    let head = RevId(HEAD.into());
    let moved = RevId(MOVED.into());
    let unmergeable = [
        PullDetail {
            merged: true,
            state: "closed".into(),
            merge_commit: Some(RevId("c".repeat(40))),
            ..pull()
        },
        PullDetail {
            state: "closed".into(),
            ..pull()
        },
        PullDetail {
            mergeable: Some(false),
            ..pull()
        },
    ];
    for seeded in unmergeable {
        for sha in [&head, &moved] {
            let fake = fake();
            fake.add_pull(seeded.clone());
            assert_eq!(
                fake.merge(&merge_token(), PR, sha.clone(), title("Title"), message(""))
                    .await,
                Ok(MergeOutcome::NotMergeable),
                "{seeded:?} at {sha:?}"
            );
            assert_eq!(fake.pull(&PR), Some(seeded.clone()));
        }
    }
    // Mergeability still being worked out does not refuse it.
    let fake = fake();
    fake.add_pull(PullDetail {
        mergeable: None,
        ..pull()
    });
    assert!(matches!(
        fake.merge(&merge_token(), PR, head, title("Title"), message(""))
            .await,
        Ok(MergeOutcome::Merged(_))
    ));
}

#[tokio::test]
async fn every_merge_call_is_recorded_whatever_its_outcome() {
    let fake = with_pull();
    fake.script_merge(&PR, FakeMerge::Lost { landed: true });
    let head = RevId(HEAD.into());
    let moved = RevId(MOVED.into());
    let _ = fake
        .merge(&merge_token(), PR, head.clone(), title("Lost"), message(""))
        .await;
    let _ = fake
        .merge(
            &merge_token(),
            PR,
            moved.clone(),
            title("Moved"),
            message(""),
        )
        .await;
    let _ = fake
        .merge(
            &merge_token(),
            PrNumber(401),
            head.clone(),
            title("Unknown"),
            message(""),
        )
        .await;
    let _ = fake
        .merge(
            &merge_token(),
            PR,
            head.clone(),
            title("Merged"),
            message(""),
        )
        .await;
    let recorded: Vec<_> = fake
        .writes()
        .into_iter()
        .map(|write| match write {
            FakeWrite::Merge {
                pr,
                sha,
                title,
                token,
                ..
            } => {
                assert!(
                    token.expose() == MERGE_TOKEN,
                    "{title}: not the token passed in"
                );
                assert!(
                    !format!("{token:?}").contains(MERGE_TOKEN),
                    "the recorded token's Debug shows its value"
                );
                (pr, sha, title)
            }
            other => panic!("not a merge: {other:?}"),
        })
        .collect();
    assert_eq!(
        recorded,
        [
            (PR, head.clone(), "Lost".to_owned()),
            (PR, moved, "Moved".to_owned()),
            (PrNumber(401), head.clone(), "Unknown".to_owned()),
            (PR, head, "Merged".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_keyed_body_without_the_note_marker_posts() {
    let fake = fake();
    let body = format!("{KEY}\nNo note marker.");
    let posted = fake.post_comment(ISSUE, body.clone()).await.unwrap();
    assert_eq!(posted.body, body);
    assert_eq!(
        fake.writes(),
        [FakeWrite::PostComment { issue: ISSUE, body }]
    );
}

#[tokio::test]
async fn an_answer_is_posted_keyed_by_its_answer_line() {
    let fake = fake();
    let body = refusal(&Messages::builtin(), 8800, &Reason::new("NoPackage"))
        .expect("the default renders")
        .text;
    assert!(
        body.starts_with("<!-- mintswarm: answer 8800 -->\n"),
        "{body}"
    );
    let posted = fake.post_comment(ISSUE, body.clone()).await.unwrap();
    assert_eq!(posted.author, Login(BOT.into()));
    assert_eq!(fake.comments(&ISSUE), [posted]);
    assert_eq!(
        fake.writes(),
        [FakeWrite::PostComment { issue: ISSUE, body }]
    );
}

/// The plane's own logins in the release tests: an App's bot login, and a login without
/// `[bot]`.
const OWN: [&str; 2] = ["widgets-plane[bot]", "plane-operator"];

fn assigned(assignee: &str, actor: &str, app: Option<&str>, id: u64) -> AssignedEvent {
    AssignedEvent {
        assignee: Login(assignee.into()),
        actor: Some(Login(actor.into())),
        assigner: Some(Login(actor.into())),
        app: app.map(str::to_owned),
        created_at: Some("2026-11-26T12:00:00Z".into()),
        id: Some(id),
    }
}

/// A fake with own logins, `alice` assigned by an own login, `erin` through the App of the own
/// `[bot]` login, `bob` by a person and `carol` with no event.
fn assigned_fake(own: &[&str]) -> FakeTracker {
    let fake = FakeTracker::new(Login(BOT.into()))
        .with_own_logins(own.iter().map(|login| Login((*login).into())).collect());
    fake.add_issue(issue(7));
    fake.seed_assignment(&ISSUE, assigned("alice", "plane-operator", None, 1));
    fake.seed_assignment(&ISSUE, assigned("bob", "maintainer", None, 2));
    fake.seed_assignment(
        &ISSUE,
        assigned("erin", "someone-else", Some("widgets-plane"), 3),
    );
    fake.seed_assignee(&ISSUE, Login("carol".into()));
    fake
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| Login((*name).into())).collect()
}

#[tokio::test]
async fn release_removes_the_own_assignments_and_keeps_a_person_s() {
    let fake = assigned_fake(&OWN);
    fake.release(ISSUE).await.unwrap();
    assert_eq!(fake.assignees(&ISSUE), logins(&["bob", "carol"]));
    assert_eq!(
        fake.writes(),
        [FakeWrite::Release {
            issue: ISSUE,
            logins: logins(&["alice", "erin"]),
        }]
    );
}

#[tokio::test]
async fn release_without_own_logins_removes_none() {
    let fake = assigned_fake(&[]);
    fake.release(ISSUE).await.unwrap();
    assert_eq!(
        fake.assignees(&ISSUE),
        logins(&["alice", "bob", "erin", "carol"])
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn release_named_removes_only_the_own_assignments_it_is_given() {
    let fake = assigned_fake(&OWN);
    assert_eq!(
        fake.own_assignees(ISSUE).await.unwrap(),
        logins(&["alice", "erin"])
    );
    // A person assigned bob, carol has no event, and erin is not named.
    fake.release_named(ISSUE, logins(&["ALICE", "bob", "carol", "heidi"]))
        .await
        .unwrap();
    assert_eq!(fake.assignees(&ISSUE), logins(&["bob", "erin", "carol"]));
    let released = [FakeWrite::Release {
        issue: ISSUE,
        logins: logins(&["alice"]),
    }];
    assert_eq!(fake.writes(), released);

    fake.release_named(ISSUE, logins(&["alice", "bob"]))
        .await
        .unwrap();
    assert_eq!(fake.writes(), released, "nobody is left to remove");
}

#[tokio::test]
async fn the_named_release_and_its_read_can_fail() {
    let fake = assigned_fake(&OWN);
    fake.fail_next_call(FakeCall::OwnAssignees);
    fake.fail_next_call(FakeCall::ReleaseNamed);
    assert_eq!(
        fake.own_assignees(ISSUE).await,
        Err(FakeTrackerError::CallFailed(FakeCall::OwnAssignees))
    );
    assert_eq!(
        fake.release_named(ISSUE, logins(&["alice"])).await,
        Err(FakeTrackerError::CallFailed(FakeCall::ReleaseNamed))
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn assign_adds_new_logins_as_the_bot() {
    let fake = assigned_fake(&[BOT]);
    fake.assign(ISSUE, logins(&["Bob", "heidi"]), AssignmentReason::Plan)
        .await
        .unwrap();
    assert_eq!(
        fake.assignees(&ISSUE),
        logins(&["alice", "bob", "erin", "carol", "heidi"])
    );
    assert_eq!(
        fake.writes(),
        [FakeWrite::Assign {
            issue: ISSUE,
            logins: logins(&["heidi"]),
            reason: AssignmentReason::Plan,
        }]
    );
    // The bot made heidi's assignment, so a fake trusting the bot releases it.
    fake.release(ISSUE).await.unwrap();
    assert_eq!(
        fake.assignees(&ISSUE),
        logins(&["alice", "bob", "erin", "carol"])
    );
}

#[tokio::test]
async fn reads_a_seeded_artifact() {
    let fake = fake();
    fake.add_artifact(&ISSUE, 2, artifact("Decision."));
    assert_eq!(
        fake.read_artifact(ISSUE, 2).await,
        Ok(artifact("Decision."))
    );
    assert_eq!(
        fake.read_artifact(ISSUE, 3).await,
        Err(FakeTrackerError::NoSuchArtifact {
            issue: ISSUE,
            number: 3
        })
    );
}

#[tokio::test]
async fn listing_filters_by_state_labels_and_creator_and_records_queries() {
    let tracker = fake();
    tracker.set_now("2026-11-29T10:00:00Z");
    tracker.add_issue(issue(3));
    tracker.add_issue(Issue {
        state: "closed".into(),
        ..issue(5)
    });
    tracker.add_issue(Issue {
        labels: vec!["MintSwarm".into(), "extra".into()],
        author: Login("someone".into()),
        ..issue(4)
    });
    let query = |state, labels: &[&str], creator: Option<&str>| IssueQuery {
        state,
        since: Some("2030-01-01T00:00:00Z".into()),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        creator: creator.map(|login| Login(login.to_owned())),
    };
    let numbers =
        |list: IssueList| -> Vec<u64> { list.issues.iter().map(|issue| issue.number.0).collect() };
    let queries = [
        query(IssueState::Open, &["mintswarm"], None),
        query(IssueState::All, &["mintswarm"], None),
        query(IssueState::All, &["mintswarm", "extra"], None),
        query(IssueState::All, &[], Some("Maintainer")),
    ];
    let mut listed = Vec::new();
    for query in &queries {
        let list = tracker.list_issues(query).await.unwrap();
        assert_eq!(list.date, "2026-11-29T10:00:00Z");
        listed.push(numbers(list));
    }
    // `since` is ignored: the fake's issues carry no update time. Issue 7 is the fake's own.
    assert_eq!(
        listed,
        vec![vec![3, 4, 7], vec![3, 4, 5, 7], vec![4], vec![3, 5, 7]]
    );

    tracker.fail_listings();
    assert_eq!(
        tracker.list_issues(&queries[0]).await,
        Err(FakeTrackerError::ListingFailed)
    );
    let mut recorded = queries.to_vec();
    recorded.push(queries[0].clone());
    assert_eq!(tracker.listings(), recorded);
}

const FILER: &str = "acme-keeper[bot]";

fn child(title: &str) -> SubItem {
    SubItem {
        title: title.into(),
        body: format!("{title} body."),
        labels: vec!["mintswarm".into(), "component:core".into()],
        issue_type: Some(IssueType::Implementation),
    }
}

fn filing() -> FakeTracker {
    let fake = fake().with_filer(Login(FILER.into()));
    fake.add_issue(issue(12));
    fake
}

fn by_filer() -> IssueQuery {
    IssueQuery {
        state: IssueState::All,
        since: None,
        labels: Vec::new(),
        creator: Some(Login(FILER.into())),
    }
}

#[tokio::test]
async fn a_sub_item_is_filed_under_the_next_number_by_the_filer_and_linked() {
    let fake = filing();
    let filed = fake.create_sub_item(ISSUE, child("A")).await.unwrap();
    assert_eq!(filed.number, IssueNumber(13));
    assert_eq!(filed.author, Login(FILER.into()));
    assert_eq!(filed.issue_type, Some(IssueType::Implementation));
    assert_eq!(
        fake.writes(),
        [
            FakeWrite::CreateIssue {
                parent: ISSUE,
                issue: IssueNumber(13),
                title: "A".into(),
                body: "A body.".into(),
                labels: vec!["mintswarm".into(), "component:core".into()],
                issue_type: Some(IssueType::Implementation),
            },
            FakeWrite::LinkSubItem {
                parent: ISSUE,
                child: IssueNumber(13),
            },
        ]
    );
    assert_eq!(
        fake.read_links(ISSUE).await.unwrap(),
        [Link {
            kind: LinkKind::SubItem,
            number: 13
        }]
    );
    assert_eq!(
        fake.read_parent(IssueNumber(13))
            .await
            .unwrap()
            .map(|p| p.number),
        Some(ISSUE)
    );
    let listed = fake.list_issues(&by_filer()).await.unwrap();
    assert_eq!(listed.issues, [filed]);
}

#[tokio::test]
async fn links_already_there_record_no_write_and_another_parent_is_refused() {
    let fake = filing();
    fake.add_issue(issue(20));
    fake.link_sub_item(ISSUE, IssueNumber(20)).await.unwrap();
    fake.link_sub_item(ISSUE, IssueNumber(20)).await.unwrap();
    fake.link_dependency(IssueNumber(20), IssueNumber(12))
        .await
        .unwrap();
    fake.link_dependency(IssueNumber(20), IssueNumber(12))
        .await
        .unwrap();
    assert_eq!(
        fake.writes(),
        [
            FakeWrite::LinkSubItem {
                parent: ISSUE,
                child: IssueNumber(20)
            },
            FakeWrite::LinkBlockedBy {
                issue: IssueNumber(20),
                blocker: IssueNumber(12)
            },
        ]
    );
    assert_eq!(
        fake.link_sub_item(IssueNumber(12), IssueNumber(20)).await,
        Err(FakeTrackerError::OtherParent {
            child: IssueNumber(20)
        })
    );
    let blocked = fake
        .read_dependencies(IssueNumber(20), Direction::BlockedBy)
        .await
        .unwrap();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].number, IssueNumber(12));
    let blocking = fake
        .read_dependencies(IssueNumber(12), Direction::Blocking)
        .await
        .unwrap();
    assert_eq!(blocking[0].number, IssueNumber(20));
}

#[tokio::test]
async fn a_failed_link_after_a_create_leaves_the_issue_unlinked() {
    let fake = filing();
    fake.fail_write(2);
    assert_eq!(
        fake.create_sub_item(ISSUE, child("A")).await,
        Err(FakeTrackerError::WriteFailed(2))
    );
    assert!(fake.read_links(ISSUE).await.unwrap().is_empty());
    assert_eq!(fake.writes().len(), 1);
    // The failure is one write; the next goes through.
    fake.link_sub_item(ISSUE, IssueNumber(13)).await.unwrap();
    assert_eq!(fake.read_links(ISSUE).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_lagging_listing_leaves_a_filed_issue_out_while_reads_see_it() {
    let fake = filing();
    fake.lag_listings(2);
    let filed = fake.create_sub_item(ISSUE, child("A")).await.unwrap();
    for _ in 0..2 {
        assert!(
            fake.list_issues(&by_filer())
                .await
                .unwrap()
                .issues
                .is_empty()
        );
    }
    assert!(fake.read_issue(IssueNumber(13), None).await.is_ok());
    assert_eq!(fake.list_issues(&by_filer()).await.unwrap().issues, [filed]);
}

#[tokio::test]
async fn a_listing_since_leaves_out_issues_updated_before_it() {
    let fake = filing();
    fake.set_now("2026-12-10T11:00:00Z");
    let filed = fake.create_sub_item(ISSUE, child("A")).await.unwrap();
    fake.add_issue(Issue {
        author: Login(FILER.into()),
        ..issue(30)
    });
    fake.set_updated(&IssueNumber(30), "2026-12-01T00:00:00Z");
    let since = |time: &str| IssueQuery {
        since: Some(time.into()),
        ..by_filer()
    };
    let listed = fake
        .list_issues(&since("2026-12-10T10:00:00Z"))
        .await
        .unwrap();
    assert_eq!(listed.issues, std::slice::from_ref(&filed));
    let all = fake.list_issues(&by_filer()).await.unwrap();
    assert_eq!(all.issues.len(), 2);
    let later = fake
        .list_issues(&since("2026-12-10T12:00:00Z"))
        .await
        .unwrap();
    assert!(later.issues.is_empty());
}

#[tokio::test]
async fn issue_reads_and_listings_carry_the_assignees_sorted_once_with_bot_flags() {
    let fake = fake();
    fake.seed_assignee(&ISSUE, Login("zmij".into()));
    fake.seed_assignee(&ISSUE, Login("helper[bot]".into()));
    fake.seed_assignee(&ISSUE, Login("zmij".into()));
    fake.seed_assignee(&ISSUE, Login("alice".into()));
    let expected = vec![
        Assignee {
            login: Login("alice".into()),
            bot: false,
        },
        Assignee {
            login: Login("helper[bot]".into()),
            bot: true,
        },
        Assignee {
            login: Login("zmij".into()),
            bot: false,
        },
    ];
    let read = fake.read_issue(ISSUE, None).await.unwrap();
    assert_eq!(read.issue.assignees, expected);
    let listed = fake
        .list_issues(&IssueQuery {
            state: IssueState::All,
            since: None,
            labels: Vec::new(),
            creator: None,
        })
        .await
        .unwrap();
    assert_eq!(listed.issues.len(), 1);
    assert_eq!(listed.issues[0].assignees, expected);
}

#[tokio::test]
async fn the_field_history_is_served_as_seeded_and_fails_as_injected() {
    let fake = fake();
    assert!(
        fake.read_field_history(ISSUE, &effort())
            .await
            .unwrap()
            .is_empty()
    );
    let changes = vec![
        FieldChange {
            at: "2026-12-01T10:00:00Z".into(),
            kind: FieldChangeKind::Added("S".into()),
        },
        FieldChange {
            at: "2026-12-01T11:00:00Z".into(),
            kind: FieldChangeKind::Removed(Some("S".into())),
        },
        FieldChange {
            at: "2026-12-01T11:00:00Z".into(),
            kind: FieldChangeKind::Added("M".into()),
        },
    ];
    fake.put_field_history(&ISSUE, effort_source(), changes.clone());
    assert_eq!(
        fake.read_field_history(ISSUE, &effort()).await.unwrap(),
        changes
    );
    fake.fail_field_history(&ISSUE, FakeTrackerError::ListingFailed);
    assert!(fake.read_field_history(ISSUE, &effort()).await.is_err());
    assert_eq!(fake.field_history_reads(), 3);
}

#[tokio::test]
async fn files_a_parentless_issue() {
    let fake = filing();
    let filed = TicketFiler::create_item(&fake, child("Submitted"))
        .await
        .unwrap();
    assert_eq!(filed.number, IssueNumber(13));
    assert_eq!(filed.author, Login(FILER.into()));
    assert_eq!(
        fake.writes(),
        [FakeWrite::CreateItem {
            issue: IssueNumber(13),
            title: "Submitted".into(),
            body: "Submitted body.".into(),
            labels: vec!["mintswarm".into(), "component:core".into()],
            issue_type: Some(IssueType::Implementation),
        }]
    );
    assert!(fake.read_links(IssueNumber(13)).await.unwrap().is_empty());
    assert_eq!(fake.read_parent(IssueNumber(13)).await.unwrap(), None);
    let read = fake.read_issue(IssueNumber(13), None).await.unwrap();
    assert_eq!(read.issue.title, "Submitted");
}

#[tokio::test]
async fn refuse_create_refuses_the_next_create_and_files_nothing() {
    let fake = filing();
    fake.refuse_create();
    let error = TicketFiler::create_item(&fake, child("Refused"))
        .await
        .unwrap_err();
    assert_eq!(error, FakeTrackerError::CreateRefused);
    assert!(<FakeTracker as TicketFiler>::refused_outright(&error));
    assert!(fake.writes().is_empty());
    assert_eq!(
        fake.read_issue(IssueNumber(13), None).await.unwrap_err(),
        FakeTrackerError::NoSuchIssue {
            issue: IssueNumber(13)
        }
    );
    let filed = TicketFiler::create_item(&fake, child("Filed"))
        .await
        .unwrap();
    assert_eq!(filed.number, IssueNumber(13));
    assert_eq!(fake.writes().len(), 1);

    fake.refuse_create();
    assert_eq!(
        fake.create_sub_item(IssueNumber(12), child("Child"))
            .await
            .unwrap_err(),
        FakeTrackerError::CreateRefused
    );
    assert_eq!(fake.writes().len(), 1, "a refused child files nothing");
    for other in [
        FakeTrackerError::WriteFailed(1),
        FakeTrackerError::NoSuchIssue { issue: ISSUE },
    ] {
        assert!(!<FakeTracker as TicketFiler>::refused_outright(&other));
    }
}

#[tokio::test]
async fn a_refused_create_counts_no_filing_write() {
    let fake = filing();
    fake.fail_write(1);
    fake.refuse_create();
    assert_eq!(
        TicketFiler::create_item(&fake, child("Refused"))
            .await
            .unwrap_err(),
        FakeTrackerError::CreateRefused
    );
    assert_eq!(
        TicketFiler::create_item(&fake, child("Failed"))
            .await
            .unwrap_err(),
        FakeTrackerError::WriteFailed(1),
        "the refusal counted no filing write, so the next create is the first"
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn adds_labels_keeping_the_others() {
    let fake = fake();
    let labels = TicketFiler::add_labels(
        &fake,
        ISSUE,
        &["MINTSWARM".to_owned(), "component:core".to_owned()],
    )
    .await
    .unwrap();
    assert_eq!(labels, ["mintswarm", "component:core"]);
    let read = fake.read_issue(ISSUE, None).await.unwrap();
    assert_eq!(read.issue.labels, ["mintswarm", "component:core"]);
    assert_eq!(
        fake.writes(),
        [FakeWrite::AddLabels {
            issue: ISSUE,
            labels: vec!["MINTSWARM".into(), "component:core".into()],
        }]
    );
    assert_eq!(
        TicketFiler::add_labels(&fake, IssueNumber(99), &["x".to_owned()])
            .await
            .unwrap_err(),
        FakeTrackerError::NoSuchIssue {
            issue: IssueNumber(99)
        }
    );
    assert_eq!(fake.writes().len(), 1);
}

#[tokio::test]
async fn refuse_link_refuses_the_next_sub_issue_link_and_links_nothing() {
    let fake = filing();
    let filed = TicketFiler::create_item(&fake, child("Filed"))
        .await
        .unwrap();
    fake.refuse_link();
    let error = fake
        .link_sub_item(IssueNumber(12), filed.number.clone())
        .await
        .unwrap_err();
    assert_eq!(error, FakeTrackerError::LinkRefused);
    assert!(<FakeTracker as TicketFiler>::refused_outright(&error));
    assert!(
        fake.read_links(filed.number.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fake.writes().len(), 1, "only the create was written");
    fake.link_sub_item(IssueNumber(12), filed.number.clone())
        .await
        .unwrap();
    assert_eq!(
        fake.read_links(filed.number).await.unwrap(),
        [Link {
            kind: LinkKind::Parent,
            number: 12
        }]
    );
}

#[test]
fn the_filer_login_is_the_filer_else_the_bot() {
    assert_eq!(filing().filer_login(), Login(FILER.into()));
    assert_eq!(fake().filer_login(), Login(BOT.into()));
}

#[test]
fn fails_for_good_holds_for_refusals_and_unsupported_calls_only() {
    for error in [
        FakeTrackerError::CreateRefused,
        FakeTrackerError::LinkRefused,
        FakeTrackerError::Refused,
        FakeTrackerError::Unsupported {
            operation: "fetch_ready",
        },
    ] {
        assert!(
            <FakeTracker as TicketFiler>::fails_for_good(&error),
            "{error:?}"
        );
    }
    for error in [
        FakeTrackerError::WriteFailed(1),
        FakeTrackerError::ListingFailed,
        FakeTrackerError::NoSuchIssue { issue: ISSUE },
    ] {
        assert!(
            !<FakeTracker as TicketFiler>::fails_for_good(&error),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn a_deleted_issue_is_gone_to_a_write() {
    let fake = filing();
    let filed = TicketFiler::create_item(&fake, child("Filed"))
        .await
        .unwrap();
    fake.delete_issue(&filed.number);
    let writes = fake.writes().len();
    let error = fake
        .set_issue_state(
            filed.number.clone(),
            TrackerIssueState::Closed(CloseReason::Duplicate),
        )
        .await
        .unwrap_err();
    assert!(<FakeTracker as TicketFiler>::gone(&error), "{error:?}");
    assert_eq!(fake.writes().len(), writes, "nothing was written");
    let next = TicketFiler::create_item(&fake, child("Next"))
        .await
        .unwrap();
    assert_eq!(
        next.number.0,
        filed.number.0 + 1,
        "no create takes its number"
    );
    for error in [
        FakeTrackerError::CreateRefused,
        FakeTrackerError::WriteFailed(1),
        FakeTrackerError::Unreadable { issue: ISSUE },
    ] {
        assert!(!<FakeTracker as TicketFiler>::gone(&error), "{error:?}");
    }
}

/// The fake served through [`TicketFilers`]: the test keeps the shared fake to read its writes.
struct FakeFilers(Arc<FakeTracker>);

impl TicketFilers for FakeFilers {
    type Filer = FakeTracker;

    fn filer(
        &self,
        _project: &ProjectId,
        _kinds: Kinds,
    ) -> Result<Option<Arc<FakeTracker>>, FakeTrackerError> {
        Ok(Some(Arc::clone(&self.0)))
    }
}

/// Files `item` through `filers`' filer of the project `acme`, and says whether its error, if
/// any, was refused outright.
async fn file_through<F: TicketFilers>(filers: &F, item: SubItem) -> Option<bool> {
    let project = ProjectId("acme".into());
    let filer = filers
        .filer(&project, Kinds::issue_types([]))
        .ok()
        .flatten()
        .expect("the project has a filer");
    match filer.create_item(item).await {
        Ok(_) => None,
        Err(error) => Some(<F::Filer as TicketFiler>::refused_outright(&error)),
    }
}

#[tokio::test]
async fn the_fake_is_served_through_ticket_filers() {
    let fake = Arc::new(filing());
    let filers = FakeFilers(Arc::clone(&fake));
    assert_eq!(file_through(&filers, child("Served")).await, None);
    assert!(matches!(
        fake.writes().as_slice(),
        [FakeWrite::CreateItem { issue, .. }] if *issue == IssueNumber(13)
    ));
    fake.refuse_create();
    assert_eq!(file_through(&filers, child("Refused")).await, Some(true));
    assert_eq!(fake.writes().len(), 1);
}

#[tokio::test]
async fn a_label_add_and_a_type_set_date_the_issues_update() {
    let fake = filing();
    for number in [30, 31] {
        fake.add_issue(Issue {
            author: Login(FILER.into()),
            ..issue(number)
        });
        fake.set_updated(&IssueNumber(number), "2026-12-01T00:00:00Z");
    }
    fake.set_now("2026-12-10T11:00:00Z");
    TicketFiler::add_labels(&fake, IssueNumber(30), &["component:core".to_owned()])
        .await
        .unwrap();
    fake.set_issue_type(IssueNumber(31), IssueType::Plan)
        .await
        .unwrap();
    let listed = fake
        .list_issues(&IssueQuery {
            since: Some("2026-12-10T10:00:00Z".into()),
            ..by_filer()
        })
        .await
        .unwrap();
    let numbers: Vec<IssueNumber> = listed.issues.iter().map(|i| i.number.clone()).collect();
    assert_eq!(numbers, [IssueNumber(30), IssueNumber(31)]);
}

#[tokio::test]
async fn a_label_add_after_a_create_can_be_made_to_fail() {
    let fake = filing();
    fake.fail_write(2);
    let filed = TicketFiler::create_item(&fake, child("Filed"))
        .await
        .unwrap();
    assert_eq!(
        TicketFiler::add_labels(&fake, filed.number.clone(), &["late".to_owned()])
            .await
            .unwrap_err(),
        FakeTrackerError::WriteFailed(2)
    );
    let read = fake.read_issue(filed.number, None).await.unwrap();
    assert!(!read.issue.labels.contains(&"late".to_owned()));
    assert_eq!(fake.writes().len(), 1, "only the create was written");
}

#[tokio::test]
async fn a_review_request_adds_the_logins_once_and_records_every_call() {
    let fake = with_pull();
    fake.set_requested_reviewers(
        &PR,
        RequestedReviewers {
            users: vec![Login("Maintainer".into())],
            teams: vec!["reviewers".into()],
            bots: Vec::new(),
        },
    );
    let logins = vec![Login("maintainer".into()), Login("alice".into())];
    fake.request_reviewers(PR, logins.clone()).await.unwrap();
    fake.request_reviewers(PR, logins.clone()).await.unwrap();
    assert_eq!(
        fake.read_requested_reviewers(PR).await,
        Ok(RequestedReviewers {
            users: vec![Login("Maintainer".into()), Login("alice".into())],
            teams: vec!["reviewers".into()],
            bots: Vec::new(),
        })
    );
    let request = FakeWrite::RequestReview { pr: PR, logins };
    assert_eq!(fake.writes(), [request.clone(), request]);
}

#[tokio::test]
async fn the_review_timeline_is_served_as_seeded_and_a_request_joins_it() {
    let fake = with_pull();
    let dismissed = ReviewTimelineEvent::Dismissed {
        review: 5,
        was: "approved".to_owned(),
        commit: None,
    };
    fake.add_review_timeline(&PR, vec![dismissed.clone()]);
    for call in [FakeCall::ReadReviewTimeline, FakeCall::RequestReviewers] {
        fake.fail_next_call(call);
    }
    assert_eq!(
        fake.read_review_timeline(PR).await,
        Err(FakeTrackerError::CallFailed(FakeCall::ReadReviewTimeline))
    );
    let alice = vec![Login("alice".into())];
    assert_eq!(
        fake.request_reviewers(PR, alice.clone()).await,
        Err(FakeTrackerError::CallFailed(FakeCall::RequestReviewers))
    );
    assert!(fake.writes().is_empty(), "a failed request records nothing");
    assert_eq!(
        fake.read_review_timeline(PR).await,
        Ok(vec![dismissed.clone()])
    );

    // Each failure was used up, and a login already requested makes no second event.
    for _ in 0..2 {
        fake.request_reviewers(PR, alice.clone()).await.unwrap();
    }
    let requested = ReviewTimelineEvent::Requested {
        login: Login("alice".into()),
    };
    assert_eq!(
        fake.read_review_timeline(PR).await,
        Ok(vec![dismissed, requested])
    );
    assert_eq!(fake.review_timeline_reads(), 3);
}

#[tokio::test]
async fn a_review_request_on_an_unseeded_pull_is_no_such_pull() {
    let fake = fake();
    let result = fake
        .request_reviewers(PR, vec![Login("alice".into())])
        .await;
    assert!(
        matches!(result, Err(FakeTrackerError::NoSuchPull { .. })),
        "{result:?}"
    );
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn an_issues_author_set_its_labels_unless_a_test_says_otherwise() {
    let fake = FakeTracker::new(Login(BOT.to_owned()));
    fake.add_issue(issue(7));
    let labels = ["mintswarm".to_owned()];
    let by = |login: &str| {
        Some(SetBy::Known(LabelSetter {
            login: Login(login.to_owned()),
            bot: false,
        }))
    };
    let setters = fake.read_label_setters(ISSUE, &labels).await.unwrap();
    assert_eq!(setters.get("mintswarm").cloned(), by("maintainer"));
    for set_by in [by("mallory"), Some(SetBy::Unknown)] {
        fake.put_label_setter(&ISSUE, "mintswarm", set_by.clone().unwrap());
        let setters = fake.read_label_setters(ISSUE, &labels).await.unwrap();
        assert_eq!(setters.get("mintswarm").cloned(), set_by);
    }
    fake.fail_next_call(FakeCall::ReadLabelSetters);
    fake.read_label_setters(ISSUE, &labels).await.unwrap_err();
    assert_eq!(fake.setter_reads(), vec![ISSUE; 4]);
}
