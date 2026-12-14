-- A repository's required CI checks (#1769): the check names its project setup lists under
-- required_ci, which the keeper's merge guard requires from github-actions. NULL when the setup
-- lists none of its own, which the domain reads as its default; an empty array when it lists
-- none at all. Rows written before this migration read NULL until their next reconcile.
ALTER TABLE project_repositories ADD COLUMN required_ci text[];
