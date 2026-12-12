-- The store before 20261212141759_item_dag_issue_type reads only design, plan and implementation
-- in kind: a goal or idea row goes back to kind NULL, as it was written before.
UPDATE item_dag_nodes SET kind = NULL WHERE kind IN ('goal', 'idea');

ALTER TABLE item_dag_nodes DROP COLUMN issue_type;
