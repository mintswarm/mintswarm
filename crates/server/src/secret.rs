//! `mintswarm-server secret set`: loads a file's bytes, such as an App's private key, into the
//! SecretStore as a new version of one entry.
//!
//! [`set`] reads the file, opens [`PgSecretStore`] from the `secret_store` settings as `serve`
//! does, and only then connects to the database and writes the version in a [`PgTx`] of its
//! own. A file that cannot be read or is empty, and a store key that cannot be read, are
//! therefore refused before any connection exists, and nothing is written.
//!
//! No text it writes holds the value: the bytes stay in a [`SecretBytes`], whose `Debug` output
//! is redacted, and the lines name only the entry, the path, the version and the errors of the
//! file, the store and the database, none of which shows a value.

use std::error::Error;
use std::io::Write;
use std::path::PathBuf;

use mintswarm_config::SecretStoreSettings;
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::plane::{self, Config};
use mintswarm_domain::auth::SecretRef;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, SecretBytes, Tools};

use crate::serve::chain;
use crate::token::error_line;

/// The exit code of a refusal before the database is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure in or after reaching the database.
pub const FAILED: u8 = 1;

/// The subcommand's name, as its lines give it.
const COMMAND: &str = "secret set";

/// What `secret set` is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct SetRequest {
    /// The entry to add a version of.
    pub name: SecretRef,
    /// The file whose bytes are the version's value, unchanged.
    pub from_file: PathBuf,
}

/// Writes the bytes of `request.from_file` as a new version of entry `request.name`, in the
/// SecretStore opened from `store` with `tools` in `env`, on the database `database` names.
///
/// On success it writes `set <name> version <uuid>` and LF to `stdout` and gives 0. Otherwise it
/// writes nothing to `stdout` and one `mintswarm-server secret set: ` line to `stderr`, and gives
/// [`REFUSED`] for a file that cannot be read or is empty, or a store that cannot be opened, all
/// before the database is reached, and [`FAILED`] for a database failure. A commit that got no
/// answer may have written the version all the same; the line says so.
pub async fn set(
    request: &SetRequest,
    database: &Config,
    store: &SecretStoreSettings,
    tools: &Tools,
    env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let path = request.from_file.display();
    let value = match std::fs::read(&request.from_file) {
        Ok(bytes) => SecretBytes::new(bytes),
        Err(error) => {
            return refuse(stderr, &format!("cannot read {path}: {error}"), REFUSED);
        }
    };
    if value.is_empty() {
        return refuse(stderr, &format!("{path} is empty"), REFUSED);
    }
    let secrets = match PgSecretStore::open(store, tools, env).await {
        Ok(secrets) => secrets,
        Err(error) => {
            let line = format!(
                "the SecretStore cannot be opened from secret_store.key: {}",
                chain(&error)
            );
            return refuse(stderr, &line, REFUSED);
        }
    };
    let pool = match plane::open_pool(database) {
        Ok(pool) => pool,
        Err(error) => return report(stderr, &error, false),
    };
    let tx = match PgTx::begin(&pool).await {
        Ok(tx) => tx,
        Err(error) => return report(stderr, &error, false),
    };
    // A failed write drops the transaction, which closes its connection and so rolls it back.
    let version = match secrets.write(&tx, &request.name, value.expose()).await {
        Ok(version) => version,
        Err(error) => {
            let unsure = error.may_have_committed();
            return report(stderr, &error, unsure);
        }
    };
    if let Err(error) = tx.commit().await {
        let unsure = error.may_have_committed();
        return report(stderr, &error, unsure);
    }
    // The version is written; a stdout that fails cannot undo it, so its error is not reported.
    let _ = writeln!(stdout, "set {} version {}", request.name.0, version.0);
    let _ = stdout.flush();
    0
}

/// Writes `line` as the subcommand's line to `stderr` and gives `code`.
fn refuse(stderr: &mut impl Write, line: &str, code: u8) -> u8 {
    let line = format!("mintswarm-server {COMMAND}: {line}").replace(['\n', '\r'], " ");
    // Nothing more can be done when stderr fails too; the exit code still says it.
    let _ = writeln!(stderr, "{line}");
    code
}

/// Writes the database failure `error` to `stderr`, saying when the version may have been
/// written all the same, and gives [`FAILED`].
fn report(stderr: &mut impl Write, error: &(dyn Error + 'static), unsure: bool) -> u8 {
    let mut line = error_line(COMMAND, error);
    if unsure {
        line.push_str(
            "; the version may have been written all the same, and setting it again only adds \
             a newer version",
        );
    }
    let _ = writeln!(stderr, "{line}");
    FAILED
}
