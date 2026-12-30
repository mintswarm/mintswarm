//! The accepted-state recompute's `compute` over a scripted `FakeOwnership` with hand-built
//! merged changes and no database: the default branch under `github` and `reviewed`, drift at a
//! CODEOWNERS change without an owner's sign-off, the owners read again after a counted
//! CODEOWNERS change, rewrites, the 250-commit cap, a stored commit merged in from the side, the
//! settings base (the fork point with the accepted default commit, or an empty-tree root for an
//! orphan and for a location in another repository), a missing settings branch, and each
//! unavailable read.

#![cfg(test)]

use std::sync::Arc;

use mintswarm_core::accepted_states::{
    DefaultNames, Placement, PlacementReads, Rows, Unavailable, compute,
};
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, MergeReviewState,
    MergedChange, OwnershipChanges, ReviewAtMerge,
};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{PrNumber, ProjectId, RevId};
use mintswarm_domain::project::Location;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::BranchName;

const REPOSITORY: &str = "acme/widgets";
const MAIN: &str = "main";
const SETTINGS: &str = "mintswarm-settings";
/// The default branch's config owner, a reviewer without ownership, and a change's author.
const OWNER: &str = "bob";
const STRANGER: &str = "mallory";
const AUTHOR: &str = "dev";
const OWNERS: &str = "* @bob\n";

const GITHUB: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};
const REVIEWED: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Reviewed,
    bypass_by_owner: false,
};
const BYPASS: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Reviewed,
    bypass_by_owner: true,
};

/// Commit `n`.
fn c(n: u32) -> RevId {
    RevId(format!("{n:040x}"))
}

fn project() -> ProjectId {
    ProjectId("widgets".to_owned())
}

/// The project's placement, with its settings location in `repository` on `git_ref`.
fn placement(repository: &str, git_ref: &str) -> Placement {
    Placement {
        project: project(),
        repository: REPOSITORY.to_owned(),
        settings: Location {
            host: Host::Github,
            repository: repository.to_owned(),
            git_ref: BranchName(git_ref.to_owned()),
            path: "factory".to_owned(),
            installation_id: None,
        },
    }
}

/// A settings location on the default branch.
fn in_tree() -> Placement {
    placement(REPOSITORY, MAIN)
}

/// A separate settings branch of the default repository.
fn separate() -> Placement {
    placement(REPOSITORY, SETTINGS)
}

/// A row of `branch` at `commit` under `policy`, first accepted at onboarding.
fn row(branch: AcceptedBranch, commit: &RevId, policy: AcceptancePolicy) -> AcceptedState {
    AcceptedState {
        project: project(),
        branch,
        commit: commit.clone(),
        origin: AcceptanceOrigin::Onboarding {
            operator: "root".to_owned(),
        },
        policy,
        drift: None,
    }
}

fn default_row(commit: &RevId, policy: AcceptancePolicy) -> AcceptedState {
    row(AcceptedBranch::Default, commit, policy)
}

fn settings_row(commit: &RevId, policy: AcceptancePolicy) -> AcceptedState {
    row(AcceptedBranch::Settings, commit, policy)
}

/// A merged change by [`AUTHOR`], merged by `merger`, approved at the merge by `approvers`.
fn change(merger: &str, approvers: &[&str]) -> MergedChange {
    MergedChange {
        pull: PrNumber(7),
        author: Some(Login(AUTHOR.to_owned())),
        merged_by: Some(Login(merger.to_owned())),
        reviews: approvers
            .iter()
            .enumerate()
            .map(|(review, reviewer)| ReviewAtMerge {
                review: review as u64 + 1,
                reviewer: Login((*reviewer).to_owned()),
                state: MergeReviewState::Approved,
            })
            .collect(),
    }
}

/// A repository whose root `c(1)` names [`OWNER`] as the config's owner, with write access.
fn base_repo() -> Arc<FakeOwnership> {
    let repo = Arc::new(FakeOwnership::new(MAIN));
    repo.line(None, &[c(1)])
        .codeowners(&c(1), OWNERS)
        .role(OWNER, RepoRole::Write)
        .role(STRANGER, RepoRole::Write);
    repo
}

/// The reads of one repository for both of a placement's repositories.
fn reads(repo: &Arc<FakeOwnership>) -> PlacementReads {
    PlacementReads {
        default: Arc::clone(repo) as _,
        settings: Arc::clone(repo) as _,
    }
}

async fn run(
    stored: &Rows,
    reads: &PlacementReads,
    placement: &Placement,
    policy: Option<AcceptancePolicy>,
) -> Result<Rows, Unavailable> {
    compute(stored, reads, placement, policy, &DefaultNames::default()).await
}

fn defaults(state: AcceptedState) -> Rows {
    Rows {
        default: Some(state),
        settings: None,
    }
}

fn calls_of(repo: &FakeOwnership, read: &str) -> usize {
    repo.calls()
        .iter()
        .filter(|call| call.split(' ').next() == Some(read))
        .count()
}

#[tokio::test]
async fn with_no_default_row_nothing_is_read_and_nothing_changes() {
    let repo = base_repo();
    let stored = Rows {
        default: None,
        settings: Some(settings_row(&c(1), REVIEWED)),
    };
    let next = run(&stored, &reads(&repo), &separate(), Some(GITHUB))
        .await
        .unwrap();
    assert_eq!(next, stored);
    assert!(repo.calls().is_empty());
}

#[tokio::test]
async fn github_follows_the_head() {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(2), c(3)]).head(MAIN, &c(3));
    let mut drifted = default_row(&c(1), REVIEWED);
    drifted.drift = Some(c(2));
    let next = run(&defaults(drifted), &reads(&repo), &in_tree(), Some(GITHUB))
        .await
        .unwrap();
    assert_eq!(next, defaults(default_row(&c(3), GITHUB)));
    assert_eq!(calls_of(&repo, "compare"), 0);
}

/// A line after `c(1)`: plain `c(2)`, `c(3)` a CODEOWNERS change merged by `merger` with
/// `approvers`, and plain `c(4)`, the head.
fn codeowners_line(merger: &str, approvers: &[&str]) -> Arc<FakeOwnership> {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(2), c(3), c(4)])
        .codeowners(&c(3), "* @bob @dev\n")
        .merged(&c(3), change(merger, approvers))
        .head(MAIN, &c(4));
    repo
}

#[tokio::test]
async fn a_reviewed_codeowners_change_without_an_owner_approval_stops_before_it_with_drift() {
    let repo = codeowners_line(AUTHOR, &[STRANGER]);
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    let mut expected = default_row(&c(2), REVIEWED);
    expected.drift = Some(c(3));
    assert_eq!(next, defaults(expected));
    // The plain commit needs no merged change; only the CODEOWNERS change reads one.
    assert_eq!(calls_of(&repo, "merged_change"), 1);
    assert_eq!(calls_of(&repo, "range_commits"), 1);

    // An owner's approval counts.
    let repo = codeowners_line(AUTHOR, &[OWNER]);
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next, defaults(default_row(&c(4), REVIEWED)));
}

#[tokio::test]
async fn with_bypass_by_owner_an_owners_merge_counts() {
    let stored = defaults(default_row(&c(1), BYPASS));
    let repo = codeowners_line(OWNER, &[]);
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next, defaults(default_row(&c(4), BYPASS)));

    // Without bypass the same merge does not count.
    let repo = codeowners_line(OWNER, &[]);
    let next = run(&stored, &reads(&repo), &in_tree(), Some(REVIEWED))
        .await
        .unwrap();
    // The state moved to `c(2)` under the configured policy.
    let mut expected = default_row(&c(2), REVIEWED);
    expected.drift = Some(c(3));
    assert_eq!(next, defaults(expected));
}

#[tokio::test]
async fn a_counted_codeowners_change_changes_the_owners_for_the_next_commit() {
    for (approver, moved) in [(OWNER, false), ("carol", true)] {
        let repo = base_repo();
        repo.role("carol", RepoRole::Maintain)
            .line(Some(&c(1)), &[c(2), c(3)])
            .codeowners(&c(2), "* @carol\n")
            .merged(&c(2), change(AUTHOR, &[OWNER]))
            .codeowners(&c(3), "* @carol @bob\n")
            .merged(&c(3), change(AUTHOR, &[approver]))
            .head(MAIN, &c(3));
        let stored = defaults(default_row(&c(1), REVIEWED));
        let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
        let expected = if moved {
            default_row(&c(3), REVIEWED)
        } else {
            AcceptedState {
                drift: Some(c(3)),
                ..default_row(&c(2), REVIEWED)
            }
        };
        assert_eq!(next, defaults(expected), "{approver}");
        let codeowners: Vec<_> = repo
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("codeowners"))
            .collect();
        assert_eq!(
            codeowners,
            [
                format!("codeowners {}", c(1).0),
                format!("codeowners {}", c(2).0)
            ]
        );
    }
}

#[tokio::test]
async fn a_row_that_already_has_drift_does_not_move() {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(2), c(3)]).head(MAIN, &c(3));
    let stored = defaults(AcceptedState {
        drift: Some(c(2)),
        ..default_row(&c(1), REVIEWED)
    });
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next, stored);
    assert_eq!(calls_of(&repo, "compare"), 0);
}

#[tokio::test]
async fn a_diverged_head_is_a_rewrite_with_drift_at_the_head() {
    let repo = base_repo();
    // The stored `c(2)` was force-pushed away: the head `c(3)` is its sibling.
    repo.line(Some(&c(1)), &[c(2)])
        .line(Some(&c(1)), &[c(3)])
        .head(MAIN, &c(3));
    let stored = defaults(default_row(&c(2), REVIEWED));
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(
        next,
        defaults(AcceptedState {
            drift: Some(c(3)),
            ..default_row(&c(2), REVIEWED)
        })
    );
}

#[tokio::test]
async fn a_head_behind_the_stored_commit_is_a_rewrite() {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(2)]).head(MAIN, &c(1));
    let stored = defaults(default_row(&c(2), REVIEWED));
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next.default.unwrap().drift, Some(c(1)));
}

#[tokio::test]
async fn a_compare_that_does_not_know_the_stored_commit_is_a_rewrite() {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(3)]).head(MAIN, &c(3));
    // `c(9)` is not in the repository: the compare is `None`, as for a 422 whose commit check
    // does not find it.
    let stored = defaults(default_row(&c(9), REVIEWED));
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(
        next,
        defaults(AcceptedState {
            drift: Some(c(3)),
            ..default_row(&c(9), REVIEWED)
        })
    );
    assert_eq!(calls_of(&repo, "range_commits"), 0);
}

#[tokio::test]
async fn a_refused_compare_of_a_known_stored_commit_is_unavailable() {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(2)])
        .head(MAIN, &c(2))
        .fail(Some("compare"));
    let stored = defaults(default_row(&c(1), REVIEWED));
    let error = run(&stored, &reads(&repo), &in_tree(), None)
        .await
        .unwrap_err();
    assert_eq!(error.read, "compare");
}

/// `count` commits from `c(from)` on.
fn numbered(from: u32, count: u32) -> Vec<RevId> {
    (from..from + count).map(c).collect()
}

#[tokio::test]
async fn a_rewrite_in_a_history_longer_than_the_cap_gives_drift_at_the_head() {
    let repo = base_repo();
    let long = numbered(100, 300);
    repo.line(Some(&c(1)), &[c(2)])
        .line(Some(&c(1)), &long)
        .head(MAIN, long.last().unwrap());
    let stored = defaults(default_row(&c(2), REVIEWED));
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next.default.unwrap().drift, long.last().cloned());
    assert_eq!(calls_of(&repo, "range_commits"), 0);
}

#[tokio::test]
async fn more_than_250_commits_after_a_real_ancestor_is_unavailable() {
    let repo = base_repo();
    let long = numbered(100, 251);
    repo.line(Some(&c(1)), &long)
        .head(MAIN, long.last().unwrap());
    let stored = defaults(default_row(&c(1), REVIEWED));
    let error = run(&stored, &reads(&repo), &in_tree(), None)
        .await
        .unwrap_err();
    assert_eq!(error.read, "compare");
    assert_eq!(calls_of(&repo, "range_commits"), 0);

    // 250 are walked.
    let repo = base_repo();
    let long = numbered(100, 250);
    repo.line(Some(&c(1)), &long)
        .head(MAIN, long.last().unwrap());
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next, defaults(default_row(long.last().unwrap(), REVIEWED)));
}

#[tokio::test]
async fn a_stored_commit_merged_in_as_a_second_parent_is_walked_from_the_fork_point() {
    let repo = base_repo();
    // The stored `c(3)` sits on a side branch from `c(1)`; the mainline `c(2)` merges it in at
    // `c(4)`, whose first parent is `c(2)`.
    repo.line(Some(&c(1)), &[c(2)])
        .line(Some(&c(1)), &[c(3)])
        .commit(&c(4), &[&c(2), &c(3)])
        .codeowners_change(&c(2))
        .head(MAIN, &c(4));
    let stored = defaults(default_row(&c(3), REVIEWED));
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    // `c(2)`, walked from the fork point `c(1)`, is a CODEOWNERS change with no merged change.
    assert_eq!(
        next,
        defaults(AcceptedState {
            drift: Some(c(2)),
            ..default_row(&c(3), REVIEWED)
        })
    );
    let commits: Vec<_> = repo
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("commit "))
        .collect();
    assert_eq!(commits, [format!("commit {}", c(2).0)]);
}

/// A default branch at `c(1)`, accepted there, and an orphan settings branch on its empty root
/// `c(50)` followed by `after`, each merged with `approvers`.
fn orphan(after: &[RevId], approvers: &[&str]) -> Arc<FakeOwnership> {
    let repo = base_repo();
    repo.head(MAIN, &c(1))
        .empty_root(&c(50))
        .line(Some(&c(50)), after);
    for commit in after {
        repo.merged(commit, change(AUTHOR, approvers));
    }
    repo.head(SETTINGS, after.last().unwrap_or(&c(50)));
    repo
}

#[tokio::test]
async fn an_orphan_settings_branch_starts_at_its_empty_tree_root() {
    let repo = orphan(&[c(51), c(52)], &[OWNER]);
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.default, stored.default);
    assert_eq!(next.settings, Some(settings_row(&c(52), REVIEWED)));
    assert_eq!(calls_of(&repo, "merged_change"), 2);
}

#[tokio::test]
async fn an_orphan_whose_head_is_its_empty_root_is_accepted_at_the_root() {
    let repo = orphan(&[], &[]);
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(50), REVIEWED)));
    assert_eq!(calls_of(&repo, "merged_change"), 0);
}

#[tokio::test]
async fn a_settings_branch_whose_first_change_does_not_count_has_no_accepted_head() {
    let repo = orphan(&[c(51), c(52)], &[STRANGER]);
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, None);
}

#[tokio::test]
async fn a_later_settings_change_that_does_not_count_is_drift_on_the_new_row() {
    let repo = orphan(&[c(51), c(52)], &[OWNER]);
    repo.merged(&c(52), change(AUTHOR, &[STRANGER]));
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(
        next.settings,
        Some(AcceptedState {
            drift: Some(c(52)),
            ..settings_row(&c(51), REVIEWED)
        })
    );
}

#[tokio::test]
async fn a_settings_root_that_holds_files_never_counts() {
    let repo = base_repo();
    repo.head(MAIN, &c(1))
        .line(None, &[c(50), c(51)])
        .merged(&c(51), change(AUTHOR, &[OWNER]))
        .head(SETTINGS, &c(51));
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, None);
    assert_eq!(calls_of(&repo, "merged_change"), 0);
}

#[tokio::test]
async fn an_orphan_walk_past_250_commits_is_unavailable() {
    let long = numbered(100, 251);
    let repo = orphan(&long, &[OWNER]);
    let stored = defaults(default_row(&c(1), REVIEWED));
    let error = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap_err();
    assert_eq!(error.read, "commit");
    assert_eq!(calls_of(&repo, "merged_change"), 0);
}

#[tokio::test]
async fn a_settings_branch_with_a_merge_base_walks_from_it() {
    let repo = base_repo();
    repo.head(MAIN, &c(1))
        .line(Some(&c(1)), &[c(51), c(52)])
        .merged(&c(51), change(AUTHOR, &[OWNER]))
        .merged(&c(52), change(AUTHOR, &[OWNER]))
        .head(SETTINGS, &c(52));
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(52), REVIEWED)));
    // Every commit after the merge base needs sign-off.
    assert_eq!(calls_of(&repo, "merged_change"), 2);
}

#[tokio::test]
async fn a_settings_branch_the_default_head_contains_is_accepted_at_its_head() {
    for settings_head in [c(1), c(2)] {
        let repo = base_repo();
        repo.line(Some(&c(1)), &[c(2), c(3)])
            .head(MAIN, &c(3))
            .head(SETTINGS, &settings_head);
        let stored = defaults(default_row(&c(3), REVIEWED));
        let next = run(&stored, &reads(&repo), &separate(), None)
            .await
            .unwrap();
        assert_eq!(next.settings, Some(settings_row(&settings_head, REVIEWED)));
        assert_eq!(calls_of(&repo, "range_commits"), 0);
    }
    // Identical with the accepted default commit.
    let repo = base_repo();
    repo.head(MAIN, &c(1)).head(SETTINGS, &c(1));
    let stored = defaults(default_row(&c(1), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(1), REVIEWED)));
    assert_eq!(calls_of(&repo, "range_commits"), 0);
}

#[tokio::test]
async fn a_settings_branch_at_a_default_commit_past_the_accepted_one_needs_its_sign_off() {
    // The default row stays at `c(1)` with drift at the unapproved CODEOWNERS change `c(2)`, and
    // the settings branch points at the default head `c(2)`: the default head holds it, the
    // accepted commit does not.
    for (approvers, accepted) in [(&[STRANGER][..], None), (&[OWNER][..], Some(c(2)))] {
        let repo = base_repo();
        repo.line(Some(&c(1)), &[c(2)])
            .codeowners(&c(2), "* @mallory\n")
            .merged(&c(2), change(AUTHOR, approvers))
            .head(MAIN, &c(2))
            .head(SETTINGS, &c(2));
        let drifted = AcceptedState {
            drift: Some(c(2)),
            ..default_row(&c(1), REVIEWED)
        };
        let next = run(&defaults(drifted.clone()), &reads(&repo), &separate(), None)
            .await
            .unwrap();
        assert_eq!(next.default, Some(drifted));
        assert_eq!(
            next.settings,
            accepted.map(|commit| settings_row(&commit, REVIEWED)),
            "{approvers:?}"
        );
        assert!(
            repo.calls()
                .contains(&format!("compare {}...{}", c(1).0, c(2).0)),
            "measured against the accepted default commit"
        );
    }
}

#[tokio::test]
async fn a_diverged_settings_branch_lists_its_commits_and_walks_from_its_fork_point() {
    let repo = base_repo();
    repo.line(Some(&c(1)), &[c(2)])
        .head(MAIN, &c(2))
        .line(Some(&c(1)), &[c(51)])
        .merged(&c(51), change(AUTHOR, &[OWNER]))
        .head(SETTINGS, &c(51));
    let stored = defaults(default_row(&c(2), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(51), REVIEWED)));
    assert_eq!(calls_of(&repo, "range_commits"), 1);
    assert_eq!(calls_of(&repo, "merged_change"), 1);
}

#[tokio::test]
async fn a_settings_branch_that_merged_the_default_branch_walks_from_its_fork_point() {
    let repo = base_repo();
    // The settings branch forks at `c(1)` with `c(51)`, and merges the default head `c(2)` in at
    // `c(52)`, which no owner signed off.
    repo.line(Some(&c(1)), &[c(2)])
        .head(MAIN, &c(2))
        .line(Some(&c(1)), &[c(51)])
        .commit(&c(52), &[&c(51), &c(2)])
        .merged(&c(51), change(AUTHOR, &[OWNER]))
        .head(SETTINGS, &c(52));
    let stored = defaults(default_row(&c(2), REVIEWED));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(
        next.settings,
        Some(AcceptedState {
            drift: Some(c(52)),
            ..settings_row(&c(51), REVIEWED)
        })
    );
}

#[tokio::test]
async fn a_settings_location_in_another_repository_starts_only_at_an_empty_tree_root() {
    let other = || placement("acme/settings", MAIN);
    let stored = defaults(default_row(&c(1), REVIEWED));
    for (empty_root, accepted) in [(true, Some(c(52))), (false, None)] {
        let repo = base_repo();
        repo.head(MAIN, &c(1));
        let settings = Arc::new(FakeOwnership::new(MAIN));
        if empty_root {
            settings.empty_root(&c(50));
        } else {
            settings.line(None, &[c(50)]);
        }
        settings
            .line(Some(&c(50)), &[c(51), c(52)])
            .merged(&c(51), change(AUTHOR, &[OWNER]))
            .merged(&c(52), change(AUTHOR, &[OWNER]))
            .head(MAIN, &c(52));
        let reads = PlacementReads {
            default: Arc::clone(&repo) as _,
            settings: Arc::clone(&settings) as _,
        };
        let next = run(&stored, &reads, &other(), None).await.unwrap();
        assert_eq!(
            next.settings,
            accepted.map(|commit| settings_row(&commit, REVIEWED)),
            "empty root: {empty_root}"
        );
        // The repository is pinned before its branch, and never compared with the default one.
        assert_eq!(settings.calls()[..2], ["default_name", "branch_head main"]);
        assert_eq!(calls_of(&settings, "compare"), 0);
    }
}

#[tokio::test]
async fn under_github_a_new_settings_row_takes_the_head() {
    let repo = base_repo();
    repo.head(MAIN, &c(1))
        .line(None, &[c(50)])
        .head(SETTINGS, &c(50));
    let stored = defaults(default_row(&c(1), GITHUB));
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(50), GITHUB)));
}

#[tokio::test]
async fn a_settings_row_moves_with_its_own_owners_at_the_installation_path() {
    let repo = orphan(&[c(51), c(52)], &[]);
    repo.codeowners(&c(51), "/factory/installation.yaml @carol\n")
        .role("carol", RepoRole::Write)
        .merged(&c(52), change(AUTHOR, &["carol"]));
    let stored = Rows {
        default: Some(default_row(&c(1), REVIEWED)),
        settings: Some(settings_row(&c(51), REVIEWED)),
    };
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(52), REVIEWED)));
}

#[tokio::test]
async fn a_settings_row_at_the_empty_root_moves_as_the_one_pass_walk_does() {
    // The loop recomputes on the push of the root, so the row is at `c(50)` before `c(51)`.
    let repo = orphan(&[c(51), c(52)], &[OWNER]);
    let one_pass = run(
        &defaults(default_row(&c(1), REVIEWED)),
        &reads(&repo),
        &separate(),
        None,
    )
    .await
    .unwrap();
    let stored = Rows {
        default: Some(default_row(&c(1), REVIEWED)),
        settings: Some(settings_row(&c(50), REVIEWED)),
    };
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(52), REVIEWED)));
    assert_eq!(next, one_pass);
}

#[tokio::test]
async fn once_the_settings_rule_names_owners_they_alone_count() {
    // `c(51)`, signed off by the default branch's owner, names carol for the settings file.
    for (approver, accepted, drift) in [(OWNER, c(51), Some(c(52))), ("carol", c(52), None)] {
        let repo = orphan(&[c(51), c(52)], &[OWNER]);
        repo.codeowners(&c(51), "/factory/installation.yaml @carol\n")
            .role("carol", RepoRole::Write)
            .merged(&c(52), change(AUTHOR, &[approver]));
        let expected = Some(AcceptedState {
            drift: drift.clone(),
            ..settings_row(&accepted, REVIEWED)
        });
        let first = run(
            &defaults(default_row(&c(1), REVIEWED)),
            &reads(&repo),
            &separate(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(first.settings, expected, "first walk, {approver}");
        let stored = Rows {
            default: Some(default_row(&c(1), REVIEWED)),
            settings: Some(settings_row(&c(50), REVIEWED)),
        };
        let next = run(&stored, &reads(&repo), &separate(), None)
            .await
            .unwrap();
        assert_eq!(next.settings, expected, "from the root, {approver}");
    }
}

#[tokio::test]
async fn a_missing_settings_branch_gives_no_row() {
    let repo = base_repo();
    repo.head(MAIN, &c(1));
    let stored = Rows {
        default: Some(default_row(&c(1), REVIEWED)),
        settings: Some(settings_row(&c(50), REVIEWED)),
    };
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next, defaults(default_row(&c(1), REVIEWED)));
}

#[tokio::test]
async fn a_settings_location_on_the_default_branch_has_no_row() {
    let repo = base_repo();
    repo.head(MAIN, &c(1));
    let stored = Rows {
        default: Some(default_row(&c(1), REVIEWED)),
        settings: Some(settings_row(&c(1), REVIEWED)),
    };
    let next = run(&stored, &reads(&repo), &in_tree(), None).await.unwrap();
    assert_eq!(next, defaults(default_row(&c(1), REVIEWED)));
}

#[tokio::test]
async fn each_unavailable_ownership_read_writes_nothing() {
    // A default CODEOWNERS change signed off by the owner, and a settings branch from the
    // default branch whose commit is signed off too, so every read is made.
    let scripted = || {
        let repo = codeowners_line(AUTHOR, &[OWNER]);
        repo.line(Some(&c(4)), &[c(51)])
            .merged(&c(51), change(AUTHOR, &[OWNER]))
            .head(SETTINGS, &c(51));
        repo
    };
    let stored = defaults(default_row(&c(1), REVIEWED));
    let repo = scripted();
    let next = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap();
    assert_eq!(next.settings, Some(settings_row(&c(51), REVIEWED)));
    for read in [
        "default_name",
        "branch_head",
        "commit",
        "compare",
        "range_commits",
        "merged_change",
        "codeowners",
        "role",
    ] {
        let repo = scripted();
        repo.fail(Some(read));
        let error = run(&stored, &reads(&repo), &separate(), None)
            .await
            .unwrap_err();
        assert_eq!(error.read, read);
    }
    let repo = scripted();
    repo.remove_branch(MAIN);
    let error = run(&stored, &reads(&repo), &separate(), None)
        .await
        .unwrap_err();
    assert_eq!(error.read, "branch_head");
}
