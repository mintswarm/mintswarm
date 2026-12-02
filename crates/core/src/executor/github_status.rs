//! The `github_status_poll` handler: reads GitHub's status page, stores the readings or flags
//! every watched component unreachable, which opens and closes outages on the edges the store
//! sees, then plans the job again the configured interval later. The job is re-opened with the
//! same id and key, so exactly one stays queued. It writes nowhere but the store.

use std::time::Duration;

use mintswarm_domain::job::AttemptOutcome;
use mintswarm_domain::queue::{Job, Successors};
use mintswarm_github::status_page::StatusPageClient;
use serde_json::json;

use super::{Done, HandlerFuture, PlaneJobHandler};
use crate::github_status::PgGithubStatus;

/// The handler of `github_status_poll`.
#[derive(Clone, Debug)]
pub struct GithubStatusPoll {
    client: StatusPageClient,
    store: PgGithubStatus,
    interval: Duration,
}

impl GithubStatusPoll {
    /// The handler that reads the status page with `client` into `store`, every `interval`.
    pub fn new(client: StatusPageClient, store: PgGithubStatus, interval: Duration) -> Self {
        Self {
            client,
            store,
            interval,
        }
    }
}

impl PlaneJobHandler for GithubStatusPoll {
    /// Reads the page and records it; an unreachable page or an unreadable body flags the
    /// components instead. Fails only when the store write fails.
    fn run(&self, _job: Job) -> HandlerFuture {
        let handler = self.clone();
        Box::pin(async move {
            let reachable = match handler.client.read().await {
                Ok(readings) => {
                    handler
                        .store
                        .record(&readings)
                        .await
                        .map_err(|_| AttemptOutcome::Failed)?;
                    true
                }
                Err(_) => {
                    handler
                        .store
                        .mark_unreachable()
                        .await
                        .map_err(|_| AttemptOutcome::Failed)?;
                    false
                }
            };
            Ok(Done {
                usage: json!({ "reachable": reachable }),
                successors: Successors {
                    repeat_after: Some(handler.interval),
                    ..Successors::default()
                },
            })
        })
    }
}
