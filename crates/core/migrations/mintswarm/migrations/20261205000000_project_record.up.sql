-- The project record (#909, design #892 §4.7): a project's own columns on projects, and its
-- installations, code repositories, trackers and locations in tables of their own. projects is
-- altered in place, since jobs and item_dag_nodes reference it.
--
-- The old repo, host and installation_id columns are kept, nullable and empty, and nothing
-- writes them: the interim narrowing rule refuses dropping a column an applied migration
-- created, so dropping them waits for migration floors.

ALTER TABLE projects ADD COLUMN name text;
UPDATE projects SET name = project_id;
ALTER TABLE projects ALTER COLUMN name SET NOT NULL;
ALTER TABLE projects ADD COLUMN owner_kind text;
ALTER TABLE projects ADD COLUMN owner_id bigint;
ALTER TABLE projects ADD CONSTRAINT projects_owner
    CHECK ((owner_kind IS NULL) = (owner_id IS NULL)
           AND owner_kind IN ('person', 'organisation'));
ALTER TABLE projects ADD COLUMN mode text NOT NULL DEFAULT 'observed';
ALTER TABLE projects ADD CONSTRAINT projects_mode
    CHECK (mode IN ('observed', 'owned', 'released'));
ALTER TABLE projects ADD COLUMN decision_tracker text;

-- A hosting App installation on one account, plane-wide: the projects' repositories, trackers
-- and locations name it by host and id. It holds no key material.
CREATE TABLE installations (
    host            text   NOT NULL,
    installation_id bigint NOT NULL,
    account         text   NOT NULL,
    PRIMARY KEY (host, installation_id)
);

-- A project's code repositories; a repository belongs to one project, compared in ASCII lower
-- case. work_branch is null only on a row carried over from the old projects columns.
CREATE TABLE project_repositories (
    project_id      text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    repo_key        text   NOT NULL,
    host            text   NOT NULL,
    repository      text   NOT NULL,
    installation_id bigint,
    work_branch     text,
    PRIMARY KEY (project_id, repo_key)
);
CREATE UNIQUE INDEX project_repositories_repository
    ON project_repositories (host, lower(repository));

-- A project's trackers; a tracker locator belongs to one project per kind, compared in ASCII
-- lower case.
CREATE TABLE project_trackers (
    project_id      text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    tracker_key     text   NOT NULL,
    kind            text   NOT NULL,
    locator         text   NOT NULL,
    field_account   text,
    installation_id bigint,
    role            text   NOT NULL,
    mapping         text   NOT NULL,
    PRIMARY KEY (project_id, tracker_key),
    CONSTRAINT project_trackers_role CHECK (role IN ('tracking', 'source'))
);
CREATE UNIQUE INDEX project_trackers_locator ON project_trackers (kind, lower(locator));

-- A project's factory definitions and settings locations and its memory store, one row of each
-- kind. A location has a path and no backend; the memory store has a backend and no path, and
-- its ref is its branch.
CREATE TABLE project_locations (
    project_id      text   NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    kind            text   NOT NULL,
    host            text   NOT NULL,
    repository      text   NOT NULL,
    installation_id bigint,
    ref             text   NOT NULL,
    path            text,
    backend         text,
    PRIMARY KEY (project_id, kind),
    CONSTRAINT project_locations_kind CHECK (kind IN ('definitions', 'settings', 'memories')),
    CONSTRAINT project_locations_backend
        CHECK ((kind = 'memories') = (backend IS NOT NULL)
               AND (kind = 'memories') = (path IS NULL))
);

-- Each project's one repository becomes its first code repository, keyed <owner>--<name>.
INSERT INTO project_repositories (project_id, repo_key, host, repository, installation_id)
    SELECT project_id, replace(repo, '/', '--'), host, repo, installation_id FROM projects;

ALTER TABLE projects ALTER COLUMN repo DROP NOT NULL;
ALTER TABLE projects ALTER COLUMN host DROP NOT NULL;
ALTER TABLE projects ALTER COLUMN installation_id DROP NOT NULL;
UPDATE projects SET repo = NULL, host = NULL, installation_id = NULL;
