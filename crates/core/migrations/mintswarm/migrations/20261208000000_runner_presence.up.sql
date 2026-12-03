-- Runner presence for the assigner pass (#805): the project a runner registered to and whether
-- it takes work or only watches, written on its Hello.
ALTER TABLE runners ADD COLUMN project_id text REFERENCES projects (project_id);
ALTER TABLE runners ADD COLUMN mode text NOT NULL DEFAULT 'worker'
    CHECK (mode IN ('worker', 'observer'));
