-- Restores the snake_case names of jobs.executor, jobs.status, job_blocks.reason and
-- work_items.kind, with the CHECKs, the status default and the partial indexes as the plane
-- migration created them.
ALTER TABLE jobs
    DROP CONSTRAINT jobs_executor_check,
    DROP CONSTRAINT jobs_status_check,
    DROP CONSTRAINT jobs_lease;
DROP INDEX jobs_open;
DROP INDEX jobs_leased;

UPDATE jobs
    SET executor = lower(substr(executor, length('EXECUTOR_') + 1)),
        status = lower(substr(status, length('JOB_STATUS_') + 1));
UPDATE job_blocks SET reason = lower(substr(reason, length('BLOCK_REASON_') + 1));
UPDATE work_items SET kind = lower(substr(kind, length('WORK_ITEM_KIND_') + 1));

ALTER TABLE jobs ALTER COLUMN status SET DEFAULT 'open';

ALTER TABLE jobs
    ADD CONSTRAINT jobs_executor_check
        CHECK (executor IN ('plane', 'runner', 'interactive', 'external')),
    ADD CONSTRAINT jobs_status_check
        CHECK (status IN ('open', 'leased', 'failed', 'cancelled')),
    ADD CONSTRAINT jobs_lease
        CHECK (num_nonnulls(lease_holder, lease_attempt, lease_granted_at, lease_expires_at)
               = CASE WHEN status = 'leased' THEN 4 ELSE 0 END);

CREATE INDEX jobs_open ON jobs (executor, status, priority DESC, open_since)
    WHERE status IN ('open', 'failed');
CREATE INDEX jobs_leased ON jobs (lease_expires_at) WHERE status = 'leased';
