DROP TABLE priority_share;

ALTER TABLE jobs
    DROP CONSTRAINT jobs_priority_value,
    DROP CONSTRAINT jobs_priority_from,
    DROP CONSTRAINT jobs_priority_read,
    DROP COLUMN phase2_ready_at,
    DROP COLUMN priority_read_at,
    DROP COLUMN priority_from,
    DROP COLUMN priority_value,
    DROP COLUMN priority_source,
    DROP COLUMN priority_own;
