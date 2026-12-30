//! Every SQL text [`PgFieldMaps`](super::PgFieldMaps) sends, and nowhere else.
//!
//! - A row is keyed by `$1` the project, `$2` the tracker key and `$3` the role.
//! - The only clock read is `statement_timestamp()`: a locked transaction reads it once with
//!   [`CLOCK`] and binds it back as a parameter, and the lock-free [`CHECKED`] reads its own.
//!   No statement reads `now()` or the transaction's clock.
//! - Every write runs in a `LimitedTx`, whose `begin` sets the lock wait first.
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

/// The columns of a row, read by `postgres::row_of`.
macro_rules! row_columns {
    () => {
        "f.config_sha256, f.config_commit, f.config_at, f.revision, f.checked_revision, \
         f.options::text, f.drift::text, f.state, f.checked_at, f.full_checked_at, \
         f.config_source"
    };
}

/// The key condition on the row aliased `f`.
macro_rules! key {
    () => {
        "f.project_id = $1::text AND f.tracker_key = $2::text AND f.role = $3::text"
    };
}

/// The plane's clock: the time this statement began.
pub(super) const CLOCK: &str = "SELECT statement_timestamp()";

/// A row, if any, and the `pinned_at` of work item `$4`, if it has pins, in one row: the row's
/// columns are all null when there is none, and so is `pinned_at` for a null `$4`.
pub(super) const GET: &str = concat!(
    "SELECT ",
    row_columns!(),
    ", p.pinned_at FROM (SELECT 1) AS one \
     LEFT JOIN mintswarm.field_maps f ON ",
    key!(),
    " LEFT JOIN mintswarm.work_item_pins p ON p.work_item_id = $4::bigint"
);

/// The row, locked for the rest of the transaction.
pub(super) const LOCK_ROW: &str = concat!(
    "SELECT ",
    row_columns!(),
    " FROM mintswarm.field_maps f WHERE ",
    key!(),
    " FOR UPDATE"
);

/// Tracks the entry `$4` read from source `$7` at commit `$5` at time `$6`: inserts the row, or,
/// when `$6` is no older than the row's `config_at`, resets it to `unverified` with no drift and
/// no options under a differing sha256, or moves its source, commit and time under the same one. Every change
/// raises `revision`. Returns the revision when it wrote.
pub(super) const TRACK_CONFIG: &str = "INSERT INTO mintswarm.field_maps AS f \
     (project_id, tracker_key, role, config_sha256, config_commit, config_at, config_source) \
     VALUES ($1::text, $2::text, $3::text, $4::text, $5::text, $6::timestamptz, $7::text) \
     ON CONFLICT (project_id, tracker_key, role) DO UPDATE SET \
     config_sha256 = EXCLUDED.config_sha256, \
     config_commit = EXCLUDED.config_commit, \
     config_at = EXCLUDED.config_at, \
     config_source = EXCLUDED.config_source, \
     state = CASE WHEN f.config_sha256 = EXCLUDED.config_sha256 THEN f.state \
             ELSE 'unverified' END, \
     drift = CASE WHEN f.config_sha256 = EXCLUDED.config_sha256 THEN f.drift \
             ELSE '[]'::jsonb END, \
     options = CASE WHEN f.config_sha256 = EXCLUDED.config_sha256 THEN f.options \
               ELSE '{}'::jsonb END, \
     revision = f.revision + 1 \
     WHERE EXCLUDED.config_at >= f.config_at \
     AND (f.config_sha256 <> EXCLUDED.config_sha256 \
          OR f.config_commit <> EXCLUDED.config_commit \
          OR f.config_source <> EXCLUDED.config_source) \
     RETURNING f.revision";

/// Stamps `checked_at` on a row whose revision is still `$4` and sha256 still `$5`, leaving the
/// revision alone; returns the row when it matched.
pub(super) const CHECKED: &str = concat!(
    "UPDATE mintswarm.field_maps f SET checked_at = statement_timestamp() WHERE ",
    key!(),
    " AND f.revision = $4::bigint AND f.config_sha256 = $5::text RETURNING f.revision"
);

/// Records an observation on the locked row: `$4` the options, `$5` the drift, `$6` the state,
/// `$7` the clock reading, raising the revision.
pub(super) const RECORD: &str = concat!(
    "UPDATE mintswarm.field_maps f SET options = $4::text::jsonb, drift = $5::text::jsonb, \
     state = $6::text, checked_at = $7::timestamptz, revision = f.revision + 1 WHERE ",
    key!(),
    " RETURNING f.revision"
);

/// Records a passing operator check on the locked row: `$4` the options, `$5` the drift, `$6`
/// the clock reading; `ok`, with the raised revision as `checked_revision`.
pub(super) const CHECK_PASSED: &str = concat!(
    "UPDATE mintswarm.field_maps f SET options = $4::text::jsonb, drift = $5::text::jsonb, \
     state = 'ok', checked_at = $6::timestamptz, full_checked_at = $6::timestamptz, \
     revision = f.revision + 1, checked_revision = f.revision + 1 WHERE ",
    key!(),
    " RETURNING f.revision"
);

/// Records a failing operator check on the locked row: `$4` the options, `$5` the drift, `$6`
/// the state, `$7` the clock reading; the raised revision as `checked_revision`, and
/// `full_checked_at` left alone.
pub(super) const CHECK_FAILED: &str = concat!(
    "UPDATE mintswarm.field_maps f SET options = $4::text::jsonb, drift = $5::text::jsonb, \
     state = $6::text, checked_at = $7::timestamptz, \
     revision = f.revision + 1, checked_revision = f.revision + 1 WHERE ",
    key!(),
    " RETURNING f.revision"
);

/// Every SQL text above, for the checks below.
#[cfg(test)]
const ALL: &[&str] = &[
    CLOCK,
    GET,
    LOCK_ROW,
    TRACK_CONFIG,
    CHECKED,
    RECORD,
    CHECK_PASSED,
    CHECK_FAILED,
];

#[cfg(test)]
mod tests {
    use super::ALL;

    #[test]
    fn no_statement_reads_now_or_the_transaction_clock() {
        for text in ALL {
            let lower = text.to_ascii_lowercase();
            for other in [
                "now()",
                "current_timestamp",
                "transaction_timestamp()",
                "clock_timestamp()",
                "localtimestamp",
                "mintswarm.clock",
            ] {
                assert!(!lower.contains(other), "{text} reads {other}");
            }
        }
    }

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in ["field_maps", "work_item_pins"] {
                for (at, _) in text.match_indices(table) {
                    assert!(
                        text[..at].ends_with("mintswarm."),
                        "{text} names {table} without its schema"
                    );
                }
            }
        }
    }
}

#[cfg(all(test, feature = "pg-tests"))]
mod prepare_tests {
    use tokio_postgres::NoTls;

    use super::ALL;
    use crate::migrations;
    use crate::testing::pg;

    /// Every text prepares on a migrated database: its tables, columns and parameter types all
    /// resolve.
    #[tokio::test]
    async fn every_text_prepares() {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        for sql in ALL {
            if let Err(error) = client.prepare(sql).await {
                panic!("{sql} does not prepare: {error:?}");
            }
        }
    }
}
