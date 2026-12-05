-- Assign reasons take their generated job/v1 value names (#1265): an effect job's payload
-- args.reason becomes ASSIGN_REASON_ followed by the upper-cased old name. Only the seven old
-- names listed here are mapped: any other value, an already renamed one among them, is left as
-- it is. The payload's action keeps its name.
UPDATE jobs
    SET payload = jsonb_set(payload, '{args,reason}',
                            to_jsonb('ASSIGN_REASON_' || upper(payload #>> '{args,reason}')))
    WHERE kind = 'JOB_KIND_EFFECT'
      AND jsonb_typeof(payload #> '{args,reason}') = 'string'
      AND payload #>> '{args,reason}' IN ('needs_input', 'design', 'decomposition',
                                          'plan_approval', 'review', 'external_steps',
                                          'escalation');
