//! `mintswarm-server cla` against a migrated database: inserts that keep the rows already there,
//! the one-time evidence URL, the rows `cla record` prints and the shapes `cla rows` prints.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::io::Write;
use std::num::NonZeroU64;

use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::cla::{
    ClaCheckOutput, ClaCommitSeen, ClaCommitsSeen, ClaNewSignature, ClaNewSignatures,
};
use mintswarm_domain::data_kinds::{ClaSignatureSource, ClaSignaturesData, ClaStatusData};
use mintswarm_domain::tracker::Login;
use mintswarm_server::cla::{Request, Rows, run};
use tempfile::NamedTempFile;
use tokio_postgres::{Client, NoTls};

/// The repository the tests' project holds, spelt as the project spells it.
const REPO: &str = "acme/widgets";

/// A migrated database with one project holding [`REPO`] on GitHub, and an admin connection.
async fn setup() -> (TestDatabase, Client) {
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
        .batch_execute(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('p', 'p', 1, 1); \
             INSERT INTO mintswarm.project_repositories (project_id, repo_key, host, repository) \
             VALUES ('p', 'acme--widgets', 'github', 'acme/widgets');",
        )
        .await
        .expect("the project is stored");
    (db, admin)
}

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// Runs `request` on `db`.
async fn cla(db: &TestDatabase, request: Request) -> Ran {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(&request, db.config(), &mut stdout, &mut stderr).await;
    Ran {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
    }
}

/// Runs `request` on `db` and gives its stdout, which it must have exited 0 with.
async fn cla_ok(db: &TestDatabase, request: Request) -> String {
    let ran = cla(db, request).await;
    assert_eq!(ran.code, 0, "the run succeeds: {}", ran.stderr);
    assert!(ran.stderr.is_empty(), "{}", ran.stderr);
    ran.stdout
}

/// A file holding `text`.
fn file(text: &str) -> NamedTempFile {
    let mut file = NamedTempFile::new().expect("a temporary file");
    file.write_all(text.as_bytes())
        .expect("the file is written");
    file
}

/// A signature of `user_id` on CLA version 1, with `tag` in its login, URL and sha256.
fn signature(user_id: u64, tag: &str) -> ClaNewSignature {
    ClaNewSignature {
        user_id: NonZeroU64::new(user_id).expect("a non-zero id"),
        login: Login(format!("user-{user_id}-{tag}")),
        version: "1".to_owned(),
        source: ClaSignatureSource::Comment,
        comment_id: Some(NonZeroU64::new(1000 + user_id).expect("a non-zero id")),
        url: format!("https://github.com/acme/widgets/pull/1#issuecomment-{user_id}-{tag}"),
        sha256: format!("{tag:0>64}"),
        editor_login: Login(format!("user-{user_id}-{tag}")),
        edited_at: "2026-12-01T10:00:00Z".to_owned(),
    }
}

/// What `tool cla check` prints with `signatures` and the commits `shas`, as it prints it.
fn check_output(signatures: Vec<ClaNewSignature>, shas: &[&str]) -> NamedTempFile {
    let output = ClaCheckOutput {
        cla_status: ClaStatusData {
            version: "1".to_owned(),
            head: "f".repeat(40),
            complete: false,
            signers: Vec::new(),
        },
        signatures: ClaNewSignatures { signatures },
        commits: ClaCommitsSeen {
            commits: shas
                .iter()
                .map(|sha| ClaCommitSeen {
                    sha: (*sha).to_owned(),
                    first_seen_at: "2020-01-01T00:00:00Z".to_owned(),
                })
                .collect(),
        },
    };
    file(&serde_json::to_string_pretty(&output).expect("the output serialises"))
}

/// Runs `cla record` for pull request `pr` with the tool output in `from`, and gives the rows
/// it printed.
async fn record(db: &TestDatabase, pr: u64, from: &NamedTempFile) -> ClaSignaturesData {
    let stdout = cla_ok(
        db,
        Request::Record {
            repo: REPO.to_owned(),
            pr,
            from: from.path().to_owned(),
        },
    )
    .await;
    serde_json::from_str(&stdout).expect("record prints cla_signatures")
}

/// Runs `cla mark-evidence` on `rows` with `url`.
async fn mark(db: &TestDatabase, rows: &ClaSignaturesData, url: &str) {
    let from = file(&serde_json::to_string(rows).expect("the rows serialise"));
    let stdout = cla_ok(
        db,
        Request::MarkEvidence {
            repo: REPO.to_owned(),
            from: from.path().to_owned(),
            url: url.to_owned(),
        },
    )
    .await;
    assert_eq!(stdout, "", "mark-evidence prints nothing");
}

/// What `cla rows` prints for pull request `pr`.
async fn rows(db: &TestDatabase, pr: u64, rows: Rows) -> String {
    cla_ok(
        db,
        Request::Rows {
            repo: REPO.to_owned(),
            pr,
            rows,
        },
    )
    .await
}

/// The project's signatures, as `cla rows signatures` prints them.
async fn signatures(db: &TestDatabase) -> ClaSignaturesData {
    serde_json::from_str(&rows(db, 1, Rows::Signatures).await)
        .expect("rows signatures prints cla_signatures")
}

/// Pull request `pr`'s commits, as `cla rows commits` prints them.
async fn commits(db: &TestDatabase, pr: u64) -> ClaCommitsSeen {
    serde_json::from_str(&rows(db, pr, Rows::Commits).await)
        .expect("rows commits prints ClaCommitsSeen")
}

/// The user ids of `rows`, in order.
fn ids(rows: &ClaSignaturesData) -> Vec<u64> {
    rows.signatures
        .iter()
        .map(|row| row.user_id.get())
        .collect()
}

/// Whether `time` is UTC `YYYY-MM-DDTHH:MM:SSZ` text.
fn is_utc_second(time: &str) -> bool {
    let bytes = time.as_bytes();
    bytes.len() == 20
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'Z'
        && bytes
            .iter()
            .enumerate()
            .all(|(at, byte)| [4, 7, 10, 13, 16, 19].contains(&at) || byte.is_ascii_digit())
}

#[tokio::test]
async fn a_second_signature_insert_leaves_the_row_unchanged() {
    let (db, admin) = setup().await;
    record(&db, 1, &check_output(vec![signature(7, "first")], &[])).await;
    admin
        .execute(
            "UPDATE mintswarm.cla_signature SET recorded_at = recorded_at - interval '1 hour'",
            &[],
        )
        .await
        .expect("the row is backdated");
    let before = signatures(&db).await;
    assert_eq!(ids(&before), [7]);
    record(&db, 1, &check_output(vec![signature(7, "second")], &[])).await;
    let after = signatures(&db).await;
    assert_eq!(after, before, "the row keeps its first values and time");
    assert_eq!(after.signatures[0].login.0, "user-7-first");
}

#[tokio::test]
async fn evidence_url_is_set_once() {
    let (db, admin) = setup().await;
    let unmarked = record(&db, 1, &check_output(vec![signature(7, "a")], &[])).await;
    assert_eq!(ids(&unmarked), [7]);
    mark(&db, &unmarked, "https://example.test/a").await;
    mark(&db, &unmarked, "https://example.test/b").await;
    let url: Option<String> = admin
        .query_one(
            "SELECT evidence_url FROM mintswarm.cla_signature WHERE user_id = 7",
            &[],
        )
        .await
        .expect("the row is read")
        .get(0);
    assert_eq!(url.as_deref(), Some("https://example.test/a"));
    let again = record(&db, 1, &check_output(Vec::new(), &[])).await;
    assert_eq!(
        ids(&again),
        Vec::<u64>::new(),
        "a marked row is not printed"
    );
}

#[tokio::test]
async fn record_prints_the_unmarked_rows_of_the_pr() {
    let (db, _admin) = setup().await;
    // An earlier run leaves one row unmarked and one marked.
    let first = record(
        &db,
        1,
        &check_output(vec![signature(1, "left"), signature(2, "marked")], &[]),
    )
    .await;
    assert_eq!(ids(&first), [1, 2]);
    let marked = ClaSignaturesData {
        signatures: first
            .signatures
            .iter()
            .filter(|row| row.user_id.get() == 2)
            .cloned()
            .collect(),
    };
    mark(&db, &marked, "https://example.test/evidence").await;
    // A row on another pull request.
    record(&db, 2, &check_output(vec![signature(3, "other")], &[])).await;

    let printed = record(&db, 1, &check_output(vec![signature(4, "new")], &[])).await;
    assert_eq!(ids(&printed), [1, 4], "the left-over row and the new one");
    let new = &printed.signatures[1];
    let given = signature(4, "new");
    assert_eq!(
        (
            &new.login,
            new.version.as_str(),
            new.source,
            new.url.as_str(),
            new.sha256.as_str(),
            new.edited_at.as_str(),
        ),
        (
            &given.login,
            given.version.as_str(),
            given.source,
            given.url.as_str(),
            given.sha256.as_str(),
            given.edited_at.as_str(),
        )
    );
    assert_eq!(printed.signatures[0], first.signatures[0]);
}

#[tokio::test]
async fn record_inserts_each_commit_once() {
    let (db, admin) = setup().await;
    record(&db, 1, &check_output(Vec::new(), &["c1", "c2"])).await;
    let first = commits(&db, 1).await;
    assert_eq!(first.commits.len(), 2);
    admin
        .execute(
            "UPDATE mintswarm.cla_commit SET first_seen_at = first_seen_at - interval '1 hour'",
            &[],
        )
        .await
        .expect("the rows are backdated");
    let backdated = commits(&db, 1).await;
    let seen_at = |seen: &ClaCommitsSeen, sha: &str| {
        seen.commits
            .iter()
            .find(|commit| commit.sha == sha)
            .map(|commit| commit.first_seen_at.clone())
            .unwrap_or_else(|| panic!("{sha} has a row"))
    };
    record(&db, 1, &check_output(Vec::new(), &["c2", "c3"])).await;
    let after = commits(&db, 1).await;
    let mut shas: Vec<&str> = after
        .commits
        .iter()
        .map(|commit| commit.sha.as_str())
        .collect();
    shas.sort_unstable();
    assert_eq!(shas, ["c1", "c2", "c3"]);
    assert_eq!(seen_at(&after, "c2"), seen_at(&backdated, "c2"));
    assert_ne!(seen_at(&after, "c2"), seen_at(&first, "c2"));
    assert_eq!(commits(&db, 2).await.commits, [], "another PR has none");
}

#[tokio::test]
async fn rows_prints_the_shapes_cla_tool_reads() {
    let (db, _admin) = setup().await;
    record(&db, 1, &check_output(vec![signature(7, "a")], &["c1"])).await;

    let signatures: ClaSignaturesData = serde_json::from_str(&rows(&db, 1, Rows::Signatures).await)
        .expect("rows signatures prints cla_signatures");
    let [row] = signatures.signatures.as_slice() else {
        panic!("one signature: {signatures:?}");
    };
    let given = signature(7, "a");
    assert_eq!(
        (
            &row.login,
            row.user_id,
            row.version.as_str(),
            row.source,
            row.url.as_str(),
            row.sha256.as_str(),
            row.edited_at.as_str(),
        ),
        (
            &given.login,
            given.user_id,
            given.version.as_str(),
            given.source,
            given.url.as_str(),
            given.sha256.as_str(),
            given.edited_at.as_str(),
        )
    );
    assert!(is_utc_second(&row.recorded_at), "{}", row.recorded_at);

    let commits: ClaCommitsSeen = serde_json::from_str(&rows(&db, 1, Rows::Commits).await)
        .expect("rows commits prints ClaCommitsSeen");
    let [commit] = commits.commits.as_slice() else {
        panic!("one commit: {commits:?}");
    };
    assert_eq!(commit.sha, "c1");
    assert!(
        is_utc_second(&commit.first_seen_at),
        "{}",
        commit.first_seen_at
    );
    assert_ne!(
        commit.first_seen_at, "2020-01-01T00:00:00Z",
        "the plane's time, not the tool's"
    );
}
