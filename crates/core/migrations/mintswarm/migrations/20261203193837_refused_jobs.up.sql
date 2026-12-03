-- Refused jobs (#1190): when a never-retry failure refused the job, which is never retried after.
ALTER TABLE jobs ADD COLUMN refused_at timestamptz;
