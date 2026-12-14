-- The approved shape's push-time record (#641): one row per pushed head of a job branch, keyed by
-- the project, its code repository (owner/name, lower-cased), the branch and the head. A runner
-- reports each push with the head the branch was at before it and whether the new head kept that
-- head's shape, compared by a literal git range-diff; a report of the same head again replaces
-- the row. The keeper reads the chain of kept heads back from a pull request's head.
CREATE TABLE pull_head_shapes (
    project_id    text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    repository    text        NOT NULL CHECK (repository = lower(repository)),
    branch        text        NOT NULL,
    head          text        NOT NULL,
    previous_head text        NOT NULL,
    shape_kept    boolean     NOT NULL,
    reported_at   timestamptz NOT NULL,
    PRIMARY KEY (project_id, repository, branch, head)
);
