//! Every SQL text [`AttentionService`](super::AttentionService) sends of its own, and nowhere else.
//! The open interactions, the answered sets, the live runs and the item's holder are read through
//! the job queue's and the replies' own statements, and the writes go through the replies' and
//! the item rules' stores and the queue's action records.
//!
//! - Every statement only reads, binds no time and reads no clock, so it reads its snapshot.
//! - Every statement names its tables in full, since pool connections do not set `search_path`.

use crate::queue::tracker_repository;

/// The full node rows of the issues `$2` in the tracker repository of project `$1`: each one's
/// issue, repository, state and owner, NULL when it has none.
pub(super) const ITEM_OWNERS: &str = concat!(
    "SELECT n.issue, n.repository, n.state, n.owner FROM mintswarm.item_dag_nodes n \
     JOIN mintswarm.projects p ON p.project_id = n.project_id \
     WHERE n.project_id = $1::text AND n.issue = ANY($2::bigint[]) AND n.depth = 'full' \
     AND n.repository = ",
    tracker_repository!()
);

/// The pull rows of project `$1` whose repository and number are a pair of `$2` and `$3`, the
/// repositories in lower case: each one's repository, number, head commit and phase.
pub(super) const PULL_HEADS: &str = "SELECT pr.repository, pr.number, pr.head_sha, pr.phase \
     FROM mintswarm.item_dag_pulls pr \
     WHERE pr.project_id = $1::text \
     AND (pr.repository, pr.number) IN (SELECT * FROM unnest($2::text[], $3::bigint[]))";

/// The full node row of issue `$2` in the tracker repository of project `$1`: its repository and
/// state; no row when there is none.
pub(super) const ITEM_NODE: &str = concat!(
    "SELECT n.repository, n.state FROM mintswarm.item_dag_nodes n \
     JOIN mintswarm.projects p ON p.project_id = n.project_id \
     WHERE n.project_id = $1::text AND n.issue = $2::bigint AND n.depth = 'full' \
     AND n.repository = ",
    tracker_repository!()
);

/// The runner jobs of project `$1` that an open `capacity` job blocks, each once: its id, when
/// it was inserted and its requirements.
pub(super) const WAITING_FOR_RUNNER: &str = "SELECT DISTINCT r.id, r.created_at, \
     r.requirements::text FROM mintswarm.jobs c \
     LEFT JOIN mintswarm.work_items w ON w.id = c.work_item_id \
     JOIN mintswarm.job_blocks b ON b.blocker_id = c.id \
     JOIN mintswarm.jobs r ON r.id = b.blocked_id \
     WHERE (c.project_id = $1::text OR w.project_id = $1::text) \
     AND c.kind = 'INTERACTION_KIND_CAPACITY' AND c.status <> 'JOB_STATUS_CANCELLED' \
     AND r.executor = 'EXECUTOR_RUNNER' \
     ORDER BY r.id";

/// Whether project `$1` exists.
pub(super) const PROJECT_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM mintswarm.projects p WHERE p.project_id = $1::text)";

/// Every text above, for the tests below and the test that each prepares.
#[cfg(test)]
pub(super) const ALL: &[&str] = &[
    ITEM_OWNERS,
    PULL_HEADS,
    ITEM_NODE,
    WAITING_FOR_RUNNER,
    PROJECT_EXISTS,
];

#[cfg(test)]
mod tests {
    use super::ALL;

    #[test]
    fn no_statement_binds_a_time_or_reads_a_clock() {
        for text in ALL {
            assert!(!text.contains("::timestamptz"), "{text} binds a time");
            let lower = text.to_ascii_lowercase();
            for other in ["now()", "statement_timestamp()", "clock_timestamp()"] {
                assert!(!lower.contains(other), "{text} reads {other}");
            }
        }
    }

    #[test]
    fn every_statement_only_reads() {
        for text in ALL {
            let upper = text.to_ascii_uppercase();
            assert!(upper.trim_start().starts_with("SELECT "), "{text}");
            for write in ["INSERT ", "UPDATE ", "DELETE ", " FOR UPDATE"] {
                assert!(!upper.contains(write), "{text} writes");
            }
        }
    }

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in [
                "item_dag_nodes ",
                "item_dag_pulls ",
                "projects ",
                "project_trackers ",
                "jobs ",
                "work_items ",
                "job_blocks ",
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
