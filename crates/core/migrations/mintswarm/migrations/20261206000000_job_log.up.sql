-- The job log (#231): one append-only log of job events, ordered by one UUIDv7 item_seq
-- across the whole log in commit order, deduplicated on the runner's outbox position, with the
-- runners' acknowledgement watermarks, the head row that sequences every append, the summaries
-- retention folds old attempts into, and a third plane-wide job, prune_job_log, which folds them.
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
