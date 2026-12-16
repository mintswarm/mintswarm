DROP INDEX run_revisions_refers_to;
DROP INDEX run_revisions_log;

ALTER TABLE run_revisions
    DROP CONSTRAINT run_revisions_summary_object,
    DROP CONSTRAINT run_revisions_summary,
    DROP CONSTRAINT run_revisions_judged,
    DROP CONSTRAINT run_revisions_refers_to_fkey,
    DROP CONSTRAINT run_revisions_key,
    DROP CONSTRAINT run_revisions_pkey;

ALTER TABLE run_revisions
    DROP COLUMN summary,
    DROP COLUMN refers_to,
    DROP COLUMN judged_revision,
    DROP COLUMN judged_kind,
    DROP COLUMN at_review_cap,
    DROP COLUMN attempt,
    DROP COLUMN job_id,
    DROP COLUMN data_kind,
    DROP COLUMN revision_id,
    ADD CONSTRAINT run_revisions_pkey PRIMARY KEY (run_id, frame_id, call_path, output, pass);
