//! The `github_status_poll` handler: reads GitHub's status page, stores the readings or flags
//! every watched component unreachable, which opens and closes outages on the edges the store
//! sees, then plans the job again the configured interval later. The job is re-opened with the
//! same id and key, so exactly one stays queued. It writes nowhere but the store, and counts each
//! poll in the instance's totals: `changed` when a watched component's status moved, `unchanged`
//! when none did, and `failed` when the page or its body could not be read or the write failed.

use std::time::Duration;

use mintswarm_github::status_page::StatusPageClient;
use mintswarm_proto::job::queue::{AttemptFailure, Job, Successors};
use serde_json::json;

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::github_status::PgGithubStatus;
use crate::totals::{PollResult, PollSource, Polls};

/// The handler of `github_status_poll`.
#[derive(Clone, Debug)]
pub struct GithubStatusPoll {
    client: StatusPageClient,
    store: PgGithubStatus,
    interval: Duration,
    polls: Polls,
}

impl GithubStatusPoll {
    /// The handler that reads the status page with `client` into `store`, every `interval`,
    /// counting each poll on `polls`.
    pub fn new(
        client: StatusPageClient,
        store: PgGithubStatus,
        interval: Duration,
        polls: Polls,
    ) -> Self {
        Self {
            client,
            store,
            interval,
            polls,
        }
    }
}

impl PlaneJobHandler for GithubStatusPoll {
    /// Reads the page and records it; an unreachable page or an unreadable body flags the
    /// components instead. Fails only when the store write fails, with a warning that says
    /// whether the reading may be recorded all the same; the next poll records it again.
    fn run(&self, _job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move {
            let (written, reachable) = match handler.client.read().await {
                Ok(readings) => (handler.store.record(&readings).await, true),
                Err(_) => (
                    handler.store.mark_unreachable().await.map(|()| false),
                    false,
                ),
            };
            let result = match (reachable, &written) {
                (true, Ok(true)) => PollResult::Changed,
                (true, Ok(false)) => PollResult::Unchanged,
                (false, _) | (_, Err(_)) => PollResult::Failed,
            };
            handler.polls.record(PollSource::GithubStatusPoll, result);
            if let Err(error) = written {
                tracing::warn!(
                    target: "github_status",
                    %error,
                    "{}",
                    store_warning(error.may_have_committed())
                );
                return Err(AttemptFailure::failed().into());
            }
            Ok(Done {
                usage: json!({ "reachable": reachable }),
                successors: Successors {
                    repeat_after: Some(handler.interval),
                    ..Successors::default()
                },
                facts: Vec::new(),
            })
        })
    }
}

/// The warning of a store write that failed: one whose commit got no answer may have recorded
/// the reading all the same.
fn store_warning(may_have_committed: bool) -> &'static str {
    if may_have_committed {
        "the GitHub status reading may be recorded; its commit got no answer"
    } else {
        "the GitHub status reading cannot be recorded"
    }
}

#[cfg(test)]
mod tests {
    use super::store_warning;

    #[test]
    fn the_warning_says_whether_the_reading_may_be_recorded() {
        assert_eq!(
            store_warning(true),
            "the GitHub status reading may be recorded; its commit got no answer"
        );
        assert_eq!(
            store_warning(false),
            "the GitHub status reading cannot be recorded"
        );
    }
}
