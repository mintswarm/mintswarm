-- Each live escalation gets back the cause its record holds. The records of ended interactions go.
UPDATE jobs j
    SET payload = j.payload || jsonb_build_object('cause', i.subject -> 'cause')
    FROM interactions i
    WHERE i.job_id = j.id AND j.kind = 'INTERACTION_KIND_ESCALATION'
      AND jsonb_typeof(j.payload) = 'object'
      AND jsonb_typeof(i.subject) = 'object' AND i.subject ? 'cause';

DROP TABLE interaction_outcomes;
DROP TABLE interactions;
DROP TABLE asks;
