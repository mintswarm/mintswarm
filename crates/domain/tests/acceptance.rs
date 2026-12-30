//! The ownership rule over a branch's commits under both policies, and the state of each review
//! at its pull request's merge.

#![cfg(test)]

use mintswarm_domain::auth::{
    AcceptancePolicy, AcceptedBranch, Advance, BranchCommit, MergeReviewState, MergedChange,
    OwnershipChanges, ReviewAtMerge, TimedReviewEvent, advance, reviews_at_merge,
    touches_codeowners,
};
use mintswarm_domain::hosting::CODEOWNERS_PATHS;
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::Login;

const GITHUB: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};

fn reviewed(bypass_by_owner: bool) -> AcceptancePolicy {
    AcceptancePolicy {
        changes: OwnershipChanges::Reviewed,
        bypass_by_owner,
    }
}

fn rev(name: &str) -> RevId {
    RevId(name.to_owned())
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// A commit with no merged change, owned by `ada`.
fn commit(name: &str, codeowners_change: bool) -> BranchCommit {
    BranchCommit {
        commit: rev(name),
        codeowners_change,
        change: None,
        owners: vec![login("ada")],
    }
}

/// A CODEOWNERS change merged from a pull request `author` opened and `merged_by` merged, with
/// `reviews` at its merge, owned by `ada` before it.
fn merged(name: &str, author: &str, merged_by: &str, reviews: Vec<ReviewAtMerge>) -> BranchCommit {
    BranchCommit {
        change: Some(MergedChange {
            pull: PrNumber(412),
            author: Some(login(author)),
            merged_by: Some(login(merged_by)),
            reviews,
        }),
        ..commit(name, true)
    }
}

fn review(reviewer: &str, state: MergeReviewState) -> ReviewAtMerge {
    ReviewAtMerge {
        review: 1,
        reviewer: login(reviewer),
        state,
    }
}

fn approval(reviewer: &str) -> ReviewAtMerge {
    review(reviewer, MergeReviewState::Approved)
}

fn accepted(commit: &str) -> Advance {
    Advance {
        commit: rev(commit),
        drift: None,
    }
}

fn drifted(commit: &str, drift: &str) -> Advance {
    Advance {
        commit: rev(commit),
        drift: Some(rev(drift)),
    }
}

fn on_default(policy: AcceptancePolicy, commits: &[BranchCommit]) -> Advance {
    advance(&rev("base"), AcceptedBranch::Default, policy, commits)
}

#[test]
fn github_accepts_the_head_without_drift() {
    let commits = [
        commit("c1", true),
        merged("c2", "bob", "bob", Vec::new()),
        commit("c3", false),
    ];
    for branch in [AcceptedBranch::Default, AcceptedBranch::Settings] {
        assert_eq!(
            advance(&rev("base"), branch, GITHUB, &commits),
            accepted("c3")
        );
        assert_eq!(advance(&rev("base"), branch, GITHUB, &[]), accepted("base"));
    }
}

#[test]
fn an_empty_list_keeps_the_accepted_commit_under_both_policies() {
    for policy in [GITHUB, reviewed(false), reviewed(true)] {
        assert_eq!(on_default(policy, &[]), accepted("base"));
    }
}

#[test]
fn touches_codeowners_matches_each_codeowners_path() {
    for path in CODEOWNERS_PATHS {
        assert!(touches_codeowners(["src/lib.rs", path]), "{path}");
    }
    assert!(!touches_codeowners([
        "src/CODEOWNERS.md",
        ".github/CODEOWNERS/x"
    ]));
    assert!(!touches_codeowners([]));
}

#[test]
fn reviewed_stops_at_the_parent_of_an_unapproved_codeowners_change() {
    let unapproved = merged("c2", "bob", "bob", Vec::new());
    let commits = [commit("c1", false), unapproved.clone(), commit("c3", false)];
    for bypass in [false, true] {
        assert_eq!(on_default(reviewed(bypass), &commits), drifted("c1", "c2"));
        assert_eq!(
            on_default(reviewed(bypass), &[unapproved.clone(), commit("c3", false)]),
            drifted("base", "c2")
        );
    }
}

#[test]
fn later_commits_never_carry_the_state_past_a_stop() {
    let commits = [
        merged("c1", "bob", "bob", Vec::new()),
        merged("c2", "bob", "bob", vec![approval("ada")]),
    ];
    assert_eq!(on_default(reviewed(false), &commits), drifted("base", "c1"));
}

#[test]
fn an_owner_approval_counts() {
    let commits = [
        merged("c1", "bob", "bob", vec![approval("ada")]),
        commit("c2", false),
    ];
    assert_eq!(on_default(reviewed(false), &commits), accepted("c2"));
}

#[test]
fn a_dismissed_approval_does_not_count() {
    let commits = [merged(
        "c1",
        "bob",
        "bob",
        vec![review("ada", MergeReviewState::Dismissed)],
    )];
    assert_eq!(on_default(reviewed(false), &commits), drifted("base", "c1"));
}

#[test]
fn another_review_state_does_not_count() {
    let commits = [merged(
        "c1",
        "bob",
        "bob",
        vec![review(
            "ada",
            MergeReviewState::Other("commented".to_owned()),
        )],
    )];
    assert_eq!(on_default(reviewed(false), &commits), drifted("base", "c1"));
}

#[test]
fn the_authors_own_approval_does_not_count() {
    let commits = [merged("c1", "Ada", "bob", vec![approval("ada")])];
    assert_eq!(on_default(reviewed(false), &commits), drifted("base", "c1"));
}

#[test]
fn an_approval_by_a_non_owner_does_not_count() {
    let commits = [merged("c1", "bob", "bob", vec![approval("carol")])];
    assert_eq!(on_default(reviewed(false), &commits), drifted("base", "c1"));
}

#[test]
fn an_approval_by_an_owner_the_change_adds_does_not_count() {
    // `carol` becomes an owner with `c1` itself, so she is not among its prior owners; she is
    // one of `c2`'s.
    let mut adds_carol = merged("c1", "bob", "bob", vec![approval("carol")]);
    adds_carol.owners = vec![login("ada")];
    let mut after = merged("c2", "bob", "bob", vec![approval("carol")]);
    after.owners = vec![login("ada"), login("carol")];
    assert_eq!(
        on_default(reviewed(false), &[adds_carol]),
        drifted("base", "c1")
    );
    assert_eq!(on_default(reviewed(false), &[after]), accepted("c2"));
}

#[test]
fn logins_compare_ignoring_ascii_case() {
    let commits = [merged("c1", "bob", "bob", vec![approval("ADA")])];
    assert_eq!(on_default(reviewed(false), &commits), accepted("c1"));
    let bypassed = [merged("c1", "Ada", "bob", Vec::new())];
    assert_eq!(on_default(reviewed(true), &bypassed), accepted("c1"));
}

#[test]
fn bypass_counts_an_owner_authored_merge() {
    let commits = [merged("c1", "ada", "bob", Vec::new())];
    assert_eq!(on_default(reviewed(true), &commits), accepted("c1"));
}

#[test]
fn bypass_counts_an_owner_merged_change() {
    let commits = [merged("c1", "bob", "ada", Vec::new())];
    assert_eq!(on_default(reviewed(true), &commits), accepted("c1"));
}

#[test]
fn bypass_needs_an_owner_author_or_merger() {
    let commits = [merged("c1", "bob", "carol", Vec::new())];
    assert_eq!(on_default(reviewed(true), &commits), drifted("base", "c1"));
    let mut unknown = merged("c1", "bob", "bob", Vec::new());
    if let Some(change) = &mut unknown.change {
        change.author = None;
        change.merged_by = None;
    }
    assert_eq!(
        on_default(reviewed(true), &[unknown]),
        drifted("base", "c1")
    );
}

#[test]
fn without_bypass_an_owner_merge_does_not_count() {
    for commit in [
        merged("c1", "ada", "bob", Vec::new()),
        merged("c1", "bob", "ada", Vec::new()),
    ] {
        assert_eq!(
            on_default(reviewed(false), &[commit]),
            drifted("base", "c1")
        );
    }
}

#[test]
fn bypass_never_counts_a_direct_push() {
    for bypass in [false, true] {
        assert_eq!(
            on_default(reviewed(bypass), &[commit("c1", true)]),
            drifted("base", "c1")
        );
    }
}

#[test]
fn other_commits_move_the_default_branch_under_both_policies() {
    let commits = [commit("c1", false), commit("c2", false)];
    for policy in [GITHUB, reviewed(false), reviewed(true)] {
        assert_eq!(on_default(policy, &commits), accepted("c2"));
    }
}

#[test]
fn the_settings_branch_needs_sign_off_for_every_change() {
    let on_settings = |policy, commits: &[BranchCommit]| {
        advance(&rev("base"), AcceptedBranch::Settings, policy, commits)
    };
    let commits = [commit("c1", false), commit("c2", false)];
    for bypass in [false, true] {
        assert_eq!(
            on_settings(reviewed(bypass), &commits),
            drifted("base", "c1")
        );
    }
    let mut approved = merged("c1", "bob", "bob", vec![approval("ada")]);
    approved.codeowners_change = false;
    assert_eq!(on_settings(reviewed(false), &[approved]), accepted("c1"));
}

const MERGED_AT: &str = "2026-12-20T12:00:00Z";

fn timed_review(review: u64, reviewer: &str, state: &str, submitted_at: &str) -> TimedReviewEvent {
    TimedReviewEvent::Reviewed {
        review,
        reviewer: login(reviewer),
        state: state.to_owned(),
        submitted_at: submitted_at.to_owned(),
    }
}

fn dismissal(review: u64, was: &str, at: &str) -> TimedReviewEvent {
    TimedReviewEvent::Dismissed {
        review,
        was: was.to_owned(),
        at: at.to_owned(),
    }
}

fn at_merge(review: u64, reviewer: &str, state: MergeReviewState) -> ReviewAtMerge {
    ReviewAtMerge {
        review,
        reviewer: login(reviewer),
        state,
    }
}

#[test]
fn an_approval_before_the_merge_is_approved() {
    let events = [timed_review(1, "ada", "approved", "2026-12-20T11:00:00Z")];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(1, "ada", MergeReviewState::Approved)]
    );
}

#[test]
fn an_approval_at_the_merge_second_is_taken() {
    let events = [timed_review(1, "ada", "approved", MERGED_AT)];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(1, "ada", MergeReviewState::Approved)]
    );
}

#[test]
fn a_review_after_the_merge_is_left_out() {
    let events = [timed_review(1, "ada", "approved", "2026-12-20T12:00:01Z")];
    assert_eq!(reviews_at_merge(&events, MERGED_AT), []);
}

#[test]
fn a_dismissal_before_the_merge_gives_dismissed() {
    let events = [
        timed_review(1, "ada", "dismissed", "2026-12-20T10:00:00Z"),
        dismissal(1, "approved", "2026-12-20T11:00:00Z"),
    ];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(1, "ada", MergeReviewState::Dismissed)]
    );
}

#[test]
fn a_dismissal_after_the_merge_gives_the_earlier_state() {
    let events = [
        timed_review(1, "ada", "dismissed", "2026-12-20T10:00:00Z"),
        dismissal(1, "approved", "2026-12-20T13:00:00Z"),
    ];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(1, "ada", MergeReviewState::Approved)]
    );
}

#[test]
fn a_dismissed_review_without_its_dismissal_stays_dismissed() {
    let events = [
        timed_review(1, "ada", "dismissed", "2026-12-20T10:00:00Z"),
        dismissal(2, "approved", "2026-12-20T11:00:00Z"),
    ];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(1, "ada", MergeReviewState::Dismissed)]
    );
}

#[test]
fn a_commented_review_is_another_state() {
    let events = [timed_review(1, "ada", "commented", "2026-12-20T10:00:00Z")];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(
            1,
            "ada",
            MergeReviewState::Other("commented".to_owned())
        )]
    );
}

#[test]
fn states_compare_ignoring_ascii_case() {
    let events = [
        timed_review(1, "ada", "APPROVED", "2026-12-20T10:00:00Z"),
        timed_review(2, "bob", "Dismissed", "2026-12-20T10:00:00Z"),
        dismissal(2, "Approved", "2026-12-20T13:00:00Z"),
    ];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [
            at_merge(1, "ada", MergeReviewState::Approved),
            at_merge(2, "bob", MergeReviewState::Approved),
        ]
    );
}

#[test]
fn unparseable_times_leave_the_review_out() {
    let events = [
        timed_review(1, "ada", "approved", "2026-12-20 10:00:00"),
        timed_review(2, "bob", "approved", "2026-12-20T10:00:00Z"),
    ];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(2, "bob", MergeReviewState::Approved)]
    );
    assert_eq!(reviews_at_merge(&events, "yesterday"), []);
}

#[test]
fn a_dismissal_whose_time_does_not_parse_counts_as_before_the_merge() {
    let events = [
        timed_review(1, "ada", "dismissed", "2026-12-20T10:00:00Z"),
        dismissal(1, "approved", "2026-12-20 13:00:00"),
    ];
    assert_eq!(
        reviews_at_merge(&events, MERGED_AT),
        [at_merge(1, "ada", MergeReviewState::Dismissed)]
    );
}
