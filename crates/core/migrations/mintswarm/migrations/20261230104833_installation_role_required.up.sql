-- Every installation names its App role (#1185, design #900 §5.2): the check
-- `installations_role_required` keeps `installations.role` from being null. It is a check, not
-- `SET NOT NULL`, which the interim narrowing rule refuses on a table an earlier run created. A
-- database that still holds an installation without a role is refused, naming each such
-- installation as `host/installation_id`, and the transaction leaves the schema as it was: name a
-- role on each in mintswarm.yaml and reconcile it with the build before this one.
DO $$
DECLARE
    missing text;
BEGIN
    SELECT string_agg(host || '/' || installation_id::text, ', ' ORDER BY host, installation_id)
    INTO missing
    FROM installations
    WHERE role IS NULL;
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'installations without an App role: %; name a role on each in mintswarm.yaml and reconcile before this migration', missing;
    END IF;
END
$$;

ALTER TABLE installations
    ADD CONSTRAINT installations_role_required CHECK (role IS NOT NULL);
