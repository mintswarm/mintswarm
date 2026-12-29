-- The permission an admitted work-item DAG row was admitted by (#2462, #911): on a full row, the
-- role on the tracker of the setter whose trusted label made the issue eligible by the trust
-- permission, at the judgement judged_with records. It is NULL when the author list or one of
-- mintswarm's own Apps made the issue eligible, when that judgement admitted no one by
-- permission, on a stub, and after a demotion. Rows written before this migration get it at
-- their next reconcile.
ALTER TABLE item_dag_nodes
    ADD COLUMN admitted_permission text
        CONSTRAINT item_dag_nodes_admitted_permission
        CHECK (admitted_permission IN ('admin', 'maintain', 'write'));
