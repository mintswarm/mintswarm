//! The record options against Postgres: under `--config`, a repository that only a stored
//! `project_trackers` source row names, and that the config's records do not name, refuses
//! `assign`, `release` and `comment` with their refusal class and sends no request; and
//! `token` takes as sources both a source the config names and one only a stored row names.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(feature = "pg-tests")]

mod support;

use std::time::Duration;

use mintswarm_core::migrations;
use mintswarm_core::mint::MintSource;
use mintswarm_core::mint::Role;
use mintswarm_core::testing::pg;
use mintswarm_domain::tracker::AssignmentReason;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_server::records::RecordArgs;
use mintswarm_server::{assign, comment, token};
use support::{Home, put_plane_config, script_mint};
use tokio_postgres::NoTls;

/// The repository the config names as tracking.
const OWN: &str = "octo/widgets";
/// The repository only the store names, as a source.
const UPSTREAM: &str = "up/widgets";

/// `config` as a libpq key-value connection string.
fn connection_string(config: &tokio_postgres::Config) -> String {
    use tokio_postgres::config::Host;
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

fn source(home: &Home, server: &Responder) -> MintSource {
    MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    }
}

#[tokio::test]
async fn a_repository_only_a_stored_source_row_names_is_refused_under_config() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('other', 'other', 1, 1); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('other', 'upstream', 'github', '{UPSTREAM}', 'source', 'default');"
        ))
        .await
        .expect("the rows are stored");
    let home = Home::new();
    home.put_keeper();
    let url = format!("{:?}", connection_string(db.config()));
    let records = || RecordArgs {
        config: Some(put_plane_config(home.path(), OWN, &url)),
        project_setup: None,
    };

    for action in [assign::Action::Assign, assign::Action::Release] {
        let server = Responder::start().await;
        let request = assign::Request {
            repo: UPSTREAM.to_owned(),
            issue: 7,
            reason: AssignmentReason::NeedsInput,
            base: None,
            records: records(),
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = assign::run(
            action,
            &request,
            &source(&home, &server),
            |_: &str| None,
            home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        let stderr = String::from_utf8(stderr).expect("stderr is UTF-8");
        assert_eq!(code, assign::REFUSED, "{}: {stderr:?}", action.name());
        assert!(stderr.contains("`upstream`"), "{stderr:?}");
        assert!(server.requests().is_empty(), "{:?}", server.requests());
    }

    let body_file = home.path().join("body.md");
    std::fs::write(&body_file, "A note.\n").expect("the body is written");
    for (key, external) in [(None, false), (Some("cla".to_owned()), false), (None, true)] {
        let server = Responder::start().await;
        let request = comment::Request {
            repo: UPSTREAM.to_owned(),
            issue: 7,
            body_file: body_file.clone(),
            marker: None,
            key,
            external,
            records: records(),
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = comment::run(
            &request,
            &source(&home, &server),
            |_: &str| None,
            home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        let stderr = String::from_utf8(stderr).expect("stderr is UTF-8");
        assert_eq!(code, comment::REFUSED, "{stderr:?}");
        assert!(stderr.contains("`upstream`"), "{stderr:?}");
        assert!(server.requests().is_empty(), "{:?}", server.requests());
    }
}

#[tokio::test]
async fn token_under_config_takes_the_configs_and_the_stores_sources() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('other', 'other', 1, 1); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('other', 'upstream', 'github', '{UPSTREAM}', 'source', 'default');"
        ))
        .await
        .expect("the rows are stored");
    let home = Home::new();
    let url = format!("{:?}", connection_string(db.config()));
    // The config names `cfg/source` as a source of its one project.
    let config = put_plane_config(home.path(), OWN, &url);
    let text = std::fs::read_to_string(&config).expect("the config is read");
    let text = text.replacen(
        "    locations:\n",
        "      - tracker_key: cfgsource\n        repo: cfg/source\n        mapping: default\n        \
         role: source\n        target: octo--widgets\n    locations:\n",
        1,
    );
    std::fs::write(&config, text).expect("the config is written");
    let mint = async |repo: &str, permissions: &str| {
        let server = Responder::start().await;
        script_mint(&server, "ghs_r3cordT0kenV4lue");
        let request = token::Request {
            role: Role::Bee,
            repo: repo.to_owned(),
            permissions: permissions.to_owned(),
            records: RecordArgs {
                config: Some(config.clone()),
                project_setup: None,
            },
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = token::run(
            &request,
            &source(&home, &server),
            |_: &str| None,
            home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        (
            code,
            String::from_utf8(stdout).expect("stdout is UTF-8"),
            String::from_utf8(stderr).expect("stderr is UTF-8"),
            server.requests(),
        )
    };
    for repo in ["cfg/source", UPSTREAM] {
        let (code, stdout, stderr, requests) = mint(repo, r#"{"issues":"write"}"#).await;
        assert_eq!(code, token::REFUSED, "{repo}: {stderr:?}");
        assert_eq!(stdout, "", "{repo}");
        assert!(requests.is_empty(), "{repo}: {requests:?}");
        let (code, stdout, stderr, requests) =
            mint(repo, r#"{"issues":"read","metadata":"read"}"#).await;
        assert_eq!(code, 0, "{repo}: {stderr:?}");
        assert_eq!(stdout, "ghs_r3cordT0kenV4lue\n", "{repo}");
        let body: serde_json::Value =
            serde_json::from_str(&requests[1].body).expect("the mint body is JSON");
        assert_eq!(
            body["permissions"],
            serde_json::json!({"issues": "read", "metadata": "read"}),
            "{repo}"
        );
    }
}
