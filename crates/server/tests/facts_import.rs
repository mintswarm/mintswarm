//! `mintswarm-server facts import` on the two-day fixture under `tests/fixtures/journal/`:
//! journal write order, idempotence, the skipped lines, failures that store nothing, and where the
//! journal is when `--journal` is left out.
//!
//! The tests against a migrated database run only with `--features pg-tests` and a local
//! Postgres or container image; the unreachable-database tests always run.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_core::plane::Config;
use mintswarm_proto::otlp::journal::{DEFAULT_UNDER_HOME, JOURNAL_ENV, NoDirectory};
use mintswarm_server::facts_import::{FAILED, REFUSED, journal_dir, run};

/// The fixture journal: `2026-11-21.jsonl` and `2026-11-22.jsonl`.
fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/journal")
}

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// Runs the import of `journal` into the database `config` names.
async fn import(journal: &Path, config: &Config) -> Ran {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(journal, config, &mut stdout, &mut stderr).await;
    Ran {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
    }
}

/// Asserts that `ran` failed with exit 1, nothing on stdout and one error line on stderr.
fn assert_failed(ran: &Ran) {
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(ran.stdout.is_empty(), "{}", ran.stdout);
    let lines: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(lines.len(), 1, "{}", ran.stderr);
    assert!(
        lines[0].starts_with("mintswarm-server facts import: "),
        "{}",
        lines[0]
    );
    assert!(ran.stderr.ends_with('\n'), "{}", ran.stderr);
}

/// The config of a database nothing listens for: a port bound, then released.
fn unreachable() -> Config {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a free port")
        .port();
    format!("host=127.0.0.1 port={port} user=nobody dbname=none")
        .parse()
        .expect("the config parses")
}

#[tokio::test]
async fn an_unreachable_database_fails() {
    assert_failed(&import(&fixture(), &unreachable()).await);
}

#[tokio::test]
async fn an_unreachable_database_fails_on_an_empty_journal() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    assert_failed(&import(dir.path(), &unreachable()).await);
}

#[test]
fn without_the_flag_the_journal_is_mintswarm_journal() {
    let home = OsStr::new("/home/bee");
    assert_eq!(
        journal_dir(None, Some(OsStr::new("/data/journal")), Some(home)),
        Ok(PathBuf::from("/data/journal"))
    );
    assert_eq!(
        journal_dir(None, None, Some(home)),
        Ok(Path::new("/home/bee").join(DEFAULT_UNDER_HOME))
    );
}

#[test]
fn without_the_flag_or_either_variable_the_journal_is_refused() {
    for (env, home) in [(None, None), (Some(OsStr::new("")), Some(OsStr::new("")))] {
        assert_eq!(journal_dir(None, env, home), Err(NoDirectory));
    }
}

#[test]
fn the_flag_wins_over_the_environment() {
    assert_eq!(
        journal_dir(
            Some(Path::new("/flag/journal")),
            Some(OsStr::new("/data/journal")),
            Some(OsStr::new("/home/bee")),
        ),
        Ok(PathBuf::from("/flag/journal"))
    );
}

#[test]
fn the_command_without_a_journal_directory_is_refused() {
    let output = Command::new(env!("CARGO_BIN_EXE_mintswarm-server"))
        .args(["facts", "import", "--config", "/nonexistent/mintswarm.yaml"])
        .env_remove(JOURNAL_ENV)
        .env_remove("HOME")
        .output()
        .expect("the server runs");
    assert_eq!(output.status.code(), Some(i32::from(REFUSED)));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(
        stderr.starts_with("mintswarm-server facts import: "),
        "{stderr}"
    );
    assert!(stderr.contains(JOURNAL_ENV), "{stderr}");
}

#[cfg(feature = "pg-tests")]
mod pg_tests {
    use std::collections::HashSet;

    use mintswarm_core::facts::PgFacts;
    use mintswarm_core::migrations;
    use mintswarm_core::plane;
    use mintswarm_core::testing::pg::{self, TestDatabase};
    use mintswarm_domain::facts::Fact;
    use mintswarm_proto::otlp;
    use tokio_postgres::NoTls;

    use super::{assert_failed, fixture, import};

    /// A fresh migrated database.
    async fn database() -> TestDatabase {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        db
    }

    /// The number of rows in the facts table.
    async fn count(db: &TestDatabase) -> i64 {
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        client
            .query_one("SELECT count(*) FROM mintswarm.facts", &[])
            .await
            .expect("the rows are counted")
            .get(0)
    }

    /// The facts table's rows, in feed order.
    async fn rows(db: &TestDatabase) -> Vec<mintswarm_core::facts::StoredFact> {
        let pool = plane::open_pool(db.config()).expect("a pool");
        PgFacts::new(pool)
            .page(None, 1000)
            .await
            .expect("the rows are read")
    }

    /// What the fixture holds, derived without the journal reader.
    struct Expected {
        /// The distinct decodable lines' facts, older day first, then in file order.
        facts: Vec<Fact>,
        copies: usize,
        undecodable: usize,
        partial: usize,
    }

    fn expected() -> Expected {
        let mut expected = Expected {
            facts: Vec::new(),
            copies: 0,
            undecodable: 0,
            partial: 0,
        };
        let mut seen = HashSet::new();
        for name in ["2026-11-21.jsonl", "2026-11-22.jsonl"] {
            let text = std::fs::read_to_string(fixture().join(name)).expect("the fixture reads");
            let mut pieces: Vec<&str> = text.split('\n').collect();
            if !pieces.pop().unwrap_or_default().is_empty() {
                expected.partial += 1;
            }
            for line in pieces {
                match otlp::decode_line(line) {
                    Ok(fact) if seen.insert(line.to_owned()) => expected.facts.push(fact),
                    Ok(_) => expected.copies += 1,
                    Err(_) => expected.undecodable += 1,
                }
            }
        }
        expected
    }

    #[test]
    fn the_fixture_holds_what_the_tests_expect() {
        let expected = expected();
        assert_eq!(expected.facts.len(), 23);
        assert_eq!(expected.copies, 1);
        assert_eq!(expected.undecodable, 1);
        assert_eq!(expected.partial, 1);
    }

    /// The skip lines and the count line a run on the fixture prints.
    fn report(stored: u64, already: u64) -> String {
        let newer = fixture().join("2026-11-22.jsonl");
        format!(
            "{newer}: undecodable line 6\n{newer}: a trailing partial line\n\
             stored {stored}, already there {already}, skipped 2\n",
            newer = newer.display()
        )
    }

    #[tokio::test]
    async fn the_fixture_imports_in_write_order() {
        let db = database().await;
        let ran = import(&fixture(), db.config()).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(ran.stderr.is_empty(), "{}", ran.stderr);
        assert_eq!(ran.stdout, report(23, 1));
        let stored: Vec<Fact> = rows(&db)
            .await
            .iter()
            .map(|row| otlp::decode_bytes(row.signal, &row.bytes).expect("a stored row decodes"))
            .collect();
        assert_eq!(stored, expected().facts);
    }

    #[tokio::test]
    async fn a_second_import_stores_nothing() {
        let db = database().await;
        assert_eq!(import(&fixture(), db.config()).await.code, 0);
        let first = rows(&db).await;
        let ran = import(&fixture(), db.config()).await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(ran.stderr.is_empty(), "{}", ran.stderr);
        assert_eq!(ran.stdout, report(0, 24));
        assert_eq!(rows(&db).await, first);
    }

    #[tokio::test]
    async fn a_file_as_the_journal_fails() {
        let db = database().await;
        let file = tempfile::NamedTempFile::new().expect("a temporary file");
        assert_failed(&import(file.path(), db.config()).await);
        assert_eq!(count(&db).await, 0);
    }

    #[tokio::test]
    async fn a_missing_journal_fails() {
        let db = database().await;
        let dir = tempfile::tempdir().expect("a temporary directory");
        assert_failed(&import(&dir.path().join("journal"), db.config()).await);
        assert_eq!(count(&db).await, 0);
    }

    #[tokio::test]
    async fn an_unreadable_day_file_stores_nothing() {
        let db = database().await;
        let dir = tempfile::tempdir().expect("a temporary directory");
        for name in ["2026-11-21.jsonl", "2026-11-22.jsonl"] {
            std::fs::copy(fixture().join(name), dir.path().join(name)).expect("the fixture copies");
        }
        std::fs::create_dir(dir.path().join("2026-11-23.jsonl")).expect("a directory");
        assert_failed(&import(dir.path(), db.config()).await);
        assert_eq!(count(&db).await, 0);
    }
}
