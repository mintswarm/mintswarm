-- The job DAG's stored vocabulary takes the generated job/v1 value names (#1262): each
-- jobs.executor, jobs.status, job_blocks.reason and work_items.kind becomes its type's prefix
-- followed by the upper-cased old name. The jobs CHECKs on executor, status and the lease keep
-- their names. job_attempts.executor and jobs.last_executor hold lease holders, not executors,
-- and stay as they are.
ALTER TABLE jobs
    DROP CONSTRAINT jobs_executor_check,
    DROP CONSTRAINT jobs_status_check,
    DROP CONSTRAINT jobs_lease;
DROP INDEX jobs_open;
DROP INDEX jobs_leased;

UPDATE jobs
    SET executor = 'EXECUTOR_' || upper(executor),
        status = 'JOB_STATUS_' || upper(status);
UPDATE job_blocks SET reason = 'BLOCK_REASON_' || upper(reason);
UPDATE work_items SET kind = 'WORK_ITEM_KIND_' || upper(kind);

ALTER TABLE jobs ALTER COLUMN status SET DEFAULT 'JOB_STATUS_OPEN';

ALTER TABLE jobs
    ADD CONSTRAINT jobs_executor_check
        CHECK (executor IN ('EXECUTOR_PLANE', 'EXECUTOR_RUNNER', 'EXECUTOR_INTERACTIVE',
                            'EXECUTOR_EXTERNAL')),
    ADD CONSTRAINT jobs_status_check
        CHECK (status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_LEASED', 'JOB_STATUS_FAILED',
                          'JOB_STATUS_CANCELLED')),
    ADD CONSTRAINT jobs_lease
        CHECK (num_nonnulls(lease_holder, lease_attempt, lease_granted_at, lease_expires_at)
               = CASE WHEN status = 'JOB_STATUS_LEASED' THEN 4 ELSE 0 END);

CREATE INDEX jobs_open ON jobs (executor, status, priority DESC, open_since)
    WHERE status IN ('JOB_STATUS_OPEN', 'JOB_STATUS_FAILED');
CREATE INDEX jobs_leased ON jobs (lease_expires_at) WHERE status = 'JOB_STATUS_LEASED';
