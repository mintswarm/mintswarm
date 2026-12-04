-- Pins (#236, design #892 §5.4): the commits every job of a work item reads at, taken by its
-- entry job pin, and the document each read gave. They are live-only, deleted with the work
-- item, and written only under the queue's transaction advisory lock, stamped with the plane's
-- clock the locked transaction keeps.

-- The definitions and settings commits of a work item.
CREATE TABLE work_item_pins (
    work_item_id       bigint PRIMARY KEY REFERENCES work_items (id) ON DELETE CASCADE,
    definitions_commit text   NOT NULL
        CHECK (definitions_commit ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    settings_commit    text   NOT NULL
        CHECK (settings_commit ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    pinned_at          timestamptz NOT NULL
);

-- The base commit of each code repository of a pinned work item.
CREATE TABLE work_item_bases (
    work_item_id bigint NOT NULL REFERENCES work_item_pins (work_item_id) ON DELETE CASCADE,
    repo_key     text   NOT NULL,
    base_commit  text   NOT NULL CHECK (base_commit ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    PRIMARY KEY (work_item_id, repo_key)
);

-- One row per document read at a pinned commit: a null sha256 is an optional file absent there.
-- Documents split from one config.yaml share its path and sha256, and stay apart by name.
CREATE TABLE job_config (
    work_item_id bigint NOT NULL REFERENCES work_item_pins (work_item_id) ON DELETE CASCADE,
    location     text   NOT NULL CHECK (location IN ('definitions', 'settings')),
    document     text   NOT NULL,
    path         text   NOT NULL,
    commit_id    text   NOT NULL CHECK (commit_id ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    sha256       text   CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    PRIMARY KEY (work_item_id, location, document)
);
