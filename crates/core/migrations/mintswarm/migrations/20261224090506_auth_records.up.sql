-- The plane's auth records (#657, design #634 section 5): identities, their login bindings,
-- sessions, pre-sessions, host confirmations, accepted ownership states, GitHub links and the
-- user action records of the GitHub writes the plane makes as a person. `core::auth_store` reads
-- and writes them in the caller's `PgTx`.
--
-- A session token, a pre-session's key and a host confirmation's code are held only as their
-- SHA-256, a 32-byte `bytea`; the values themselves are never stored. The auth.v1 names of
-- `sessions.client_kind`, `github_links.state` and `user_actions.action_kind` are text with no
-- CHECK: the store parses them with the generated `from_str_name` on write and on read, so a new
-- enum value needs no migration. The CHECKs below list only the domain's own enums. Durations
-- are whole microseconds, the precision of `timestamptz`.

-- A person's identity in the plane.
CREATE TABLE identities (
    id           text        PRIMARY KEY,
    display_name text        NOT NULL,
    created_at   timestamptz NOT NULL,
    disabled     boolean     NOT NULL
);

-- A login provider's stable subject bound to an identity: one binding per provider and subject.
CREATE TABLE login_bindings (
    provider text NOT NULL,
    subject  text NOT NULL,
    identity text NOT NULL REFERENCES identities (id),
    CONSTRAINT login_bindings_pkey PRIMARY KEY (provider, subject)
);

-- A signed-in session of an identity, found by the SHA-256 of its token: one session per token
-- hash. `idle_limit_us` is the idle limit in microseconds.
CREATE TABLE sessions (
    id              text        PRIMARY KEY,
    token_hash      bytea       NOT NULL CHECK (octet_length(token_hash) = 32),
    identity        text        NOT NULL REFERENCES identities (id),
    provider        text        NOT NULL,
    client_kind     text        NOT NULL,
    host            text,
    created_at      timestamptz NOT NULL,
    last_seen       timestamptz NOT NULL,
    idle_limit_us   bigint      NOT NULL CHECK (idle_limit_us > 0),
    absolute_expiry timestamptz NOT NULL,
    revoked_at      timestamptz,
    login_fresh_at  timestamptz,
    admin_window_at timestamptz,
    admin_purpose   text,
    admitted_at     timestamptz,
    interactive     boolean     NOT NULL,
    CONSTRAINT sessions_token_hash_key UNIQUE (token_hash)
);

-- The server-side state of one browser flow, keyed by the SHA-256 of its key, single-use and
-- short-lived. Its flow values are kept as given, and the store never shows them.
CREATE TABLE pre_sessions (
    cookie_hash   bytea       PRIMARY KEY CHECK (octet_length(cookie_hash) = 32),
    purpose       text        NOT NULL
        CHECK (purpose IN ('login', 'link', 'fresh_sign_in', 'device_fallback')),
    state         text,
    pkce_verifier text,
    nonce         text,
    return_to     text,
    session       text        REFERENCES sessions (id),
    created_at    timestamptz NOT NULL,
    used_at       timestamptz
);

-- A one-time code a host operator confirms an administration action with, keyed by the SHA-256
-- of the code and bound to a session and a purpose; single-use, valid until `expires_at`.
CREATE TABLE host_confirmations (
    code_hash  bytea       PRIMARY KEY CHECK (octet_length(code_hash) = 32),
    session    text        NOT NULL REFERENCES sessions (id),
    purpose    text        NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    used_at    timestamptz
);

-- The accepted ownership state of one branch of a project's repository: one per project and
-- branch. `origin_operator` is set for an onboarding origin and `origin_by` for an "accept
-- owners" origin, never both.
CREATE TABLE accepted_states (
    project         text    NOT NULL REFERENCES projects (project_id),
    branch          text    NOT NULL CHECK (branch IN ('default', 'settings')),
    commit_id       text    NOT NULL,
    origin_kind     text    NOT NULL CHECK (origin_kind IN ('onboarding', 'accept_owners')),
    origin_operator text,
    origin_by       text    REFERENCES identities (id),
    policy_changes  text    NOT NULL CHECK (policy_changes IN ('github', 'reviewed')),
    bypass_by_owner boolean NOT NULL,
    drift           text,
    PRIMARY KEY (project, branch),
    CHECK (
        (origin_kind = 'onboarding' AND origin_operator IS NOT NULL AND origin_by IS NULL)
        OR (origin_kind = 'accept_owners' AND origin_by IS NOT NULL AND origin_operator IS NULL)
    )
);

-- An identity's link to a GitHub account: at most one link per identity, and a GitHub user id
-- linked to at most one identity per tenant. The caller passes the tenant in. `token_ref` names
-- the link's token entry in the store of secrets; the tokens are never held here.
CREATE TABLE github_links (
    identity      text        NOT NULL REFERENCES identities (id),
    tenant        text        NOT NULL,
    github_user   bigint      NOT NULL,
    login         text        NOT NULL,
    app_id        bigint      NOT NULL CHECK (app_id >= 0),
    token_ref     text        NOT NULL,
    authorised_at timestamptz NOT NULL,
    state         text        NOT NULL,
    CONSTRAINT github_links_pkey PRIMARY KEY (identity),
    CONSTRAINT github_links_tenant_github_user_key UNIQUE (tenant, github_user)
);

-- One GitHub write the plane makes as a person through their GitHub link: an audit and
-- correlation record, distinct from the Control API's `actions`.
CREATE TABLE user_actions (
    id               text        PRIMARY KEY,
    identity         text        NOT NULL REFERENCES identities (id),
    session          text        NOT NULL REFERENCES sessions (id),
    github_user      bigint      NOT NULL,
    action_kind      text        NOT NULL,
    target           text        NOT NULL,
    requested_at     timestamptz NOT NULL,
    outcome          text        NOT NULL
        CHECK (outcome IN ('started', 'done', 'refused', 'failed')),
    github_object_id text,
    echo_delivery_id text
);
