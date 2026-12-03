-- The plane's schema: the projects and their records, the watch log, the state-sync
-- checkpoint, the blob store, the job queue, the work-item DAG, the GitHub status readings and
-- the job log. The sections below run in order, each building on the tables before it. A
-- section that drops and adds a jobs CHECK replaces the one before it: the jobs_scope CHECK of
-- the job log section and the jobs_service_kind CHECK of the stateless evaluations section are
-- the ones that stand. The data statements touch no row on the empty database this runs on.

CREATE TABLE projects (
    project_id text PRIMARY KEY,
    repo text NOT NULL,
    host text NOT NULL,
    installation_id bigint NOT NULL,
    weight integer NOT NULL CHECK (weight > 0),
    row_version bigint NOT NULL
);

CREATE TABLE watch_log (
    id uuid PRIMARY KEY,
    at timestamptz NOT NULL,
    kind text NOT NULL,
    repository text,
    item_number bigint,
    actor_login text,
    delivery text UNIQUE,
    envelope bytea NOT NULL,
    payload bytea NOT NULL
);

CREATE INDEX watch_log_kind_id ON watch_log (kind, id);
CREATE INDEX watch_log_repository_id ON watch_log (repository, id);
CREATE INDEX watch_log_at ON watch_log (at);

CREATE TABLE watch_log_meta (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    epoch uuid NOT NULL DEFAULT gen_random_uuid(),
    pruned_through uuid
);

INSERT INTO watch_log_meta DEFAULT VALUES;

CREATE TABLE state_sync_checkpoint (
    repository text PRIMARY KEY,
    since timestamptz NOT NULL
);

CREATE TABLE blobs (
    sha256 text PRIMARY KEY CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    content bytea NOT NULL,
    stored_at timestamptz NOT NULL DEFAULT now()
);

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

-- A job with no work item is a service job, of a kind the final jobs_service_kind CHECK below
-- admits; a service job with a project keeps its own project and number instead.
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

-- The work-item DAG (#831, design 4.1): one node row per tracked issue, full or stub, and the
-- parent and blocked_by edges each row owns. Every write to either table runs under the job
-- queue's transaction advisory lock.
CREATE TABLE item_dag_nodes (
    project_id     text    NOT NULL REFERENCES projects (project_id),
    repository     text    NOT NULL,        -- owner/name, lower-cased; stubs may be in other repositories
    issue          bigint  NOT NULL,
    depth          text    NOT NULL,        -- full | stub
    state          text    NOT NULL,        -- open | closed | gone | unknown
    kind           text,                    -- design | plan | implementation; NULL: no type mapped under tracker.kinds (full rows only)
    labels         text[]  NOT NULL DEFAULT '{}',
    author         text,                    -- item provenance (full rows only)
    author_is_bot  boolean,
    surface        text,                    -- tracker | plane
    owner          text,                    -- D5; NULL when the parent chain gives none
    unread_blockers integer NOT NULL DEFAULT 0, -- the dependency summary's total minus the listed blockers (B17 of #510)
    admissible     boolean NOT NULL DEFAULT false, -- written by reconcile
    admitted       boolean NOT NULL DEFAULT false, -- written by replan only
    inadmissible_since timestamptz,         -- set when admissible goes false on an admitted row; D3
    judged_with    text,                    -- the work-branch commit tracker.ingest and tracker.kinds were read at
    reconciled_at  timestamptz NOT NULL DEFAULT now(),
    row_version    bigint  NOT NULL,
    PRIMARY KEY (project_id, repository, issue)
);

CREATE TABLE item_dag_edges (
    project_id    text   NOT NULL,
    kind          text   NOT NULL,          -- parent | blocked_by
    src_repository text  NOT NULL,          -- the child, or the blocked issue
    src_issue     bigint NOT NULL,
    dst_repository text  NOT NULL,          -- the parent, or the blocker
    dst_issue     bigint NOT NULL,
    PRIMARY KEY (project_id, kind, src_repository, src_issue, dst_repository, dst_issue),
    FOREIGN KEY (project_id, src_repository, src_issue) REFERENCES item_dag_nodes ON DELETE CASCADE,
    FOREIGN KEY (project_id, dst_repository, dst_issue) REFERENCES item_dag_nodes ON DELETE CASCADE
);
CREATE INDEX item_dag_edges_dst ON item_dag_edges (project_id, dst_repository, dst_issue, kind);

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

-- The GitHub status poll (#1118): the plane-wide job github_status_poll, which reads
-- GitHub's status page, and the tables it records the readings in.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'prune_attempts', 'github_status_poll'));

-- Not both a work item and a project; a number only with a project; and neither a work item
-- nor a project only for a plane-wide job.
ALTER TABLE jobs DROP CONSTRAINT jobs_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL)
                = (kind IN ('prune_attempts', 'github_status_poll'))));

-- One row per watched GitHub component: its last known status and when that status began,
-- when it was last polled, and whether that poll could read it. A component never read has
-- neither a status nor a since.
CREATE TABLE github_status_components (
    component         text PRIMARY KEY,
    status            text,
    since             timestamptz,
    last_polled_at    timestamptz NOT NULL,
    last_poll_ok      boolean NOT NULL,
    unreachable_since timestamptz,
    CONSTRAINT github_status_components_status_since
        CHECK ((status IS NULL) = (since IS NULL)),
    CONSTRAINT github_status_components_unreachable
        CHECK (last_poll_ok = (unreachable_since IS NULL))
);

-- One row per span in which a watched component reported a status other than operational;
-- ended_at is null while the span lasts, and at most one span per component is open.
CREATE TABLE github_outages (
    id        bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    component text NOT NULL REFERENCES github_status_components (component),
    began_at  timestamptz NOT NULL,
    ended_at  timestamptz,
    CONSTRAINT github_outages_span CHECK (ended_at >= began_at)
);
CREATE UNIQUE INDEX github_outages_open ON github_outages (component) WHERE ended_at IS NULL;

-- The project record (#909, design #892 §4.7): a project's own columns on projects, and its
-- installations, code repositories, trackers and locations in tables of their own. jobs and
-- item_dag_nodes reference projects.
--
-- The legacy repo, host and installation_id columns of projects are nullable and empty, and
-- nothing writes them: they go once migration floors exist.

ALTER TABLE projects ADD COLUMN name text;
UPDATE projects SET name = project_id;
ALTER TABLE projects ALTER COLUMN name SET NOT NULL;
ALTER TABLE projects ADD COLUMN owner_kind text;
ALTER TABLE projects ADD COLUMN owner_id bigint;
ALTER TABLE projects ADD CONSTRAINT projects_owner
    CHECK ((owner_kind IS NULL) = (owner_id IS NULL)
           AND owner_kind IN ('person', 'organisation'));
ALTER TABLE projects ADD COLUMN mode text NOT NULL DEFAULT 'observed';
ALTER TABLE projects ADD CONSTRAINT projects_mode
    CHECK (mode IN ('observed', 'owned', 'released'));
ALTER TABLE projects ADD COLUMN decision_tracker text;

-- A hosting App installation on one account, plane-wide: the projects' repositories, trackers
-- and locations name it by host and id. It holds no key material.
CREATE TABLE installations (
    host            text   NOT NULL,
    installation_id bigint NOT NULL,
    account         text   NOT NULL,
    PRIMARY KEY (host, installation_id)
);

-- A project's code repositories; a repository belongs to one project, compared in ASCII lower
-- case. work_branch is nullable, though reconcile always writes it.
CREATE TABLE project_repositories (
    project_id      text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    repo_key        text   NOT NULL,
    host            text   NOT NULL,
    repository      text   NOT NULL,
    installation_id bigint,
    work_branch     text,
    PRIMARY KEY (project_id, repo_key)
);
CREATE UNIQUE INDEX project_repositories_repository
    ON project_repositories (host, lower(repository));

-- A project's trackers; a tracker locator belongs to one project per kind, compared in ASCII
-- lower case.
CREATE TABLE project_trackers (
    project_id      text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    tracker_key     text   NOT NULL,
    kind            text   NOT NULL,
    locator         text   NOT NULL,
    field_account   text,
    installation_id bigint,
    role            text   NOT NULL,
    mapping         text   NOT NULL,
    PRIMARY KEY (project_id, tracker_key),
    CONSTRAINT project_trackers_role CHECK (role IN ('tracking', 'source'))
);
CREATE UNIQUE INDEX project_trackers_locator ON project_trackers (kind, lower(locator));

-- A project's factory definitions and settings locations and its memory store, one row of each
-- kind. A location has a path and no backend; the memory store has a backend and no path, and
-- its ref is its branch.
CREATE TABLE project_locations (
    project_id      text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    kind            text   NOT NULL,
    host            text   NOT NULL,
    repository      text   NOT NULL,
    installation_id bigint,
    ref             text   NOT NULL,
    path            text,
    backend         text,
    PRIMARY KEY (project_id, kind),
    CONSTRAINT project_locations_kind CHECK (kind IN ('definitions', 'settings', 'memories')),
    CONSTRAINT project_locations_backend
        CHECK ((kind = 'memories') = (backend IS NOT NULL)
               AND (kind = 'memories') = (path IS NULL))
);

-- On the empty database this runs on, this INSERT carries nothing over; it is kept so the
-- statements stay as they were joined.
INSERT INTO project_repositories (project_id, repo_key, host, repository, installation_id)
    SELECT project_id, replace(repo, '/', '--'), host, repo, installation_id FROM projects;

ALTER TABLE projects ALTER COLUMN repo DROP NOT NULL;
ALTER TABLE projects ALTER COLUMN host DROP NOT NULL;
ALTER TABLE projects ALTER COLUMN installation_id DROP NOT NULL;
UPDATE projects SET repo = NULL, host = NULL, installation_id = NULL;

-- The job log (#231): one append-only log of job events, ordered by one UUIDv7 item_seq
-- across the whole log in commit order, deduplicated on the runner's outbox position, with the
-- runners' acknowledgement watermarks, the head row that sequences every append, the summaries
-- retention folds old attempts into, and the plane-wide job prune_job_log, which folds them.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'prune_attempts', 'github_status_poll',
                       'prune_job_log'));

-- Not both a work item and a project; a number only with a project; and neither a work item
-- nor a project only for a plane-wide job.
ALTER TABLE jobs DROP CONSTRAINT jobs_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL)
                = (kind IN ('prune_attempts', 'github_status_poll', 'prune_job_log'))));

-- One row per event. job_id has no foreign key: the log outlives the job. A runner's event
-- carries its outbox position, all three parts or none; a plane event has none.
CREATE TABLE job_log (
    item_seq     uuid PRIMARY KEY,
    job_id       bigint NOT NULL,
    project_id   text,
    issue        bigint,
    attempt      text,
    lease_epoch  bigint,
    runner_id    text,
    outbox_epoch text,
    runner_seq   bigint,
    at           timestamptz,
    recorded_at  timestamptz NOT NULL DEFAULT statement_timestamp(),
    kind         text NOT NULL,
    body         bytea,
    CONSTRAINT job_log_attempt CHECK (attempt <> ''),
    CONSTRAINT job_log_runner_seq CHECK (runner_seq > 0),
    CONSTRAINT job_log_position
        CHECK ((runner_id IS NULL) = (outbox_epoch IS NULL)
               AND (runner_id IS NULL) = (runner_seq IS NULL)),
    CONSTRAINT job_log_runner_position UNIQUE (runner_id, outbox_epoch, runner_seq)
);
CREATE INDEX job_log_job ON job_log (job_id, item_seq);
CREATE INDEX job_log_recorded ON job_log (recorded_at);

-- The one row every append locks last: the newest item_seq ever given, null before the first.
-- It is never pruned, so the sequence stays monotonic whatever retention deletes.
CREATE TABLE job_log_head (
    singleton boolean PRIMARY KEY DEFAULT true,
    item_seq  uuid,
    CONSTRAINT job_log_head_singleton CHECK (singleton)
);
INSERT INTO job_log_head (singleton, item_seq) VALUES (true, NULL);

-- Per runner and outbox epoch, the highest runner_seq below which every seq is committed.
CREATE TABLE job_log_acks (
    runner_id    text NOT NULL,
    outbox_epoch text NOT NULL,
    acked_seq    bigint NOT NULL,
    PRIMARY KEY (runner_id, outbox_epoch),
    CONSTRAINT job_log_acks_seq CHECK (acked_seq > 0)
);

-- One row per folded (job, attempt): how many events, how many of each kind, and the first and
-- last item_seq and recorded_at among them.
CREATE TABLE job_log_summaries (
    job_id            bigint NOT NULL,
    attempt           text,
    project_id        text,
    issue             bigint,
    events            bigint NOT NULL,
    kinds             jsonb NOT NULL,
    first_item_seq    uuid NOT NULL,
    last_item_seq     uuid NOT NULL,
    first_recorded_at timestamptz NOT NULL,
    last_recorded_at  timestamptz NOT NULL,
    folded_at         timestamptz NOT NULL,
    CONSTRAINT job_log_summaries_attempt CHECK (attempt <> '')
);
CREATE UNIQUE INDEX job_log_summaries_attempt_key
    ON job_log_summaries (job_id, (coalesce(attempt, '')));

-- Stateless evaluations (#1160): evaluate and sweep_commit are service jobs, with a project
-- and no work item, beside reconcile, replan and sweep.
ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'evaluate', 'sweep_commit',
                       'prune_attempts', 'github_status_poll', 'prune_job_log'));

-- Runner presence for the assigner pass (#805): the project a runner registered to and whether
-- it takes work or only watches, written on its Hello.
ALTER TABLE runners ADD COLUMN project_id text REFERENCES projects (project_id);
ALTER TABLE runners ADD COLUMN mode text NOT NULL DEFAULT 'worker'
    CHECK (mode IN ('worker', 'observer'));

-- Tracker targets and App roles (#1174, design #900 §5): the tracking tracker a source tracker
-- sends its work to, and the part each App installation plays for its projects.
--
-- Both columns are nullable: a tracking tracker names no target, and an installation without a
-- role resolves no App role. The target is not a foreign key, since reconcile deletes and writes
-- a project's trackers in one transaction, and has no CHECK; the project record checks both when
-- it is built.

ALTER TABLE project_trackers ADD COLUMN target_tracker_key text;
ALTER TABLE installations ADD COLUMN role text
    CONSTRAINT installations_role CHECK (role IN ('bee', 'keeper', 'sign-in'));
