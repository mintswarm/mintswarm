-- The plane's facts table (#545, #2494): one row per one-record OTLP export request, its
-- protobuf bytes as `proto::otlp` encodes them, with the record's signal, the item it names in
-- `<host>/<owner>/<repo>#<number>` form and the SHA-256 of the bytes. Each exact copy is stored
-- once, by its hash; a copy that differs in any byte gets a row of its own.
--
-- Both tables are append-only and kept apart from the job log: no retention, pruning or update
-- touches them, and the job log's head and retention never read them.
CREATE TABLE facts (
    feed_id uuid  PRIMARY KEY,
    signal  text  NOT NULL CHECK (signal IN ('span', 'log')),
    item    text  NOT NULL,
    sha256  bytea NOT NULL CHECK (octet_length(sha256) = 32),
    bytes   bytea NOT NULL
);
CREATE UNIQUE INDEX facts_sha256 ON facts (sha256);
CREATE INDEX facts_item ON facts (item, feed_id);

-- The one row every facts append locks: the newest feed_id ever given, null before the first,
-- so feed_id order is commit order. Its lock comes after every other lock of the transaction
-- but the job log's head (docs/architecture/job-log.md, Sequencing).
CREATE TABLE facts_head (
    singleton boolean PRIMARY KEY DEFAULT true,
    feed_id   uuid,
    CONSTRAINT facts_head_singleton CHECK (singleton)
);
INSERT INTO facts_head (singleton, feed_id) VALUES (true, NULL);
