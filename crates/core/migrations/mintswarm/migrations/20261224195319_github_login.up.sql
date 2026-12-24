-- The github login provider (#660, design #634 sections 6 and 7.2): the admission facts of a
-- github session, the device logins in progress and the RepoRole cache.
--
-- A github session keeps the GitHub numeric user id and login it signed in as, and the
-- organisation whose membership admitted it, so that the session check can check admission
-- again at each request once the user token is gone. The user and the login are set together,
-- and an organisation needs a user.
ALTER TABLE sessions
    ADD COLUMN github_user           bigint,
    ADD COLUMN github_login          text,
    ADD COLUMN admitted_organisation text,
    ADD CONSTRAINT sessions_github_facts
        CHECK ((github_user IS NULL) = (github_login IS NULL)),
    ADD CONSTRAINT sessions_admitted_organisation
        CHECK (admitted_organisation IS NULL OR github_user IS NOT NULL);

-- One device-flow login in progress, from BeginLogin until it is granted, refused or expires.
-- It is found by the SHA-256 of the handle the client polls with, and holds GitHub's device
-- code only sealed, under a key derived from that handle, so the database alone never reveals
-- the code. `core::auth_store::device_logins` reads and writes it.
CREATE TABLE device_logins (
    handle_hash  bytea       PRIMARY KEY CHECK (octet_length(handle_hash) = 32),
    provider     text        NOT NULL,
    client_kind  text        NOT NULL,
    host         text,
    sealed_code  bytea       NOT NULL,
    nonce        bytea       NOT NULL CHECK (octet_length(nonce) = 24),
    interval_us  bigint      NOT NULL CHECK (interval_us > 0),
    next_poll_at timestamptz NOT NULL,
    expires_at   timestamptz NOT NULL,
    created_at   timestamptz NOT NULL
);

-- The RepoRole cache: a GitHub user's role on a served repository, read with the keeper's
-- limited installation token on a miss, fresh for a short time from `read_at`, and deleted per
-- entry when the plane learns of a role change. Every plane instance shares it.
-- `core::auth_store::repo_roles` reads and writes it.
CREATE TABLE repo_roles (
    repository  text        NOT NULL CHECK (repository = lower(repository)),
    github_user bigint      NOT NULL,
    role        text        NOT NULL,
    read_at     timestamptz NOT NULL,
    CONSTRAINT repo_roles_pkey PRIMARY KEY (repository, github_user)
);
