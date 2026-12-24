-- The token login provider's static login tokens (#658, design #634 section 6): one row per
-- token, named uniquely across the installation, created, revoked and removed by the
-- `mintswarm-server login-tokens` host commands. `core::auth_store::login_tokens` reads and
-- writes them in the caller's `PgTx`, and the session check reads a session's token at every
-- request, so a revoked, expired or removed token ends its sessions at their next request.
--
-- A token is held only as its SHA-256, a 32-byte `bytea`; the value itself is never stored.
-- `name` is the subject of the token's login binding.
CREATE TABLE login_tokens (
    name       text        NOT NULL CHECK (name <> ''),
    provider   text        NOT NULL,
    token_hash bytea       NOT NULL CHECK (octet_length(token_hash) = 32),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    CONSTRAINT login_tokens_pkey PRIMARY KEY (name),
    CONSTRAINT login_tokens_token_hash_key UNIQUE (token_hash),
    CHECK (expires_at > created_at)
);
