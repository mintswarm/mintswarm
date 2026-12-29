//! Every SQL text [`PgItemDag`](super::PgItemDag) sends of its own, and nowhere else. The
//! locked transaction's control (`BEGIN`, the lock, the clock reading, `NOTIFY`, `COMMIT` and
//! `ROLLBACK`) and the snapshot's (`BEGIN` read-only and `ROLLBACK`) are the job queue's, in
//! `crate::queue`.
//!
//! - A write stamps `reconciled_at`, and `inadmissible_since`, `msw_state_since`,
//!   `waiting_since`, a pull row's `phase_since` and its `ready_at` when told to, with the clock
//!   the locked transaction kept, read back as `clock!()`, never with a bound time. Outside a
//!   locked transaction the setting is unset or empty, so a write statement sent there fails.
//! - The lock-free reads run in one [`Snapshot`](crate::queue::Snapshot), the read-only
//!   snapshot the job queue's lock-free reads share, begun and ended by its own statements in
//!   `crate::queue`, closed and taken out of the pool when it cannot roll back. They stamp
//!   nothing. A Control API read sends its project query ([`PROJECT`] or
//!   [`PROJECTS_PAGE`]) first, so the snapshot is fixed before any DAG table is named.
//! - The text sort keys of the Control API's pages compare under `COLLATE "C"`, byte order, as
//!   the memory store sorts, whatever the database's default collation.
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
         waiting_since, tracker_updated_at, tracker_closed_at, admitted_permission"
    };
}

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
/// marks, and `$26` `admitted_permission`. Gives the version, or no row when the key is taken.
pub(super) const INSERT_ROW: &str = concat!(
    "INSERT INTO mintswarm.item_dag_nodes (project_id, repository, issue, depth, state, kind, \
     issue_type, labels, author, author_is_bot, surface, owner, unread_blockers, admissible, \
     admitted, inadmissible_since, judged_with, reconciled_at, row_version, title, short_title, \
     msw_state, assignees, tracker_updated_at, tracker_closed_at, msw_state_since, \
     waiting_since, admitted_permission) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, ",
    mark_insert!("$16"),
    ", $17, ",
    clock!(),
    ", 1, $18, $19, $20, $21::text::jsonb, $22, $23, ",
    mark_insert!("$24"),
    ", ",
    mark_insert!("$25"),
    ", $26) ON CONFLICT DO NOTHING RETURNING row_version"
);

/// Replaces a row at version `$27` and raises its version: `$4`–`$26` the parameters of
/// [`INSERT_ROW`]. Gives the new version, or no row when the row is not at `$27`.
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
    ", admitted_permission = $26, reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 WHERE ",
    node_key!(),
    " AND row_version = $27 RETURNING row_version"
);

/// Writes `judged_with` `$5` and `admitted_permission` `$6` to a row at version `$4`, stamps it
/// and raises its version, for a write of its edges alone. Gives the new version, or no row when
/// the row is not at `$4`.
pub(super) const BUMP: &str = concat!(
    "UPDATE mintswarm.item_dag_nodes SET judged_with = $5, admitted_permission = $6, \
     reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 WHERE ",
    node_key!(),
    " AND row_version = $4 RETURNING row_version"
);

/// Writes `judged_with` `$5` and `admitted_permission` `$6` to a row at version `$4` and stamps
/// it, keeping its version, for a write that changes nothing. Gives the version, or no row when
/// the row is not at `$4`.
pub(super) const STAMP: &str = concat!(
    "UPDATE mintswarm.item_dag_nodes SET judged_with = $5, admitted_permission = $6, \
     reconciled_at = ",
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
     admitted_permission = NULL, title = NULL, short_title = NULL, msw_state = NULL, msw_state_since = NULL, \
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
/// nothing to the node row of `$2` and `$3`, raising their versions and stamping them, and
/// gives their keys.
pub(super) const LINK_PULLS: &str = concat!(
    "UPDATE mintswarm.item_dag_pulls SET item_repository = $2, item_issue = $3, \
     reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 \
     WHERE project_id = $1 AND head_item = $3 AND item_issue IS NULL \
     RETURNING repository, number"
);

/// Clears the links of the pull rows linked to the node row of a key, raising their versions
/// and stamping them, and gives their keys.
pub(super) const UNLINK_PULLS: &str = concat!(
    "UPDATE mintswarm.item_dag_pulls SET item_repository = NULL, item_issue = NULL, \
     reconciled_at = ",
    clock!(),
    ", row_version = row_version + 1 \
     WHERE project_id = $1 AND item_repository = $2 AND item_issue = $3 \
     RETURNING repository, number"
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

/// A time bound as integer microseconds since the Unix epoch, `$n::bigint`, as a `timestamptz`.
macro_rules! micros {
    ($param:literal) => {
        concat!(
            "(timestamptz 'epoch' + ",
            $param,
            "::bigint * interval '1 microsecond')"
        )
    };
}

/// The columns of a project, `p` its `projects` row: its id, the locator of its decision
/// tracker (empty when none), and its code repositories' hosts and names, in ASCII lower case
/// and byte order.
macro_rules! project_columns {
    () => {
        "SELECT p.project_id, coalesce((SELECT t.locator FROM mintswarm.project_trackers t \
         WHERE t.project_id = p.project_id AND t.tracker_key = p.decision_tracker), ''), \
         ARRAY(SELECT r.host FROM mintswarm.project_repositories r \
         WHERE r.project_id = p.project_id \
         ORDER BY lower(r.repository) COLLATE \"C\", r.repo_key COLLATE \"C\"), \
         ARRAY(SELECT lower(r.repository) FROM mintswarm.project_repositories r \
         WHERE r.project_id = p.project_id \
         ORDER BY lower(r.repository) COLLATE \"C\", r.repo_key COLLATE \"C\") \
         FROM mintswarm.projects p"
    };
}

/// The project `$1`. It names only the project tables, never a DAG table.
pub(super) const PROJECT: &str = concat!(project_columns!(), " WHERE p.project_id = $1");

/// A page of projects after the id `$1` (none when NULL), at most `$2`, in byte order of id.
pub(super) const PROJECTS_PAGE: &str = concat!(
    project_columns!(),
    " WHERE ($1::text IS NULL OR p.project_id COLLATE \"C\" > $1::text COLLATE \"C\") \
     ORDER BY p.project_id COLLATE \"C\" LIMIT $2"
);

/// The columns of a node row `n` read by the Control API: [`node_columns`] and then its issue.
macro_rules! listed_columns {
    () => {
        concat!(
            "SELECT ",
            node_columns!(),
            ", issue FROM mintswarm.item_dag_nodes n"
        )
    };
}

/// A page of the full rows of project `$1` in repository `$2`, newest `tracker_updated_at`
/// first, rows without one last, then by issue, highest first; at most `$13`. The filters are
/// `$3` `msw_state` values, `$4` whether the state counts as open, `$5` kinds, `$6` a person
/// assignee's login (case-insensitive), `$7` whether `waiting_since` is set, `$8` `admitted`,
/// `$9` the issue of the `parent` edge's target in the row's repository and `$10` a lower
/// bound on `tracker_updated_at`, each ignored when NULL. `$11` (microseconds, NULL for no time)
/// and `$12` (the issue, NULL for the first page) are the cursor.
pub(crate) const ITEMS_PAGE: &str = concat!(
    listed_columns!(),
    " WHERE n.project_id = $1 AND n.repository = $2 AND n.depth = 'full' \
     AND ($3::text[] IS NULL OR n.msw_state = ANY($3::text[])) \
     AND ($4::boolean IS NULL OR (n.state IN ('open', 'unknown')) = $4::boolean) \
     AND ($5::text[] IS NULL OR n.kind = ANY($5::text[])) \
     AND ($6::text IS NULL OR EXISTS (SELECT 1 FROM jsonb_array_elements(n.assignees) a \
     WHERE lower(a->>'login') = lower($6::text) AND NOT (a->>'bot')::boolean)) \
     AND ($7::boolean IS NULL OR (n.waiting_since IS NOT NULL) = $7::boolean) \
     AND ($8::boolean IS NULL OR n.admitted = $8::boolean) \
     AND ($9::bigint IS NULL OR EXISTS (SELECT 1 FROM mintswarm.item_dag_edges e \
     WHERE e.project_id = n.project_id AND e.kind = 'parent' \
     AND e.src_repository = n.repository AND e.src_issue = n.issue \
     AND e.dst_repository = n.repository AND e.dst_issue = $9::bigint)) \
     AND ($10::timestamptz IS NULL OR n.tracker_updated_at > $10::timestamptz) \
     AND ($12::bigint IS NULL OR CASE WHEN $11::bigint IS NULL \
     THEN n.tracker_updated_at IS NULL AND n.issue < $12::bigint \
     ELSE n.tracker_updated_at < ",
    micros!("$11"),
    " OR (n.tracker_updated_at = ",
    micros!("$11"),
    " AND n.issue < $12::bigint) OR n.tracker_updated_at IS NULL END) \
     ORDER BY n.tracker_updated_at DESC NULLS LAST, n.issue DESC LIMIT $13"
);

/// The row of a key, full or stub, with the columns of [`ITEMS_PAGE`].
pub(super) const ITEM_ONE: &str = concat!(
    listed_columns!(),
    " WHERE n.project_id = $1 AND n.repository = $2 AND n.issue = $3"
);

/// The outgoing edges of the rows of project `$1` in repository `$2` with the issues `$3`: each
/// with its source's issue, its kind, its target, and the target's state and depth.
pub(super) const OUTGOING_OF: &str = "SELECT e.src_issue, e.kind, e.dst_repository, e.dst_issue, \
     n.state, n.depth FROM mintswarm.item_dag_edges e JOIN mintswarm.item_dag_nodes n \
     ON n.project_id = e.project_id AND n.repository = e.dst_repository \
     AND n.issue = e.dst_issue \
     WHERE e.project_id = $1 AND e.src_repository = $2 AND e.src_issue = ANY($3::bigint[])";

/// The incoming edges of the rows of project `$1` in repository `$2` with the issues `$3`: each
/// with its target's issue, its kind, its source, and the source's state and depth.
pub(super) const INCOMING_OF: &str = "SELECT e.dst_issue, e.kind, e.src_repository, e.src_issue, \
     n.state, n.depth FROM mintswarm.item_dag_edges e JOIN mintswarm.item_dag_nodes n \
     ON n.project_id = e.project_id AND n.repository = e.src_repository \
     AND n.issue = e.src_issue \
     WHERE e.project_id = $1 AND e.dst_repository = $2 AND e.dst_issue = ANY($3::bigint[])";

/// The columns of a pull row read by the Control API: those of [`PULL_ROW`], then its
/// repository and number.
macro_rules! pull_columns {
    () => {
        "SELECT title, head_branch, head_sha, state, draft, requested_reviewers::text, \
         requested_teams, approved_by, changes_requested_by, created_at, updated_at, merged_at, \
         closed_at, head_item, item_repository, item_issue, phase, phase_since, ready_at, \
         reconciled_at, row_version, repository, number FROM mintswarm.item_dag_pulls"
    };
}

/// The pull rows of project `$1` linked to the rows in repository `$2` with the issues `$3`, by
/// repository in byte order and number.
pub(super) const PULLS_OF_ITEMS: &str = concat!(
    pull_columns!(),
    " WHERE project_id = $1 AND item_repository = $2 AND item_issue = ANY($3::bigint[]) \
     ORDER BY repository COLLATE \"C\", number"
);

/// The repository and number of each pull row of project `$1` linked to issue `$2` whose number
/// is `$3`, by repository in byte order.
pub(super) const PULLS_LINKED_TO_ITEM: &str = "SELECT repository, number \
     FROM mintswarm.item_dag_pulls WHERE project_id = $1 AND item_issue = $2 AND number = $3 \
     ORDER BY repository COLLATE \"C\"";

/// A page of the pull rows of project `$1`, newest `updated_at` first, rows without one last,
/// then by repository in byte order and number; at most `$11`. The filters are `$2`
/// repositories, `$3` phases, `$4` the linked issue in the tracker repository `$12`, `$5`
/// whether linked, `$6` whether open and `$7` a lower bound on `updated_at`, each ignored when
/// NULL. `$8` (microseconds, NULL for no
/// time), `$9` (the repository) and `$10` (the number, NULL for the first page) are the cursor.
pub(crate) const PULLS_PAGE: &str = concat!(
    pull_columns!(),
    " WHERE project_id = $1 \
     AND ($2::text[] IS NULL OR repository = ANY($2::text[])) \
     AND ($3::text[] IS NULL OR phase = ANY($3::text[])) \
     AND ($4::bigint IS NULL OR (item_repository = $12::text AND item_issue = $4::bigint)) \
     AND ($5::boolean IS NULL OR (item_issue IS NOT NULL) = $5::boolean) \
     AND ($6::boolean IS NULL OR (state = 'open') = $6::boolean) \
     AND ($7::timestamptz IS NULL OR updated_at > $7::timestamptz) \
     AND ($10::bigint IS NULL OR CASE WHEN $8::bigint IS NULL \
     THEN updated_at IS NULL \
     AND (repository COLLATE \"C\", number) > ($9::text COLLATE \"C\", $10::bigint) \
     ELSE updated_at < ",
    micros!("$8"),
    " OR (updated_at = ",
    micros!("$8"),
    " AND (repository COLLATE \"C\", number) > ($9::text COLLATE \"C\", $10::bigint)) \
     OR updated_at IS NULL END) \
     ORDER BY updated_at DESC NULLS LAST, repository COLLATE \"C\", number LIMIT $11"
);

/// The pull row of a key, with the columns of [`PULLS_PAGE`].
pub(crate) const PULL_ONE: &str = concat!(pull_columns!(), " WHERE ", pull_key!());

/// The state and depth of the node rows of project `$1` with the keys `$2` (repositories) and
/// `$3` (issue numbers), each with its key.
pub(super) const NODES_OF: &str = "SELECT n.repository, n.issue, n.state, n.depth \
     FROM mintswarm.item_dag_nodes n \
     JOIN unnest($2::text[], $3::bigint[]) AS c(repository, issue) \
     ON n.repository = c.repository AND n.issue = c.issue \
     WHERE n.project_id = $1";

/// Adds the source items `$4` (repositories) and `$5` (issue numbers) of the node row of a
/// key, skipping the pairs already held, and gives each pair it added.
pub(super) const INSERT_SOURCES: &str = "INSERT INTO mintswarm.item_sources \
     (project_id, repository, issue, source_repository, source_issue) \
     SELECT $1, $2, $3, s.repository, s.issue \
     FROM unnest($4::text[], $5::bigint[]) AS s(repository, issue) \
     ON CONFLICT DO NOTHING RETURNING source_repository, source_issue";

/// The source items of the node row of a key, each as its repository and issue number.
pub(super) const SOURCES_OF: &str = concat!(
    "SELECT source_repository, source_issue FROM mintswarm.item_sources WHERE ",
    node_key!()
);

/// Every SQL text above, for the checks below.
#[cfg(test)]
const ALL: &[&str] = &[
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
    PROJECT,
    PROJECTS_PAGE,
    ITEMS_PAGE,
    ITEM_ONE,
    OUTGOING_OF,
    INCOMING_OF,
    PULLS_OF_ITEMS,
    PULLS_LINKED_TO_ITEM,
    PULLS_PAGE,
    PULL_ONE,
    NODES_OF,
    INSERT_SOURCES,
    SOURCES_OF,
];

#[cfg(test)]
mod tests {
    use super::{
        ALL, BUMP, DEMOTE, INSERT_PULL, INSERT_ROW, INSERT_STUB, LINK_PULLS, PROJECT,
        PROJECTS_PAGE, STAMP, STAMP_PULL, UNLINK_PULLS, UPDATE_PULL, UPDATE_ROW,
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
    fn the_project_queries_name_no_dag_table() {
        for text in [PROJECT, PROJECTS_PAGE] {
            assert!(!text.contains("item_dag_"), "{text}");
        }
    }

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in [
                "item_dag_nodes",
                "item_dag_edges",
                "item_dag_pulls",
                "item_sources",
                "projects",
                "project_trackers",
                "project_repositories",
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
