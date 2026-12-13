-- The attempt log by project, issue and end (#1649): the Control API's ListStageRuns reads one
-- project's attempts, of one item when asked, newest first, and leaves out those that ended
-- before a bound.
CREATE INDEX job_attempts_item ON job_attempts (project_id, issue, ended_at);
