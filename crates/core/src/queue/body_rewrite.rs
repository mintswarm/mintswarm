//! The body rewrite job: the `effect` job of a tracking item that writes its body once with the
//! source references neutralised (#1199), planned by `reconcile` in the transaction that writes
//! the item's row and its source pairs.
//!
//! Reconcile computes the body to write with
//! [`rewritten_body`](crate::item_dag::sources::rewritten_body) and plans the job with
//! [`body_rewrite_job`]. Its payload holds:
//!
//! - `action`, always [`NEUTRALISE_BODY`];
//! - `seen`, the [`body_digest`] of the body reconcile read;
//! - `body`, the body to write, at most [`ISSUE_BODY_LIMIT`] characters.
//!
//! The job has no work item, and the plans of an issue coalesce into it under
//! [`body_rewrite_key`], so a later plan replaces the payload of one still open.
//! [`crate::executor::effect`] runs it: it writes `body` only while the issue's body still has
//! the digest `seen`.

use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{NewJob, NewJobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, JobKind};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::assignees::ACTION;

/// The body rewrite job's action.
pub(crate) const NEUTRALISE_BODY: &str = "neutralise_body";
/// The longest issue body GitHub takes, in characters.
pub(crate) const ISSUE_BODY_LIMIT: usize = 65_536;
/// The payload key of the digest of the body reconcile read.
const SEEN: &str = "seen";
/// The payload key of the body to write.
const BODY: &str = "body";

/// The coalesce key of the body rewrite job of `issue` in `project`. It names the action, so the
/// effects of another action never merge into it.
pub(crate) fn body_rewrite_key(project: &ProjectId, issue: &IssueNumber) -> String {
    format!("effect:{NEUTRALISE_BODY}:{}:{}", project.0, issue.0)
}

/// The lower-case hex SHA-256 of `body`.
pub(crate) fn body_digest(body: &str) -> String {
    Sha256::digest(body.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The body rewrite job of `issue` in `project`, which writes `body` while the issue's body has
/// the digest `seen`.
pub(crate) fn body_rewrite_job(
    project: &ProjectId,
    issue: &IssueNumber,
    seen: String,
    body: String,
) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: project.clone(),
            issue: Some(issue.clone()),
        }),
        kind: Kind::Job(JobKind::Effect),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({ ACTION: NEUTRALISE_BODY, SEEN: seen, BODY: body }),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(body_rewrite_key(project, issue)),
    }
}

/// What a body rewrite job's payload asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rewrite {
    /// The digest of the body reconcile read.
    pub(crate) seen: String,
    /// The body to write.
    pub(crate) body: String,
}

impl Rewrite {
    /// What `payload` asks for, `None` when it lacks `seen` or `body` as strings.
    pub(crate) fn of(payload: &Value) -> Option<Self> {
        Some(Self {
            seen: payload.get(SEEN)?.as_str()?.to_owned(),
            body: payload.get(BODY)?.as_str()?.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::ids::{IssueNumber, ProjectId};
    use serde_json::json;

    use super::super::assignees::{action, assignment_key};
    use super::{Rewrite, body_digest, body_rewrite_job, body_rewrite_key};

    #[test]
    fn a_payload_reads_back_what_it_asks_for() {
        let project = ProjectId("p".to_owned());
        let seen = body_digest("Follows up/stream#5.");
        let job = body_rewrite_job(
            &project,
            &IssueNumber(7),
            seen.clone(),
            "Follows (source reference removed).".to_owned(),
        );
        assert_eq!(
            job.coalesce_key.as_deref(),
            Some("effect:neutralise_body:p:7")
        );
        assert_eq!(action(&job.payload), Some("neutralise_body"));
        assert_eq!(
            Rewrite::of(&job.payload),
            Some(Rewrite {
                seen,
                body: "Follows (source reference removed).".to_owned(),
            })
        );
    }

    #[test]
    fn the_key_differs_from_the_assignment_key() {
        let project = ProjectId("p".to_owned());
        assert_ne!(
            body_rewrite_key(&project, &IssueNumber(7)),
            assignment_key(&project, &IssueNumber(7))
        );
    }

    #[test]
    fn a_payload_without_seen_or_body_asks_for_nothing() {
        for payload in [
            json!({ "action": "neutralise_body", "body": "x" }),
            json!({ "action": "neutralise_body", "seen": "ab" }),
            json!({ "action": "neutralise_body", "seen": 1, "body": "x" }),
            json!(null),
        ] {
            assert_eq!(Rewrite::of(&payload), None, "{payload}");
        }
    }

    #[test]
    fn the_digest_is_lower_case_hex() {
        let digest = body_digest("");
        assert_eq!(
            digest,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
