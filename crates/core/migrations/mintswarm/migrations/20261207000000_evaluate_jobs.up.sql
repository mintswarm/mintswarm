-- Stateless evaluations (#1160): evaluate and sweep_commit become service jobs, with a project
-- and no work item, beside reconcile, replan and sweep.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'evaluate', 'sweep_commit',
                       'prune_attempts', 'github_status_poll', 'prune_job_log'));
