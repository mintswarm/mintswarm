-- Field maps (#312, design §4.3 to §4.5 of #299): the drift state of each field role of each
-- tracker of a project. A row tracks the role's mapping entry by the sha256 of its canonical
-- form, the mapping the project record points the tracker at and the settings commit it was
-- read at, and keeps the findings passive checks reported under that sha256. revision rises on
-- every change but a checked_at reading. Rows go with the project only: a project_trackers row is replaced whenever its tracker changes, so it is not
-- referenced.
CREATE TABLE field_maps (
    project_id       text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    tracker_key      text   NOT NULL CHECK (tracker_key <> ''),
    role             text   NOT NULL CHECK (role <> ''),
    config_sha256    text   NOT NULL CHECK (config_sha256 ~ '^[0-9a-f]{64}$'),
    config_source    text   NOT NULL CHECK (config_source <> ''),
    config_commit    text   NOT NULL
        CHECK (config_commit ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    config_at        timestamptz NOT NULL,
    revision         bigint NOT NULL DEFAULT 0 CHECK (revision >= 0),
    checked_revision bigint CHECK (checked_revision >= 0),
    options          jsonb  NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(options) = 'object'),
    drift            jsonb  NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(drift) = 'array'),
    state            text   NOT NULL DEFAULT 'unverified'
        CHECK (state IN ('unverified', 'ok', 'drifted')),
    checked_at       timestamptz,
    full_checked_at  timestamptz,
    PRIMARY KEY (project_id, tracker_key, role)
);
