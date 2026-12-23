-- The pipeline run a job is bound to (#1946): a job that must run on the run's home runner,
-- where its worktree and unpushed commits are. NULL means the job is bound to no run. The home
-- itself stays in pipeline_runs.home_runner, and the queue reads it through a join, so only an
-- active run's home binds. The column has no foreign key: runs outlive their jobs and their work
-- items, and the operator's undo_pipeline_runs.sql drops pipeline_runs while jobs keep their
-- rows; a bound_run that names no run reads as a run with no home.
ALTER TABLE jobs ADD COLUMN bound_run uuid;
