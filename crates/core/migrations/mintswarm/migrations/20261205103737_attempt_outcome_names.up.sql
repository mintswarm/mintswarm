-- The attempt log's attempt outcomes take runner/v1's generated AttemptOutcomeKind names
-- (#1263): each of the nine attempt-outcome names in job_attempts.outcome becomes
-- ATTEMPT_OUTCOME_KIND_ followed by the upper-cased old name. The log's own outcomes,
-- suspended, reassigned, dropped, rejected and unread, keep their names.
UPDATE job_attempts
    SET outcome = 'ATTEMPT_OUTCOME_KIND_' || upper(outcome)
    WHERE outcome IN ('succeeded', 'failed', 'timed_out', 'stalled', 'cancelled', 'throttled',
                      'invalid_output', 'model_unavailable', 'lost');
