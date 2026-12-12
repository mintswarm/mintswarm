-- The raw issue type on work-item DAG rows (#1644, design #578). issue_type holds, on a full row,
-- GitHub's type name as spelt in issue-types mode, or in labels mode the lower-case tracker.kinds
-- key (design, plan, implementation, goal or idea) whose label the issue carries; NULL when the
-- issue is untyped, on a stub and after demotion. kind is now the node kind derived from it in the
-- same write, and takes goal and idea beside design, plan and implementation. Rows written before
-- this migration get issue_type, and a goal or idea kind, at their next reconcile or sweep.
ALTER TABLE item_dag_nodes ADD COLUMN issue_type text;
