DROP TABLE records;
DROP INDEX job_log_runner_job;
ALTER TABLE job_log DROP COLUMN runner_job;
ALTER TABLE runners DROP COLUMN revoked_at;
