//! The conformance suite: the scenario list's link-level cases, run against
//! any [`PlaneLink`] through the [`ConformanceTarget`] its implementation
//! provides (the runner protocol design on #156, §12.2 and §13; #152 §5
//! rule 5).
//!
//! [`run`] interprets each scenario named in [`LINK_LEVEL`] from
//! [`SCENARIOS`], on a fresh target per case, and returns a [`Report`] with
//! one [`Case`] per scenario name. Every message the link returns,
//! `HelloAccepted`, `HelloRejected`, `Assignment`, `Directive` and
//! `Credential`, passes its receive check ([`Receive::receive`]) before the
//! suite reads it, so a link that returns a malformed message fails the case.
//!
//! # What the suite proves
//!
//! The suite plays the runner: it keeps the outbox, assigning each event's
//! `seq` from 1 on a fresh outbox epoch, binds each symbolic attempt to the
//! ids it mints, holds the leases it was assigned, and heartbeats every
//! `SessionTimings.heartbeat_seconds` while time passes on a connected link.
//! A runner's expectation, such as `RunnerResendsFrom` or
//! `RunnerAbortsAttempt`, is therefore something the suite does, not
//! something it checks. The suite proves the link's side: what the link
//! returns, what the plane stored, what it acknowledged and which leases it
//! holds. It does not prove runner behaviour.
//!
//! The plane side goes through the target: plane actions and faults are its
//! hooks, and the plane-side expectations read its observations, `events`
//! and `attempt`. A revoked lease is seen only that way, since
//! [`PlaneLink::heartbeat`] returns directives and no lease states.
//!
//! # What it leaves to the remote link
//!
//! The scenarios whose steps happen below the trait, inside a remote link's
//! transport, are not link-level: `superseded_stream`, `seq_gap`,
//! `need_blobs` and `token_refresh`. A step [`is_transport_only`] fails its
//! case. `RunnerUploadsBlob` is a no-op here, since the blob calls sit below
//! the trait; so `directive_latency` checks the cancel after a replay of
//! 1000 events, and only the remote link against the fake plane (#198) proves
//! that the cancel overlaps the replay and the blob upload.
//!
//! # Waiting
//!
//! The suite never waits on a timer. Before it reads `acked`, the target's
//! observations or the directive notify, it awaits
//! [`ConformanceTarget::settle`], then reads once; an enabled
//! `directive_notify` future is polled once with a no-op waker.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Waker};
use std::time::{Duration, SystemTime};

use sha2::{Digest as _, Sha256};

use crate::check::{Receive, ReceiveError};
use crate::fakes::plane::{AttemptRecord, AttemptState, StoredEvent};
use crate::fakes::scenarios::{
    Action, Attempt, Expectation, Fault, Outcome, SCENARIOS, Scenario, Step, WorkStep,
};
use crate::link::PlaneLink;
use crate::prost_types::Timestamp;
use crate::runner::v1 as wire;

/// The scenarios the suite runs, in [`SCENARIOS`] order: #152 §5 rule 5's
/// five cases first, then the protocol's cases that the trait shows.
pub const LINK_LEVEL: &[&str] = &[
    "reconnect_and_replay",
    "lease_lost_mid_step",
    "duplicate_assignment",
    "cancel_during_commit",
    "push_credential_expired",
    "plane_restart_within_grace",
    "plane_restart_beyond_grace",
    "stale_event_after_regrant",
    "upgrade_required",
    "new_outbox_epoch",
    "directive_latency",
];

/// What an implementation provides beside its [`PlaneLink`] for the suite:
/// the link itself, the plane-side actions and faults a scenario needs, and
/// the plane-side observations its expectations read.
///
/// Attempts are named by the ids the suite mints and passes to
/// [`assign`](Self::assign). Every async member returns once its effect is in
/// place.
pub trait ConformanceTarget {
    /// The link under test.
    type Link: PlaneLink;

    /// The link under test, connected to this target's plane.
    fn link(&self) -> &Self::Link;

    /// A `Hello` the plane accepts. The suite sets its `outbox_epoch`,
    /// `first_unacked_seq`, `last_seq` and `held_attempts`.
    fn hello_template(&self) -> wire::Hello;

    /// A protocol minor below the plane's minimum, which it rejects with
    /// `upgrade_required`.
    fn outdated_protocol_minor(&self) -> u32;

    /// The `HelloRejected` a link error carries, if it is a rejected `Hello`.
    fn hello_rejected(
        &self,
        error: &<Self::Link as PlaneLink>::Error,
    ) -> Option<wire::HelloRejected>;

    /// Whether the link fires [`PlaneLink::directive_notify`] when the plane
    /// issues a directive. `LocalPlane` does not, so the suite then checks
    /// that the next heartbeat returns the directive instead.
    fn fires_directive_notify(&self) -> bool;

    /// Queues an assignment of `attempt_id` of `job_id` under lease `epoch`
    /// for the runner's next claim, which then returns it.
    fn assign(&self, job_id: &str, attempt_id: &str, epoch: u64)
    -> impl Future<Output = ()> + Send;

    /// Revokes the attempt's lease.
    fn revoke_lease(&self, attempt_id: &str) -> impl Future<Output = ()> + Send;

    /// Grants the attempt again under the higher lease `epoch`, to another
    /// holder, so this runner's lease is gone.
    fn regrant_lease(&self, attempt_id: &str, epoch: u64) -> impl Future<Output = ()> + Send;

    /// Issues a `Cancel` directive for the attempt at its current epoch.
    fn issue_cancel(&self, attempt_id: &str) -> impl Future<Output = ()> + Send;

    /// Makes the plane answer the next push credential request for the
    /// attempt, while it holds the request's lease, with a credential that
    /// expires `expires_in` after the plane clock's current time.
    fn grant_push_credential(
        &self,
        attempt_id: &str,
        expires_in: Duration,
    ) -> impl Future<Output = ()> + Send;

    /// Makes the plane store the runner's events without acknowledging them,
    /// until its next accepted `Hello`.
    fn withhold_acks(&self) -> impl Future<Output = ()> + Send;

    /// Moves the plane clock forward by `by`.
    fn advance(&self, by: Duration) -> impl Future<Output = ()> + Send;

    /// Restarts the plane with its state kept, extending each live lease to
    /// at least the 120 s grace, and drops the connection.
    fn restart_plane(&self) -> impl Future<Output = ()> + Send;

    /// Restarts the runner process: the link's connection drops, and the next
    /// call after [`PlaneLink::hello`] runs on a new one.
    fn restart_runner(&self) -> impl Future<Output = ()> + Send;

    /// Drops the connection on both sides.
    fn drop_connection(&self) -> impl Future<Output = ()> + Send;

    /// Returns once the plane has handled everything the link sent before the
    /// call, and the link has taken in everything the plane sent in answer,
    /// acknowledgements and directive notifications included, so a single
    /// read of [`PlaneLink::acked`], the notify or an observation sees it.
    fn settle(&self) -> impl Future<Output = ()> + Send;

    /// The plane clock's current time.
    fn now(&self) -> SystemTime;

    /// The runner's stored events, fenced ones included, in arrival order.
    fn events(&self) -> Vec<StoredEvent>;

    /// The attempt's row in the plane's lease table.
    fn attempt(&self, attempt_id: &str) -> Option<AttemptRecord>;
}

/// Whether `step` happens below the trait, inside a remote link's transport,
/// so the suite cannot interpret it.
pub fn is_transport_only(step: &Step) -> bool {
    matches!(
        step,
        Step::Fault(
            Fault::ConnectionGoesHalfOpen
                | Fault::PlaneLosesUncommittedBlobs
                | Fault::RunnerSkipsSeq
        ) | Step::Expect(
            Expectation::OldStreamSuperseded
                | Expectation::PlaneRequestsResend { .. }
                | Expectation::PlaneAsksForBlobs { .. }
                | Expectation::RunnerReuploadsBlobs { .. }
                | Expectation::RunnerReauthenticates
                | Expectation::StreamStaysOpen
        )
    )
}

/// The result of a run: one case per name in [`LINK_LEVEL`], in its order.
#[derive(Debug)]
pub struct Report {
    /// The cases.
    pub cases: Vec<Case>,
}

impl Report {
    /// Whether every case passed.
    pub fn passed(&self) -> bool {
        self.cases.iter().all(|case| case.result.is_ok())
    }

    /// The case of the scenario named `scenario`.
    pub fn case(&self, scenario: &str) -> Option<&Case> {
        self.cases.iter().find(|case| case.scenario == scenario)
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for case in &self.cases {
            match &case.result {
                Ok(()) => writeln!(f, "{}: passed", case.scenario)?,
                Err(failure) => writeln!(f, "{}: failed {failure}", case.scenario)?,
            }
        }
        Ok(())
    }
}

/// One scenario's result.
#[derive(Debug)]
pub struct Case {
    /// The scenario's name.
    pub scenario: &'static str,
    /// Whether it passed, and why not.
    pub result: Result<(), Failure>,
}

/// Why a case failed.
#[derive(Debug)]
pub enum Failure {
    /// No scenario in [`SCENARIOS`] has the name.
    UnknownScenario,
    /// A step failed.
    Step {
        /// The step's index in the scenario.
        index: usize,
        /// The step.
        step: Step,
        /// Why it failed.
        reason: Reason,
    },
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::UnknownScenario => f.write_str("as no scenario has the name"),
            Failure::Step {
                index,
                step,
                reason,
            } => write!(f, "at step {index}, {step:?}: {reason}"),
        }
    }
}

/// Why a step failed.
#[derive(Debug)]
pub enum Reason {
    /// A link call failed.
    Link {
        /// The [`PlaneLink`] method called.
        call: &'static str,
        /// The link's error.
        error: Box<dyn StdError + Send + Sync>,
    },
    /// A message the link returned failed its receive check.
    Receive {
        /// The [`PlaneLink`] method that returned it.
        call: &'static str,
        /// The violation.
        error: ReceiveError,
    },
    /// The step happens below the trait ([`is_transport_only`]).
    TransportOnly,
    /// An expectation, or a precondition of the step, does not hold.
    Unmet(String),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::Link { call, error } => write!(f, "{call} failed: {error}"),
            Reason::Receive { call, error } => {
                write!(
                    f,
                    "{call} returned a message the receive checks refuse: {error}"
                )
            }
            Reason::TransportOnly => f.write_str("the step is not link-level"),
            Reason::Unmet(detail) => f.write_str(detail),
        }
    }
}

/// Runs every scenario in [`LINK_LEVEL`], each against a fresh target from
/// `new_target`, and reports each by name.
pub async fn run<T, F, Fut>(mut new_target: F) -> Report
where
    T: ConformanceTarget,
    F: FnMut() -> Fut,
    Fut: Future<Output = T>,
{
    let mut cases = Vec::with_capacity(LINK_LEVEL.len());
    for &name in LINK_LEVEL {
        let result = match SCENARIOS.iter().find(|scenario| scenario.name == name) {
            None => Err(Failure::UnknownScenario),
            Some(scenario) => {
                let target = new_target().await;
                run_case(scenario, &target).await
            }
        };
        cases.push(Case {
            scenario: name,
            result,
        });
    }
    Report { cases }
}

#[expect(
    clippy::result_large_err,
    reason = "a conformance case fails once and ends; boxing the public Failure buys nothing"
)]
async fn run_case<T: ConformanceTarget>(scenario: &Scenario, target: &T) -> Result<(), Failure> {
    let mut runner = Runner::new(target);
    for (index, step) in scenario.steps.iter().enumerate() {
        runner.step(step).await.map_err(|reason| Failure::Step {
            index,
            step: *step,
            reason,
        })?;
    }
    Ok(())
}

type Checked<T = ()> = Result<T, Reason>;

/// A future enabled on the link's directive notify.
type Notified = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The job every attempt of a case belongs to.
const JOB_ID: &str = "conformance-job";

/// The head a cancelled attempt reports.
const HEAD: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";

/// The commit a push credential request binds.
const PUSH_COMMIT: &str = "c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0";

/// The bytes of the record `RunnerSendsRecordPut` reports.
const RECORD: &[u8] = b"{\"conformance\":true}";

/// The ids the suite minted for a symbolic attempt, and the epoch it was
/// assigned under, as the runner sees it.
#[derive(Debug, Clone)]
struct Binding {
    job_id: String,
    attempt_id: String,
    epoch: u64,
}

/// An outbox item: the event, and the record's bytes for a `RecordPut`.
type Item = (wire::RunnerEvent, Option<Vec<u8>>);

/// The runner the suite plays.
struct Runner<'t, T: ConformanceTarget> {
    target: &'t T,
    epochs: u32,
    outbox_epoch: String,
    outbox: Vec<Item>,
    /// The highest acknowledged seq the runner knows of.
    acked: u64,
    connected: bool,
    heartbeat_seconds: u32,
    accepted: Option<wire::HelloAccepted>,
    rejection: Option<<T::Link as PlaneLink>::Error>,
    replay_from: Option<u64>,
    acks_withheld: bool,
    bindings: HashMap<&'static str, Binding>,
    held: Vec<&'static str>,
    push_pending: bool,
    push_rejections: u32,
    requests: u32,
    directives: Vec<wire::Directive>,
    receipted: Vec<String>,
    cancelled: Vec<&'static str>,
    notified: Option<Notified>,
    last_event: HashMap<(&'static str, u64), u64>,
    outcomes: HashMap<&'static str, u64>,
}

impl<'t, T: ConformanceTarget> Runner<'t, T> {
    fn new(target: &'t T) -> Self {
        Runner {
            target,
            epochs: 1,
            outbox_epoch: outbox_epoch(1),
            outbox: Vec::new(),
            acked: 0,
            connected: false,
            heartbeat_seconds: 0,
            accepted: None,
            rejection: None,
            replay_from: None,
            acks_withheld: false,
            bindings: HashMap::new(),
            held: Vec::new(),
            push_pending: false,
            push_rejections: 0,
            requests: 0,
            directives: Vec::new(),
            receipted: Vec::new(),
            cancelled: Vec::new(),
            notified: None,
            last_event: HashMap::new(),
            outcomes: HashMap::new(),
        }
    }

    fn link(&self) -> &'t T::Link {
        self.target.link()
    }

    async fn step(&mut self, step: &Step) -> Checked {
        if is_transport_only(step) {
            return Err(Reason::TransportOnly);
        }
        match *step {
            Step::Action(action) => self.act(action).await,
            Step::Fault(fault) => self.inject(fault).await,
            Step::Expect(expectation) => self.expect(expectation).await,
        }
    }

    async fn act(&mut self, action: Action) -> Checked {
        match action {
            Action::RunnerConnects => self.connect().await,
            Action::OutdatedRunnerConnects => {
                let mut hello = self.hello();
                hello.protocol_minor = self.target.outdated_protocol_minor();
                match self.link().hello(hello).await {
                    Ok(accepted) => {
                        self.accepted = Some(checked("hello", accepted)?);
                        self.rejection = None;
                    }
                    Err(error) => self.rejection = Some(error),
                }
                Ok(())
            }
            Action::RunnerEmitsEvents { count } => {
                for _ in 0..count {
                    let body = wire::runner_event::Body::Warning(wire::Warning {
                        message: "conformance".to_owned(),
                    });
                    self.emit(runner_level(body), None).await?;
                }
                Ok(())
            }
            Action::PlaneSendsAssignment { attempt, epoch } => {
                let duplicate = self
                    .bindings
                    .get(attempt.0)
                    .is_some_and(|binding| binding.epoch == epoch);
                self.assign(attempt, JOB_ID.to_owned(), epoch).await?;
                if !duplicate && !self.held.contains(&attempt.0) {
                    self.held.push(attempt.0);
                }
                Ok(())
            }
            Action::PlaneSendsSecondAttempt {
                attempt,
                running,
                epoch,
            } => {
                let job_id = self.binding(running)?.job_id;
                self.assign(attempt, job_id, epoch).await
            }
            Action::RunnerStartsStep { attempt, step } => {
                if step == WorkStep::Push {
                    self.push_pending = true;
                }
                let name = match step {
                    WorkStep::Commit => "commit",
                    WorkStep::Gates => "gates",
                    WorkStep::Push => "push",
                };
                let body = progress(wire::progress::Event::GateStarted(
                    wire::progress::GateStarted {
                        name: name.to_owned(),
                    },
                ));
                let epoch = self.binding(attempt)?.epoch;
                self.emit_fenced(attempt, epoch, body).await.map(drop)
            }
            Action::RunnerReportsProgress { attempt, epoch } => {
                let body = progress(wire::progress::Event::ContextUsage(
                    wire::progress::ContextUsage { used_percent: 50.0 },
                ));
                self.emit_fenced(attempt, epoch, body).await.map(drop)
            }
            // The blob calls sit below the trait.
            Action::RunnerUploadsBlob { .. } => Ok(()),
            Action::RunnerSendsRecordPut { attempt } => {
                let body = wire::runner_event::Body::Record(wire::RecordPut {
                    kind: "conformance".to_owned(),
                    version: 1,
                    sha256: sha256_hex(RECORD),
                    size: RECORD.len() as u64,
                });
                let binding = self.binding(attempt)?;
                let event = fenced(&binding, binding.epoch, body);
                let seq = self.emit(event, Some(RECORD.to_vec())).await?;
                self.last_event.insert((attempt.0, binding.epoch), seq);
                Ok(())
            }
            Action::PlaneRevokesLease { attempt } => {
                let id = self.binding(attempt)?.attempt_id;
                self.target.revoke_lease(&id).await;
                Ok(())
            }
            Action::PlaneRegrantsLease { attempt, epoch } => {
                let id = self.binding(attempt)?.attempt_id;
                self.target.regrant_lease(&id, epoch).await;
                Ok(())
            }
            Action::PlaneIssuesCancel { attempt } => {
                let id = self.binding(attempt)?.attempt_id;
                self.notified = Some(self.enable_notify());
                self.target.issue_cancel(&id).await;
                Ok(())
            }
            Action::PlaneGrantsPushCredential {
                attempt,
                expires_in_seconds,
            } => self.push_credential(attempt, expires_in_seconds).await,
            Action::TimePasses { seconds } => self.time_passes(seconds).await,
        }
    }

    async fn inject(&mut self, fault: Fault) -> Checked {
        match fault {
            Fault::ConnectionDrops => {
                self.target.drop_connection().await;
                self.connected = false;
            }
            Fault::RunnerRestarts => {
                self.target.restart_runner().await;
                self.connected = false;
            }
            Fault::RunnerLosesState => {
                self.target.restart_runner().await;
                self.connected = false;
                self.epochs += 1;
                self.outbox_epoch = outbox_epoch(self.epochs);
                self.outbox.clear();
                self.acked = 0;
                self.held.clear();
                self.replay_from = None;
                self.directives.clear();
            }
            Fault::PlaneRestarts => {
                self.target.restart_plane().await;
                self.connected = false;
            }
            Fault::PlaneWithholdsAcks => {
                self.target.withhold_acks().await;
                self.acks_withheld = true;
            }
            Fault::PushRejectedForAuthentication => self.push_rejections += 1,
            Fault::ConnectionGoesHalfOpen
            | Fault::PlaneLosesUncommittedBlobs
            | Fault::RunnerSkipsSeq => return Err(Reason::TransportOnly),
        }
        Ok(())
    }

    async fn expect(&mut self, expectation: Expectation) -> Checked {
        match expectation {
            Expectation::HelloAccepted { acked_seq } => {
                let Some(accepted) = &self.accepted else {
                    return unmet("no Hello was accepted");
                };
                if accepted.acked_seq != acked_seq {
                    return unmet(format!(
                        "HelloAccepted.acked_seq is {}, not {acked_seq}",
                        accepted.acked_seq
                    ));
                }
                Ok(())
            }
            Expectation::HelloRejectedUpgradeRequired => {
                let Some(error) = &self.rejection else {
                    return unmet("the outdated Hello was not rejected");
                };
                let Some(rejected) = self.target.hello_rejected(error) else {
                    return unmet(format!(
                        "the link's error for the outdated Hello carries no HelloRejected: {error}"
                    ));
                };
                let rejected = checked("hello", rejected)?;
                if rejected.status() != wire::HelloRejectionStatus::UpgradeRequired {
                    return unmet(format!(
                        "the outdated Hello was rejected {:?}, not upgrade_required",
                        rejected.status()
                    ));
                }
                Ok(())
            }
            // What the runner does, which the suite plays.
            Expectation::RunnerStopsReconnecting
            | Expectation::RunnerAbortsAttempt { .. }
            | Expectation::RunnerIgnoresDuplicate { .. } => Ok(()),
            Expectation::Acked { seq } => {
                self.target.settle().await;
                let acked = self.read_acked().await?;
                if acked != seq {
                    return unmet(format!("acked is {acked}, not {seq}"));
                }
                Ok(())
            }
            Expectation::RunnerResendsFrom { seq } => match self.replay_from {
                Some(from) if from == seq => Ok(()),
                Some(from) => unmet(format!("the replay started at {from}, not {seq}")),
                None => unmet(format!("nothing was resent, not from {seq}")),
            },
            Expectation::PlaneStoresEventsOnce { count } => {
                self.target.settle().await;
                let mut seqs: Vec<u64> = self
                    .target
                    .events()
                    .into_iter()
                    .filter(|event| event.outbox_epoch == self.outbox_epoch)
                    .map(|event| event.seq)
                    .collect();
                let stored = seqs.len();
                seqs.sort_unstable();
                seqs.dedup();
                if stored as u64 != count || seqs.len() != stored {
                    return unmet(format!(
                        "the plane holds {stored} events of the outbox epoch, {} distinct, not {count} each once",
                        seqs.len()
                    ));
                }
                Ok(())
            }
            Expectation::AttemptStarted { attempt } => {
                let epoch = self.binding(attempt)?.epoch;
                let body = wire::runner_event::Body::Started(wire::AttemptStarted {});
                self.emit_fenced(attempt, epoch, body).await.map(drop)
            }
            Expectation::StartFailedDuplicate { attempt } => {
                let epoch = self.binding(attempt)?.epoch;
                let body = wire::runner_event::Body::StartFailed(wire::AttemptStartFailed {
                    reason: wire::AttemptStartFailedReason::Duplicate.into(),
                    detail: String::new(),
                });
                let seq = self.emit_fenced(attempt, epoch, body).await?;
                self.target.settle().await;
                if self.stored_once(seq)?.fenced {
                    return unmet(format!("start_failed at seq {seq} was stored fenced"));
                }
                Ok(())
            }
            Expectation::LeaseKept { attempt, epoch } => {
                let binding = self.binding(attempt)?;
                if !self.held.contains(&attempt.0) || binding.epoch != epoch {
                    return unmet(format!(
                        "the runner does not hold attempt {} at epoch {epoch}",
                        attempt.0
                    ));
                }
                self.target.settle().await;
                let record = self.target.attempt(&binding.attempt_id);
                if !record
                    .as_ref()
                    .is_some_and(|record| holds(record, epoch, self.target.now()))
                {
                    return unmet(format!(
                        "the plane does not hold attempt {} at epoch {epoch}: {record:?}",
                        attempt.0
                    ));
                }
                Ok(())
            }
            Expectation::Outcome {
                attempt,
                epoch,
                outcome,
            } => self.outcome(attempt, epoch, outcome).await,
            Expectation::OutcomeCarriesHead { attempt } => {
                let Some(&seq) = self.outcomes.get(attempt.0) else {
                    return unmet(format!("attempt {} reported no outcome", attempt.0));
                };
                self.target.settle().await;
                let stored = self.stored_once(seq)?;
                let head = match &stored.event.body {
                    Some(wire::runner_event::Body::Outcome(outcome)) => outcome.head.as_deref(),
                    _ => None,
                };
                if head.is_none_or(str::is_empty) {
                    return unmet(format!("the stored outcome at seq {seq} carries no head"));
                }
                Ok(())
            }
            Expectation::EventFenced { attempt, epoch } => {
                let Some(&seq) = self.last_event.get(&(attempt.0, epoch)) else {
                    return unmet(format!(
                        "the runner reported no event of attempt {} at epoch {epoch}",
                        attempt.0
                    ));
                };
                self.target.settle().await;
                if !self.stored_once(seq)?.fenced {
                    return unmet(format!("the event at seq {seq} was stored unfenced"));
                }
                self.covered_by_acked(seq).await
            }
            Expectation::PlaneMarksLost { attempt, epoch } => {
                let id = self.binding(attempt)?.attempt_id;
                self.target.settle().await;
                match self.target.attempt(&id) {
                    Some(record)
                        if record.state == AttemptState::Lost && record.lease_epoch == epoch =>
                    {
                        Ok(())
                    }
                    record => unmet(format!(
                        "the plane does not hold attempt {} lost at epoch {epoch}: {record:?}",
                        attempt.0
                    )),
                }
            }
            Expectation::RunnerRequestsPushCredential { .. } => {
                self.push_pending = true;
                Ok(())
            }
            Expectation::DirectiveActedOnBeforeHeartbeat { attempt } => {
                self.target.settle().await;
                if self.target.fires_directive_notify() {
                    let Some(mut notified) = self.notified.take() else {
                        return unmet("no directive was issued");
                    };
                    if !poll_once(&mut notified) {
                        return unmet("directive_notify did not fire for the issued directive");
                    }
                }
                // The notify makes the runner heartbeat at once; without it,
                // the next heartbeat must bring the directive.
                self.fetch_cancel(attempt).await
            }
            Expectation::OldStreamSuperseded
            | Expectation::PlaneRequestsResend { .. }
            | Expectation::PlaneAsksForBlobs { .. }
            | Expectation::RunnerReuploadsBlobs { .. }
            | Expectation::RunnerReauthenticates
            | Expectation::StreamStaysOpen => Err(Reason::TransportOnly),
        }
    }

    /// Sends `hello` with the outbox state, checks the session's timings and
    /// resends the outbox from the acknowledged seq on.
    async fn connect(&mut self) -> Checked {
        let hello = self.hello();
        let accepted = self.link().hello(hello).await.map_err(link("hello"))?;
        let accepted = checked("hello", accepted)?;
        let timings = accepted.timings.unwrap_or_default();
        if timings.heartbeat_seconds == 0 || timings.heartbeat_seconds >= timings.lease_seconds {
            return unmet(format!(
                "SessionTimings.heartbeat_seconds is {} with lease_seconds {}: it must be non-zero and below the lease",
                timings.heartbeat_seconds, timings.lease_seconds
            ));
        }
        self.heartbeat_seconds = timings.heartbeat_seconds;
        self.acks_withheld = false;
        self.connected = true;
        self.acked = accepted.acked_seq;
        for directive in &accepted.pending_directives {
            self.keep(directive.clone());
        }
        let last = self.last_seq();
        let from = accepted.acked_seq.saturating_add(1);
        self.accepted = Some(accepted);
        self.replay_from = None;
        if from <= last {
            self.replay_from = Some(from);
            let replay: Vec<Item> = self.outbox[usize_of(from - 1)..].to_vec();
            for (event, bytes) in replay {
                self.send(event, bytes).await?;
            }
        }
        Ok(())
    }

    /// The template `Hello` with the outbox state and held attempts.
    fn hello(&self) -> wire::Hello {
        let mut hello = self.target.hello_template();
        let last = self.last_seq();
        hello.outbox_epoch = self.outbox_epoch.clone();
        hello.last_seq = last;
        hello.first_unacked_seq = if last > self.acked { self.acked + 1 } else { 0 };
        hello.held_attempts = self.held_attempts();
        hello
    }

    fn held_attempts(&self) -> Vec<wire::HeldAttempt> {
        self.held
            .iter()
            .filter_map(|label| self.bindings.get(label))
            .map(|binding| wire::HeldAttempt {
                attempt_id: binding.attempt_id.clone(),
                lease_epoch: binding.epoch,
                phase: "running".to_owned(),
            })
            .collect()
    }

    fn last_seq(&self) -> u64 {
        self.outbox.len() as u64
    }

    fn binding(&self, attempt: Attempt) -> Checked<Binding> {
        self.bindings
            .get(attempt.0)
            .cloned()
            .ok_or_else(|| Reason::Unmet(format!("attempt {} was never assigned", attempt.0)))
    }

    /// Queues the assignment at the plane, claims one slot and checks that
    /// exactly that assignment comes back.
    async fn assign(&mut self, attempt: Attempt, job_id: String, epoch: u64) -> Checked {
        let attempt_id = format!("conformance-attempt-{}", attempt.0);
        self.target.assign(&job_id, &attempt_id, epoch).await;
        let assignments = self.link().claim(1).await.map_err(link("claim"))?;
        let [assignment] = <[wire::Assignment; 1]>::try_from(assignments).map_err(|found| {
            Reason::Unmet(format!(
                "claim(1) returned {} assignments, not the one queued",
                found.len()
            ))
        })?;
        let assignment = checked("claim", assignment)?;
        let found = match &assignment.work {
            Some(wire::assignment::Work::Stage(stage)) => (&stage.job_id, &stage.attempt_id),
            Some(wire::assignment::Work::Step(step)) => (&step.job_id, &step.attempt_id),
            None => return unmet("the assignment carries no work"),
        };
        let found_epoch = assignment.lease.as_ref().map_or(0, |lease| lease.epoch);
        if (found.0.as_str(), found.1.as_str(), found_epoch)
            != (job_id.as_str(), attempt_id.as_str(), epoch)
        {
            return unmet(format!(
                "claim(1) returned job {} attempt {} at epoch {found_epoch}, not job {job_id} attempt {attempt_id} at epoch {epoch}",
                found.0, found.1
            ));
        }
        self.bindings.insert(
            attempt.0,
            Binding {
                job_id,
                attempt_id,
                epoch,
            },
        );
        Ok(())
    }

    /// Appends `event` to the outbox with the next seq, and sends it while
    /// connected. Returns its seq.
    async fn emit(&mut self, mut event: wire::RunnerEvent, bytes: Option<Vec<u8>>) -> Checked<u64> {
        let seq = self.last_seq() + 1;
        event.seq = seq;
        event.at = Some(Timestamp::from(self.target.now()));
        self.outbox.push((event.clone(), bytes.clone()));
        if self.connected {
            self.send(event, bytes).await?;
        }
        Ok(seq)
    }

    /// Emits an event of `attempt` fenced at `epoch`, and returns its seq.
    async fn emit_fenced(
        &mut self,
        attempt: Attempt,
        epoch: u64,
        body: wire::runner_event::Body,
    ) -> Checked<u64> {
        let binding = self.binding(attempt)?;
        let seq = self.emit(fenced(&binding, epoch, body), None).await?;
        self.last_event.insert((attempt.0, epoch), seq);
        Ok(seq)
    }

    async fn send(&self, event: wire::RunnerEvent, bytes: Option<Vec<u8>>) -> Checked {
        match bytes {
            Some(bytes) => self
                .link()
                .put_record(event, bytes)
                .await
                .map_err(link("put_record")),
            None => self.link().report(event).await.map_err(link("report")),
        }
    }

    /// Reads `acked` and keeps it as the runner's acknowledged seq.
    async fn read_acked(&mut self) -> Checked<u64> {
        let acked = self.link().acked().await.map_err(link("acked"))?.0;
        self.acked = self.acked.max(acked);
        Ok(acked)
    }

    /// Checks that `acked` covers `seq`, unless the plane withholds acks.
    async fn covered_by_acked(&mut self, seq: u64) -> Checked {
        if self.acks_withheld {
            return Ok(());
        }
        let acked = self.read_acked().await?;
        if acked < seq {
            return unmet(format!("acked is {acked}, below seq {seq}"));
        }
        Ok(())
    }

    /// The single stored event at `seq` of the current outbox epoch.
    fn stored_once(&self, seq: u64) -> Checked<StoredEvent> {
        let mut found = self
            .target
            .events()
            .into_iter()
            .filter(|event| event.outbox_epoch == self.outbox_epoch && event.seq == seq);
        match (found.next(), found.next()) {
            (Some(event), None) => Ok(event),
            (None, _) => unmet(format!("the plane holds no event at seq {seq}")),
            (Some(_), Some(_)) => unmet(format!("the plane holds seq {seq} more than once")),
        }
    }

    /// Advances time, heartbeating every `heartbeat_seconds` while connected.
    async fn time_passes(&mut self, seconds: u64) -> Checked {
        if !self.connected {
            self.target.advance(Duration::from_secs(seconds)).await;
            return Ok(());
        }
        let step = u64::from(self.heartbeat_seconds.max(1));
        let mut left = seconds;
        while left > 0 {
            let by = left.min(step);
            left -= by;
            self.target.advance(Duration::from_secs(by)).await;
            self.heartbeat().await?;
        }
        Ok(())
    }

    /// Heartbeats with the held attempts, and keeps each new directive.
    async fn heartbeat(&mut self) -> Checked {
        let hb = wire::Heartbeat {
            state: wire::RunnerState::Online.into(),
            workers_free: 0,
            workers_total: 1,
            load: Some(wire::LoadSummary::default()),
            throttled_until: None,
            held: self.held_attempts(),
            last_seq: self.last_seq(),
            capabilities_digest: sha256_hex(b""),
            suspended_kept: Vec::new(),
            budget: Vec::new(),
        };
        let directives = self.link().heartbeat(hb).await.map_err(link("heartbeat"))?;
        for directive in directives {
            let directive = checked("heartbeat", directive)?;
            self.keep(directive);
        }
        Ok(())
    }

    /// Keeps a directive not yet kept or receipted.
    fn keep(&mut self, directive: wire::Directive) {
        let id = &directive.directive_id;
        if !self.receipted.contains(id) && !self.directives.iter().any(|d| d.directive_id == *id) {
            self.directives.push(directive);
        }
    }

    /// Takes the attempt's `Cancel`, from the kept directives or else from one
    /// heartbeat, and receipts it, unless it was already.
    async fn fetch_cancel(&mut self, attempt: Attempt) -> Checked {
        if self.cancelled.contains(&attempt.0) {
            return Ok(());
        }
        let binding = self.binding(attempt)?;
        let is_cancel = |directive: &wire::Directive| {
            matches!(&directive.kind, Some(wire::directive::Kind::Cancel(cancel))
                if cancel.attempt_id == binding.attempt_id)
        };
        if !self.directives.iter().any(is_cancel) {
            self.heartbeat().await?;
        }
        let Some(index) = self.directives.iter().position(is_cancel) else {
            return unmet(format!(
                "the heartbeat returned no Cancel for attempt {}",
                attempt.0
            ));
        };
        let directive = self.directives.remove(index);
        let body = wire::runner_event::Body::Receipt(wire::DirectiveReceipt {
            directive_id: directive.directive_id.clone(),
            disposition: wire::DirectiveDisposition::Cancelled.into(),
            detail: String::new(),
        });
        self.emit(fenced(&binding, binding.epoch, body), None)
            .await?;
        self.receipted.push(directive.directive_id);
        self.cancelled.push(attempt.0);
        Ok(())
    }

    /// Reports the attempt's outcome at `epoch` and checks how it was stored.
    async fn outcome(&mut self, attempt: Attempt, epoch: u64, outcome: Outcome) -> Checked {
        let binding = self.binding(attempt)?;
        let (kind, head, reason) = match outcome {
            Outcome::Cancelled => {
                self.fetch_cancel(attempt).await?;
                (
                    wire::AttemptOutcomeKind::Cancelled,
                    Some(HEAD.to_owned()),
                    "cancelled by the plane".to_owned(),
                )
            }
            Outcome::Failed => (
                wire::AttemptOutcomeKind::Failed,
                None,
                format!(
                    "the push was rejected for authentication {} times",
                    self.push_rejections
                ),
            ),
            Outcome::Lost => (
                wire::AttemptOutcomeKind::Lost,
                None,
                "the lease was lost".to_owned(),
            ),
        };
        self.target.settle().await;
        let held = self
            .target
            .attempt(&binding.attempt_id)
            .is_some_and(|record| holds(&record, epoch, self.target.now()));
        let body = wire::runner_event::Body::Outcome(wire::AttemptOutcome {
            kind: kind.into(),
            reason,
            head,
        });
        let seq = self.emit_fenced(attempt, epoch, body).await?;
        self.outcomes.insert(attempt.0, seq);
        self.held.retain(|label| *label != attempt.0);
        self.target.settle().await;
        let stored = self.stored_once(seq)?;
        if stored.fenced == held {
            let (said, plane) = if held {
                ("fenced", "holds")
            } else {
                ("unfenced", "no longer holds")
            };
            return unmet(format!(
                "the outcome at seq {seq} was stored {said} while the plane {plane} the lease at epoch {epoch}"
            ));
        }
        self.covered_by_acked(seq).await
    }

    /// Resolves the pending push request through `credential` once the plane
    /// is armed, and checks the credential's expiry.
    async fn push_credential(&mut self, attempt: Attempt, expires_in_seconds: u64) -> Checked {
        let binding = self.binding(attempt)?;
        let expires_in = Duration::from_secs(expires_in_seconds);
        self.target
            .grant_push_credential(&binding.attempt_id, expires_in)
            .await;
        if !self.push_pending {
            return unmet("no push credential request is pending");
        }
        self.requests += 1;
        let request = wire::CredentialRequest {
            request_id: format!("conformance-credential-{}", self.requests),
            target: Some(wire::CredentialTarget {
                place: Some(wire::credential_target::Place::RepoKey("app".to_owned())),
            }),
            fence: Some(wire::CredentialFence {
                job_id: binding.job_id.clone(),
                attempt_id: binding.attempt_id.clone(),
                lease_epoch: binding.epoch,
            }),
            binding: Some(wire::credential_request::Binding::Push(wire::PushBinding {
                branch: "mintswarm/conformance".to_owned(),
                commit: PUSH_COMMIT.to_owned(),
                expected_remote_head: None,
                changes_bundle_sha256: sha256_hex(RECORD),
            })),
        };
        let credential = self
            .link()
            .credential(request)
            .await
            .map_err(link("credential"))?;
        let credential = checked("credential", credential)?;
        let expected = Timestamp::from(self.target.now() + expires_in);
        if credential.expires_at.as_ref() != Some(&expected) {
            return unmet(format!(
                "the credential expires at {:?}, not {expected:?}",
                credential.expires_at
            ));
        }
        self.push_pending = false;
        Ok(())
    }

    /// A future on the link's directive notify, enabled so a notification
    /// sent after this call wakes it. A permit stored by an earlier
    /// notification is consumed first, so it cannot answer for this one.
    fn enable_notify(&self) -> Notified {
        let enabled = || {
            let notify = self.link().directive_notify();
            let mut notified: Notified = Box::pin(async move { notify.notified().await });
            let stale = poll_once(&mut notified);
            (notified, stale)
        };
        let (notified, stale) = enabled();
        if stale { enabled().0 } else { notified }
    }
}

/// Polls `notified` once with a no-op waker, and returns whether it is ready.
fn poll_once(notified: &mut Notified) -> bool {
    let mut context = Context::from_waker(Waker::noop());
    notified.as_mut().poll(&mut context).is_ready()
}

/// Whether the plane holds `record`'s lease at `epoch` at `now`.
fn holds(record: &AttemptRecord, epoch: u64, now: SystemTime) -> bool {
    matches!(record.state, AttemptState::Assigned | AttemptState::Started)
        && record.lease_epoch == epoch
        && record.expires_at > now
}

fn outbox_epoch(n: u32) -> String {
    format!("conformance-outbox-{n}")
}

fn runner_level(body: wire::runner_event::Body) -> wire::RunnerEvent {
    wire::RunnerEvent {
        body: Some(body),
        ..wire::RunnerEvent::default()
    }
}

fn fenced(binding: &Binding, epoch: u64, body: wire::runner_event::Body) -> wire::RunnerEvent {
    wire::RunnerEvent {
        job_id: binding.job_id.clone(),
        attempt_id: binding.attempt_id.clone(),
        lease_epoch: epoch,
        body: Some(body),
        ..wire::RunnerEvent::default()
    }
}

fn progress(event: wire::progress::Event) -> wire::runner_event::Body {
    wire::runner_event::Body::Progress(wire::Progress { event: Some(event) })
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// `n` as an index; an outbox never outgrows memory.
fn usize_of(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn checked<M: Receive<Error = ReceiveError>>(call: &'static str, message: M) -> Checked<M> {
    message
        .receive()
        .map_err(|error| Reason::Receive { call, error })
}

fn link<E: StdError + Send + Sync + 'static>(call: &'static str) -> impl FnOnce(E) -> Reason {
    move |error| Reason::Link {
        call,
        error: Box::new(error),
    }
}

fn unmet<T>(detail: impl Into<String>) -> Checked<T> {
    Err(Reason::Unmet(detail.into()))
}
