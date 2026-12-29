-- The collaborator permission cache of intake trust (#2461, #911): a person's permission on a
-- project's tracker, read with that tracker's installation token on a miss and fresh for 15
-- minutes. Every plane instance shares it. `core::trust_permissions::store` reads and writes it.
--
-- One entry: the project and tracker it was read on, the login, in ASCII lower case, the
-- permission read, by its snake_case name, a 404 stored as `no_access`, and when it was read. A
-- failed read stores nothing. A tracker's deletion, which reconciliation also does before it
-- writes a changed tracker again, deletes its entries.
CREATE TABLE trust_permissions (
    project_id  text        NOT NULL,
    tracker_key text        NOT NULL,
    login       text        NOT NULL CHECK (login = lower(login)),
    permission  text        NOT NULL,
    read_at     timestamptz NOT NULL,
    CONSTRAINT trust_permissions_pkey PRIMARY KEY (project_id, tracker_key, login),
    CONSTRAINT trust_permissions_tracker FOREIGN KEY (project_id, tracker_key)
        REFERENCES project_trackers (project_id, tracker_key) ON DELETE CASCADE,
    CONSTRAINT trust_permissions_permission
        CHECK (permission IN ('admin', 'maintain', 'write', 'triage', 'read', 'no_access'))
);
