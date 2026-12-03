DELETE FROM job_attempts
    WHERE job_id IN (SELECT id FROM jobs
                     WHERE work_item_id IS NULL AND kind IN ('evaluate', 'sweep_commit'));
DELETE FROM jobs WHERE work_item_id IS NULL AND kind IN ('evaluate', 'sweep_commit');

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'prune_attempts', 'github_status_poll',
                       'prune_job_log'));
