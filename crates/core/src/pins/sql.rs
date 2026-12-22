//! Every SQL text [`PgPins`](super::PgPins) sends of its own, and nowhere else. The locked
//! transaction's control (`BEGIN`, the lock, the clock reading, `NOTIFY`, `COMMIT` and
//! `ROLLBACK`) is the job queue's, in `crate::queue`.
//!
//! - A write stamps `pinned_at` with the clock the locked transaction kept, read back as
//!   `clock!()`, never with a bound time. Outside a locked transaction the setting is unset or
//!   empty, so a write statement sent there fails.
//! - A write goes ahead only while the work item exists, so pins never outlive their item.
//! - `$1` is always the work item's id.
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

/// The clock a locked transaction keeps, as `crate::queue`'s `CLOCK` statement writes it: whole
/// microseconds since the Unix epoch.
macro_rules! clock {
    () => {
        concat!(
            "(timestamptz 'epoch' + ",
            "current_setting('mintswarm.clock')::bigint * interval '1 microsecond')"
        )
    };
}

/// The project and tracker number of a work item.
pub(super) const ITEM_PROJECT: &str =
    "SELECT project_id, issue FROM mintswarm.work_items WHERE id = $1::bigint";

/// Pins a work item at `$2`, the definitions commit, and `$3`, the settings commit, with `$4`,
/// the program's sha256 or null, and `$5`, the policy's or null, when it exists and has no pins
/// yet; returns its id when it wrote.
pub(super) const INSERT_PINS: &str = concat!(
    "INSERT INTO mintswarm.work_item_pins \
     (work_item_id, definitions_commit, settings_commit, program_sha256, policy_sha256, \
      pinned_at) \
     SELECT w.id, $2::text, $3::text, $4::text, $5::text, ",
    clock!(),
    " FROM mintswarm.work_items w WHERE w.id = $1::bigint \
     ON CONFLICT (work_item_id) DO NOTHING RETURNING work_item_id"
);

/// Pins a work item at `$2` and `$3` with `$4` and `$5` as [`INSERT_PINS`] does, replacing any pins it
/// has; returns its id when it exists.
pub(super) const UPSERT_PINS: &str = concat!(
    "INSERT INTO mintswarm.work_item_pins \
     (work_item_id, definitions_commit, settings_commit, program_sha256, policy_sha256, \
      pinned_at) \
     SELECT w.id, $2::text, $3::text, $4::text, $5::text, ",
    clock!(),
    " FROM mintswarm.work_items w WHERE w.id = $1::bigint \
     ON CONFLICT (work_item_id) DO UPDATE SET \
     definitions_commit = EXCLUDED.definitions_commit, \
     settings_commit = EXCLUDED.settings_commit, \
     program_sha256 = EXCLUDED.program_sha256, \
     policy_sha256 = EXCLUDED.policy_sha256, \
     pinned_at = EXCLUDED.pinned_at \
     RETURNING work_item_id"
);

/// Deletes a work item's bases.
pub(super) const DELETE_BASES: &str =
    "DELETE FROM mintswarm.work_item_bases WHERE work_item_id = $1::bigint";

/// Deletes a work item's `job_config` rows.
pub(super) const DELETE_ROWS: &str =
    "DELETE FROM mintswarm.job_config WHERE work_item_id = $1::bigint";

/// Deletes a work item's pins, and with them its bases and `job_config` rows, through their
/// foreign keys; returns its id when it had pins.
pub(super) const CLEAR_PINS: &str =
    "DELETE FROM mintswarm.work_item_pins WHERE work_item_id = $1::bigint RETURNING work_item_id";

/// Stores a work item's bases: `$2` the repository keys and `$3` their base commits.
pub(super) const INSERT_BASES: &str = "INSERT INTO mintswarm.work_item_bases \
     (work_item_id, repo_key, base_commit) \
     SELECT $1::bigint, b.repo_key, b.base_commit \
     FROM unnest($2::text[], $3::text[]) AS b (repo_key, base_commit)";

/// Stores a work item's `job_config` rows: `$2` the locations, `$3` the documents, `$4` the
/// paths, `$5` the commits and `$6` the sha256s, null for an absent file.
pub(super) const INSERT_ROWS: &str = "INSERT INTO mintswarm.job_config \
     (work_item_id, location, document, path, commit_id, sha256) \
     SELECT $1::bigint, r.location, r.document, r.path, r.commit_id, r.sha256 \
     FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::text[]) \
     AS r (location, document, path, commit_id, sha256)";

/// A work item's definitions and settings commits and its program's and policy's sha256s.
pub(super) const PINS: &str = "SELECT definitions_commit, settings_commit, program_sha256, \
     policy_sha256 FROM mintswarm.work_item_pins WHERE work_item_id = $1::bigint";

/// A work item's bases, by repository key.
pub(super) const BASES: &str = "SELECT repo_key, base_commit \
     FROM mintswarm.work_item_bases WHERE work_item_id = $1::bigint ORDER BY repo_key";

/// A work item's `job_config` rows, by location and then document, compared byte by byte.
pub(super) const ROWS: &str = "SELECT location, document, path, commit_id, sha256 \
     FROM mintswarm.job_config WHERE work_item_id = $1::bigint \
     ORDER BY location COLLATE \"C\", document COLLATE \"C\"";

/// Every SQL text above, for the checks below.
#[cfg(test)]
const ALL: &[&str] = &[
    ITEM_PROJECT,
    INSERT_PINS,
    UPSERT_PINS,
    DELETE_BASES,
    DELETE_ROWS,
    CLEAR_PINS,
    INSERT_BASES,
    INSERT_ROWS,
    PINS,
    BASES,
    ROWS,
];

#[cfg(test)]
mod tests {
    use super::{ALL, INSERT_PINS, UPSERT_PINS};

    /// The statements that stamp a row.
    const STAMPING: &[&str] = &[INSERT_PINS, UPSERT_PINS];

    #[test]
    fn every_stamp_is_the_kept_clock() {
        for text in STAMPING {
            assert!(text.contains("pinned_at"), "{text}");
            assert!(text.contains(clock!()), "{text}");
        }
        for text in ALL {
            if !text.contains("pinned_at") {
                continue;
            }
            assert!(STAMPING.contains(text), "{text} writes pinned_at unstamped");
            // The stamp is the sixth value of the insert, after the five bound ones; no
            // timestamp is bound.
            assert!(!text.contains("$6"), "{text} binds a sixth value");
            assert!(!text.contains("::timestamptz"), "{text} binds a time");
        }
    }

    #[test]
    fn no_statement_reads_another_clock() {
        for text in ALL {
            let lower = text.to_ascii_lowercase();
            for other in ["now()", "statement_timestamp()", "clock_timestamp()"] {
                assert!(!lower.contains(other), "{text} reads {other}");
            }
        }
    }

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in [
                "work_item_pins",
                "work_item_bases",
                "job_config",
                "work_items ",
            ] {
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
