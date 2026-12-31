//! The plane's side of a runner's stream: [`RunnerLink`] answers `Hello`, `Claim` and
//! `Heartbeat` from the job queue and the runner presence table (design §8.2 and §8.3 of #753),
//! and stores an observer's outbox events and blobs through the job log and the blob store
//! (design §4.2 of #155). A stream service calls it; it holds no stream itself.
//!
//! - **Hello** is answered only for a registered runner, and a revoked one is answered
//!   [`HelloOutcome::Revoked`] with nothing written. Every remote it lists must be among its
//!   project's repositories, or it is rejected with nothing written. Otherwise it records its
//!   capabilities in the registry, which adds a history row and a runner event only when they
//!   changed, and then writes the runner's presence, without the lock. The answer carries the
//!   acknowledged seq of the runner's outbox epoch and the session limits.
//! - **Revocation** is checked at every call: claim, heartbeat, ingest and blob puts of a
//!   revoked runner fail with [`RunnerLinkError::Revoked`] before they take, renew or store
//!   anything. Each take, renewal and stored event also locks the runner's row `FOR SHARE`, so
//!   a revocation that commits during a call stops it there; ingest then reports the event it
//!   stopped at as failed with [`EventError::Revoked`], beside the committed watermark.
//! - **Ingest** stores an observer's outbox events in order, one transaction each, and answers
//!   the committed acknowledgement watermark; see [`RunnerLink::ingest`]. **Blob puts** store
//!   the bytes an item names, checked against its sha256.
//! - **Claim** is refused for an observer, a draining, paused or throttled runner, and one whose
//!   budget is used up. Otherwise it takes up to `slots` of the jobs assigned to the runner, each
//!   under a lease, and long-polls outside the lock, up to its claim wait, when there are none. A
//!   notification on `msw_jobs`, which an assigner pass that assigns sends, wakes every waiting
//!   claim; the poll is the fallback when one is lost. The take sets every stage and step job's
//!   `sources` from the runner's project's resolved sources, given by
//!   [`RunnerLink::with_sources`], over whatever its payload holds; a project resolved with no
//!   sources gets an empty `SourceRefs`. A runner whose project's sources failed to resolve, or
//!   are missing from the table, takes nothing: the claim reports
//!   [`LinkReport::SourcesUnresolved`], waits out its claim wait and answers
//!   [`ClaimAnswer::NoWork`].
//! - **Heartbeat** renews every held attempt with [`JobQueue::renew`], then writes presence. No
//!   presence field can stop the renewal: an unreadable `throttled_until` is stored as throttled
//!   and listed, and a failed presence write is reported in the answer.
//! - **Directives** are fed per runner by a [`RunnerDirectiveFeed`] from
//!   [`RunnerLink::directive_feed`]: first the runner's unsettled directives, then each new one as
//!   its issuing transaction commits, each once per feed. A notification on `msw_directives`,
//!   which a transaction that issued a directive sends on commit, wakes every open feed of the
//!   link through a second listener, and the poll is the fallback when one is lost.
//!   [`RunnerLink::settle_directive`] settles a directive with its receipt's disposition, once: a
//!   replay, or a later receipt, changes nothing. [`RunnerLink::directive_delivery`] reads a
//!   directive as delivered only once a receipt settled it.
//!
//! Dropping the [`RunnerLink`] aborts both its listeners, the queue's and the directives', and a
//! feed still open after that is woken only by its poll.

use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{
    AttemptId, DirectiveId, Fence, JobId, LeaseEpoch, ProjectId, RunnerId,
};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_proto::job::assignment::work_from_payload;
use mintswarm_proto::job::queue::{Fenced, Holder, JobQueue, RetrySettings, TakeFilter, Taken};
use mintswarm_proto::job::v1::Executor;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    Assignment, AttemptOutcomeKind, DirectiveReceipt, Heartbeat, Hello, Lease, RunnerMode,
    RunnerState, SourceRefs,
};
use serde_json::json;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_postgres::Config;

use crate::blob::{BlobStore, PgBlobError, PgBlobs, PutError, Refusal};
use crate::executor::listen;
use crate::job_log::{PgJobLog, PgJobLogError};
use crate::permissions::PgItemRules;
use crate::queue::{
    PgJobQueue, PgJobQueueError, PresenceWritten, RunnerDirectiveDelivery, RunnerReceiptSettled,
    capabilities_json,
};
use crate::registry::{PgRegistry, RegistryError, RunnerRegistration};
use crate::tracker::sources::ResolvedProjectSources;

mod directive_feed;
#[cfg(all(test, feature = "pg-tests"))]
mod directive_feed_test;
mod ingest;
mod permission;
mod question_set;

pub use directive_feed::RunnerDirectiveFeed;
pub use ingest::{EventError, FailedEvent, Ingested, NeedBlobs, ObservedEvent, RecordMeta};
pub use permission::{
    BlobGetRefusal, BlobGot, POLICY_MEDIA_TYPE, PermissionRefusal, PermissionReply,
};

/// The largest message either side sends on a stream, by default: 4 MiB.
pub const DEFAULT_MAX_MESSAGE_BYTES: u64 = 4 * 1024 * 1024;

/// How many outbox items may be unacknowledged on a stream at once, by default.
pub const DEFAULT_MAX_IN_FLIGHT_EVENTS: u32 = 1024;

/// How many bytes of outbox items may be unacknowledged on a stream at once, by default: 4 MiB.
pub const DEFAULT_MAX_IN_FLIGHT_BYTES: u64 = 4 * 1024 * 1024;

/// The limits a `Hello` answer gives the runner for its session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLimits {
    /// The largest message either side sends on the stream, in bytes.
    pub max_message_bytes: u64,
    /// The largest blob the plane stores, in bytes.
    pub max_blob_bytes: u64,
    /// How many outbox items may be unacknowledged on the stream at once.
    pub max_in_flight_events: u32,
    /// How many bytes of outbox items may be unacknowledged at once.
    pub max_in_flight_bytes: u64,
    /// How long the plane holds a claim before it answers that there is no work.
    pub claim_wait: Duration,
}

/// A runner link's timings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSettings {
    /// The lease a claim grants and a heartbeat renews; also the window a runner must have
    /// been seen within to be live.
    pub lease: Duration,
    /// How long a claim with nothing to take waits before it answers `NoWork`.
    pub claim_wait: Duration,
    /// The longest wait between two takes of a waiting claim, the fallback when a notification
    /// is lost, and the wait before the notification connection is opened again.
    pub poll: Duration,
}

/// Why a claim was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimRefusal {
    /// The runner only watches.
    Observer,
    /// The runner is draining.
    Draining,
    /// The runner is paused.
    Paused,
    /// The runner's harness account is throttled.
    Throttled,
    /// One of the runner's budget limits is at or above 100 % and has not reset.
    BudgetExhausted,
}

/// The answer to a claim.
#[derive(Clone, Debug, PartialEq)]
pub enum ClaimAnswer {
    /// The jobs taken, each with its lease.
    Assignments(Vec<Assignment>),
    /// Nothing was assigned within the claim wait.
    NoWork,
    /// The runner may not claim now.
    Refused(ClaimRefusal),
}

/// One held attempt's lease after a heartbeat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseState {
    /// Renewed until this RFC 3339 time, in plane time, never later than the stored expiry.
    Renewed {
        /// The expiry.
        expires_at: String,
    },
    /// The fence is not current: the runner aborts the attempt.
    Revoked,
}

/// The answer to a heartbeat.
#[derive(Debug)]
pub struct HeartbeatAnswer {
    /// One state per held attempt, in the heartbeat's order.
    pub leases: Vec<(Fence, LeaseState)>,
    /// The plane's clock, read before the renewal.
    pub plane_time: SystemTime,
    /// The presence fields that did not read and were stored failing closed, by name.
    pub unreadable: Vec<&'static str>,
    /// The presence write's failure, when it failed; the leases were renewed all the same.
    pub presence_failed: Option<PgJobQueueError>,
}

/// The answer to a `Hello`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelloOutcome {
    /// The runner's presence was written.
    Accepted {
        /// What the presence write did.
        presence: PresenceWritten,
        /// The acknowledgement watermark of the runner's outbox epoch: the highest seq below
        /// which every seq is committed, 0 when nothing is acknowledged.
        acked_seq: u64,
        /// The session's limits.
        limits: SessionLimits,
    },
    /// The runner is revoked; nothing was written.
    Revoked,
    /// A remote the runner lists is not among its project's repositories; nothing was written.
    RepositoryMismatch {
        /// The remote, as the runner gave it.
        remote: String,
    },
}

/// Why a runner link call failed.
#[derive(Debug, thiserror::Error)]
pub enum RunnerLinkError {
    /// The job queue failed.
    #[error("the job queue failed")]
    Queue(#[from] PgJobQueueError),
    /// The runner registry failed.
    #[error("the runner registry failed")]
    Registry(#[source] RegistryError),
    /// A claim asked for no slots.
    #[error("a claim must ask for at least one slot")]
    NoSlots,
    /// The runner is not registered.
    #[error("runner {} is not registered", .0.0)]
    UnknownRunner(RunnerId),
    /// The runner is revoked.
    #[error("runner {} is revoked", .0.0)]
    Revoked(RunnerId),
    /// The runner's last `Hello` was not in observe mode, so it may not send events to ingest.
    #[error("runner {} is not observing", .0.0)]
    NotObserving(RunnerId),
    /// The job log failed.
    #[error("the job log failed")]
    Log(#[source] PgJobLogError),
    /// The blob put was refused; nothing was stored.
    #[error("the blob was refused")]
    BlobRefused(#[source] Refusal),
    /// The blob store failed.
    #[error("the blob store failed")]
    Blob(#[source] PgBlobError),
    /// A runner directive's stored body does not decode; it is not stamped as sent, and its feed
    /// skips it from then on.
    #[error("runner directive {} does not decode", .0.0)]
    UndecodableRunnerDirective(DirectiveId),
}

impl RunnerLinkError {
    /// Whether what the call sent may have been committed all the same: a commit, or a write
    /// outside a transaction, of the queue, the registry or the job log that got no answer.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Queue(PgJobQueueError::Unanswered(error)) => error.may_have_committed(),
            Self::Registry(error) => error.may_have_committed(),
            Self::Log(error) => error.may_have_committed(),
            _ => false,
        }
    }
}

/// What a runner link reports.
#[derive(Debug)]
pub enum LinkReport<'a> {
    /// A notification connection, the queue's or the directives', failed or got no answer;
    /// waiting claims and open directive feeds poll until it is open again.
    ListenFailed(&'a listen::ListenError),
    /// A claimed job's payload gave no work, so its attempt failed.
    Undecodable {
        /// The job.
        job: &'a JobId,
        /// Why.
        error: String,
    },
    /// A claimed stage job's work item has no pinned policy, so its attempt failed.
    NoPolicy {
        /// The job.
        job: &'a JobId,
    },
    /// A claimed stage job's pinned policy or item rules could not be read, so its attempt
    /// failed and the take went on with the other jobs.
    PolicyUnread {
        /// The job.
        job: &'a JobId,
        /// Why.
        error: String,
    },
    /// The runner's project has no resolved sources, so its claim took nothing and answered
    /// `NoWork` after its claim wait.
    SourcesUnresolved {
        /// The runner.
        runner: &'a RunnerId,
        /// Its project.
        project: &'a ProjectId,
        /// Why the project's sources could not be resolved; `None` when the link was given
        /// nothing for the project.
        error: Option<&'a str>,
    },
    /// Failing an undecodable job's attempt failed.
    FailFailed {
        /// The job.
        job: &'a JobId,
        /// The error.
        error: &'a PgJobQueueError,
    },
}

/// The plane's side of runner streams, on one plane instance.
pub struct RunnerLink {
    queue: PgJobQueue,
    registry: PgRegistry,
    log: PgJobLog,
    blobs: PgBlobs,
    item_rules: PgItemRules,
    instance: String,
    settings: LinkSettings,
    retries: RetrySettings,
    sources: ResolvedProjectSources,
    wake: Arc<Notify>,
    directive_wake: Arc<Notify>,
    report: Arc<dyn Fn(&LinkReport<'_>) + Send + Sync>,
    _tasks: JoinSet<()>,
}

impl std::fmt::Debug for RunnerLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunnerLink")
            .field("instance", &self.instance)
            .field("settings", &self.settings)
            .finish()
    }
}

impl RunnerLink {
    /// Starts a link on `queue` for the plane instance `instance`, with `settings`, failing an
    /// undecodable claimed job under `retries`. It listens for `NOTIFY msw_jobs` on a connection
    /// of its own to the database of `listen`, and wakes every waiting claim on each, and for
    /// `NOTIFY msw_directives` on another, and wakes every open directive feed on each. Every
    /// failure it does not return is given to `report`.
    pub fn start(
        queue: PgJobQueue,
        listen: Config,
        instance: impl Into<String>,
        settings: LinkSettings,
        retries: RetrySettings,
        report: impl Fn(&LinkReport<'_>) + Send + Sync + 'static,
    ) -> Self {
        let report: Arc<dyn Fn(&LinkReport<'_>) + Send + Sync> = Arc::new(report);
        let wake = Arc::new(Notify::new());
        let heard = Arc::new(Notify::new());
        let directive_wake = Arc::new(Notify::new());
        let directive_heard = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        tasks.spawn(listen::listen(
            listen.clone(),
            listen::RUNNER_DIRECTIVE_CHANNEL,
            Arc::clone(&directive_heard),
            settings.poll,
            {
                let report = Arc::clone(&report);
                move |error: &listen::ListenError| report(&LinkReport::ListenFailed(error))
            },
        ));
        tasks.spawn({
            let directive_wake = Arc::clone(&directive_wake);
            async move {
                loop {
                    directive_heard.notified().await;
                    directive_wake.notify_waiters();
                }
            }
        });
        tasks.spawn(listen::listen(
            listen,
            listen::QUEUE_CHANNEL,
            Arc::clone(&heard),
            settings.poll,
            {
                let report = Arc::clone(&report);
                move |error: &listen::ListenError| report(&LinkReport::ListenFailed(error))
            },
        ));
        tasks.spawn({
            let wake = Arc::clone(&wake);
            async move {
                loop {
                    heard.notified().await;
                    wake.notify_waiters();
                }
            }
        });
        Self {
            registry: PgRegistry::new(queue.pool().clone()).with_bounds(queue.bounds().clone()),
            log: PgJobLog::new(queue.pool().clone()),
            blobs: PgBlobs::new(queue.pool().clone()),
            item_rules: PgItemRules::new(queue.clone()),
            queue,
            instance: instance.into(),
            settings,
            retries,
            sources: ResolvedProjectSources::new(),
            wake,
            directive_wake,
            report,
            _tasks: tasks,
        }
    }

    /// This link, checking runners' remotes at `Hello` on the git host `git` in place of
    /// `github.com`.
    pub fn with_git_host(mut self, git: GitHost) -> Self {
        self.registry = self.registry.with_git_host(git);
        self
    }

    /// This link, filling each stage and step job it hands out with its runner's project's
    /// resolved `sources`. A link not given a project's sources takes nothing for its runners.
    pub fn with_sources(mut self, sources: ResolvedProjectSources) -> Self {
        self.sources = sources;
        self
    }

    /// Answers the `hello` of the registered `runner` the session authenticated, which lists
    /// the stores it holds by their `remotes` and sends from outbox epoch `outbox_epoch`: answers
    /// [`HelloOutcome::Revoked`] for a revoked runner, checks every remote against its
    /// project's repositories, then records its capabilities, then writes its presence, and
    /// answers the epoch's acknowledged seq and the session limits. A revoked runner or a
    /// mismatch writes nothing, and a failure before the presence write leaves the runner not
    /// live. A revocation that races the presence write is answered `Revoked` too.
    /// [`RunnerLinkError::UnknownRunner`] for a runner that is not registered.
    pub async fn hello(
        &self,
        runner: &RunnerId,
        hello: &Hello,
        remotes: &[String],
        outbox_epoch: &str,
    ) -> Result<HelloOutcome, RunnerLinkError> {
        let unknown = || RunnerLinkError::UnknownRunner(runner.clone());
        match self.registration(runner).await? {
            None => return Err(unknown()),
            Some(RunnerRegistration { revoked: true, .. }) => return Ok(HelloOutcome::Revoked),
            Some(_) => {}
        }
        match self.registry.check_remotes(runner, remotes).await {
            Ok(_) => {}
            Err(RegistryError::RepositoryMismatch { remote }) => {
                return Ok(HelloOutcome::RepositoryMismatch { remote });
            }
            Err(RegistryError::UnknownRunner(_)) => return Err(unknown()),
            Err(error) => return Err(RunnerLinkError::Registry(error)),
        }
        // Capabilities first: a failure here leaves the runner not live, and a retried Hello
        // finds them identical and adds nothing.
        match self
            .registry
            .record_capabilities(runner, &capabilities_json(hello))
            .await
        {
            Ok(_) => {}
            // Read under the runner row's lock: a revocation since the check above.
            Err(RegistryError::Revoked(_)) => return Ok(HelloOutcome::Revoked),
            Err(RegistryError::UnknownRunner(_)) => return Err(unknown()),
            Err(error) => return Err(RunnerLinkError::Registry(error)),
        }
        let Some(presence) = self
            .queue
            .hello_presence(runner, hello, &self.instance, self.settings.lease)
            .await?
        else {
            // The presence write skips a revoked runner, so a revocation since the check above
            // is answered as one.
            return match self.registration(runner).await? {
                Some(RunnerRegistration { revoked: true, .. }) => Ok(HelloOutcome::Revoked),
                _ => Err(unknown()),
            };
        };
        let acked_seq = self
            .log
            .acked_seq(runner, outbox_epoch)
            .await
            .map_err(RunnerLinkError::Log)?
            .unwrap_or(0);
        Ok(HelloOutcome::Accepted {
            presence,
            acked_seq,
            limits: self.limits(),
        })
    }

    /// The limits every session gets: the defaults, the blob store's size limit and the claim
    /// wait.
    fn limits(&self) -> SessionLimits {
        SessionLimits {
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
            max_blob_bytes: self.blobs.max_bytes(),
            max_in_flight_events: DEFAULT_MAX_IN_FLIGHT_EVENTS,
            max_in_flight_bytes: DEFAULT_MAX_IN_FLIGHT_BYTES,
            claim_wait: self.settings.claim_wait,
        }
    }

    /// `runner`'s registration, `None` when it is not registered.
    async fn registration(
        &self,
        runner: &RunnerId,
    ) -> Result<Option<RunnerRegistration>, RunnerLinkError> {
        self.registry
            .runner_registration(runner)
            .await
            .map_err(RunnerLinkError::Registry)
    }

    /// `runner`'s registration when it is registered and not revoked;
    /// [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`] otherwise.
    async fn admitted(&self, runner: &RunnerId) -> Result<RunnerRegistration, RunnerLinkError> {
        match self.registration(runner).await? {
            None => Err(RunnerLinkError::UnknownRunner(runner.clone())),
            Some(RunnerRegistration { revoked: true, .. }) => {
                Err(RunnerLinkError::Revoked(runner.clone()))
            }
            Some(registration) => Ok(registration),
        }
    }

    /// A feed of `runner`'s directives, which yields its unsettled ones first and then each new
    /// one as its issuing transaction commits, each once per feed, woken by this link's directive
    /// listener and at least every poll. [`RunnerLinkError::UnknownRunner`] or
    /// [`RunnerLinkError::Revoked`] before a feed opens.
    pub async fn directive_feed(
        &self,
        runner: &RunnerId,
    ) -> Result<RunnerDirectiveFeed, RunnerLinkError> {
        self.admitted(runner).await?;
        Ok(RunnerDirectiveFeed::new(
            self.queue.clone(),
            Arc::clone(&self.directive_wake),
            self.settings.poll,
            runner.clone(),
        ))
    }

    /// Settles `runner`'s directive that `receipt` names with the receipt's disposition, unless
    /// a receipt settled it already, and answers which: a replay, or a later receipt with another
    /// disposition, changes nothing, and a directive the runner was never issued is
    /// [`RunnerReceiptSettled::Unknown`]. An unspecified or unknown disposition is
    /// [`PgJobQueueError::OutOfRange`], with nothing written. [`RunnerLinkError::UnknownRunner`]
    /// or [`RunnerLinkError::Revoked`] before anything is written.
    pub async fn settle_directive(
        &self,
        runner: &RunnerId,
        receipt: &DirectiveReceipt,
    ) -> Result<RunnerReceiptSettled, RunnerLinkError> {
        self.admitted(runner).await?;
        Ok(self.queue.settle_runner_directive(runner, receipt).await?)
    }

    /// How `runner`'s directive `id` stands for its delivery: delivered only once a receipt
    /// settled it, whether a feed handed it to a stream or not; `None` when the runner has no
    /// such directive. [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`] first.
    pub async fn directive_delivery(
        &self,
        runner: &RunnerId,
        id: &DirectiveId,
    ) -> Result<Option<RunnerDirectiveDelivery>, RunnerLinkError> {
        self.admitted(runner).await?;
        Ok(self.queue.runner_directive_delivery(runner, id).await?)
    }

    /// Stores `bytes` under `sha256` for `runner`, once the blob store's check accepts them; a
    /// put of bytes already stored succeeds and changes nothing.
    /// [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`] before anything is
    /// stored, [`RunnerLinkError::BlobRefused`] for a put the store refuses.
    pub async fn put_blob(
        &self,
        runner: &RunnerId,
        sha256: &str,
        bytes: &[u8],
    ) -> Result<(), RunnerLinkError> {
        self.admitted(runner).await?;
        self.blobs
            .put(sha256, bytes)
            .await
            .map_err(|error| match error {
                PutError::Refused(refusal) => RunnerLinkError::BlobRefused(refusal),
                PutError::Store(error) => RunnerLinkError::Blob(error),
            })
    }

    /// Renews every attempt the heartbeat `hb` of `runner` holds, then writes its presence, and
    /// answers one lease state per held attempt with the plane's clock. [`RunnerLinkError::Revoked`] for a revoked
    /// runner, with nothing renewed: the renewal locks the runner's row `FOR SHARE`, so a
    /// revocation committed during the call is seen too.
    pub async fn heartbeat(
        &self,
        runner: &RunnerId,
        hb: &Heartbeat,
    ) -> Result<HeartbeatAnswer, RunnerLinkError> {
        if let Some(RunnerRegistration { revoked: true, .. }) = self.registration(runner).await? {
            return Err(RunnerLinkError::Revoked(runner.clone()));
        }
        let plane_time = self.queue.plane_time().await?;
        let fences: Vec<Fence> = hb
            .held
            .iter()
            .map(|held| Fence {
                attempt: AttemptId(held.attempt_id.clone()),
                lease_epoch: LeaseEpoch(held.lease_epoch),
            })
            .collect();
        let revoked = self
            .queue
            .renew_unless_revoked(runner, fences.clone(), self.settings.lease)
            .await?
            .ok_or_else(|| RunnerLinkError::Revoked(runner.clone()))?;
        let expires_at = rfc3339(plane_time + self.settings.lease);
        let leases = fences
            .into_iter()
            .map(|fence| {
                let state = if revoked.contains(&fence) {
                    LeaseState::Revoked
                } else {
                    LeaseState::Renewed {
                        expires_at: expires_at.clone(),
                    }
                };
                (fence, state)
            })
            .collect();
        let (unreadable, presence_failed) = match self
            .queue
            .heartbeat_presence(runner, hb, &self.instance, self.settings.lease)
            .await
        {
            Ok(Some(written)) if written.throttle_unreadable => (vec!["throttled_until"], None),
            Ok(_) => (Vec::new(), None),
            Err(error) => (Vec::new(), Some(error)),
        };
        Ok(HeartbeatAnswer {
            leases,
            plane_time,
            unreadable,
            presence_failed,
        })
    }

    /// Takes up to `slots` of the jobs assigned to `runner`, each under a lease, waiting up to
    /// the claim wait outside the lock when there are none.
    /// [`RunnerLinkError::UnknownRunner`] or [`RunnerLinkError::Revoked`] with nothing taken:
    /// each take locks the runner's row `FOR SHARE`, so a revocation committed while the claim
    /// waits is seen too. Every job taken carries the runner's project's resolved sources. A
    /// runner whose project's sources failed to resolve, or are missing from the table, takes
    /// nothing, and the claim answers `NoWork` after its claim wait.
    pub async fn claim(
        &self,
        runner: &RunnerId,
        slots: u32,
    ) -> Result<ClaimAnswer, RunnerLinkError> {
        if slots == 0 {
            return Err(RunnerLinkError::NoSlots);
        }
        let registration = self.admitted(runner).await?;
        let presence = self
            .queue
            .runner_presence(runner)
            .await?
            .ok_or_else(|| RunnerLinkError::UnknownRunner(runner.clone()))?;
        let refusal = match (presence.mode, presence.state) {
            (RunnerMode::Observer, _) => Some(ClaimRefusal::Observer),
            (_, RunnerState::Draining) => Some(ClaimRefusal::Draining),
            (_, RunnerState::Paused) => Some(ClaimRefusal::Paused),
            _ if presence.throttled => Some(ClaimRefusal::Throttled),
            _ if presence.budget_exhausted => Some(ClaimRefusal::BudgetExhausted),
            _ => None,
        };
        if let Some(refusal) = refusal {
            return Ok(ClaimAnswer::Refused(refusal));
        }
        let sources = match self.sources.get(&registration.project) {
            Some(Ok(resolved)) => SourceRefs::from(resolved.refs()),
            unresolved => {
                (self.report)(&LinkReport::SourcesUnresolved {
                    runner,
                    project: &registration.project,
                    error: unresolved.and_then(|entry| entry.as_ref().err().map(String::as_str)),
                });
                tokio::time::sleep(self.settings.claim_wait).await;
                self.admitted(runner).await?;
                return Ok(ClaimAnswer::NoWork);
            }
        };
        let deadline = Instant::now() + self.settings.claim_wait;
        loop {
            let mut woken = pin!(self.wake.notified());
            woken.as_mut().enable();
            let assignments = self.take(runner, slots, &sources).await?;
            if !assignments.is_empty() {
                return Ok(ClaimAnswer::Assignments(assignments));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(ClaimAnswer::NoWork);
            }
            let wait = self.settings.poll.min(deadline - now);
            tokio::select! {
                () = woken => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// One take of up to `slots` of `runner`'s assigned jobs, mapped to assignments, each stage
    /// and step job carrying `sources` over whatever its payload holds; a job whose payload gives
    /// no work fails its attempt and is left out. [`RunnerLinkError::Revoked`], with nothing
    /// taken, for a revoked runner.
    async fn take(
        &self,
        runner: &RunnerId,
        slots: u32,
        sources: &SourceRefs,
    ) -> Result<Vec<Assignment>, RunnerLinkError> {
        let filter = TakeFilter {
            executor: Executor::Runner,
            runner: Some(runner.clone()),
            kinds: None,
            limit: slots,
            retries: self.retries.clone(),
        };
        let taken = self
            .queue
            .take_unless_revoked(filter, Holder::Runner(runner.clone()), self.settings.lease)
            .await?
            .ok_or_else(|| RunnerLinkError::Revoked(runner.clone()))?;
        let mut assignments = Vec::with_capacity(taken.len());
        for taken in taken {
            let work = match work_from_payload(&taken.job, &taken.fence) {
                Ok(Work::Stage(mut stage)) => {
                    match self.stage_policy(&taken.job.scope, &stage.stage).await {
                        Ok(Some((sha256, rules))) => {
                            stage.policy_sha256 = sha256;
                            stage.item_rules = rules;
                            stage.sources = Some(sources.clone());
                            Ok(Work::Stage(stage))
                        }
                        Err(error) => {
                            let error = error.to_string();
                            (self.report)(&LinkReport::PolicyUnread {
                                job: &taken.job.id,
                                error: error.clone(),
                            });
                            self.fail_taken(&taken, json!({ "error": error })).await;
                            continue;
                        }
                        Ok(None) => {
                            (self.report)(&LinkReport::NoPolicy { job: &taken.job.id });
                            self.fail_taken(&taken, json!({ "error": "no pinned policy" }))
                                .await;
                            continue;
                        }
                    }
                }
                Ok(Work::Step(mut step)) => {
                    step.sources = Some(sources.clone());
                    Ok(Work::Step(step))
                }
                other => other,
            };
            match work {
                Ok(work) => {
                    let expires_at = taken
                        .job
                        .lease
                        .as_ref()
                        .map(|lease| whole_seconds(lease.expires_at));
                    assignments.push(Assignment {
                        work: Some(work),
                        lease: Some(Lease {
                            epoch: taken.fence.lease_epoch.0,
                            expires_at,
                        }),
                        ..Assignment::default()
                    });
                }
                Err(error) => {
                    (self.report)(&LinkReport::Undecodable {
                        job: &taken.job.id,
                        error: error.to_string(),
                    });
                    self.fail_taken(&taken, json!({ "error": error.to_string() }))
                        .await;
                }
            }
        }
        Ok(assignments)
    }

    /// Fails the attempt of `taken` with `usage`, reporting a failure to fail it.
    async fn fail_taken(&self, taken: &Taken, usage: serde_json::Value) {
        let retries = self.retries.for_kind(taken.job.kind);
        match self
            .queue
            .fail(
                taken.fence.clone(),
                AttemptOutcomeKind::Failed,
                usage,
                retries,
            )
            .await
        {
            Ok(Fenced::Accepted(_) | Fenced::Stale) => {}
            Err(error) => (self.report)(&LinkReport::FailFailed {
                job: &taken.job.id,
                error: &error,
            }),
        }
    }
}

/// `time`'s seconds since the Unix epoch, rounded down, 0 before it.
fn unix_seconds(time: SystemTime) -> u64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// `time` as RFC 3339 in whole seconds, rounded down, so it is never later than `time`.
fn rfc3339(time: SystemTime) -> String {
    format_utc_seconds(unix_seconds(time))
}

/// `time` as a timestamp in whole seconds, rounded down, so it is never later than `time`.
fn whole_seconds(time: SystemTime) -> Timestamp {
    Timestamp {
        seconds: i64::try_from(unix_seconds(time)).unwrap_or(i64::MAX),
        nanos: 0,
    }
}
