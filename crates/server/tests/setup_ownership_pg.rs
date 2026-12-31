//! `mintswarm-server setup ownership`'s session against a local Postgres, over scripted
//! `FakeOwnership` reads and a temporary settings file: a first run confirmed and declined,
//! readable and unreadable branch rules, a run over recorded states, the bypass prompt under
//! `reviewed` alone, a state recorded meanwhile, a failed write and a file changed during the
//! prompts after the record, and a symlinked settings file. None reads the keeper's key or calls
//! GitHub.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mintswarm_config::{OwnershipSettings, StatedRules, load_plane_config};
use mintswarm_core::accepted_states::{
    DefaultNames, OwnershipReads as _, Placement, PlacementReads, PlacementRules,
    StoredAcceptedStates, config_owners, recompute,
};
use mintswarm_core::auth_service::{Pool, host_pool};
use mintswarm_core::auth_store::accepted;
use mintswarm_core::availability::ownership::{
    AcceptedStateSource as _, CodeOwnersAt, Read as OwnershipRead, config_owner,
};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, OwnershipChanges,
};
use mintswarm_domain::hosting::{CodeOwnersFile, Host};
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::project::Location;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{BranchRule, PullRequestRule, Rule};
use mintswarm_server::setup_ownership::{
    FAILED, Recorded, Session, ownership_yaml, record, resolve, session,
};
use tempfile::TempDir;
use tokio_postgres::NoTls;

const PROJECT: &str = "widgets";
const REPOSITORY: &str = "acme/widgets";
const SETTINGS_REPOSITORY: &str = "acme/settings";
const MAIN: &str = "main";
const SETTINGS: &str = "mintswarm-settings";
const OPERATOR: &str = "root";
const OWNER: &str = "bob";
const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// The settings, with the keeper and the one project.
const SETTINGS_TEXT: &str = "# the plane's settings\nlisten: 127.0.0.1:8080\ndatabase:\n  url: \
     postgres://nobody@127.0.0.1:1/none\ngithub:\n  api: http://127.0.0.1:1\n  web: \
     http://127.0.0.1:1\napps:\n  keeper:\n    slug: mintswarm-dev-keeper\n    id: 2\n    \
     private_key: keeper-private-key\nprojects:\n  - project_id: widgets\n    repositories:\n      \
     - repo_key: acme--widgets\n        repo: acme/widgets\n        work_branch: main\n    \
     trackers:\n      - tracker_key: acme--widgets\n        repo: acme/widgets\n        mapping: \
     default\n    locations:\n      definitions:\n        repo: acme/widgets\n        ref: main\n        \
     path: .mintswarm\n      settings:\n        repo: acme/widgets\n        ref: main\n        path: \
     .mintswarm\n    decision_tracker: acme--widgets\ninstallation:\n  admin_window: 7200\n";

const GITHUB: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Github,
    bypass_by_owner: false,
};
const REVIEWED: AcceptancePolicy = AcceptancePolicy {
    changes: OwnershipChanges::Reviewed,
    bypass_by_owner: false,
};

fn c(n: u32) -> RevId {
    RevId(format!("{n:040x}"))
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn key_only(name: &str) -> Option<OsString> {
    (name == "MINTSWARM_SECRET_STORE_KEY").then(|| OsString::from(KEY))
}

/// A fresh migrated database holding the project, and a host pool on it.
async fn database() -> (TestDatabase, Pool) {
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
    let pool = host_pool(db.config()).expect("the pool settings are valid");
    (db, pool)
}

/// The placement, with the settings location on `git_ref` of `repository`.
fn placement(repository: &str, git_ref: &str) -> Placement {
    Placement {
        project: project(),
        repository: REPOSITORY.to_owned(),
        settings: Location {
            host: Host::Github,
            repository: repository.to_owned(),
            git_ref: BranchName(git_ref.to_owned()),
            path: ".mintswarm".to_owned(),
            installation_id: None,
        },
    }
}

fn pull_request_rule(code_owner_review: bool, dismiss_stale: bool) -> BranchRule {
    BranchRule {
        rule: Rule::PullRequest(PullRequestRule {
            required_approving_review_count: 1,
            dismiss_stale_reviews_on_push: dismiss_stale,
            require_code_owner_review: code_owner_review,
            require_last_push_approval: false,
            required_review_thread_resolution: false,
        }),
        ruleset_id: 42,
        source_type: "Repository".to_owned(),
        source: REPOSITORY.to_owned(),
    }
}

/// The default repository: `main` at `c(1)`, whose CODEOWNERS names bob, with a ruleset rule
/// requiring Code Owners review.
fn repo() -> Arc<FakeOwnership> {
    let repo = Arc::new(FakeOwnership::new(MAIN));
    repo.line(None, &[c(1)])
        .codeowners(&c(1), ".mintswarm/config.yaml @bob\n")
        .role(OWNER, RepoRole::Write)
        .head(MAIN, &c(1))
        .rules(MAIN, vec![pull_request_rule(true, false)]);
    repo
}

/// One session's world: the database, the settings file and the reads.
struct World {
    _db: TestDatabase,
    pool: Pool,
    _dir: TempDir,
    path: PathBuf,
    text: String,
    placement: Placement,
    repo: Arc<FakeOwnership>,
    reads: PlacementReads,
    rules: PlacementRules,
}

/// A world whose settings location is on the default branch, read through `repo`.
async fn world_with(repo: Arc<FakeOwnership>) -> World {
    let (db, pool) = database().await;
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("mintswarm.yaml");
    std::fs::write(&path, SETTINGS_TEXT).expect("the settings are written");
    let path = std::fs::canonicalize(&path).expect("the settings resolve");
    World {
        _db: db,
        pool,
        _dir: dir,
        path,
        text: SETTINGS_TEXT.to_owned(),
        placement: placement(REPOSITORY, MAIN),
        reads: PlacementReads {
            default: Arc::clone(&repo) as _,
            settings: Arc::clone(&repo) as _,
        },
        rules: PlacementRules {
            default: Arc::clone(&repo) as _,
            settings: Arc::clone(&repo) as _,
        },
        repo,
    }
}

async fn fresh() -> World {
    world_with(repo()).await
}

/// What a session gave.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// Runs the session of `world` with `stdin`.
async fn run_session(world: &World, stdin: &mut dyn BufRead) -> Ran {
    let inputs = Session {
        placement: &world.placement,
        reads: &world.reads,
        rules: &world.rules,
        pool: &world.pool,
        path: &world.path,
        text: &world.text,
        operator: OPERATOR,
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = session(&inputs, stdin, &mut stdout, &mut stderr).await;
    Ran {
        code,
        stdout: String::from_utf8(stdout).expect("UTF-8"),
        stderr: String::from_utf8(stderr).expect("UTF-8"),
    }
}

/// The answers `lines`, one a line.
fn answers(lines: &[&str]) -> Cursor<Vec<u8>> {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    Cursor::new(text.into_bytes())
}

/// Stdin of `lines` that runs `hook` as it hands out the line at `at`, counted from 0.
struct Hooked {
    inner: Cursor<Vec<u8>>,
    given: usize,
    at: usize,
    hook: Option<Box<dyn FnOnce()>>,
}

impl Hooked {
    fn new(lines: &[&str], at: usize, hook: impl FnOnce() + 'static) -> Self {
        Self {
            inner: answers(lines),
            given: 0,
            at,
            hook: Some(Box::new(hook)),
        }
    }
}

impl Read for Hooked {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buffer)
    }
}

impl BufRead for Hooked {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
    }

    fn read_line(&mut self, line: &mut String) -> io::Result<usize> {
        if self.given == self.at
            && let Some(hook) = self.hook.take()
        {
            hook();
        }
        self.given += 1;
        self.inner.read_line(line)
    }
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

fn state(branch: AcceptedBranch, commit: &RevId, policy: AcceptancePolicy) -> AcceptedState {
    AcceptedState {
        project: project(),
        branch,
        commit: commit.clone(),
        origin: AcceptanceOrigin::Onboarding {
            operator: "earlier".to_owned(),
        },
        policy,
        drift: None,
    }
}

/// The ownership settings the file at `path` loads into.
fn loaded(path: &Path) -> Option<OwnershipSettings> {
    let text = std::fs::read_to_string(path).expect("the settings read");
    load_plane_config(&text, key_only)
        .expect("the settings load")
        .installation
        .ownership
}

fn file(path: &Path) -> String {
    std::fs::read_to_string(path).expect("the settings read")
}

/// The CODEOWNERS reader of availability over the fake's reads.
struct ReaderOf(Arc<FakeOwnership>);

impl CodeOwnersAt for ReaderOf {
    fn codeowners_at(&self, rev: RevId) -> OwnershipRead<'_, Option<CodeOwnersFile>> {
        Box::pin(async move {
            self.0
                .codeowners_at(&rev)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

fn codeowners_reads(repo: &FakeOwnership) -> Vec<String> {
    repo.calls()
        .into_iter()
        .filter(|call| call.starts_with("codeowners"))
        .collect()
}

#[tokio::test]
async fn a_confirmed_first_run_writes_the_block_and_records_the_shown_head() {
    let world = fresh().await;
    let ran = run_session(&world, &mut answers(&["", "yes"])).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let owners = ran
        .stdout
        .find(&format!(
            "config owners of .mintswarm/config.yaml at {}: bob",
            c(1).0
        ))
        .expect("the owners are shown");
    let prompt = ran.stdout.find("type yes to confirm").expect("the prompt");
    assert!(owners < prompt, "{}", ran.stdout);
    assert!(ran.stdout.contains("restart mintswarm-server serve"));
    assert_eq!(
        loaded(&world.path),
        Some(OwnershipSettings {
            policy: GITHUB,
            default_branch: None,
            settings_branch: None,
        })
    );
    assert_eq!(
        stored(&world.pool, AcceptedBranch::Default).await,
        Some(AcceptedState {
            project: project(),
            branch: AcceptedBranch::Default,
            commit: c(1),
            origin: AcceptanceOrigin::Onboarding {
                operator: OPERATOR.to_owned(),
            },
            policy: GITHUB,
            drift: None,
        })
    );
    assert_eq!(stored(&world.pool, AcceptedBranch::Settings).await, None);
}

#[tokio::test]
async fn a_declined_first_run_writes_nothing_and_leaves_no_config_owners() {
    for script in [&["", "no"][..], &[""][..]] {
        let world = fresh().await;
        let ran = run_session(&world, &mut answers(script)).await;
        assert_eq!(ran.code, FAILED);
        assert_eq!(
            ran.stderr,
            "mintswarm-server setup ownership: declined; nothing was written\n"
        );
        assert_eq!(file(&world.path), SETTINGS_TEXT);
        assert_eq!(stored(&world.pool, AcceptedBranch::Default).await, None);
        assert_eq!(stored(&world.pool, AcceptedBranch::Settings).await, None);

        let source = StoredAcceptedStates::new(
            world.pool.clone(),
            Arc::new(BTreeMap::from([(project(), world.placement.clone())])),
            DefaultNames::default(),
            BTreeMap::from([(project(), world.reads.clone())]),
        );
        world.repo.clear_calls();
        let owners = config_owners(
            &source,
            &*world.repo,
            &world.placement,
            AcceptedBranch::Default,
        )
        .await
        .expect("the owners read");
        assert!(owners.is_empty());
        assert!(codeowners_reads(&world.repo).is_empty());
        let reader = ReaderOf(Arc::clone(&world.repo));
        let owner = config_owner(
            &source,
            &reader,
            &project(),
            &Login(OWNER.to_owned()),
            RepoRole::Write,
        )
        .await
        .expect("the ownership reads");
        assert!(!owner);
        assert!(codeowners_reads(&world.repo).is_empty());
        assert_eq!(source.default_branch(&project()).await, Ok(None));
    }
}

#[tokio::test]
async fn readable_rules_are_shown_as_read_with_the_classic_protection_note() {
    let world = fresh().await;
    let ran = run_session(&world, &mut answers(&["", "yes"])).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(ran.stdout.contains(
        "the default branch main of acme/widgets: read from its ruleset rules: Code Owners \
         review required: yes, stale approvals dismissed: no"
    ));
    assert!(
        ran.stdout
            .contains("classic branch protection is not read, so these facts may be partial")
    );
    assert!(!ran.stdout.contains("(yes/no)"), "nothing is asked");
    assert!(!file(&world.path).contains("stated"));
    assert_eq!(
        loaded(&world.path).and_then(|ownership| ownership.default_branch),
        None
    );
}

/// A world whose default repository's rules read fails and whose separate settings branch, in
/// another repository, has no ruleset `pull_request` rule.
async fn unreadable_world() -> World {
    let repo = repo();
    repo.fail(Some("branch_rules"));
    let settings = Arc::new(FakeOwnership::new(MAIN));
    settings.rules(
        SETTINGS,
        vec![BranchRule {
            rule: Rule::Creation,
            ruleset_id: 7,
            source_type: "Repository".to_owned(),
            source: SETTINGS_REPOSITORY.to_owned(),
        }],
    );
    let mut world = world_with(repo).await;
    world.placement = placement(SETTINGS_REPOSITORY, SETTINGS);
    world.reads.settings = Arc::clone(&settings) as _;
    world.rules.settings = Arc::clone(&settings) as _;
    world
}

#[tokio::test]
async fn unreadable_rules_are_asked_and_written_as_stated_only_on_confirmation() {
    let world = unreadable_world().await;
    let ran = run_session(
        &world,
        &mut answers(&["yes", "no", "maybe", "no", "yes", "", "yes"]),
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout
            .contains("the default branch main of acme/widgets: its rules cannot be read")
    );
    assert!(ran.stdout.contains(
        "the settings branch mintswarm-settings of acme/settings: its rules cannot be read"
    ));
    assert!(ran.stdout.contains("answer yes or no"));
    assert_eq!(
        loaded(&world.path),
        Some(OwnershipSettings {
            policy: GITHUB,
            default_branch: Some(StatedRules {
                code_owner_review: true,
                dismiss_stale_approvals: false,
            }),
            settings_branch: Some(StatedRules {
                code_owner_review: false,
                dismiss_stale_approvals: true,
            }),
        })
    );

    let world = unreadable_world().await;
    let ran = run_session(&world, &mut answers(&["yes", "no", "no", "yes", "", "no"])).await;
    assert_eq!(ran.code, FAILED);
    assert_eq!(file(&world.path), SETTINGS_TEXT);
    assert_eq!(stored(&world.pool, AcceptedBranch::Default).await, None);
}

#[tokio::test]
async fn with_recorded_states_a_confirmed_run_writes_the_block_and_keeps_every_state() {
    for (script, written) in [
        (&["reviewed", "no", "yes"][..], true),
        (&["reviewed", "no", "no"][..], false),
    ] {
        let repo = repo();
        repo.line(Some(&c(1)), &[c(2)])
            .codeowners(&c(2), ".mintswarm/config.yaml @carol\n")
            .role("carol", RepoRole::Write)
            .head(MAIN, &c(2));
        let world = world_with(repo).await;
        let default = state(AcceptedBranch::Default, &c(1), GITHUB);
        let settings = state(AcceptedBranch::Settings, &c(1), GITHUB);
        seed(&world.pool, &[default.clone(), settings.clone()]).await;

        let ran = run_session(&world, &mut answers(script)).await;
        assert!(ran.stdout.contains(&format!(
            "config owners of .mintswarm/config.yaml at {}: bob\n",
            c(1).0
        )));
        assert!(!ran.stdout.contains("carol"), "{}", ran.stdout);
        assert_eq!(
            stored(&world.pool, AcceptedBranch::Default).await,
            Some(default)
        );
        assert_eq!(
            stored(&world.pool, AcceptedBranch::Settings).await,
            Some(settings)
        );
        if written {
            assert_eq!(ran.code, 0, "{}", ran.stderr);
            assert_eq!(
                loaded(&world.path),
                Some(OwnershipSettings {
                    policy: REVIEWED,
                    default_branch: None,
                    settings_branch: None,
                })
            );
        } else {
            assert_eq!(ran.code, FAILED);
            assert_eq!(file(&world.path), SETTINGS_TEXT);
        }
    }
}

#[tokio::test]
async fn the_bypass_prompt_is_asked_under_reviewed_alone() {
    let world = fresh().await;
    let ran = run_session(&world, &mut answers(&["github", "yes"])).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(!ran.stdout.contains("bypass_by_owner"), "{}", ran.stdout);

    let world = fresh().await;
    let ran = run_session(&world, &mut answers(&["reviewed", "yes", "yes"])).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout
            .contains("bypass_by_owner: may an owner's own change")
    );
    assert_eq!(
        loaded(&world.path).map(|ownership| ownership.policy),
        Some(AcceptancePolicy {
            changes: OwnershipChanges::Reviewed,
            bypass_by_owner: true,
        })
    );
}

#[tokio::test]
async fn the_record_step_never_overwrites_a_state_recorded_meanwhile() {
    let (_db, pool) = database().await;
    let earlier = state(AcceptedBranch::Default, &c(9), REVIEWED);
    seed(&pool, std::slice::from_ref(&earlier)).await;
    let mut ours = state(AcceptedBranch::Default, &c(1), GITHUB);
    ours.origin = AcceptanceOrigin::Onboarding {
        operator: OPERATOR.to_owned(),
    };
    assert_eq!(
        record(&pool, &ours).await,
        Ok(Recorded::Present(earlier.clone()))
    );
    assert_eq!(stored(&pool, AcceptedBranch::Default).await, Some(earlier));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_recorded_during_the_prompts_makes_the_run_write_nothing() {
    let world = fresh().await;
    let earlier = state(AcceptedBranch::Default, &c(7), REVIEWED);
    let pool = world.pool.clone();
    let seeded = earlier.clone();
    let mut stdin = Hooked::new(&["", "yes"], 1, move || {
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(seed(&pool, &[seeded]));
        });
    });
    let ran = run_session(&world, &mut stdin).await;
    assert_eq!(ran.code, FAILED);
    assert!(
        ran.stderr
            .contains("an accepted state was recorded meanwhile"),
        "{}",
        ran.stderr
    );
    assert_eq!(file(&world.path), SETTINGS_TEXT);
    assert_eq!(
        stored(&world.pool, AcceptedBranch::Default).await,
        Some(earlier)
    );
}

/// Checks that the row recorded without the block holds `REVIEWED`, and that the recompute,
/// with no `installation.ownership`, moves it under that policy: a CODEOWNERS change with no
/// owner's review becomes drift, where `github` would accept it.
async fn assert_the_row_holds_the_policy(world: &World) {
    let row = stored(&world.pool, AcceptedBranch::Default)
        .await
        .expect("the state is recorded");
    assert_eq!(row.commit, c(1));
    assert_eq!(row.policy, REVIEWED);
    world
        .repo
        .line(Some(&c(1)), &[c(2)])
        .codeowners(&c(2), ".mintswarm/config.yaml @mallory\n")
        .head(MAIN, &c(2));
    recompute(
        &world.pool,
        &world.reads,
        &world.placement,
        None,
        &DefaultNames::default(),
    )
    .await
    .expect("the recompute runs");
    let row = stored(&world.pool, AcceptedBranch::Default)
        .await
        .expect("the state stays");
    assert_eq!(row.commit, c(1));
    assert_eq!(row.drift, Some(c(2)));
}

#[tokio::test]
async fn a_failed_write_after_the_record_prints_the_block_to_add_by_hand() {
    let world = fresh().await;
    let name = world
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let temporary = world
        .path
        .with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    std::fs::write(&temporary, "in the way").expect("the temporary file is made");

    let ran = run_session(&world, &mut answers(&["reviewed", "no", "yes"])).await;
    assert_eq!(ran.code, FAILED);
    assert_eq!(file(&world.path), SETTINGS_TEXT);
    let block = ownership_yaml(&OwnershipSettings {
        policy: REVIEWED,
        default_branch: None,
        settings_branch: None,
    });
    assert!(
        ran.stdout.ends_with(&format!(
            "add this block to {} by hand:\n{block}",
            world.path.display()
        )),
        "{}",
        ran.stdout
    );
    assert!(ran.stderr.starts_with(&format!(
        "mintswarm-server setup ownership: cannot write {}: ",
        world.path.display()
    )));
    assert_the_row_holds_the_policy(&world).await;
}

#[tokio::test]
async fn a_file_changed_during_the_prompts_is_left_as_the_operator_wrote_it() {
    let world = fresh().await;
    let rewrite = format!("{SETTINGS_TEXT}# changed meanwhile\n");
    let (path, written) = (world.path.clone(), rewrite.clone());
    let mut stdin = Hooked::new(&["reviewed", "no", "yes"], 2, move || {
        std::fs::write(&path, written).expect("the settings are rewritten");
    });
    let ran = run_session(&world, &mut stdin).await;
    assert_eq!(ran.code, FAILED);
    assert_eq!(file(&world.path), rewrite);
    let block = ownership_yaml(&OwnershipSettings {
        policy: REVIEWED,
        default_branch: None,
        settings_branch: None,
    });
    assert!(
        ran.stdout.ends_with(&format!(
            "add this block to {} by hand:\n{block}",
            world.path.display()
        )),
        "{}",
        ran.stdout
    );
    assert!(
        ran.stderr.contains("it changed since it was read"),
        "{}",
        ran.stderr
    );
    assert_eq!(stored(&world.pool, AcceptedBranch::Default).await, None);
    assert_eq!(stored(&world.pool, AcceptedBranch::Settings).await, None);
}

#[tokio::test]
async fn a_symlinked_settings_file_stays_a_symlink_and_its_target_gains_the_block() {
    let mut world = fresh().await;
    let links = TempDir::new().expect("a temporary directory");
    let link = links.path().join("mintswarm.yaml");
    std::os::unix::fs::symlink(&world.path, &link).expect("the symlink is made");

    let resolved = resolve(&link, key_only).expect("the settings resolve");
    assert_eq!(resolved.path, world.path, "the target's canonical path");
    assert_ne!(resolved.path, link);
    assert_eq!(resolved.text, SETTINGS_TEXT);
    assert_eq!(resolved.placement, world.placement);
    world.text = resolved.text;
    world.path = resolved.path;

    let ran = run_session(&world, &mut answers(&["", "yes"])).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        std::fs::symlink_metadata(&link)
            .expect("the link is there")
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        loaded(&link).map(|ownership| ownership.policy),
        Some(GITHUB)
    );
    assert!(file(&world.path).contains("  ownership:\n    changes: github\n"));
}
