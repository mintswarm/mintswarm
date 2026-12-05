-- Restores the snake_case names of jobs.kind, job_attempts.kind, work_items.counters.resume
-- and an escalation job's payload cause and resume, with jobs_service_kind and jobs_scope as
-- the 20261203221632_runner_registry migration left them. Only the generated names listed here
-- are mapped back: any other value is left as it is.
ALTER TABLE jobs
    DROP CONSTRAINT jobs_service_kind,
    DROP CONSTRAINT jobs_scope;

-- The escalation payloads first, while their jobs still have the generated kind.
UPDATE jobs
    SET payload = jsonb_set(payload, '{cause}', to_jsonb(lower(
            substr(payload ->> 'cause', length('ESCALATION_CAUSE_') + 1))))
    WHERE kind = 'INTERACTION_KIND_ESCALATION'
      AND jsonb_typeof(payload -> 'cause') = 'string'
      AND payload ->> 'cause' IN ('ESCALATION_CAUSE_REVIEW_CAP',
                                  'ESCALATION_CAUSE_ATTEMPTS_EXHAUSTED',
                                  'ESCALATION_CAUSE_MODEL_UNAVAILABLE',
                                  'ESCALATION_CAUSE_GATE_CAP',
                                  'ESCALATION_CAUSE_OUT_OF_FOOTPRINT',
                                  'ESCALATION_CAUSE_INPUT_UNUSABLE',
                                  'ESCALATION_CAUSE_MERGE_REFUSED',
                                  'ESCALATION_CAUSE_PARENT_TYPE_REFUSED',
                                  'ESCALATION_CAUSE_MERGED_HEAD_MISMATCH');
UPDATE jobs
    SET payload = jsonb_set(payload, '{resume}', to_jsonb(lower(
            CASE WHEN payload ->> 'resume' LIKE 'INTERACTION_KIND_%'
                 THEN substr(payload ->> 'resume', length('INTERACTION_KIND_') + 1)
                 ELSE substr(payload ->> 'resume', length('JOB_KIND_') + 1) END)))
    WHERE kind = 'INTERACTION_KIND_ESCALATION'
      AND jsonb_typeof(payload -> 'resume') = 'string'
      AND payload ->> 'resume' IN ('JOB_KIND_PIN', 'JOB_KIND_PREPARE', 'JOB_KIND_ANALYSE',
                                   'JOB_KIND_RECLASSIFY', 'JOB_KIND_DESIGN', 'JOB_KIND_DECOMPOSE',
                                   'JOB_KIND_FILE_CHILDREN', 'JOB_KIND_PLAN',
                                   'JOB_KIND_PLAN_FLOOR', 'JOB_KIND_ASSESS',
                                   'JOB_KIND_DECIDE_PLAN', 'JOB_KIND_IMPLEMENT',
                                   'JOB_KIND_COMMIT', 'JOB_KIND_GATES',
                                   'JOB_KIND_SUMMARISE_GATES', 'JOB_KIND_PUSH', 'JOB_KIND_REVIEW',
                                   'JOB_KIND_ADDRESS', 'JOB_KIND_LANDING_FLOOR',
                                   'JOB_KIND_LANDING_JUDGE', 'JOB_KIND_DECIDE_LANDING',
                                   'JOB_KIND_LAND', 'JOB_KIND_RELEASE', 'JOB_KIND_REBASE',
                                   'JOB_KIND_RESOLVE', 'JOB_KIND_AWAIT_CLOSED',
                                   'JOB_KIND_AWAIT_MERGED', 'JOB_KIND_EVALUATE',
                                   'JOB_KIND_EFFECT', 'JOB_KIND_INTERPRET', 'JOB_KIND_SWEEP',
                                   'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_RECONCILE',
                                   'JOB_KIND_REPLAN', 'JOB_KIND_PRUNE_ATTEMPTS',
                                   'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                                   'JOB_KIND_PRUNE_RUNNERS', 'INTERACTION_KIND_ANSWER',
                                   'INTERACTION_KIND_APPROVE_DESIGN',
                                   'INTERACTION_KIND_APPROVE_DECOMPOSITION',
                                   'INTERACTION_KIND_APPROVE_PLAN', 'INTERACTION_KIND_REVIEW_PR',
                                   'INTERACTION_KIND_EXTERNAL_STEPS',
                                   'INTERACTION_KIND_ESCALATION', 'INTERACTION_KIND_CANCELLED',
                                   'INTERACTION_KIND_CAPACITY');

UPDATE jobs
    SET kind = lower(CASE WHEN kind LIKE 'INTERACTION_KIND_%'
                          THEN substr(kind, length('INTERACTION_KIND_') + 1)
                          ELSE substr(kind, length('JOB_KIND_') + 1) END)
    WHERE kind IN ('JOB_KIND_PIN', 'JOB_KIND_PREPARE', 'JOB_KIND_ANALYSE', 'JOB_KIND_RECLASSIFY',
                   'JOB_KIND_DESIGN', 'JOB_KIND_DECOMPOSE', 'JOB_KIND_FILE_CHILDREN',
                   'JOB_KIND_PLAN', 'JOB_KIND_PLAN_FLOOR', 'JOB_KIND_ASSESS',
                   'JOB_KIND_DECIDE_PLAN', 'JOB_KIND_IMPLEMENT', 'JOB_KIND_COMMIT',
                   'JOB_KIND_GATES', 'JOB_KIND_SUMMARISE_GATES', 'JOB_KIND_PUSH',
                   'JOB_KIND_REVIEW', 'JOB_KIND_ADDRESS', 'JOB_KIND_LANDING_FLOOR',
                   'JOB_KIND_LANDING_JUDGE', 'JOB_KIND_DECIDE_LANDING', 'JOB_KIND_LAND',
                   'JOB_KIND_RELEASE', 'JOB_KIND_REBASE', 'JOB_KIND_RESOLVE',
                   'JOB_KIND_AWAIT_CLOSED', 'JOB_KIND_AWAIT_MERGED', 'JOB_KIND_EVALUATE',
                   'JOB_KIND_EFFECT', 'JOB_KIND_INTERPRET', 'JOB_KIND_SWEEP',
                   'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN',
                   'JOB_KIND_PRUNE_ATTEMPTS', 'JOB_KIND_GITHUB_STATUS_POLL',
                   'JOB_KIND_PRUNE_JOB_LOG', 'JOB_KIND_PRUNE_RUNNERS', 'INTERACTION_KIND_ANSWER',
                   'INTERACTION_KIND_APPROVE_DESIGN', 'INTERACTION_KIND_APPROVE_DECOMPOSITION',
                   'INTERACTION_KIND_APPROVE_PLAN', 'INTERACTION_KIND_REVIEW_PR',
                   'INTERACTION_KIND_EXTERNAL_STEPS', 'INTERACTION_KIND_ESCALATION',
                   'INTERACTION_KIND_CANCELLED', 'INTERACTION_KIND_CAPACITY');
UPDATE job_attempts
    SET kind = lower(CASE WHEN kind LIKE 'INTERACTION_KIND_%'
                          THEN substr(kind, length('INTERACTION_KIND_') + 1)
                          ELSE substr(kind, length('JOB_KIND_') + 1) END)
    WHERE kind IN ('JOB_KIND_PIN', 'JOB_KIND_PREPARE', 'JOB_KIND_ANALYSE', 'JOB_KIND_RECLASSIFY',
                   'JOB_KIND_DESIGN', 'JOB_KIND_DECOMPOSE', 'JOB_KIND_FILE_CHILDREN',
                   'JOB_KIND_PLAN', 'JOB_KIND_PLAN_FLOOR', 'JOB_KIND_ASSESS',
                   'JOB_KIND_DECIDE_PLAN', 'JOB_KIND_IMPLEMENT', 'JOB_KIND_COMMIT',
                   'JOB_KIND_GATES', 'JOB_KIND_SUMMARISE_GATES', 'JOB_KIND_PUSH',
                   'JOB_KIND_REVIEW', 'JOB_KIND_ADDRESS', 'JOB_KIND_LANDING_FLOOR',
                   'JOB_KIND_LANDING_JUDGE', 'JOB_KIND_DECIDE_LANDING', 'JOB_KIND_LAND',
                   'JOB_KIND_RELEASE', 'JOB_KIND_REBASE', 'JOB_KIND_RESOLVE',
                   'JOB_KIND_AWAIT_CLOSED', 'JOB_KIND_AWAIT_MERGED', 'JOB_KIND_EVALUATE',
                   'JOB_KIND_EFFECT', 'JOB_KIND_INTERPRET', 'JOB_KIND_SWEEP',
                   'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN',
                   'JOB_KIND_PRUNE_ATTEMPTS', 'JOB_KIND_GITHUB_STATUS_POLL',
                   'JOB_KIND_PRUNE_JOB_LOG', 'JOB_KIND_PRUNE_RUNNERS', 'INTERACTION_KIND_ANSWER',
                   'INTERACTION_KIND_APPROVE_DESIGN', 'INTERACTION_KIND_APPROVE_DECOMPOSITION',
                   'INTERACTION_KIND_APPROVE_PLAN', 'INTERACTION_KIND_REVIEW_PR',
                   'INTERACTION_KIND_EXTERNAL_STEPS', 'INTERACTION_KIND_ESCALATION',
                   'INTERACTION_KIND_CANCELLED', 'INTERACTION_KIND_CAPACITY');

UPDATE work_items
    SET counters = jsonb_set(counters, '{resume}', to_jsonb(lower(
            substr(counters ->> 'resume', length('JOB_KIND_') + 1))))
    WHERE jsonb_typeof(counters -> 'resume') = 'string'
      AND counters ->> 'resume' IN ('JOB_KIND_PIN', 'JOB_KIND_PREPARE', 'JOB_KIND_ANALYSE',
                                    'JOB_KIND_RECLASSIFY', 'JOB_KIND_DESIGN',
                                    'JOB_KIND_DECOMPOSE', 'JOB_KIND_FILE_CHILDREN',
                                    'JOB_KIND_PLAN', 'JOB_KIND_PLAN_FLOOR', 'JOB_KIND_ASSESS',
                                    'JOB_KIND_DECIDE_PLAN', 'JOB_KIND_IMPLEMENT',
                                    'JOB_KIND_COMMIT', 'JOB_KIND_GATES',
                                    'JOB_KIND_SUMMARISE_GATES', 'JOB_KIND_PUSH',
                                    'JOB_KIND_REVIEW', 'JOB_KIND_ADDRESS',
                                    'JOB_KIND_LANDING_FLOOR', 'JOB_KIND_LANDING_JUDGE',
                                    'JOB_KIND_DECIDE_LANDING', 'JOB_KIND_LAND',
                                    'JOB_KIND_RELEASE', 'JOB_KIND_REBASE', 'JOB_KIND_RESOLVE',
                                    'JOB_KIND_AWAIT_CLOSED', 'JOB_KIND_AWAIT_MERGED',
                                    'JOB_KIND_EVALUATE', 'JOB_KIND_EFFECT', 'JOB_KIND_INTERPRET',
                                    'JOB_KIND_SWEEP', 'JOB_KIND_SWEEP_COMMIT',
                                    'JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN',
                                    'JOB_KIND_PRUNE_ATTEMPTS', 'JOB_KIND_GITHUB_STATUS_POLL',
                                    'JOB_KIND_PRUNE_JOB_LOG', 'JOB_KIND_PRUNE_RUNNERS');

ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('reconcile', 'replan', 'sweep', 'evaluate', 'sweep_commit',
                       'prune_attempts', 'github_status_poll', 'prune_job_log', 'prune_runners'));

-- Not both a work item and a project; a number only with a project; and neither a work item
-- nor a project only for a plane-wide job.
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL)
                = (kind IN ('prune_attempts', 'github_status_poll', 'prune_job_log',
                            'prune_runners'))));
