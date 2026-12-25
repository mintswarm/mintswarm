//! `mintswarm-server secret set` against a migrated database: the file's bytes written as a new
//! version and read back exactly, a second set giving a newer version, no column of the table
//! holding the value or its base64, the refusals that write nothing, a database failure, and the
//! binary setting through its settings file.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use mintswarm_config::{KeyEntry, KeySource, Secret, SecretStoreSettings};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::plane;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::key_store::KeyStore;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, Tools};
use mintswarm_server::secret::{FAILED, REFUSED, SetRequest, set};
use tempfile::NamedTempFile;
use tokio_postgres::{Client, NoTls};

/// A 40-byte value with a byte that is not UTF-8 and a trailing newline, which must arrive
/// unchanged and appear in no output and no column.
const VALUE: &[u8; 40] = b"secret-set-marker-\xff-0123456789abcdefghi\n";

/// A second value, for the newer version.
const NEWER: &[u8; 40] = b"secret-set-newer---\xfe-0123456789abcdefgh\n";

/// The store's key: the base64 of 32 bytes.
const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

/// The entry the tests set.
const NAME: &str = "bee-private-key";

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

/// The settings of a store under [`KEY`].
fn given() -> SecretStoreSettings {
    SecretStoreSettings {
        key: KeySource::Given(Secret::new(KEY)),
    }
}

/// A file holding `bytes`.
fn file(bytes: &[u8]) -> NamedTempFile {
    let mut file = NamedTempFile::new().expect("a temporary file");
    file.write_all(bytes).expect("the file is written");
    file
}

/// What a run gave: its exit code, stdout and stderr, as bytes.
struct Ran {
    code: u8,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Ran {
    fn stdout(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Runs `secret set` of [`NAME`] from `path` on `db`, with `store` read in `env`.
async fn run(
    db: &TestDatabase,
    path: &Path,
    store: &SecretStoreSettings,
    env: Result<KeyStoreEnv, KeyStoreError>,
) -> Ran {
    let request = SetRequest {
        name: SecretRef(NAME.to_owned()),
        from_file: path.to_path_buf(),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = set(
        &request,
        db.config(),
        store,
        &Tools::default(),
        env,
        &mut stdout,
        &mut stderr,
    )
    .await;
    Ran {
        code,
        stdout,
        stderr,
    }
}

/// Runs `secret set` of [`NAME`] from a file holding `bytes` on `db`, under [`KEY`].
async fn set_bytes(db: &TestDatabase, bytes: &[u8]) -> Ran {
    let file = file(bytes);
    run(db, file.path(), &given(), Err(KeyStoreError::NoHome)).await
}

/// The version a successful run printed, after checking that stdout is exactly its line.
fn printed_version(ran: &Ran) -> uuid::Uuid {
    assert_eq!(ran.code, 0, "the run succeeds: {}", ran.stderr());
    let stdout = ran.stdout();
    let version = stdout
        .strip_prefix(&format!("set {NAME} version "))
        .and_then(|rest| rest.strip_suffix('\n'))
        .unwrap_or_else(|| panic!("stdout is the one set line: {stdout:?}"));
    version.parse().expect("the version is a UUID")
}

/// The newest version of [`NAME`] and its bytes, read in a new transaction under [`KEY`].
async fn read(db: &TestDatabase) -> (uuid::Uuid, Vec<u8>) {
    let store = PgSecretStore::open(&given(), &Tools::default(), Err(KeyStoreError::NoHome))
        .await
        .expect("the store opens");
    let pool = plane::open_pool(db.config()).expect("the pool is built");
    let tx = PgTx::begin(&pool).await.expect("a transaction begins");
    let entry = store
        .read(&tx, &SecretRef(NAME.to_owned()))
        .await
        .expect("the entry reads")
        .expect("the entry has a version");
    tx.rollback().await.expect("the transaction rolls back");
    (entry.version.0, entry.value.expose().to_vec())
}

/// The number of rows in the store's table.
async fn rows(db: &TestDatabase) -> i64 {
    admin(db)
        .await
        .query_one("SELECT count(*) FROM mintswarm.secret_versions", &[])
        .await
        .expect("the table counts its rows")
        .get(0)
}

/// The standard base64 of `bytes`, as Postgres encodes it.
async fn base64_of(admin: &Client, bytes: &[u8]) -> String {
    let encoded: String = admin
        .query_one("SELECT encode($1::bytea, 'base64')", &[&bytes])
        .await
        .expect("Postgres encodes the bytes")
        .get(0);
    assert!(
        !encoded.contains('\n'),
        "a 40-byte value encodes on one line"
    );
    encoded
}

/// Whether `haystack` holds `needle` anywhere.
fn holds(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test]
async fn set_writes_the_file_bytes_and_a_read_gives_them() {
    let db = database().await;
    let ran = set_bytes(&db, VALUE).await;
    let version = printed_version(&ran);
    assert!(ran.stderr.is_empty(), "{}", ran.stderr());
    let (read_version, bytes) = read(&db).await;
    assert_eq!(read_version, version);
    assert_eq!(bytes, VALUE, "the read gives the file's bytes exactly");
    assert_eq!(rows(&db).await, 1);
}

#[tokio::test]
async fn setting_a_name_again_writes_a_newer_version() {
    let db = database().await;
    let first = printed_version(&set_bytes(&db, VALUE).await);
    let second = printed_version(&set_bytes(&db, NEWER).await);
    assert!(second > first, "{second} is newer than {first}");
    let (read_version, bytes) = read(&db).await;
    assert_eq!(read_version, second);
    assert_eq!(bytes, NEWER, "the read gives the newer bytes");
    assert_eq!(rows(&db).await, 2);
}

#[tokio::test]
async fn no_column_holds_the_value_or_its_base64() {
    let db = database().await;
    let ran = set_bytes(&db, VALUE).await;
    printed_version(&ran);
    let admin = admin(&db).await;
    let encoded = base64_of(&admin, VALUE).await;
    let columns: Vec<(String, String)> = admin
        .query(
            "SELECT column_name::text, data_type::text FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = 'secret_versions' \
             ORDER BY ordinal_position",
            &[],
        )
        .await
        .expect("the columns are listed")
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert!(!columns.is_empty(), "the table has columns");
    for (column, kind) in &columns {
        let quoted = format!("\"{}\"", column.replace('"', "\"\""));
        let cells: Vec<Vec<u8>> = if kind == "bytea" {
            admin
                .query(
                    &format!("SELECT {quoted} FROM mintswarm.secret_versions"),
                    &[],
                )
                .await
                .expect("the column reads")
                .into_iter()
                .filter_map(|row| row.get::<_, Option<Vec<u8>>>(0))
                .collect()
        } else {
            admin
                .query(
                    &format!("SELECT {quoted}::text FROM mintswarm.secret_versions"),
                    &[],
                )
                .await
                .expect("the column reads as text")
                .into_iter()
                .filter_map(|row| row.get::<_, Option<String>>(0))
                .map(String::into_bytes)
                .collect()
        };
        assert_eq!(cells.len(), 1, "column {column} has the one row's cell");
        for cell in cells {
            assert!(!holds(&cell, VALUE), "column {column} holds the value");
            assert!(
                !holds(&cell, encoded.as_bytes()),
                "column {column} holds the value's base64"
            );
        }
    }
}

#[tokio::test]
async fn an_unreadable_file_is_refused_and_writes_nothing() {
    let db = database().await;
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let missing = dir.path().join("no-such-key.pem");
    let ran = run(&db, &missing, &given(), Err(KeyStoreError::NoHome)).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr());
    assert!(ran.stdout.is_empty(), "{}", ran.stdout());
    let stderr = ran.stderr();
    assert!(
        stderr.starts_with("mintswarm-server secret set: "),
        "{stderr}"
    );
    assert!(stderr.contains(&missing.display().to_string()), "{stderr}");
    assert_eq!(rows(&db).await, 0);
}

#[tokio::test]
async fn an_empty_file_is_refused_and_writes_nothing() {
    let db = database().await;
    let empty = file(b"");
    let ran = run(&db, empty.path(), &given(), Err(KeyStoreError::NoHome)).await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr());
    assert!(ran.stdout.is_empty(), "{}", ran.stdout());
    let stderr = ran.stderr();
    assert!(
        stderr.contains(&empty.path().display().to_string()),
        "{stderr}"
    );
    assert_eq!(rows(&db).await, 0);
}

#[tokio::test]
async fn an_unreadable_store_key_is_refused_and_writes_nothing() {
    let db = database().await;
    let home = tempfile::TempDir::new().expect("an empty home");
    let entry = SecretStoreSettings {
        key: KeySource::Entry(KeyEntry {
            store: KeyStore::File,
            service: "mintswarm-secret-store".to_owned(),
            account: "plane".to_owned(),
        }),
    };
    let value = file(VALUE);
    let ran = run(
        &db,
        value.path(),
        &entry,
        Ok(KeyStoreEnv::new(home.path().to_path_buf())),
    )
    .await;
    assert_eq!(ran.code, REFUSED, "{}", ran.stderr());
    assert!(ran.stdout.is_empty(), "{}", ran.stdout());
    assert!(
        ran.stderr().contains("secret_store.key"),
        "{}",
        ran.stderr()
    );
    assert!(!holds(&ran.stderr, VALUE), "stderr holds the value");
    assert_eq!(rows(&db).await, 0);
}

#[tokio::test]
async fn a_database_failure_exits_1_without_the_value() {
    let db = pg::database().await.expect("an unmigrated database");
    let ran = set_bytes(&db, VALUE).await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr());
    assert!(ran.stdout.is_empty(), "{}", ran.stdout());
    assert!(
        ran.stderr().starts_with("mintswarm-server secret set: "),
        "{}",
        ran.stderr()
    );
    let encoded = base64_of(&admin(&db).await, VALUE).await;
    assert!(!holds(&ran.stderr, VALUE), "stderr holds the value");
    assert!(
        !holds(&ran.stderr, encoded.as_bytes()),
        "stderr holds the value's base64"
    );
}

#[tokio::test]
async fn the_binary_sets_through_the_settings() {
    let db = database().await;
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let config = dir.path().join("mintswarm.yaml");
    std::fs::write(
        &config,
        format!(
            "listen: 127.0.0.1:0
database:
  url: \"{url}\"
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
",
            url = connection_string(db.config()).replace('"', "\\\""),
        ),
    )
    .expect("the settings are written");
    let value = file(VALUE);
    let mut command = Command::new(env!("CARGO_BIN_EXE_mintswarm-server"));
    command
        .args(["secret", "set", NAME, "--config"])
        .arg(&config)
        .arg("--from-file")
        .arg(value.path())
        .env("HOME", dir.path())
        .env("MINTSWARM_SECRET_STORE_KEY", KEY)
        .env_remove("MINTSWARM_SECRET_STORE_KEY_FILE")
        .stdin(Stdio::null());
    for name in [
        "MINTSWARM_DATABASE_URL",
        "MINTSWARM_DATABASE_URL_FILE",
        "MINTSWARM_DATABASE_PASSWORD",
        "MINTSWARM_DATABASE_PASSWORD_FILE",
    ] {
        command.env_remove(name);
    }
    let output = command.output().expect("the binary runs");
    let ran = Ran {
        code: output
            .status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .unwrap_or(u8::MAX),
        stdout: output.stdout,
        stderr: output.stderr,
    };
    let version = printed_version(&ran);
    let encoded = base64_of(&admin(&db).await, VALUE).await;
    for (stream, bytes) in [("stdout", &ran.stdout), ("stderr", &ran.stderr)] {
        assert!(!holds(bytes, VALUE), "{stream} holds the value");
        assert!(
            !holds(bytes, encoded.as_bytes()),
            "{stream} holds the value's base64"
        );
    }
    let (read_version, bytes) = read(&db).await;
    assert_eq!(read_version, version);
    assert_eq!(bytes, VALUE, "the read gives the file's bytes exactly");
}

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
