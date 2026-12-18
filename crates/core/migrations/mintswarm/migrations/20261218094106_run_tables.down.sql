-- Restoring `run_revisions_key` without `place` fails while two revisions differ only by their
-- place, which is acceptable while the engine writes nothing.
DROP INDEX run_results_read;
DROP INDEX run_results_run;
DROP TABLE run_results;

ALTER TABLE pipeline_runs DROP CONSTRAINT pipeline_runs_ended_by;
ALTER TABLE pipeline_runs DROP COLUMN ended_by;
ALTER TABLE pipeline_runs DROP COLUMN closing;

ALTER TABLE run_frames DROP CONSTRAINT run_frames_entered_by;
ALTER TABLE run_frames DROP COLUMN entered_by;

DROP INDEX run_revisions_sha256;
ALTER TABLE run_revisions DROP CONSTRAINT run_revisions_key;
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_key
    UNIQUE (run_id, frame_id, call_path, output, pass);
ALTER TABLE run_revisions DROP COLUMN place;
