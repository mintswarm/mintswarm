-- The plane's telemetry sink (#2604): one row per `Telemetry` a runner sent, its metrics
-- export's protobuf bytes as `proto::otlp::metrics_sample` encodes them, with the runner's id,
-- the time the plane received it by the Postgres clock, and the export's latest data-point time.
--
-- The runner id has no foreign key to the runner registry, so the unrecorded `dev-` ids of a
-- development plane are accepted. The table is pruned on every write: that runner's rows older
-- than the window go, its newest row always kept, and every row of each runner whose newest row
-- is older than the expiry goes (docs/architecture/metrics.md, Runner telemetry).
CREATE TABLE runner_telemetry (
    sample_id    uuid        PRIMARY KEY,
    runner_id    text        NOT NULL,
    received_at  timestamptz NOT NULL,
    latest_point timestamptz,
    bytes        bytea       NOT NULL
);
CREATE INDEX runner_telemetry_runner ON runner_telemetry (runner_id, received_at);
