-- A person's unsent reply for a work item, and the messages people send with or without a reply
-- (#2390, design #926 sections 4.1 and 7.1). Both are written only under the job queue's
-- transaction advisory lock and stamped with the plane's clock the locked transaction keeps.
--
-- `item_drafts` holds at most one draft per person and work item: `identity` is the person's
-- identity, and `reply` the reply as the domain's `Reply` serialises it, unchecked. A sent reply
-- removes the parts it sent, and the work item's deletion deletes its drafts.
--
-- `steer_messages` holds one row per message, its id a UUIDv7 minted by the plane. A message is on
-- an issue, or on a pull request by its repository and number, with the two CHECKs of
-- `interactions`. `run_id` is the live run it is for, NULL when no run was live or it is on a pull
-- request. Its sender is an identity, a tracker login or both, with the client they used.
-- `closed_at` is set when its work item is left with no job before a working call took it in.
-- What delivers a message to a run is not here.
CREATE TABLE item_drafts (
    project_id text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    issue      bigint      NOT NULL CHECK (issue >= 0),
    identity   text        NOT NULL CHECK (identity <> ''),
    reply      jsonb       NOT NULL CHECK (jsonb_typeof(reply) = 'object'),
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (project_id, issue, identity)
);
CREATE INDEX item_drafts_identity ON item_drafts (project_id, identity);

CREATE TABLE steer_messages (
    message_id uuid        PRIMARY KEY,
    project_id text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    issue      bigint      CHECK (issue >= 0),
    repository text,
    pull       bigint      CHECK (pull >= 0),
    run_id     uuid,
    identity   text,
    login      text,
    client     text        NOT NULL
        CHECK (client IN ('ui', 'console-mcp', 'cli', 'tracker', 'check_action')),
    body       text        NOT NULL CHECK (body <> ''),
    created_at timestamptz NOT NULL,
    edited_at  timestamptz,
    closed_at  timestamptz,
    CONSTRAINT steer_messages_issue_or_pull CHECK ((issue IS NULL) = (pull IS NOT NULL)),
    CONSTRAINT steer_messages_repository_with_pull CHECK ((repository IS NULL) = (pull IS NULL)),
    CONSTRAINT steer_messages_sender CHECK (identity IS NOT NULL OR login IS NOT NULL)
);
CREATE INDEX steer_messages_item ON steer_messages (project_id, issue);
