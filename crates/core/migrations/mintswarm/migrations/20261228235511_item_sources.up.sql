-- The source items tracking items name (#1198, design #900): one row per tracking item of the
-- work-item DAG and source item its body names, by a Source line or as its sole source
-- reference, in a source tracker whose target is the item's tracker. `reconcile` adds the rows
-- in the transaction that writes the item's full row, and never removes one: a later body that
-- no longer names the source leaves it. The item row's deletion deletes them.
--
-- The source repository is `owner/name` in ASCII lower case, as `item_dag_nodes.repository` is.
CREATE TABLE item_sources (
    project_id        text   NOT NULL,
    repository        text   NOT NULL,
    issue             bigint NOT NULL,
    source_repository text   NOT NULL CHECK (source_repository = lower(source_repository)),
    source_issue      bigint NOT NULL,
    CONSTRAINT item_sources_pkey
        PRIMARY KEY (project_id, repository, issue, source_repository, source_issue),
    CONSTRAINT item_sources_item FOREIGN KEY (project_id, repository, issue)
        REFERENCES item_dag_nodes (project_id, repository, issue) ON DELETE CASCADE
);
