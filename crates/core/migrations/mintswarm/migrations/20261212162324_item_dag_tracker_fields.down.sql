DROP INDEX item_dag_nodes_msw_state;
DROP INDEX item_dag_nodes_tracker_updated;

ALTER TABLE item_dag_nodes
    DROP COLUMN title,
    DROP COLUMN short_title,
    DROP COLUMN msw_state,
    DROP COLUMN msw_state_since,
    DROP COLUMN assignees,
    DROP COLUMN waiting_since,
    DROP COLUMN tracker_updated_at,
    DROP COLUMN tracker_closed_at;
