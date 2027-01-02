//! The fact backfill's trail reads against a scripted local server answering with GitHub's
//! recorded replies, sanitised: an issue's sub-issue and blocked-by link events, a window of pull
//! requests into `master` and `master`'s commits since a time. Their fields, the entries left
//! out, the removal kinds, where the window read stops paging, and a reply without a required
//! field. Every request goes to the responder on the loopback address, with no network.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::trail::{BranchCommit, LinkEvent, LinkEventKind, LinkedIssue};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{GitHubReads, Kinds, PullState, ReadError, RetryPolicy, Token};
use serde_json::Value;
use support::Responder;

const SUB_ISSUES: &str = include_str!("fixtures/reads/sub-issue-timeline.json");
const BLOCKED_BY: &str = include_str!("fixtures/reads/blocked-by-timeline.json");
const REMOVED: &str = include_str!("fixtures/reads/link-removed-timeline.json");
const PULLS: &str = include_str!("fixtures/reads/pulls-window.json");
const COMMITS: &str = include_str!("fixtures/reads/branch-commits.json");

const PULLS_PATH: &str =
    "/repos/acme/widgets/pulls?state=all&base=master&sort=updated&direction=desc";

fn reads(responder: &Responder) -> GitHubReads {
    GitHubReads::new(
        &responder.base,
        "acme",
        "widgets",
        Kinds::issue_types([]),
        Vec::new(),
        Login("bot[bot]".into()),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    })
}

fn token() -> Token {
    Token::new("ghs_tr41lT0kenV4lue".to_owned(), 0)
}

async fn link_events(responder: &Responder, issue: u64) -> Result<Vec<LinkEvent>, ReadError> {
    reads(responder)
        .read_link_events(&token(), IssueNumber(issue))
        .await
}

/// Every request went to the responder on the loopback address: the only place the reads talk
/// to.
fn all_local(responder: &Responder, count: usize) {
    assert!(responder.base.starts_with("http://127.0.0.1:"));
    assert_eq!(responder.requests().len(), count);
}

fn event(kind: LinkEventKind, number: u64, at: &str, actor: &str) -> LinkEvent {
    LinkEvent {
        kind,
        other: LinkedIssue {
            repository: "acme/widgets".to_owned(),
            number: IssueNumber(number),
        },
        at: at.to_owned(),
        actor: Some(Login(actor.to_owned())),
    }
}

/// `recording` with `change` applied to its entries.
fn changed(recording: &str, change: impl FnOnce(&mut Value)) -> String {
    let mut entries: Value = serde_json::from_str(recording).unwrap();
    change(&mut entries);
    entries.to_string()
}

#[tokio::test]
async fn a_parents_timeline_gives_its_sub_issue_events_and_drops_the_rest() {
    let responder = Responder::start().await;
    responder.reply(200, SUB_ISSUES);
    let events = link_events(&responder, 412).await.unwrap();
    assert_eq!(
        events,
        [
            event(
                LinkEventKind::SubIssueAdded,
                530,
                "2026-11-26T02:25:47Z",
                "widgets-bee[bot]"
            ),
            event(
                LinkEventKind::SubIssueAdded,
                531,
                "2026-11-26T02:25:56Z",
                "widgets-bee[bot]"
            ),
            event(
                LinkEventKind::SubIssueAdded,
                532,
                "2026-11-26T02:26:05Z",
                "widgets-bee[bot]"
            ),
        ]
    );
    assert_eq!(
        responder.requests()[0].path,
        "/repos/acme/widgets/issues/412/timeline?per_page=100&page=1"
    );
    all_local(&responder, 1);
}

#[tokio::test]
async fn a_blocked_issues_timeline_gives_its_blockers_added_and_removed() {
    let responder = Responder::start().await;
    responder.reply(200, BLOCKED_BY);
    let events = link_events(&responder, 1148).await.unwrap();
    assert_eq!(
        events,
        [
            event(
                LinkEventKind::BlockedByAdded,
                540,
                "2026-12-03T01:36:50Z",
                "alice"
            ),
            event(
                LinkEventKind::BlockedByAdded,
                541,
                "2026-12-03T01:36:52Z",
                "alice"
            ),
            event(
                LinkEventKind::BlockedByAdded,
                545,
                "2026-12-03T01:36:53Z",
                "alice"
            ),
            event(
                LinkEventKind::BlockedByRemoved,
                541,
                "2026-12-03T01:54:30Z",
                "alice"
            ),
        ]
    );
    all_local(&responder, 1);
}

#[tokio::test]
async fn a_sub_issue_removal_maps_to_its_kind_and_the_blocker_side_is_left_out() {
    let responder = Responder::start().await;
    responder.reply(200, REMOVED);
    let events = link_events(&responder, 1399).await.unwrap();
    assert_eq!(
        events,
        [
            event(
                LinkEventKind::SubIssueAdded,
                1475,
                "2026-12-08T00:36:54Z",
                "widgets-bee[bot]"
            ),
            event(
                LinkEventKind::SubIssueRemoved,
                1475,
                "2026-12-08T00:37:41Z",
                "alice"
            ),
            event(
                LinkEventKind::SubIssueRemoved,
                1476,
                "2026-12-08T00:37:44Z",
                "alice"
            ),
        ]
    );
    all_local(&responder, 1);
}

#[tokio::test]
async fn an_event_without_its_actor_is_read_with_none() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(SUB_ISSUES, |entries| entries[1]["actor"] = Value::Null),
    );
    let events = link_events(&responder, 412).await.unwrap();
    assert_eq!(events[0].actor, None);
    assert_eq!(events[1].actor, Some(Login("widgets-bee[bot]".to_owned())));
}

#[tokio::test]
async fn a_link_event_without_its_time_or_its_issue_is_unexpected() {
    for change in [
        (|entries: &mut Value| {
            entries[1].as_object_mut().unwrap().remove("created_at");
        }) as fn(&mut Value),
        |entries| {
            entries[1].as_object_mut().unwrap().remove("sub_issue");
        },
        |entries| {
            entries[1]["sub_issue"]
                .as_object_mut()
                .unwrap()
                .remove("number");
        },
        |entries| {
            entries[1]["sub_issue"]
                .as_object_mut()
                .unwrap()
                .remove("repository");
        },
    ] {
        let responder = Responder::start().await;
        responder.reply(200, changed(SUB_ISSUES, change));
        assert!(matches!(
            link_events(&responder, 412).await,
            Err(ReadError::Unexpected { .. })
        ));
    }
}

/// The link header of a page with a next page.
fn next(responder: &Responder) -> String {
    format!(
        "<{}{PULLS_PATH}&per_page=100&page=2>; rel=\"next\"",
        responder.base
    )
}

#[tokio::test]
async fn the_window_keeps_the_pulls_updated_since_and_stops_at_the_page_that_crossed_it() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("Link", &next(&responder))], PULLS);
    let pulls = reads(&responder)
        .list_pulls_since(
            &token(),
            &BranchName("master".to_owned()),
            "2027-01-02T00:00:00Z",
        )
        .await
        .unwrap();
    let numbers: Vec<u64> = pulls.iter().map(|pull| pull.number.0).collect();
    assert_eq!(numbers, [2754, 2722, 2753, 2707, 2720]);
    let first = &pulls[0];
    assert_eq!(first.number, PrNumber(2754));
    assert_eq!(first.head.0, "mintswarm/2724-memory-rules");
    assert_eq!(first.head_sha, "2a094f38262e68cd77f7337a54a2ffd9f242ac3f");
    assert_eq!(first.state, PullState::Closed);
    assert!(!first.draft);
    assert_eq!(first.merged_at.as_deref(), Some("2027-01-02T16:53:51Z"));
    assert_eq!(first.closed_at.as_deref(), Some("2027-01-02T16:53:51Z"));
    assert_eq!(first.updated_at, "2027-01-02T16:53:53Z");
    let open = &pulls[1];
    assert_eq!(
        (open.state, open.draft, open.merged_at.as_deref()),
        (PullState::Open, true, None)
    );
    assert_eq!(
        responder.requests()[0].path,
        format!("{PULLS_PATH}&per_page=100&page=1")
    );
    // The page held an entry updated before the time: page 2 is never asked for.
    all_local(&responder, 1);
}

#[tokio::test]
async fn a_window_the_first_page_does_not_cross_reads_the_next() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("Link", &next(&responder))], PULLS);
    responder.reply(200, "[]");
    let pulls = reads(&responder)
        .list_pulls_since(
            &token(),
            &BranchName("master".to_owned()),
            "2026-12-01T00:00:00Z",
        )
        .await
        .unwrap();
    assert_eq!(pulls.len(), 6);
    assert_eq!(
        responder.requests()[1].path,
        format!("{PULLS_PATH}&per_page=100&page=2")
    );
    all_local(&responder, 2);
}

#[tokio::test]
async fn a_pull_without_its_update_time_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        changed(PULLS, |entries| {
            entries[0].as_object_mut().unwrap().remove("updated_at");
        }),
    );
    let read = reads(&responder)
        .list_pulls_since(
            &token(),
            &BranchName("master".to_owned()),
            "2027-01-02T00:00:00Z",
        )
        .await;
    assert!(matches!(read, Err(ReadError::Unexpected { .. })));
}

#[tokio::test]
async fn the_branch_commits_carry_their_id_whole_message_and_commit_time() {
    let responder = Responder::start().await;
    responder.reply(200, COMMITS);
    let commits = reads(&responder)
        .list_branch_commits(
            &token(),
            &BranchName("master".to_owned()),
            "2026-12-31T00:00:00Z",
        )
        .await
        .unwrap();
    let recorded: Value = serde_json::from_str(COMMITS).unwrap();
    let expected: Vec<BranchCommit> = recorded
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| BranchCommit {
            sha: entry["sha"].as_str().unwrap().to_owned(),
            message: entry["commit"]["message"].as_str().unwrap().to_owned(),
            committed_at: entry["commit"]["committer"]["date"]
                .as_str()
                .unwrap()
                .to_owned(),
        })
        .collect();
    assert_eq!(commits, expected);
    assert_eq!(commits.len(), 4);
    assert_eq!(commits[0].sha, "e43e381d99a47856ad891fa360725f2028c6501f");
    assert_eq!(commits[0].committed_at, "2027-01-02T16:53:50Z");
    assert!(commits[0].message.contains("\n\nCo-authored-by: "));
    assert_eq!(
        responder.requests()[0].path,
        "/repos/acme/widgets/commits?sha=master&since=2026-12-31T00%3A00%3A00Z&per_page=100&page=1"
    );
    all_local(&responder, 1);
}

#[tokio::test]
async fn a_commit_without_its_message_or_commit_time_is_unexpected() {
    for change in [
        (|entries: &mut Value| {
            entries[0]["commit"]
                .as_object_mut()
                .unwrap()
                .remove("message");
        }) as fn(&mut Value),
        |entries| {
            entries[0]["commit"]["committer"]
                .as_object_mut()
                .unwrap()
                .remove("date");
        },
    ] {
        let responder = Responder::start().await;
        responder.reply(200, changed(COMMITS, change));
        let read = reads(&responder)
            .list_branch_commits(
                &token(),
                &BranchName("master".to_owned()),
                "2026-12-31T00:00:00Z",
            )
            .await;
        assert!(matches!(read, Err(ReadError::Unexpected { .. })));
    }
}
