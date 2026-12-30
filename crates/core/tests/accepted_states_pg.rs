//! Accepted states against a local Postgres: `StoredAcceptedStates` as the availability source
//! with no state and with a recorded one, config owners at the default branch and at the settings
//! location, the push hook and the loop moving the default row under `github` and recording drift
//! under `reviewed`, a settings location on the default branch keeping one row, a separate
//! settings branch's first row or none, a missing settings branch's row removed, and an
//! unavailable read leaving every row as it was. The ownership reads are a scripted
//! `FakeOwnership`; the `push` delivery `push.default_branch.json` is hand-built in the shape of
//! GitHub's documented payload.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::Trust;
use mintswarm_core::accepted_states::{
    AcceptedMarks, AcceptedReport, DefaultNames, OwnershipReads, Placement, PlacementReads,
    StoredAcceptedStates, accepted_loop, config_owners, pushes, recompute,
};
use mintswarm_core::auth_store::accepted;
use mintswarm_core::availability::ownership::{
    AcceptedStateSource, CodeOwnersAt, Read, config_owner,
};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{Normalised, Senders, normalise};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, MergeReviewState,
    MergedChange, OwnershipChanges, ReviewAtMerge,
};
use mintswarm_domain::hosting::{CodeOwnersFile, Host};
use mintswarm_domain::ids::{PrNumber, ProjectId, RevId};
use mintswarm_domain::project::Location;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "widgets";
const REPOSITORY: &str = "acme/widgets";
const MAIN: &str = "main";
const SETTINGS: &str = "mintswarm-settings";
const OWNER: &str = "bob";
const STRANGER: &str = "mallory";
const AUTHOR: &str = "dev";
const PUSH: &str = include_str!("fixtures/webhooks/push.default_branch.json");

const GITHUB: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};
const REVIEWED: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Reviewed,
    bypass_by_owner: false,
};

/// Commit `n`; `c(1)` and `c(2)` are the `before` and `after` of the push fixture.
fn c(n: u32) -> RevId {
    RevId(format!("{n:040x}"))
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// A fresh database with the embedded tree applied and the project, a pool on it and a plain
/// connection for checks.
async fn setup() -> (TestDatabase, Pool, Client) {
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default');"
        ))
        .await
        .expect("the test database answers");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, pool, admin)
}

/// The project's placement, with its settings location on `git_ref` of the default repository
/// at `path`.
fn placement(git_ref: &str, path: &str) -> Placement {
    Placement {
        project: project(),
        repository: REPOSITORY.to_owned(),
        settings: Location {
            host: Host::Github,
            repository: REPOSITORY.to_owned(),
            git_ref: BranchName(git_ref.to_owned()),
            path: path.to_owned(),
            installation_id: None,
        },
    }
}

fn in_tree() -> Placement {
    placement(MAIN, ".mintswarm")
}

fn separate() -> Placement {
    placement(SETTINGS, "factory")
}

fn state(branch: AcceptedBranch, commit: &RevId, policy: AcceptancePolicy) -> AcceptedState {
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

fn change(approvers: &[&str]) -> MergedChange {
    MergedChange {
        pull: PrNumber(7),
        author: Some(Login(AUTHOR.to_owned())),
        merged_by: Some(Login(AUTHOR.to_owned())),
        reviews: approvers
            .iter()
            .map(|reviewer| ReviewAtMerge {
                review: 1,
                reviewer: Login((*reviewer).to_owned()),
                state: MergeReviewState::Approved,
            })
            .collect(),
    }
}

/// A repository whose root `c(1)` names [`OWNER`] for everything, the default branch's head.
fn repo() -> Arc<FakeOwnership> {
    let repo = Arc::new(FakeOwnership::new(MAIN));
    repo.line(None, &[c(1)])
        .codeowners(&c(1), "* @bob\n")
        .role(OWNER, RepoRole::Write)
        .role(STRANGER, RepoRole::Write)
        .head(MAIN, &c(1));
    repo
}

fn reads(repo: &Arc<FakeOwnership>) -> PlacementReads {
    PlacementReads {
        default: Arc::clone(repo) as _,
        settings: Arc::clone(repo) as _,
    }
}

/// Stores `states`, committed.
async fn seed(pool: &Pool, states: &[AcceptedState]) {
    let tx = PgTx::begin(pool).await.expect("a transaction begins");
    for state in states {
        accepted::upsert(&tx, state)
            .await
            .expect("the state is stored");
    }
    tx.commit().await.expect("the transaction commits");
}

/// The stored state of `branch`.
async fn stored(pool: &Pool, branch: AcceptedBranch) -> Option<AcceptedState> {
    let tx = PgTx::begin(pool).await.expect("a transaction begins");
    let found = accepted::find(&tx, &project(), branch)
        .await
        .expect("the state reads");
    tx.commit().await.expect("the transaction commits");
    found
}

/// Every row of `accepted_states`, as text, in order.
async fn table(admin: &Client) -> Vec<String> {
    admin
        .query(
            "SELECT a::text FROM mintswarm.accepted_states a ORDER BY project, branch",
            &[],
        )
        .await
        .expect("the table reads")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// The source over `pool` for `placement`, with `repo`'s reads.
fn source(pool: &Pool, placement: &Placement, repo: &Arc<FakeOwnership>) -> StoredAcceptedStates {
    StoredAcceptedStates::new(
        pool.clone(),
        Arc::new(BTreeMap::from([(project(), placement.clone())])),
        DefaultNames::default(),
        BTreeMap::from([(project(), reads(repo))]),
    )
}

/// The CODEOWNERS reader of availability over the fake's reads.
struct ReaderOf(Arc<FakeOwnership>);

impl CodeOwnersAt for ReaderOf {
    fn codeowners_at(&self, rev: RevId) -> Read<'_, Option<CodeOwnersFile>> {
        Box::pin(async move {
            self.0
                .codeowners_at(&rev)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// The CODEOWNERS reads `repo` made, by commit.
fn codeowners_reads(repo: &FakeOwnership) -> Vec<String> {
    repo.calls()
        .into_iter()
        .filter_map(|call| call.strip_prefix("codeowners ").map(str::to_owned))
        .collect()
}

/// The push fixture, normalised as ingest stores it, with `ref` and `after` replaced.
fn push(git_ref: &str, after: &RevId) -> Normalised {
    let mut body: Value = serde_json::from_str(PUSH).expect("the fixture is JSON");
    body["ref"] = json!(format!("refs/heads/{git_ref}"));
    body["after"] = json!(after.0);
    normalise(
        "d-1",
        "push",
        serde_json::to_vec(&body).expect("the body serialises"),
        &Senders::new(&Trust::default(), Vec::new()),
    )
    .expect("the push normalises")
}

/// A loop over `placement` and `repo` on `pool`, under `policy`, woken by the hook it gives, and
/// the receiver of its reports.
fn start(
    pool: &Pool,
    placement: &Placement,
    repo: &Arc<FakeOwnership>,
    policy: Option<AcceptancePolicy>,
) -> (
    mintswarm_core::watch::HandOff,
    mpsc::UnboundedReceiver<AcceptedReport>,
) {
    let marks = AcceptedMarks::default();
    let names = DefaultNames::default();
    let wake = marks.register(&project());
    let hook = pushes(
        &marks,
        Arc::new(BTreeMap::from([(project(), placement.clone())])),
        names.clone(),
    );
    let (sender, receiver) = mpsc::unbounded_channel();
    tokio::spawn(accepted_loop(
        pool.clone(),
        reads(repo),
        placement.clone(),
        policy,
        names,
        wake,
        move |report| {
            let _ = sender.send(report);
        },
    ));
    (hook, receiver)
}

async fn next(reports: &mut mpsc::UnboundedReceiver<AcceptedReport>) -> AcceptedReport {
    tokio::time::timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("the loop reports")
        .expect("the loop runs")
}

#[tokio::test]
async fn with_no_accepted_state_the_stored_source_gives_no_owners_and_reads_no_codeowners() {
    let (_db, pool, admin) = setup().await;
    let repo = repo();
    let placement = separate();
    let source = source(&pool, &placement, &repo);
    assert_eq!(source.default_branch(&project()).await, Ok(None));
    assert_eq!(source.settings_location(&project()).await, Ok(None));
    let owner = config_owner(
        &source,
        &ReaderOf(Arc::clone(&repo)),
        &project(),
        &Login(OWNER.to_owned()),
        RepoRole::Admin,
    )
    .await
    .expect("the ownership reads");
    assert!(!owner);
    for branch in [AcceptedBranch::Default, AcceptedBranch::Settings] {
        let owners = config_owners(&source, &*repo, &placement, branch)
            .await
            .expect("the owners read");
        assert!(owners.is_empty());
    }
    assert!(codeowners_reads(&repo).is_empty());

    // A push recomputes nothing into a row.
    let (hook, mut reports) = start(&pool, &placement, &repo, Some(GITHUB));
    assert_eq!(next(&mut reports).await, AcceptedReport::Unchanged);
    repo.line(Some(&c(1)), &[c(2)]).head(MAIN, &c(2));
    hook(&project(), &push(MAIN, &c(2)));
    assert_eq!(next(&mut reports).await, AcceptedReport::Unchanged);
    assert!(table(&admin).await.is_empty());
}

#[tokio::test]
async fn ownership_is_read_at_the_recorded_commit_not_the_head() {
    let (_db, pool, _admin) = setup().await;
    let repo = repo();
    repo.line(Some(&c(1)), &[c(2)])
        .codeowners(&c(2), "* @carol\n")
        .role("carol", RepoRole::Write)
        .head(MAIN, &c(2));
    seed(&pool, &[state(AcceptedBranch::Default, &c(1), GITHUB)]).await;
    let placement = separate();
    let source = source(&pool, &placement, &repo);
    let owner = config_owner(
        &source,
        &ReaderOf(Arc::clone(&repo)),
        &project(),
        &Login(OWNER.to_owned()),
        RepoRole::Write,
    )
    .await
    .expect("the ownership reads");
    assert!(owner, "bob owns the config at the accepted commit");
    let owners = config_owners(&source, &*repo, &placement, AcceptedBranch::Default)
        .await
        .expect("the owners read");
    assert_eq!(owners, [Login(OWNER.to_owned())]);
    assert_eq!(codeowners_reads(&repo), [c(1).0, c(1).0]);
}

#[tokio::test]
async fn a_default_branch_push_under_github_moves_the_state_to_the_pushed_head() {
    let (_db, pool, _admin) = setup().await;
    let repo = repo();
    seed(&pool, &[state(AcceptedBranch::Default, &c(1), GITHUB)]).await;
    let (hook, mut reports) = start(&pool, &in_tree(), &repo, None);
    assert_eq!(next(&mut reports).await, AcceptedReport::Unchanged);
    repo.line(Some(&c(1)), &[c(2)]).head(MAIN, &c(2));
    let delivery = push(MAIN, &c(2));
    hook(&project(), &delivery);
    assert_eq!(next(&mut reports).await, AcceptedReport::Moved);
    assert_eq!(
        stored(&pool, AcceptedBranch::Default).await,
        Some(state(AcceptedBranch::Default, &c(2), GITHUB))
    );
}

#[tokio::test]
async fn a_push_to_another_ref_wakes_no_loop() {
    let marks = AcceptedMarks::default();
    let names = DefaultNames::default();
    let wake = marks.register(&project());
    let hook = pushes(
        &marks,
        Arc::new(BTreeMap::from([(project(), separate())])),
        names.clone(),
    );
    let woken = || async {
        tokio::time::timeout(Duration::from_millis(100), wake.notified())
            .await
            .is_ok()
    };
    names.set(&project(), BranchName(MAIN.to_owned()));
    hook(&project(), &push("mintswarm/514-trust", &c(2)));
    assert!(!woken().await, "a job branch wakes nothing");
    hook(&project(), &push(MAIN, &c(2)));
    assert!(woken().await, "the default branch wakes the loop");
    hook(&project(), &push(SETTINGS, &c(2)));
    assert!(woken().await, "the settings ref wakes the loop");
}

#[tokio::test]
async fn a_reviewed_push_with_an_unapproved_codeowners_change_records_drift() {
    let (_db, pool, _admin) = setup().await;
    let repo = repo();
    repo.line(Some(&c(1)), &[c(2), c(3), c(4)])
        .codeowners(&c(3), "* @mallory\n")
        .merged(&c(3), change(&[STRANGER]));
    seed(&pool, &[state(AcceptedBranch::Default, &c(1), REVIEWED)]).await;
    let (hook, mut reports) = start(&pool, &in_tree(), &repo, None);
    assert_eq!(next(&mut reports).await, AcceptedReport::Unchanged);
    repo.head(MAIN, &c(4));
    hook(&project(), &push(MAIN, &c(4)));
    assert_eq!(next(&mut reports).await, AcceptedReport::Moved);
    let drifted = AcceptedState {
        drift: Some(c(3)),
        ..state(AcceptedBranch::Default, &c(2), REVIEWED)
    };
    assert_eq!(
        stored(&pool, AcceptedBranch::Default).await,
        Some(drifted.clone())
    );

    // A later push leaves the state and its drift.
    repo.line(Some(&c(4)), &[c(5)]).head(MAIN, &c(5));
    hook(&project(), &push(MAIN, &c(5)));
    assert_eq!(next(&mut reports).await, AcceptedReport::Unchanged);
    assert_eq!(stored(&pool, AcceptedBranch::Default).await, Some(drifted));
}

#[tokio::test]
async fn the_settings_config_owners_come_from_the_installation_yaml_rule_at_the_settings_state() {
    let (_db, pool, _admin) = setup().await;
    let repo = repo();
    repo.empty_root(&c(50))
        .line(Some(&c(50)), &[c(51), c(52)])
        .codeowners(&c(51), "* @bob\n/factory/installation.yaml @alice @carol\n")
        .codeowners(&c(52), "* @bob\n/factory/installation.yaml @dora\n")
        .role("alice", RepoRole::Admin)
        .role("carol", RepoRole::Read)
        .role("dora", RepoRole::Write)
        .head(SETTINGS, &c(52));
    seed(
        &pool,
        &[
            state(AcceptedBranch::Default, &c(1), REVIEWED),
            state(AcceptedBranch::Settings, &c(51), REVIEWED),
        ],
    )
    .await;
    let placement = separate();
    let source = source(&pool, &placement, &repo);
    let settings = config_owners(&source, &*repo, &placement, AcceptedBranch::Settings)
        .await
        .expect("the owners read");
    assert_eq!(settings, [Login("alice".to_owned())]);
    assert_eq!(codeowners_reads(&repo), [c(51).0]);
    let default = config_owners(&source, &*repo, &placement, AcceptedBranch::Default)
        .await
        .expect("the owners read");
    assert_eq!(default, [Login(OWNER.to_owned())]);
}

#[tokio::test]
async fn a_settings_location_on_the_default_branch_keeps_one_row_and_settings_reads_use_it() {
    let (_db, pool, admin) = setup().await;
    let repo = repo();
    repo.codeowners(&c(1), "* @bob\n/.mintswarm/installation.yaml @alice\n")
        .role("alice", RepoRole::Write);
    seed(
        &pool,
        &[
            state(AcceptedBranch::Default, &c(1), REVIEWED),
            // A stale settings row, as after the location moved onto the default branch.
            state(AcceptedBranch::Settings, &c(9), REVIEWED),
        ],
    )
    .await;
    let placement = in_tree();
    let names = DefaultNames::default();
    let moved = recompute(&pool, &reads(&repo), &placement, None, &names)
        .await
        .expect("the recompute writes");
    assert_eq!(moved, mintswarm_core::accepted_states::Recomputed::Moved);
    assert_eq!(table(&admin).await.len(), 1);
    assert_eq!(stored(&pool, AcceptedBranch::Settings).await, None);
    let source = source(&pool, &placement, &repo);
    assert_eq!(source.settings_location(&project()).await, Ok(Some(c(1))));
    repo.clear_calls();
    let owners = config_owners(&source, &*repo, &placement, AcceptedBranch::Settings)
        .await
        .expect("the owners read");
    assert_eq!(owners, [Login("alice".to_owned())]);
    assert_eq!(codeowners_reads(&repo), [c(1).0]);
}

#[tokio::test]
async fn a_separate_settings_branch_whose_first_change_does_not_count_writes_no_row() {
    let (_db, pool, admin) = setup().await;
    let repo = repo();
    repo.empty_root(&c(50))
        .line(Some(&c(50)), &[c(51)])
        .merged(&c(51), change(&[STRANGER]))
        .head(SETTINGS, &c(51));
    seed(&pool, &[state(AcceptedBranch::Default, &c(1), REVIEWED)]).await;
    let placement = separate();
    let unchanged = recompute(
        &pool,
        &reads(&repo),
        &placement,
        None,
        &DefaultNames::default(),
    )
    .await
    .expect("the recompute runs");
    assert_eq!(
        unchanged,
        mintswarm_core::accepted_states::Recomputed::Unchanged
    );
    assert_eq!(table(&admin).await.len(), 1);
    let source = source(&pool, &placement, &repo);
    assert_eq!(source.settings_location(&project()).await, Ok(None));
}

#[tokio::test]
async fn an_orphan_settings_branch_at_its_empty_root_writes_its_row_at_the_root() {
    let (_db, pool, _admin) = setup().await;
    let repo = repo();
    repo.empty_root(&c(50)).head(SETTINGS, &c(50));
    seed(&pool, &[state(AcceptedBranch::Default, &c(1), REVIEWED)]).await;
    let placement = separate();
    recompute(
        &pool,
        &reads(&repo),
        &placement,
        None,
        &DefaultNames::default(),
    )
    .await
    .expect("the recompute writes");
    assert_eq!(
        stored(&pool, AcceptedBranch::Settings).await,
        Some(state(AcceptedBranch::Settings, &c(50), REVIEWED))
    );
    let source = source(&pool, &placement, &repo);
    assert_eq!(source.settings_location(&project()).await, Ok(Some(c(50))));
}

#[tokio::test]
async fn an_unavailable_read_leaves_rows_and_drift_unchanged_and_reports_unavailable() {
    let (_db, pool, admin) = setup().await;
    let repo = repo();
    repo.line(Some(&c(1)), &[c(2)])
        .head(MAIN, &c(2))
        .empty_root(&c(50))
        .line(Some(&c(50)), &[c(51)])
        .head(SETTINGS, &c(51))
        .fail(Some("range_commits"));
    seed(
        &pool,
        &[
            state(AcceptedBranch::Default, &c(1), REVIEWED),
            AcceptedState {
                drift: Some(c(51)),
                ..state(AcceptedBranch::Settings, &c(50), REVIEWED)
            },
        ],
    )
    .await;
    let before = table(&admin).await;
    let (_hook, mut reports) = start(&pool, &separate(), &repo, None);
    let report = next(&mut reports).await;
    let AcceptedReport::Unavailable(unavailable) = report else {
        panic!("{report:?}");
    };
    assert_eq!(unavailable.read, "range_commits");
    assert_eq!(table(&admin).await, before);
}

#[tokio::test]
async fn a_missing_settings_branch_removes_its_row() {
    let (_db, pool, admin) = setup().await;
    let repo = repo();
    seed(
        &pool,
        &[
            state(AcceptedBranch::Default, &c(1), REVIEWED),
            state(AcceptedBranch::Settings, &c(50), REVIEWED),
        ],
    )
    .await;
    let moved = recompute(
        &pool,
        &reads(&repo),
        &separate(),
        None,
        &DefaultNames::default(),
    )
    .await
    .expect("the recompute writes");
    assert_eq!(moved, mintswarm_core::accepted_states::Recomputed::Moved);
    assert_eq!(stored(&pool, AcceptedBranch::Settings).await, None);
    assert_eq!(table(&admin).await.len(), 1);
}
