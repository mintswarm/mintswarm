-- The engine's recorded results, and the values that tell apart the calls of one call site
-- (#1931). Every engine value here is jsonb the plane does not interpret.
--
-- `run_revisions.place` is the call place of the call that produced a revision. It joins the key
-- `run_revisions_key`, compared as a whole value, since two hooks of one call site can call the
-- same action at one call path and pass. `run_frames.entered_by` is the call place, in the
-- parent frame, of the sequence call that entered a frame; it is set when the frame is inserted,
-- and the root frame has none. `pipeline_runs.closing` is the ending an active run will end with,
-- and who receives what its late jobs still make. `pipeline_runs.ended_by` says whether an ended
-- run ended by its root frame's exit or by the engine, set exactly when the run is ended.
--
-- `run_results` holds one row per finished invocation, kept as long as its run. `result_id` is a
-- UUIDv7 that increases in commit order. A row holds the call's frame, call path, pass and place,
-- the job and attempt that ran it, its status, outcome and the cause of the status, the ids of
-- the revisions it read and produced and of the resources it made, the facts its built-in
-- reported, and whether the job came late, ending after its call was no longer wanted. A failover
-- adds a row for the attempt it cost, so a call can have several rows.
--
-- Each change is a statement of its own, so a refusal by the narrowing rule names it briefly.

ALTER TABLE run_revisions ADD COLUMN place jsonb NOT NULL;
ALTER TABLE run_revisions DROP CONSTRAINT run_revisions_key;
ALTER TABLE run_revisions ADD CONSTRAINT run_revisions_key
    UNIQUE (run_id, frame_id, call_path, output, pass, place);
CREATE INDEX run_revisions_sha256 ON run_revisions (sha256);

ALTER TABLE run_frames ADD COLUMN entered_by jsonb;
ALTER TABLE run_frames ADD CONSTRAINT run_frames_entered_by
    CHECK (parent_frame IS NOT NULL OR entered_by IS NULL);

ALTER TABLE pipeline_runs ADD COLUMN closing jsonb;
ALTER TABLE pipeline_runs ADD COLUMN ended_by text CHECK (ended_by IN ('exit', 'engine'));
ALTER TABLE pipeline_runs ADD CONSTRAINT pipeline_runs_ended_by
    CHECK ((status = 'ended') = (ended_by IS NOT NULL));

CREATE TABLE run_results (
    result_id          uuid        PRIMARY KEY,
    run_id             uuid        NOT NULL,
    frame_id           uuid        NOT NULL,
    call_path          text        NOT NULL,
    pass               integer     NOT NULL CHECK (pass >= 1),
    place              jsonb       NOT NULL,
    job_id             bigint,
    attempt            text        CHECK (attempt <> ''),
    status             text        NOT NULL CHECK (status <> ''),
    outcome            text        CHECK (outcome <> ''),
    cause              jsonb,
    read_revisions     uuid[]      NOT NULL DEFAULT '{}',
    produced_revisions uuid[]      NOT NULL DEFAULT '{}',
    made_resources     uuid[]      NOT NULL DEFAULT '{}',
    facts              jsonb       NOT NULL,
    late               boolean     NOT NULL,
    recorded_at        timestamptz NOT NULL,
    FOREIGN KEY (run_id, frame_id) REFERENCES run_frames (run_id, frame_id) ON DELETE CASCADE
);

CREATE INDEX run_results_run ON run_results (run_id, result_id);
CREATE INDEX run_results_read ON run_results USING gin (read_revisions);
