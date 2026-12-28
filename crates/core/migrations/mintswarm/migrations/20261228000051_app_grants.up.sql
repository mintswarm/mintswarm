-- The granted permissions of the envoy's installations (#670, design #634 section 9 input 6),
-- read with a person's user token on a miss and cached per installation for the availability
-- evaluator. Every plane instance shares them. `core::auth_store::app_grants` reads and writes
-- them.
--
-- One envoy installation: its App id, whether it is suspended, the permissions it was granted,
-- by name and level, and when it was read.
CREATE TABLE app_grants (
    installation_id bigint      PRIMARY KEY,
    app_id          bigint      NOT NULL,
    suspended       boolean     NOT NULL,
    permissions     jsonb       NOT NULL CHECK (jsonb_typeof(permissions) = 'object'),
    read_at         timestamptz NOT NULL
);

-- A repository seen in an envoy installation, in ASCII lower case, and when a fill last read it
-- there. A repository no fresh row holds is read again.
CREATE TABLE app_grant_repositories (
    installation_id bigint      NOT NULL REFERENCES app_grants (installation_id) ON DELETE CASCADE,
    repository      text        NOT NULL CHECK (repository = lower(repository)),
    read_at         timestamptz NOT NULL,
    CONSTRAINT app_grant_repositories_pkey PRIMARY KEY (installation_id, repository)
);

CREATE INDEX app_grant_repositories_repository ON app_grant_repositories (repository);

-- The drop epoch: one row, raised by every drop before it deletes, under its row lock, so a fill
-- that noted an older epoch before it read GitHub stores nothing.
CREATE TABLE app_grant_epoch (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    epoch     bigint  NOT NULL
);

INSERT INTO app_grant_epoch (singleton, epoch) VALUES (true, 0);
