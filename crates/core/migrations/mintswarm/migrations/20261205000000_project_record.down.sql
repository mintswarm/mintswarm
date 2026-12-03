-- Each project's old columns are filled from its first code repository by repo key; a project
-- with no repository, or whose first repository names no installation, fails SET NOT NULL.
UPDATE projects
    SET repo = first.repository, host = first.host, installation_id = first.installation_id
    FROM (SELECT DISTINCT ON (project_id) project_id, repository, host, installation_id
          FROM project_repositories
          ORDER BY project_id, repo_key) AS first
    WHERE first.project_id = projects.project_id;
ALTER TABLE projects ALTER COLUMN repo SET NOT NULL;
ALTER TABLE projects ALTER COLUMN host SET NOT NULL;
ALTER TABLE projects ALTER COLUMN installation_id SET NOT NULL;

DROP TABLE project_locations;
DROP TABLE project_trackers;
DROP TABLE project_repositories;
DROP TABLE installations;

ALTER TABLE projects DROP CONSTRAINT projects_mode;
ALTER TABLE projects DROP COLUMN mode;
ALTER TABLE projects DROP CONSTRAINT projects_owner;
ALTER TABLE projects DROP COLUMN owner_id;
ALTER TABLE projects DROP COLUMN owner_kind;
ALTER TABLE projects DROP COLUMN name;
ALTER TABLE projects DROP COLUMN decision_tracker;
