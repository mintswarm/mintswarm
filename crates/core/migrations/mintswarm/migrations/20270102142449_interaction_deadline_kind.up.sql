-- Deadline jobs (#1971, design #926 §11.3): a job of kind JOB_KIND_INTERACTION_DEADLINE may carry
-- a project, with or without a number, and no work item, so jobs_service_kind admits it beside the
-- kinds of 20261229010411_pull_escalations. Every other kind stays as it was.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL',
                       'JOB_KIND_PRIORITY_READ', 'JOB_KIND_EFFECT',
                       'JOB_KIND_INTERACTION_DEADLINE',
                       'INTERACTION_KIND_REVIEW_REQUEST', 'INTERACTION_KIND_NOTICE')
           OR (kind = 'INTERACTION_KIND_ESCALATION' AND issue IS NOT NULL));
