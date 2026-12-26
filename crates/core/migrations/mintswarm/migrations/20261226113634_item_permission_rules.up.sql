-- Item rules (#1869, #630 design §10): the shell rules a person adds by answering a permission
-- request, kept for one agent of one work item. A rule holds a prefix or exact matcher, or the
-- sha256 of one raw command, never a request's text, and a deny holds the person's message.
--
-- A rule belongs to the item's pins row: deleting it, by clearing the pins or deleting the item,
-- ends its rules, so an item pinned again after a clear starts with none. A repin updates the row
-- in place and keeps the rules, which then answer under the new policy. A revoked
-- rule stays, with who revoked it and when, and answers nothing. `rule_id` is a UUIDv7 minted
-- after the newest stored one under the queue's lock, and `created_at` the locked clock.
CREATE TABLE item_permission_rules (
    rule_id        uuid        PRIMARY KEY,
    work_item_id   bigint      NOT NULL
        REFERENCES work_item_pins (work_item_id) ON DELETE CASCADE,
    agent          text        NOT NULL,
    capability     text        NOT NULL CHECK (capability = 'shell'),
    kind           text        NOT NULL CHECK (kind IN ('prefix', 'exact', 'raw')),
    matcher        text,
    digest         text        CHECK (digest ~ '^[0-9a-f]{64}$'),
    effect         text        NOT NULL CHECK (effect IN ('allow', 'deny')),
    message        text,
    interaction_id uuid        NOT NULL
        REFERENCES interactions (interaction_id) ON DELETE CASCADE,
    identity       text,
    login          text,
    created_at     timestamptz NOT NULL,
    revoked_at     timestamptz,
    revoked_login  text,
    CONSTRAINT item_permission_rules_target CHECK ((matcher IS NULL) <> (digest IS NULL)),
    CONSTRAINT item_permission_rules_raw CHECK ((kind = 'raw') = (digest IS NOT NULL)),
    CONSTRAINT item_permission_rules_message CHECK (message IS NULL OR effect = 'deny')
);
CREATE INDEX item_permission_rules_live ON item_permission_rules (work_item_id, agent)
    WHERE revoked_at IS NULL;
