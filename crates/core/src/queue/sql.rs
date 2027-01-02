//! Every SQL text [`PgJobQueue`](super::PgJobQueue), [`LockedTx`](super::LockedTx) and
//! [`Snapshot`](super::locked::Snapshot) send, and nowhere else. The transaction control `BEGIN`,
//! `COMMIT` and `ROLLBACK`, and the local lock wait `LOCK_TIMEOUT` that `renew_unless_revoked`
//! sends through `LimitedTx`, are the shared client's, in `limited/sql.rs`, re-exported here and
//! listed in `ALL` with the rest. The lock-free reads of the work-item DAG and of the ticket
//! drafts run in the same `Snapshot`, so its [`SNAPSHOT_BEGIN`] and [`ROLLBACK`] are here too.
//!
//! Each time a statement stamps or compares `lease_expires_at`, `not_before`, `open_since`,
//! `assigned_at`, `lease_granted_at`, `refused_at`, `phase2_ready_at`, `last_seen`, `opened_at`,
//! `closed_at`, `deadline_at`, `home_away_since`, `issued_at`, `sent_at` or `settled_at`, it reads
//! the Postgres clock:
//!
//! - in a locking transaction, the one reading [`CLOCK`] takes right after the lock is granted
//!   and keeps for the rest of the transaction, read back as `clock!()`. All of a primitive's
//!   stamps are one instant, and a wait for the lock neither shortens a lease nor back-dates a
//!   stamp, as `now()`, the transaction's start, before the lock wait, would;
//! - in the lock-free [`RENEW`], [`RENEW_HELD`], [`ANY_EXPIRED`], [`NEXT_PLANE_DUE`],
//!   [`PRUNE_ATTEMPTS`], [`ANY_TO_ASSIGN`], the presence writes, [`RUNNER_ROW`], the Control
//!   API's [`JOBS_PROJECT`], [`JOB_ONE`] and [`BUDGET_OF_PROJECT`], the runner directives'
//!   [`RUNNER_DIRECTIVE_SEND`] and [`RUNNER_DIRECTIVE_SETTLE`], and the lease grace
//!   [`LEASE_GRACE`], `statement_timestamp()`, the time that statement began.
//!
//! A window is written `<clock> + make_interval(secs => -$n::double precision) < column`, with
//! the bound in seconds. A runner-supplied time is read only after `rfc3339!` holds, inside a
//! `CASE`.
//!
//! A bound parameter only ever reaches a stamped column as a duration added to one of the two,
//! as `… + make_interval(secs => $n)`. The one bound time a statement compares is
//! [`STAGE_RUNS`]'s keyset, with the union's `started_at` alias and never with a stamped column:
//! it is a Postgres reading the plane served on the previous page and sets only where the page
//! starts. The tests at the end of this file check that rule over
//! `ALL`, check which statements read which clock, check that only [`PLANE_TIME`], a statement
//! on its own, reads `now()`, and check that `postgres.rs`, `interactions.rs`, `assignees.rs`,
//! `locked.rs`, `question_sets.rs`, `runner_directives.rs`, the work-item DAG's
//! `item_dag/postgres.rs`, the runner link's `runner_link.rs`, `runner_link/directive_feed.rs`
//! and `runner_link/question_set.rs`, and the other files the test lists hold no SQL text of
//! their own.
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

/// The columns of a job row, read by [`crate::queue::rows::job`], with the job aliased `j`.
macro_rules! job_columns {
    () => {
        "j.id, j.work_item_id, j.project_id, j.issue, j.kind, j.executor, j.status, \
         j.requirements::text, j.payload::text, j.priority, j.not_before, j.open_since, \
         j.created_at, j.attempts, j.gate_rounds, j.coalesce_key, j.rerun, j.assigned_runner, \
         j.assigned_at, j.last_executor, j.lease_holder, j.lease_attempt, j.lease_expires_at, \
         j.lease_epoch, j.lease_granted_at, j.refused_at"
    };
}

/// The plane's clock in a locking transaction: the reading [`CLOCK`] keeps, as microseconds
/// since the Unix epoch, so that it reads back exactly whatever the session's `TimeZone` and
/// `DateStyle`. Outside a locking transaction the setting is unset or empty, so a statement
/// that reads it fails.
macro_rules! clock {
    () => {
        concat!(
            "(timestamptz 'epoch' + ",
            "current_setting('mintswarm.clock')::bigint * interval '1 microsecond')"
        )
    };
}

/// The clock a shared expression reads: `kept`, the locking transaction's reading, as
/// `clock!()`, or `statement`, the lock-free statement's own `statement_timestamp()`.
macro_rules! at_clock {
    (kept) => {
        clock!()
    };
    (statement) => {
        "statement_timestamp()"
    };
}

/// Whether the job `j`, of the work item `w` or none, is ready as `Job::ready` reads it but for
/// its `not_before`: `o` its kind's override of `max_attempts`, if any, and `$default` the
/// parameter with the default one. [`TAKE`] and [`NEXT_PLANE_DUE`] share it: a job the second
/// called due and the first refused would make the executor take without pause.
macro_rules! ready_but_for_time {
    ($default:literal) => {
        concat!(
            "j.status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
             AND NOT coalesce(w.paused, false) \
             AND j.refused_at IS NULL \
             AND j.attempts < coalesce(o.max_attempts, ",
            $default,
            "::bigint) \
             AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id)"
        )
    };
}

/// The time the parameter `$p` holds as whole microseconds since the Unix epoch, as a
/// `timestamptz`: a bound time for a keyset or a filter, never a stamp.
macro_rules! micros {
    ($p:literal) => {
        concat!(
            "(timestamptz 'epoch' + ",
            $p,
            "::bigint * interval '1 microsecond')"
        )
    };
}

/// Whether the text `$t` is an RFC 3339 time Postgres reads as the instant it names: the
/// pattern refuses `now`, `yesterday`, zone-less and DateStyle forms, and `pg_input_is_valid`
/// refuses a well-formed but invalid date. A runner-supplied time is cast only under a `CASE`
/// on this test, so an unreadable value never fails a statement.
macro_rules! rfc3339 {
    ($t:literal) => {
        concat!(
            "(",
            $t,
            " ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt][0-9]{2}:[0-9]{2}:[0-9]{2}(\\.[0-9]+)?",
            "([Zz]|[+-][0-9]{2}:[0-9]{2})$' AND pg_input_is_valid(",
            $t,
            ", 'timestamptz'))"
        )
    };
}

/// Whether the runner `r` has said hello and was seen within the liveness window of `$n`
/// seconds at the clock. A registered runner that never said hello has no instance holding its
/// stream, so it is not live.
macro_rules! runner_live {
    ($clock:ident, $n:literal) => {
        concat!(
            "(r.last_seen > ",
            at_clock!($clock),
            " + make_interval(secs => -",
            $n,
            "::double precision) AND r.connected_instance IS NOT NULL)"
        )
    };
}

/// Whether the runner `r`'s harness account is throttled at the clock.
macro_rules! runner_throttled {
    ($clock:ident) => {
        concat!(
            "coalesce(r.throttled_until > ",
            at_clock!($clock),
            ", false)"
        )
    };
}

/// Whether one of the runner `r`'s budget limits is at or above 100 % and not reset at the
/// clock: its `resets_at` is absent, unreadable, or later than the clock.
macro_rules! runner_budget_exhausted {
    ($clock:ident) => {
        concat!(
            "EXISTS (SELECT 1 FROM jsonb_array_elements(CASE WHEN jsonb_typeof(r.budget) = 'array' \
             THEN r.budget ELSE '[]'::jsonb END) AS l(v) \
             WHERE CASE WHEN jsonb_typeof(l.v -> 'used_percent') = 'number' \
             THEN (l.v ->> 'used_percent')::double precision >= 100 ELSE false END \
             AND CASE WHEN ",
            rfc3339!("(l.v ->> 'resets_at')"),
            " THEN (l.v ->> 'resets_at')::timestamptz > ",
            at_clock!($clock),
            " ELSE true END)"
        )
    };
}

/// Whether the work item `$item` has started its phase 2: it holds no implement job, of kind
/// `$implement`, that was never leased, and holds a job of one of the phase-2 kinds `$kinds`.
/// False for a job with no work item.
macro_rules! item_started {
    ($item:literal, $kinds:literal, $implement:literal) => {
        concat!(
            "(",
            $item,
            " IS NOT NULL AND NOT EXISTS (SELECT 1 FROM mintswarm.jobs i \
             WHERE i.work_item_id = ",
            $item,
            " AND i.kind = ",
            $implement,
            "::text AND i.last_executor IS NULL) \
             AND EXISTS (SELECT 1 FROM mintswarm.jobs p WHERE p.work_item_id = ",
            $item,
            " AND p.kind = ANY(",
            $kinds,
            "::text[])))"
        )
    };
}

/// The columns the claim order classes an assigner candidate by, after its `capacity` blocker,
/// its home runner, its run, its stamp and whether its grace has passed:
/// none for `plain`, and for `classed` its `phase2_ready_at` and whether its work item has
/// started its phase 2, `$9` the phase-2 kinds and `$10` the implement kind.
macro_rules! class_columns {
    (plain) => {
        ""
    };
    (classed) => {
        concat!(
            ", j.phase2_ready_at, ",
            item_started!("j.work_item_id", "$9", "$10")
        )
    };
}

/// Whether the runner `r` fits a job of the project `$project` as far as SQL sees, at the clock,
/// `$n` the liveness window in seconds: live, `online`, a worker of that project, not throttled,
/// and its budget not used up.
macro_rules! runner_fits_as_sql_sees {
    ($clock:ident, $n:literal, $project:literal) => {
        concat!(
            runner_live!($clock, $n),
            " AND r.state = 'online' AND r.mode = 'worker' AND r.project_id = ",
            $project,
            " AND NOT ",
            runner_throttled!($clock),
            " AND NOT ",
            runner_budget_exhausted!($clock)
        )
    };
}

/// Whether the home runner of the run `h` that the job `j` of the work item `w` is bound to is
/// present as far as SQL sees, at the clock, `$4` the liveness window in seconds: its runners
/// row is live, `online` and a worker of the job's project. Neither its throttle nor its budget
/// counts, so a home held back only by them is present. A home with no runners row, a pruned
/// one included, is not.
macro_rules! home_present {
    ($clock:ident) => {
        concat!(
            "EXISTS (SELECT 1 FROM mintswarm.runners r WHERE r.runner_id = h.home_runner AND ",
            runner_live!($clock, "$4"),
            " AND r.state = 'online' AND r.mode = 'worker' \
             AND r.project_id = coalesce(j.project_id, w.project_id))"
        )
    };
}

/// Whether the job `j` is stamped and its project's affinity grace has passed since the stamp,
/// at the clock: the stamp is before the clock less the grace, `g.seconds` for a project that
/// sets its own and `$8` the default, in seconds.
macro_rules! past_grace {
    ($clock:ident) => {
        concat!(
            "(j.home_away_since IS NOT NULL AND j.home_away_since < ",
            at_clock!($clock),
            " + make_interval(secs => -coalesce(g.seconds, $8::double precision)))"
        )
    };
}

/// The common table expressions of the assigner's statements: `overrides`, the per-kind
/// overrides of `max_attempts` from `$2` and `$3`, and `graces`, the affinity grace of each
/// project that sets its own, from `$6` and `$7` in seconds.
macro_rules! assign_with {
    () => {
        "WITH overrides(kind, max_attempts) AS (\
         SELECT * FROM unnest($2::text[], $3::bigint[])), \
         graces(project, seconds) AS (\
         SELECT * FROM unnest($6::text[], $7::double precision[])) "
    };
}

/// The tables the assigner's statements read a job `j` with: its work item `w`, its kind's
/// override `o`, its assigned runner's presence row `r`, the active run it is bound to `h` and
/// its project's grace `g`.
macro_rules! assign_joins {
    () => {
        " FROM mintswarm.jobs j \
         LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
         LEFT JOIN overrides o ON o.kind = j.kind \
         LEFT JOIN mintswarm.runners r ON r.runner_id = j.assigned_runner \
         LEFT JOIN mintswarm.pipeline_runs h ON h.run_id = j.bound_run AND h.status = 'active' \
         LEFT JOIN graces g ON g.project = coalesce(j.project_id, w.project_id)"
    };
}

/// Whether the job `j`, read through `assign_joins!`, is a runner job an assigner pass handles,
/// at the clock: `$1` the default `max_attempts`, `$4` the liveness window and `$5` the
/// assignment timeout, both in seconds, and `$8` the default affinity grace.
///
/// A job is a runner job, `open` or `failed`, past `not_before`, not refused, not exhausted,
/// in a work item that is not paused, and blocked by nothing but its own `capacity` edge, as
/// `Job::ready` with that edge left out. A job with no standing home, one bound to no run or to
/// a run that is not active or has no home, counts when it is unassigned or has a `capacity`
/// blocker, when its runner is not live, when its runner is live but does not fit as far as SQL
/// sees (state, mode, project, throttle, budget), or when it is stale. A job whose run's home
/// stands counts when it has a `capacity` blocker, when it is not assigned to the home and the
/// home fits as far as SQL sees, when it is unstamped and its home is not `home_present!`, when
/// it is stamped and its home is `home_present!`, when it is stamped and its grace has passed,
/// or when it is assigned to the home and stale.
macro_rules! assign_selects {
    ($clock:ident) => {
        concat!(
            "j.executor = 'EXECUTOR_RUNNER' \
             AND j.status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
             AND j.not_before <= ",
            at_clock!($clock),
            " AND NOT coalesce(w.paused, false) \
             AND j.refused_at IS NULL \
             AND j.attempts < coalesce(o.max_attempts, $1::bigint) \
             AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b \
             WHERE b.blocked_id = j.id AND b.reason <> 'BLOCK_REASON_CAPACITY') \
             AND ((h.home_runner IS NULL AND (j.assigned_runner IS NULL \
             OR EXISTS (SELECT 1 FROM mintswarm.job_blocks b \
             WHERE b.blocked_id = j.id AND b.reason = 'BLOCK_REASON_CAPACITY') \
             OR r.runner_id IS NULL \
             OR NOT (",
            runner_live!($clock, "$4"),
            ") OR r.state <> 'online' OR r.mode <> 'worker' \
             OR r.project_id IS DISTINCT FROM coalesce(j.project_id, w.project_id) \
             OR ",
            runner_throttled!($clock),
            " OR ",
            runner_budget_exhausted!($clock),
            " OR ",
            assignment_stale!($clock),
            ")) OR (h.home_runner IS NOT NULL AND (EXISTS (SELECT 1 FROM mintswarm.job_blocks b \
             WHERE b.blocked_id = j.id AND b.reason = 'BLOCK_REASON_CAPACITY') \
             OR (j.assigned_runner IS DISTINCT FROM h.home_runner \
             AND EXISTS (SELECT 1 FROM mintswarm.runners r WHERE r.runner_id = h.home_runner AND ",
            runner_fits_as_sql_sees!($clock, "$4", "coalesce(j.project_id, w.project_id)"),
            ")) OR (j.home_away_since IS NULL AND NOT ",
            home_present!($clock),
            ") OR (j.home_away_since IS NOT NULL AND ",
            home_present!($clock),
            ") OR ",
            past_grace!($clock),
            " OR (j.assigned_runner = h.home_runner AND ",
            assignment_stale!($clock),
            "))))"
        )
    };
}

/// The runner jobs an assigner pass handles, at the clock, as `assign_selects!` selects them,
/// with the job aliased `j` and the tables of `assign_joins!`: `$1` the default `max_attempts`,
/// `$2` and `$3` the per-kind overrides' kinds and maxima, `$4` the liveness window and `$5`
/// the assignment timeout, both in seconds, and `$6`, `$7` and `$8` the projects that set their
/// own affinity grace, their graces and the default one, in seconds.
macro_rules! assign_candidates_from {
    ($clock:ident, $columns:ident) => {
        concat!(
            assign_with!(),
            "SELECT ",
            job_columns!(),
            ", coalesce(j.project_id, w.project_id), coalesce(j.issue, w.issue), ",
            assignment_stale!($clock),
            ", (SELECT min(b.blocker_id) FROM mintswarm.job_blocks b \
             WHERE b.blocked_id = j.id AND b.reason = 'BLOCK_REASON_CAPACITY'), h.home_runner, \
             CASE WHEN h.home_runner IS NOT NULL THEN h.run_id::text END, \
             j.home_away_since IS NOT NULL, ",
            past_grace!($clock),
            class_columns!($columns),
            assign_joins!(),
            " WHERE ",
            assign_selects!($clock)
        )
    };
}

/// The stamped jobs an assigner pass sweeps, at the clock, with the parameters of
/// `assign_candidates_from!`: those the candidate selection does not select whose run has no
/// standing home, or whose home is `home_present!`. Each gives its id, its project, its
/// requirements, the home runner of the active run it is bound to, and whether it has none.
macro_rules! sweep_targets_from {
    ($clock:ident) => {
        concat!(
            assign_with!(),
            "SELECT j.id, coalesce(j.project_id, w.project_id), j.requirements::text, \
             h.home_runner, h.home_runner IS NULL",
            assign_joins!(),
            " WHERE j.home_away_since IS NOT NULL AND (h.home_runner IS NULL OR ",
            home_present!($clock),
            ") AND NOT coalesce((",
            assign_selects!($clock),
            "), false)"
        )
    };
}

/// Whether job `j`'s assignment is stale at the clock under the timeout `$5`, as `Job::stale`
/// counts it: assigned, and the latest of `assigned_at`, `open_since` and `not_before` before
/// the clock less the timeout.
macro_rules! assignment_stale {
    ($clock:ident) => {
        concat!(
            "(j.assigned_at IS NOT NULL AND greatest(j.assigned_at, j.open_since, j.not_before) < ",
            at_clock!($clock),
            " + make_interval(secs => -$5::double precision))"
        )
    };
}

/// `BEGIN`, which opens a locking transaction, and `COMMIT` and `ROLLBACK`, which end one, are
/// the shared client's (`limited/sql.rs`), and listed in `ALL` here, with `LOCK_TIMEOUT`, the
/// local lock wait `LimitedTx` sets for `renew_unless_revoked`. Only the client itself sends
/// `COMMIT` and `LOCK_TIMEOUT`, so outside the tests no statement here names them.
pub(super) use crate::limited::sql::{BEGIN, ROLLBACK};
#[cfg(test)]
pub(super) use crate::limited::sql::{COMMIT, LOCK_TIMEOUT};

/// Opens a lock-free read, a [`Snapshot`](super::locked::Snapshot): one read-only snapshot, so
/// the read's statements see one committed state. [`ROLLBACK`] ends it.
pub(super) const SNAPSHOT_BEGIN: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY";

/// The transaction's local lock wait and idle limit, in milliseconds, as `$1` and `$2`: the
/// same as `SET LOCAL`, with the values bound.
pub(super) const SETTINGS: &str = "SELECT set_config('lock_timeout', $1, true), \
     set_config('idle_in_transaction_session_timeout', $2, true)";

/// The queue's lock, `$1` the key: the first statement of every locking transaction that
/// reads or writes.
pub(super) const LOCK: &str = "SELECT pg_advisory_xact_lock($1)";

/// Reads the plane's clock once the lock is granted and keeps the reading, local to the
/// transaction, for `clock!()`: the statement right after [`LOCK`]. The reading is kept as
/// whole microseconds since the Unix epoch, a `timestamptz`'s own resolution, not as the
/// timestamp's text, which the session's `TimeZone` and `DateStyle` shape and which does not
/// always read back as the same instant.
pub(super) const CLOCK: &str = "SELECT set_config('mintswarm.clock', \
     (extract(epoch FROM statement_timestamp()) * 1000000)::bigint::text, true)";

/// Wakes every listener once the transaction commits.
pub(super) const NOTIFY: &str = "NOTIFY msw_jobs";

/// Wakes every runner link's directive feeds once the transaction that issued a runner directive
/// commits, on any commit, a quiet one included.
pub(super) const NOTIFY_RUNNER_DIRECTIVES: &str = "NOTIFY msw_directives";

/// The plane's clock. It runs as a statement on its own, so `now()` here is that statement's
/// time, the same reading `statement_timestamp()` gives.
pub(super) const PLANE_TIME: &str = "SELECT now()";

/// The id of the work item of project `$1` and number `$2`, inserted with kind `$3` and the
/// parent of number `$4`, if that has a work item, when there is none. The lock serialises
/// writers, so the select sees any row an earlier transaction inserted.
pub(super) const UPSERT_WORK_ITEM: &str = "WITH inserted AS (\
     INSERT INTO mintswarm.work_items (project_id, issue, kind, parent_id) \
     SELECT $1::text, $2::bigint, $3::text, (SELECT p.id FROM mintswarm.work_items p \
                         WHERE p.project_id = $1::text AND p.issue = $4::bigint) \
     WHERE NOT EXISTS (SELECT 1 FROM mintswarm.work_items w \
                       WHERE w.project_id = $1::text AND w.issue = $2::bigint) \
     RETURNING id) \
     SELECT id FROM inserted \
     UNION ALL \
     SELECT w.id FROM mintswarm.work_items w \
     WHERE w.project_id = $1::text AND w.issue = $2::bigint";

/// Inserts a job with `$11` counted failures, created at the plane's clock; `not_before` is that
/// clock plus `$9` seconds.
pub(super) const INSERT_JOB: &str = concat!(
    "INSERT INTO mintswarm.jobs \
     (work_item_id, project_id, issue, kind, executor, requirements, payload, priority, \
      not_before, coalesce_key, created_at, attempts) \
     VALUES ($1, $2, $3, $4, $5, $6::text::jsonb, $7::text::jsonb, $8, ",
    clock!(),
    " + make_interval(secs => $9), $10, ",
    clock!(),
    ", $11) RETURNING id"
);

/// Whether job `$1` is among the transitive blockers of job `$2`, `$2` itself included: an
/// edge "`$1` blocked by `$2`" would close a cycle.
pub(super) const CLOSES_CYCLE: &str = "WITH RECURSIVE blockers(id) AS (\
     SELECT $2::bigint \
     UNION \
     SELECT b.blocker_id FROM mintswarm.job_blocks b JOIN blockers ON b.blocked_id = blockers.id) \
     SELECT EXISTS (SELECT 1 FROM blockers WHERE id = $1::bigint)";

/// Inserts the edge "`$1` blocked by `$2`" for reason `$3`; an existing edge is kept as it is.
pub(super) const INSERT_EDGE: &str = "INSERT INTO mintswarm.job_blocks \
     (blocked_id, blocker_id, reason) VALUES ($1, $2, $3) \
     ON CONFLICT (blocked_id, blocker_id) DO NOTHING";

/// Removes the edge "`$1` blocked by `$2`".
pub(super) const DELETE_EDGE: &str =
    "DELETE FROM mintswarm.job_blocks WHERE blocked_id = $1 AND blocker_id = $2";

/// The jobs blocked by any of `$1` that are not themselves among `$1`.
pub(super) const DEPENDANTS: &str = "SELECT DISTINCT b.blocked_id FROM mintswarm.job_blocks b \
     WHERE b.blocker_id = ANY($1) AND NOT (b.blocked_id = ANY($1))";

/// Of the jobs `$1`, those left with no blocker join the open list again. Gives each one's id and
/// whether it has an interaction record.
pub(super) const REFRESH_OPEN_SINCE: &str = concat!(
    "UPDATE mintswarm.jobs j SET open_since = ",
    clock!(),
    " WHERE j.id = ANY($1) \
     AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id) \
     RETURNING j.id, EXISTS (SELECT 1 FROM mintswarm.interactions i WHERE i.job_id = j.id)"
);

/// Of the jobs `$1`, the live ones with an interaction record and no blocker, whatever their
/// status, in order.
pub(super) const UNBLOCKED: &str = "SELECT j.id FROM mintswarm.jobs j WHERE j.id = ANY($1) \
     AND EXISTS (SELECT 1 FROM mintswarm.interactions i WHERE i.job_id = j.id) \
     AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id) \
     ORDER BY j.id";

/// Deletes the jobs `$1`, with their edges and checkpoints by cascade, and gives their work
/// items.
pub(super) const DELETE_JOBS: &str =
    "DELETE FROM mintswarm.jobs WHERE id = ANY($1) RETURNING work_item_id";

/// Deletes those of the work items `$1` that are left with no job, closes the assumptions and
/// the messages of each one's project and issue at the plane's clock, since nobody can overrule
/// the ones or take in the others any more, and deletes its drafts. An assumption or a message
/// that is closed already keeps its time.
pub(super) const DELETE_EMPTY_WORK_ITEMS: &str = concat!(
    "WITH emptied AS (\
     DELETE FROM mintswarm.work_items w \
     WHERE w.id = ANY($1) \
     AND NOT EXISTS (SELECT 1 FROM mintswarm.jobs j WHERE j.work_item_id = w.id) \
     RETURNING w.project_id, w.issue), \
     assumptions AS (UPDATE mintswarm.interactions i SET closed_at = ",
    clock!(),
    " FROM emptied e \
     WHERE i.project_id = e.project_id AND i.issue = e.issue \
     AND i.kind = 'INTERACTION_KIND_ASSUMPTION' AND i.closed_at IS NULL RETURNING 1), \
     messages AS (UPDATE mintswarm.steer_messages m SET closed_at = ",
    clock!(),
    " FROM emptied e \
     WHERE m.project_id = e.project_id AND m.issue = e.issue AND m.closed_at IS NULL \
     RETURNING 1) \
     DELETE FROM mintswarm.item_drafts d USING emptied e \
     WHERE d.project_id = e.project_id AND d.issue = e.issue"
);

/// The jobs a deletion of the jobs `$1` takes: those, the interactions that block them, the ones
/// that block these, and so on. A job of one of the kinds `$2` is left out at every level, but
/// when `$3` holds, the jobs `$1` themselves are taken whatever their kind. The recursive step
/// never takes one of the jobs `$4`, nor what blocks only them. Gives each job's id,
/// kind, whether it is one of `$1`, its record's id and whether that has an outcome, in order of
/// id. An absent job gives no row.
pub(super) const DELETION: &str = "WITH RECURSIVE going(id) AS (\
     SELECT j.id FROM mintswarm.jobs j \
     WHERE j.id = ANY($1::bigint[]) AND ($3::boolean OR NOT (j.kind = ANY($2::text[]))) \
     UNION \
     SELECT j.id FROM going \
     JOIN mintswarm.job_blocks b ON b.blocked_id = going.id \
     JOIN mintswarm.jobs j ON j.id = b.blocker_id \
     WHERE starts_with(j.kind, 'INTERACTION_KIND_') AND NOT (j.kind = ANY($2::text[])) \
     AND NOT (j.id = ANY($4::bigint[]))) \
     SELECT j.id, j.kind, j.id = ANY($1::bigint[]), i.interaction_id, \
     EXISTS (SELECT 1 FROM mintswarm.interaction_outcomes o \
     WHERE o.interaction_id = i.interaction_id) \
     FROM going JOIN mintswarm.jobs j ON j.id = going.id \
     LEFT JOIN mintswarm.interactions i ON i.job_id = j.id ORDER BY j.id";

/// The newest interaction's id; no row when there is none.
pub(super) const NEWEST_INTERACTION: &str = "SELECT i.interaction_id FROM mintswarm.interactions i \
     ORDER BY i.interaction_id DESC LIMIT 1";

/// The newest ask's id; no row when there is none.
pub(super) const NEWEST_ASK: &str =
    "SELECT a.ask_id FROM mintswarm.asks a ORDER BY a.ask_id DESC LIMIT 1";

/// The ask that job `$1` made under request id `$2`, its id and its kind; no row when there is
/// none.
pub(super) const ASK_FIND: &str =
    "SELECT a.ask_id, a.kind FROM mintswarm.asks a WHERE a.job_id = $1 AND a.request_id = $2";

/// The owner of the issue `$2` of project `$1`, as `item_dag_nodes` holds it for the project's
/// tracker repository; no row when it has none, or no row there.
pub(super) const ITEM_OWNER: &str = concat!(
    "SELECT n.owner FROM mintswarm.projects p \
     JOIN mintswarm.item_dag_nodes n ON n.project_id = p.project_id AND n.repository = ",
    tracker_repository!(),
    " WHERE p.project_id = $1 AND n.issue = $2 AND n.owner IS NOT NULL"
);

/// What the acknowledgement of the question-set ask `$1` reads: the set's rank by ask id among
/// the question-set asks of its project and issue, from 1, the question ids of its assumptions
/// in the order they opened, and whether it opened an `answer` interaction; no row when there
/// is no such ask.
pub(super) const QUESTION_SET_ACK: &str = "SELECT \
     (SELECT count(*) FROM mintswarm.asks b \
     WHERE b.project_id = a.project_id AND b.issue = a.issue AND b.kind = a.kind \
     AND b.ask_id <= a.ask_id), \
     ARRAY(SELECT i.question_id FROM mintswarm.interactions i \
     WHERE i.ask_id = a.ask_id AND i.kind = 'INTERACTION_KIND_ASSUMPTION' \
     ORDER BY i.interaction_id), \
     EXISTS (SELECT 1 FROM mintswarm.interactions i \
     WHERE i.ask_id = a.ask_id AND i.kind = 'INTERACTION_KIND_ANSWER') \
     FROM mintswarm.asks a WHERE a.ask_id = $1";

/// The live `assumption` jobs whose asks one of the attempts `$1` made, in order of id.
pub(super) const ATTEMPT_ASSUMPTIONS: &str = "SELECT j.id FROM mintswarm.asks a \
     JOIN mintswarm.interactions i ON i.ask_id = a.ask_id \
     JOIN mintswarm.jobs j ON j.id = i.job_id \
     WHERE a.attempt_id = ANY($1::text[]) AND i.kind = 'INTERACTION_KIND_ASSUMPTION' \
     ORDER BY j.id";

/// The live `assumption` jobs of the issue `$2` of project `$1`, in order of id.
pub(super) const ITEM_OPEN_ASSUMPTIONS: &str = "SELECT j.id FROM mintswarm.interactions i \
     JOIN mintswarm.jobs j ON j.id = i.job_id \
     WHERE i.project_id = $1 AND i.issue = $2 AND i.kind = 'INTERACTION_KIND_ASSUMPTION' \
     ORDER BY j.id";

/// Closes the interactions of the jobs `$1` at the plane's clock: nobody can overrule them any
/// more. One that is closed already keeps its time.
pub(super) const CLOSE_INTERACTIONS: &str = concat!(
    "UPDATE mintswarm.interactions SET closed_at = ",
    clock!(),
    " WHERE job_id = ANY($1::bigint[]) AND closed_at IS NULL"
);

/// Records ask `$1` at the plane's clock: project `$2`, issue `$3`, kind `$4`, the asking job
/// `$5`, its attempt `$6`, the request id `$7`, the agent `$8` and the request `$9`.
pub(super) const INSERT_ASK: &str = concat!(
    "INSERT INTO mintswarm.asks \
     (ask_id, project_id, issue, kind, job_id, attempt_id, request_id, agent, request, asked_at) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9::text::jsonb, ",
    clock!(),
    ")"
);

/// Records interaction `$1`, opened at the plane's clock: project `$2`, issue `$3`, kind `$4`, its
/// job `$5`, its run `$6`, call path `$7`, ask `$8` and question `$9`, each or NULL, the subject
/// `$10` and the assigned logins `$11`. Its deadline is that clock plus `$12` seconds, or none
/// when `$12` is NULL. A record with no work item has a NULL issue and names its pull request's
/// repository `$13` and number `$14`, which are NULL otherwise; a notice's names at most one of
/// its issue and its pull request. A notice's key is `$15` and its recipients the logins `$16` and
/// the team slugs `$17`; every other kind has a NULL key and no recipients.
pub(super) const INSERT_INTERACTION: &str = concat!(
    "INSERT INTO mintswarm.interactions \
     (interaction_id, project_id, issue, kind, job_id, run_id, call_path, ask_id, question_id, \
      subject, assigned_logins, deadline_at, opened_at, repository, pull, notice_key, \
      recipient_logins, recipient_teams) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::jsonb, $11, ",
    clock!(),
    " + make_interval(secs => $12), ",
    clock!(),
    ", $13, $14, $15, $16, $17)"
);

/// The live jobs of kind `$4` of project `$1` whose records name the pull request `$3` of
/// repository `$2`, in the order of their jobs: each job's id, its interaction's id and its
/// subject as text.
pub(super) const REVIEW_REQUESTS_OF_PULL: &str = "SELECT j.id, i.interaction_id, i.subject::text \
     FROM mintswarm.interactions i \
     JOIN mintswarm.jobs j ON j.id = i.job_id \
     WHERE i.project_id = $1 AND i.repository = $2 AND i.pull = $3 AND i.kind = $4 \
     AND j.kind = $4 \
     ORDER BY j.id";

/// The notice of key `$2` in project `$1`, open or ended: its interaction, its job, its subject as
/// text, its recipient logins and teams, whether it has an outcome, and the issue, repository and
/// pull it names; no row when the project never raised the key.
pub(super) const NOTICE_BY_KEY: &str = "SELECT i.interaction_id, i.job_id, i.subject::text, \
     i.recipient_logins, i.recipient_teams, \
     EXISTS (SELECT 1 FROM mintswarm.interaction_outcomes o \
     WHERE o.interaction_id = i.interaction_id), i.issue, i.repository, i.pull \
     FROM mintswarm.interactions i WHERE i.project_id = $1 AND i.notice_key = $2";

/// Replaces what the open notice `$1` shows: its subject `$2` and its recipient logins `$3` and
/// teams `$4`.
pub(super) const REPLACE_NOTICE: &str = "UPDATE mintswarm.interactions \
     SET subject = $2::text::jsonb, recipient_logins = $3, recipient_teams = $4 \
     WHERE interaction_id = $1";

/// Records how interaction `$1` ended, at the plane's clock: the ending `$2`, the outcome's name
/// `$3`, the answer `$4`, the reason `$5`, the person's identity `$6` and login `$7`, the client
/// `$8` and the source URL `$9`.
pub(super) const INSERT_OUTCOME: &str = concat!(
    "INSERT INTO mintswarm.interaction_outcomes \
     (interaction_id, ending, outcome, answer, reason, identity, login, client, source_url, at) \
     VALUES ($1, $2, $3, $4::text::jsonb, $5, $6, $7, $8, $9, ",
    clock!(),
    ")"
);

/// The ready selection (design 7) and the grant (design 8.1) in one statement, mirroring
/// `Job::ready` and `Job::grant`:
///
/// - `$1` the executor, `$2` the assigned runner or NULL;
/// - `$3` the default `max_attempts`, `$4` and `$5` the per-kind overrides' kinds and maxima;
/// - `$6` the limit, `$7` the holder, `$8` the lease in seconds;
/// - `$9` the kinds to select, or NULL for any kind.
///
/// A job with no work item is never paused, and a refused job is never selected. The attempt id
/// is minted here, one per row. The rows come back in no particular order.
pub(super) const TAKE: &str = concat!(
    "WITH overrides(kind, max_attempts) AS (\
     SELECT * FROM unnest($4::text[], $5::bigint[])), \
     picked AS (\
     SELECT j.id FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     LEFT JOIN overrides o ON o.kind = j.kind \
     WHERE j.executor = $1 AND ",
    ready_but_for_time!("$3"),
    " AND j.not_before <= ",
    clock!(),
    " AND ($2::text IS NULL OR j.assigned_runner = $2::text) \
     AND ($9::text[] IS NULL OR j.kind = ANY($9::text[])) \
     ORDER BY j.priority DESC, j.open_since, j.id \
     LIMIT $6) \
     UPDATE mintswarm.jobs j SET status = 'JOB_STATUS_LEASED', lease_epoch = j.lease_epoch + 1, \
     lease_holder = $7, last_executor = $7, lease_attempt = gen_random_uuid()::text, \
     lease_granted_at = ",
    clock!(),
    ", lease_expires_at = ",
    clock!(),
    " + make_interval(secs => $8) \
     FROM picked WHERE j.id = picked.id \
     RETURNING ",
    job_columns!()
);

/// The kept clock of a locking transaction, read back as a `timestamptz`: the `now` a runner
/// take ranks its candidates at.
pub(super) const KEPT_CLOCK: &str = concat!("SELECT ", clock!());

/// Stamps `phase2_ready_at` at the kept clock on every implement job, of kind `$4`, that has none
/// and is ready but for its own `capacity` edge, as the assigner reads readiness: a runner job,
/// `open` or `failed`, past `not_before`, not refused, not exhausted (`$1` the default
/// `max_attempts`, `$2` and `$3` the per-kind overrides' kinds and maxima), in a work item that
/// is not paused and belongs to project `$5`, or to any project when `$5` is NULL. A stamp is
/// never moved: a retry, an expiry or a level change keeps it.
pub(super) const STAMP_PHASE2_READY: &str = concat!(
    "UPDATE mintswarm.jobs j SET phase2_ready_at = ",
    clock!(),
    " WHERE j.kind = $4::text AND j.phase2_ready_at IS NULL \
     AND j.executor = 'EXECUTOR_RUNNER' \
     AND j.status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
     AND j.not_before <= ",
    clock!(),
    " AND j.refused_at IS NULL \
     AND NOT coalesce((SELECT w.paused FROM mintswarm.work_items w \
     WHERE w.id = j.work_item_id), false) \
     AND j.attempts < coalesce((SELECT o.max_attempts \
     FROM unnest($2::text[], $3::bigint[]) AS o(kind, max_attempts) \
     WHERE o.kind = j.kind), $1::bigint) \
     AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b \
     WHERE b.blocked_id = j.id AND b.reason <> 'BLOCK_REASON_CAPACITY') \
     AND ($5::text IS NULL OR (SELECT w.project_id FROM mintswarm.work_items w \
     WHERE w.id = j.work_item_id) = $5::text)"
);

/// The candidates of a runner's take, at the kept clock: every runner job ready as [`TAKE`]
/// reads readiness, of the kinds `$5` or any kind when NULL, in project `$1`, the taking
/// runner's own, whoever it is assigned to. `$2` is the default `max_attempts`, `$3` and
/// `$4` the per-kind overrides' kinds and maxima, `$6` the phase-2 kinds and `$7` the implement
/// kind. Each row gives the job's key, kind, project, priority, `open_since`,
/// `phase2_ready_at`, assigned runner, whether its work item has started its phase 2 and the
/// home runner of the active run it is bound to, in no particular order: the take ranks them.
pub(super) const TAKE_CANDIDATES: &str = concat!(
    "WITH overrides(kind, max_attempts) AS (\
     SELECT * FROM unnest($3::text[], $4::bigint[])), \
     ready AS (\
     SELECT j.id, j.kind, coalesce(j.project_id, w.project_id) AS project, j.priority, \
     j.open_since, j.phase2_ready_at, j.assigned_runner, j.work_item_id, j.bound_run \
     FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     LEFT JOIN overrides o ON o.kind = j.kind \
     WHERE j.executor = 'EXECUTOR_RUNNER' \
     AND j.status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
     AND j.not_before <= ",
    clock!(),
    " AND NOT coalesce(w.paused, false) \
     AND j.refused_at IS NULL \
     AND j.attempts < coalesce(o.max_attempts, $2::bigint) \
     AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id) \
     AND coalesce(j.project_id, w.project_id) = $1::text \
     AND ($5::text[] IS NULL OR j.kind = ANY($5::text[]))) \
     SELECT r.id, r.kind, r.project, r.priority, r.open_since, r.phase2_ready_at, \
     r.assigned_runner, ",
    item_started!("r.work_item_id", "$6", "$7"),
    ", (SELECT h.home_runner FROM mintswarm.pipeline_runs h \
     WHERE h.run_id = r.bound_run AND h.status = 'active') \
     FROM ready r"
);

/// Grants the jobs `$1` as [`TAKE`] grants what it picks: `$2` the holder, `$3` the lease in
/// seconds. The caller checked their readiness under the same lock. The rows come back in no
/// particular order.
pub(super) const GRANT_IDS: &str = concat!(
    "UPDATE mintswarm.jobs j SET status = 'JOB_STATUS_LEASED', lease_epoch = j.lease_epoch + 1, \
     lease_holder = $2, last_executor = $2, lease_attempt = gen_random_uuid()::text, \
     lease_granted_at = ",
    clock!(),
    ", lease_expires_at = ",
    clock!(),
    " + make_interval(secs => $3) \
     WHERE j.id = ANY($1::bigint[]) \
     RETURNING ",
    job_columns!()
);

/// Binds the jobs `$1` to the pipeline run `$2`: from then on, while that run is active and has
/// a home runner, only the home is assigned them, claims them or is offered them.
pub(super) const BIND_RUN: &str =
    "UPDATE mintswarm.jobs SET bound_run = $2::uuid WHERE id = ANY($1::bigint[])";

/// Project `$1`'s stored stride schedule: each stored level's name, pass and active flag.
pub(super) const LOAD_PRIORITY_SHARE: &str = "SELECT level, pass, active \
     FROM mintswarm.priority_share WHERE project_id = $1::text";

/// Saves every level of project `$1`'s stride schedule, `$2` the levels' names, `$3` their passes
/// and `$4` their active flags: a level with no row is inserted, and a stored one is updated,
/// at the kept clock, with its `row_version` one more.
pub(super) const SAVE_PRIORITY_SHARE: &str = concat!(
    "INSERT INTO mintswarm.priority_share AS s (project_id, level, pass, active, updated_at) \
     SELECT $1::text, l.level, l.pass, l.active, ",
    clock!(),
    " FROM unnest($2::text[], $3::bigint[], $4::boolean[]) AS l(level, pass, active) \
     ON CONFLICT (project_id, level) DO UPDATE SET pass = excluded.pass, \
     active = excluded.active, updated_at = excluded.updated_at, \
     row_version = s.row_version + 1"
);

/// The leased job fenced by attempt `$1` and epoch `$2`, with the project and number its attempt
/// row records, both NULL for a plane-wide job, and the jobs of the question sets and permission
/// requests it asked itself that are still open.
pub(super) const FENCED_JOB: &str = concat!(
    "SELECT ",
    job_columns!(),
    ", coalesce(j.project_id, w.project_id), coalesce(j.issue, w.issue), \
     ARRAY(SELECT q.id FROM mintswarm.asks a \
     JOIN mintswarm.interactions i ON i.ask_id = a.ask_id \
     JOIN mintswarm.jobs q ON q.id = i.job_id \
     WHERE a.job_id = j.id \
     AND i.kind IN ('INTERACTION_KIND_ANSWER', 'INTERACTION_KIND_PERMISSION') ORDER BY q.id) \
     FROM mintswarm.jobs j LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.lease_attempt = $1 AND j.lease_epoch = $2 AND j.status = 'JOB_STATUS_LEASED'"
);

/// Re-opens job `$1` after a completed attempt under `rerun`.
pub(super) const RERUN: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', rerun = false, \
     lease_holder = NULL, lease_attempt = NULL, lease_granted_at = NULL, \
     lease_expires_at = NULL, open_since = ",
    clock!(),
    " WHERE id = $1"
);

/// Re-opens job `$1` after a completed attempt that plans it again: `not_before` is `$2` seconds
/// from the plane's clock, and the counted failures start again from none.
pub(super) const REPEAT: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', rerun = false, attempts = 0, \
     lease_holder = NULL, lease_attempt = NULL, lease_granted_at = NULL, \
     lease_expires_at = NULL, open_since = ",
    clock!(),
    ", not_before = ",
    clock!(),
    " + make_interval(secs => $2) WHERE id = $1"
);

/// Re-opens the job holding coalesce key `$1` when it is exhausted, with at least `$2` counted
/// failures, whether `failed` by its last attempt or `open` after an expiry that exhausted it,
/// as [`REPEAT`] does: `attempts` back to 0 and `not_before` `$3` seconds from the plane's
/// clock. A leased, cancelled or refused job is left alone. Gives the job's id, or no row.
pub(super) const REPEAT_EXHAUSTED: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', rerun = false, attempts = 0, \
     lease_holder = NULL, lease_attempt = NULL, lease_granted_at = NULL, \
     lease_expires_at = NULL, open_since = ",
    clock!(),
    ", not_before = ",
    clock!(),
    " + make_interval(secs => $3) \
     WHERE coalesce_key = $1 AND status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
     AND refused_at IS NULL \
     AND attempts >= $2::bigint \
     RETURNING id"
);

/// The job that holds coalesce key `$1`: its id, kind, status and whether it is refused. Run
/// under the lock, so the holder cannot change before the transaction writes.
pub(super) const COALESCE_FIND: &str = "SELECT id, kind, status, refused_at IS NOT NULL \
     FROM mintswarm.jobs WHERE coalesce_key = $1";

/// Merges payload `$2` into job `$1`'s, key by key with the new values winning, but leaves an
/// escalation's alone, whose resume kind belongs to the cause its record holds. It sets
/// `rerun` when the job is leased, so it runs once more when its attempt completes. An `open`
/// job's `not_before` becomes the earlier of its own and the plane's clock plus `$3` seconds; a
/// `failed` job's keeps its retry backoff, and a leased job's is left alone.
pub(super) const COALESCE_MERGE: &str = concat!(
    "UPDATE mintswarm.jobs \
     SET payload = CASE WHEN kind = 'INTERACTION_KIND_ESCALATION' THEN payload \
     ELSE payload || $2::text::jsonb END, rerun = rerun OR status = 'JOB_STATUS_LEASED', \
     not_before = CASE WHEN status = 'JOB_STATUS_OPEN' THEN least(not_before, ",
    clock!(),
    " + make_interval(secs => $3)) ELSE not_before END \
     WHERE id = $1"
);

/// Raises job `$1`'s priority to `$2` when that is higher, never lowering it: the step a
/// coalesce that raises its holder runs after [`COALESCE_MERGE`], in the same transaction.
pub(super) const RAISE_PRIORITY: &str =
    "UPDATE mintswarm.jobs SET priority = greatest(priority, $2) WHERE id = $1";

/// The carry rule on job `$1`, which a completion re-opened: its payload becomes `$2`, the
/// handler's base, with every key of the payload whose value differs from the same key's in
/// `$3`, the payload the attempt took, set over it. With no such key the payload is `$2`. A
/// payload or base that is not an object counts as having no keys, as `Carry::payload` reads it.
pub(super) const CARRY: &str = "UPDATE mintswarm.jobs \
     SET payload = (CASE WHEN jsonb_typeof($2::text::jsonb) = 'object' \
                         THEN $2::text::jsonb ELSE '{}'::jsonb END) \
         || coalesce(\
         (SELECT jsonb_object_agg(e.key, e.value) \
          FROM jsonb_each(CASE WHEN jsonb_typeof(payload) = 'object' \
                               THEN payload ELSE '{}'::jsonb END) e \
          WHERE $3::text::jsonb -> e.key IS DISTINCT FROM e.value), '{}'::jsonb) \
     WHERE id = $1";

/// Whether job `$1` is in the queue.
pub(super) const JOB_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs WHERE id = $1::bigint)";

/// Re-opens every job of kind `$1` that is exhausted, with at least `$2` counted failures, as
/// [`REPEAT_EXHAUSTED`] does for one key: `attempts` back to 0 and `not_before` `$3` seconds
/// from the plane's clock. Leased, cancelled and refused jobs are left alone. Gives the jobs'
/// ids.
pub(super) const REPEAT_EXHAUSTED_KIND: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', rerun = false, attempts = 0, \
     lease_holder = NULL, lease_attempt = NULL, lease_granted_at = NULL, \
     lease_expires_at = NULL, open_since = ",
    clock!(),
    ", not_before = ",
    clock!(),
    " + make_interval(secs => $3) \
     WHERE kind = $1 AND status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
     AND refused_at IS NULL \
     AND attempts >= $2::bigint \
     RETURNING id"
);

/// Whether project `$1` has a work item for number `$2`.
pub(super) const HAS_WORK_ITEM: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.work_items w \
     WHERE w.project_id = $1::text AND w.issue = $2::bigint)";

/// Fails job `$1` with retries left: `not_before` is `$2` seconds from the plane's clock, the
/// backoff or the host's longer wait.
pub(super) const FAIL_RETRY: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', \
     attempts = attempts + 1, lease_holder = NULL, lease_attempt = NULL, \
     lease_granted_at = NULL, lease_expires_at = NULL, \
     not_before = ",
    clock!(),
    " + make_interval(secs => $2) WHERE id = $1"
);

/// Fails job `$1` whose retries ran out: `not_before` is left alone.
pub(super) const FAIL_ESCALATE: &str = "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', \
     attempts = attempts + 1, lease_holder = NULL, lease_attempt = NULL, \
     lease_granted_at = NULL, lease_expires_at = NULL \
     WHERE id = $1";

/// Fails job `$1` whose failure carried the never-retry class, whatever its retries: the job is
/// refused at the plane's clock, and `not_before` is left alone.
pub(super) const FAIL_REFUSE: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', \
     attempts = attempts + 1, lease_holder = NULL, lease_attempt = NULL, \
     lease_granted_at = NULL, lease_expires_at = NULL, refused_at = ",
    clock!(),
    " WHERE id = $1"
);

/// How each of the jobs `$1` stands: its id, status, whether it is refused, whether an edge
/// blocks it, its kind and the id of its interaction record, or NULL. An absent job gives no row.
pub(super) const JOB_STANDINGS: &str = "SELECT j.id, j.status, j.refused_at IS NOT NULL, \
     EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id), j.kind, \
     (SELECT i.interaction_id FROM mintswarm.interactions i WHERE i.job_id = j.id) \
     FROM mintswarm.jobs j WHERE j.id = ANY($1::bigint[])";

/// Suspends the leased job `$1`: the lease goes and the job joins the open list, with its
/// attempts, last executor, assignment, payload, `not_before` and `rerun` left alone. Gives
/// whether an interaction blocks it.
pub(super) const SUSPEND: &str = concat!(
    "UPDATE mintswarm.jobs j SET status = 'JOB_STATUS_OPEN', \
     lease_holder = NULL, lease_attempt = NULL, lease_granted_at = NULL, \
     lease_expires_at = NULL, open_since = ",
    clock!(),
    " WHERE j.id = $1 \
     RETURNING EXISTS (SELECT 1 FROM mintswarm.job_blocks b \
     WHERE b.blocked_id = j.id AND b.reason = 'BLOCK_REASON_INTERACTION')"
);

/// Keeps the checkpoint of job `$1`: the attempt `$2` that left it, its WIP ref `$3` and commit
/// `$4`, with an empty manifest. It replaces the one an earlier attempt left.
pub(super) const SAVE_CHECKPOINT: &str = "INSERT INTO mintswarm.job_checkpoints \
     (job_id, attempt, wip_ref, wip_commit) VALUES ($1, $2, $3, $4) \
     ON CONFLICT (job_id) DO UPDATE SET attempt = excluded.attempt, wip_ref = excluded.wip_ref, \
     wip_commit = excluded.wip_commit, manifest = DEFAULT";

/// Re-opens job `$1`, which holds no lease, at the plane's clock with no backoff left. With `$2`
/// its counted failures start again from none and `rerun` is cleared, as [`REPEAT_EXHAUSTED`]
/// does; without it both stay.
pub(super) const REOPEN: &str = concat!(
    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', \
     attempts = CASE WHEN $2::boolean THEN 0 ELSE attempts END, \
     rerun = rerun AND NOT $2::boolean, open_since = ",
    clock!(),
    ", not_before = ",
    clock!(),
    " WHERE id = $1"
);

/// Replaces the whole payload of job `$1` with `$2`.
pub(super) const REPLACE_PAYLOAD: &str =
    "UPDATE mintswarm.jobs SET payload = $2::text::jsonb WHERE id = $1";

/// The interaction jobs among `$1` whose records name a run, with that run.
pub(super) const INTERACTION_RUNS: &str = "SELECT job_id, run_id FROM mintswarm.interactions \
     WHERE job_id = ANY($1::bigint[]) AND run_id IS NOT NULL";

/// The record's subject and the payload of the escalation job `$1`; no row for a job that is gone
/// or of another kind.
pub(super) const ESCALATION: &str = "SELECT i.subject::text, j.payload::text \
     FROM mintswarm.jobs j JOIN mintswarm.interactions i ON i.job_id = j.id \
     WHERE j.id = $1 AND j.kind = 'INTERACTION_KIND_ESCALATION'";

/// The live jobs of the work item of project `$1` and number `$2`, oldest first.
pub(super) const ITEM_JOBS: &str = concat!(
    "SELECT ",
    job_columns!(),
    " FROM mintswarm.jobs j JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE w.project_id = $1::text AND w.issue = $2::bigint ORDER BY j.id"
);

/// Every edge with a job of the work item of project `$1` and number `$2` at either end: the
/// blocked job, its blocker and the reason.
pub(super) const ITEM_EDGES: &str = "WITH item AS (\
     SELECT j.id FROM mintswarm.jobs j \
     JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE w.project_id = $1::text AND w.issue = $2::bigint) \
     SELECT b.blocked_id, b.blocker_id, b.reason FROM mintswarm.job_blocks b \
     WHERE b.blocked_id IN (SELECT id FROM item) OR b.blocker_id IN (SELECT id FROM item) \
     ORDER BY b.blocked_id, b.blocker_id";

/// The lock-free probe for an expired lease.
pub(super) const ANY_EXPIRED: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs \
     WHERE status = 'JOB_STATUS_LEASED' AND lease_expires_at <= statement_timestamp())";

/// The executor's own database probe: a statement that reads no table and no clock, sent on its
/// own on the queue's pool.
pub(super) const PROBE: &str = "SELECT 1 AS alive";

/// The lease grace: sets every leased job's expiry to `$1` seconds past the plane's clock unless
/// it expires later already, the greater of the two, and changes nothing else, so holder,
/// attempt and epoch stay. It runs on its own, without the lock, so it reads the clock as
/// `statement_timestamp()`; it gives the count of the leases it moved.
pub(super) const LEASE_GRACE: &str = "UPDATE mintswarm.jobs \
     SET lease_expires_at = statement_timestamp() + make_interval(secs => $1) \
     WHERE status = 'JOB_STATUS_LEASED' \
     AND lease_expires_at < statement_timestamp() + make_interval(secs => $1)";

/// The seconds until the earliest `not_before` of the plane jobs of the kinds `$4` that [`TAKE`]
/// would pick but for `not_before`, zero or less when one has passed and NULL when there is no
/// such job: `$1` the default `max_attempts`, `$2` and `$3` the per-kind overrides' kinds and
/// maxima. It takes no lock, so it reads the clock as `statement_timestamp()`.
pub(super) const NEXT_PLANE_DUE: &str = concat!(
    "WITH overrides(kind, max_attempts) AS (\
     SELECT * FROM unnest($2::text[], $3::bigint[])) \
     SELECT extract(epoch FROM min(j.not_before) - statement_timestamp())::double precision \
     FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     LEFT JOIN overrides o ON o.kind = j.kind \
     WHERE j.executor = 'EXECUTOR_PLANE' AND ",
    ready_but_for_time!("$1"),
    " AND j.kind = ANY($4::text[])"
);

/// Takes back every expired lease (design 8.4), mirroring `Job::expire`, and logs each lost
/// attempt as `ATTEMPT_OUTCOME_KIND_LOST`, `AttemptOutcomeKind::Lost`: `$1` and `$2` are the
/// per-kind overrides' kinds and maxima, `$3` the default `max_attempts`. Gives each job's id,
/// whether the lost attempt exhausted it, and the lost attempt's id.
///
/// The update checks the lapse again on the row as it stands when it reaches it, so a lease a
/// concurrent lock-free `renew` has just renewed is kept, and is neither logged nor given.
pub(super) const EXPIRE: &str = concat!(
    "WITH overrides(kind, max_attempts) AS (\
     SELECT * FROM unnest($1::text[], $2::bigint[])), \
     lapsed AS (\
     SELECT j.id, j.kind, j.lease_attempt, j.lease_epoch, j.lease_holder, j.lease_granted_at, \
     coalesce(j.project_id, w.project_id) AS project_id, coalesce(j.issue, w.issue) AS issue \
     FROM mintswarm.jobs j LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.status = 'JOB_STATUS_LEASED' AND j.lease_expires_at <= ",
    clock!(),
    "), \
     reopened AS (\
     UPDATE mintswarm.jobs j SET status = 'JOB_STATUS_OPEN', lease_holder = NULL, \
     lease_attempt = NULL, lease_granted_at = NULL, lease_expires_at = NULL, open_since = ",
    clock!(),
    ", attempts = j.attempts + 1 \
     FROM lapsed WHERE j.id = lapsed.id \
     AND j.status = 'JOB_STATUS_LEASED' AND j.lease_attempt = lapsed.lease_attempt \
     AND j.lease_expires_at <= ",
    clock!(),
    " RETURNING j.id, j.kind, j.attempts), \
     logged AS (\
     INSERT INTO mintswarm.job_attempts (job_id, project_id, issue, kind, attempt, lease_epoch, \
     executor, started_at, ended_at, outcome, usage) \
     SELECT l.id, l.project_id, l.issue, l.kind, l.lease_attempt, l.lease_epoch, \
     l.lease_holder, l.lease_granted_at, ",
    clock!(),
    ", 'ATTEMPT_OUTCOME_KIND_LOST', 'null'::jsonb \
     FROM lapsed l JOIN reopened r ON r.id = l.id) \
     SELECT r.id, r.attempts >= coalesce(o.max_attempts, $3::bigint), l.lease_attempt \
     FROM reopened r JOIN lapsed l ON l.id = r.id LEFT JOIN overrides o ON o.kind = r.kind \
     ORDER BY r.id"
);

/// Appends to the attempt log, ending the attempt at the plane's clock.
pub(super) const LOG_ENDED_ATTEMPT: &str = concat!(
    "INSERT INTO mintswarm.job_attempts \
     (job_id, project_id, issue, kind, attempt, lease_epoch, executor, started_at, ended_at, \
      outcome, usage) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, ",
    clock!(),
    ", $9, $10::text::jsonb)"
);

/// Appends a caller's record to the attempt log, as it stands.
pub(super) const LOG_RECORD: &str = "INSERT INTO mintswarm.job_attempts \
     (job_id, project_id, issue, kind, attempt, lease_epoch, executor, started_at, ended_at, \
      outcome, usage) \
     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11::text::jsonb)";

/// Locks the row of runner `$1` `FOR SHARE` and gives whether it is revoked and the project it
/// registered to; no row for a runner that is not registered. A revocation, which locks the row `FOR UPDATE`, therefore commits
/// either before the transaction that took this lock reads it or after that transaction ends.
pub(super) const SHARE_RUNNER: &str = "SELECT r.revoked_at IS NOT NULL, r.project_id \
     FROM mintswarm.runners r \
     WHERE r.runner_id = $1::text FOR SHARE";

/// Renews the leases fenced by the attempts `$1` and epochs `$2` that have not expired, by `$3`
/// seconds from the plane's clock, and gives the fences it renewed. It runs on its own, without
/// the lock, so it reads the clock as `statement_timestamp()`.
pub(super) const RENEW: &str = "UPDATE mintswarm.jobs j \
     SET lease_expires_at = statement_timestamp() + make_interval(secs => $3) \
     FROM unnest($1::text[], $2::bigint[]) AS f(attempt, epoch) \
     WHERE j.lease_attempt = f.attempt AND j.lease_epoch = f.epoch \
     AND j.status = 'JOB_STATUS_LEASED' AND j.lease_expires_at > statement_timestamp() \
     RETURNING j.lease_attempt, j.lease_epoch";

/// Renews the unexpired leases the holder text `$5` holds that the jobs `$1`, attempts `$2` and
/// epochs `$3` fence, by `$4` seconds from the plane's clock, and reads that holder's unexpired
/// leases, all in one statement without the lock, so it reads the clock as
/// `statement_timestamp()`. Each row gives what it is, its job, attempt, epoch and expiry:
/// `renewed` for a lease it renewed, with its new expiry; `held` for every unexpired lease of the
/// holder, as the statement's snapshot holds it; and one `clock` row with the statement's clock
/// alone. A fence of another holder, or whose job, attempt or epoch does not match, gives no
/// `renewed` row.
pub(super) const RENEW_HELD: &str = "WITH renewed AS (\
     UPDATE mintswarm.jobs j \
     SET lease_expires_at = statement_timestamp() + make_interval(secs => $4) \
     FROM unnest($1::bigint[], $2::text[], $3::bigint[]) AS f(job, attempt, epoch) \
     WHERE j.id = f.job AND j.lease_attempt = f.attempt AND j.lease_epoch = f.epoch \
     AND j.status = 'JOB_STATUS_LEASED' AND j.lease_holder = $5::text \
     AND j.lease_expires_at > statement_timestamp() \
     RETURNING j.id, j.lease_attempt, j.lease_epoch, j.lease_expires_at) \
     SELECT 'renewed'::text, r.id, r.lease_attempt, r.lease_epoch, r.lease_expires_at \
     FROM renewed r \
     UNION ALL \
     SELECT 'held'::text, j.id, j.lease_attempt, j.lease_epoch, j.lease_expires_at \
     FROM mintswarm.jobs j \
     WHERE j.status = 'JOB_STATUS_LEASED' AND j.lease_holder = $5::text \
     AND j.lease_expires_at > statement_timestamp() \
     UNION ALL \
     SELECT 'clock'::text, CAST(NULL AS bigint), CAST(NULL AS text), CAST(NULL AS bigint), \
     statement_timestamp()";

/// Deletes the attempt log's rows that ended more than `$1` whole seconds before the plane's
/// clock, and gives how many. It runs on its own, without the lock, since the attempt log is not
/// queue state, so it reads the clock as `statement_timestamp()`. `ended_at` is not a stamped
/// column; the cut-off is computed without `make_interval`.
pub(super) const PRUNE_ATTEMPTS: &str = "WITH pruned AS (\
     DELETE FROM mintswarm.job_attempts \
     WHERE ended_at < statement_timestamp() - $1::bigint * interval '1 second' \
     RETURNING 1) \
     SELECT count(*) FROM pruned";

/// The presence of a registered runner on its `Hello`, without the lock, on its existing row
/// only: `$1` the runner, `$2` the instance holding its stream, `$3` its mode, `$4` its
/// workers, `$5` its capabilities as JSON text, `$6` the liveness window in seconds, `$7` its
/// account nickname, NULL or empty for none, which is stored as NULL. The row keeps its project
/// and state, and its free workers, except on its first `Hello`, which frees every worker. It
/// keeps its throttle and budget while the nickname stays the same; a changed one clears both,
/// since they belong to the previous account. `last_seen` is stamped `statement_timestamp()`.
/// Gives no row, writes nothing and notifies no one for a runner that is not registered or is
/// revoked; otherwise whether an input of `fits` changed, the nickname among them, or the runner
/// was not live before, and then notifies `msw_jobs`.
pub(super) const PRESENCE_HELLO: &str = concat!(
    "WITH prior AS (\
     SELECT r.runner_id, r.connected_instance, r.mode, r.capabilities, r.account_nickname, ",
    runner_live!(statement, "$6"),
    " AS live FROM mintswarm.runners r \
     WHERE r.runner_id = $1::text AND r.revoked_at IS NULL FOR UPDATE), \
     written AS (\
     UPDATE mintswarm.runners r SET connected_instance = $2::text, \
     last_seen = statement_timestamp(), workers_total = $4::integer, \
     workers_free = CASE WHEN p.connected_instance IS NULL THEN $4::integer \
     ELSE r.workers_free END, \
     mode = $3::text, capabilities = $5::text::jsonb, \
     account_nickname = nullif($7::text, ''), \
     budget = CASE WHEN p.account_nickname IS DISTINCT FROM nullif($7::text, '') \
     THEN '[]'::jsonb ELSE r.budget END, \
     throttled_until = CASE WHEN p.account_nickname IS DISTINCT FROM nullif($7::text, '') \
     THEN NULL ELSE r.throttled_until END \
     FROM prior p WHERE r.runner_id = p.runner_id \
     RETURNING 1), \
     changed AS (\
     SELECT NOT EXISTS (SELECT 1 FROM prior p WHERE p.live \
     AND p.mode = $3::text AND p.capabilities = $5::text::jsonb \
     AND p.account_nickname IS NOT DISTINCT FROM nullif($7::text, '')) AS changed \
     FROM (SELECT count(*) FROM written) AS w) \
     SELECT c.changed, CASE WHEN c.changed THEN pg_notify('msw_jobs', '') END \
     FROM changed c WHERE EXISTS (SELECT 1 FROM written)"
);

/// The presence of a runner on its `Heartbeat`, without the lock, on the existing row of a
/// registered runner that has said hello only: `$1` the runner, `$2` the instance holding its
/// stream, `$3` its state, `$4` and `$5` its free and total workers, `$6` its load as JSON
/// text, `$7` its `throttled_until` as given or NULL, `$8` its kept workers' job ids, `$9` its
/// budget as JSON text, `$10` the liveness window in seconds. A readable `throttled_until` is
/// stored as the instant it names, an unreadable one as `infinity`, so the runner stays
/// throttled until a readable value comes. Gives no row, writes nothing and notifies no one for
/// an unknown runner, a revoked one and a registered one that has not said hello; otherwise
/// gives whether `throttled_until` was unreadable and whether an input of `fits` changed
/// (state, throttle, budget) or the runner was not live before, and then notifies `msw_jobs`.
pub(super) const PRESENCE_HEARTBEAT: &str = concat!(
    "WITH prior AS (\
     SELECT r.runner_id, r.state, ",
    runner_throttled!(statement),
    " AS throttled, ",
    runner_budget_exhausted!(statement),
    " AS exhausted, ",
    runner_live!(statement, "$10"),
    " AS live FROM mintswarm.runners r \
     WHERE r.runner_id = $1::text AND r.connected_instance IS NOT NULL \
     AND r.revoked_at IS NULL FOR UPDATE), \
     written AS (\
     UPDATE mintswarm.runners r SET connected_instance = $2::text, \
     last_seen = statement_timestamp(), state = $3::text, workers_free = $4::integer, \
     workers_total = $5::integer, load = $6::text::jsonb, \
     throttled_until = CASE WHEN $7::text IS NULL THEN NULL WHEN ",
    rfc3339!("$7::text"),
    " THEN $7::text::timestamptz ELSE 'infinity'::timestamptz END, \
     suspended_kept = $8::bigint[], budget = $9::text::jsonb \
     FROM prior p WHERE r.runner_id = p.runner_id \
     RETURNING r.state, ",
    runner_throttled!(statement),
    " AS throttled, ",
    runner_budget_exhausted!(statement),
    " AS exhausted), \
     changed AS (\
     SELECT NOT (p.live AND p.state = w.state AND p.throttled = w.throttled \
     AND p.exhausted = w.exhausted) AS changed FROM prior p, written w) \
     SELECT ($7::text IS NOT NULL AND NOT ",
    rfc3339!("$7::text"),
    "), c.changed, CASE WHEN c.changed THEN pg_notify('msw_jobs', '') END \
     FROM changed c"
);

/// The presence row of runner `$1`, with whether it is throttled and whether its budget is used
/// up at `statement_timestamp()`.
pub(super) const RUNNER_ROW: &str = concat!(
    "SELECT r.runner_id, r.connected_instance, r.last_seen, r.project_id, r.mode, r.state, \
     r.workers_free, r.workers_total, r.load::text, r.suspended_kept, r.throttled_until, \
     r.budget::text, r.capabilities::text, ",
    runner_throttled!(statement),
    ", ",
    runner_budget_exhausted!(statement),
    " FROM mintswarm.runners r WHERE r.runner_id = $1"
);

/// The lock-free probe of the assigner pass: whether any runner job counts, as
/// `assign_candidates_from!` selects them, or any stamped job is swept, as
/// `sweep_targets_from!` selects them, at `statement_timestamp()`.
pub(super) const ANY_TO_ASSIGN: &str = concat!(
    "SELECT EXISTS (",
    assign_candidates_from!(statement, plain),
    ") OR EXISTS (",
    sweep_targets_from!(statement),
    ")"
);

/// The runner jobs an assigner pass handles, at the kept clock, as `assign_candidates_from!`
/// selects them: the job columns, then the job's project, its number, whether its assignment is
/// stale, its `capacity` blocker, the home runner of the active run it is bound to, that run
/// while it has a home, whether the job is stamped, whether its grace has passed, its
/// `phase2_ready_at` and whether its work item has started its phase 2, `$9` the phase-2 kinds
/// and `$10` the implement kind. The rows go by priority and then age in the open list; the pass
/// puts them in the claim order itself.
pub(super) const ASSIGN_CANDIDATES: &str = concat!(
    assign_candidates_from!(kept, classed),
    " ORDER BY j.priority DESC, j.open_since, j.id"
);

/// The stamped jobs an assigner pass sweeps, at the kept clock, as `sweep_targets_from!` selects
/// them, by id.
pub(super) const SWEEP_TARGETS: &str = concat!(sweep_targets_from!(kept), " ORDER BY j.id");

/// Stamps each of the jobs `$1` that holds no stamp at the kept clock: the pass found its home
/// away.
pub(super) const STAMP_HOME_AWAY: &str = concat!(
    "UPDATE mintswarm.jobs SET home_away_since = ",
    clock!(),
    " WHERE id = ANY($1::bigint[]) AND home_away_since IS NULL"
);

/// Clears the stamps of the jobs `$1`: their home is back, their run has no standing home, or a
/// failover restarts their wait.
pub(super) const UNSTAMP_HOME_AWAY: &str =
    "UPDATE mintswarm.jobs SET home_away_since = NULL WHERE id = ANY($1::bigint[])";

/// The live runners of project `$2` at the kept clock, `$1` the liveness window in seconds: each
/// one's id, project, mode, state, free and total workers, load, kept workers and capabilities,
/// and whether it is throttled and whether its budget is used up.
pub(super) const LIVE_RUNNERS: &str = concat!(
    "SELECT r.runner_id, r.project_id, r.mode, r.state, r.workers_free, r.workers_total, \
     r.load::text, r.suspended_kept, r.capabilities::text, ",
    runner_throttled!(kept),
    ", ",
    runner_budget_exhausted!(kept),
    " FROM mintswarm.runners r WHERE ",
    runner_live!(kept, "$1"),
    " AND r.project_id = $2::text ORDER BY r.runner_id"
);

/// Each runner's assignments it could claim now, at the kept clock, as [`TAKE`] would grant
/// them: its `open` and `failed` runner jobs past `not_before`, not refused, not exhausted, in a
/// work item that is not paused and blocked by nothing, of project `$4`; `$1` the default
/// `max_attempts`, `$2` and `$3` the per-kind overrides' kinds and maxima. A job bound to an
/// active run whose home is another runner is left out, as the claim leaves it out.
pub(super) const PENDING_ASSIGNMENTS: &str = concat!(
    "WITH overrides(kind, max_attempts) AS (\
     SELECT * FROM unnest($2::text[], $3::bigint[])) \
     SELECT j.assigned_runner, count(*) FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     LEFT JOIN overrides o ON o.kind = j.kind \
     LEFT JOIN mintswarm.pipeline_runs h ON h.run_id = j.bound_run AND h.status = 'active' \
     WHERE j.executor = 'EXECUTOR_RUNNER' \
     AND j.status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
     AND j.assigned_runner IS NOT NULL \
     AND coalesce(j.project_id, w.project_id) = $4::text \
     AND j.not_before <= ",
    clock!(),
    " AND NOT coalesce(w.paused, false) \
     AND j.refused_at IS NULL \
     AND j.attempts < coalesce(o.max_attempts, $1::bigint) \
     AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b WHERE b.blocked_id = j.id) \
     AND (h.home_runner IS NULL OR h.home_runner = j.assigned_runner) \
     GROUP BY j.assigned_runner"
);

/// Each of the runners `$1`'s record per job kind from the attempt log, over the attempt
/// outcomes `$2`: its attempts, its successes and the mean length of a success in seconds.
pub(super) const RUNNER_STATS: &str = "SELECT a.executor, a.kind, count(*), \
     count(*) FILTER (WHERE a.outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'), \
     (avg(extract(epoch FROM a.ended_at - a.started_at)) \
     FILTER (WHERE a.outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'))::double precision \
     FROM mintswarm.job_attempts a \
     WHERE a.executor = ANY($1::text[]) AND a.outcome = ANY($2::text[]) \
     GROUP BY a.executor, a.kind";

/// Assigns job `$1` to runner `$2` at the kept clock.
pub(super) const ASSIGN_JOB: &str = concat!(
    "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = ",
    clock!(),
    " WHERE id = $1"
);

/// Logs the move of job `$1`'s assignment away from runner `$4` as `reassigned`, before
/// [`ASSIGN_JOB`] overwrites it: `$2` and `$3` the job's project and number, `$5` the usage,
/// which names the new runner and the reason. The attempt is a fresh id; it started when the
/// runner was assigned and ends at the kept clock.
pub(super) const LOG_REASSIGNED: &str = concat!(
    "INSERT INTO mintswarm.job_attempts \
     (job_id, project_id, issue, kind, attempt, lease_epoch, executor, started_at, ended_at, \
      outcome, usage) \
     SELECT j.id, $2, $3, j.kind, gen_random_uuid()::text, j.lease_epoch, $4, \
     coalesce(j.assigned_at, ",
    clock!(),
    "), ",
    clock!(),
    ", 'reassigned', $5::text::jsonb FROM mintswarm.jobs j WHERE j.id = $1"
);

/// Whether the queue's schema, as the `20261203193607_plane`, `20261203193837_refused_jobs`,
/// `20261203221632_runner_registry`, `20261203231555_pins`, `20261204014144_runner_service`,
/// `20261204153634_field_maps`, `20261205014607_job_v1_names`,
/// `20261205103737_attempt_outcome_names`, `20261205104047_job_kind_names` and
/// `20261205134030_assign_reason_names` migrations create it, and as
/// `20261212105750_reconcile_pull_kind`, `20261213020659_priority_reads` and
/// `20261220143505_effect_service_kind`, `20261224211437_review_request_service_kind` and
/// `20261226153037_notice_kind` widen it, the last also adding the notices' `notice_key` column,
/// and
/// `20261214195034_actions` and `20261216104722_job_log_follower` add the Control API's action
/// records and the job-log follower's checkpoint beside it and
/// `20261216115108_runner_account_nickname` the runners' account nickname, and
/// `20261216201304_ticket_drafts` the ticket drafts, and as `20261216152253_run_revision_facts`
/// adds the facts of a revision the review log reads and `20261219165617_interaction_records` the
/// interactions' records and `20261220101921_pin_policy` the pins' policy and
/// `20261223122944_job_bound_run` the run a job is bound to and
/// `20261223175542_job_home_away` the stamp of a bound job whose home is away, and
/// `20261224090506_auth_records` the `sessions` table and `20261224104421_login_tokens` the
/// `login_tokens` table and `20261224195319_github_login` the `repo_roles` table and
/// `20261226113121_pre_session_provider` the `provider` column of `pre_sessions` and the
/// `user_code` column of `device_logins`, which the API listener's `AuthService` and the HTTP
/// edge read, and `20261226113634_item_permission_rules` the `item_permission_rules` table, and
/// `20261227152515_runner_directives` the `directives` table, and
/// `20261228000051_app_grants` the `app_grants` and `app_grant_epoch` tables, and
/// `20261228033110_item_drafts_and_steer_messages` the `item_drafts` and `steer_messages` tables,
/// and `20261228213343_trust_permissions` the `trust_permissions` table, and
/// `20261228235511_item_sources` the `item_sources` table, and
/// `20261229010411_pull_escalations` the escalation on a pull request, and
/// `20261229022816_field_ids` the `field_ids` table, and
/// `20261229063854_item_draft_revision` the drafts' `revision` column and the
/// `item_draft_revision` table, and
/// `20261229080711_facts` the `facts` and `facts_head` tables, and
/// `20261229195848_user_action_echoes` the `project`, `value` and `echo_object_id` columns of
/// `user_actions`, which the write path and the echo linker read, and
/// `20261229210114_oidc_login` the `redirect_uri` column of `pre_sessions`, and
/// `20261230041118_admin_window_opener` the `admin_window_opener` column of `sessions`, and
/// `20261230174646_runner_telemetry` the `runner_telemetry` table, and
/// `20261230183125_totals` the `totals` table, which the totals flush writes and reads, and
/// `20270102142449_interaction_deadline_kind` the deadline job, is in place: the
/// plane-wide jobs' `jobs_scope` constraint, the GitHub status table, the job log, the
/// `jobs_service_kind` constraint admitting `JOB_KIND_EVALUATE` and `JOB_KIND_SWEEP_COMMIT` by
/// their generated `job/v1` names, and `JOB_KIND_RECONCILE_PULL`, `JOB_KIND_PRIORITY_READ`,
/// `JOB_KIND_EFFECT`, `JOB_KIND_INTERACTION_DEADLINE`, `INTERACTION_KIND_REVIEW_REQUEST`,
/// `INTERACTION_KIND_NOTICE` and, with a number, `INTERACTION_KIND_ESCALATION` beside them,
/// the `notice_key` column of `interactions`, the runners' `mode` column, the jobs' `refused_at` column, the registration tokens table,
/// the pins' `job_config` table, the runners' `revoked_at` and `account_nickname` columns, the
/// records table, the `field_maps` table, the `job_log_follower` table, the `ticket_drafts` table,
/// the `revision_id` column of `run_revisions`, the `asks`, `interactions` and
/// `interaction_outcomes` tables, the `policy_sha256` column of `work_item_pins`, the
/// `bound_run` and `home_away_since` columns of `jobs`, the `sessions`, `login_tokens` and
/// `repo_roles` tables, the `provider` column of `pre_sessions`, the `user_code` column of
/// `device_logins`, the `item_permission_rules` table, the `directives` table, the
/// `app_grants` and `app_grant_epoch` tables, the `item_drafts` and `steer_messages` tables, the
/// `trust_permissions` table, the `item_sources` table, the `field_ids` table, the `revision`
/// column of `item_drafts`, the `item_draft_revision` table, the `facts` and `facts_head` tables,
/// the `project`, `value` and `echo_object_id` columns of `user_actions`, the `redirect_uri` column of `pre_sessions`, the `admin_window_opener` column of `sessions`, the `runner_telemetry` table, the `totals` table, the `jobs_status_check` constraint over the generated `job/v1` names, and the migrations ledger's rows of
/// `20261205103737_attempt_outcome_names` and
/// `20261205134030_assign_reason_names`, which change data only. False until the leader has
/// migrated.
///
/// The ledger is read through `query_to_xml` only once `to_regclass` finds it, because a plain
/// query of a missing table fails when the statement is parsed: a missing ledger reads as false.
pub(super) const SCHEMA_READY: &str = "SELECT EXISTS (SELECT 1 FROM pg_constraint \
     WHERE conname = 'jobs_scope' AND conrelid = to_regclass('mintswarm.jobs')) \
     AND to_regclass('mintswarm.github_status_components') IS NOT NULL \
     AND to_regclass('mintswarm.job_log') IS NOT NULL \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%JOB_KIND_SWEEP_COMMIT%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%JOB_KIND_RECONCILE_PULL%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%JOB_KIND_PRIORITY_READ%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%JOB_KIND_EFFECT%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%JOB_KIND_INTERACTION_DEADLINE%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%INTERACTION_KIND_REVIEW_REQUEST%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%INTERACTION_KIND_NOTICE%') \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_service_kind' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%INTERACTION_KIND_ESCALATION%') \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.interactions') AND attname = 'notice_key' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.runners') AND attname = 'mode' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.jobs') AND attname = 'refused_at' \
         AND NOT attisdropped) \
     AND to_regclass('mintswarm.registration_tokens') IS NOT NULL \
     AND to_regclass('mintswarm.job_config') IS NOT NULL \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.runners') AND attname = 'revoked_at' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.runners') AND attname = 'account_nickname' \
         AND NOT attisdropped) \
     AND to_regclass('mintswarm.records') IS NOT NULL \
     AND to_regclass('mintswarm.field_maps') IS NOT NULL \
     AND to_regclass('mintswarm.actions') IS NOT NULL \
     AND to_regclass('mintswarm.job_log_follower') IS NOT NULL \
     AND to_regclass('mintswarm.ticket_drafts') IS NOT NULL \
     AND to_regclass('mintswarm.asks') IS NOT NULL \
     AND to_regclass('mintswarm.interactions') IS NOT NULL \
     AND to_regclass('mintswarm.interaction_outcomes') IS NOT NULL \
     AND to_regclass('mintswarm.sessions') IS NOT NULL \
     AND to_regclass('mintswarm.login_tokens') IS NOT NULL \
     AND to_regclass('mintswarm.repo_roles') IS NOT NULL \
     AND to_regclass('mintswarm.item_permission_rules') IS NOT NULL \
     AND to_regclass('mintswarm.directives') IS NOT NULL \
     AND to_regclass('mintswarm.app_grants') IS NOT NULL \
     AND to_regclass('mintswarm.app_grant_epoch') IS NOT NULL \
     AND to_regclass('mintswarm.item_drafts') IS NOT NULL \
     AND to_regclass('mintswarm.steer_messages') IS NOT NULL \
     AND to_regclass('mintswarm.trust_permissions') IS NOT NULL \
     AND to_regclass('mintswarm.item_sources') IS NOT NULL \
     AND to_regclass('mintswarm.field_ids') IS NOT NULL \
     AND to_regclass('mintswarm.item_draft_revision') IS NOT NULL \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.item_drafts') AND attname = 'revision' \
         AND NOT attisdropped) \
     AND to_regclass('mintswarm.facts') IS NOT NULL \
     AND to_regclass('mintswarm.facts_head') IS NOT NULL \
     AND to_regclass('mintswarm.totals') IS NOT NULL \
     AND (SELECT count(*) FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.user_actions') \
         AND attname IN ('project', 'value', 'echo_object_id') AND NOT attisdropped) = 3 \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.pre_sessions') AND attname = 'provider' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.device_logins') AND attname = 'user_code' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.pre_sessions') AND attname = 'redirect_uri' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.sessions') \
         AND attname = 'admin_window_opener' AND NOT attisdropped) \
     AND to_regclass('mintswarm.runner_telemetry') IS NOT NULL \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.run_revisions') AND attname = 'revision_id' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.work_item_pins') AND attname = 'policy_sha256' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.jobs') AND attname = 'bound_run' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.jobs') AND attname = 'home_away_since' \
         AND NOT attisdropped) \
     AND EXISTS (SELECT 1 FROM pg_constraint \
         WHERE conname = 'jobs_status_check' AND conrelid = to_regclass('mintswarm.jobs') \
         AND pg_get_constraintdef(oid) LIKE '%JOB_STATUS_OPEN%') \
     AND CASE WHEN to_regclass('mintswarm_migrations.ledger') IS NULL THEN false \
         ELSE (xpath('/row/ready/text()', query_to_xml(\
         'SELECT EXISTS (SELECT 1 FROM mintswarm_migrations.ledger \
         WHERE schema = ''mintswarm'' AND version = ''20261205103737'') AS ready', \
         false, true, '')))[1]::text::boolean END \
     AND CASE WHEN to_regclass('mintswarm_migrations.ledger') IS NULL THEN false \
         ELSE (xpath('/row/ready/text()', query_to_xml(\
         'SELECT EXISTS (SELECT 1 FROM mintswarm_migrations.ledger \
         WHERE schema = ''mintswarm'' AND version = ''20261205134030'') AS ready', \
         false, true, '')))[1]::text::boolean END";

/// The listed columns of a job `j` with its work item `w`, after `job_columns!()`: the coalesced
/// project and issue, the work item's pause flag, the blockers' ids in ascending order, and for
/// a `reconcile_pull` job the phase of the pull row its payload's repository and its number
/// name, NULL for every other kind or while there is no such row.
macro_rules! listed_job_columns {
    () => {
        concat!(
            "SELECT ",
            job_columns!(),
            ", coalesce(j.project_id, w.project_id), coalesce(j.issue, w.issue), \
             coalesce(w.paused, false), \
             ARRAY(SELECT b.blocker_id FROM mintswarm.job_blocks b \
             WHERE b.blocked_id = j.id ORDER BY b.blocker_id), \
             (SELECT pr.phase FROM mintswarm.item_dag_pulls pr \
             WHERE j.kind = 'JOB_KIND_RECONCILE_PULL' AND pr.project_id = j.project_id \
             AND pr.repository = lower(j.payload ->> 'repository') AND pr.number = j.issue)"
        )
    };
}

/// The columns of an interaction's record `i` and its outcome `o`, read by
/// [`crate::queue::rows::interaction`]; each is NULL where the row has none. Every query that uses
/// it ends its columns with it.
macro_rules! interaction_columns {
    () => {
        "i.interaction_id, i.project_id, i.issue, i.repository, i.pull, i.kind, i.job_id, \
         i.run_id, i.call_path, i.ask_id, i.question_id, i.subject::text, i.assigned_logins, \
         i.deadline_at, i.opened_at, i.closed_at, o.ending, o.outcome, o.answer::text, o.reason, \
         o.identity, o.login, o.client, o.source_url, o.at, i.notice_key, i.recipient_logins, \
         i.recipient_teams"
    };
}

/// The decision tracker's locator of the project `p`, in ASCII lower case; empty when there is
/// none.
macro_rules! tracker_repository {
    () => {
        "coalesce((SELECT lower(t.locator) FROM mintswarm.project_trackers t \
         WHERE t.project_id = p.project_id AND t.tracker_key = p.decision_tracker), '')"
    };
}
pub(crate) use tracker_repository;

/// The project `$1` of a lock-free job or stage-run read, the read's first statement: always
/// one row, the statement's own clock, whether the project exists, and its tracker repository.
pub(super) const JOBS_PROJECT: &str = concat!(
    "SELECT statement_timestamp(), EXISTS (SELECT 1 FROM mintswarm.projects p \
     WHERE p.project_id = $1), \
     coalesce((SELECT ",
    tracker_repository!(),
    " FROM mintswarm.projects p WHERE p.project_id = $1), '')"
);

/// Every live job of project `$1`, through its work item or its own scope, with the listed
/// columns.
pub(super) const JOBS_OF_PROJECT: &str = concat!(
    listed_job_columns!(),
    " FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.project_id = $1 OR w.project_id = $1"
);

/// The open interaction jobs of project `$1`, through their work item or their own scope, with
/// the listed columns and their records: every `interactive` job that is not cancelled, of the kind
/// named `$2`, or of every kind when `$2` is NULL, and whose record assigns the login `$3`,
/// compared without case, or whatever it assigns when `$3` is NULL. The record is NULL for a
/// `capacity` job, which no login selects.
pub(super) const INTERACTIONS_OF_PROJECT: &str = concat!(
    listed_job_columns!(),
    ", ",
    interaction_columns!(),
    " FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     LEFT JOIN mintswarm.interactions i ON i.job_id = j.id \
     LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
     WHERE (j.project_id = $1 OR w.project_id = $1) \
     AND j.executor = 'EXECUTOR_INTERACTIVE' AND j.status <> 'JOB_STATUS_CANCELLED' \
     AND ($2::text IS NULL OR j.kind = $2) \
     AND ($3::text IS NULL OR EXISTS (SELECT 1 FROM unnest(i.assigned_logins) AS l(login) \
     WHERE lower(l.login) = lower($3::text)))"
);

/// The record of interaction `$1` with its outcome, whether or not its job is gone; no row when
/// there is none.
pub(super) const INTERACTION_ONE: &str = concat!(
    "SELECT ",
    interaction_columns!(),
    " FROM mintswarm.interactions i \
     LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
     WHERE i.interaction_id = $1"
);

/// The record of the interaction of job `$1` with its outcome; no row when the job has none.
pub(super) const INTERACTION_OF_JOB: &str = concat!(
    "SELECT ",
    interaction_columns!(),
    " FROM mintswarm.interactions i \
     LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
     WHERE i.job_id = $1"
);

/// What the interaction `$1` says about its issue's assignees: its project, its issue, its kind
/// and whether it lists someone.
pub(super) const INTERACTION_ASSIGNS: &str = "SELECT i.project_id, i.issue, i.kind, \
     cardinality(i.assigned_logins) > 0 FROM mintswarm.interactions i WHERE i.interaction_id = $1";

/// The id, the logins and the openness of each interaction of issue `$2` of project `$1` whose
/// kind is one of `$3` and that lists someone, in the order they opened: every one with no outcome,
/// whatever its job's status, and of the others those of the ids `$4`.
pub(super) const ASSIGNING_INTERACTIONS: &str = "SELECT i.interaction_id, i.assigned_logins, \
     o.interaction_id IS NULL FROM mintswarm.interactions i \
     LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
     WHERE i.project_id = $1 AND i.issue = $2 AND i.kind = ANY($3::text[]) \
     AND cardinality(i.assigned_logins) > 0 \
     AND (o.interaction_id IS NULL OR i.interaction_id = ANY($4::uuid[])) \
     ORDER BY i.interaction_id";

/// The job `$1`, of any project or plane-wide, with the listed columns, its project's tracker
/// repository and the statement's own clock.
pub(super) const JOB_ONE: &str = concat!(
    listed_job_columns!(),
    ", coalesce((SELECT ",
    tracker_repository!(),
    " FROM mintswarm.projects p WHERE p.project_id = coalesce(j.project_id, w.project_id)), ''), \
     statement_timestamp() \
     FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.id = $1"
);

/// What is left of the harness accounts project `$1`'s runners use, in one statement and so on
/// one clock, its own: `$2` the liveness window in seconds. The statement starts from the asked
/// id, so it always gives a row with the clock and whether the project exists; the runner's
/// columns are NULL when the project is unknown or has no runner that is connected and not
/// revoked, and the limit's when the runner reported none. Otherwise there is one row per runner
/// and limit, in the order of the runners' ids and of each report: the runner's id, account
/// nickname, capabilities, whether it is live, when it was last seen, whether it is throttled and
/// until when, NULL for an open-ended throttle or none in force; then the limit's name, its used
/// percentage, NULL when it is not a number, its reset time, NULL when it is absent or not
/// readable, whether that time has passed, and the time the runner measured it, NULL when that is
/// absent or not readable. A budget that is not an array reads as no limits, and an element with
/// no text name is left out.
pub(super) const BUDGET_OF_PROJECT: &str = concat!(
    "SELECT statement_timestamp(), p.project_id IS NOT NULL, r.runner_id, r.account_nickname, \
     r.capabilities::text, ",
    runner_live!(statement, "$2"),
    ", r.last_seen, ",
    runner_throttled!(statement),
    ", CASE WHEN ",
    runner_throttled!(statement),
    " AND isfinite(r.throttled_until) THEN r.throttled_until END, \
     l.name, l.used_percent, l.resets_at, \
     coalesce(l.resets_at <= statement_timestamp(), false), l.observed_at \
     FROM (SELECT $1::text AS project_id) asked \
     LEFT JOIN mintswarm.projects p ON p.project_id = asked.project_id \
     LEFT JOIN mintswarm.runners r ON r.project_id = p.project_id \
     AND r.connected_instance IS NOT NULL AND r.revoked_at IS NULL \
     LEFT JOIN LATERAL (\
     SELECT e.place, e.v ->> 'name' AS name, \
     CASE WHEN jsonb_typeof(e.v -> 'used_percent') = 'number' \
     THEN (e.v ->> 'used_percent')::double precision END AS used_percent, \
     CASE WHEN ",
    rfc3339!("(e.v ->> 'resets_at')"),
    " THEN (e.v ->> 'resets_at')::timestamptz END AS resets_at, \
     CASE WHEN ",
    rfc3339!("(e.v ->> 'observed_at')"),
    " THEN (e.v ->> 'observed_at')::timestamptz END AS observed_at \
     FROM jsonb_array_elements(CASE WHEN jsonb_typeof(r.budget) = 'array' \
     THEN r.budget ELSE '[]'::jsonb END) WITH ORDINALITY AS e(v, place) \
     WHERE jsonb_typeof(e.v -> 'name') = 'string') l ON true \
     ORDER BY r.runner_id, l.place"
);

/// A page of project `$1`'s stage runs: the leased jobs of the stage kinds `$2` and their
/// attempt-log rows with an attempt outcome, `$3` the issue number or NULL, `$4` true for
/// running ones only, false for ended ones only, or NULL, `$5` the end bound in microseconds
/// or NULL, which leaves the running ones out, `$6` and `$7` the previous page's last start, in
/// microseconds, and attempt, or NULL, and `$8` the limit. Every filter is inside both branches.
/// A leased job's attempt starts at its `lease_granted_at` and a logged one at its `started_at`,
/// the same instant once the attempt ends, so both are the union's `started_at` and an attempt
/// that ends between pages keeps its place.
///
/// The keyset compares a bound time with the union's `started_at` alias, never with
/// `lease_granted_at`. The bound time is a Postgres reading the plane served as the previous
/// page's last start, and it sets only where the page starts: it never stamps a column and
/// never decides a lease, a retry or readiness.
pub(super) const STAGE_RUNS: &str = concat!(
    "SELECT r.attempt, r.job_id, r.project_id, r.issue, r.kind, r.holder, r.started_at, \
     r.ended_at, r.outcome FROM (\
     SELECT j.lease_attempt AS attempt, j.id AS job_id, w.project_id AS project_id, \
     w.issue AS issue, j.kind AS kind, j.lease_holder AS holder, \
     j.lease_granted_at AS started_at, CAST(NULL AS timestamptz) AS ended_at, CAST(NULL AS text) AS outcome \
     FROM mintswarm.jobs j JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.status = 'JOB_STATUS_LEASED' AND w.project_id = $1::text \
     AND j.kind = ANY($2::text[]) \
     AND ($3::bigint IS NULL OR w.issue = $3::bigint) \
     AND ($4::boolean IS NULL OR $4::boolean) \
     AND $5::bigint IS NULL \
     UNION ALL \
     SELECT a.attempt, a.job_id, a.project_id, a.issue, a.kind, a.executor, a.started_at, \
     a.ended_at, a.outcome \
     FROM mintswarm.job_attempts a \
     WHERE a.project_id = $1::text AND a.kind = ANY($2::text[]) \
     AND ($3::bigint IS NULL OR a.issue = $3::bigint) \
     AND ($4::boolean IS NULL OR NOT $4::boolean) \
     AND a.outcome LIKE 'ATTEMPT\\_OUTCOME\\_KIND\\_%' \
     AND ($5::bigint IS NULL OR a.ended_at > ",
    micros!("$5"),
    ")) r \
     WHERE ($6::bigint IS NULL OR r.started_at < ",
    micros!("$6"),
    " OR (r.started_at = ",
    micros!("$6"),
    " AND r.attempt COLLATE \"C\" < $7::text COLLATE \"C\")) \
     ORDER BY r.started_at DESC, r.attempt COLLATE \"C\" DESC LIMIT $8"
);

/// The home runner of the active run the job `j` is bound to; NULL when it is bound to none, or
/// the run has ended or has no home.
macro_rules! bound_home {
    () => {
        "(SELECT h.home_runner FROM mintswarm.pipeline_runs h \
         WHERE h.run_id = j.bound_run AND h.status = 'active')"
    };
}

/// Project `$1`'s work-item runner jobs that are open or failed, and those whose lease the
/// holder text `$2` holds, or none when NULL, with the listed columns and, after them, the
/// lowest `capacity` blocker, the count of edges of any other reason, `phase2_ready_at`,
/// whether the work item has started its phase 2, `$3` the phase-2 kinds and `$4` the
/// implement kind, and the home runner of the active run the job is bound to. It compares no
/// time: the reader judges readiness on the snapshot's clock.
pub(super) const DIRECTIVES_OF_PROJECT: &str = concat!(
    listed_job_columns!(),
    ", (SELECT min(b.blocker_id) FROM mintswarm.job_blocks b \
     WHERE b.blocked_id = j.id AND b.reason = 'BLOCK_REASON_CAPACITY'), \
     (SELECT count(*) FROM mintswarm.job_blocks b \
     WHERE b.blocked_id = j.id AND b.reason <> 'BLOCK_REASON_CAPACITY'), \
     j.phase2_ready_at, ",
    item_started!("j.work_item_id", "$3", "$4"),
    ", ",
    bound_home!(),
    " FROM mintswarm.jobs j \
     JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE w.project_id = $1::text AND j.executor = 'EXECUTOR_RUNNER' \
     AND (j.status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED') \
     OR (j.status = 'JOB_STATUS_LEASED' AND j.lease_holder = $2::text))"
);

/// The job `$1`, whatever its status, executor, holder or scope, with [`DIRECTIVES_OF_PROJECT`]'s
/// columns in its order, `$2` the phase-2 kinds and `$3` the implement kind, and one more, last:
/// its project's tracker repository. It compares no time: a session's take judges the row on the
/// kept clock.
pub(super) const DIRECTIVE_ONE: &str = concat!(
    listed_job_columns!(),
    ", (SELECT min(b.blocker_id) FROM mintswarm.job_blocks b \
     WHERE b.blocked_id = j.id AND b.reason = 'BLOCK_REASON_CAPACITY'), \
     (SELECT count(*) FROM mintswarm.job_blocks b \
     WHERE b.blocked_id = j.id AND b.reason <> 'BLOCK_REASON_CAPACITY'), \
     j.phase2_ready_at, ",
    item_started!("j.work_item_id", "$2", "$3"),
    ", ",
    bound_home!(),
    ", coalesce((SELECT ",
    tracker_repository!(),
    " FROM mintswarm.projects p WHERE p.project_id = coalesce(j.project_id, w.project_id)), '') \
     FROM mintswarm.jobs j \
     LEFT JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.id = $1"
);

/// The stored answer of the newest action record of identity `$1`, RPC `$2`, target `$3` and
/// request id `$4` recorded within 24 hours of the kept clock; no row when there is none.
pub(super) const ACTION_REPLAY: &str = concat!(
    "SELECT a.answer FROM mintswarm.actions a \
     WHERE a.identity = $1::text AND a.rpc = $2::text AND a.target = $3::text \
     AND a.request_id = $4::text AND a.recorded_at > ",
    clock!(),
    " - interval '24 hours' \
     ORDER BY a.recorded_at DESC, a.id DESC LIMIT 1"
);

/// Records a committed Control API write at the kept clock: identity `$1`, client `$2` or NULL,
/// request id `$3`, RPC `$4`, target `$5` and the encoded answer `$6`.
pub(super) const ACTION_INSERT: &str = concat!(
    "INSERT INTO mintswarm.actions \
     (identity, client, request_id, rpc, target, recorded_at, answer) \
     VALUES ($1, $2, $3, $4, $5, ",
    clock!(),
    ", $6)"
);

/// Stores the runner directive `$1` for the runner `$2`, of kind `$3` with the encoded body `$4`
/// and the fence `$5`, `$6` or neither, issued at the kept clock. A runner that is not registered
/// fails the statement and so the caller's transaction.
pub(super) const RUNNER_DIRECTIVE_INSERT: &str = concat!(
    "INSERT INTO mintswarm.directives \
     (directive_id, runner_id, kind, body, attempt, lease_epoch, issued_at) \
     VALUES ($1, $2, $3, $4, $5, $6, ",
    clock!(),
    ")"
);

/// The ids of the runner `$1`'s unsettled directives, in issue order.
pub(super) const RUNNER_DIRECTIVES_UNSETTLED: &str = "SELECT d.directive_id \
     FROM mintswarm.directives d \
     WHERE d.runner_id = $1 AND d.settled_at IS NULL \
     ORDER BY d.issued_at, d.directive_id";

/// The body of the directive `$1` unless it is settled; no row for a settled or a missing one.
pub(super) const RUNNER_DIRECTIVE_BODY: &str = "SELECT d.body FROM mintswarm.directives d \
     WHERE d.directive_id = $1 AND d.settled_at IS NULL";

/// Stamps the directive `$1` as handed to a stream now, unless it is settled; the count of rows it
/// updated, 1 or 0. Lock-free.
pub(super) const RUNNER_DIRECTIVE_SEND: &str = "UPDATE mintswarm.directives \
     SET sent_at = statement_timestamp() \
     WHERE directive_id = $1 AND settled_at IS NULL";

/// Settles the directive `$1` of the runner `$2` with the disposition `$3`, unless it is settled
/// already; the count of rows it updated, 1 or 0. Lock-free.
pub(super) const RUNNER_DIRECTIVE_SETTLE: &str = "UPDATE mintswarm.directives \
     SET settled_at = statement_timestamp(), disposition = $3 \
     WHERE directive_id = $1 AND runner_id = $2 AND settled_at IS NULL";

/// How the directive `$1` of the runner `$2` stands: whether it was handed to a stream, whether it
/// is settled, with which disposition, and whether it is void; no row when the runner has no such
/// directive.
pub(super) const RUNNER_DIRECTIVE_STATE: &str = "SELECT d.sent_at IS NOT NULL, \
     d.settled_at IS NOT NULL, d.disposition, d.void \
     FROM mintswarm.directives d \
     WHERE d.directive_id = $1 AND d.runner_id = $2";

/// Every SQL text above, for the checks below.
#[cfg(test)]
pub(super) const ALL: &[&str] = &[
    BEGIN,
    SNAPSHOT_BEGIN,
    SETTINGS,
    LOCK,
    CLOCK,
    NOTIFY,
    COMMIT,
    ROLLBACK,
    LOCK_TIMEOUT,
    PLANE_TIME,
    UPSERT_WORK_ITEM,
    INSERT_JOB,
    CLOSES_CYCLE,
    INSERT_EDGE,
    DELETE_EDGE,
    DEPENDANTS,
    REFRESH_OPEN_SINCE,
    UNBLOCKED,
    DELETE_JOBS,
    DELETE_EMPTY_WORK_ITEMS,
    DELETION,
    NEWEST_INTERACTION,
    NEWEST_ASK,
    ASK_FIND,
    ITEM_OWNER,
    QUESTION_SET_ACK,
    ATTEMPT_ASSUMPTIONS,
    ITEM_OPEN_ASSUMPTIONS,
    CLOSE_INTERACTIONS,
    INSERT_ASK,
    INSERT_INTERACTION,
    NOTICE_BY_KEY,
    REPLACE_NOTICE,
    INSERT_OUTCOME,
    TAKE,
    KEPT_CLOCK,
    STAMP_PHASE2_READY,
    TAKE_CANDIDATES,
    GRANT_IDS,
    BIND_RUN,
    LOAD_PRIORITY_SHARE,
    SAVE_PRIORITY_SHARE,
    FENCED_JOB,
    RERUN,
    REPEAT,
    REPEAT_EXHAUSTED,
    COALESCE_FIND,
    COALESCE_MERGE,
    RAISE_PRIORITY,
    CARRY,
    JOB_EXISTS,
    REPEAT_EXHAUSTED_KIND,
    HAS_WORK_ITEM,
    FAIL_RETRY,
    FAIL_ESCALATE,
    FAIL_REFUSE,
    JOB_STANDINGS,
    SUSPEND,
    SAVE_CHECKPOINT,
    REOPEN,
    REPLACE_PAYLOAD,
    ESCALATION,
    ITEM_JOBS,
    ITEM_EDGES,
    ANY_EXPIRED,
    PROBE,
    LEASE_GRACE,
    EXPIRE,
    LOG_ENDED_ATTEMPT,
    LOG_RECORD,
    SHARE_RUNNER,
    RENEW,
    PRUNE_ATTEMPTS,
    PRESENCE_HELLO,
    PRESENCE_HEARTBEAT,
    RUNNER_ROW,
    ANY_TO_ASSIGN,
    NEXT_PLANE_DUE,
    ASSIGN_CANDIDATES,
    SWEEP_TARGETS,
    STAMP_HOME_AWAY,
    UNSTAMP_HOME_AWAY,
    LIVE_RUNNERS,
    PENDING_ASSIGNMENTS,
    RUNNER_STATS,
    ASSIGN_JOB,
    LOG_REASSIGNED,
    SCHEMA_READY,
    JOBS_PROJECT,
    JOBS_OF_PROJECT,
    INTERACTIONS_OF_PROJECT,
    REVIEW_REQUESTS_OF_PULL,
    INTERACTION_ONE,
    INTERACTION_OF_JOB,
    INTERACTION_ASSIGNS,
    ASSIGNING_INTERACTIONS,
    JOB_ONE,
    BUDGET_OF_PROJECT,
    STAGE_RUNS,
    DIRECTIVES_OF_PROJECT,
    RENEW_HELD,
    DIRECTIVE_ONE,
    ACTION_REPLAY,
    ACTION_INSERT,
    NOTIFY_RUNNER_DIRECTIVES,
    RUNNER_DIRECTIVE_INSERT,
    RUNNER_DIRECTIVES_UNSETTLED,
    RUNNER_DIRECTIVE_BODY,
    RUNNER_DIRECTIVE_SEND,
    RUNNER_DIRECTIVE_SETTLE,
    RUNNER_DIRECTIVE_STATE,
];

#[cfg(test)]
mod tests {
    use mintswarm_proto::job::queue::LoggedOutcome;
    use mintswarm_proto::job::v1::{BlockReason, Executor, JobStatus};
    use mintswarm_proto::runner::v1::AttemptOutcomeKind;

    use super::{
        ALL, ANY_EXPIRED, ANY_TO_ASSIGN, BUDGET_OF_PROJECT, CLOCK, EXPIRE, JOB_ONE, JOBS_PROJECT,
        LEASE_GRACE, LOG_REASSIGNED, NEXT_PLANE_DUE, NOTIFY_RUNNER_DIRECTIVES, PLANE_TIME,
        PRESENCE_HEARTBEAT, PRESENCE_HELLO, PRUNE_ATTEMPTS, RENEW, RENEW_HELD,
        RUNNER_DIRECTIVE_SEND, RUNNER_DIRECTIVE_SETTLE, RUNNER_ROW, RUNNER_STATS, SCHEMA_READY,
        STAGE_RUNS,
    };
    use crate::executor::listen;

    /// The columns only the plane's clock may stamp or be compared with.
    const STAMPED: &[&str] = &[
        "lease_expires_at",
        "not_before",
        "open_since",
        "assigned_at",
        "lease_granted_at",
        "refused_at",
        "phase2_ready_at",
        "last_seen",
        "opened_at",
        "closed_at",
        "deadline_at",
        "home_away_since",
        "issued_at",
        "sent_at",
        "settled_at",
    ];

    /// The reading a locking transaction keeps, as `clock!()` expands.
    const KEPT: &str = clock!();

    /// The clock of a statement on its own.
    const STATEMENT: &str = "statement_timestamp()";

    /// The plane's clocks a stamped column may be set from or compared with.
    const CLOCKS: &[&str] = &[KEPT, STATEMENT];

    /// Words that end the expression a stamped column stands in, at its own depth.
    const KEYWORDS: &[&str] = &[
        "and",
        "or",
        "where",
        "set",
        "on",
        "select",
        "returning",
        "then",
        "else",
        "when",
        "from",
        "values",
        "case",
        "end",
        "limit",
        "order",
    ];

    /// `sql` with each `<clock> + make_interval(…)` call replaced by `<clock>`, for each of
    /// [`CLOCKS`], or an error when `make_interval` appears in any other form.
    fn strip_intervals(sql: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut rest = sql;
        while let Some(at) = rest.find("make_interval(") {
            let before = &rest[..at];
            let Some(clock) = CLOCKS
                .iter()
                .find(|clock| before.ends_with(&format!("{clock} + ")))
            else {
                return Err(format!(
                    "make_interval not after a clock and ` + ` in {sql}"
                ));
            };
            out.push_str(&before[..before.len() - clock.len() - " + ".len()]);
            out.push_str(clock);
            let mut depth = 0usize;
            let mut end = None;
            for (index, c) in rest[at..].char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(at + index + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let end = end.ok_or_else(|| format!("unbalanced make_interval in {sql}"))?;
            rest = &rest[end..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The tokens of `text`: words (with `$`, `.` and `:`), and every other character on its
    /// own, blanks left out.
    fn tokens(text: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut word = String::new();
        for c in text.chars() {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '$' | '.' | ':') {
                word.push(c);
                continue;
            }
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            if !c.is_whitespace() {
                tokens.push(c.to_string());
            }
        }
        if !word.is_empty() {
            tokens.push(word);
        }
        tokens
    }

    /// Whether a parameter stands in the expression around `tokens[at]`: the tokens on either
    /// side up to a comma, an unmatched parenthesis or a keyword, at its own depth.
    fn param_beside(tokens: &[String], at: usize) -> bool {
        let is_param = |token: &str| {
            token.len() > 1 && token.starts_with('$') && token.as_bytes()[1].is_ascii_digit()
        };
        let ends = |token: &str| KEYWORDS.contains(&token.to_ascii_lowercase().as_str());
        let mut depth = 0usize;
        for token in &tokens[at + 1..] {
            match token.as_str() {
                "(" => depth += 1,
                ")" if depth == 0 => break,
                ")" => depth -= 1,
                "," if depth == 0 => break,
                token if depth == 0 && ends(token) => break,
                token if is_param(token) => return true,
                _ => {}
            }
        }
        depth = 0;
        for token in tokens[..at].iter().rev() {
            match token.as_str() {
                ")" => depth += 1,
                "(" if depth == 0 => break,
                "(" => depth -= 1,
                "," if depth == 0 => break,
                token if depth == 0 && ends(token) => break,
                token if is_param(token) => return true,
                _ => {}
            }
        }
        false
    }

    fn has_param(text: &str) -> bool {
        let bytes = text.as_bytes();
        bytes
            .windows(2)
            .any(|pair| pair[0] == b'$' && pair[1].is_ascii_digit())
    }

    fn names_stamped(text: &str) -> Option<&'static str> {
        STAMPED.iter().copied().find(|column| {
            text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|word| word == *column)
        })
    }

    /// The comma-separated parts of the parenthesised list that starts at `open`, split at
    /// depth 1 only.
    fn list_at(text: &str, open: usize) -> Vec<String> {
        let mut parts = Vec::new();
        let mut current = String::new();
        let mut depth = 0usize;
        for c in text[open..].chars() {
            match c {
                '(' => {
                    depth += 1;
                    if depth == 1 {
                        continue;
                    }
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        parts.push(current);
                        return parts;
                    }
                }
                ',' if depth == 1 => {
                    parts.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            }
            current.push(c);
        }
        parts
    }

    /// The reasons `sql` binds a client value to a stamped column.
    fn violations(sql: &str) -> Vec<String> {
        let stripped = match strip_intervals(sql) {
            Ok(stripped) => stripped,
            Err(error) => return vec![error],
        };
        let mut found = Vec::new();
        let tokens = tokens(&stripped);
        for (at, token) in tokens.iter().enumerate() {
            if let Some(column) = names_stamped(token)
                && param_beside(&tokens, at)
            {
                found.push(format!("a parameter beside {column} in {sql}"));
            }
        }
        // An insert pairs its columns with its values by position.
        for (at, _) in stripped.match_indices("INSERT INTO") {
            let statement = &stripped[at..];
            let Some(open) = statement.find('(') else {
                continue;
            };
            let columns = list_at(statement, open);
            if !columns.iter().any(|column| names_stamped(column).is_some()) {
                continue;
            }
            let Some(values_at) = statement.find("VALUES") else {
                found.push(format!(
                    "an insert of a stamped column without VALUES: {sql}"
                ));
                continue;
            };
            let values_open = values_at + statement[values_at..].find('(').unwrap_or(0);
            let values = list_at(statement, values_open);
            for (column, value) in columns.iter().zip(&values) {
                if let Some(stamped) = names_stamped(column)
                    && has_param(value)
                {
                    found.push(format!("`{}` is bound to {stamped}", value.trim()));
                }
            }
        }
        found
    }

    #[test]
    fn no_statement_binds_a_client_time_to_a_stamped_column() {
        let found: Vec<String> = ALL.iter().flat_map(|sql| violations(sql)).collect();
        assert!(found.is_empty(), "{found:#?}");
    }

    /// The Postgres functions that read the transaction's start, which in a locking transaction
    /// comes before the lock wait.
    const TRANSACTION_CLOCKS: &[&str] = &[
        "now",
        "transaction_timestamp",
        "current_timestamp",
        "current_time",
        "current_date",
        "localtimestamp",
        "localtime",
    ];

    /// The transaction clocks `sql` reads.
    fn transaction_clocks(sql: &str) -> Vec<&'static str> {
        let lower = sql.to_ascii_lowercase();
        let words: Vec<&str> = lower
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .collect();
        TRANSACTION_CLOCKS
            .iter()
            .copied()
            .filter(|clock| words.contains(clock))
            .collect()
    }

    #[test]
    fn only_the_plane_time_reads_the_transaction_clock() {
        let found: Vec<(&str, Vec<&str>)> = ALL
            .iter()
            .copied()
            .filter(|sql| *sql != PLANE_TIME)
            .filter_map(|sql| {
                let clocks = transaction_clocks(sql);
                (!clocks.is_empty()).then_some((sql, clocks))
            })
            .collect();
        assert!(found.is_empty(), "{found:#?}");
        assert_eq!(transaction_clocks(PLANE_TIME), ["now"]);
        assert_eq!(
            transaction_clocks("UPDATE mintswarm.jobs SET open_since = CURRENT_TIMESTAMP"),
            ["current_timestamp"]
        );
        for clock in CLOCKS {
            assert!(transaction_clocks(clock).is_empty(), "{clock}");
        }
    }

    /// Only the lock-free statements read the statement's own clock, besides [`CLOCK`], which
    /// takes the reading the others keep; the lock-free ones never read the kept reading, which
    /// is unset outside a locking transaction.
    #[test]
    fn each_statement_reads_its_own_clock() {
        for sql in ALL.iter().copied() {
            let lock_free = [
                RENEW,
                RENEW_HELD,
                ANY_EXPIRED,
                PRUNE_ATTEMPTS,
                PRESENCE_HELLO,
                PRESENCE_HEARTBEAT,
                RUNNER_ROW,
                ANY_TO_ASSIGN,
                NEXT_PLANE_DUE,
                JOBS_PROJECT,
                JOB_ONE,
                BUDGET_OF_PROJECT,
                RUNNER_DIRECTIVE_SEND,
                RUNNER_DIRECTIVE_SETTLE,
                LEASE_GRACE,
            ]
            .contains(&sql);
            assert_eq!(sql.contains(STATEMENT), lock_free || sql == CLOCK, "{sql}");
            if lock_free {
                assert!(!sql.contains(KEPT), "{sql}");
            }
        }
        assert!(CLOCK.contains("'mintswarm.clock'") && KEPT.contains("'mintswarm.clock'"));
    }

    /// The stage-run keyset compares a bound time only with the union's `started_at` alias,
    /// outside both branches, and the log branch serves only attempt outcomes.
    #[test]
    fn the_stage_run_keyset_compares_only_the_union_start() {
        let (branches, keyset) = STAGE_RUNS
            .rsplit_once(") r ")
            .expect("STAGE_RUNS selects from the union r");
        assert!(keyset.contains("r.started_at < (timestamptz 'epoch' + $6::bigint"));
        assert!(!keyset.contains("lease_granted_at"), "{keyset}");
        assert!(
            !branches.contains("$6") && !branches.contains("$7"),
            "{branches}"
        );
        assert!(
            branches.contains("j.lease_granted_at AS started_at"),
            "{branches}"
        );
        assert!(branches.contains("a.outcome LIKE 'ATTEMPT\\_OUTCOME\\_KIND\\_%'"));
        assert!(branches.contains("'JOB_STATUS_LEASED'"), "{branches}");
    }

    /// The grace moves only leased jobs' expiries, and leaves their holder, attempt and epoch as
    /// they are, so the fences and directives of the leases it moves still match.
    #[test]
    fn the_lease_grace_moves_only_leased_expiries_later() {
        assert!(
            LEASE_GRACE.contains("status = 'JOB_STATUS_LEASED'"),
            "{LEASE_GRACE}"
        );
        let (set, filter) = LEASE_GRACE
            .split_once(" WHERE ")
            .expect("LEASE_GRACE has a WHERE");
        let assigned = set.split_once(" SET ").expect("LEASE_GRACE sets").1;
        assert_eq!(assigned.matches(" = ").count(), 1, "{assigned}");
        assert!(
            assigned.trim_start().starts_with("lease_expires_at = "),
            "{assigned}"
        );
        assert!(
            filter.contains("lease_expires_at < statement_timestamp()"),
            "{filter}"
        );
        for column in ["lease_holder", "lease_attempt", "lease_epoch"] {
            assert!(!LEASE_GRACE.contains(column), "{LEASE_GRACE}");
        }
    }

    #[test]
    fn expiry_logs_the_lost_outcome() {
        let literal = format!("'{}'", AttemptOutcomeKind::Lost.as_str_name());
        assert!(EXPIRE.contains(&literal), "{EXPIRE}");
        assert!(!EXPIRE.contains("'expired'"), "{EXPIRE}");
    }

    #[test]
    fn the_assigner_logs_reassigned_and_counts_successes() {
        let literal = format!("'{}'", LoggedOutcome::Reassigned.as_str());
        assert!(LOG_REASSIGNED.contains(&literal), "{LOG_REASSIGNED}");
        let succeeded = format!("'{}'", AttemptOutcomeKind::Succeeded.as_str_name());
        assert!(RUNNER_STATS.contains(&succeeded), "{RUNNER_STATS}");
    }

    /// A runner-supplied time is cast only after the RFC 3339 test, inside a `CASE`.
    #[test]
    fn runner_times_are_cast_only_after_the_test() {
        for sql in ALL {
            for (at, _) in sql.match_indices("::timestamptz") {
                let before = &sql[..at];
                let guarded = before.rfind("pg_input_is_valid").is_some_and(|test| {
                    before[test..].contains(" THEN ") && before[..test].contains("CASE WHEN")
                });
                let literal = before.ends_with("'infinity'");
                assert!(guarded || literal, "an unguarded cast in {sql}");
            }
        }
    }

    #[test]
    fn the_scan_finds_bound_stamps() {
        for sql in [
            "UPDATE mintswarm.jobs SET not_before = $1 WHERE id = $2",
            "SELECT 1 FROM mintswarm.jobs WHERE lease_expires_at <= $1",
            "UPDATE mintswarm.jobs SET open_since = $1 + make_interval(secs => $2)",
            "UPDATE mintswarm.jobs SET open_since = now() + make_interval(secs => $1)",
            "INSERT INTO mintswarm.jobs (kind, assigned_at) VALUES ($1, $2)",
            "INSERT INTO mintswarm.jobs (kind, lease_granted_at) SELECT $1, $2",
            "UPDATE mintswarm.jobs \
             SET open_since = statement_timestamp() + make_interval(secs => $1) + $2",
            "UPDATE mintswarm.jobs SET not_before = coalesce($1, statement_timestamp()) \
             WHERE id = $2",
            concat!(
                "SELECT 1 FROM mintswarm.jobs j WHERE greatest($1, ",
                clock!(),
                ") > j.assigned_at"
            ),
        ] {
            assert!(!violations(sql).is_empty(), "{sql}");
        }
        for sql in [
            "UPDATE mintswarm.jobs \
             SET not_before = statement_timestamp() + make_interval(secs => $1) WHERE id = $2",
            concat!(
                "UPDATE mintswarm.jobs SET not_before = ",
                clock!(),
                " + make_interval(secs => $1) WHERE id = $2"
            ),
            "INSERT INTO mintswarm.jobs (kind, not_before) VALUES ($1, statement_timestamp())",
        ] {
            assert!(violations(sql).is_empty(), "{sql}: {:?}", violations(sql));
        }
    }

    /// The upper-case SQL words that mark a string literal as SQL text.
    const SQL_WORDS: &[&str] = &[
        "SELECT",
        "INSERT",
        "UPDATE",
        "DELETE",
        "WITH",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
        "NOTIFY",
        "SET LOCAL",
    ];

    /// The string literals of Rust source `source`, skipping line comments and char literals.
    fn string_literals(source: &str) -> Vec<String> {
        let mut literals = Vec::new();
        let mut chars = source.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '/' if chars.peek() == Some(&'/') => {
                    for c in chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                }
                '\'' => {
                    // A char literal such as '"' or '\'', or a lifetime, which has no closing
                    // quote within three characters.
                    let ahead: String = chars.clone().take(3).collect();
                    if let Some(escaped) = ahead.strip_prefix('\\') {
                        if let Some(end) = escaped.get(1..).and_then(|rest| rest.find('\'')) {
                            for _ in 0..end + 3 {
                                chars.next();
                            }
                        }
                    } else if ahead.chars().nth(1) == Some('\'') {
                        chars.next();
                        chars.next();
                    }
                }
                '"' => {
                    let mut literal = String::new();
                    while let Some(c) = chars.next() {
                        match c {
                            '\\' => {
                                if let Some(escaped) = chars.next() {
                                    literal.push('\\');
                                    literal.push(escaped);
                                }
                            }
                            '"' => break,
                            c => literal.push(c),
                        }
                    }
                    literals.push(literal);
                }
                _ => {}
            }
        }
        literals
    }

    fn sql_words_in(literal: &str) -> Vec<&'static str> {
        SQL_WORDS
            .iter()
            .copied()
            .filter(|word| {
                literal.match_indices(word).any(|(at, _)| {
                    let before = literal[..at].chars().next_back();
                    let after = literal[at + word.len()..].chars().next();
                    !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                        && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                })
            })
            .collect()
    }

    #[test]
    fn the_store_holds_no_sql_text_of_its_own() {
        let found: Vec<(String, Vec<&str>)> = [
            include_str!("postgres.rs"),
            include_str!("interactions.rs"),
            include_str!("assignees.rs"),
            include_str!("locked.rs"),
            include_str!("presence.rs"),
            include_str!("transaction.rs"),
            include_str!("question_sets.rs"),
            include_str!("runner_directives.rs"),
            include_str!("../item_dag/postgres.rs"),
            include_str!("../runner_link.rs"),
            include_str!("../runner_link/directive_feed.rs"),
            include_str!("../runner_link/question_set.rs"),
            include_str!("../assigner.rs"),
            include_str!("../pins.rs"),
            include_str!("../pins/github.rs"),
            include_str!("../runs.rs"),
            include_str!("../runs/log.rs"),
            include_str!("../executor/pin.rs"),
            include_str!("../field_maps.rs"),
            include_str!("../field_maps/postgres.rs"),
            include_str!("../intake.rs"),
            include_str!("../intake/drafts.rs"),
            include_str!("../intake/search.rs"),
            include_str!("../reply.rs"),
        ]
        .into_iter()
        .flat_map(string_literals)
        .filter_map(|literal| {
            let words = sql_words_in(&literal);
            (!words.is_empty()).then_some((literal, words))
        })
        .collect();
        assert!(found.is_empty(), "{found:#?}");
    }

    /// The columns that hold a generated `job/v1` name, each with its type's prefix.
    const NAMED_COLUMNS: [(&str, &str); 3] = [
        ("status", "JOB_STATUS_"),
        ("executor", "EXECUTOR_"),
        ("reason", "BLOCK_REASON_"),
    ];

    /// Whether `name` is a specified value of the type whose names start with `prefix`.
    fn is_generated(prefix: &str, name: &str) -> bool {
        match prefix {
            "JOB_STATUS_" => {
                JobStatus::from_str_name(name).is_some_and(|v| v != JobStatus::Unspecified)
            }
            "EXECUTOR_" => {
                Executor::from_str_name(name).is_some_and(|v| v != Executor::Unspecified)
            }
            "BLOCK_REASON_" => {
                BlockReason::from_str_name(name).is_some_and(|v| v != BlockReason::Unspecified)
            }
            _ => false,
        }
    }

    /// The quoted SQL literals in `text`, without their quotes.
    fn quoted(text: &str) -> Vec<&str> {
        text.split('\'').skip(1).step_by(2).collect()
    }

    /// Whether the word `column` starts at `at` in `text`, with nothing of a name before it but
    /// a table alias's dot.
    fn column_at(text: &str, at: usize, column: &str) -> bool {
        let before = text[..at].chars().next_back();
        let after = text[at + column.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// The aliases `text` gives `mintswarm.pipeline_runs`, whose `status` is the engine's
    /// `active` or `ended`, not a job's.
    fn run_aliases(text: &str) -> Vec<&str> {
        text.match_indices("mintswarm.pipeline_runs ")
            .filter_map(|(at, table)| {
                text[at + table.len()..]
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .next()
            })
            .filter(|alias| !alias.is_empty())
            .collect()
    }

    /// The stored names of statuses, executors and block reasons are the generated `job/v1`
    /// names: every such literal parses, and every literal compared with or written to one of
    /// those columns carries the column's prefix. A run's `status`, through an alias of
    /// `mintswarm.pipeline_runs`, is the engine's and is left out.
    #[test]
    fn stored_names_are_generated() {
        let mut found = Vec::new();
        for text in ALL {
            let runs = run_aliases(text);
            for literal in quoted(text) {
                for (_, prefix) in NAMED_COLUMNS {
                    if literal.starts_with(prefix) && !is_generated(prefix, literal) {
                        found.push(format!("{literal} is not generated in {text}"));
                    }
                }
            }
            for (column, prefix) in NAMED_COLUMNS {
                for (at, _) in text.match_indices(column) {
                    if !column_at(text, at, column) {
                        continue;
                    }
                    if runs
                        .iter()
                        .any(|alias| text[..at].ends_with(&format!("{alias}.")))
                    {
                        continue;
                    }
                    let rest = text[at + column.len()..].trim_start();
                    let literals = if let Some(value) =
                        ["= '", "<> '"].iter().find_map(|op| rest.strip_prefix(op))
                    {
                        vec![value.split('\'').next().unwrap_or_default().to_owned()]
                    } else if let Some(list) = rest.strip_prefix("IN (") {
                        let open = text.len() - list.len() - 1;
                        list_at(text, open)
                            .iter()
                            .map(|part| part.trim().trim_matches('\'').to_owned())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    for literal in literals {
                        if !literal.starts_with(prefix) {
                            found.push(format!("{column} against {literal:?} in {text}"));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "{found:#?}");
    }

    /// `SCHEMA_READY` keeps every probe the earlier migrations gave it, beside the probes of the
    /// generated status and kind names and the probes of the attempt outcome names' and the
    /// assign reason names' ledger rows.
    #[test]
    fn schema_ready_keeps_every_probe() {
        for probe in [
            "'jobs_scope'",
            "'mintswarm.github_status_components'",
            "'mintswarm.job_log'",
            "'jobs_service_kind'",
            "'%JOB_KIND_SWEEP_COMMIT%'",
            "'%JOB_KIND_RECONCILE_PULL%'",
            "'%JOB_KIND_PRIORITY_READ%'",
            "'%JOB_KIND_EFFECT%'",
            "'%JOB_KIND_INTERACTION_DEADLINE%'",
            "'%INTERACTION_KIND_REVIEW_REQUEST%'",
            "'%INTERACTION_KIND_NOTICE%'",
            "'%INTERACTION_KIND_ESCALATION%'",
            "'notice_key'",
            "'mode'",
            "'refused_at'",
            "'mintswarm.registration_tokens'",
            "'mintswarm.job_config'",
            "'revoked_at'",
            "'account_nickname'",
            "'mintswarm.records'",
            "'mintswarm.field_maps'",
            "'mintswarm.actions'",
            "'mintswarm.job_log_follower'",
            "'mintswarm.ticket_drafts'",
            "'mintswarm.asks'",
            "'mintswarm.interactions'",
            "'mintswarm.interaction_outcomes'",
            "'mintswarm.sessions'",
            "'mintswarm.login_tokens'",
            "'mintswarm.repo_roles'",
            "'mintswarm.app_grants'",
            "'mintswarm.app_grant_epoch'",
            "'mintswarm.item_drafts'",
            "'mintswarm.steer_messages'",
            "'mintswarm.trust_permissions'",
            "'mintswarm.item_sources'",
            "'mintswarm.field_ids'",
            "'mintswarm.item_draft_revision'",
            "'revision'",
            "'mintswarm.facts'",
            "'mintswarm.facts_head'",
            "'mintswarm.totals'",
            "'mintswarm.directives'",
            "'mintswarm.run_revisions'",
            "'revision_id'",
            "'mintswarm.work_item_pins'",
            "'policy_sha256'",
            "'bound_run'",
            "'home_away_since'",
            "'jobs_status_check'",
            "'%JOB_STATUS_OPEN%'",
            "'mintswarm_migrations.ledger'",
            "''20261205103737''",
            "''20261205134030''",
        ] {
            assert!(SCHEMA_READY.contains(probe), "SCHEMA_READY lost {probe}");
        }
    }

    /// The runner directives' notification names the channel the runner links listen on.
    #[test]
    fn the_runner_directive_notification_names_the_listened_channel() {
        assert_eq!(
            NOTIFY_RUNNER_DIRECTIVES,
            format!("NOTIFY {}", listen::RUNNER_DIRECTIVE_CHANNEL)
        );
        assert_ne!(listen::RUNNER_DIRECTIVE_CHANNEL, listen::QUEUE_CHANNEL);
    }

    #[test]
    fn the_literal_scan_finds_sql() {
        let source = "let a = '\"'; // \"SELECT in a comment\"\nlet b = \"DELETE FROM x\";";
        let found: Vec<_> = string_literals(source)
            .iter()
            .flat_map(|literal| sql_words_in(literal))
            .collect();
        assert_eq!(found, ["DELETE"]);
    }
}

#[cfg(all(test, feature = "pg-tests"))]
mod prepare_tests {
    use tokio_postgres::NoTls;

    use super::ALL;
    use crate::migrations;
    use crate::testing::pg;

    /// Every text prepares on a migrated database: its tables, columns, functions and parameter
    /// types all resolve, `pg_input_is_valid` included, which needs Postgres 16 or later.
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
