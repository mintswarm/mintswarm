-- The plane's side of an observer runner (#235, design §4.2 and §5.2 of #155): a runner can be
-- revoked for good; an observed event keeps the runner's own job id beside the plane's; and the
-- records a runner puts are indexed in records, their bytes in blobs.

-- A revoked runner is refused at every call and never becomes live again. Cleanup keeps its
-- row, so the revocation is never undone and its id never registered again.
ALTER TABLE runners ADD COLUMN revoked_at timestamptz;

-- The runner's own job id for an observed event, which has no plane job.
ALTER TABLE job_log ADD COLUMN runner_job text CHECK (runner_job <> '');
CREATE INDEX job_log_runner_job ON job_log (runner_id, runner_job, item_seq)
    WHERE runner_job IS NOT NULL;

-- One row per record, its bytes in blobs by sha256. A runner's record carries its outbox
-- position and is stored once per position; a plane's has none. Records outlive the runner
-- and the job log rows they came with, so neither is referenced.
CREATE TABLE records (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sha256       text NOT NULL REFERENCES blobs (sha256),
    job_id       bigint,
    runner_job   text CHECK (runner_job <> ''),
    project_id   text,
    kind         text NOT NULL CHECK (kind <> ''),
    version      bigint NOT NULL CHECK (version BETWEEN 0 AND 4294967295),
    source       text NOT NULL CHECK (source IN ('runner', 'plane')),
    runner_id    text,
    outbox_epoch text,
    runner_seq   bigint CHECK (runner_seq > 0),
    attempt      text CHECK (attempt <> ''),
    lease_epoch  bigint,
    recorded_at  timestamptz NOT NULL DEFAULT statement_timestamp(),
    CONSTRAINT records_position
        CHECK ((source = 'runner')
               = (runner_id IS NOT NULL AND outbox_epoch IS NOT NULL AND runner_seq IS NOT NULL)),
    CONSTRAINT records_runner_position UNIQUE (runner_id, outbox_epoch, runner_seq)
);
CREATE INDEX records_runner_job ON records (runner_id, runner_job, kind);
