DROP TABLE repo_roles;
DROP TABLE device_logins;
ALTER TABLE sessions
    DROP CONSTRAINT sessions_admitted_organisation,
    DROP CONSTRAINT sessions_github_facts,
    DROP COLUMN admitted_organisation,
    DROP COLUMN github_login,
    DROP COLUMN github_user;
