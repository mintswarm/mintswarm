//! The scenario driver: runs each scenario of the scenario list
//! ([`SCENARIOS`](super::scenarios::SCENARIOS)) against a fake runner and a
//! fake plane, fake against fake, and reports whether it passed or failed.
//!
//! Every scenario runs on a fresh [`FakePlane`] with a frozen clock and one
//! registered [`FakeRunner`] with two workers and automatic claiming on,
//! whose [`ScenarioClock`] starts at the plane's time. Each step is applied
//! in order, and a step that causes a message returns only once the driver
//! has seen that message's effect, so no later step overtakes it. Each wait
//! lasts at most [`WAIT_TIMEOUT`]; a timeout fails the scenario at that
//! step. After the last step, every attempt the runner started must have
//! arrived in a `ClaimResult` before its `attempt_started` was sent.
//!
//! The steps map onto the fakes as follows:
//!
//! - an assignment, first, repeated or a second attempt of a job, goes
//!   through the plane's queue to the runner's open claim, as a `StepJob` of
//!   the step the attempt's next `RunnerStartsStep` names, or a `StageJob`
//!   when none follows;
//! - a `RunnerStartsStep` waits until the runner is in that step, and a
//!   commit's head is recorded for the outcome to carry;
//! - a push credential grant waits until the runner holds the credential,
//!   and a push rejection is injected into the attempt whose step is the
//!   push;
//! - a revoked lease reaches the runner in the `HeartbeatAck` of a heartbeat
//!   the driver sends;
//! - every time step goes through [`advance_time`];
//! - the runner holds its replay after each connect, and the driver releases
//!   it at the first later step that is not a plane-side fault, so a fault
//!   such as `PlaneWithholdsAcks` keeps its place in the scenario;
//! - an upload followed by a `Cancel` of its attempt before the next
//!   expectation holds after its first chunk until the expectations about
//!   the `Cancel` are checked.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::time::{Duration, SystemTime};

use tokio::task::JoinHandle;

use super::plane::{CHUNK_BYTES, FakePlane, Restart, RunningFakePlane, SeededLease};
use super::runner::{
    AttemptStatus, FakeRunner, LogEntry, RunnerError, RunnerKey, ScenarioClock, StopMode,
    UploadPause, sha256_hex,
};
use super::scenarios::{Action, Attempt, Expectation, Fault, Outcome, Scenario, Step, WorkStep};
use crate::fakes::plane::{AttemptState, StoredEvent};
use crate::runner::v1::{
    Assignment, AttemptOutcomeKind, AttemptStartFailedReason, CommitParameters, CredentialRequest,
    GateCommand, GatesParameters, GoAwayReason, HelloRejectionStatus, PlaneAttemptState,
    ProjectRepository, PushParameters, StepJob, StepKind, assignment, connect_request,
    connect_response, credential_request, directive, hello_ack, runner_event, step_job,
};

/// The longest the driver waits for one expectation's evidence.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The longest step the plane clock takes in [`advance_time`]: half the
/// protocol's default 60 s lease, so a heartbeat before each step keeps a
/// running attempt's lease.
pub const TIME_SLICE: Duration = Duration::from_secs(30);

/// The registration token every scenario's plane seeds.
const REGISTRATION_TOKEN: &str = "scenario-registration-token";

/// The lowest protocol minor the plane of an outdated-runner scenario
/// accepts. The outdated runner registers at it, as `Register` refuses a
/// lower minor too, and then speaks one below it at `Hello`.
const UPGRADE_MIN_MINOR: u32 = 1;

/// The workers of every scenario's runner: one for the attempt that runs,
/// and one more, so a repeated or second assignment still meets an open
/// claim.
const WORKERS: u32 = 2;

/// How often a wait on the plane's state looks again.
const POLL: Duration = Duration::from_millis(2);

/// A scenario that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The scenario's name.
    pub name: &'static str,
    /// The index of the failing step; `None` when the run failed outside
    /// its steps: in its setup, or in the check after its last step.
    pub step_index: Option<usize>,
    /// What went wrong.
    pub message: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.step_index {
            Some(index) => write!(f, "{} failed at step {index}: {}", self.name, self.message),
            None => write!(
                f,
                "{} failed outside its steps: {}",
                self.name, self.message
            ),
        }
    }
}

/// How one scenario came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every step was applied and every expectation met.
    Passed,
    /// A step failed.
    Failed(Failure),
}

/// How a list of scenarios came out, each in the list's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// The names of the scenarios that passed.
    pub passed: Vec<&'static str>,
    /// The scenarios that failed.
    pub failed: Vec<Failure>,
}

/// Runs every scenario of `scenarios` in order and reports each.
pub async fn run_all(scenarios: &[Scenario]) -> Report {
    let mut report = Report::default();
    for scenario in scenarios {
        match run_scenario(scenario).await {
            Verdict::Passed => report.passed.push(scenario.name),
            Verdict::Failed(failure) => report.failed.push(failure),
        }
    }
    report
}

/// Runs `scenario` on a fresh frozen-clock fake plane with one registered
/// fake runner, then checks that every attempt the runner started arrived
/// in a `ClaimResult` first.
pub async fn run_scenario(scenario: &Scenario) -> Verdict {
    let failure = |step_index, message| {
        Verdict::Failed(Failure {
            name: scenario.name,
            step_index,
            message,
        })
    };
    let mut run = match Run::start(scenario).await {
        Ok(run) => run,
        Err(message) => return failure(None, message),
    };
    for (index, &step) in scenario.steps.iter().enumerate() {
        if let Err(message) = run.step(index, step).await {
            run.finish().await;
            return failure(Some(index), message);
        }
    }
    run.finish().await;
    // The runner's log survives its stop, so it holds every stream's.
    match run.runner.with_log(undelivered) {
        Some(attempt) => failure(
            None,
            format!("the runner started {attempt} without a ClaimResult that carries it"),
        ),
        None => Verdict::Passed,
    }
}

/// Moves both clocks forward by `by`; they read the same again when it
/// returns.
///
/// The plane clock moves first, in steps of at most [`TIME_SLICE`]. Before
/// each step, while the runner is connected, the runner does a `Heartbeat`
/// round trip: the plane handles a stream's messages in order, so its
/// `HeartbeatAck` shows the plane has handled everything sent before, which
/// [`RunningFakePlane::advance`] does not cover, and the heartbeat renews the
/// leases of the running attempts, so none runs out however far time moves.
/// Each step then queues what falls due on the plane. Then the runner clock
/// moves by the whole of `by` at once and the runner's due timers run, each
/// awaiting its answer, so what they send follows the whole advance.
///
/// # Errors
///
/// Returns the failure of a round trip or of a timer.
pub async fn advance_time(
    runner: &FakeRunner,
    plane: &RunningFakePlane,
    by: Duration,
) -> Result<(), RunnerError> {
    let mut left = by;
    while !left.is_zero() {
        let slice = left.min(TIME_SLICE);
        if runner.is_connected() {
            runner.heartbeat().await?;
        }
        plane.advance(slice).await;
        left -= slice;
    }
    runner.advance(by).await
}

/// Polls `probe` until it holds, for at most [`WAIT_TIMEOUT`].
async fn eventually<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> Result<T, String> {
    let wait = async {
        loop {
            if let Some(value) = probe() {
                return value;
            }
            tokio::time::sleep(POLL).await;
        }
    };
    tokio::time::timeout(WAIT_TIMEOUT, wait)
        .await
        .map_err(|_| format!("timed out after {WAIT_TIMEOUT:?} waiting for {what}"))
}

/// Runs `future` for at most [`WAIT_TIMEOUT`].
async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(WAIT_TIMEOUT, future)
        .await
        .map_err(|_| format!("timed out after {WAIT_TIMEOUT:?} waiting for {what}"))
}

fn attempt_id(attempt: Attempt) -> String {
    format!("attempt-{}", attempt.0)
}

fn job_id(attempt: Attempt) -> String {
    format!("job-{}", attempt.0)
}

/// The blob an attempt uploads: one byte more than a chunk, so it takes two.
fn blob_bytes(attempt: Attempt) -> Vec<u8> {
    let seed = attempt.0.bytes().fold(0u8, u8::wrapping_add);
    (0..=CHUNK_BYTES)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn outcome_kind(outcome: Outcome) -> AttemptOutcomeKind {
    match outcome {
        Outcome::Cancelled => AttemptOutcomeKind::Cancelled,
        Outcome::Failed => AttemptOutcomeKind::Failed,
        Outcome::Lost => AttemptOutcomeKind::Lost,
    }
}

/// A fault the plane alone suffers, which leaves the runner's held replay
/// held.
fn plane_side(step: Step) -> bool {
    matches!(
        step,
        Step::Fault(
            Fault::PlaneRestarts | Fault::PlaneLosesUncommittedBlobs | Fault::PlaneWithholdsAcks
        )
    )
}

fn error(error: RunnerError) -> String {
    error.to_string()
}

/// The repository every scenario's plane serves.
fn repository() -> ProjectRepository {
    ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@example.com:acme/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }
}

/// A `StepJob` of `step`, with the parameters it needs. A commit names no
/// `head`, so any head the attempt shows is one its commit reached; a push
/// goes to branch `job` from commit `cd…`, expected at `ef…` on the remote.
fn step_job(step: WorkStep) -> StepJob {
    let (kind, head, parameters) = match step {
        WorkStep::Commit => (
            StepKind::Commit,
            None,
            step_job::Parameters::Commit(CommitParameters {
                message: "feat(core): commit the change".to_owned(),
            }),
        ),
        WorkStep::Gates => (
            StepKind::Gates,
            None,
            step_job::Parameters::Gates(GatesParameters {
                gates: vec![GateCommand {
                    name: "rust-test".to_owned(),
                    command: "cargo nextest run".to_owned(),
                    timeout_seconds: None,
                }],
            }),
        ),
        WorkStep::Push => (
            StepKind::Push,
            Some("cd".repeat(20)),
            step_job::Parameters::Push(PushParameters {
                remote: repository().remote,
                branch: "job".to_owned(),
                work_branch: "main".to_owned(),
                expected_remote_head: Some("ef".repeat(20)),
            }),
        ),
    };
    StepJob {
        step: kind.into(),
        head,
        parameters: Some(parameters),
        ..StepJob::default()
    }
}

/// The attempt an assignment carries.
fn assigned_attempt(assignment: &Assignment) -> Option<&str> {
    match &assignment.work {
        Some(assignment::Work::Stage(stage)) => Some(&stage.attempt_id),
        Some(assignment::Work::Step(step)) => Some(&step.attempt_id),
        None => None,
    }
}

/// How many times `log` shows an assignment of `attempt_id` received in a
/// `ClaimResult`.
fn deliveries(log: &[LogEntry], attempt_id: &str) -> usize {
    log.iter()
        .map(|entry| match entry {
            LogEntry::Received(_, body) => match body.as_ref() {
                connect_response::Body::ClaimResult(result) => result
                    .assignments
                    .iter()
                    .filter(|assignment| assigned_attempt(assignment) == Some(attempt_id))
                    .count(),
                _ => 0,
            },
            _ => 0,
        })
        .sum()
}

/// The first attempt whose `attempt_started` `log` shows sent with no
/// earlier `ClaimResult` carrying the attempt at that lease epoch.
fn undelivered(log: &[LogEntry]) -> Option<String> {
    let mut delivered: Vec<(&str, u64)> = Vec::new();
    for entry in log {
        match entry {
            LogEntry::Received(_, body) => {
                if let connect_response::Body::ClaimResult(result) = body.as_ref() {
                    delivered.extend(result.assignments.iter().filter_map(|assignment| {
                        let epoch = assignment.lease.as_ref()?.epoch;
                        Some((assigned_attempt(assignment)?, epoch))
                    }));
                }
            }
            LogEntry::Sent(_, body) => {
                if let connect_request::Body::Events(batch) = body.as_ref()
                    && let Some(started) = batch.events.iter().find(|event| {
                        matches!(event.body, Some(runner_event::Body::Started(_)))
                            && !delivered.contains(&(event.attempt_id.as_str(), event.lease_epoch))
                    })
                {
                    return Some(started.attempt_id.clone());
                }
            }
            _ => {}
        }
    }
    None
}

/// The push `CredentialRequest`s `log` shows sent, each with its index.
fn push_requests(log: &[LogEntry]) -> Vec<(usize, CredentialRequest)> {
    log.iter()
        .enumerate()
        .filter_map(|(index, entry)| match entry {
            LogEntry::Sent(_, body) => match body.as_ref() {
                connect_request::Body::CredentialRequest(request)
                    if matches!(request.binding, Some(credential_request::Binding::Push(_))) =>
                {
                    Some((index, request.clone()))
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

fn is_started(stored: &StoredEvent) -> bool {
    matches!(stored.event.body, Some(runner_event::Body::Started(_)))
}

/// The reason of a stored `attempt_start_failed`.
fn start_failure(stored: &StoredEvent) -> Option<AttemptStartFailedReason> {
    match &stored.event.body {
        Some(runner_event::Body::StartFailed(failed)) => Some(failed.reason()),
        _ => None,
    }
}

/// An upload the driver started and did not await.
struct OpenUpload {
    pause: UploadPause,
    task: JoinHandle<Result<String, RunnerError>>,
}

/// A `Cancel` the driver issued, with both clocks at that moment.
struct IssuedCancel {
    attempt: Attempt,
    directive_id: String,
    plane_now: SystemTime,
    runner_now: SystemTime,
}

/// One scenario's run.
struct Run<'s> {
    scenario: &'s Scenario,
    plane: RunningFakePlane,
    runner: FakeRunner,
    runner_id: String,
    /// The current lease epoch of each attempt the plane granted.
    epochs: HashMap<&'static str, u64>,
    /// How many times the driver had the plane assign each attempt.
    assignments: HashMap<&'static str, usize>,
    /// The `seq` of the last progress or record event the driver had the
    /// runner append for each attempt.
    last_events: HashMap<&'static str, u64>,
    /// The head each attempt's commit step reached.
    heads: HashMap<&'static str, String>,
    /// How many push credentials the driver had the plane grant each
    /// attempt.
    grants: HashMap<&'static str, usize>,
    /// The first log index at which the next push credential request is due:
    /// after the last heartbeat of a time step, or from a rejection on.
    request_from: Option<usize>,
    /// The sha256 of each attempt's uploaded blob.
    digests: HashMap<&'static str, String>,
    /// Whether the runner holds a replay the driver has not released.
    replay_held: bool,
    /// The `seq` of the last event the last released replay covered.
    replay_last: u64,
    /// The `session_id` of the last accepted connect, and the log length
    /// before it.
    session: Option<(String, usize)>,
    upload: Option<OpenUpload>,
    cancel: Option<IssuedCancel>,
}

impl<'s> Run<'s> {
    async fn start(scenario: &'s Scenario) -> Result<Self, String> {
        let outdated = scenario
            .steps
            .contains(&Step::Action(Action::OutdatedRunnerConnects));
        // The runner registers at the plane's minimum; an outdated runner
        // lowers its minor only before its `Hello`.
        let min_minor = if outdated { UPGRADE_MIN_MINOR } else { 0 };
        let plane = FakePlane::new("acme", [repository()])
            .frozen_clock()
            .registration_token(
                REGISTRATION_TOKEN,
                SystemTime::now() + Duration::from_secs(24 * 60 * 60),
            )
            .protocol_minor(min_minor)
            .min_protocol_minor(min_minor)
            .start()
            .await
            .map_err(|error| format!("the fake plane does not start: {error}"))?;
        let runner = FakeRunner::new(
            plane.url(),
            REGISTRATION_TOKEN,
            RunnerKey::RFC8032_TEST_1,
            min_minor,
            ScenarioClock::new(plane.now()),
        )
        .map_err(error)?;
        runner.set_workers(WORKERS);
        runner.set_auto_claim(true);
        runner.hold_replay(true);
        let runner_id = runner.register().await.map_err(error)?;
        Ok(Self {
            scenario,
            plane,
            runner,
            runner_id,
            epochs: HashMap::new(),
            assignments: HashMap::new(),
            last_events: HashMap::new(),
            heads: HashMap::new(),
            grants: HashMap::new(),
            request_from: None,
            digests: HashMap::new(),
            replay_held: false,
            replay_last: 0,
            session: None,
            upload: None,
            cancel: None,
        })
    }

    /// Releases an open upload, awaits it, and stops the runner.
    async fn finish(&mut self) {
        if let Some(upload) = self.upload.take() {
            upload.pause.release();
            // The scenario's verdict is already settled; a hung upload only
            // must not hang the run.
            let _ = tokio::time::timeout(WAIT_TIMEOUT, upload.task).await;
        }
        self.runner.stop(StopMode::KeepState);
    }

    async fn step(&mut self, index: usize, step: Step) -> Result<(), String> {
        if self.replay_held && !plane_side(step) {
            self.replay_held = false;
            self.replay_last = self.runner.last_seq();
            self.runner.release_replay();
        }
        match step {
            Step::Action(action) => self.act(index, action).await,
            Step::Fault(fault) => self.inject(fault).await,
            Step::Expect(expectation) => self.check(expectation).await,
        }
    }

    /// The work step the next `RunnerStartsStep` of `attempt` after step
    /// `index` names, if one follows.
    fn next_step(&self, index: usize, attempt: Attempt) -> Option<WorkStep> {
        self.scenario
            .steps
            .iter()
            .skip(index + 1)
            .find_map(|step| match *step {
                Step::Action(Action::RunnerStartsStep {
                    attempt: next,
                    step,
                }) if next == attempt => Some(step),
                _ => None,
            })
    }

    /// Has the plane assign `attempt` of `job` under lease `epoch`: a
    /// `StepJob` of the step the attempt's next `RunnerStartsStep` names, or
    /// a `StageJob` when none follows. Returns once the runner has received
    /// the assignment in a `ClaimResult` as often as the driver had it sent;
    /// the runner logs a `ClaimResult` and takes its assignments under one
    /// lock, so the assignment is then handled too.
    async fn assign(
        &mut self,
        index: usize,
        attempt: Attempt,
        job: &str,
        epoch: u64,
    ) -> Result<(), String> {
        let id = attempt_id(attempt);
        match self.next_step(index, attempt) {
            Some(step) => {
                self.plane
                    .assign_work(&self.runner_id, job, &id, epoch, step_job(step));
            }
            None => self.plane.assign(&self.runner_id, job, &id, epoch),
        }
        self.epochs.insert(attempt.0, epoch);
        let sent = self.assignments.entry(attempt.0).or_default();
        *sent += 1;
        let sent = *sent;
        eventually("the assignment in a ClaimResult", || {
            (self.runner.with_log(|log| deliveries(log, &id)) >= sent).then_some(())
        })
        .await
    }

    async fn connect(&mut self) -> Result<(), String> {
        let before = self.runner.with_log(<[LogEntry]>::len);
        let accepted = self.runner.connect().await.map_err(error)?;
        self.session = Some((accepted.session_id, before));
        self.replay_held = true;
        Ok(())
    }

    /// Whether a `Cancel` of `attempt` follows step `index` before the next
    /// expectation.
    fn cancel_follows(&self, index: usize, attempt: Attempt) -> bool {
        self.scenario
            .steps
            .iter()
            .skip(index + 1)
            .take_while(|step| !matches!(step, Step::Expect(_)))
            .any(|step| *step == Step::Action(Action::PlaneIssuesCancel { attempt }))
    }

    async fn act(&mut self, index: usize, action: Action) -> Result<(), String> {
        match action {
            Action::RunnerConnects => self.connect().await,
            Action::OutdatedRunnerConnects => {
                self.runner
                    .set_protocol_minor(UPGRADE_MIN_MINOR.saturating_sub(1));
                match self.runner.connect().await {
                    Err(RunnerError::UpgradeRequired { .. }) => Ok(()),
                    Ok(_) => Err("the plane accepted an outdated runner".to_owned()),
                    Err(other) => Err(error(other)),
                }
            }
            Action::RunnerEmitsEvents { count } => {
                self.runner.emit_warnings(count);
                Ok(())
            }
            Action::PlaneSendsAssignment { attempt, epoch } => {
                self.assign(index, attempt, &job_id(attempt), epoch).await
            }
            Action::RunnerReportsProgress { attempt, epoch } => {
                let seq = self
                    .runner
                    .append_progress(&attempt_id(attempt), epoch)
                    .map_err(error)?;
                self.last_events.insert(attempt.0, seq);
                Ok(())
            }
            Action::RunnerUploadsBlob { attempt } => self.upload(index, attempt).await,
            Action::RunnerSendsRecordPut { attempt } => {
                let digest = self
                    .digests
                    .get(attempt.0)
                    .ok_or("the attempt uploaded no blob")?;
                let seq = self
                    .runner
                    .append_record(&attempt_id(attempt), digest)
                    .map_err(error)?;
                self.last_events.insert(attempt.0, seq);
                Ok(())
            }
            Action::PlaneSendsSecondAttempt {
                attempt,
                running,
                epoch,
            } => self.assign(index, attempt, &job_id(running), epoch).await,
            Action::RunnerStartsStep { attempt, step } => {
                let id = attempt_id(attempt);
                let held = eventually("the runner to begin the step", || {
                    self.runner
                        .attempt(&id)
                        .filter(|held| held.step == Some(step))
                })
                .await?;
                if step == WorkStep::Commit {
                    let head = held.head.ok_or("the commit reached no head")?;
                    self.heads.insert(attempt.0, head);
                }
                Ok(())
            }
            Action::PlaneGrantsPushCredential {
                attempt,
                expires_in_seconds,
            } => {
                let id = attempt_id(attempt);
                let lifetime = Duration::from_secs(expires_in_seconds);
                self.plane.grant_push_credential(&id, lifetime);
                *self.grants.entry(attempt.0).or_default() += 1;
                // The plane counts from its frozen clock whether the grant
                // answers a held request or waits armed for the next.
                let expires_at = self.plane.now() + lifetime;
                eventually("the runner to hold the push credential", || {
                    (self.runner.push_credential_expiry(&id) == Some(expires_at)).then_some(())
                })
                .await
            }
            Action::PlaneRevokesLease { attempt } => {
                if !self.plane.revoke_lease(&attempt_id(attempt)) {
                    return Err("the plane does not know the attempt".to_owned());
                }
                // Only a `HeartbeatAck` tells the runner, which ends the
                // attempt before it counts the ack.
                self.runner.heartbeat().await.map(drop).map_err(error)
            }
            Action::PlaneRegrantsLease { attempt, epoch } => {
                self.plane.seed_lease(SeededLease {
                    runner_id: self.runner_id.clone(),
                    job_id: job_id(attempt),
                    attempt_id: attempt_id(attempt),
                    lease_epoch: epoch,
                    state: PlaneAttemptState::Started,
                    expires_at: None,
                    outbox_epoch: None,
                });
                self.epochs.insert(attempt.0, epoch);
                Ok(())
            }
            Action::PlaneIssuesCancel { attempt } => {
                let lease_epoch = *self
                    .epochs
                    .get(attempt.0)
                    .ok_or("the plane never granted the attempt")?;
                let plane_now = self.plane.now();
                let runner_now = self.runner.clock().now();
                let directive_id = self.plane.issue_directive(
                    &self.runner_id,
                    directive::Kind::Cancel(directive::Cancel {
                        attempt_id: attempt_id(attempt),
                        lease_epoch,
                    }),
                );
                self.cancel = Some(IssuedCancel {
                    attempt,
                    directive_id,
                    plane_now,
                    runner_now,
                });
                Ok(())
            }
            Action::TimePasses { seconds } => {
                advance_time(&self.runner, &self.plane, Duration::from_secs(seconds))
                    .await
                    .map_err(error)?;
                // The runner's last heartbeat closes the advance.
                self.request_from = self
                    .last_index(|entry| match entry {
                        LogEntry::Sent(_, body) => {
                            matches!(body.as_ref(), connect_request::Body::Heartbeat(_))
                        }
                        _ => false,
                    })
                    .map(|index| index + 1);
                Ok(())
            }
        }
    }

    async fn upload(&mut self, index: usize, attempt: Attempt) -> Result<(), String> {
        let bytes = blob_bytes(attempt);
        self.digests.insert(attempt.0, sha256_hex(&bytes));
        let pause = self.cancel_follows(index, attempt).then(UploadPause::new);
        let runner = self.runner.clone();
        let id = attempt_id(attempt);
        let held = pause.clone();
        let mut task = tokio::spawn(async move { runner.upload_blob(&id, bytes, held).await });
        match pause {
            Some(pause) => {
                // An upload that ends before its pause, such as one that
                // fails, is reported with its own result.
                let ended = bounded("the upload to pause", async {
                    tokio::select! {
                        biased;
                        () = pause.paused() => None,
                        result = &mut task => Some(result),
                    }
                })
                .await?;
                match ended {
                    None => {
                        self.upload = Some(OpenUpload { pause, task });
                        Ok(())
                    }
                    Some(Err(join)) => Err(format!("the upload task failed: {join}")),
                    Some(Ok(Err(failed))) => Err(format!(
                        "the upload failed before its pause: {}",
                        error(failed)
                    )),
                    Some(Ok(Ok(_))) => Err("the upload ended without pausing".to_owned()),
                }
            }
            None => bounded("the upload", task)
                .await?
                .map_err(|join| format!("the upload task failed: {join}"))?
                .map(drop)
                .map_err(error),
        }
    }

    async fn inject(&mut self, fault: Fault) -> Result<(), String> {
        match fault {
            Fault::ConnectionDrops => {
                self.plane.drop_stream(&self.runner_id);
                self.disconnected().await
            }
            Fault::ConnectionGoesHalfOpen => self.runner.abandon().await.map_err(error),
            Fault::RunnerRestarts => {
                self.runner.stop(StopMode::KeepState);
                self.runner.resume();
                Ok(())
            }
            Fault::RunnerLosesState => {
                self.runner.stop(StopMode::DiscardState);
                self.runner.resume();
                Ok(())
            }
            Fault::PlaneRestarts => {
                self.plane.restart(Restart::WithState);
                self.disconnected().await
            }
            Fault::PlaneLosesUncommittedBlobs => {
                self.plane.lose_uncommitted_blobs();
                Ok(())
            }
            Fault::PlaneWithholdsAcks => {
                self.plane.withhold_acks(&self.runner_id);
                Ok(())
            }
            Fault::RunnerSkipsSeq => {
                self.runner.skip_next_seq();
                Ok(())
            }
            Fault::PushRejectedForAuthentication => {
                let pushing = self
                    .epochs
                    .keys()
                    .copied()
                    .map(|label| attempt_id(Attempt(label)))
                    .find(|id| {
                        self.runner
                            .attempt(id)
                            .is_some_and(|held| held.step == Some(WorkStep::Push))
                    })
                    .ok_or("no attempt is in its push")?;
                self.request_from = Some(self.runner.with_log(<[LogEntry]>::len));
                self.runner.reject_push(&pushing).map_err(error)
            }
        }
    }

    async fn disconnected(&self) -> Result<(), String> {
        eventually("the runner to see its stream end", || {
            (!self.runner.is_connected()).then_some(())
        })
        .await
    }

    /// The index of the latest log entry for which `matches` holds.
    fn last_index(&self, matches: impl Fn(&LogEntry) -> bool) -> Option<usize> {
        self.runner.with_log(|log| log.iter().rposition(matches))
    }

    async fn check(&mut self, expectation: Expectation) -> Result<(), String> {
        match expectation {
            Expectation::HelloAccepted { acked_seq } => {
                let accepted = self.runner.with_log(|log| {
                    log.iter().rev().find_map(|entry| match entry {
                        LogEntry::Received(_, body) => match body.as_ref() {
                            connect_response::Body::HelloAck(ack) => Some(ack.result.clone()),
                            _ => None,
                        },
                        _ => None,
                    })
                });
                match accepted.flatten() {
                    Some(hello_ack::Result::Accepted(accepted))
                        if accepted.acked_seq == acked_seq =>
                    {
                        Ok(())
                    }
                    other => Err(format!(
                        "the latest HelloAck is not accepted with acked_seq {acked_seq}: {other:?}"
                    )),
                }
            }
            Expectation::HelloRejectedUpgradeRequired => {
                let rejected = self.runner.with_log(|log| {
                    log.iter().rev().find_map(|entry| match entry {
                        LogEntry::Received(_, body) => match body.as_ref() {
                            connect_response::Body::HelloAck(ack) => Some(ack.result.clone()),
                            _ => None,
                        },
                        _ => None,
                    })
                });
                match rejected.flatten() {
                    Some(hello_ack::Result::Rejected(rejected))
                        if rejected.status() == HelloRejectionStatus::UpgradeRequired =>
                    {
                        Ok(())
                    }
                    other => Err(format!(
                        "the latest HelloAck is not rejected with upgrade_required: {other:?}"
                    )),
                }
            }
            Expectation::RunnerStopsReconnecting => {
                let opened = |log: &[LogEntry]| {
                    log.iter()
                        .filter(|entry| matches!(entry, LogEntry::ConnectOpened(_)))
                        .count()
                };
                let before = self.runner.with_log(opened);
                let result = self.runner.connect().await;
                let after = self.runner.with_log(opened);
                match result {
                    Err(RunnerError::UpgradeRequired { .. }) if after == before => Ok(()),
                    Err(RunnerError::UpgradeRequired { .. }) => {
                        Err("the runner opened another stream".to_owned())
                    }
                    other => Err(format!(
                        "a further connect did not return the upgrade error: {other:?}"
                    )),
                }
            }
            Expectation::OldStreamSuperseded => {
                let mut abandoned = self
                    .runner
                    .take_abandoned()
                    .ok_or("the runner abandoned no stream")?;
                loop {
                    match abandoned.next_body().await.map_err(error)? {
                        Some(connect_response::Body::GoAway(go_away))
                            if go_away.reason() == GoAwayReason::Superseded =>
                        {
                            return Ok(());
                        }
                        Some(_) => {}
                        None => {
                            return Err(
                                "the old stream ended without GoAway{superseded}".to_owned()
                            );
                        }
                    }
                }
            }
            Expectation::Acked { seq } => {
                let mut acked = self.runner.acked_watch();
                let reached = bounded("the acknowledgement", acked.wait_for(|acked| *acked >= seq))
                    .await?
                    .map(|acked| *acked)
                    .map_err(|_| "the runner is gone".to_owned())?;
                if reached == seq {
                    Ok(())
                } else {
                    Err(format!("acked {reached}, past {seq}"))
                }
            }
            Expectation::RunnerResendsFrom { seq } => {
                let first = eventually("a batch after the latest connect or Resend", || {
                    self.runner.with_log(|log| {
                        let start = log.iter().rposition(|entry| match entry {
                            LogEntry::ConnectOpened(_) => true,
                            LogEntry::Received(_, body) => {
                                matches!(body.as_ref(), connect_response::Body::Resend(_))
                            }
                            _ => false,
                        })?;
                        log[start..].iter().find_map(|entry| match entry {
                            LogEntry::Sent(_, body) => match body.as_ref() {
                                connect_request::Body::Events(batch) => {
                                    batch.events.first().map(|event| event.seq)
                                }
                                _ => None,
                            },
                            _ => None,
                        })
                    })
                })
                .await?;
                if first == seq {
                    Ok(())
                } else {
                    Err(format!("the runner resent from {first}, not {seq}"))
                }
            }
            Expectation::PlaneStoresEventsOnce { count } => {
                let events = eventually("the plane to store the events", || {
                    let events = self.plane.events(&self.runner_id);
                    (events.len() as u64 >= count).then_some(events)
                })
                .await?;
                let mut keys: Vec<(&str, u64)> = events
                    .iter()
                    .map(|stored| (stored.outbox_epoch.as_str(), stored.seq))
                    .collect();
                keys.sort_unstable();
                keys.dedup();
                if events.len() as u64 == count && keys.len() == events.len() {
                    Ok(())
                } else {
                    Err(format!(
                        "the plane stores {} events, {} distinct, not {count} once each",
                        events.len(),
                        keys.len()
                    ))
                }
            }
            Expectation::PlaneRequestsResend { from } => eventually("the plane's Resend", || {
                self.last_index(|entry| match entry {
                    LogEntry::Received(_, body) => matches!(
                        body.as_ref(),
                        connect_response::Body::Resend(resend) if resend.from == from
                    ),
                    _ => false,
                })
            })
            .await
            .map(drop),
            Expectation::PlaneAsksForBlobs { seq } => eventually("the plane's NeedBlobs", || {
                self.last_index(|entry| match entry {
                    LogEntry::Received(_, body) => matches!(
                        body.as_ref(),
                        connect_response::Body::NeedBlobs(need) if need.seq == seq
                    ),
                    _ => false,
                })
            })
            .await
            .map(drop),
            Expectation::RunnerReuploadsBlobs { attempt } => {
                let digest = self
                    .digests
                    .get(attempt.0)
                    .ok_or("the attempt uploaded no blob")?
                    .clone();
                eventually("the blob uploaded again and the record resent", || {
                    self.runner.with_log(|log| {
                        let asked = log.iter().rposition(|entry| match entry {
                            LogEntry::Received(_, body) => {
                                matches!(body.as_ref(), connect_response::Body::NeedBlobs(_))
                            }
                            _ => false,
                        })?;
                        let uploaded = asked
                            + log[asked..].iter().position(|entry| {
                                matches!(entry, LogEntry::BlobUploaded(sha) if *sha == digest)
                            })?;
                        log[uploaded..]
                            .iter()
                            .any(|entry| match entry {
                                LogEntry::Sent(_, body) => match body.as_ref() {
                                    connect_request::Body::Events(batch) => {
                                        batch.events.iter().any(|event| {
                                            matches!(
                                                &event.body,
                                                Some(runner_event::Body::Record(record))
                                                    if record.sha256 == digest
                                            )
                                        })
                                    }
                                    _ => false,
                                },
                                _ => false,
                            })
                            .then_some(())
                    })
                })
                .await
            }
            Expectation::AttemptStarted { attempt } => {
                let id = attempt_id(attempt);
                eventually("the plane to store attempt_started", || {
                    let stored = self.plane.events(&self.runner_id).iter().any(|stored| {
                        stored.event.attempt_id == id
                            && matches!(stored.event.body, Some(runner_event::Body::Started(_)))
                    });
                    let started = self
                        .plane
                        .attempt(&id)
                        .is_some_and(|record| record.state == AttemptState::Started);
                    (stored && started).then_some(())
                })
                .await
            }
            Expectation::LeaseKept { attempt, epoch } => {
                let id = attempt_id(attempt);
                eventually("the lease to be held on both sides", || {
                    let plane = self.plane.attempt(&id).is_some_and(|record| {
                        record.lease_epoch == epoch
                            && matches!(
                                record.state,
                                AttemptState::Assigned | AttemptState::Started
                            )
                            && record.expires_at > self.plane.now()
                    });
                    let runner = self.runner.attempt(&id).is_some_and(|held| {
                        held.lease_epoch == epoch && held.status == AttemptStatus::Running
                    });
                    (plane && runner).then_some(())
                })
                .await
            }
            Expectation::RunnerAbortsAttempt { attempt } => {
                let id = attempt_id(attempt);
                eventually("the runner to abort the attempt", || {
                    self.runner
                        .attempt(&id)
                        .is_some_and(|held| matches!(held.status, AttemptStatus::Aborted(_)))
                        .then_some(())
                })
                .await
            }
            Expectation::Outcome {
                attempt,
                epoch,
                outcome,
            } => {
                let id = attempt_id(attempt);
                let kind = outcome_kind(outcome);
                eventually("the plane to store the outcome", || {
                    self.plane
                        .events(&self.runner_id)
                        .iter()
                        .any(|stored| {
                            stored.event.attempt_id == id
                                && stored.event.lease_epoch == epoch
                                && matches!(
                                    &stored.event.body,
                                    Some(runner_event::Body::Outcome(found))
                                        if found.effective_kind() == kind
                                )
                        })
                        .then_some(())
                })
                .await
            }
            Expectation::EventFenced { attempt, epoch } => {
                let id = attempt_id(attempt);
                let seq = *self
                    .last_events
                    .get(attempt.0)
                    .ok_or("the runner appended no event for the attempt")?;
                let epoch_now = self.runner.outbox_epoch();
                let fenced = eventually("the plane to store the event", || {
                    self.plane
                        .events(&self.runner_id)
                        .into_iter()
                        .find(|stored| stored.outbox_epoch == epoch_now && stored.seq == seq)
                })
                .await?;
                if fenced.fenced
                    && fenced.event.attempt_id == id
                    && fenced.event.lease_epoch == epoch
                {
                    Ok(())
                } else {
                    Err(format!(
                        "the event at seq {seq} is not fenced at epoch {epoch}: {fenced:?}"
                    ))
                }
            }
            Expectation::PlaneMarksLost { attempt, epoch } => {
                let id = attempt_id(attempt);
                eventually("the plane to mark the attempt lost", || {
                    self.plane
                        .attempt(&id)
                        .is_some_and(|record| {
                            record.state == AttemptState::Lost && record.lease_epoch == epoch
                        })
                        .then_some(())
                })
                .await
            }
            Expectation::RunnerReauthenticates => {
                eventually("Reauthenticated", || {
                    self.runner.with_log(|log| {
                        let sent = log.iter().position(|entry| match entry {
                            LogEntry::Sent(_, body) => {
                                matches!(body.as_ref(), connect_request::Body::Reauthenticate(_))
                            }
                            _ => false,
                        })?;
                        log[sent..]
                            .iter()
                            .any(|entry| match entry {
                                LogEntry::Received(_, body) => {
                                    matches!(
                                        body.as_ref(),
                                        connect_response::Body::Reauthenticated(_)
                                    )
                                }
                                _ => false,
                            })
                            .then_some(())
                    })
                })
                .await
            }
            Expectation::StreamStaysOpen => {
                let (session, from) = self.session.clone().ok_or("the runner never connected")?;
                if self.runner.session_id().as_deref() != Some(session.as_str()) {
                    return Err("the session the runner connected with is gone".to_owned());
                }
                let went_away = self.runner.with_log(|log| {
                    log[from..].iter().any(|entry| match entry {
                        LogEntry::Received(_, body) => {
                            matches!(body.as_ref(), connect_response::Body::GoAway(_))
                        }
                        LogEntry::StreamEnded(..) | LogEntry::StreamClosed(_) => true,
                        _ => false,
                    })
                });
                if went_away {
                    return Err("the stream was closed".to_owned());
                }
                self.runner.heartbeat().await.map(drop).map_err(error)
            }
            Expectation::DirectiveActedOnBeforeHeartbeat { attempt } => {
                self.acted_on_before_heartbeat(attempt).await
            }
            Expectation::RunnerIgnoresDuplicate { attempt } => {
                self.ignores_duplicate(attempt).await
            }
            Expectation::StartFailedDuplicate { attempt } => {
                self.start_failed_duplicate(attempt).await
            }
            Expectation::OutcomeCarriesHead { attempt } => self.outcome_carries_head(attempt).await,
            Expectation::RunnerRequestsPushCredential { attempt } => {
                self.requests_push_credential(attempt)
            }
        }
    }

    /// The attempt's events the plane stored, fenced ones included.
    fn attempt_events(&self, attempt: Attempt) -> Vec<StoredEvent> {
        let id = attempt_id(attempt);
        let mut events = self.plane.events(&self.runner_id);
        events.retain(|stored| stored.event.attempt_id == id);
        events
    }

    /// The runner received the attempt at least twice and runs it on, and,
    /// once a heartbeat shows the plane has handled what the runner sent, the
    /// plane holds one `attempt_started` and no `attempt_start_failed` of it.
    async fn ignores_duplicate(&self, attempt: Attempt) -> Result<(), String> {
        let id = attempt_id(attempt);
        let received = self.runner.with_log(|log| deliveries(log, &id));
        if received < 2 {
            return Err(format!("the runner received the attempt {received} times"));
        }
        if !self
            .runner
            .attempt(&id)
            .is_some_and(|held| held.status == AttemptStatus::Running)
        {
            return Err("the attempt no longer runs".to_owned());
        }
        self.runner.heartbeat().await.map_err(error)?;
        let events = self.attempt_events(attempt);
        let started = events.iter().filter(|stored| is_started(stored)).count();
        let failed = events
            .iter()
            .filter(|stored| start_failure(stored).is_some())
            .count();
        if started == 1 && failed == 0 {
            Ok(())
        } else {
            Err(format!(
                "the plane holds {started} attempt_started and {failed} attempt_start_failed"
            ))
        }
    }

    /// The plane stores an `attempt_start_failed` of the attempt, and, once
    /// a heartbeat shows it has handled what the runner sent, exactly one,
    /// with reason `duplicate`, and no `attempt_started`.
    async fn start_failed_duplicate(&self, attempt: Attempt) -> Result<(), String> {
        eventually("the plane to store attempt_start_failed", || {
            self.attempt_events(attempt)
                .iter()
                .any(|stored| start_failure(stored).is_some())
                .then_some(())
        })
        .await?;
        self.runner.heartbeat().await.map_err(error)?;
        let events = self.attempt_events(attempt);
        let failures: Vec<AttemptStartFailedReason> =
            events.iter().filter_map(start_failure).collect();
        let started = events.iter().filter(|stored| is_started(stored)).count();
        if failures == [AttemptStartFailedReason::Duplicate] && started == 0 {
            Ok(())
        } else {
            Err(format!(
                "the plane holds the start failures {failures:?} and {started} attempt_started"
            ))
        }
    }

    /// The stored outcome of the attempt carries the head its commit step
    /// reached.
    async fn outcome_carries_head(&self, attempt: Attempt) -> Result<(), String> {
        let head = self
            .heads
            .get(attempt.0)
            .ok_or("the attempt reached no head at a commit step")?;
        let found = eventually("the plane to store the outcome", || {
            self.attempt_events(attempt)
                .into_iter()
                .find_map(|stored| match stored.event.body {
                    Some(runner_event::Body::Outcome(outcome)) => Some(outcome.head),
                    _ => None,
                })
        })
        .await?;
        if found.as_ref() == Some(head) {
            Ok(())
        } else {
            Err(format!("the outcome carries head {found:?}, not {head}"))
        }
    }

    /// The runner sent one push credential request more than the plane
    /// granted, each fenced to the attempt at its epoch under its own id, and
    /// the last after what made it due.
    fn requests_push_credential(&self, attempt: Attempt) -> Result<(), String> {
        let id = attempt_id(attempt);
        let epoch = *self
            .epochs
            .get(attempt.0)
            .ok_or("the plane never granted the attempt")?;
        let grants = self.grants.get(attempt.0).copied().unwrap_or(0);
        let requests = self.runner.with_log(push_requests);
        if requests.len() != grants + 1 {
            return Err(format!(
                "the runner sent {} push credential requests after {grants} grants",
                requests.len()
            ));
        }
        let fenced = requests.iter().all(|(_, request)| {
            request.fence.as_ref().is_some_and(|fence| {
                fence.attempt_id == id
                    && fence.lease_epoch == epoch
                    && fence.job_id == job_id(attempt)
            })
        });
        if !fenced {
            return Err(format!(
                "a push credential request is not fenced to {id} at {epoch}"
            ));
        }
        let mut ids: Vec<&str> = requests
            .iter()
            .map(|(_, request)| request.request_id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.len() != requests.len() {
            return Err("two push credential requests share a request id".to_owned());
        }
        let from = self
            .request_from
            .ok_or("nothing made a push credential request due")?;
        match requests.last() {
            Some((last, _)) if *last >= from => Ok(()),
            _ => Err(format!(
                "the last push credential request precedes log entry {from}, what made it due"
            )),
        }
    }

    /// The `Cancel` arrived while the upload was paused and the replay
    /// unacknowledged, the runner receipted it with neither clock moved and
    /// no heartbeat in between, and the plane stores the receipt and then
    /// the cancelled outcome. Then the upload goes on.
    async fn acted_on_before_heartbeat(&mut self, attempt: Attempt) -> Result<(), String> {
        let cancel = self.cancel.take().ok_or("the plane issued no Cancel")?;
        if cancel.attempt != attempt {
            return Err("the Cancel was for another attempt".to_owned());
        }
        let id = cancel.directive_id.clone();
        let (seen, receipt) = eventually("the runner to receipt the Cancel", || {
            self.runner.with_log(|log| {
                let seen = log.iter().find_map(|entry| match entry {
                    LogEntry::DirectiveSeen(moment) if moment.directive_id == id => {
                        Some(moment.clone())
                    }
                    _ => None,
                })?;
                let receipt = log.iter().find_map(|entry| match entry {
                    LogEntry::ReceiptSent(moment) if moment.directive_id == id => {
                        Some(moment.clone())
                    }
                    _ => None,
                })?;
                Some((seen, receipt))
            })
        })
        .await?;
        if self.upload.is_none() || seen.uploads_paused == 0 {
            return Err("the Cancel arrived with no upload paused".to_owned());
        }
        if seen.acked_seq >= self.replay_last || self.replay_last == 0 {
            return Err(format!(
                "the Cancel arrived with acked_seq {}, not below the replayed {}",
                seen.acked_seq, self.replay_last
            ));
        }
        if seen.at != cancel.runner_now
            || receipt.at != cancel.runner_now
            || self.plane.now() != cancel.plane_now
        {
            return Err("a clock moved between the Cancel and its receipt".to_owned());
        }
        if receipt.heartbeats_sent != seen.heartbeats_sent {
            return Err("a heartbeat went out between the Cancel and its receipt".to_owned());
        }
        let attempt_id = attempt_id(attempt);
        let epoch = *self
            .epochs
            .get(attempt.0)
            .ok_or("the attempt was never granted")?;
        eventually(
            "the plane to store the receipt and then the outcome",
            || {
                let events = self.plane.events(&self.runner_id);
                let receipt = events.iter().position(|stored| {
                    matches!(
                        &stored.event.body,
                        Some(runner_event::Body::Receipt(receipt)) if receipt.directive_id == id
                    )
                })?;
                events[receipt..]
                    .iter()
                    .any(|stored| {
                        stored.event.attempt_id == attempt_id
                            && stored.event.lease_epoch == epoch
                            && matches!(
                                &stored.event.body,
                                Some(runner_event::Body::Outcome(outcome))
                                    if outcome.effective_kind() == AttemptOutcomeKind::Cancelled
                            )
                    })
                    .then_some(())
            },
        )
        .await?;
        if let Some(upload) = self.upload.take() {
            upload.pause.release();
            bounded("the released upload", upload.task)
                .await?
                .map_err(|join| format!("the upload task failed: {join}"))?
                .map_err(error)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::v1::{
        AttemptStarted, ClaimResult, EventBatch, Lease, RunnerEvent, StageJob,
    };

    fn started(attempt_id: &str, lease_epoch: u64) -> LogEntry {
        LogEntry::Sent(
            1,
            Box::new(connect_request::Body::Events(EventBatch {
                events: vec![RunnerEvent {
                    seq: 1,
                    job_id: "job-A".to_owned(),
                    attempt_id: attempt_id.to_owned(),
                    lease_epoch,
                    body: Some(runner_event::Body::Started(AttemptStarted {})),
                    ..RunnerEvent::default()
                }],
            })),
        )
    }

    fn claim_result(attempt_id: &str, epoch: u64) -> LogEntry {
        LogEntry::Received(
            1,
            Box::new(connect_response::Body::ClaimResult(ClaimResult {
                request_id: "claim-1".to_owned(),
                assignments: vec![Assignment {
                    work: Some(assignment::Work::Stage(StageJob {
                        job_id: "job-A".to_owned(),
                        attempt_id: attempt_id.to_owned(),
                        ..StageJob::default()
                    })),
                    lease: Some(Lease {
                        epoch,
                        expires_at: None,
                    }),
                    ..Assignment::default()
                }],
                ..ClaimResult::default()
            })),
        )
    }

    #[test]
    fn a_start_counts_as_delivered_only_after_its_claim_result() {
        let alone = [started("attempt-A", 1)];
        let late = [started("attempt-A", 1), claim_result("attempt-A", 1)];
        let first = [claim_result("attempt-A", 1), started("attempt-A", 1)];

        assert_eq!(undelivered(&alone).as_deref(), Some("attempt-A"));
        assert_eq!(undelivered(&late).as_deref(), Some("attempt-A"));
        assert_eq!(undelivered(&first), None);
    }

    #[test]
    fn a_claim_result_at_another_epoch_does_not_deliver_the_start() {
        let log = [claim_result("attempt-A", 1), started("attempt-A", 2)];

        assert_eq!(undelivered(&log).as_deref(), Some("attempt-A"));
    }
}
