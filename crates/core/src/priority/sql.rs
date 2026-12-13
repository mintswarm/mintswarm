//! Every SQL text [`PgPriority`](super::PgPriority) sends, and nowhere else.
//!
//! - A project's open work-item jobs are the jobs of its work items: the queue holds live work
//!   only. Service jobs, whose priorities lie outside the work-item scale, are never read or
//!   written.
//! - The only clock read is `statement_timestamp()`. No statement reads `now()` or the
//!   transaction's clock.
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

/// The database clock: the time this statement began.
pub(super) const CLOCK: &str = "SELECT statement_timestamp()";

/// The open work-item jobs of project `$1`, by issue and id: the id, the work item, the
/// issue, `jobs.priority`, the priority columns, and whether the job is due for a read, never
/// read or read more than `$2` seconds before this statement.
pub(super) const JOBS: &str = "SELECT j.id, j.work_item_id, w.issue, j.priority, \
     j.priority_own, j.priority_source, j.priority_value::text, j.priority_from, \
     j.priority_read_at, (j.priority_read_at IS NULL \
         OR j.priority_read_at <= statement_timestamp() - make_interval(secs => $2::float8)) \
     FROM mintswarm.jobs j JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE w.project_id = $1::text ORDER BY w.issue, j.id";

/// The `parent` and `blocked_by` edges of project `$1` whose ends are both in repository `$2`,
/// lower case: the kind, the child or blocked issue, and the parent or blocker.
pub(super) const EDGES: &str = "SELECT e.kind, e.src_issue, e.dst_issue \
     FROM mintswarm.item_dag_edges e \
     WHERE e.project_id = $1::text AND e.src_repository = $2::text \
     AND e.dst_repository = $2::text ORDER BY 1, 2, 3";

/// Writes work-item job `$1`'s priority columns and its effective level's rank, and gives the
/// time of the write.
pub(super) const WRITE: &str = "UPDATE mintswarm.jobs SET priority_own = $2::text, \
     priority_source = $3::text, priority_value = $4::text::jsonb, priority_from = $5::bigint, \
     priority_read_at = $6::timestamptz, priority = $7::integer \
     WHERE id = $1::bigint AND work_item_id IS NOT NULL RETURNING statement_timestamp()";

/// The status of the job holding coalesce key `$1`, and whether its payload holds key `$2`.
pub(super) const MARKED: &str = "SELECT j.status, j.payload ? $2::text \
     FROM mintswarm.jobs j WHERE j.coalesce_key = $1::text";

/// The database clock as whole microseconds since the Unix epoch: the value of an issue mark.
pub(super) const MARK_VALUE: &str =
    "SELECT (extract(epoch FROM statement_timestamp()) * 1000000)::bigint";

/// Every SQL text above, for the checks below.
#[cfg(test)]
const ALL: &[&str] = &[CLOCK, JOBS, EDGES, WRITE, MARKED, MARK_VALUE];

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
            for table in ["jobs ", "work_items ", "item_dag_edges "] {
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
