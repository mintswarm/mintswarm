-- The facts the review log reads from a revision (design #1893 §4.1), beside its content.
--
-- `revision_id` is the revision's identity, a UUIDv7 that increases in commit order.
-- `data_kind` is the built-in data kind of its document, null when it has none. `job_id` and
-- `attempt` name what produced it: a human call has no attempt, and a copy made by a sequence's
-- declared output has neither. `at_review_cap` tells a call made because a review's loop ran
-- out. `judged_kind` and `judged_revision` say what the round judged. `refers_to` is the review
-- the revision responds to, or the original of a copy, and never a copy. `summary` holds the
-- values the log shows of the document, for the three data kinds it lists.
--
-- Each change is a statement of its own, so a refusal by the narrowing rule names it briefly.

ALTER TABLE run_revisions ADD COLUMN revision_id uuid NOT NULL;
ALTER TABLE run_revisions ADD COLUMN data_kind text;
ALTER TABLE run_revisions ADD COLUMN job_id bigint;
ALTER TABLE run_revisions ADD COLUMN attempt text;
ALTER TABLE run_revisions ADD COLUMN at_review_cap boolean NOT NULL DEFAULT false;
ALTER TABLE run_revisions ADD COLUMN judged_kind text;
ALTER TABLE run_revisions ADD COLUMN judged_revision text;
ALTER TABLE run_revisions ADD COLUMN refers_to uuid;
ALTER TABLE run_revisions ADD COLUMN summary jsonb;

ALTER TABLE run_revisions DROP CONSTRAINT run_revisions_pkey;
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_pkey PRIMARY KEY (revision_id);
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_key
    UNIQUE (run_id, frame_id, call_path, output, pass);
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_refers_to_fkey
    FOREIGN KEY (refers_to) REFERENCES run_revisions (revision_id) ON DELETE SET NULL;

-- A CHECK that gives null passes, so none of these can.
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_judged
    CHECK ((judged_kind IS NULL) = (judged_revision IS NULL));
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_summary
    CHECK ((coalesce(data_kind, '') IN ('review_result', 'gate_report', 'approval_record'))
           = (summary IS NOT NULL));
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_summary_object
    CHECK (summary IS NULL OR jsonb_typeof(summary) = 'object');

CREATE INDEX run_revisions_log ON run_revisions (revision_id)
    WHERE data_kind IN ('review_result', 'gate_report', 'approval_record');
CREATE INDEX run_revisions_refers_to ON run_revisions (refers_to) WHERE refers_to IS NOT NULL;
