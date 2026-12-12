-- The pull rows of the work-item DAG (#1646, design #578 section 7.3): one row per pull request
-- of a project, keyed by its code repository (owner/name, lower-cased) and number. It holds the
-- facts the tracker shows; head_item, the issue number its head branch names; the link
-- (item_repository, item_issue) to the full node row of that number in the project's tracker
-- repository, NULL while there is none; and the plane's own phase, its stamps and version.
-- requested_reviewers is a jsonb array of {login, bot}; the other lists are logins or team slugs.
-- The store sets and clears the link as it writes node rows; ON DELETE SET NULL is the backstop
-- for a node row deleted outside it.
CREATE TABLE item_dag_pulls (
    project_id           text        NOT NULL REFERENCES projects (project_id),
    repository           text        NOT NULL,
    number               bigint      NOT NULL,
    title                text        NOT NULL,
    head_branch          text        NOT NULL,
    head_sha             text        NOT NULL,
    state                text        NOT NULL,  -- open | closed | merged
    draft                boolean     NOT NULL,
    requested_reviewers  jsonb       NOT NULL DEFAULT '[]',
    requested_teams      text[]      NOT NULL DEFAULT '{}',
    approved_by          text[]      NOT NULL DEFAULT '{}',
    changes_requested_by text[]      NOT NULL DEFAULT '{}',
    created_at           timestamptz,
    updated_at           timestamptz,
    merged_at            timestamptz,
    closed_at            timestamptz,
    head_item            bigint,
    item_repository      text,
    item_issue           bigint,
    phase                text        NOT NULL,  -- merged | closed | draft | awaiting_approval | changes_requested | approved | ready
    phase_since          timestamptz NOT NULL,
    ready_at             timestamptz,
    reconciled_at        timestamptz NOT NULL,
    row_version          bigint      NOT NULL,
    PRIMARY KEY (project_id, repository, number),
    CHECK ((item_repository IS NULL) = (item_issue IS NULL)),
    CHECK (item_issue IS NULL OR item_issue = head_item),
    FOREIGN KEY (project_id, item_repository, item_issue)
        REFERENCES item_dag_nodes (project_id, repository, issue)
        ON DELETE SET NULL (item_repository, item_issue)
);

CREATE INDEX item_dag_pulls_link ON item_dag_pulls (project_id, item_repository, item_issue);
CREATE INDEX item_dag_pulls_head_item ON item_dag_pulls (project_id, head_item);
CREATE INDEX item_dag_pulls_updated ON item_dag_pulls (project_id, updated_at);
