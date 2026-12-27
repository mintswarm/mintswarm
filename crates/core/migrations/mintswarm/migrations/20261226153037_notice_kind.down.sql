-- The open notices end as withdrawn, and their jobs go. The records of the notices that name
-- neither an issue nor a pull request go too, with their outcomes, since the restored
-- interactions_issue_or_pull cannot hold them; the other notices' records stay.
INSERT INTO interaction_outcomes (interaction_id, ending, answer, reason, at)
SELECT i.interaction_id, 'withdrawn', 'null'::jsonb, 'the notice kind was reverted', now()
FROM interactions i
WHERE i.kind = 'INTERACTION_KIND_NOTICE'
  AND NOT EXISTS (SELECT 1 FROM interaction_outcomes o
                  WHERE o.interaction_id = i.interaction_id);

DELETE FROM jobs WHERE kind = 'INTERACTION_KIND_NOTICE';

DELETE FROM interactions
WHERE kind = 'INTERACTION_KIND_NOTICE' AND issue IS NULL AND pull IS NULL;

DROP INDEX interactions_notice_key_unique;

ALTER TABLE interactions
    DROP CONSTRAINT interactions_notice_recipients,
    DROP CONSTRAINT interactions_notice_key,
    DROP CONSTRAINT interactions_issue_or_pull,
    DROP COLUMN recipient_teams,
    DROP COLUMN recipient_logins,
    DROP COLUMN notice_key,
    ADD CONSTRAINT interactions_issue_or_pull CHECK ((issue IS NULL) = (pull IS NOT NULL));

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL',
                       'JOB_KIND_PRIORITY_READ', 'JOB_KIND_EFFECT',
                       'INTERACTION_KIND_REVIEW_REQUEST'));
