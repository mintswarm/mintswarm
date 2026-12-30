-- The plane's running totals (#2601): one row per series of one plane instance, its cumulative
-- counter value or histogram bucket counts and sum since the instance started, keyed by the
-- instance's `service.instance.id`, the metric name and the label set. Each instance's flush
-- writes only its own rows, as absolute values, and deletes other instances' series whose last
-- flush is older than the expiry. The bucket bounds live in code, not here.
--
-- The flush is one statement in a transaction of its own, and takes no other plane lock.
CREATE TABLE totals (
    instance_id uuid             NOT NULL,
    started_at  timestamptz      NOT NULL,
    name        text             NOT NULL,
    labels      jsonb            NOT NULL CHECK (jsonb_typeof(labels) = 'object'),
    kind        text             NOT NULL CHECK (kind IN ('counter', 'histogram')),
    -- The counter's value, or the histogram's count.
    value       bigint           NOT NULL CHECK (value >= 0),
    counts      bigint[],
    sum         double precision,
    last_flush  timestamptz      NOT NULL,
    PRIMARY KEY (instance_id, name, labels),
    CONSTRAINT totals_kind_columns CHECK (
        (kind = 'counter' AND counts IS NULL AND sum IS NULL)
        OR (kind = 'histogram' AND counts IS NOT NULL AND sum IS NOT NULL)
    )
);
CREATE INDEX totals_last_flush ON totals (last_flush);
