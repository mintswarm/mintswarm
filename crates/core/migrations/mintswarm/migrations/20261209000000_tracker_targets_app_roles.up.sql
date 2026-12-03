-- Tracker targets and App roles (#1174, design #900 §5): the tracking tracker a source tracker
-- sends its work to, and the part each App installation plays for its projects.
--
-- Both columns are nullable and nothing is backfilled: a tracking tracker names no target, and an
-- installation without a role resolves no App role. The target is not a foreign key, since
-- reconcile deletes and writes a project's trackers in one transaction, and has no CHECK, since
-- stored source trackers hold none; the project record checks both when it is built.

ALTER TABLE project_trackers ADD COLUMN target_tracker_key text;
ALTER TABLE installations ADD COLUMN role text
    CONSTRAINT installations_role CHECK (role IN ('bee', 'keeper', 'sign-in'));
