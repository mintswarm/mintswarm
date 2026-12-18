-- Undoes the migration 20261215093645_pipeline_runs, with the migrations
-- 20261216152253_run_revision_facts and 20261218094106_run_tables over its tables when those are
-- applied too. It drops the pipeline engine's nine tables, `run_results` only when it is there,
-- and removes the migrations' ledger rows, so that the plane applies the three migrations again
-- when it starts. Nothing else in the database changes.
--
-- An operator runs it with the plane stopped, before starting a version whose
-- 20261216152253_run_revision_facts or 20261218094106_run_tables the narrowing rule refuses
-- because the tables are there already; docs/architecture/job-queue.md gives the commands.
--
-- It is one transaction. It stops and changes nothing when there is nothing to undo, or when one
-- of the nine tables holds a row. A later migration over these tables adds its version to the
-- DELETE. A table it creates is locked and checked in a block guarded by to_regclass, and
-- dropped with IF EXISTS before the others, as run_results is, since a database from before that
-- migration does not have it.
BEGIN;
SET LOCAL search_path TO mintswarm;
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM mintswarm_migrations.ledger
                   WHERE schema = 'mintswarm' AND version = '20261215093645')
    THEN
        RAISE EXCEPTION 'nothing to undo: pipeline_runs is not applied here, so the new version can be started';
    END IF;
END
$$;
LOCK TABLE pipeline_runs, run_frames, frame_counters, run_revisions, run_resources,
    run_limits, work_item_owner, pending_events IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF EXISTS (SELECT FROM pipeline_runs) OR EXISTS (SELECT FROM run_frames)
        OR EXISTS (SELECT FROM frame_counters) OR EXISTS (SELECT FROM run_revisions)
        OR EXISTS (SELECT FROM run_resources) OR EXISTS (SELECT FROM run_limits)
        OR EXISTS (SELECT FROM work_item_owner) OR EXISTS (SELECT FROM pending_events)
    THEN
        RAISE EXCEPTION 'a table of the pipeline engine holds a row; nothing was changed';
    END IF;
END
$$;
DO $$
DECLARE
    held boolean;
BEGIN
    IF to_regclass('mintswarm.run_results') IS NOT NULL THEN
        EXECUTE 'LOCK TABLE mintswarm.run_results IN ACCESS EXCLUSIVE MODE';
        EXECUTE 'SELECT EXISTS (SELECT FROM mintswarm.run_results)' INTO held;
        IF held THEN
            RAISE EXCEPTION 'a table of the pipeline engine holds a row; nothing was changed';
        END IF;
    END IF;
END
$$;
DROP TABLE IF EXISTS run_results;
DROP TABLE pending_events;
DROP TABLE work_item_owner;
DROP TABLE run_limits;
DROP TABLE run_resources;
DROP TABLE run_revisions;
DROP TABLE frame_counters;
DROP TABLE run_frames;
DROP TABLE pipeline_runs;
DELETE FROM mintswarm_migrations.ledger
    WHERE schema = 'mintswarm' AND version IN ('20261215093645', '20261216152253', '20261218094106');
COMMIT;
