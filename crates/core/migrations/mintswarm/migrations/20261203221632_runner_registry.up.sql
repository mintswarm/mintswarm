-- The runner registry (#234, design §7.1 and §8 of #892): runners becomes one row per
-- registered runner, with its public key, host, protocol minor and tags; registration tokens
-- are kept as their sha256 with an expiry, a use limit and a revocation; each runner's
-- capability history is kept beside its row; and job_log becomes the plane's single history
-- log, whose rows name a job, a runner or both. The plane-wide job prune_runners deletes the
-- runners offline for more than 14 days.

-- The rows so far are presence rows of runners nobody registered: no Register is served yet.
DELETE FROM runners;

ALTER TABLE runners ADD COLUMN public_key bytea;
ALTER TABLE runners ADD COLUMN registered_at timestamptz NOT NULL DEFAULT statement_timestamp();
ALTER TABLE runners ADD COLUMN host text;
ALTER TABLE runners ADD COLUMN protocol_minor integer CHECK (protocol_minor >= 0);
ALTER TABLE runners ADD COLUMN tags text[] NOT NULL DEFAULT '{}';

-- A registered runner has its 32-byte Ed25519 public key and its project.
ALTER TABLE runners ADD CONSTRAINT runners_registered
    CHECK (public_key IS NOT NULL AND octet_length(public_key) = 32 AND project_id IS NOT NULL);

-- A registration token for one project, stored only as the sha256 hex of its plaintext. It
-- registers a runner while it is not revoked, not expired and below its use limit.
CREATE TABLE registration_tokens (
    token_id     bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    project_id   text NOT NULL REFERENCES projects ON DELETE CASCADE,
    token_sha256 text NOT NULL UNIQUE CHECK (token_sha256 ~ '^[0-9a-f]{64}$'),
    tags         text[] NOT NULL DEFAULT '{}',
    created_at   timestamptz NOT NULL DEFAULT statement_timestamp(),
    expires_at   timestamptz NOT NULL,
    max_uses     integer NOT NULL CHECK (max_uses > 0),
    uses         integer NOT NULL DEFAULT 0 CHECK (uses BETWEEN 0 AND max_uses),
    revoked_at   timestamptz
);

-- A runner's capability history: one row each time a Hello's capabilities differ from the
-- latest row's, with the sha256 hex of their JSON text. Deleted with the runner.
CREATE TABLE runner_capabilities (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    runner_id    text NOT NULL REFERENCES runners ON DELETE CASCADE,
    observed_at  timestamptz NOT NULL DEFAULT statement_timestamp(),
    hello_sha256 text NOT NULL CHECK (hello_sha256 ~ '^[0-9a-f]{64}$'),
    capabilities jsonb NOT NULL
);
CREATE INDEX runner_capabilities_latest ON runner_capabilities (runner_id, id DESC);

-- The single history log: a row names a job, a runner or both. A runner's outbox event carries
-- its outbox position, both parts or neither, and its runner; a plane event about a runner
-- names the runner with no position.
ALTER TABLE job_log ALTER COLUMN job_id DROP NOT NULL;
ALTER TABLE job_log DROP CONSTRAINT job_log_position;
ALTER TABLE job_log ADD CONSTRAINT job_log_position
    CHECK ((outbox_epoch IS NULL) = (runner_seq IS NULL)
           AND (outbox_epoch IS NULL OR runner_id IS NOT NULL));
ALTER TABLE job_log ADD CONSTRAINT job_log_subject
    CHECK (job_id IS NOT NULL OR runner_id IS NOT NULL);
CREATE INDEX job_log_runner ON job_log (runner_id, item_seq) WHERE job_id IS NULL;

ALTER TABLE jobs DROP CONSTRAINT jobs_service_kind;
ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'evaluate', 'sweep_commit',
                       'prune_attempts', 'github_status_poll', 'prune_job_log',
                       'prune_runners'));

-- Not both a work item and a project; a number only with a project; and neither a work item
-- nor a project only for a plane-wide job.
ALTER TABLE jobs DROP CONSTRAINT jobs_scope;
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL)
                = (kind IN ('prune_attempts', 'github_status_poll', 'prune_job_log',
                            'prune_runners'))));
