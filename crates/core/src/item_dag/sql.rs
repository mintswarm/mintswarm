//! Every SQL text [`PgItemDag`](super::PgItemDag) sends of its own, and nowhere else. The
//! locked transaction's control (`BEGIN`, the lock, the clock reading, `NOTIFY`, `COMMIT` and
//! `ROLLBACK`) is the job queue's, in `crate::queue`.
//!
//! - A write stamps `reconciled_at`, and `inadmissible_since`, `msw_state_since`,
//!   `waiting_since`, a pull row's `phase_since` and its `ready_at` when told to, with the clock
//!   the locked transaction kept, read back as `clock!()`, never with a bound time. Outside a
//!   locked transaction the setting is unset or empty, so a write statement sent there fails.
//! - The lock-free reads run in one [`SNAPSHOT_BEGIN`] transaction, which [`ROLLBACK`] ends,
//!   and stamp nothing.
//! - A key is `$1` the project, `$2` the repository and `$3` the issue number, or the pull
//!   request number for a pull row.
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

/// The condition selecting one node row by key.
macro_rules! node_key {
    () => {
        "project_id = $1 AND repository = $2 AND issue = $3"
    };
}

/// The columns of a node row, as `postgres.rs` reads them, after the key.
macro_rules! node_columns {
    () => {
        "depth, state, kind, issue_type, labels, author, author_is_bot, surface, owner, \
         unread_blockers, admissible, admitted, inadmissible_since, judged_with, reconciled_at, \
         row_version, title, short_title, msw_state, msw_state_since, assignees::text, \
         waiting_since, tracker_updated_at, tracker_closed_at"
    };
}

/// Opens a lock-free read: one read-only snapshot, so the read's statements see one state.
pub(super) const SNAPSHOT_BEGIN: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// Ends a lock-free read.
pub(super) const ROLLBACK: &str = "ROLLBACK";

/// The node row of a key.
pub(super) const ROW: &str = concat!(
    "SELECT ",
    node_columns!(),
    " FROM mintswarm.item_dag_nodes WHERE ",
    node_key!()
);

/// The outgoing edges of a key, each with its kind, its target, and the target's state and
/// depth.
pub(super) const OUTGOING: &str = "SELECT e.kind, e.dst_repository, e.dst_issue, n.state, n.depth \
     FROM mintswarm.item_dag_edges e JOIN mintswarm.item_dag_nodes n \
     ON n.project_id = e.project_id AND n.repository = e.dst_repository \
     AND n.issue = e.dst_issue \
     WHERE e.project_id = $1 AND e.src_repository = $2 AND e.src_issue = $3";

/// The incoming edges of a key, each with its kind and its source, by `item_dag_edges_dst`.
pub(super) const INCOMING: &str = "SELECT kind, src_repository, src_issue \
     FROM mintswarm.item_dag_edges \
     WHERE project_id = $1 AND dst_repository = $2 AND dst_issue = $3";

/// The depth and version of a key's row.
pub(super) const CURRENT: &str = concat!(
    "SELECT depth, row_version FROM mintswarm.item_dag_nodes WHERE ",
    node_key!()
);

/// How a mark parameter `$n` (`keep`, `clear` or `now`) sets `column` in an update: `now` the
/// kept clock, `clear` NULL, and anything else the column as it was.
macro_rules! mark_update {
    ($column:literal, $param:literal) => {
        concat!(
            $column,
            " = CASE ",
            $param,
            "::text WHEN 'now' THEN ",
            clock!(),
            " WHEN 'clear' THEN NULL ELSE ",
            $column,
            " END"
        )
    };
}

/// How a mark parameter `$n` sets a column in an insert: `now` the kept clock, and NULL
/// otherwise.
macro_rules! mark_insert {
    ($param:literal) => {
        concat!(
            "CASE WHEN ",
            $param,
            "::text = 'now' THEN ",
            clock!(),
            " END"
        )
    };
}

/// Inserts a row at version 1, unless the key is taken: `$4`–`$15` the row's columns from
/// `depth` to `admitted`, `$16` the `inadmissible_since` mark (`keep`, `clear` or `now`), `$17`
/// `judged_with`, `$18`–`$23` the tracker fields from `title` to `tracker_closed_at` (`$21`,
/// `assignees`, as JSON text), and `$24` and `$25` the `msw_state_since` and `waiting_since`
/// marks. Gives the version, or no row when the key is taken.
pub(super) const INSERT_ROW: &str = concat!(
    "INSERT INTO mintswarm.item_dag_nodes (project_id, repository, issue, depth, state, kind, \
     issue_type, labels, author, author_is_bot, surface, owner, unread_blockers, admissible, \
     admitted, inadmissible_since, judged_with, reconciled_at, row_version, title, short_title, \
     msw_state, assignees, tracker_updated_at, tracker_closed_at, msw_state_since, \
     waiting_since) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, ",
    mark_insert!("$16"),
    ", $17, ",
    clock!(),
    ", 1, $18, $19, $20, $21::text::jsonb, $22, $23, ",
    mark_insert!("$24"),
    ", ",
    mark_insert!("$25"),
    ") ON CONFLICT DO NOTHING RETURNING row_version"
);

/// Replaces a row at version `$26` and raises its version: `$4`–`$25` the parameters of
/// [`INSERT_ROW`]. Gives the new version, or no row when the row is not at `$26`.
pub(super) const UPDATE_ROW: &str = concat!(
    "UPDATE mintswarm.item_dag_nodes SET depth = $4, state = $5, kind = $6, issue_type = $7, \
     labels = $8, author = $9, author_is_bot = $10, surface = $11, owner = $12, \
     unread_blockers = $13, admissible = $14, admitted = $15, ",
    mark_update!("inadmissible_since", "$16"),
    ", judged_with = $17, title = $18, short_title = $19, msw_state = $20, \
     assignees = $21::text::jsonb, tracker_updated_at = $22, tracker_closed_at = $23, ",
    mark_update!("msw_state_since", "$24"),
    ", ",
    mark_update!("waiting_since", "$25"),
    ", reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 WHERE ",
    node_key!(),
    " AND row_version = $26 RETURNING row_version"
);

/// Writes `judged_with` `$5` to a row at version `$4`, stamps it and raises its version, for a
/// write of its edges alone. Gives the new version, or no row when the row is not at `$4`.
pub(super) const BUMP: &str = concat!(
    "UPDATE mintswarm.item_dag_nodes SET judged_with = $5, reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 WHERE ",
    node_key!(),
    " AND row_version = $4 RETURNING row_version"
);

/// Writes `judged_with` `$5` to a row at version `$4` and stamps it, keeping its version, for a
/// write that changes nothing. Gives the version, or no row when the row is not at `$4`.
pub(super) const STAMP: &str = concat!(
    "UPDATE mintswarm.item_dag_nodes SET judged_with = $5, reconciled_at = ",
    clock!(),
    " WHERE ",
    node_key!(),
    " AND row_version = $4 RETURNING row_version"
);

/// Deletes a key's outgoing edges and gives their targets.
pub(super) const DELETE_OUTGOING: &str = "DELETE FROM mintswarm.item_dag_edges \
     WHERE project_id = $1 AND src_repository = $2 AND src_issue = $3 \
     RETURNING dst_repository, dst_issue";

/// Inserts a stub in state `$4` at version 1, unless the key has a row. Gives the version, or
/// no row when the key has one.
pub(super) const INSERT_STUB: &str = concat!(
    "INSERT INTO mintswarm.item_dag_nodes \
     (project_id, repository, issue, depth, state, reconciled_at, row_version) \
     VALUES ($1, $2, $3, 'stub', $4, ",
    clock!(),
    ", 1) ON CONFLICT DO NOTHING RETURNING row_version"
);

/// Inserts an edge: `$1` the project, `$2` the kind, `$3` and `$4` the source, `$5` and `$6`
/// the target.
pub(super) const INSERT_EDGE: &str = "INSERT INTO mintswarm.item_dag_edges \
     (project_id, kind, src_repository, src_issue, dst_repository, dst_issue) \
     VALUES ($1, $2, $3, $4, $5, $6)";

/// Whether any edge points at a key.
pub(super) const POINTED_AT: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.item_dag_edges \
     WHERE project_id = $1 AND dst_repository = $2 AND dst_issue = $3)";

/// Turns a key's row into a stub in state `$4`, clearing everything a stub does not hold, and
/// raises its version. Gives the new version.
pub(super) const DEMOTE: &str = concat!(
    "UPDATE mintswarm.item_dag_nodes SET depth = 'stub', state = $4, kind = NULL, \
     issue_type = NULL, labels = '{}', author = NULL, author_is_bot = NULL, surface = NULL, owner = NULL, unread_blockers = 0, \
     admissible = false, admitted = false, inadmissible_since = NULL, judged_with = NULL, \
     title = NULL, short_title = NULL, msw_state = NULL, msw_state_since = NULL, \
     assignees = NULL, waiting_since = NULL, tracker_updated_at = NULL, \
     tracker_closed_at = NULL, reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 WHERE ",
    node_key!(),
    " RETURNING row_version"
);

/// Deletes a key's row; its edges go by cascade.
pub(super) const DELETE_ROW: &str =
    concat!("DELETE FROM mintswarm.item_dag_nodes WHERE ", node_key!());

/// Deletes every stub of project `$1` among the keys `$2` (repositories) and `$3` (issue
/// numbers) that no edge points at, and gives their keys.
pub(super) const DELETE_ORPHANS: &str = "DELETE FROM mintswarm.item_dag_nodes n \
     USING unnest($2::text[], $3::bigint[]) AS c(repository, issue) \
     WHERE n.project_id = $1 AND n.repository = c.repository AND n.issue = c.issue \
     AND n.depth = 'stub' AND NOT EXISTS (SELECT 1 FROM mintswarm.item_dag_edges e \
     WHERE e.project_id = n.project_id AND e.dst_repository = n.repository \
     AND e.dst_issue = n.issue) \
     RETURNING n.repository, n.issue";

/// The condition selecting one pull row by key: `$1` the project, `$2` the repository and `$3`
/// the number.
macro_rules! pull_key {
    () => {
        "project_id = $1 AND repository = $2 AND number = $3"
    };
}

/// The pull row of a key: its facts from `title` to `closed_at` (`requested_reviewers` as JSON
/// text), `head_item`, the link, and the plane's `phase`, `phase_since`, `ready_at`,
/// `reconciled_at` and `row_version`.
pub(super) const PULL_ROW: &str = concat!(
    "SELECT title, head_branch, head_sha, state, draft, requested_reviewers::text, \
     requested_teams, approved_by, changes_requested_by, created_at, updated_at, merged_at, \
     closed_at, head_item, item_repository, item_issue, phase, phase_since, ready_at, \
     reconciled_at, row_version FROM mintswarm.item_dag_pulls WHERE ",
    pull_key!()
);

/// Inserts a pull row at version 1, unless the key is taken: `$4`–`$19` the columns from `title`
/// to `item_issue` (`$9`, `requested_reviewers`, as JSON text), `$20` the phase and `$21` the
/// `ready_at` mark; `phase_since` is the kept clock. Gives the version, or no row when the key
/// is taken.
pub(super) const INSERT_PULL: &str = concat!(
    "INSERT INTO mintswarm.item_dag_pulls (project_id, repository, number, title, head_branch, \
     head_sha, state, draft, requested_reviewers, requested_teams, approved_by, \
     changes_requested_by, created_at, updated_at, merged_at, closed_at, head_item, \
     item_repository, item_issue, phase, phase_since, ready_at, reconciled_at, row_version) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::text::jsonb, $10, $11, $12, $13, $14, $15, \
     $16, $17, $18, $19, $20, ",
    clock!(),
    ", ",
    mark_insert!("$21"),
    ", ",
    clock!(),
    ", 1) ON CONFLICT DO NOTHING RETURNING row_version"
);

/// Replaces a pull row at version `$23` and raises its version: `$4`–`$20` the parameters of
/// [`INSERT_PULL`], `$21` the `phase_since` mark and `$22` the `ready_at` mark. Gives the new
/// version, or no row when the row is not at `$23`.
pub(super) const UPDATE_PULL: &str = concat!(
    "UPDATE mintswarm.item_dag_pulls SET title = $4, head_branch = $5, head_sha = $6, \
     state = $7, draft = $8, requested_reviewers = $9::text::jsonb, requested_teams = $10, \
     approved_by = $11, changes_requested_by = $12, created_at = $13, updated_at = $14, \
     merged_at = $15, closed_at = $16, head_item = $17, item_repository = $18, \
     item_issue = $19, phase = $20, ",
    mark_update!("phase_since", "$21"),
    ", ",
    mark_update!("ready_at", "$22"),
    ", reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 WHERE ",
    pull_key!(),
    " AND row_version = $23 RETURNING row_version"
);

/// Stamps a pull row at version `$4`, keeping its version, for a write that changes nothing.
/// Gives the version, or no row when the row is not at `$4`.
pub(super) const STAMP_PULL: &str = concat!(
    "UPDATE mintswarm.item_dag_pulls SET reconciled_at = ",
    clock!(),
    " WHERE ",
    pull_key!(),
    " AND row_version = $4 RETURNING row_version"
);

/// Deletes a pull row; gives its number, or no row when the key has none.
pub(super) const DELETE_PULL: &str = concat!(
    "DELETE FROM mintswarm.item_dag_pulls WHERE ",
    pull_key!(),
    " RETURNING number"
);

/// Links the pull rows of project `$1` whose `head_item` is issue `$3` and that are linked to
/// nothing to the node row of `$2` and `$3`, raising their versions and stamping them.
pub(super) const LINK_PULLS: &str = concat!(
    "UPDATE mintswarm.item_dag_pulls SET item_repository = $2, item_issue = $3, \
     reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 \
     WHERE project_id = $1 AND head_item = $3 AND item_issue IS NULL"
);

/// Clears the links of the pull rows linked to the node row of a key, raising their versions
/// and stamping them.
pub(super) const UNLINK_PULLS: &str = concat!(
    "UPDATE mintswarm.item_dag_pulls SET item_repository = NULL, item_issue = NULL, \
     reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 \
     WHERE project_id = $1 AND item_repository = $2 AND item_issue = $3"
);

/// The active set of project `$1`: each row with `admitted` or `admissible` set, and each stub
/// an admitted row in state `open` names as its `blocked_by` target, as its repository, issue
/// and depth, each once.
pub(super) const ACTIVE_SET: &str = "SELECT repository, issue, depth \
     FROM mintswarm.item_dag_nodes WHERE project_id = $1 AND (admitted OR admissible) \
     UNION SELECT n.repository, n.issue, n.depth FROM mintswarm.item_dag_nodes n \
     JOIN mintswarm.item_dag_edges e ON e.project_id = n.project_id \
     AND e.dst_repository = n.repository AND e.dst_issue = n.issue \
     JOIN mintswarm.item_dag_nodes s ON s.project_id = e.project_id \
     AND s.repository = e.src_repository AND s.issue = e.src_issue \
     WHERE n.project_id = $1 AND n.depth = 'stub' AND e.kind = 'blocked_by' \
     AND s.admitted AND s.state = 'open'";

/// Every pull row of project `$1`: its repository, number, `updated_at` and `closed_at`, and
/// whether it is linked.
pub(super) const PULL_STAMPS: &str = "SELECT repository, number, updated_at, closed_at, \
     item_issue IS NOT NULL FROM mintswarm.item_dag_pulls WHERE project_id = $1";

/// Every SQL text above, for the checks below.
#[cfg(test)]
const ALL: &[&str] = &[
    SNAPSHOT_BEGIN,
    ROLLBACK,
    ROW,
    OUTGOING,
    INCOMING,
    CURRENT,
    INSERT_ROW,
    UPDATE_ROW,
    BUMP,
    STAMP,
    DELETE_OUTGOING,
    INSERT_STUB,
    INSERT_EDGE,
    POINTED_AT,
    DEMOTE,
    DELETE_ROW,
    DELETE_ORPHANS,
    PULL_ROW,
    INSERT_PULL,
    UPDATE_PULL,
    STAMP_PULL,
    DELETE_PULL,
    LINK_PULLS,
    UNLINK_PULLS,
    ACTIVE_SET,
    PULL_STAMPS,
];

#[cfg(test)]
mod tests {
    use super::{
        ALL, BUMP, DEMOTE, INSERT_PULL, INSERT_ROW, INSERT_STUB, LINK_PULLS, STAMP, STAMP_PULL,
        UNLINK_PULLS, UPDATE_PULL, UPDATE_ROW,
    };

    /// The statements that stamp a row.
    const STAMPING: &[&str] = &[
        INSERT_ROW,
        UPDATE_ROW,
        BUMP,
        STAMP,
        INSERT_STUB,
        DEMOTE,
        INSERT_PULL,
        UPDATE_PULL,
        STAMP_PULL,
        LINK_PULLS,
        UNLINK_PULLS,
    ];

    #[test]
    fn every_stamp_is_the_kept_clock() {
        for text in STAMPING {
            assert!(text.contains("reconciled_at"), "{text}");
            assert!(text.contains(clock!()), "{text}");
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
            for table in ["item_dag_nodes", "item_dag_edges", "item_dag_pulls"] {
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
