-- Priority storage (#322, design §7 of #298): each job's own level, the source it came from and
-- the evidence for it, and each project's stride schedule. jobs.priority keeps its type and
-- index and holds a work-item job's effective level, low 0 up to urgent 3; plane jobs keep
-- their own values. priority_own, priority_source and priority_read_at are set together, by one
-- read of the issue's priority field: priority_value holds the raw value read, and priority_from
-- the parent issue number the level was inherited from, set only when the source is parent.
-- phase2_ready_at is when the job became ready to enter phase 2.
ALTER TABLE jobs
    ADD COLUMN priority_own     text CHECK (priority_own IN ('low', 'medium', 'high', 'urgent')),
    ADD COLUMN priority_source  text CHECK (priority_source IN
        ('tracker', 'unset', 'parent', 'default', 'unreadable', 'off')),
    ADD COLUMN priority_value   jsonb,
    ADD COLUMN priority_from    bigint CHECK (priority_from >= 0),
    ADD COLUMN priority_read_at timestamptz,
    ADD COLUMN phase2_ready_at  timestamptz,
    ADD CONSTRAINT jobs_priority_read
        CHECK ((priority_own IS NULL) = (priority_source IS NULL)
               AND (priority_own IS NULL) = (priority_read_at IS NULL)),
    ADD CONSTRAINT jobs_priority_from
        CHECK (priority_from IS NULL OR priority_source IS NOT DISTINCT FROM 'parent'),
    ADD CONSTRAINT jobs_priority_value
        CHECK (priority_value IS NULL OR priority_own IS NOT NULL);

-- One project's stride schedule: one row per level, with its pass (virtual time) and whether it
-- had candidates at the last observation or charge. The shares are configuration and are not
-- stored. A level with no row reads as the configured base. Rows go with the project.
CREATE TABLE priority_share (
    project_id  text    NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    level       text    NOT NULL CHECK (level IN ('low', 'medium', 'high', 'urgent')),
    pass        bigint  NOT NULL DEFAULT 0 CHECK (pass >= 0),
    active      boolean NOT NULL DEFAULT false,
    updated_at  timestamptz NOT NULL DEFAULT statement_timestamp(),
    row_version bigint  NOT NULL DEFAULT 1 CHECK (row_version >= 1),
    PRIMARY KEY (project_id, level)
);
