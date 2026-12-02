DROP TABLE github_outages;
DROP TABLE github_status_components;

DELETE FROM job_attempts WHERE kind = 'github_status_poll';
DELETE FROM jobs WHERE kind = 'github_status_poll';
ALTER TABLE jobs DROP CONSTRAINT jobs_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL) = (kind = 'prune_attempts')));

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'prune_attempts'));
