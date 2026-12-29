-- The field-id cache (#1180, design #900 T5): the id of each field-mode field a tracker mapping
-- names, resolved from its name with the tracker's installation token, from an issue's field
-- values or else from the field account's organisation listing. `core::field_ids::store` reads
-- and writes it.
--
-- One entry per project, host, field account and field name, so the trackers of one account that
-- name one mapping share it. The field account is the tracker's `field_account`, or else the owner
-- of its locator, in ASCII lower case. Each entry holds the settings commit of the mapping it was
-- resolved for: a lookup at another commit resolves it again, and a write refused for an unknown
-- id deletes it. An unresolved field stores nothing. The project's deletion deletes its entries.
CREATE TABLE field_ids (
    project_id      text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    host            text        NOT NULL,
    field_account   text        NOT NULL CHECK (field_account = lower(field_account)),
    field_name      text        NOT NULL,
    field_id        bigint      NOT NULL CHECK (field_id > 0),
    settings_commit text        NOT NULL,
    resolved_at     timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT field_ids_pkey PRIMARY KEY (project_id, host, field_account, field_name)
);
