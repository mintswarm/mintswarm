-- Restores the snake_case names of the attempt outcomes in job_attempts.outcome. The log's own
-- outcomes were never renamed and stay as they are.
UPDATE job_attempts
    SET outcome = lower(substr(outcome, length('ATTEMPT_OUTCOME_KIND_') + 1))
    WHERE outcome IN ('ATTEMPT_OUTCOME_KIND_SUCCEEDED', 'ATTEMPT_OUTCOME_KIND_FAILED',
                      'ATTEMPT_OUTCOME_KIND_TIMED_OUT', 'ATTEMPT_OUTCOME_KIND_STALLED',
                      'ATTEMPT_OUTCOME_KIND_CANCELLED', 'ATTEMPT_OUTCOME_KIND_THROTTLED',
                      'ATTEMPT_OUTCOME_KIND_INVALID_OUTPUT',
                      'ATTEMPT_OUTCOME_KIND_MODEL_UNAVAILABLE', 'ATTEMPT_OUTCOME_KIND_LOST');
