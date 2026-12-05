-- Job kinds, interaction kinds and escalation causes take their generated job/v1 value names
-- (#1264): jobs.kind and job_attempts.kind become JOB_KIND_ or INTERACTION_KIND_ followed by the
-- upper-cased old name, and so do work_items.counters.resume and an escalation job's payload
-- resume; the payload's cause becomes ESCALATION_CAUSE_ followed by the upper-cased old name.
-- Only the old names listed here are mapped: any other value, an already renamed one among
-- them, is left as it is. counters.step keeps implement and address. jobs_service_kind and
-- jobs_scope are re-added over the generated names.
ALTER TABLE jobs
    DROP CONSTRAINT jobs_service_kind,
    DROP CONSTRAINT jobs_scope;

-- The escalation payloads first, while their jobs still have the old kind.
UPDATE jobs
    SET payload = jsonb_set(payload, '{cause}',
                            to_jsonb('ESCALATION_CAUSE_' || upper(payload ->> 'cause')))
    WHERE kind = 'escalation'
      AND jsonb_typeof(payload -> 'cause') = 'string'
      AND payload ->> 'cause' IN ('review_cap', 'attempts_exhausted', 'model_unavailable',
                                  'gate_cap', 'out_of_footprint', 'input_unusable',
                                  'merge_refused', 'parent_type_refused', 'merged_head_mismatch');
UPDATE jobs
    SET payload = jsonb_set(payload, '{resume}', to_jsonb(
            CASE WHEN payload ->> 'resume' IN ('answer', 'approve_design',
                                               'approve_decomposition', 'approve_plan',
                                               'review_pr', 'external_steps', 'escalation',
                                               'cancelled', 'capacity')
                 THEN 'INTERACTION_KIND_' ELSE 'JOB_KIND_' END
            || upper(payload ->> 'resume')))
    WHERE kind = 'escalation'
      AND jsonb_typeof(payload -> 'resume') = 'string'
      AND payload ->> 'resume' IN ('pin', 'prepare', 'analyse', 'reclassify', 'design',
                                   'decompose', 'file_children', 'plan', 'plan_floor', 'assess',
                                   'decide_plan', 'implement', 'commit', 'gates',
                                   'summarise_gates', 'push', 'review', 'address',
                                   'landing_floor', 'landing_judge', 'decide_landing', 'land',
                                   'release', 'rebase', 'resolve', 'await_closed', 'await_merged',
                                   'evaluate', 'effect', 'interpret', 'sweep', 'sweep_commit',
                                   'reconcile', 'replan', 'prune_attempts', 'github_status_poll',
                                   'prune_job_log', 'prune_runners', 'answer', 'approve_design',
                                   'approve_decomposition', 'approve_plan', 'review_pr',
                                   'external_steps', 'escalation', 'cancelled', 'capacity');

UPDATE jobs
    SET kind = CASE WHEN kind IN ('answer', 'approve_design', 'approve_decomposition',
                                  'approve_plan', 'review_pr', 'external_steps', 'escalation',
                                  'cancelled', 'capacity')
                    THEN 'INTERACTION_KIND_' ELSE 'JOB_KIND_' END || upper(kind)
    WHERE kind IN ('pin', 'prepare', 'analyse', 'reclassify', 'design', 'decompose',
                   'file_children', 'plan', 'plan_floor', 'assess', 'decide_plan', 'implement',
                   'commit', 'gates', 'summarise_gates', 'push', 'review', 'address',
                   'landing_floor', 'landing_judge', 'decide_landing', 'land', 'release',
                   'rebase', 'resolve', 'await_closed', 'await_merged', 'evaluate', 'effect',
                   'interpret', 'sweep', 'sweep_commit', 'reconcile', 'replan', 'prune_attempts',
                   'github_status_poll', 'prune_job_log', 'prune_runners', 'answer',
                   'approve_design', 'approve_decomposition', 'approve_plan', 'review_pr',
                   'external_steps', 'escalation', 'cancelled', 'capacity');
UPDATE job_attempts
    SET kind = CASE WHEN kind IN ('answer', 'approve_design', 'approve_decomposition',
                                  'approve_plan', 'review_pr', 'external_steps', 'escalation',
                                  'cancelled', 'capacity')
                    THEN 'INTERACTION_KIND_' ELSE 'JOB_KIND_' END || upper(kind)
    WHERE kind IN ('pin', 'prepare', 'analyse', 'reclassify', 'design', 'decompose',
                   'file_children', 'plan', 'plan_floor', 'assess', 'decide_plan', 'implement',
                   'commit', 'gates', 'summarise_gates', 'push', 'review', 'address',
                   'landing_floor', 'landing_judge', 'decide_landing', 'land', 'release',
                   'rebase', 'resolve', 'await_closed', 'await_merged', 'evaluate', 'effect',
                   'interpret', 'sweep', 'sweep_commit', 'reconcile', 'replan', 'prune_attempts',
                   'github_status_poll', 'prune_job_log', 'prune_runners', 'answer',
                   'approve_design', 'approve_decomposition', 'approve_plan', 'review_pr',
                   'external_steps', 'escalation', 'cancelled', 'capacity');

UPDATE work_items
    SET counters = jsonb_set(counters, '{resume}',
                             to_jsonb('JOB_KIND_' || upper(counters ->> 'resume')))
    WHERE jsonb_typeof(counters -> 'resume') = 'string'
      AND counters ->> 'resume' IN ('pin', 'prepare', 'analyse', 'reclassify', 'design',
                                    'decompose', 'file_children', 'plan', 'plan_floor', 'assess',
                                    'decide_plan', 'implement', 'commit', 'gates',
                                    'summarise_gates', 'push', 'review', 'address',
                                    'landing_floor', 'landing_judge', 'decide_landing', 'land',
                                    'release', 'rebase', 'resolve', 'await_closed',
                                    'await_merged', 'evaluate', 'effect', 'interpret', 'sweep',
                                    'sweep_commit', 'reconcile', 'replan', 'prune_attempts',
                                    'github_status_poll', 'prune_job_log', 'prune_runners');

ALTER TABLE jobs ADD CONSTRAINT jobs_service_kind
    CHECK (work_item_id IS NOT NULL
           OR kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_REPLAN', 'JOB_KIND_SWEEP',
                       'JOB_KIND_EVALUATE', 'JOB_KIND_SWEEP_COMMIT', 'JOB_KIND_PRUNE_ATTEMPTS',
                       'JOB_KIND_GITHUB_STATUS_POLL', 'JOB_KIND_PRUNE_JOB_LOG',
                       'JOB_KIND_PRUNE_RUNNERS'));

-- Not both a work item and a project; a number only with a project; and neither a work item
-- nor a project only for a plane-wide job.
ALTER TABLE jobs ADD CONSTRAINT jobs_scope
    CHECK (NOT (work_item_id IS NOT NULL AND project_id IS NOT NULL)
           AND (issue IS NULL OR project_id IS NOT NULL)
           AND ((work_item_id IS NULL AND project_id IS NULL)
                = (kind IN ('JOB_KIND_PRUNE_ATTEMPTS', 'JOB_KIND_GITHUB_STATUS_POLL',
                            'JOB_KIND_PRUNE_JOB_LOG', 'JOB_KIND_PRUNE_RUNNERS'))));
