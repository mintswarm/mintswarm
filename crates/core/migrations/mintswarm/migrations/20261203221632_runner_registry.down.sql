DELETE FROM jobs WHERE kind = 'prune_runners';

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'evaluate', 'sweep_commit',
                       'prune_attempts', 'github_status_poll', 'prune_job_log'));

ALTER TABLE jobs DROP CONSTRAINT jobs_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL)
                = (kind IN ('prune_attempts', 'github_status_poll', 'prune_job_log'))));

DROP INDEX job_log_runner;
ALTER TABLE job_log DROP CONSTRAINT job_log_subject;
DELETE FROM job_log WHERE job_id IS NULL;
UPDATE job_log SET runner_id = NULL WHERE outbox_epoch IS NULL;
ALTER TABLE job_log DROP CONSTRAINT job_log_position;
ALTER TABLE job_log ADD CONSTRAINT job_log_position
    CHECK ((runner_id IS NULL) = (outbox_epoch IS NULL)
           AND (runner_id IS NULL) = (runner_seq IS NULL));
ALTER TABLE job_log ALTER COLUMN job_id SET NOT NULL;

DROP TABLE runner_capabilities;
DROP TABLE registration_tokens;

ALTER TABLE runners DROP CONSTRAINT runners_registered;
ALTER TABLE runners DROP COLUMN tags;
ALTER TABLE runners DROP COLUMN protocol_minor;
ALTER TABLE runners DROP COLUMN host;
ALTER TABLE runners DROP COLUMN registered_at;
ALTER TABLE runners DROP COLUMN public_key;
