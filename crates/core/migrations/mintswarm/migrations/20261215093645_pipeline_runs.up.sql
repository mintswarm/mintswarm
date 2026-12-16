-- The pipeline engine's state (design #952 §8.3): its runs, their frames, the frames' counters,
-- the runs' revisions, the resources they hold, the PR limits, the subjects' ownership and the
-- events pending on an owned subject. They are written only under the job queue's transaction
-- advisory lock, stamped with the plane's clock the locked transaction keeps. Every id is a
-- UUIDv7 minted by the plane. Runs key on their work item's project and issue, never on
-- `work_items`, so an ended run outlives its work item; only a project's deletion cascades to
-- every row.

-- One execution of a pipeline for a work item. `lineage` holds the runs it rematched from,
-- oldest first. A run is ended exactly when it has an outcome and an end time.
CREATE TABLE pipeline_runs (
    run_id             uuid        PRIMARY KEY,
    project_id         text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    issue              bigint      NOT NULL CHECK (issue >= 0),
    pipeline           text        NOT NULL CHECK (pipeline <> ''),
    definitions_digest text        NOT NULL CHECK (definitions_digest ~ '^[0-9a-f]{64}$'),
    program_sha256     text        NOT NULL CHECK (program_sha256 ~ '^[0-9a-f]{64}$'),
    trigger_kind       text        NOT NULL CHECK (trigger_kind IN ('issue', 'comment', 'pr')),
    trigger_subject    jsonb       NOT NULL,
    lineage            uuid[]      NOT NULL DEFAULT '{}',
    origin_run         uuid,
    home_runner        text,
    status             text        NOT NULL CHECK (status IN ('active', 'ended')),
    outcome            text        CHECK (outcome <> ''),
    admitted_at        timestamptz NOT NULL,
    ended_at           timestamptz,
    CHECK ((status = 'ended') = (outcome IS NOT NULL)),
    CHECK ((status = 'ended') = (ended_at IS NOT NULL))
);

CREATE INDEX pipeline_runs_item ON pipeline_runs (project_id, issue);

-- One entry into a call list of a run: its position (the current call index), its pass, the
-- target position that started each pass after the first, and the resets held for an
-- `exceeded` chain, which the plane does not interpret. A run has one root frame.
CREATE TABLE run_frames (
    frame_id     uuid      PRIMARY KEY,
    run_id       uuid      NOT NULL REFERENCES pipeline_runs (run_id) ON DELETE CASCADE,
    parent_frame uuid      REFERENCES run_frames (frame_id) ON DELETE CASCADE,
    call_path    text      NOT NULL,
    position     integer   NOT NULL CHECK (position >= 0),
    pass         integer   NOT NULL CHECK (pass >= 1),
    pass_targets integer[] NOT NULL DEFAULT '{}',
    status       text      NOT NULL CHECK (status IN ('active', 'left', 'abandoned')),
    held_resets  jsonb,
    UNIQUE (run_id, frame_id),
    CHECK (cardinality(pass_targets) = pass - 1)
);

CREATE UNIQUE INDEX run_frames_root ON run_frames (run_id) WHERE parent_frame IS NULL;

-- A frame's guard counter for one (guarded call, `from`) key; a missing row is zero.
CREATE TABLE frame_counters (
    frame_id     uuid    NOT NULL REFERENCES run_frames (frame_id) ON DELETE CASCADE,
    guarded_call text    NOT NULL,
    from_call    text    NOT NULL,
    count        integer NOT NULL CHECK (count >= 0),
    PRIMARY KEY (frame_id, guarded_call, from_call)
);

-- One revision of a call site's output in a frame of a run, at a pass.
CREATE TABLE run_revisions (
    run_id      uuid        NOT NULL,
    frame_id    uuid        NOT NULL,
    call_path   text        NOT NULL,
    output      text        NOT NULL CHECK (output <> ''),
    pass        integer     NOT NULL CHECK (pass >= 1),
    kind        text        NOT NULL CHECK (kind <> ''),
    sha256      text        NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    validity    text        NOT NULL CHECK (validity IN ('valid', 'superseded', 'invalidated')),
    recorded_at timestamptz NOT NULL,
    PRIMARY KEY (run_id, frame_id, call_path, output, pass),
    FOREIGN KEY (run_id, frame_id) REFERENCES run_frames (run_id, frame_id) ON DELETE CASCADE
);

-- A resource effect of a run with its current owner: a frame, an interaction job or the work
-- item. `run_id` is the run that created it, with no foreign key, so a resource the work item
-- owns outlives that run. A frame that owns a resource cannot be deleted on its own.
CREATE TABLE run_resources (
    resource_id       uuid        PRIMARY KEY,
    project_id        text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    issue             bigint      NOT NULL CHECK (issue >= 0),
    run_id            uuid        NOT NULL,
    effect            text        NOT NULL CHECK (effect <> ''),
    resource          jsonb       NOT NULL,
    owner_kind        text        NOT NULL CHECK (owner_kind IN ('frame', 'interaction', 'work_item')),
    owner_frame       uuid        REFERENCES run_frames (frame_id),
    owner_interaction bigint,
    created_at        timestamptz NOT NULL,
    CHECK ((owner_kind = 'frame') = (owner_frame IS NOT NULL)),
    CHECK ((owner_kind = 'interaction') = (owner_interaction IS NOT NULL))
);

CREATE INDEX run_resources_item ON run_resources (project_id, issue);
CREATE INDEX run_resources_frame ON run_resources (owner_frame) WHERE owner_frame IS NOT NULL;

-- The runs admitted for a subject under a limit's own group, which is never empty.
CREATE TABLE run_limits (
    project_id     text    NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    subject_kind   text    NOT NULL CHECK (subject_kind IN ('work_item', 'pr')),
    subject_number bigint  NOT NULL CHECK (subject_number >= 0),
    group_name     text    NOT NULL CHECK (group_name <> ''),
    admitted       integer NOT NULL CHECK (admitted >= 0),
    PRIMARY KEY (project_id, subject_kind, subject_number, group_name)
);

-- The run owning a subject's group, the empty group by default. The row is kept across
-- release, with no run, so its lease epoch only grows: each grant raises it by one.
CREATE TABLE work_item_owner (
    project_id     text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    subject_kind   text        NOT NULL CHECK (subject_kind IN ('work_item', 'pr')),
    subject_number bigint      NOT NULL CHECK (subject_number >= 0),
    group_name     text        NOT NULL,
    run_id         uuid        REFERENCES pipeline_runs (run_id),
    lease_epoch    bigint      NOT NULL CHECK (lease_epoch >= 1),
    granted_at     timestamptz NOT NULL,
    PRIMARY KEY (project_id, subject_kind, subject_number, group_name)
);

-- A trigger event recorded while its subject's group was owned, oldest first by its id, and
-- checked again when ownership is released. The event is not interpreted.
CREATE TABLE pending_events (
    event_id       uuid        PRIMARY KEY,
    project_id     text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    subject_kind   text        NOT NULL CHECK (subject_kind IN ('work_item', 'pr')),
    subject_number bigint      NOT NULL CHECK (subject_number >= 0),
    group_name     text        NOT NULL,
    pipeline       text        NOT NULL CHECK (pipeline <> ''),
    trigger_kind   text        NOT NULL CHECK (trigger_kind IN ('issue', 'comment', 'pr')),
    event          jsonb       NOT NULL,
    recorded_at    timestamptz NOT NULL
);

CREATE INDEX pending_events_subject
    ON pending_events (project_id, subject_kind, subject_number, group_name, event_id);
