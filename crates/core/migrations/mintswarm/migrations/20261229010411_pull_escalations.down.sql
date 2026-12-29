-- The escalations with no work item end as withdrawn, their records kept, and their jobs go.
INSERT INTO interaction_outcomes (interaction_id, ending, answer, reason, at)
SELECT i.interaction_id, 'withdrawn', 'null'::jsonb,
       'the pull request escalation kind was reverted', now()
FROM interactions i
JOIN jobs j ON j.id = i.job_id
WHERE j.kind = 'INTERACTION_KIND_ESCALATION' AND j.work_item_id IS NULL
  AND NOT EXISTS (SELECT 1 FROM interaction_outcomes o
                  WHERE o.interaction_id = i.interaction_id);

DELETE FROM jobs WHERE kind = 'INTERACTION_KIND_ESCALATION' AND work_item_id IS NULL;

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL',
                       'JOB_KIND_PRIORITY_READ', 'JOB_KIND_EFFECT',
                       'INTERACTION_KIND_REVIEW_REQUEST', 'INTERACTION_KIND_NOTICE'));
