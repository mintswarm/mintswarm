//! `mintswarm-server project fields check` and `status` against a Postgres database and a fake
//! GitHub: the field roles' records of a passing and a failing check, a role that is `off`, the
//! rows `status` prints, and the settings-location checks: CODEOWNERS, the ruleset code-owner
//! review, the fork warnings for settings and definitions and the roles each tracker serves, with the keeper's key in the test
//! SecretStore and none of it in the output.

#![cfg(feature = "pg-tests")]

#[path = "project_fields/fake.rs"]
mod fake;
mod support;

use fake::{
    Fake, ORG, PRIORITIES, REPO, SIZES, TRACKER, TRACKING, mapping, priority_entry, put_settings,
    run_in, size_entry, widgets,
};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::field_maps::{FieldMapKey, MapState as FieldMapState, PgFieldMaps};
use mintswarm_core::testing::pg;
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::field::FieldFinding;
use mintswarm_domain::ids::{ProjectId, TrackerKey};
use mintswarm_domain::role::SizeRole;
use serde_json::{Value, json};
use support::{KEEPER_ENTRY, apps_yaml, assert_no_leak, pem_body, private_key, windows};
use tempfile::TempDir;
use tokio_postgres::Config;
use tokio_postgres::config::Host;

/// The SecretStore key the commands are given: the base64 of 32 bytes.
const SECRET_STORE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// `config` as a key-value connection string, every value quoted.
fn connection_string(config: &Config) -> String {
    let quote = |value: &str| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"));
    let mut parts = Vec::new();
    for host in config.get_hosts() {
        let host = match host {
            Host::Tcp(name) => name.clone(),
            Host::Unix(path) => path.display().to_string(),
        };
        parts.push(format!("host={}", quote(&host)));
    }
    for port in config.get_ports() {
        parts.push(format!("port={port}"));
    }
    if let Some(user) = config.get_user() {
        parts.push(format!("user={}", quote(user)));
    }
    if let Some(password) = config.get_password() {
        let password = std::str::from_utf8(password).expect("a UTF-8 password");
        parts.push(format!("password={}", quote(password)));
    }
    if let Some(dbname) = config.get_dbname() {
        parts.push(format!("dbname={}", quote(dbname)));
    }
    parts.join(" ")
}

/// A ruleset rule requiring code-owner review, or not.
fn review_rule(code_owners: bool) -> Value {
    json!({
        "type": "pull_request",
        "parameters": {
            "required_approving_review_count": 1,
            "dismiss_stale_reviews_on_push": true,
            "require_code_owner_review": code_owners,
            "require_last_push_approval": false,
            "required_review_thread_resolution": false
        },
        "ruleset_id": 7,
        "ruleset_source_type": "Repository",
        "ruleset_source": REPO
    })
}

/// A migrated database, a fake GitHub serving the project with both field roles in field mode
/// and code-owner review required, the organisation's fields with every mapped option, and a
/// directory with the settings, whose `extra` keys follow, and the token file.
struct World {
    db: pg::TestDatabase,
    fake: Fake,
    dir: TempDir,
}

impl World {
    async fn new(settings_ref: &str, extra: &str) -> Self {
        let db = pg::database().await.expect("a test database");
        mintswarm_core::plane::migrate(
            db.config(),
            &mintswarm_core::testing::merge_reads::unscripted_floors(),
        )
        .await
        .expect("the test database is migrated");
        let fake = Fake::start();
        let mut repo = widgets(&format!(
            "{TRACKING}{}",
            mapping(&[size_entry("field"), priority_entry("field")])
        ));
        repo.rules = vec![review_rule(true)];
        fake.repo(REPO, repo);
        let mut sizes: Vec<&str> = SIZES.to_vec();
        sizes.extend(["Low", "Medium", "High"]);
        fake.field(ORG, "Effort", &sizes);
        fake.field(ORG, "Priority", &PRIORITIES);
        let dir = TempDir::new().expect("a temporary directory");
        let url = connection_string(db.config()).replace('"', "\\\"");
        put_settings(dir.path(), &url, settings_ref, extra);
        // The project's row, as serve's reconciliation of the settings writes it.
        let admin = mintswarm_core::plane::open_pool(db.config())
            .expect("a pool")
            .get()
            .await
            .expect("a connection");
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ('widgets', 'widgets', 1, 1)",
                &[],
            )
            .await
            .expect("the project row is written");
        drop(admin);
        Self { db, fake, dir }
    }

    /// Runs `project fields <command> widgets` with `args`, the SecretStore key given.
    fn run(&self, command: &str, args: &[&str]) -> (Option<i32>, String, String) {
        let mut all = vec!["project", "fields", command, "widgets"];
        all.extend_from_slice(args);
        all.extend_from_slice(&["--config", "mintswarm.yaml"]);
        run_in(
            self.dir.path(),
            &all,
            &[("MINTSWARM_SECRET_STORE_KEY", SECRET_STORE_KEY)],
        )
    }

    fn check(&self) -> (Option<i32>, String, String) {
        self.run(
            "check",
            &[
                "--tracker",
                TRACKER,
                "--token-file",
                "operator-token",
                "--github-api",
                self.fake.url(),
            ],
        )
    }

    fn status(&self) -> (Option<i32>, String, String) {
        self.run("status", &[])
    }

    /// The size role's row.
    async fn size_row(&self) -> Option<mintswarm_core::field_maps::FieldMapRow> {
        let pool = mintswarm_core::plane::open_pool(self.db.config()).expect("a pool");
        let key = FieldMapKey::of::<SizeRole>(
            ProjectId("widgets".to_owned()),
            TrackerKey::new(TRACKER).expect("a tracker key"),
        );
        PgFieldMaps::new(pool)
            .get(&key, None)
            .await
            .expect("the row reads")
            .0
    }

    /// Adds an active `labels_conflict` on issue 7 to the size role's row, as a passive read
    /// that found two of its labels records it.
    async fn add_labels_conflict(&self) {
        let pool = mintswarm_core::plane::open_pool(self.db.config()).expect("a pool");
        let client = pool.get().await.expect("a connection");
        let entry = json!([{
            "finding": "labels_conflict", "option": null, "issue": 7, "issues": [],
            "since_revision": 1, "reported_at": 1, "opened_at": 1, "cleared_at": null
        }])
        .to_string();
        let changed = client
            .execute(
                "UPDATE mintswarm.field_maps SET drift = drift || $1::text::jsonb \
                 WHERE project_id = 'widgets' AND role = 'size'",
                &[&entry],
            )
            .await
            .expect("the conflict is written");
        assert_eq!(changed, 1);
    }

    /// Writes the keeper's key into the SecretStore, as `secret set` does.
    async fn load_keeper_key(&self) {
        use mintswarm_config::{KeySource, Secret, SecretStoreSettings};
        let settings = SecretStoreSettings {
            key: KeySource::Given(Secret::new(SECRET_STORE_KEY)),
        };
        let store = PgSecretStore::open(
            &settings,
            &mintswarm_github::Tools::default(),
            Err(mintswarm_github::KeyStoreError::NoHome),
        )
        .await
        .expect("a given key opens the store");
        let pool = mintswarm_core::plane::open_pool(self.db.config()).expect("a pool");
        let tx = PgTx::begin(&pool).await.expect("a transaction begins");
        store
            .write(&tx, &SecretRef(KEEPER_ENTRY.to_owned()), private_key())
            .await
            .expect("the entry is written");
        tx.commit().await.expect("the write commits");
    }
}

#[tokio::test]
async fn a_passing_check_sets_ok_and_full_checked_at_and_status_lists_both_roles() {
    let world = World::new("mintswarm-settings", "").await;
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("acme--widgets size ok\n"), "{stdout}");
    assert!(stdout.contains("acme--widgets priority ok\n"), "{stdout}");
    assert!(stdout.contains("ok codeowners\n"), "{stdout}");
    assert!(stdout.contains("ok code_owner_review\n"), "{stdout}");
    assert!(
        stdout.contains("warning roles: the settings name no keeper"),
        "{stdout}"
    );
    assert!(!stdout.contains("warning fork"), "{stdout}");
    let row = world.size_row().await.expect("the size row");
    assert_eq!(row.state, FieldMapState::Ok);
    assert!(row.full_checked_at.is_some());
    assert!(world.fake.writes().is_empty(), "{:?}", world.fake.writes());

    let (code, stdout, stderr) = world.status();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(
        lines[0].starts_with("acme--widgets size ok full_checked_at=2"),
        "{stdout}"
    );
    assert!(
        lines[1].starts_with("acme--widgets priority ok full_checked_at=2"),
        "{stdout}"
    );
}

#[tokio::test]
async fn a_renamed_option_records_missing_unmapped_and_renamed_and_a_pass_clears_them() {
    let world = World::new("mintswarm-settings", "").await;
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");

    world.add_labels_conflict().await;
    world.fake.rename_option(ORG, "Effort", "XL", "Extra large");
    let findings = "acme--widgets size drifted\n  option_missing \"XL\"\n  option_renamed \"XL\"\n  option_unmapped \"Extra large\"\n";
    for round in 0..2 {
        let (code, stdout, stderr) = world.check();
        assert_eq!(code, Some(1), "round {round}: {stdout}{stderr}");
        assert!(stdout.contains(findings), "round {round}: {stdout}");
        assert!(stdout.contains("acme--widgets priority ok\n"), "{stdout}");
    }
    let row = world.size_row().await.expect("the size row");
    assert_eq!(row.state, FieldMapState::Drifted);
    let (code, stdout, stderr) = world.status();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("acme--widgets size drifted full_checked_at=2"),
        "{stdout}"
    );
    for line in [
        "  option_missing \"XL\"\n",
        "  option_renamed \"XL\"\n",
        "  option_unmapped \"Extra large\"\n",
    ] {
        assert!(stdout.contains(line), "{line}: {stdout}");
    }

    world.fake.rename_option(ORG, "Effort", "Extra large", "XL");
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let row = world.size_row().await.expect("the size row");
    assert_eq!(row.state, FieldMapState::Ok);
    let active: Vec<_> = row
        .drift
        .iter()
        .filter(|entry| entry.is_active())
        .map(|entry| entry.finding)
        .collect();
    assert_eq!(active, [FieldFinding::LabelsConflict], "{row:?}");
    let (_, stdout, _) = world.status();
    assert!(!stdout.contains("option_"), "{stdout}");
    assert!(stdout.contains("  labels_conflict #7\n"), "{stdout}");
}

#[tokio::test]
async fn a_role_that_is_off_is_skipped_and_status_says_it_has_no_row() {
    let world = World::new("mintswarm-settings", "").await;
    world.fake.change_repo(REPO, |repo| {
        repo.files.insert(
            "mappings/default.yaml".to_owned(),
            format!(
                "{TRACKING}{}",
                mapping(&[
                    size_entry("field"),
                    "  priority:\n    source: off\n".to_owned(),
                ])
            ),
        );
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("acme--widgets size ok\n"), "{stdout}");
    assert!(
        stdout.contains("acme--widgets priority off, not checked\n"),
        "{stdout}"
    );
    let (_, stdout, _) = world.status();
    assert!(stdout.contains("acme--widgets priority none\n"), "{stdout}");
}

#[tokio::test]
async fn a_missing_or_uncovering_codeowners_is_an_error() {
    let world = World::new("mintswarm-settings", "").await;
    world.fake.change_repo(REPO, |repo| {
        repo.files.remove(".github/CODEOWNERS");
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(stdout.contains("error codeowners: "), "{stdout}");
    assert!(stdout.contains("a code owner's review"), "{stdout}");

    world.fake.change_repo(REPO, |repo| {
        repo.files
            .insert("CODEOWNERS".to_owned(), "/docs/ @acme/writers\n".to_owned());
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains(
            "error codeowners: no CODEOWNERS rule gives settings.yaml, mappings/default.yaml, \
             trust.yaml, repository-settings/acme--widgets.yaml, \
             permissions/<agent>/<capability>/<name>.yaml an owner"
        ),
        "{stdout}"
    );

    world.fake.change_repo(REPO, |repo| {
        repo.files.insert(
            "CODEOWNERS".to_owned(),
            "/settings.yaml @acme/owners\n/trust.yaml @acme/owners\n".to_owned(),
        );
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains(
            "error codeowners: no CODEOWNERS rule gives mappings/default.yaml, \
             repository-settings/acme--widgets.yaml, permissions/<agent>/<capability>/<name>.yaml \
             an owner"
        ),
        "{stdout}"
    );
}

#[tokio::test]
async fn no_ruleset_requiring_code_owner_review_is_an_error_naming_rulesets() {
    let world = World::new("mintswarm-settings", "").await;
    world
        .fake
        .change_repo(REPO, |repo| repo.rules = vec![review_rule(false)]);
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains("error code_owner_review: no ruleset requires code-owner review"),
        "{stdout}"
    );
    assert!(
        stdout.contains("classic branch protection is not read"),
        "{stdout}"
    );
}

#[tokio::test]
async fn settings_on_a_forks_work_branch_give_a_warning_naming_the_parent() {
    let world = World::new("main", "").await;
    world.fake.change_repo(REPO, |repo| {
        repo.parent = Some("upstream/widgets".to_owned());
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(stdout.contains("warning fork: "), "{stdout}");
    assert!(stdout.contains("upstream/widgets"), "{stdout}");
}

#[tokio::test]
async fn definitions_on_a_forks_work_branch_give_a_warning_never_an_error() {
    let world = World::new("mintswarm-settings", "").await;
    world.fake.change_repo(REPO, |repo| {
        repo.parent = Some("upstream/widgets".to_owned());
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    let warning = stdout
        .lines()
        .find(|line| line.starts_with("warning fork_definitions: "))
        .unwrap_or_else(|| panic!("no definitions warning in {stdout}"));
    assert!(warning.contains("upstream/widgets"), "{warning}");
    assert!(
        warning.contains("carries the definitions upstream"),
        "{warning}"
    );
    assert!(!stdout.contains("error "), "{stdout}");
}

#[tokio::test]
async fn a_fork_with_settings_on_another_ref_and_a_non_fork_give_no_fork_warning() {
    let world = World::new("mintswarm-settings", "").await;
    world.fake.change_repo(REPO, |repo| {
        repo.parent = Some("upstream/widgets".to_owned());
    });
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains("warning fork: "), "{stdout}");
    assert!(stdout.contains("warning fork_definitions: "), "{stdout}");

    let world = World::new("main", "").await;
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(!stdout.contains("warning fork"), "{stdout}");
}

#[tokio::test]
async fn the_serves_report_is_printed_with_the_keepers_key_and_no_key_material() {
    let world = World::new("mintswarm-settings", &apps_yaml(false)).await;
    world.load_keeper_key().await;
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(0), "{stdout}{stderr}");
    assert!(
        stdout.contains("serves acme--widgets tracking"),
        "{stdout}{stderr}"
    );
    assert!(stdout.contains("ok roles\n"), "{stdout}");
    let needles = windows(&pem_body(private_key()));
    assert_no_leak("stdout", &stdout, &needles);
    assert_no_leak("stderr", &stderr, &needles);
    assert!(!stdout.contains(fake::OPERATOR_TOKEN), "{stdout}");
    assert!(!stderr.contains(fake::OPERATOR_TOKEN), "{stderr}");
}

#[tokio::test]
async fn a_tracker_that_cannot_serve_its_role_is_an_error() {
    let world = World::new("mintswarm-settings", &apps_yaml(false)).await;
    world.load_keeper_key().await;
    world.fake.change_repo(REPO, |repo| repo.has_issues = false);
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(stdout.contains("error roles: "), "{stdout}");
    assert!(
        stdout.contains("  missing tracking issues_disabled"),
        "{stdout}"
    );
    let needles = windows(&pem_body(private_key()));
    assert_no_leak("stdout", &stdout, &needles);
    assert_no_leak("stderr", &stderr, &needles);
}

#[tokio::test]
async fn a_tracker_the_keepers_installation_does_not_cover_is_an_error() {
    let world = World::new("mintswarm-settings", &apps_yaml(false)).await;
    world.load_keeper_key().await;
    world.fake.change_repo(REPO, |repo| repo.installed = false);
    let (code, stdout, stderr) = world.check();
    assert_eq!(code, Some(1), "{stdout}{stderr}");
    assert!(
        stdout.contains("error roles: tracker acme--widgets cannot serve its record role tracking"),
        "{stdout}"
    );
    assert!(!stdout.contains("ok roles"), "{stdout}");
    let needles = windows(&pem_body(private_key()));
    assert_no_leak("stdout", &stdout, &needles);
    assert_no_leak("stderr", &stderr, &needles);
}
