-- When the assigner first found the home runner of a bound job's run away (#1947): not live, or
-- live but paused, draining, of another project or without what the job needs. NULL means the
-- job holds no stamp. The pass stamps a ready bound job at the plane's clock and clears the
-- stamp once the home fits again or the run has no standing home, ready or not, so the
-- affinity grace always measures the current absence. A home held back only by its throttle
-- or its budget, like a busy one, is never away.
ALTER TABLE jobs ADD COLUMN home_away_since timestamptz;
