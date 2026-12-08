-- CLA records (#1433, design #1418): the CLA signatures found on a project's pull requests, and
-- the time the plane first saw each commit of a pull request. Both are insert-only: a row is
-- never changed once written, except a signature's evidence_url, set once from null when the
-- evidence comment is posted. The operations keep this, not the schema.
CREATE TABLE cla_signature (
    project_id   text        NOT NULL,
    host         text        NOT NULL,
    user_id      bigint      NOT NULL,
    login        text        NOT NULL,
    cla_version  text        NOT NULL,
    source       text        NOT NULL,
    repository   text        NOT NULL,
    pr_number    bigint      NOT NULL,
    comment_id   bigint,
    url          text        NOT NULL,
    body_sha256  text        NOT NULL,
    editor_login text        NOT NULL,
    edited_at    timestamptz NOT NULL,
    recorded_at  timestamptz NOT NULL,
    evidence_url text,
    PRIMARY KEY (project_id, host, user_id, cla_version)
);

CREATE TABLE cla_commit (
    project_id    text        NOT NULL,
    repository    text        NOT NULL,
    pr_number     bigint      NOT NULL,
    commit_sha    text        NOT NULL,
    first_seen_at timestamptz NOT NULL,
    PRIMARY KEY (project_id, repository, pr_number, commit_sha)
);
