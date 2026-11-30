DELETE FROM job_attempts WHERE project_id IS NULL;
ALTER TABLE job_attempts ALTER COLUMN project_id SET NOT NULL;

DELETE FROM jobs WHERE kind = 'prune_attempts';
ALTER TABLE jobs DROP CONSTRAINT jobs_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_scope
    CHECK ((work_item_id IS NULL) = (project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL));

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL OR kind IN ('reconcile', 'replan', 'sweep'));
