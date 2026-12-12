-- The tracker fields on work-item DAG rows (#1645, design #578). A full row holds the issue's
-- title, its short_title and msw_state as the tracker.short_title and tracker.state roles read
-- them, its assignees (a jsonb array of {login, bot}), and the tracker's update and close times;
-- msw_state_since and waiting_since are the plane's own stamps of when msw_state last changed and
-- since when a person has been assigned. Every column is NULL on a stub and cleared on demotion.
-- Rows written before this migration get these columns and stamps at their next reconcile or
-- sweep.
ALTER TABLE item_dag_nodes
    ADD COLUMN title text,
    ADD COLUMN short_title text,
    ADD COLUMN msw_state text,
    ADD COLUMN msw_state_since timestamptz,
    ADD COLUMN assignees jsonb,
    ADD COLUMN waiting_since timestamptz,
    ADD COLUMN tracker_updated_at timestamptz,
    ADD COLUMN tracker_closed_at timestamptz;

CREATE INDEX item_dag_nodes_tracker_updated
    ON item_dag_nodes (project_id, repository, tracker_updated_at DESC, issue);

CREATE INDEX item_dag_nodes_msw_state ON item_dag_nodes (project_id, msw_state);
