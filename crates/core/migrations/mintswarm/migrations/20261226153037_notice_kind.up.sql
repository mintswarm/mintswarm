-- Notices (#1964): an interaction job of kind INTERACTION_KIND_NOTICE carries its project and no
-- work item, so jobs_service_kind admits it beside the thirteen kinds of
-- 20261224211437_review_request_service_kind. Every other kind stays as it was.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind,
    ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS', 'JOB_KIND_RECONCILE_PULL',
                       'JOB_KIND_PRIORITY_READ', 'JOB_KIND_EFFECT',
                       'INTERACTION_KIND_REVIEW_REQUEST', 'INTERACTION_KIND_NOTICE'));

-- A notice's record keeps the key its source raised it under and its recipients, people by login
-- and teams by slug, beside its subject. It names an issue, a pull request or neither; every other
-- kind keeps exactly one of the two. A project raises a key once, so the record of an ended notice
-- still holds its key.
ALTER TABLE interactions
    ADD COLUMN notice_key text,
    ADD COLUMN recipient_logins text[] NOT NULL DEFAULT '{}',
    ADD COLUMN recipient_teams text[] NOT NULL DEFAULT '{}';

-- The records of notices that a revert of this migration kept, ended and without their keys, get
-- a key of their own, so that every notice has one and no source raises it again.
UPDATE interactions SET notice_key = 'reverted:' || interaction_id::text
WHERE kind = 'INTERACTION_KIND_NOTICE' AND notice_key IS NULL;

ALTER TABLE interactions
    DROP CONSTRAINT interactions_issue_or_pull,
    ADD CONSTRAINT interactions_issue_or_pull
    CHECK (((issue IS NULL) = (pull IS NOT NULL))
           OR (kind = 'INTERACTION_KIND_NOTICE' AND issue IS NULL AND pull IS NULL)),
    ADD CONSTRAINT interactions_notice_key
    CHECK ((notice_key IS NOT NULL) = (kind = 'INTERACTION_KIND_NOTICE')),
    ADD CONSTRAINT interactions_notice_recipients
    CHECK (kind = 'INTERACTION_KIND_NOTICE'
           OR (cardinality(recipient_logins) = 0 AND cardinality(recipient_teams) = 0));

CREATE UNIQUE INDEX interactions_notice_key_unique ON interactions (project_id, notice_key)
    WHERE notice_key IS NOT NULL;
