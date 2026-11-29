CREATE TABLE watch_log (
    id uuid PRIMARY KEY,
    at timestamptz NOT NULL,
    kind text NOT NULL,
    repository text,
    item_number bigint,
    actor_login text,
    delivery text UNIQUE,
    envelope bytea NOT NULL,
    payload bytea NOT NULL
);

CREATE INDEX watch_log_kind_id ON watch_log (kind, id);
CREATE INDEX watch_log_repository_id ON watch_log (repository, id);
CREATE INDEX watch_log_at ON watch_log (at);

CREATE TABLE watch_log_meta (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    epoch uuid NOT NULL DEFAULT gen_random_uuid(),
    pruned_through uuid
);

INSERT INTO watch_log_meta DEFAULT VALUES;
