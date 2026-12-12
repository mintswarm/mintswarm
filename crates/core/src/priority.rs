//! What the plane stores about priority (#322, design §7 of #298): the `priority_changed` event
//! the job log keeps when a job's effective level changes, and the effective level's encoding in
//! `jobs.priority`.
//!
//! Each project's stride schedule is kept by the store, through
//! [`load_share`](crate::store::Transaction::load_share) and
//! [`save_share`](crate::store::Transaction::save_share).

use std::time::SystemTime;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::priority::{Priority, PrioritySource};
use serde_json::{Value, json};

use crate::job_log::{NewEvent, Source};

/// The job log kind of the event a change of a job's effective level gives.
pub const PRIORITY_CHANGED: &str = "priority_changed";

/// Why a `priority_changed` body cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum PriorityChangedError {
    /// The body is not a JSON object with a job, a from, a to and a source, each a known value.
    #[error("the body is not a priority_changed event")]
    Body,
}

/// A change of a job's effective level, as the job log keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PriorityChanged {
    /// The job queue's job (`jobs.id`).
    pub job: i64,
    /// The level before, or `None` when the job had none.
    pub from: Option<Priority>,
    /// The level after.
    pub to: Priority,
    /// Where the new level came from.
    pub source: PrioritySource,
}

impl PriorityChanged {
    /// The event's body: JSON `{"job", "from", "to", "source"}`, with the levels and the source
    /// by name and `from` null when the job had no level.
    pub fn body(&self) -> Vec<u8> {
        json!({
            "job": self.job,
            "from": self.from.map(Priority::as_str),
            "to": self.to.as_str(),
            "source": self.source.as_str(),
        })
        .to_string()
        .into_bytes()
    }

    /// A body read back. An unknown level or source name is refused.
    pub fn parse(body: &[u8]) -> Result<Self, PriorityChangedError> {
        let value: Value = serde_json::from_slice(body).map_err(|_| PriorityChangedError::Body)?;
        let job = value
            .get("job")
            .and_then(Value::as_i64)
            .ok_or(PriorityChangedError::Body)?;
        let from = match value.get("from") {
            Some(Value::Null) => None,
            Some(Value::String(name)) => Some(level(name)?),
            _ => return Err(PriorityChangedError::Body),
        };
        let to = value
            .get("to")
            .and_then(Value::as_str)
            .ok_or(PriorityChangedError::Body)
            .and_then(level)?;
        let source = value
            .get("source")
            .and_then(Value::as_str)
            .and_then(|name| {
                PrioritySource::ALL
                    .iter()
                    .copied()
                    .find(|source| source.as_str() == name)
            })
            .ok_or(PriorityChangedError::Body)?;
        Ok(Self {
            job,
            from,
            to,
            source,
        })
    }

    /// The plane's job log event of this change, for the job's project and issue, at `at`.
    pub fn event(&self, project_id: ProjectId, issue: IssueNumber, at: SystemTime) -> NewEvent {
        NewEvent {
            job_id: Some(self.job),
            project_id: Some(project_id),
            issue: Some(issue),
            attempt: None,
            lease_epoch: None,
            source: Source::Plane { runner: None },
            at: Some(at),
            kind: PRIORITY_CHANGED.to_owned(),
            body: self.body(),
            runner_job: None,
        }
    }
}

/// The level named `name`.
fn level(name: &str) -> Result<Priority, PriorityChangedError> {
    Priority::ALL
        .iter()
        .copied()
        .find(|level| level.as_str() == name)
        .ok_or(PriorityChangedError::Body)
}

/// A work-item job's effective level as `jobs.priority` holds it: low 0, medium 1, high 2 and
/// urgent 3, so the queue's `priority DESC` order takes the more urgent first.
pub fn effective_rank(level: Priority) -> i32 {
    match level {
        Priority::Low => 0,
        Priority::Medium => 1,
        Priority::High => 2,
        Priority::Urgent => 3,
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::priority::{Priority, PrioritySource};

    use super::{PriorityChanged, PriorityChangedError, effective_rank};

    #[test]
    fn a_body_round_trips() {
        for (from, source) in [
            (None, PrioritySource::Tracker),
            (Some(Priority::Low), PrioritySource::Parent),
        ] {
            let changed = PriorityChanged {
                job: 42,
                from,
                to: Priority::Urgent,
                source,
            };
            assert_eq!(PriorityChanged::parse(&changed.body()).unwrap(), changed);
        }
    }

    #[test]
    fn an_unknown_name_is_refused() {
        for body in [
            r#"{"job": 1, "from": null, "to": "critical", "source": "tracker"}"#,
            r#"{"job": 1, "from": "none", "to": "low", "source": "tracker"}"#,
            r#"{"job": 1, "from": null, "to": "low", "source": "guess"}"#,
            r#"{"job": 1, "to": "low", "source": "tracker"}"#,
            "not json",
        ] {
            assert!(
                matches!(
                    PriorityChanged::parse(body.as_bytes()),
                    Err(PriorityChangedError::Body)
                ),
                "{body}"
            );
        }
    }

    #[test]
    fn ranks_ascend_with_the_levels() {
        let ranks: Vec<i32> = Priority::ALL.iter().copied().map(effective_rank).collect();
        assert_eq!(ranks, [0, 1, 2, 3]);
    }
}
