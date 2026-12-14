-- The action records of the Control API's committed writes (#1820, design #577 section 6): one
-- row for each AcknowledgeDirective that granted a lease and each ReleaseDirective that failed
-- its job, written in the same transaction as that effect, under the job queue's lock. A row
-- holds the caller's identity (the holder, session:<uuid>), the client it named in
-- x-mintswarm-client or NULL, its request id, the RPC's full method name, the target job's id,
-- the plane's clock when it was recorded and the encoded protobuf answer. A request id the same
-- identity sends again for the same RPC and target within 24 hours of recorded_at gets that
-- answer back. Refused, repeated and replayed calls record nothing, and nothing is pruned.
CREATE TABLE actions (
    id          bigint      GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    identity    text        NOT NULL,
    client      text,
    request_id  text        NOT NULL,
    rpc         text        NOT NULL,
    target      text        NOT NULL,
    recorded_at timestamptz NOT NULL,
    answer      bytea       NOT NULL
);

-- The replay lookup's key and time. It is not unique: the lookup and the insert run under the
-- job queue's lock, which serialises them, and a key reused after its 24 hours records anew.
CREATE INDEX actions_replay ON actions (identity, rpc, target, request_id, recorded_at);
