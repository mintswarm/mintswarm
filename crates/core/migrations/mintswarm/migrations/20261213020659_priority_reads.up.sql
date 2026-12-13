-- Priority reads (#323, design §5 and §6.4 of #298): the per-project service job of kind
-- JOB_KIND_PRIORITY_READ, which carries a project and no work item, so jobs_service_kind admits it
-- beside the ten service kinds of 20261212105750_reconcile_pull_kind. priority_from now names the
-- issue a work-item job's effective level came from: the parent its own level was inherited
-- from, or the job it blocks whose level raised it above its own, so it is set only with an own
-- level, and either with source parent or with an effective level above the own level's rank.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL',
                       'JOB_KIND_PRIORITY_READ'));

ALTER TABLE jobs DROP CONSTRAINT jobs_priority_from,
    ADD CONSTRAINT jobs_priority_from
    CHECK (priority_from IS NULL
           OR (priority_own IS NOT NULL
               AND (priority_source IS NOT DISTINCT FROM 'parent'
                    OR priority > CASE priority_own WHEN 'low' THEN 0 WHEN 'medium' THEN 1
                                  WHEN 'high' THEN 2 WHEN 'urgent' THEN 3 END)));
