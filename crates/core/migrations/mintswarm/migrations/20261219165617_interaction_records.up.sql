-- The permanent records of interactions (#1992). An interaction job is deleted when it ends, so
-- what a person was shown and how it ended are kept here, as long as their project.
--
-- `asks` holds one row per request a running attempt made of a person, `interactions` one per
-- interaction job of every kind but capacity, written with the job, and `interaction_outcomes` one
-- per ended interaction, written in the transaction that deletes the job. An interaction is open
-- while its job exists; no table says so. `asks.job_id` and `interactions.job_id` have no foreign
-- key, since their jobs go first. `interactions.assigned_logins` are the tracker logins the
-- interaction assigns, and `closed_at` is when an assumption could no longer be overruled.

CREATE TABLE asks (
    ask_id     uuid        PRIMARY KEY,
    project_id text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    issue      bigint      NOT NULL,
    kind       text        NOT NULL,
    job_id     bigint      NOT NULL,
    attempt_id text        NOT NULL,
    request_id uuid        NOT NULL,
    agent      text        NOT NULL,
    request    jsonb       NOT NULL,
    asked_at   timestamptz NOT NULL,
    UNIQUE (job_id, request_id)
);

CREATE TABLE interactions (
    interaction_id  uuid        PRIMARY KEY,
    project_id      text        NOT NULL REFERENCES projects (project_id) ON DELETE CASCADE,
    issue           bigint,
    repository      text,
    pull            bigint,
    kind            text        NOT NULL,
    job_id          bigint      NOT NULL UNIQUE,
    run_id          uuid,
    call_path       text,
    ask_id          uuid        REFERENCES asks (ask_id) ON DELETE CASCADE,
    question_id     text,
    subject         jsonb       NOT NULL,
    assigned_logins text[]      NOT NULL DEFAULT '{}',
    deadline_at     timestamptz,
    opened_at       timestamptz NOT NULL,
    closed_at       timestamptz,
    CONSTRAINT interactions_issue_or_pull CHECK ((issue IS NULL) = (pull IS NOT NULL)),
    CONSTRAINT interactions_repository_with_pull CHECK ((repository IS NULL) = (pull IS NULL))
);
CREATE INDEX interactions_ask ON interactions (ask_id);
CREATE INDEX interactions_item ON interactions (project_id, issue);

CREATE TABLE interaction_outcomes (
    interaction_id uuid        PRIMARY KEY REFERENCES interactions (interaction_id) ON DELETE CASCADE,
    ending         text        NOT NULL
        CHECK (ending IN ('answered', 'deadline', 'observed', 'closed', 'withdrawn')),
    outcome        text,
    answer         jsonb       NOT NULL,
    reason         text,
    identity       text,
    login          text,
    client         text
        CHECK (client IN ('ui', 'console-mcp', 'cli', 'tracker', 'check_action')),
    source_url     text,
    at             timestamptz NOT NULL,
    CONSTRAINT interaction_outcomes_reason
        CHECK (ending NOT IN ('deadline', 'withdrawn') OR coalesce(reason, '') <> '')
);

-- A record for each live interaction job but capacity, with its work item's project and issue. The
-- ids are UUIDv7 values in the order of the jobs: they share this migration's millisecond, and the
-- row number sits above the random bits. The kinds that assign the item's owner list the one
-- `item_dag_nodes` holds for the issue in the project's tracker repository. An escalation's subject
-- gets the cause its payload holds, a JSON null included.
INSERT INTO interactions
    (interaction_id, project_id, issue, kind, job_id, subject, assigned_logins, opened_at)
SELECT (lpad(to_hex((extract(epoch FROM now()) * 1000)::bigint), 12, '0') || '7000' || '8'
        || lpad(to_hex(row_number() OVER (ORDER BY j.id)), 8, '0')
        || substr(md5(gen_random_uuid()::text), 1, 7))::uuid,
       w.project_id, w.issue, j.kind, j.id,
       CASE WHEN j.kind = 'INTERACTION_KIND_ESCALATION'
                 AND jsonb_typeof(j.payload) = 'object' AND j.payload ? 'cause'
            THEN jsonb_build_object('cause', j.payload -> 'cause')
            ELSE '{}'::jsonb END,
       CASE WHEN j.kind IN ('INTERACTION_KIND_ANSWER', 'INTERACTION_KIND_PERMISSION',
                            'INTERACTION_KIND_ESCALATION', 'INTERACTION_KIND_CANCELLED')
            THEN ARRAY(SELECT n.owner
                       FROM item_dag_nodes n
                       JOIN projects p ON p.project_id = n.project_id
                       JOIN project_trackers t ON t.project_id = p.project_id
                                              AND t.tracker_key = p.decision_tracker
                       WHERE n.project_id = w.project_id AND n.issue = w.issue
                         AND n.repository = lower(t.locator) AND n.owner IS NOT NULL)
            ELSE '{}'::text[] END,
       j.created_at
FROM jobs j
JOIN work_items w ON w.id = j.work_item_id
WHERE starts_with(j.kind, 'INTERACTION_KIND_') AND j.kind <> 'INTERACTION_KIND_CAPACITY';

UPDATE jobs
    SET payload = payload - 'cause'
    WHERE kind = 'INTERACTION_KIND_ESCALATION'
      AND jsonb_typeof(payload) = 'object' AND payload ? 'cause';
