-- Echo linking (#679, design #634 sections 11.2 and 11.3): what a user action record needs so
-- that ingest can match the webhook delivery that echoes its write. `core::auth_store::actions`
-- reads and writes them.
--
-- `project` is the project whose request made the write: a record matches only that project's
-- deliveries, and a record without one, written before this migration, never matches. `value`
-- is what the echo names of the write: a label's name, a field's `<name>=<option>` (or
-- `<name>=` for a clear), a labels-mode field's option label, or a review's commit; null for
-- every other write. `echo_object_id` is the GitHub object id of the echo whose delivery claimed
-- the record, so that another copy of that object links to it and claims no other record.
--
-- The index on `(project, github_user, requested_at)` serves the window rules, the one on
-- `github_object_id` the match by object id, and the unique one on `echo_delivery_id` the own
-- claim and the rule that one delivery claims at most one record.
ALTER TABLE user_actions
    ADD COLUMN project        text,
    ADD COLUMN value          text,
    ADD COLUMN echo_object_id text;
CREATE INDEX user_actions_project_user_requested
    ON user_actions (project, github_user, requested_at);
CREATE INDEX user_actions_github_object_id
    ON user_actions (github_object_id) WHERE github_object_id IS NOT NULL;
CREATE UNIQUE INDEX user_actions_echo_delivery_id
    ON user_actions (echo_delivery_id) WHERE echo_delivery_id IS NOT NULL;
