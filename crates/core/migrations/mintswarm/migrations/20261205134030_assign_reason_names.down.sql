-- Restores the snake_case names of the assign reasons in an effect job's payload args.reason.
-- Any other value was never renamed and stays as it is.
UPDATE jobs
    SET payload = jsonb_set(payload, '{args,reason}', to_jsonb(
            lower(substr(payload #>> '{args,reason}', length('ASSIGN_REASON_') + 1))))
    WHERE kind = 'JOB_KIND_EFFECT'
      AND jsonb_typeof(payload #> '{args,reason}') = 'string'
      AND payload #>> '{args,reason}' IN ('ASSIGN_REASON_NEEDS_INPUT', 'ASSIGN_REASON_DESIGN',
                                          'ASSIGN_REASON_DECOMPOSITION',
                                          'ASSIGN_REASON_PLAN_APPROVAL', 'ASSIGN_REASON_REVIEW',
                                          'ASSIGN_REASON_EXTERNAL_STEPS',
                                          'ASSIGN_REASON_ESCALATION');
