-- Plane-wide service jobs (#802): a job with neither a work item nor a project, such as the
-- prune_attempts job that deletes the attempt log's old rows. Its attempt rows have no project.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'prune_attempts'));

-- Not both a work item and a project; a number only with a project; and neither a work item
-- nor a project only for a plane-wide job.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL) = (kind = 'prune_attempts')));

ALTER TABLE job_attempts ALTER COLUMN project_id DROP NOT NULL;
