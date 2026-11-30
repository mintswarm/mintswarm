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
