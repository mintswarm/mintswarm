-- The job queue (#753, design 5): the live-only job DAG and the tables kept beside it. Every
-- write to work_items, jobs or job_blocks runs under the queue's transaction advisory lock.
CREATE TABLE work_items (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_id  text   NOT NULL REFERENCES projects (project_id),
    issue       bigint NOT NULL CHECK (issue >= 0),
    kind        text   NOT NULL,
    parent_id   bigint REFERENCES work_items (id) ON DELETE SET NULL,
    paused      boolean NOT NULL DEFAULT false,
    counters    jsonb  NOT NULL DEFAULT '{}',
    created_at  timestamptz NOT NULL DEFAULT now(),
    UNIQUE (project_id, issue)
);

-- A job with no work item is a reconcile, replan or sweep service job, which keeps its own
-- project and number instead.
CREATE TABLE jobs (
    id               bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    work_item_id     bigint REFERENCES work_items (id),
    project_id       text   REFERENCES projects (project_id),
    issue            bigint CHECK (issue >= 0),
    kind             text   NOT NULL,
    executor         text   NOT NULL
        CHECK (executor IN ('plane', 'runner', 'interactive', 'external')),
    status           text   NOT NULL DEFAULT 'open'
        CHECK (status IN ('open', 'leased', 'failed', 'cancelled')),
    requirements     jsonb  NOT NULL DEFAULT '{}',
    payload          jsonb  NOT NULL DEFAULT '{}',
    priority         integer NOT NULL DEFAULT 0,
    not_before       timestamptz NOT NULL DEFAULT now(),
    open_since       timestamptz NOT NULL DEFAULT now(),
    attempts         integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    gate_rounds      integer NOT NULL DEFAULT 0 CHECK (gate_rounds >= 0),
    coalesce_key     text UNIQUE,
    rerun            boolean NOT NULL DEFAULT false,
    assigned_runner  text,
    assigned_at      timestamptz,
    last_executor    text,
    lease_holder     text,
    lease_attempt    text,
    lease_epoch      bigint NOT NULL DEFAULT 0 CHECK (lease_epoch >= 0),
    lease_granted_at timestamptz,
    lease_expires_at timestamptz,
    created_at       timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT jobs_service_kind
        CHECK (work_item_id IS NOT NULL OR kind IN ('reconcile', 'replan', 'sweep')),
    CONSTRAINT jobs_service_scope
        CHECK ((work_item_id IS NULL) = (project_id IS NOT NULL)
               AND (issue IS NULL OR project_id IS NOT NULL)),
    CONSTRAINT jobs_lease
        CHECK (num_nonnulls(lease_holder, lease_attempt, lease_granted_at, lease_expires_at)
               = CASE WHEN status = 'leased' THEN 4 ELSE 0 END)
);
CREATE INDEX jobs_open ON jobs (executor, status, priority DESC, open_since)
    WHERE status IN ('open', 'failed');
CREATE INDEX jobs_leased ON jobs (lease_expires_at) WHERE status = 'leased';
CREATE UNIQUE INDEX jobs_lease_attempt ON jobs (lease_attempt) WHERE lease_attempt IS NOT NULL;
CREATE INDEX jobs_work_item ON jobs (work_item_id);

CREATE TABLE job_blocks (
    blocked_id bigint NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    blocker_id bigint NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    reason     text   NOT NULL,
    PRIMARY KEY (blocked_id, blocker_id),
    CHECK (blocked_id <> blocker_id)
);
CREATE INDEX job_blocks_blocker ON job_blocks (blocker_id);

-- The attempt log: append-only history outside the queue, never read for readiness. Its job
-- may be gone, so it has no foreign key to jobs.
CREATE TABLE job_attempts (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    job_id      bigint NOT NULL,
    project_id  text   NOT NULL,
    issue       bigint,
    kind        text   NOT NULL,
    attempt     text   NOT NULL,
    lease_epoch bigint NOT NULL,
    executor    text   NOT NULL,
    started_at  timestamptz NOT NULL,
    ended_at    timestamptz NOT NULL,
    outcome     text   NOT NULL,
    usage       jsonb  NOT NULL DEFAULT '{}'
);
CREATE INDEX job_attempts_ended_at ON job_attempts (ended_at);

-- Runner presence, written by the instance holding a runner's stream; not queue state.
CREATE TABLE runners (
    runner_id           text PRIMARY KEY,
    connected_instance  text,
    last_seen           timestamptz NOT NULL DEFAULT now(),
    state               text   NOT NULL,
    workers_total       integer NOT NULL DEFAULT 0,
    workers_free        integer NOT NULL DEFAULT 0,
    suspended_kept      bigint[] NOT NULL DEFAULT '{}',
    throttled_until     timestamptz,
    budget              jsonb  NOT NULL DEFAULT '{}',
    load                jsonb  NOT NULL DEFAULT '{}',
    capabilities        jsonb  NOT NULL DEFAULT '{}',
    capabilities_digest text
);

-- A suspended job's checkpoint, at most one per job, deleted with the job.
CREATE TABLE job_checkpoints (
    job_id     bigint PRIMARY KEY REFERENCES jobs (id) ON DELETE CASCADE,
    attempt    text   NOT NULL,
    wip_ref    text,
    wip_commit text,
    manifest   jsonb  NOT NULL DEFAULT '{}'
);

CREATE TABLE checkpoint_files (
    job_id bigint NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    path   text   NOT NULL,
    sha256 text   NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    bytes  bytea  NOT NULL,
    PRIMARY KEY (job_id, path)
);
