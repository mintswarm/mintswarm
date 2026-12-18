-- The ticket drafts of the Control API's IntakeService (#1884, design #578 section 6): a ticket a
-- client drafts over several calls, before it is filed in the project's tracker repository. A
-- draft is written only under the job queue's transaction advisory lock, in the same transaction
-- as its action record, and stamped with the plane's clock the locked transaction keeps. Its id
-- is a UUIDv7 minted by the plane. Only a project's deletion deletes drafts; nothing prunes them.
--
-- `version` starts at 1 and every update raises it; its decimal text is the draft's etag.
-- `requester` is the identity that created the draft, session:<uuid>, and an update keeps it. The
-- content, from `kind` to `mintswarm_label`, is stored as the client sent it, unchecked, and an
-- update replaces all of it.
--
-- A submit claims the draft before it files the ticket. The claim holds the claimer's identity
-- and request id, the plane's clock when it was taken, the tracker-clock `since` its lookup lists
-- issues from, as text, and the numbers of the issues that claimers it took over from filed.
-- `issue` is the filed issue's number, set exactly when the draft is submitted.
CREATE TABLE ticket_drafts (
    project_id          text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    draft_id            uuid        NOT NULL,
    version             bigint      NOT NULL CHECK (version >= 1),
    state               text        NOT NULL CHECK (state IN ('draft', 'submitting', 'submitted')),
    requester           text        NOT NULL,
    kind                text        NOT NULL,
    title               text        NOT NULL,
    problem             text        NOT NULL,
    suggested_approach  text        NOT NULL,
    non_goals           text        NOT NULL,
    acceptance_criteria text[]      NOT NULL,
    components          text[]      NOT NULL,
    parent              bigint      CHECK (parent >= 0),
    blocked_by          bigint[]    NOT NULL,
    labels              text[]      NOT NULL,
    mintswarm_label     boolean     NOT NULL,
    claim_identity      text,
    claim_request_id    text,
    claimed_at          timestamptz,
    claim_since         text,
    orphans             bigint[],
    issue               bigint      CHECK (issue >= 0),
    created_at          timestamptz NOT NULL,
    updated_at          timestamptz NOT NULL,
    PRIMARY KEY (project_id, draft_id),
    CHECK ((state = 'submitted') = (issue IS NOT NULL)),
    CHECK (num_nulls(claim_identity, claim_request_id, claimed_at, claim_since, orphans) IN (0, 5)),
    CHECK (state <> 'submitting' OR claim_identity IS NOT NULL)
);
