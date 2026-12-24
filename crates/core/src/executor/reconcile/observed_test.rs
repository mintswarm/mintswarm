//! The pure decision of the reviews that end an `approve_pr` call: [`decide`].

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::{ActionTrust, People};
use mintswarm_domain::approval::{self, ApprovalGroup};
use mintswarm_domain::codeowners;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{Login, RepoRole, Review};

use super::observed::{APPROVE, Against, CHANGE_REQUEST, decide};

/// The candidate's head.
const HEAD: &str = "1111111111111111111111111111111111111111";
/// An older commit.
const OLDER: &str = "2222222222222222222222222222222222222222";
/// The call opened at 2026-12-01T10:00:00Z.
const OPENED: u64 = 1_764_583_200;

/// The CODEOWNERS file: `ann` owns `src/`, `bob` owns `docs/`, a team owns `team/`.
const CODEOWNERS: &str = "/src/ @ann\n/docs/ @bob\n/team/ @org/team\n";

fn opened_at() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(OPENED)
}

/// RFC 3339 for `seconds` after the call opened, which may be negative.
fn at(seconds: i64) -> String {
    let when = OPENED
        .checked_add_signed(seconds)
        .expect("a time after 1970");
    mintswarm_domain::time::format_utc_seconds(when)
}

fn review(id: u64, author: &str, state: &str, seconds: i64, commit: &str) -> Review {
    Review {
        id,
        author: Login(author.to_owned()),
        state: state.to_owned(),
        submitted_at: Some(at(seconds)),
        commit: Some(RevId(commit.to_owned())),
        url: format!("https://example.test/pull/45#pullrequestreview-{id}"),
        author_is_bot: false,
        body: String::new(),
    }
}

fn groups(paths: &[&str]) -> Vec<ApprovalGroup> {
    approval::groups(&codeowners::parse(CODEOWNERS).rules, paths)
}

fn roles(logins: &[(&str, RepoRole)]) -> BTreeMap<Login, RepoRole> {
    logins
        .iter()
        .map(|(login, role)| (Login((*login).to_owned()), *role))
        .collect()
}

fn writers() -> BTreeMap<Login, RepoRole> {
    roles(&[
        ("ann", RepoRole::Write),
        ("bob", RepoRole::Write),
        ("cid", RepoRole::Write),
        ("dan", RepoRole::Read),
    ])
}

fn row(people: People) -> ActionTrust {
    ActionTrust {
        people,
        apps: Vec::new(),
        required_checks: Vec::new(),
    }
}

fn against(pull_head: &str) -> Against<'_> {
    Against {
        pull_head,
        candidate_head: HEAD,
        opened_at: opened_at(),
    }
}

/// The outcome and the id of the recorded review `reviews` decide on `paths`.
fn decided(reviews: &[Review], paths: &[&str], pull_head: &str) -> Option<(&'static str, u64)> {
    decide(
        reviews,
        against(pull_head),
        &groups(paths),
        &writers(),
        &row(People::Codeowners),
    )
    .map(|observed| (observed.outcome, observed.review.id))
}

#[test]
fn an_owners_approval_on_the_head_approves() {
    let reviews = [review(1, "ann", "APPROVED", 5, HEAD)];
    assert_eq!(decided(&reviews, &["src/a.rs"], HEAD), Some((APPROVE, 1)));
}

#[test]
fn two_groups_need_both_and_record_the_latest_approval() {
    let paths = ["src/a.rs", "docs/a.md"];
    let one = [review(1, "ann", "APPROVED", 5, HEAD)];
    assert_eq!(decided(&one, &paths, HEAD), None);
    let both = [
        review(1, "bob", "APPROVED", 9, HEAD),
        review(2, "ann", "APPROVED", 5, HEAD),
    ];
    assert_eq!(decided(&both, &paths, HEAD), Some((APPROVE, 1)));
}

#[test]
fn an_approval_on_an_older_commit_does_not_count() {
    let reviews = [review(1, "ann", "APPROVED", 5, OLDER)];
    assert_eq!(decided(&reviews, &["src/a.rs"], HEAD), None);
}

#[test]
fn a_head_moved_past_the_candidate_approves_nothing() {
    let reviews = [review(1, "ann", "APPROVED", 5, HEAD)];
    assert_eq!(decided(&reviews, &["src/a.rs"], OLDER), None);
}

#[test]
fn a_bots_approval_does_not_count() {
    let flagged = Review {
        author_is_bot: true,
        ..review(1, "ann", "APPROVED", 5, HEAD)
    };
    assert_eq!(decided(&[flagged], &["unowned.txt"], HEAD), None);
    let named = review(2, "helper[bot]", "APPROVED", 5, HEAD);
    assert_eq!(decided(&[named], &["unowned.txt"], HEAD), None);
}

#[test]
fn an_approval_withdrawn_by_its_authors_change_request_does_not_count() {
    let reviews = [
        review(1, "ann", "APPROVED", -20, HEAD),
        review(2, "ann", "CHANGES_REQUESTED", -10, HEAD),
    ];
    assert_eq!(decided(&reviews, &["src/a.rs"], HEAD), None);
}

#[test]
fn pending_and_commented_reviews_end_nothing() {
    let pending = Review {
        submitted_at: None,
        ..review(1, "ann", "PENDING", 5, HEAD)
    };
    let commented = review(2, "ann", "COMMENTED", 5, HEAD);
    assert_eq!(decided(&[pending, commented], &["src/a.rs"], HEAD), None);
}

#[test]
fn a_change_request_counts_from_the_second_the_call_opened() {
    let before = [review(1, "ann", "CHANGES_REQUESTED", -1, HEAD)];
    assert_eq!(decided(&before, &["src/a.rs"], HEAD), None);
    let at_opening = [review(1, "ann", "CHANGES_REQUESTED", 0, HEAD)];
    assert_eq!(
        decided(&at_opening, &["src/a.rs"], HEAD),
        Some((CHANGE_REQUEST, 1))
    );
    let after = [review(1, "ann", "CHANGES_REQUESTED", 30, OLDER)];
    assert_eq!(
        decided(&after, &["src/a.rs"], OLDER),
        Some((CHANGE_REQUEST, 1))
    );
}

#[test]
fn a_change_request_by_someone_who_may_not_answer_ends_nothing() {
    // `cid` has write access but owns no listed path, and `dan` may only read.
    let owned = [review(1, "cid", "CHANGES_REQUESTED", 5, HEAD)];
    assert_eq!(decided(&owned, &["src/a.rs"], HEAD), None);
    let unowned = [review(1, "dan", "CHANGES_REQUESTED", 5, HEAD)];
    assert_eq!(decided(&unowned, &["unowned.txt"], HEAD), None);
    // A team-owned group takes no change request, as it takes no approval.
    let team = [review(1, "cid", "CHANGES_REQUESTED", 5, HEAD)];
    assert_eq!(decided(&team, &["team/a.rs"], HEAD), None);
}

#[test]
fn a_writer_may_request_changes_for_the_unowned_group() {
    let reviews = [review(1, "cid", "CHANGES_REQUESTED", 5, HEAD)];
    assert_eq!(
        decided(&reviews, &["unowned.txt"], HEAD),
        Some((CHANGE_REQUEST, 1))
    );
}

#[test]
fn a_change_request_wins_over_a_complete_cover() {
    let paths = ["src/a.rs", "docs/a.md"];
    let reviews = [
        review(1, "ann", "APPROVED", 5, HEAD),
        review(2, "bob", "CHANGES_REQUESTED", 8, HEAD),
        review(3, "ann", "CHANGES_REQUESTED", 4, OLDER),
    ];
    // `ann`'s deciding review is her approval, so `bob`'s change request is the one recorded.
    assert_eq!(decided(&reviews, &paths, HEAD), Some((CHANGE_REQUEST, 2)));
    let cover = [
        review(1, "ann", "APPROVED", 5, HEAD),
        review(2, "bob", "APPROVED", 6, HEAD),
        review(3, "cid", "CHANGES_REQUESTED", 7, HEAD),
    ];
    let with_unowned = ["src/a.rs", "docs/a.md", "unowned.txt"];
    assert_eq!(
        decided(&cover, &with_unowned, HEAD),
        Some((CHANGE_REQUEST, 3))
    );
}

#[test]
fn the_earliest_counting_change_request_is_recorded() {
    let paths = ["src/a.rs", "docs/a.md"];
    let reviews = [
        review(1, "bob", "CHANGES_REQUESTED", 9, HEAD),
        review(2, "ann", "CHANGES_REQUESTED", 3, HEAD),
    ];
    assert_eq!(decided(&reviews, &paths, HEAD), Some((CHANGE_REQUEST, 2)));
}

#[test]
fn another_approve_pr_row_ends_nothing() {
    let reviews = [review(1, "ann", "APPROVED", 5, HEAD)];
    for people in [People::IssueOwner, People::None] {
        let decided = decide(
            &reviews,
            against(HEAD),
            &groups(&["src/a.rs"]),
            &writers(),
            &row(people),
        );
        assert_eq!(decided, None, "{people:?}");
    }
}
