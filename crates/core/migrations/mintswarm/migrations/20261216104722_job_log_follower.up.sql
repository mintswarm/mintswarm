-- The job-log follower's checkpoint (#1889): the item_seq of the last job_log row whose
-- plane.job_changed event is settled, moved in the transaction that appends the events. It
-- starts at the log's head, so only rows stored from now on give events; null when the log has
-- never held a row.
CREATE TABLE job_log_follower (
    singleton boolean PRIMARY KEY DEFAULT true,
    item_seq  uuid,
    CONSTRAINT job_log_follower_singleton CHECK (singleton)
);
INSERT INTO job_log_follower (singleton, item_seq) SELECT true, item_seq FROM job_log_head;

-- The attempt log by job, newest attempt last: the follower reads the kind and the item of a
-- job that is already gone from its newest attempt.
CREATE INDEX job_attempts_job ON job_attempts (job_id, id);
