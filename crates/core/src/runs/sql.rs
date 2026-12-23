//! Every SQL text [`PgRuns`](super::PgRuns) sends of its own, and nowhere else. The locked
//! transaction's control (`BEGIN`, the lock, the clock reading, `NOTIFY`, `COMMIT` and
//! `ROLLBACK`) and the snapshot's are the job queue's, in `crate::queue`.
//!
//! - A write stamps `admitted_at`, `ended_at`, `granted_at`, `recorded_at` or `created_at` with
//!   the clock the locked transaction kept, read back as `clock!()`, never with a bound time.
//!   Outside a locked transaction the setting is unset or empty, so a stamping statement sent
//!   there fails.
//! - Every write a run makes is fenced: one statement whose `owner` CTE, `run_fence!()`, finds
//!   the `work_item_owner` row of the ownership key `$1` to `$4` naming run `$5` at lease epoch
//!   `$6`; whose `target` CTE finds the row written and checks the run may write it; and whose
//!   `written` CTE writes only when both hold. It returns the three as `fenced_flags!()`, so a
//!   stale fence is told apart from a missing row.
//! - The writes made for no run yet, or for the subject rather than a run, are not fenced, and
//!   neither is [`CLAIM_HOME`], the claim's home write: a runner's claim runs under the queue's
//!   lock with no run fence, and sets the home of the homeless active runs whose bound jobs it
//!   granted. The engine writer runs under the same lock, so the home it loaded cannot change
//!   under it. Nor is [`MOVE_ITEM_RESOURCE`], the item-scoped move made for no run, which writes
//!   only while no run owns the item's key.
//! - Jsonb values are bound as text and read back as text, so the plane never interprets them.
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

/// The fence of a run's write: the owner row of key `$1` to `$4` names run `$5` at epoch `$6`.
macro_rules! run_fence {
    () => {
        concat!(
            "WITH owner AS (SELECT 1 FROM mintswarm.work_item_owner o ",
            "WHERE o.project_id = $1::text AND o.subject_kind = $2::text ",
            "AND o.subject_number = $3::bigint AND o.group_name = $4::text ",
            "AND o.run_id = $5::uuid AND o.lease_epoch = $6::bigint)"
        )
    };
}

/// A fenced write's result: whether the owner matched, the target was found and the row was
/// written.
macro_rules! fenced_flags {
    () => {
        concat!(
            " SELECT EXISTS (SELECT 1 FROM owner), EXISTS (SELECT 1 FROM target), ",
            "EXISTS (SELECT 1 FROM written)"
        )
    };
}

/// Whether frame `$n` is a frame of the fenced run `$5`, or null.
macro_rules! frame_of_run {
    ($param:literal) => {
        concat!(
            "($",
            $param,
            "::uuid IS NULL OR EXISTS (SELECT 1 FROM mintswarm.run_frames f ",
            "WHERE f.frame_id = $",
            $param,
            "::uuid AND f.run_id = $5::uuid))"
        )
    };
}

/// Whether resource `s` is owned by a frame of the fenced run `$5`, or by the work item of that
/// run, `r`.
macro_rules! resource_of_run {
    () => {
        concat!(
            "((s.owner_kind = 'frame' AND EXISTS (SELECT 1 FROM mintswarm.run_frames g ",
            "WHERE g.frame_id = s.owner_frame AND g.run_id = $5::uuid)) ",
            "OR (s.owner_kind = 'work_item' AND s.project_id = r.project_id ",
            "AND s.issue = r.issue))"
        )
    };
}

/// Inserts run `$5` of the project `$1` and issue `$6`, when the ownership key `$1` to `$4` has
/// no owning run: `$7` the pipeline, `$8` the definitions digest, `$9` the program's sha256,
/// `$10` the trigger kind, `$11` the trigger subject, `$12` the lineage, `$13` the origin run
/// and `$14` the home runner. Returns its id when it wrote.
pub(super) const INSERT_RUN: &str = concat!(
    "INSERT INTO mintswarm.pipeline_runs \
     (run_id, project_id, issue, pipeline, definitions_digest, program_sha256, trigger_kind, \
     trigger_subject, lineage, origin_run, home_runner, status, admitted_at) \
     SELECT $5::uuid, $1::text, $6::bigint, $7::text, $8::text, $9::text, $10::text, \
     $11::text::jsonb, $12::uuid[], $13::uuid, $14::text, 'active', ",
    clock!(),
    " WHERE NOT EXISTS (SELECT 1 FROM mintswarm.work_item_owner o \
     WHERE o.project_id = $1::text AND o.subject_kind = $2::text \
     AND o.subject_number = $3::bigint AND o.group_name = $4::text AND o.run_id IS NOT NULL) \
     RETURNING run_id"
);

/// Grants the ownership key `$1` to `$4` to run `$5` when no run owns it: a new row at epoch 1,
/// or the kept row with its epoch raised by one. Returns the granted epoch.
pub(super) const GRANT: &str = concat!(
    "INSERT INTO mintswarm.work_item_owner AS o \
     (project_id, subject_kind, subject_number, group_name, run_id, lease_epoch, granted_at) \
     VALUES ($1::text, $2::text, $3::bigint, $4::text, $5::uuid, 1, ",
    clock!(),
    ") ON CONFLICT (project_id, subject_kind, subject_number, group_name) DO UPDATE SET \
     run_id = EXCLUDED.run_id, lease_epoch = o.lease_epoch + 1, granted_at = EXCLUDED.granted_at \
     WHERE o.run_id IS NULL \
     RETURNING lease_epoch"
);

/// Raises the runs admitted under the limit key `$1` to `$4` by one.
pub(super) const RAISE_LIMIT: &str = "INSERT INTO mintswarm.run_limits AS l \
     (project_id, subject_kind, subject_number, group_name, admitted) \
     VALUES ($1::text, $2::text, $3::bigint, $4::text, 1) \
     ON CONFLICT (project_id, subject_kind, subject_number, group_name) DO UPDATE SET \
     admitted = l.admitted + 1";

/// Releases the fenced ownership: the owner row keeps its epoch and names no run.
pub(super) const RELEASE: &str = concat!(
    run_fence!(),
    ", target AS (SELECT 1 FROM owner), \
     written AS (UPDATE mintswarm.work_item_owner o SET run_id = NULL \
     WHERE o.project_id = $1::text AND o.subject_kind = $2::text \
     AND o.subject_number = $3::bigint AND o.group_name = $4::text \
     AND o.run_id = $5::uuid AND o.lease_epoch = $6::bigint RETURNING 1)",
    fenced_flags!()
);

/// Sets the fenced run's home runner to `$7` and, when `$8` is not null, ends it with the
/// outcome `$8`, by the ending `$9`, `exit` or `engine`. An ended run's outcome is final: ending
/// it again finds no target and writes nothing.
pub(super) const UPDATE_RUN: &str = concat!(
    run_fence!(),
    ", target AS (SELECT 1 FROM mintswarm.pipeline_runs r WHERE r.run_id = $5::uuid \
     AND ($8::text IS NULL OR r.status = 'active')), \
     written AS (UPDATE mintswarm.pipeline_runs r SET home_runner = $7::text, \
     outcome = coalesce($8::text, r.outcome), \
     status = CASE WHEN $8::text IS NULL THEN r.status ELSE 'ended' END, \
     ended_by = CASE WHEN $8::text IS NULL THEN r.ended_by ELSE $9::text END, \
     ended_at = CASE WHEN $8::text IS NULL THEN r.ended_at ELSE ",
    clock!(),
    " END WHERE r.run_id = $5::uuid AND EXISTS (SELECT 1 FROM owner) \
     AND EXISTS (SELECT 1 FROM target) RETURNING 1)",
    fenced_flags!()
);

/// Makes runner `$2` the home of each active run with no home that one of the jobs `$1` is
/// bound to: the claim's home write, which no run fence guards.
pub(super) const CLAIM_HOME: &str = "UPDATE mintswarm.pipeline_runs r SET home_runner = $2::text \
     WHERE r.status = 'active' AND r.home_runner IS NULL \
     AND r.run_id IN (SELECT j.bound_run FROM mintswarm.jobs j \
     WHERE j.id = ANY($1::bigint[]) AND j.bound_run IS NOT NULL)";

/// Sets the closing value of the fenced run to `$7`, or clears it, while the run is active.
pub(super) const SET_CLOSING: &str = concat!(
    run_fence!(),
    ", target AS (SELECT 1 FROM mintswarm.pipeline_runs r \
     WHERE r.run_id = $5::uuid AND r.status = 'active'), \
     written AS (UPDATE mintswarm.pipeline_runs r SET closing = $7::text::jsonb \
     WHERE r.run_id = $5::uuid AND r.status = 'active' AND EXISTS (SELECT 1 FROM owner) \
     RETURNING 1)",
    fenced_flags!()
);

/// Inserts frame `$7` of the fenced run, under parent frame `$8` of the run or none: `$9` the
/// call path, `$10` the position, `$11` the pass, `$12` the pass targets, `$13` the status,
/// `$14` the held resets and `$15` the call place that entered it.
pub(super) const INSERT_FRAME: &str = concat!(
    run_fence!(),
    ", target AS (SELECT r.run_id FROM mintswarm.pipeline_runs r WHERE r.run_id = $5::uuid AND ",
    frame_of_run!("8"),
    "), written AS (INSERT INTO mintswarm.run_frames \
     (frame_id, run_id, parent_frame, call_path, position, pass, pass_targets, status, \
     held_resets, entered_by) \
     SELECT $7::uuid, t.run_id, $8::uuid, $9::text, $10::integer, $11::integer, \
     $12::integer[], $13::text, $14::text::jsonb, $15::text::jsonb \
     FROM target t WHERE EXISTS (SELECT 1 FROM owner) RETURNING 1)",
    fenced_flags!()
);

/// Sets the state of frame `$7` of the fenced run: `$8` the position, `$9` the pass, `$10` the
/// pass targets, `$11` the status and `$12` the held resets.
pub(super) const UPDATE_FRAME: &str = concat!(
    run_fence!(),
    ", target AS (SELECT 1 FROM mintswarm.run_frames f \
     WHERE f.frame_id = $7::uuid AND f.run_id = $5::uuid), \
     written AS (UPDATE mintswarm.run_frames f SET position = $8::integer, pass = $9::integer, \
     pass_targets = $10::integer[], status = $11::text, held_resets = $12::text::jsonb \
     WHERE f.frame_id = $7::uuid AND f.run_id = $5::uuid AND EXISTS (SELECT 1 FROM owner) \
     RETURNING 1)",
    fenced_flags!()
);

/// Sets the counter of frame `$7` of the fenced run for guarded call `$8` and `from` `$9` to
/// `$10`.
pub(super) const SET_COUNTER: &str = concat!(
    run_fence!(),
    ", target AS (SELECT f.frame_id FROM mintswarm.run_frames f \
     WHERE f.frame_id = $7::uuid AND f.run_id = $5::uuid), \
     written AS (INSERT INTO mintswarm.frame_counters (frame_id, guarded_call, from_call, count) \
     SELECT t.frame_id, $8::text, $9::text, $10::integer \
     FROM target t WHERE EXISTS (SELECT 1 FROM owner) \
     ON CONFLICT (frame_id, guarded_call, from_call) DO UPDATE SET count = EXCLUDED.count \
     RETURNING 1)",
    fenced_flags!()
);

/// The newest revision's id, of any run.
pub(super) const NEWEST_REVISION: &str =
    "SELECT revision_id FROM mintswarm.run_revisions ORDER BY revision_id DESC LIMIT 1";

/// What a reference to the revision of run `$1` in frame `$2` with call path `$3`, output `$4`,
/// pass `$5` and place `$6` gives: the revision itself or, when that is a copy, its original, with the facts
/// a copy or a response takes over. One step is enough, since a stored `refers_to` never names a
/// copy. A copy is a row that refers to another and has no job.
pub(super) const REFERRED_REVISION: &str = "SELECT o.revision_id, o.data_kind, o.summary::text, \
     o.judged_kind, o.judged_revision \
     FROM mintswarm.run_revisions v JOIN mintswarm.run_revisions o ON o.revision_id = \
     CASE WHEN v.job_id IS NULL THEN coalesce(v.refers_to, v.revision_id) \
     ELSE v.revision_id END \
     WHERE v.run_id = $1::uuid AND v.frame_id = $2::uuid AND v.call_path = $3::text \
     AND v.output = $4::text AND v.pass = $5::integer AND v.place = $6::text::jsonb";

/// Inserts a revision of the fenced run in its frame `$7`: `$8` the call path, `$9` the
/// output, `$10` the pass, `$11` the kind, `$12` the sha256, `$13` the validity and `$14` its id.
/// `$15` tells that the revision it refers to was found, or that it refers to none; without it
/// there is no target. Its facts are `$16` the data kind, `$17` the job, `$18` the attempt, `$19`
/// whether it was made at a review cap, `$20` the kind and `$21` the revision judged, `$22` the
/// revision referred to and `$23` the summary. `$24` is its call place.
pub(super) const INSERT_REVISION: &str = concat!(
    run_fence!(),
    ", target AS (SELECT f.run_id, f.frame_id FROM mintswarm.run_frames f \
     WHERE f.frame_id = $7::uuid AND f.run_id = $5::uuid AND $15::boolean), \
     written AS (INSERT INTO mintswarm.run_revisions \
     (run_id, frame_id, call_path, output, pass, kind, sha256, validity, revision_id, \
     data_kind, job_id, attempt, at_review_cap, judged_kind, judged_revision, refers_to, \
     summary, place, recorded_at) \
     SELECT t.run_id, t.frame_id, $8::text, $9::text, $10::integer, $11::text, $12::text, \
     $13::text, $14::uuid, $16::text, $17::bigint, $18::text, $19::boolean, $20::text, \
     $21::text, $22::uuid, $23::text::jsonb, $24::text::jsonb, ",
    clock!(),
    " FROM target t WHERE EXISTS (SELECT 1 FROM owner) RETURNING 1)",
    fenced_flags!()
);

/// Sets the validity of the fenced run's revision in frame `$7` with call path `$8`, output
/// `$9`, pass `$10` and place `$12` to `$11`.
pub(super) const SET_VALIDITY: &str = concat!(
    run_fence!(),
    ", target AS (SELECT 1 FROM mintswarm.run_revisions v \
     WHERE v.run_id = $5::uuid AND v.frame_id = $7::uuid AND v.call_path = $8::text \
     AND v.output = $9::text AND v.pass = $10::integer AND v.place = $12::text::jsonb), \
     written AS (UPDATE mintswarm.run_revisions v SET validity = $11::text \
     WHERE v.run_id = $5::uuid AND v.frame_id = $7::uuid AND v.call_path = $8::text \
     AND v.output = $9::text AND v.pass = $10::integer AND v.place = $12::text::jsonb \
     AND EXISTS (SELECT 1 FROM owner) RETURNING 1)",
    fenced_flags!()
);

/// The newest result's id, of any run.
pub(super) const NEWEST_RESULT: &str =
    "SELECT result_id FROM mintswarm.run_results ORDER BY result_id DESC LIMIT 1";

/// Inserts result `$7` of the fenced run in its frame `$8`: `$9` the call path, `$10` the pass,
/// `$11` the call place, `$12` the job, `$13` the attempt, `$14` the status, `$15` the outcome,
/// `$16` the cause, `$17` the revisions read, `$18` the revisions produced, `$19` the resources
/// made, `$20` the reported facts and `$21` whether the job came late.
pub(super) const INSERT_RESULT: &str = concat!(
    run_fence!(),
    ", target AS (SELECT f.run_id, f.frame_id FROM mintswarm.run_frames f \
     WHERE f.frame_id = $8::uuid AND f.run_id = $5::uuid), \
     written AS (INSERT INTO mintswarm.run_results \
     (result_id, run_id, frame_id, call_path, pass, place, job_id, attempt, status, outcome, \
     cause, read_revisions, produced_revisions, made_resources, facts, late, recorded_at) \
     SELECT $7::uuid, t.run_id, t.frame_id, $9::text, $10::integer, $11::text::jsonb, \
     $12::bigint, $13::text, $14::text, $15::text, $16::text::jsonb, $17::uuid[], $18::uuid[], \
     $19::uuid[], $20::text::jsonb, $21::boolean, ",
    clock!(),
    " FROM target t WHERE EXISTS (SELECT 1 FROM owner) RETURNING 1)",
    fenced_flags!()
);

/// Inserts resource `$7` of the fenced run, on its work item: `$8` the effect, `$9` the
/// resource, and its owner, `$10` the kind, `$11` a frame of the run and `$12` an interaction
/// job.
pub(super) const INSERT_RESOURCE: &str = concat!(
    run_fence!(),
    ", target AS (SELECT r.project_id, r.issue FROM mintswarm.pipeline_runs r \
     WHERE r.run_id = $5::uuid AND ",
    frame_of_run!("11"),
    "), written AS (INSERT INTO mintswarm.run_resources \
     (resource_id, project_id, issue, run_id, effect, resource, owner_kind, owner_frame, \
     owner_interaction, created_at) \
     SELECT $7::uuid, t.project_id, t.issue, $5::uuid, $8::text, $9::text::jsonb, $10::text, \
     $11::uuid, $12::bigint, ",
    clock!(),
    " FROM target t WHERE EXISTS (SELECT 1 FROM owner) RETURNING 1)",
    fenced_flags!()
);

/// Moves resource `$7` to the owner of kind `$8`: frame `$9` of the fenced run, interaction job
/// `$10`, or the work item. It moves when a frame of the run owns it, or the run's work item
/// does. It also moves from an interaction to a frame of the run, when the run created it.
///
/// - The interaction is not checked: the caller makes this move in the transaction that ends or
///   deletes the interaction.
/// - A work item's resource that another run created can be given to an interaction, but the run
///   that gave it cannot take it back.
pub(super) const MOVE_RESOURCE: &str = concat!(
    run_fence!(),
    ", target AS (SELECT s.resource_id FROM mintswarm.run_resources s \
     JOIN mintswarm.pipeline_runs r ON r.run_id = $5::uuid \
     WHERE s.resource_id = $7::uuid AND (",
    resource_of_run!(),
    " OR (s.owner_kind = 'interaction' AND s.run_id = $5::uuid AND $8::text = 'frame')) AND ",
    frame_of_run!("9"),
    "), written AS (UPDATE mintswarm.run_resources s SET owner_kind = $8::text, \
     owner_frame = $9::uuid, owner_interaction = $10::bigint \
     FROM target t WHERE s.resource_id = t.resource_id AND EXISTS (SELECT 1 FROM owner) \
     RETURNING 1)",
    fenced_flags!()
);

/// Moves resource `$3`, which the work item of project `$1` and issue `$2` owns, to the live
/// interaction job `$4` of the same work item, when no run owns the item's key in any group:
/// the item-scoped write, made for no run, of an escalation that entry plans. It returns whether
/// a run owns the key, whether the resource and the job were found, and whether it wrote.
pub(super) const MOVE_ITEM_RESOURCE: &str = "WITH owned AS (SELECT 1 FROM mintswarm.work_item_owner o \
     WHERE o.project_id = $1::text AND o.subject_kind = 'work_item' \
     AND o.subject_number = $2::bigint AND o.run_id IS NOT NULL), \
     target AS (SELECT s.resource_id FROM mintswarm.run_resources s \
     WHERE s.resource_id = $3::uuid AND s.owner_kind = 'work_item' \
     AND s.project_id = $1::text AND s.issue = $2::bigint \
     AND EXISTS (SELECT 1 FROM mintswarm.jobs j JOIN mintswarm.work_items w ON w.id = j.work_item_id \
     WHERE j.id = $4::bigint AND starts_with(j.kind, 'INTERACTION_KIND_') \
     AND w.project_id = $1::text AND w.issue = $2::bigint)), \
     written AS (UPDATE mintswarm.run_resources s SET owner_kind = 'interaction', \
     owner_frame = NULL, owner_interaction = $4::bigint \
     FROM target t WHERE s.resource_id = t.resource_id AND NOT EXISTS (SELECT 1 FROM owned) \
     RETURNING 1) \
     SELECT EXISTS (SELECT 1 FROM owned), EXISTS (SELECT 1 FROM target), \
     EXISTS (SELECT 1 FROM written)";

/// Deletes resource `$7`, when a frame of the fenced run owns it, or the run's work item does.
/// It deletes only through the target and the owner, so a row the run may not retire is never
/// deleted, not even until a rollback.
pub(super) const RETIRE_RESOURCE: &str = concat!(
    run_fence!(),
    ", target AS (SELECT s.resource_id FROM mintswarm.run_resources s \
     JOIN mintswarm.pipeline_runs r ON r.run_id = $5::uuid \
     WHERE s.resource_id = $7::uuid AND ",
    resource_of_run!(),
    "), written AS (DELETE FROM mintswarm.run_resources s USING target t \
     WHERE s.resource_id = t.resource_id AND EXISTS (SELECT 1 FROM owner) RETURNING 1)",
    fenced_flags!()
);

/// The newest pending event's id, of any key.
pub(super) const NEWEST_PENDING: &str =
    "SELECT event_id FROM mintswarm.pending_events ORDER BY event_id DESC LIMIT 1";

/// Records pending event `$5` for the ownership key `$1` to `$4`: `$6` the pipeline, `$7` the
/// trigger kind and `$8` the event.
pub(super) const INSERT_PENDING: &str = concat!(
    "INSERT INTO mintswarm.pending_events \
     (event_id, project_id, subject_kind, subject_number, group_name, pipeline, trigger_kind, \
     event, recorded_at) \
     VALUES ($5::uuid, $1::text, $2::text, $3::bigint, $4::text, $6::text, $7::text, \
     $8::text::jsonb, ",
    clock!(),
    ")"
);

/// Deletes the pending events `$5` of the ownership key `$1` to `$4`.
pub(super) const DROP_PENDING: &str = "DELETE FROM mintswarm.pending_events \
     WHERE project_id = $1::text AND subject_kind = $2::text \
     AND subject_number = $3::bigint AND group_name = $4::text AND event_id = ANY($5::uuid[])";

/// A run.
pub(super) const RUN: &str = "SELECT run_id, project_id, issue, pipeline, definitions_digest, \
     program_sha256, trigger_kind, trigger_subject::text, lineage, origin_run, home_runner, \
     outcome, admitted_at, ended_at, closing::text, ended_by \
     FROM mintswarm.pipeline_runs WHERE run_id = $1::uuid";

/// The active run of the work item of project `$1` and issue `$2`, with the key and epoch of the
/// owner row that names it: the columns of `RUN`, then the subject kind, number, group and epoch.
pub(super) const ACTIVE_RUN: &str = "SELECT r.run_id, r.project_id, r.issue, r.pipeline, \
     r.definitions_digest, r.program_sha256, r.trigger_kind, r.trigger_subject::text, r.lineage, \
     r.origin_run, r.home_runner, r.outcome, r.admitted_at, r.ended_at, r.closing::text, \
     r.ended_by, o.subject_kind, o.subject_number, o.group_name, o.lease_epoch \
     FROM mintswarm.pipeline_runs r \
     JOIN mintswarm.work_item_owner o ON o.run_id = r.run_id \
     WHERE r.project_id = $1::text AND r.issue = $2::bigint AND r.status = 'active' \
     ORDER BY r.run_id DESC LIMIT 1";

/// The work item's resources of project `$1` and issue `$2` that an interaction job among `$3`
/// owns, by id.
pub(super) const DANGLING_OWNERS: &str = "SELECT resource_id, run_id, effect, resource::text, \
     owner_kind, owner_frame, owner_interaction, created_at \
     FROM mintswarm.run_resources WHERE project_id = $1::text AND issue = $2::bigint \
     AND owner_kind = 'interaction' AND owner_interaction = ANY($3::bigint[]) \
     ORDER BY resource_id";

/// A run's frames, by id.
pub(super) const FRAMES: &str = "SELECT frame_id, run_id, parent_frame, call_path, position, \
     pass, pass_targets, status, held_resets::text, entered_by::text \
     FROM mintswarm.run_frames WHERE run_id = $1::uuid ORDER BY frame_id";

/// A frame's counters, by guarded call and then `from`, compared byte by byte.
pub(super) const COUNTERS: &str = "SELECT guarded_call, from_call, count \
     FROM mintswarm.frame_counters WHERE frame_id = $1::uuid \
     ORDER BY guarded_call COLLATE \"C\", from_call COLLATE \"C\"";

/// A run's revisions, by frame, call path, output, pass and place.
pub(super) const REVISIONS: &str = "SELECT frame_id, call_path, output, pass, kind, sha256, \
     validity, recorded_at, revision_id, data_kind, job_id, attempt, at_review_cap, \
     judged_kind, judged_revision, refers_to, summary::text, place::text \
     FROM mintswarm.run_revisions WHERE run_id = $1::uuid \
     ORDER BY frame_id, call_path COLLATE \"C\", output COLLATE \"C\", pass, place";

/// The columns of a result, as `results` and `latest_reader` read them.
macro_rules! result_columns {
    () => {
        "s.result_id, s.run_id, s.frame_id, s.call_path, s.pass, s.place::text, s.job_id, \
         s.attempt, s.status, s.outcome, s.cause::text, s.read_revisions, \
         s.produced_revisions, s.made_resources, s.facts::text, s.late, s.recorded_at"
    };
}

/// A run's results, in commit order by id.
pub(super) const RESULTS: &str = concat!(
    "SELECT ",
    result_columns!(),
    " FROM mintswarm.run_results s WHERE s.run_id = $1::uuid ORDER BY s.result_id"
);

/// The newest result of a run of the work item of project `$1` and issue `$2` that read a
/// revision of that work item with the sha256 `$3`.
pub(super) const LATEST_READER: &str = concat!(
    "SELECT ",
    result_columns!(),
    " FROM mintswarm.run_results s JOIN mintswarm.pipeline_runs r ON r.run_id = s.run_id \
     WHERE r.project_id = $1::text AND r.issue = $2::bigint \
     AND s.read_revisions && ARRAY(SELECT v.revision_id FROM mintswarm.run_revisions v \
     JOIN mintswarm.pipeline_runs w ON w.run_id = v.run_id \
     WHERE w.project_id = $1::text AND w.issue = $2::bigint AND v.sha256 = $3::text) \
     ORDER BY s.result_id DESC LIMIT 1"
);

/// A work item's resources, by id.
pub(super) const RESOURCES: &str = "SELECT resource_id, run_id, effect, resource::text, \
     owner_kind, owner_frame, owner_interaction, created_at \
     FROM mintswarm.run_resources WHERE project_id = $1::text AND issue = $2::bigint \
     ORDER BY resource_id";

/// The runs admitted under the limit key `$1` to `$4`.
pub(super) const ADMITTED: &str = "SELECT admitted FROM mintswarm.run_limits \
     WHERE project_id = $1::text AND subject_kind = $2::text \
     AND subject_number = $3::bigint AND group_name = $4::text";

/// The owner row of the ownership key `$1` to `$4`.
pub(super) const OWNER: &str = "SELECT run_id, lease_epoch, granted_at \
     FROM mintswarm.work_item_owner \
     WHERE project_id = $1::text AND subject_kind = $2::text \
     AND subject_number = $3::bigint AND group_name = $4::text";

/// The pending events of the ownership key `$1` to `$4`, oldest first.
pub(super) const PENDING: &str = "SELECT event_id, pipeline, trigger_kind, event::text, \
     recorded_at FROM mintswarm.pending_events \
     WHERE project_id = $1::text AND subject_kind = $2::text \
     AND subject_number = $3::bigint AND group_name = $4::text ORDER BY event_id";

/// Whether project `$1` exists.
pub(super) const LOG_PROJECT: &str =
    "SELECT EXISTS (SELECT 1 FROM mintswarm.projects WHERE project_id = $1::text)";

/// A page of the review log of project `$1` (design #1893, §4.4 and §6), newest first, with one
/// row more than the page holds when `$8` is the page size plus one. An entry is a revision
/// with a job whose data kind is `review_result` or `gate_report`, or `approval_record` made at
/// a review cap and referring to the review. The data kinds are written as literals, so that the
/// partial index `run_revisions_log` applies.
///
/// The filters: `$2` the issue or null, `$3` the data kinds kept, `$4` the judged kinds or none
/// for all, `$5` passing or failing rounds or null, `$6` recorded after this many whole
/// microseconds since the Unix epoch or null, and `$7` the cursor: only ids below it, or null.
///
/// Each row: the id, the issue, the run, the pipeline, the call path, the data kind, the kind
/// and revision judged, the job, the attempt, the time recorded, the summary, the document's
/// kind and sha256, the review referred to, the round, and the answering address revision's
/// kind and sha256. The round counts the revisions of the same run, call path and output up to
/// the entry's id, or, for a cap decision, up to its review's. The answering revision is the
/// newest `address_data` revision with a job that refers to a review entry.
pub(super) const REVIEW_LOG: &str = "SELECT v.revision_id, r.issue, v.run_id, r.pipeline, \
     v.call_path, v.data_kind, v.judged_kind, v.judged_revision, v.job_id, v.attempt, \
     v.recorded_at, v.summary::text, v.kind, v.sha256, v.refers_to, \
     (SELECT count(*) FROM mintswarm.run_revisions c \
     WHERE c.run_id = n.run_id AND c.call_path = n.call_path AND c.output = n.output \
     AND c.revision_id <= n.revision_id), \
     a.kind, a.sha256 \
     FROM mintswarm.run_revisions v \
     JOIN mintswarm.pipeline_runs r ON r.run_id = v.run_id \
     JOIN mintswarm.run_revisions n ON n.revision_id = \
     CASE WHEN v.data_kind = 'approval_record' THEN v.refers_to ELSE v.revision_id END \
     LEFT JOIN LATERAL (SELECT x.kind, x.sha256 FROM mintswarm.run_revisions x \
     WHERE x.refers_to = v.revision_id AND x.job_id IS NOT NULL \
     AND x.data_kind = 'address_data' \
     ORDER BY x.revision_id DESC LIMIT 1) a ON v.data_kind = 'review_result' \
     WHERE v.data_kind IN ('review_result', 'gate_report', 'approval_record') \
     AND v.job_id IS NOT NULL \
     AND (v.data_kind <> 'approval_record' OR (v.at_review_cap AND v.refers_to IS NOT NULL)) \
     AND r.project_id = $1::text \
     AND ($2::bigint IS NULL OR r.issue = $2::bigint) \
     AND v.data_kind = ANY($3::text[]) \
     AND (cardinality($4::text[]) = 0 OR v.judged_kind = ANY($4::text[])) \
     AND ($5::boolean IS NULL OR (v.data_kind <> 'approval_record' \
     AND (v.summary->>'verdict' IN ('pass', 'passed')) = $5::boolean)) \
     AND ($6::bigint IS NULL \
     OR v.recorded_at > timestamptz 'epoch' + $6::bigint * interval '1 microsecond') \
     AND ($7::uuid IS NULL OR v.revision_id < $7::uuid) \
     ORDER BY v.revision_id DESC LIMIT $8::bigint";

/// Every SQL text above, for the checks below.
#[cfg(test)]
const ALL: &[&str] = &[
    INSERT_RUN,
    GRANT,
    RAISE_LIMIT,
    RELEASE,
    UPDATE_RUN,
    CLAIM_HOME,
    SET_CLOSING,
    INSERT_FRAME,
    UPDATE_FRAME,
    SET_COUNTER,
    NEWEST_REVISION,
    REFERRED_REVISION,
    INSERT_REVISION,
    SET_VALIDITY,
    NEWEST_RESULT,
    INSERT_RESULT,
    INSERT_RESOURCE,
    MOVE_RESOURCE,
    MOVE_ITEM_RESOURCE,
    RETIRE_RESOURCE,
    NEWEST_PENDING,
    INSERT_PENDING,
    DROP_PENDING,
    RUN,
    FRAMES,
    COUNTERS,
    REVISIONS,
    RESULTS,
    LATEST_READER,
    RESOURCES,
    ADMITTED,
    OWNER,
    PENDING,
    LOG_PROJECT,
    REVIEW_LOG,
];

#[cfg(test)]
mod tests {
    use super::{
        ALL, CLAIM_HOME, DROP_PENDING, GRANT, INSERT_FRAME, INSERT_PENDING, INSERT_RESOURCE,
        INSERT_RESULT, INSERT_REVISION, INSERT_RUN, MOVE_ITEM_RESOURCE, MOVE_RESOURCE, RAISE_LIMIT,
        RELEASE, RETIRE_RESOURCE, SET_CLOSING, SET_COUNTER, SET_VALIDITY, UPDATE_FRAME, UPDATE_RUN,
    };

    /// The statements that stamp a row.
    const STAMPING: &[&str] = &[
        INSERT_RUN,
        GRANT,
        UPDATE_RUN,
        INSERT_REVISION,
        INSERT_RESULT,
        INSERT_RESOURCE,
        INSERT_PENDING,
    ];

    /// The columns a write stamps.
    const STAMPS: &[&str] = &[
        "admitted_at",
        "ended_at",
        "granted_at",
        "recorded_at",
        "created_at",
    ];

    /// The writes a run makes, each fenced.
    const FENCED: &[&str] = &[
        RELEASE,
        UPDATE_RUN,
        SET_CLOSING,
        INSERT_FRAME,
        UPDATE_FRAME,
        SET_COUNTER,
        INSERT_REVISION,
        SET_VALIDITY,
        INSERT_RESULT,
        INSERT_RESOURCE,
        MOVE_RESOURCE,
        RETIRE_RESOURCE,
    ];

    /// The writes made for no run yet, or for the subject rather than a run, and the claim's
    /// home write, which a runner's claim makes under the queue's lock with no run fence.
    const UNFENCED: &[&str] = &[
        INSERT_RUN,
        GRANT,
        RAISE_LIMIT,
        INSERT_PENDING,
        DROP_PENDING,
        CLAIM_HOME,
        // The item-scoped write, refused while a run owns the item's key.
        MOVE_ITEM_RESOURCE,
    ];

    /// Whether `text` writes a row.
    fn writes(text: &str) -> bool {
        ["INSERT ", "UPDATE ", "DELETE "]
            .iter()
            .any(|word| text.contains(word))
    }

    #[test]
    fn every_stamp_is_the_kept_clock() {
        for text in STAMPING {
            assert!(text.contains(clock!()), "{text}");
        }
        for text in ALL {
            assert!(!text.contains("::timestamptz"), "{text} binds a time");
            if text.contains(clock!()) {
                assert!(STAMPING.contains(text), "{text} reads the clock unlisted");
            }
            if writes(text) && STAMPS.iter().any(|stamp| text.contains(stamp)) {
                assert!(STAMPING.contains(text), "{text} writes a stamp unstamped");
            }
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
    fn every_write_a_run_makes_is_fenced() {
        for text in FENCED {
            assert!(text.starts_with(run_fence!()), "{text}");
            assert!(text.ends_with(fenced_flags!()), "{text}");
            assert!(text.contains("written AS ("), "{text}");
            assert!(text.contains("target AS ("), "{text}");
        }
        for text in ALL {
            if writes(text) {
                assert!(
                    FENCED.contains(text) || UNFENCED.contains(text),
                    "{text} writes unlisted"
                );
            }
        }
    }

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in [
                "pipeline_runs",
                "run_frames",
                "frame_counters",
                "run_revisions",
                "run_results",
                "run_resources",
                "run_limits",
                "work_item_owner",
                "pending_events",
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
