//! The keeper's repeated review request against the fake tracker: an evaluation of a pipeline
//! pull request asks a person whose approval was dismissed to review again, once for each
//! dismissal, and says why in one comment. The fake keeps the requested reviewers and the
//! timeline as GitHub does, so a second evaluation shows whether a request is repeated. Cases
//! check writes, entries and reason classes, never wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{
    AWAITING_MERGE, Action, ActionTable, ActionTrust, People, StateOption, StateSettings,
    StatusMode, Trust,
};
use mintswarm_core::keeper::checks::Reason;
use mintswarm_core::keeper::evaluate::{Evaluation, evaluate};
use mintswarm_core::keeper::landing_success::OnWait;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::tracker::{FakeCall, FakeTracker, FakeWrite};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    ChangedFile, Issue, Login, PullDetail, RepoRole, RequestedReviewers, Review,
    ReviewTimelineEvent, Reviews,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_rules::render::decision::{Marker, read};
use serde_json::{Value, json};

const REPO: &str = "acme/widgets";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const ADA: &str = "ada";
const BOB: &str = "bob";
const PR: PrNumber = PrNumber(700);
const ISSUE: IssueNumber = IssueNumber(569);

fn sha(c: char) -> RevId {
    RevId(std::iter::repeat_n(c, 40).collect())
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn master() -> BranchName {
    BranchName("master".to_owned())
}

fn state_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

/// The review `id` by `author` of commit `b…`, submitted in the order of the ids.
fn review(id: u64, author: &str, state: &str) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: Some(format!("2026-12-01T10:{id:02}:00Z")),
        commit: Some(sha('b')),
        url: format!("https://github.com/{REPO}/pull/700#pullrequestreview-{id}"),
        author_is_bot: author.ends_with("[bot]"),
        body: String::new(),
    }
}

/// The dismissal of review `id`, in state `was` before, by the push of the head.
fn dismissed(id: u64, was: &str) -> ReviewTimelineEvent {
    ReviewTimelineEvent::Dismissed {
        review: id,
        was: was.to_owned(),
        commit: Some(sha('a')),
    }
}

fn requested(name: &str) -> ReviewTimelineEvent {
    ReviewTimelineEvent::Requested { login: login(name) }
}

fn reviewed(name: &str, state: &str) -> ReviewTimelineEvent {
    ReviewTimelineEvent::Reviewed {
        login: login(name),
        state: state.to_owned(),
    }
}

/// An open pipeline pull request with its head at `a…`.
fn pull() -> PullDetail {
    PullDetail {
        number: PR,
        url: format!("https://github.com/{REPO}/pull/700"),
        title: "feat(core): a change".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: master(),
        branch: BranchName("mintswarm/569-a-change".to_owned()),
        head: sha('a'),
        head_repo: Some(REPO.to_owned()),
        labels: vec!["mintswarm".to_owned()],
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: Some(login(BEE)),
        body: String::new(),
        created_at: "2026-12-01T09:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    }
}

fn issue(number: IssueNumber) -> Issue {
    Issue {
        number,
        title: "A change".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: None,
        type_name: None,
        author: login(ADA),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/569"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// A fake with `pull`, `reviews` and `timeline`, the linked issue awaiting its merge, and ada as
/// the one code owner.
fn fake(pull: PullDetail, reviews: Vec<Review>, timeline: Vec<ReviewTimelineEvent>) -> FakeTracker {
    let fake = FakeTracker::new(login(KEEPER)).with_own_logins(vec![login(KEEPER)]);
    fake.add_issue(issue(IssueNumber(PR.0)));
    fake.add_issue(issue(ISSUE));
    fake.put_field(&ISSUE, state_source(), AWAITING_MERGE);
    for person in [ADA, BOB] {
        fake.set_role(login(person), RepoRole::Admin);
    }
    let base = sha('f');
    fake.put_file(&base, ".github/CODEOWNERS", &format!("* @{ADA}\n"));
    fake.set_branch_head(&master(), base);
    fake.set_changed_files(
        &PR,
        vec![ChangedFile {
            path: "file.rs".to_owned(),
            previous_path: None,
            status: "modified".to_owned(),
        }],
    );
    fake.add_pull(pull);
    fake.set_reviews(&PR, reviews);
    fake.add_review_timeline(&PR, timeline);
    fake
}

/// A fake whose person ada approved in review 1, which a push dismissed.
fn dismissed_approval(pull: PullDetail) -> FakeTracker {
    fake(
        pull,
        vec![review(1, ADA, "DISMISSED")],
        vec![requested(ADA), dismissed(1, "approved")],
    )
}

fn settings() -> Settings {
    Settings {
        repository: REPO.to_owned(),
        bot: login(KEEPER),
        peer_logins: Vec::new(),
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            // The fake takes the linked issue's author, ada, as the one who set its label.
            authors: vec![login(ADA)],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: state_source(),
            status: StatusMode::Off,
            options: vec![StateOption {
                name: AWAITING_MERGE.to_owned(),
                status: None,
            }],
        },
        actions: ActionTable::default().with(
            Action::ApprovePr,
            ActionTrust {
                people: People::Codeowners,
                apps: Vec::new(),
                required_checks: Vec::new(),
            },
        ),
        commands_since: None,
        sources: Default::default(),
    }
}

async fn run(fake: &FakeTracker) -> Evaluation {
    evaluate(
        fake,
        &settings(),
        PR,
        &master(),
        &["gates".to_owned()],
        &[login(BEE)],
        None,
        Duration::ZERO,
        OnWait(&|_| {}),
    )
    .await
}

/// The logins of each review request, in order.
fn requests(fake: &FakeTracker) -> Vec<String> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::RequestReview { logins, .. } => Some(
                logins
                    .into_iter()
                    .map(|login| login.0)
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            _ => None,
        })
        .collect()
}

/// The bodies posted on the pull request.
fn posted(fake: &FakeTracker) -> Vec<String> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { issue, body } if issue.0 == PR.0 => Some(body),
            _ => None,
        })
        .collect()
}

/// The dismissed reviews the review-again comments name, in order.
fn explained(fake: &FakeTracker) -> Vec<u64> {
    posted(fake)
        .iter()
        .filter_map(|body| match read(body) {
            Some(Marker::ReviewAgain(id)) => Some(id),
            _ => None,
        })
        .collect()
}

/// The merge refusals at the head.
fn refusals(fake: &FakeTracker) -> Vec<String> {
    posted(fake)
        .into_iter()
        .filter(|body| read(body) == Some(Marker::MergeRefused(sha('a'))))
        .collect()
}

/// The login, review and outcome of each `review_again` entry.
fn entries(evaluation: &Evaluation) -> Vec<Value> {
    evaluation
        .line
        .get("review_again")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|entry| json!([entry["login"], entry["review"], entry["outcome"]]))
        .collect()
}

/// That the merge checks ran, and that nothing asks for another attempt.
fn assert_judged(evaluation: &Evaluation) {
    assert_eq!(evaluation.line["outcome"], "not_ready", "{evaluation:?}");
    assert!(!evaluation.retry, "{evaluation:?}");
}

/// That an evaluation of `fake` asks nobody and says nothing of it.
async fn assert_asks_nobody(fake: &FakeTracker) {
    let evaluation = run(fake).await;
    assert!(!evaluation.retry, "{evaluation:?}");
    assert!(requests(fake).is_empty(), "{:?}", fake.writes());
    assert!(explained(fake).is_empty(), "{:?}", fake.writes());
    assert_eq!(evaluation.line.get("review_again"), None, "{evaluation:?}");
}

#[tokio::test]
async fn a_dismissed_approval_is_asked_again_once_with_one_comment() {
    let fake = dismissed_approval(pull());
    let evaluation = run(&fake).await;
    assert_judged(&evaluation);
    assert_eq!(entries(&evaluation), [json!([ADA, 1, "requested"])]);
    assert_eq!(requests(&fake), [ADA]);
    assert_eq!(explained(&fake), [1]);
    let now = fake.read_requested_reviewers(PR).await.unwrap();
    assert_eq!(now.users, [login(ADA)]);

    let again = run(&fake).await;
    assert_judged(&again);
    assert_eq!(again.line.get("review_again"), None, "{again:?}");
    assert_eq!(requests(&fake).len(), 1);
    assert_eq!(explained(&fake).len(), 1);
}

#[tokio::test]
async fn a_new_approval_dismissed_again_is_asked_again_once_more() {
    let fake = dismissed_approval(pull());
    run(&fake).await;
    // Ada approves, which ends the request, and another push dismisses it.
    fake.set_requested_reviewers(&PR, RequestedReviewers::default());
    fake.set_reviews(
        &PR,
        vec![review(1, ADA, "DISMISSED"), review(2, ADA, "DISMISSED")],
    );
    fake.add_review_timeline(&PR, vec![dismissed(2, "approved")]);
    for _ in 0..2 {
        run(&fake).await;
    }
    assert_eq!(requests(&fake), [ADA, ADA]);
    assert_eq!(explained(&fake), [1, 2]);
}

#[tokio::test]
async fn an_approval_dismissed_by_hand_is_asked_again() {
    let by_hand = ReviewTimelineEvent::Dismissed {
        review: 1,
        was: "approved".to_owned(),
        commit: None,
    };
    let fake = fake(pull(), vec![review(1, ADA, "DISMISSED")], vec![by_hand]);
    let evaluation = run(&fake).await;
    assert_eq!(entries(&evaluation), [json!([ADA, 1, "requested"])]);
    assert_eq!(requests(&fake), [ADA]);
    assert_eq!(explained(&fake), [1]);
}

#[tokio::test]
async fn a_pipeline_branch_that_names_no_issue_is_covered() {
    let unlinked = PullDetail {
        branch: BranchName("mintswarm/no-issue".to_owned()),
        ..pull()
    };
    let fake = dismissed_approval(unlinked);
    let evaluation = run(&fake).await;
    assert_eq!(evaluation.line["outcome"], "skipped", "{evaluation:?}");
    assert!(!evaluation.retry);
    assert_eq!(entries(&evaluation), [json!([ADA, 1, "requested"])]);
    run(&fake).await;
    assert_eq!(requests(&fake), [ADA]);
    assert_eq!(explained(&fake), [1]);
}

#[tokio::test]
async fn a_refused_person_does_not_stop_the_other() {
    let fake = fake(
        pull(),
        vec![review(1, ADA, "DISMISSED"), review(2, BOB, "DISMISSED")],
        vec![dismissed(1, "approved"), dismissed(2, "approved")],
    );
    fake.fail_next_call(FakeCall::RequestReviewers);
    let evaluation = run(&fake).await;
    assert_judged(&evaluation);
    assert_eq!(
        entries(&evaluation),
        [json!([ADA, 1, "failed"]), json!([BOB, 2, "requested"])]
    );
    assert_eq!(requests(&fake), [BOB]);
    assert_eq!(explained(&fake), [2]);
}

#[tokio::test]
async fn an_older_standing_approval_gives_one_request_and_one_refusal() {
    let fake = fake(
        pull(),
        vec![review(1, ADA, "APPROVED"), review(2, ADA, "DISMISSED")],
        vec![requested(ADA), dismissed(2, "approved")],
    );
    for _ in 0..2 {
        assert_judged(&run(&fake).await);
    }
    assert_eq!(requests(&fake), [ADA]);
    assert_eq!(explained(&fake), [2]);
    let refusals = refusals(&fake);
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(
        refusals[0].contains(Reason::ReviewRerequested.summary()),
        "{refusals:?}"
    );
}

#[tokio::test]
async fn a_failed_comment_is_reported_and_not_posted_later() {
    let fake = dismissed_approval(pull());
    fake.fail_next_call(FakeCall::PostComment);
    let evaluation = run(&fake).await;
    assert_judged(&evaluation);
    assert_eq!(entries(&evaluation), [json!([ADA, 1, "comment_failed"])]);

    let again = run(&fake).await;
    assert_eq!(again.line.get("review_again"), None, "{again:?}");
    assert_eq!(requests(&fake), [ADA]);
    assert!(explained(&fake).is_empty());
}

#[tokio::test]
async fn a_failed_request_is_made_at_the_next_evaluation() {
    let fake = dismissed_approval(pull());
    fake.fail_next_call(FakeCall::RequestReviewers);
    let evaluation = run(&fake).await;
    assert_judged(&evaluation);
    assert_eq!(entries(&evaluation), [json!([ADA, 1, "failed"])]);
    assert!(requests(&fake).is_empty());
    assert!(explained(&fake).is_empty());

    let again = run(&fake).await;
    assert_judged(&again);
    assert_eq!(entries(&again), [json!([ADA, 1, "requested"])]);
    assert_eq!(requests(&fake), [ADA]);
    assert_eq!(explained(&fake), [1]);
}

#[tokio::test]
async fn no_dismissed_review_asks_nobody_and_reads_no_timeline() {
    for reviews in [
        vec![],
        vec![review(1, ADA, "COMMENTED")],
        vec![review(1, ADA, "CHANGES_REQUESTED")],
        // A later approval decides, not the dismissed one before it.
        vec![review(1, ADA, "DISMISSED"), review(2, ADA, "APPROVED")],
    ] {
        let fake = fake(pull(), reviews, vec![dismissed(1, "approved")]);
        assert_asks_nobody(&fake).await;
        assert_eq!(fake.review_timeline_reads(), 0);
    }
}

#[tokio::test]
async fn a_dismissed_change_request_asks_nobody() {
    let fake = fake(
        pull(),
        vec![review(1, ADA, "DISMISSED")],
        vec![dismissed(1, "changes_requested")],
    );
    assert_asks_nobody(&fake).await;
}

#[tokio::test]
async fn a_request_the_person_removed_is_not_made_again() {
    let fake = fake(
        pull(),
        vec![review(1, ADA, "DISMISSED")],
        vec![dismissed(1, "approved"), requested("Ada")],
    );
    assert_asks_nobody(&fake).await;
}

#[tokio::test]
async fn a_newer_review_the_reviews_read_missed_answers_the_dismissal() {
    for state in ["approved", "changes_requested"] {
        let fake = fake(
            pull(),
            vec![review(1, ADA, "DISMISSED")],
            vec![dismissed(1, "approved"), reviewed("Ada", state)],
        );
        assert_asks_nobody(&fake).await;
        assert_eq!(fake.review_timeline_reads(), 1, "{state}");
    }
}

#[tokio::test]
async fn a_review_that_does_not_answer_the_dismissal_leaves_it_to_be_asked() {
    for timeline in [
        // Ada's reviews before the dismissal, as GitHub lists them.
        vec![
            reviewed(ADA, "approved"),
            reviewed(ADA, "dismissed"),
            dismissed(1, "approved"),
        ],
        vec![dismissed(1, "approved"), reviewed(ADA, "commented")],
        vec![dismissed(1, "approved"), reviewed(BOB, "approved")],
    ] {
        let fake = fake(pull(), vec![review(1, ADA, "DISMISSED")], timeline);
        run(&fake).await;
        assert_eq!(requests(&fake), [ADA]);
        assert_eq!(explained(&fake), [1]);
    }
}

#[tokio::test]
async fn a_person_without_write_access_is_not_asked() {
    for branch in ["mintswarm/569-a-change", "mintswarm/no-issue"] {
        for role in [RepoRole::Triage, RepoRole::Read, RepoRole::NoAccess] {
            let fake = dismissed_approval(PullDetail {
                branch: BranchName(branch.to_owned()),
                ..pull()
            });
            fake.set_role(login(ADA), role);
            assert_asks_nobody(&fake).await;
            assert_eq!(fake.review_timeline_reads(), 0, "{branch} {role:?}");
        }
    }
}

#[tokio::test]
async fn a_person_without_write_access_does_not_stop_the_other() {
    for branch in ["mintswarm/569-a-change", "mintswarm/no-issue"] {
        let fake = fake(
            PullDetail {
                branch: BranchName(branch.to_owned()),
                ..pull()
            },
            vec![review(1, ADA, "DISMISSED"), review(2, BOB, "DISMISSED")],
            vec![dismissed(1, "approved"), dismissed(2, "approved")],
        );
        fake.set_role(login(ADA), RepoRole::Read);
        let evaluation = run(&fake).await;
        assert_eq!(entries(&evaluation), [json!([BOB, 2, "requested"])]);
        assert_eq!(requests(&fake), [BOB], "{branch}");
        assert_eq!(explained(&fake), [2], "{branch}");
        // Each role is read once: the linked path asks from the roles the merge checks read.
        assert_eq!(fake.permission_reads(), 2, "{branch}");
    }
}

#[tokio::test]
async fn a_failed_role_read_of_an_unlinked_pull_request_asks_nobody() {
    let fake = dismissed_approval(PullDetail {
        branch: BranchName("mintswarm/no-issue".to_owned()),
        ..pull()
    });
    fake.fail_permission(login(ADA));
    let evaluation = run(&fake).await;
    assert!(!evaluation.retry, "{evaluation:?}");
    assert_eq!(entries(&evaluation), [json!([null, null, "failed"])]);
    assert!(requests(&fake).is_empty());
    assert!(explained(&fake).is_empty());
}

#[tokio::test]
async fn a_request_pending_from_before_the_dismissal_is_enough() {
    let fake = dismissed_approval(pull());
    fake.set_requested_reviewers(
        &PR,
        RequestedReviewers {
            users: vec![login("Ada")],
            ..RequestedReviewers::default()
        },
    );
    assert_asks_nobody(&fake).await;
}

#[tokio::test]
async fn a_bots_dismissed_approval_asks_nobody() {
    let fake = fake(
        pull(),
        vec![review(1, "reviewer[bot]", "DISMISSED")],
        vec![dismissed(1, "approved")],
    );
    assert_asks_nobody(&fake).await;
}

#[tokio::test]
async fn a_pull_request_the_rule_does_not_cover_asks_nobody() {
    let unlinked = BranchName("mintswarm/no-issue".to_owned());
    for uncovered in [
        PullDetail {
            draft: true,
            ..pull()
        },
        PullDetail {
            state: "closed".to_owned(),
            ..pull()
        },
        PullDetail {
            draft: true,
            branch: unlinked.clone(),
            ..pull()
        },
        PullDetail {
            state: "closed".to_owned(),
            branch: unlinked,
            ..pull()
        },
        PullDetail {
            author: Some(login(BOB)),
            ..pull()
        },
        PullDetail {
            branch: BranchName("feature/a-change".to_owned()),
            ..pull()
        },
    ] {
        let fake = dismissed_approval(uncovered);
        assert_asks_nobody(&fake).await;
        assert_eq!(fake.review_timeline_reads(), 0);
    }
}

#[tokio::test]
async fn a_dismissal_the_timeline_does_not_show_yet_asks_nobody() {
    let fake = fake(
        pull(),
        vec![review(1, ADA, "DISMISSED")],
        vec![requested(ADA)],
    );
    assert_asks_nobody(&fake).await;
    assert_eq!(fake.review_timeline_reads(), 1);
}

#[tokio::test]
async fn a_failed_timeline_read_leaves_the_merge_checks_running() {
    let fake = dismissed_approval(pull());
    fake.fail_next_call(FakeCall::ReadReviewTimeline);
    let evaluation = run(&fake).await;
    assert_judged(&evaluation);
    assert_eq!(entries(&evaluation), [json!([null, null, "failed"])]);
    assert!(requests(&fake).is_empty());
    assert!(explained(&fake).is_empty());
}
