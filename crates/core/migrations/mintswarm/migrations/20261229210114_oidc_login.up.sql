-- The oidc login provider (#681, design #634 sections 5 and 6): the redirect URI of a loopback
-- redirect's pre-session.
--
-- A CLI or console MCP login through an oidc issuer without the device grant stores a
-- pre-session keyed by the hash of its `state`, with the 127.0.0.1 listener URI the client sent.
-- The plane sends the same `redirect_uri` at the code exchange, and a pre-session that has one
-- is never completed in a browser. Every pre-session from before is a browser's or a device
-- link's, so it keeps a null.
ALTER TABLE pre_sessions
    ADD COLUMN redirect_uri text;
