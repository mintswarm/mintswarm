//! A runner's directive feed: [`RunnerDirectiveFeed`] yields the runner's unsettled directives,
//! those issued before it opened first, then each new one as its issuing transaction commits,
//! each once per feed. It does not look at lease state: a Cancel whose lease ended in its own
//! issuing transaction is still fed.
//!
//! Every wake-up on `msw_directives`, from the link's directive listener, and every poll reads the
//! runner's unsettled ids again. The feed keeps the ids it yielded rather than a cursor, since a
//! UUIDv7 made in Rust is not commit order, and trims them to the ids still unsettled, which is
//! safe because a settled directive never becomes unsettled again. Each directive is handed over
//! with a guarded stamp of `sent_at` that matches no settled row, so a directive settled since the
//! read is never fed. A directive whose body does not decode is not stamped, since no stream is
//! handed it.

use std::collections::BTreeSet;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::{DirectiveId, RunnerId};
use mintswarm_proto::runner::v1::Directive;
use tokio::sync::Notify;

use super::RunnerLinkError;
use crate::queue::PgJobQueue;

/// The directives of one runner, for the stream that serves it.
pub struct RunnerDirectiveFeed {
    queue: PgJobQueue,
    wake: Arc<Notify>,
    poll: Duration,
    runner: RunnerId,
    /// The ids this feed yielded, or skipped as undecodable, that were unsettled at the last read.
    yielded: BTreeSet<DirectiveId>,
}

impl std::fmt::Debug for RunnerDirectiveFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerDirectiveFeed")
            .field("runner", &self.runner)
            .field("poll", &self.poll)
            .field("yielded", &self.yielded)
            .finish()
    }
}

impl RunnerDirectiveFeed {
    /// A feed of `runner`'s directives on `queue`, woken by `wake` and at least every `poll`.
    pub(super) fn new(
        queue: PgJobQueue,
        wake: Arc<Notify>,
        poll: Duration,
        runner: RunnerId,
    ) -> Self {
        Self {
            queue,
            wake,
            poll,
            runner,
            yielded: BTreeSet::new(),
        }
    }

    /// The runner whose directives this feed yields.
    pub fn runner(&self) -> &RunnerId {
        &self.runner
    }

    /// The next of the runner's unsettled directives this feed has not yielded, in issue order,
    /// stamped as handed to a stream, waiting for one as long as it takes. A directive whose body
    /// does not decode is [`RunnerLinkError::UndecodableRunnerDirective`], and the feed skips it
    /// from then on. Dropping the call before it answers yields nothing, and the directive it was
    /// about to yield comes again.
    pub async fn next(&mut self) -> Result<Directive, RunnerLinkError> {
        loop {
            // Enabled before the read, so a notification sent during it wakes the wait below.
            let mut woken = pin!(self.wake.notified());
            woken.as_mut().enable();
            let unsettled = self.queue.unsettled_runner_directives(&self.runner).await?;
            let still: BTreeSet<&DirectiveId> = unsettled.iter().collect();
            self.yielded.retain(|id| still.contains(id));
            for id in unsettled {
                if self.yielded.contains(&id) {
                    continue;
                }
                match self.queue.send_runner_directive(&id).await? {
                    // Settled since the read.
                    None => {}
                    Some(Ok(directive)) => {
                        self.yielded.insert(id);
                        return Ok(directive);
                    }
                    Some(Err(_)) => {
                        self.yielded.insert(id.clone());
                        return Err(RunnerLinkError::UndecodableRunnerDirective(id));
                    }
                }
            }
            tokio::select! {
                () = woken => {}
                () = tokio::time::sleep(self.poll) => {}
            }
        }
    }
}
