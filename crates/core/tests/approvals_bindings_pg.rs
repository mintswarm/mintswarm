//! The approval path into a real `PgBlobs`: the fixture approval of
//! `mintswarm_rules::test_fixtures::approval_record`, evaluated on `FakeTracker`, puts one row per
//! listed artefact into `mintswarm.blobs`, holding its canonical bytes under its sha256, and posts
//! the fixture record; a changed byte stores no row, and a put the store refuses is answered.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    AWAITING_APPROVAL, Action, ActionTable, ActionTrust, PLAN_APPROVED, People, REQUIRED_OPTIONS,
    StateOption, StateSettings, StatusMode, Trust,
};
use mintswarm_core::approvals::evaluate::evaluate;
use mintswarm_core::approvals::trigger::ApprovalCause;
use mintswarm_core::blob::PgBlobs;
use mintswarm_core::migrations;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::{FakeTracker, FakeWrite};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Artifact, Comment, Issue, IssueType, Login, RepoRole};
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::bindings;
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{self, Decided, Marker, PENDING_DECISION};
use mintswarm_rules::test_fixtures::approval_record as fixture;
use serde_json::Value;
use tokio_postgres::{Client, NoTls};

const BOT: &str = "bee[bot]";

/// A pool on `db`. A checkout waits at most 5 seconds, so a lost permit fails instead of
/// hanging.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A fresh database with the embedded tree applied.
async fn database() -> TestDatabase {
    pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0
}

/// A plain connection to `db`, for checks.
async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// Every row of `mintswarm.blobs`, by digest.
async fn rows(admin: &Client) -> Vec<(String, Vec<u8>)> {
    admin
        .query(
            "SELECT sha256, content FROM mintswarm.blobs ORDER BY sha256",
            &[],
        )
        .await
        .expect("the blobs table reads")
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn settings() -> Settings {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    Settings {
        repository: fixture::REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(fixture::APPROVER.to_owned())],
            ..Trust::default()
        }
        .into(),
        state: StateSettings {
            source: field_source(),
            status: StatusMode::Off,
            options: REQUIRED_OPTIONS
                .iter()
                .chain(&[PLAN_APPROVED])
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        },
        actions: ActionTable::default().with(Action::ApprovePlan, owner),
        commands_since: None,
        sources: Default::default(),
    }
}

fn comment_url(id: u64) -> String {
    format!(
        "https://github.com/{}/issues/{}#issuecomment-{id}",
        fixture::REPO,
        fixture::ISSUE
    )
}

fn comment(id: u64, login: &str, time: &str, url: String, body: &str) -> Comment {
    Comment {
        id,
        author: Login(login.to_owned()),
        author_is_bot: login.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: time.to_owned(),
        updated_at: time.to_owned(),
        url,
    }
}

/// The fixture approval, its analysis served as `analysis`.
fn world(analysis: &str) -> FakeTracker {
    let issue = IssueNumber(fixture::ISSUE);
    let fake = FakeTracker::new(Login(BOT.to_owned())).with_own_logins(vec![Login(BOT.to_owned())]);
    fake.add_issue(Issue {
        number: issue.clone(),
        title: "Issue".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login(fixture::APPROVER.to_owned()),
        author_is_bot: false,
        url: format!(
            "https://github.com/{}/issues/{}",
            fixture::REPO,
            fixture::ISSUE
        ),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.put_field(&issue, field_source(), AWAITING_APPROVAL);
    fake.set_role(Login(fixture::APPROVER.to_owned()), RepoRole::Write);
    fake.add_comment(
        &issue,
        comment(
            fixture::PACKAGE_ID,
            BOT,
            fixture::PACKAGE_TIME,
            fixture::PACKAGE_URL.to_owned(),
            fixture::PACKAGE,
        ),
    );
    fake.add_comment(
        &issue,
        comment(
            fixture::COMMAND_ID,
            fixture::APPROVER,
            fixture::TIME,
            comment_url(fixture::COMMAND_ID),
            fixture::COMMAND,
        ),
    );
    fake.add_comment(
        &issue,
        comment(
            fixture::SHADOW_ID,
            BOT,
            "2026-12-08T08:00:00Z",
            comment_url(fixture::SHADOW_ID),
            &format!("## Shadow record\n\n{PENDING_DECISION}\n"),
        ),
    );
    for (number, body) in [
        (fixture::PLAN_NUMBER, fixture::PLAN),
        (fixture::ANALYSIS_NUMBER, analysis),
        (fixture::DECISION_NUMBER, fixture::DECISION),
    ] {
        fake.add_artifact(
            &issue,
            number,
            Artifact {
                name: format!("artefact {number}"),
                body: body.to_owned(),
            },
        );
    }
    fake
}

async fn run(fake: &FakeTracker, blobs: &PgBlobs) -> Value {
    evaluate(
        fake,
        blobs,
        &settings(),
        None,
        IssueNumber(fixture::ISSUE),
        ApprovalCause::Triggered,
        None,
    )
    .await
}

/// The bodies posted, decision records and answers alike, in order.
fn posts(fake: &FakeTracker) -> Vec<String> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::PostComment { body, .. } => Some(body),
            _ => None,
        })
        .collect()
}

/// That `body` is the fixture's record in everything code reads: its markers, its decision line
/// and what it binds. Its wording is not compared.
fn assert_fixture_record(body: &str) {
    assert_eq!(decision::read(body), decision::read(fixture::RECORD));
    assert!(
        matches!(decision::decision_line(body), Decided::Read(_)),
        "{body}"
    );
    assert_eq!(
        decision::decision_line(body),
        decision::decision_line(fixture::RECORD)
    );
    assert!(decision::bound(body).is_some(), "{body}");
    assert_eq!(decision::bound(body), decision::bound(fixture::RECORD));
}

#[tokio::test]
async fn an_approval_stores_its_rows_in_pg_blobs() {
    let db = database().await;
    let admin = admin(&db).await;
    let blobs = PgBlobs::new(pool_on(&db));
    let fake = world(fixture::ANALYSIS);
    let line = run(&fake, &blobs).await;
    assert_eq!(line["outcome"], "judged", "{line}");
    let posts = posts(&fake);
    assert_eq!(posts.len(), 1, "{line}");
    assert_fixture_record(&posts[0]);

    let entries = bindings(fixture::PACKAGE).expect("the fixture's list reads");
    let mut expected: Vec<(String, Vec<u8>)> =
        [fixture::PLAN, fixture::ANALYSIS, fixture::DECISION]
            .into_iter()
            .map(|body| {
                let bytes = canonical(body).into_bytes();
                (digest(&bytes), bytes)
            })
            .collect();
    expected.sort();
    assert_eq!(rows(&admin).await, expected);
    for entry in &entries {
        assert!(expected.iter().any(|(sha256, _)| *sha256 == entry.sha256));
    }
}

#[tokio::test]
async fn a_changed_byte_stores_no_row_in_pg_blobs() {
    let db = database().await;
    let admin = admin(&db).await;
    let blobs = PgBlobs::new(pool_on(&db));
    let fake = world(&fixture::ANALYSIS.replace("One", "Two"));
    let line = run(&fake, &blobs).await;
    assert_eq!(line["judged"][0]["check"], 12, "{line}");
    let posts = posts(&fake);
    assert_eq!(posts.len(), 1, "{line}");
    assert_eq!(
        decision::read(&posts[0]),
        Some(Marker::Answer(fixture::COMMAND_ID))
    );
    assert!(rows(&admin).await.is_empty());
}

#[tokio::test]
async fn a_refused_pg_put_is_answered() {
    let db = database().await;
    let admin = admin(&db).await;
    let blobs = PgBlobs::with_limit(pool_on(&db), 8);
    let fake = world(fixture::ANALYSIS);
    let line = run(&fake, &blobs).await;
    assert_eq!(line["retry"], false, "{line}");
    let posts = posts(&fake);
    assert_eq!(posts.len(), 1, "{line}");
    assert_eq!(
        decision::read(&posts[0]),
        Some(Marker::Answer(fixture::COMMAND_ID))
    );
    assert!(rows(&admin).await.is_empty());
}
