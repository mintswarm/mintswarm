CREATE TABLE state_sync_checkpoint (
    repository text PRIMARY KEY,
    since timestamptz NOT NULL
);
