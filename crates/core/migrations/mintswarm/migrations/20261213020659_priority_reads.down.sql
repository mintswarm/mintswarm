DELETE FROM jobs WHERE kind = 'JOB_KIND_PRIORITY_READ';

UPDATE jobs SET priority_from = NULL
    WHERE priority_from IS NOT NULL
      AND (priority_source IS DISTINCT FROM 'parent'
           OR priority > CASE priority_own WHEN 'low' THEN 0 WHEN 'medium' THEN 1
                         WHEN 'high' THEN 2 WHEN 'urgent' THEN 3 END);

ALTER TABLE jobs DROP CONSTRAINT jobs_priority_from,
    ADD CONSTRAINT jobs_priority_from
    CHECK (priority_from IS NULL OR priority_source IS NOT DISTINCT FROM 'parent');

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL'));
