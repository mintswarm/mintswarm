-- The GitHub status poll (#1118): a second plane-wide job, github_status_poll, which reads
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
