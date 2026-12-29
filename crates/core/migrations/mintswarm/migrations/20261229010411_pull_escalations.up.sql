-- Escalations on a pull request (#2482): an interaction job of kind INTERACTION_KIND_ESCALATION
-- may carry its pull request's project and number and no work item, as a review request does, so
-- jobs_service_kind admits it beside the fourteen kinds of 20261226153037_notice_kind, only with a
-- number. Every other kind stays as it was.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL',
                       'JOB_KIND_PRIORITY_READ', 'JOB_KIND_EFFECT',
                       'INTERACTION_KIND_REVIEW_REQUEST', 'INTERACTION_KIND_NOTICE')
           OR (kind = 'INTERACTION_KIND_ESCALATION' AND issue IS NOT NULL));
