//! Every SQL text [`PgReplies`](super::PgReplies) sends of its own, and nowhere else. The locked
//! transaction's control, and the writes that end a set, are the job queue's, in `crate::queue`.
//!
//! - A write stamps its time with the clock the locked transaction kept, read back as
//!   `clock!()`, never with a bound time.
//! - Every statement names its tables in full, since pool connections do not set `search_path`.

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

/// The question-set asks of issue `$2` of project `$1`, by id: each one's rank among them from 1,
/// as the opening's acknowledgement counts it, its stored request, its `answer` interaction's id,
/// NULL when it opened none, and the run its asking job is bound to, NULL when the job is gone or
/// bound to none.
pub(super) const ITEM_SETS: &str = "SELECT row_number() OVER (ORDER BY a.ask_id), \
     a.request::text, \
     (SELECT i.interaction_id FROM mintswarm.interactions i \
      WHERE i.ask_id = a.ask_id AND i.kind = 'INTERACTION_KIND_ANSWER'), \
     (SELECT j.bound_run FROM mintswarm.jobs j WHERE j.id = a.job_id) \
     FROM mintswarm.asks a \
     WHERE a.project_id = $1::text AND a.issue = $2::bigint AND a.kind = 'question_set' \
     ORDER BY a.ask_id";

/// Whether issue `$2` of project `$1` has a work item.
pub(super) const HAS_ITEM: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.work_items w \
     WHERE w.project_id = $1::text AND w.issue = $2::bigint)";

/// The live runs of issue `$2` of project `$1`, first admitted first: each one's id, pipeline and
/// admission time.
pub(super) const LIVE_RUNS: &str = "SELECT r.run_id, r.pipeline, r.admitted_at \
     FROM mintswarm.pipeline_runs r \
     WHERE r.project_id = $1::text AND r.issue = $2::bigint AND r.status = 'active' \
     ORDER BY r.admitted_at, r.run_id";

/// Whether run `$1` is live, and its compiled program's sha256; no row when there is no such run.
pub(super) const RUN: &str = "SELECT r.status = 'active', r.program_sha256 \
     FROM mintswarm.pipeline_runs r WHERE r.run_id = $1::uuid";

/// The live run that holds the default owner row of the work item of issue `$2` of project `$1`;
/// no row when no live run holds it.
pub(super) const ITEM_HOLDER: &str = "SELECT o.run_id FROM mintswarm.work_item_owner o \
     JOIN mintswarm.pipeline_runs r ON r.run_id = o.run_id \
     WHERE o.project_id = $1::text AND o.subject_kind = 'work_item' \
     AND o.subject_number = $2::bigint AND o.group_name = '' AND r.status = 'active'";

/// The active frames of run `$1`: each one's call path and position, in order of id.
pub(super) const ACTIVE_FRAMES: &str = "SELECT f.call_path, f.position \
     FROM mintswarm.run_frames f WHERE f.run_id = $1::uuid AND f.status = 'active' \
     ORDER BY f.frame_id";

/// The draft of identity `$3` for issue `$2` of project `$1`: its reply and the revision it
/// holds; no row when there is none.
pub(super) const DRAFT: &str = "SELECT d.reply::text, d.revision FROM mintswarm.item_drafts d \
     WHERE d.project_id = $1::text AND d.issue = $2::bigint AND d.identity = $3::text";

/// Saves `$4` as the draft of identity `$3` for issue `$2` of project `$1` at the kept clock,
/// holding the revision `$5`, in place of any earlier one; gives the time it was saved.
pub(super) const SAVE_DRAFT: &str = concat!(
    "INSERT INTO mintswarm.item_drafts (project_id, issue, identity, reply, updated_at, revision) \
     VALUES ($1::text, $2::bigint, $3::text, $4::text::jsonb, ",
    clock!(),
    ", $5::uuid) ON CONFLICT (project_id, issue, identity) \
     DO UPDATE SET reply = EXCLUDED.reply, updated_at = EXCLUDED.updated_at, \
     revision = EXCLUDED.revision \
     RETURNING updated_at"
);

/// The highest draft revision the plane has issued; NULL before the first.
pub(super) const DRAFT_REVISION: &str = "SELECT r.latest FROM mintswarm.item_draft_revision r";

/// Raises the highest issued draft revision to `$1`, never lowering it: no row when `$1` is not
/// above it.
pub(super) const RAISE_DRAFT_REVISION: &str = "UPDATE mintswarm.item_draft_revision \
     SET latest = $1::uuid WHERE latest IS NULL OR latest < $1::uuid RETURNING latest";

/// Deletes the draft of identity `$3` for issue `$2` of project `$1`.
pub(super) const DELETE_DRAFT: &str = "DELETE FROM mintswarm.item_drafts \
     WHERE project_id = $1::text AND issue = $2::bigint AND identity = $3::text";

/// The drafts of identity `$2` in project `$1` for issues after `$3`, by issue, at most `$4` of
/// them, every one when `$4` is NULL: each one's issue, reply, the time it was last saved and the
/// revision it holds.
pub(super) const DRAFTS_OF: &str = "SELECT d.issue, d.reply::text, d.updated_at, d.revision \
     FROM mintswarm.item_drafts d WHERE d.project_id = $1::text AND d.identity = $2::text \
     AND d.issue > $3::bigint ORDER BY d.issue LIMIT $4::bigint";

/// The newest message's id; no row when there is none.
pub(super) const NEWEST_MESSAGE: &str =
    "SELECT m.message_id FROM mintswarm.steer_messages m ORDER BY m.message_id DESC LIMIT 1";

/// Stores message `$1` of project `$2` at the kept clock: on issue `$3`, or on pull `$5` of
/// repository `$4`, for run `$6` or none, from identity `$7` and login `$8` with client `$9`,
/// with the body `$10`.
pub(super) const INSERT_MESSAGE: &str = concat!(
    "INSERT INTO mintswarm.steer_messages \
     (message_id, project_id, issue, repository, pull, run_id, identity, login, client, body, \
      created_at) \
     VALUES ($1::uuid, $2::text, $3::bigint, $4::text, $5::bigint, $6::uuid, $7::text, $8::text, \
     $9::text, $10::text, ",
    clock!(),
    ")"
);

/// Every text above, for the tests below and the test that each prepares.
#[cfg(test)]
pub(super) const ALL: &[&str] = &[
    ITEM_SETS,
    HAS_ITEM,
    LIVE_RUNS,
    RUN,
    ITEM_HOLDER,
    ACTIVE_FRAMES,
    DRAFT,
    SAVE_DRAFT,
    DRAFT_REVISION,
    RAISE_DRAFT_REVISION,
    DELETE_DRAFT,
    DRAFTS_OF,
    NEWEST_MESSAGE,
    INSERT_MESSAGE,
];

#[cfg(test)]
mod tests {
    use super::{ALL, INSERT_MESSAGE, SAVE_DRAFT};

    #[test]
    fn every_stamp_is_the_kept_clock() {
        assert!(
            SAVE_DRAFT.contains(concat!("$4::text::jsonb, ", clock!(), ", $5::uuid)")),
            "{SAVE_DRAFT}"
        );
        assert!(
            SAVE_DRAFT.contains("updated_at = EXCLUDED.updated_at"),
            "{SAVE_DRAFT}"
        );
        assert!(
            INSERT_MESSAGE.contains(concat!("$10::text, ", clock!(), ")")),
            "{INSERT_MESSAGE}"
        );
        let stamping = [SAVE_DRAFT, INSERT_MESSAGE];
        for text in ALL {
            assert!(!text.contains("::timestamptz"), "{text} binds a time");
            assert_eq!(text.contains(clock!()), stamping.contains(text), "{text}");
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
                "asks ",
                "interactions ",
                "jobs ",
                "work_items ",
                "pipeline_runs ",
                "work_item_owner ",
                "run_frames ",
                "item_drafts ",
                "item_draft_revision ",
                "steer_messages ",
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
