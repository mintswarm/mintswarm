-- The HTTP edge (#661, design #634 sections 7.1 and 8.1): the login provider of a pre-session,
-- and what a web device login shows its browser.
--
-- A pre-session names the login provider whose admission its callback applies, so that the
-- callback never takes the provider from the request. The pre-sessions left from before are
-- single-use, at most 10 minutes old and written by nothing before this migration, so they are
-- deleted rather than given a provider.
--
-- A device login the HTTP edge starts for the web device fallback keeps the user code and the
-- verification URL GitHub gave, which the edge's poll route shows the browser until GitHub
-- grants. A device login of the CLI or the console MCP returns them at once and keeps neither.
DELETE FROM pre_sessions;
ALTER TABLE pre_sessions
    ADD COLUMN provider text NOT NULL;
ALTER TABLE device_logins
    ADD COLUMN user_code        text,
    ADD COLUMN verification_uri text,
    ADD CONSTRAINT device_logins_shown
        CHECK ((user_code IS NULL) = (verification_uri IS NULL));
