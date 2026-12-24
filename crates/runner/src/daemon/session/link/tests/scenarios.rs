//! The runner-side driver: the scenarios of the scenario list whose steps happen below the
//! `PlaneLink` trait, and `directive_latency` with a real upload and replay in flight, run
//! against the runner's link and a `RunningFakePlane` that checks bearer tokens.
//!
//! The driver plays the runner directly on the store-backed link: each scenario gets a fresh
//! fake, a joined runner, a store, a link and, where a step needs one, a TCP relay in front of
//! `Connect`. Each step maps onto the link, the fake's hooks or the relay, and returns once its
//! evidence holds, waiting only through [`eventually`] and [`bounded`]. The first step that
//! fails ends its scenario with a [`ScenarioFailure`] naming the step and its evidence; a step
//! the driver does not map fails the same way, so a change to the scenario list shows.
//!
//! The steps the driver maps:
//!
//! - `RunnerConnects` sends a `Hello`, retried while the connection recovers from a freeze;
//!   before a `PlaneWithholdsAcks`, it first delays every `Ack` by an hour of the frozen plane
//!   clock, so none of the replay it starts is acknowledged;
//! - `RunnerSkipsSeq` arms the link's seq-skip seam on the next seq, `PlaneRequestsResend` waits
//!   for the link's `Resend` log line, and `RunnerResendsFrom` reads the plane's store;
//! - `ConnectionGoesHalfOpen` freezes the relay, so keep-alive ends the link's stream while the
//!   plane's side stays registered until the next `Hello` supersedes it;
//! - `RunnerUploadsBlob` before `PlaneLosesUncommittedBlobs` holds the relay and puts the record,
//!   whose blob goes over the direct channel; `RunnerSendsRecordPut` then releases the relay.
//!   Before a `Cancel`, it pauses the record's upload after its first chunk instead;
//! - `TimePasses` heartbeats and moves both clocks in 30 s slices.

use std::pin::Pin;
use std::task::{Context, Waker};
use std::time::{Instant as StdInstant, SystemTime};

use mintswarm_proto::fakes::conformance::{LINK_LEVEL, is_transport_only};
use mintswarm_proto::fakes::plane::{AttemptState, RunningFakePlane};
use mintswarm_proto::fakes::scenarios::{
    Action, Attempt, Expectation, Fault, Outcome, SCENARIOS, Scenario, Step,
};

use super::harness::{
    self, Channels, Joined, Log, QUIET, Relay, TestClock, bounded, eventually, generation,
    heartbeat_acks, heartbeat_of, open_store, position, sha256_hex, stored, stored_link,
    token_source,
};
use super::*;

/// The scenarios whose steps happen below the trait, which only this driver runs.
pub(super) const TRANSPORT_ONLY: &[&str] = &[
    "superseded_stream",
    "seq_gap",
    "need_blobs",
    "token_refresh",
];

/// The longest step the clocks take in `TimePasses`: half the fake's 60 s lease.
const TIME_SLICE: u64 = 30;

/// How long a delayed `Ack` waits on the frozen plane clock: past every scenario.
const HOUR: Duration = Duration::from_secs(3600);

/// How often a `Hello` is tried again while the connection recovers.
const RETRY: Duration = Duration::from_millis(50);

/// How often keep-alive pings a relayed `Connect` connection that a freeze makes half-open.
const KEEP_ALIVE: Duration = Duration::from_millis(300);

/// The job every attempt belongs to.
const JOB_ID: &str = "scenario-job";

/// The bytes of the record a scenario puts.
const RECORD: &[u8] = b"{\"scenario\":true}";

/// The head a cancelled attempt reports.
const HEAD: &str = "b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0";

/// A scenario that failed: at a step, or in its setup with no index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScenarioFailure {
    pub(super) scenario: &'static str,
    pub(super) index: Option<usize>,
    pub(super) step: Option<Step>,
    pub(super) evidence: String,
}

impl std::fmt::Display for ScenarioFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.index, &self.step) {
            (Some(index), Some(step)) => write!(
                f,
                "{} failed at step {index}, {step:?}: {}",
                self.scenario, self.evidence
            ),
            _ => write!(
                f,
                "{} failed outside its steps: {}",
                self.scenario, self.evidence
            ),
        }
    }
}

/// Runs `scenario` against a fresh fake and link.
pub(super) async fn run(scenario: &'static Scenario) -> Result<(), ScenarioFailure> {
    let failure = |index, step, evidence| ScenarioFailure {
        scenario: scenario.name,
        index,
        step,
        evidence,
    };
    let mut driver = Driver::start(scenario)
        .await
        .map_err(|evidence| failure(None, None, evidence))?;
    for (index, step) in scenario.steps.iter().enumerate() {
        driver
            .step(index, *step)
            .await
            .map_err(|evidence| failure(Some(index), Some(*step), evidence))?;
    }
    Ok(())
}

/// Runs the scenario of the list named `name`.
pub(super) async fn run_scenario(name: &'static str) -> Result<(), ScenarioFailure> {
    match SCENARIOS.iter().find(|scenario| scenario.name == name) {
        Some(scenario) => run(scenario).await,
        None => Err(ScenarioFailure {
            scenario: name,
            index: None,
            step: None,
            evidence: "no scenario of the list has the name".to_owned(),
        }),
    }
}

/// Runs each of `scenarios` in a task of its own, one after another, and gives every failure,
/// a panic in a fake or a library included.
pub(super) async fn run_all(scenarios: &[&'static Scenario]) -> Vec<ScenarioFailure> {
    let mut failures = Vec::new();
    for &scenario in scenarios {
        match tokio::spawn(run(scenario)).await {
            Ok(Ok(())) => {}
            Ok(Err(failure)) => failures.push(failure),
            Err(error) => failures.push(ScenarioFailure {
                scenario: scenario.name,
                index: None,
                step: None,
                evidence: panic_text(error),
            }),
        }
    }
    failures
}

/// What a task that did not finish says.
fn panic_text(error: tokio::task::JoinError) -> String {
    if !error.is_panic() {
        return format!("the task was cancelled: {error}");
    }
    let panic = error.into_panic();
    let text = panic
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_owned());
    format!("panicked: {text}")
}

/// A future enabled on the link's directive notify.
type Notified = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A future on `link`'s directive notify, enabled so a notification sent after this call wakes
/// it; a permit stored by an earlier notification is consumed first, as the suite does.
fn enable_notify(link: &Link) -> Notified {
    let enabled = || {
        let notify = link.directive_notify();
        let mut notified: Notified = Box::pin(async move { notify.notified().await });
        let stale = poll_once(&mut notified);
        (notified, stale)
    };
    let (notified, stale) = enabled();
    if stale { enabled().0 } else { notified }
}

/// Polls `notified` once with a no-op waker; whether it is ready.
fn poll_once(notified: &mut Notified) -> bool {
    let mut context = Context::from_waker(Waker::noop());
    notified.as_mut().poll(&mut context).is_ready()
}

/// The attempt id of a symbolic attempt.
fn attempt_id(attempt: Attempt) -> String {
    format!("scenario-attempt-{}", attempt.0)
}

/// One scenario's world and what its steps have seen.
struct Driver {
    scenario: &'static Scenario,
    plane: RunningFakePlane,
    runner: String,
    /// Holds the runner directory and the store.
    _joined: Joined,
    store: Arc<Mutex<Store>>,
    /// The store's outbox epoch, under which the plane stores the runner's events.
    epoch: String,
    link: Link,
    relay: Option<Relay>,
    clock: TestClock,
    log: Log,
    /// The attempts the runner holds, with their epochs.
    held: Vec<(Attempt, u64)>,
    /// The last accepted `Hello`'s answer and generation, and the log's length then.
    accepted: Option<wire::HelloAccepted>,
    number: u64,
    connected_at: usize,
    /// Whether the relay froze the connection the link had.
    frozen: bool,
    /// The plane's duplicate count when the seq was skipped.
    duplicates: u64,
    /// The store's last seq when the runner last connected.
    replay_last: u64,
    /// Whether the record was put while the relay held `Connect`.
    record_held: bool,
    /// The pause holding the record's upload.
    pause: Option<UploadPause>,
    /// Behind a mutex, which makes the driver `Sync` while its future is only `Send`.
    notified: Mutex<Option<Notified>>,
    /// The plane's heartbeat count and clock when the `Cancel` was issued.
    at_cancel: Option<(u64, SystemTime)>,
    /// The `Cancel` the runner receipted.
    cancelled: Option<String>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.link.close();
    }
}

impl Driver {
    /// A fresh fake, a runner joined to it and a link, with a relay and keep-alive when the
    /// scenario's steps need them.
    async fn start(scenario: &'static Scenario) -> Result<Driver, String> {
        let has = |step| scenario.steps.contains(&step);
        let half_open = has(Step::Fault(Fault::ConnectionGoesHalfOpen));
        let relayed = half_open || has(Step::Fault(Fault::PlaneLosesUncommittedBlobs));
        let mut plane = harness::checking();
        if has(Step::Expect(Expectation::RunnerReauthenticates)) {
            // The refresher looks at the token every heartbeat period.
            plane = plane.heartbeat_seconds(1);
        }
        let plane = plane
            .start()
            .await
            .map_err(|error| format!("the fake does not start: {error}"))?;
        let joined = harness::joined(&plane).await?;
        let relay = match relayed {
            true => Some(Relay::start(harness::address(&plane)?).await?),
            false => None,
        };
        let connect_url = relay
            .as_ref()
            .map_or_else(|| plane.url().to_owned(), |relay| relay.url.clone());
        let channels = Channels::new(plane.url(), &connect_url, half_open.then_some(KEEP_ALIVE))?;
        let clock = TestClock::new(plane.now());
        let log = Log::default();
        let store = open_store(&joined.tmp.path().join("store"))?;
        let epoch = position(&store)?.outbox_epoch;
        let tokens = token_source(&joined.identity, &channels, &clock);
        let link = stored_link(&store, Some(tokens), &channels, &log);
        Ok(Driver {
            scenario,
            runner: joined.runner_id.clone(),
            plane,
            _joined: joined,
            store,
            epoch,
            link,
            relay,
            clock,
            log,
            held: Vec::new(),
            accepted: None,
            number: 0,
            connected_at: 0,
            frozen: false,
            duplicates: 0,
            replay_last: 0,
            record_held: false,
            pause: None,
            notified: Mutex::new(None),
            at_cancel: None,
            cancelled: None,
        })
    }

    /// Applies step `index`, `step`, of the scenario.
    async fn step(&mut self, index: usize, step: Step) -> Result<(), String> {
        let next = self.scenario.steps.get(index + 1).copied();
        match step {
            Step::Action(Action::RunnerConnects) => self.connect(next).await,
            Step::Action(Action::RunnerEmitsEvents { count }) => self.emit(count).await,
            Step::Action(Action::PlaneSendsAssignment { attempt, epoch }) => {
                self.assign(attempt, epoch).await
            }
            Step::Action(Action::RunnerUploadsBlob { attempt })
                if next == Some(Step::Fault(Fault::PlaneLosesUncommittedBlobs)) =>
            {
                self.upload_behind_a_hold(attempt).await
            }
            Step::Action(Action::RunnerUploadsBlob { attempt }) => {
                self.upload_paused(attempt).await
            }
            Step::Action(Action::RunnerSendsRecordPut { .. }) if self.record_held => {
                self.relay()?.release();
                Ok(())
            }
            Step::Action(Action::PlaneIssuesCancel { attempt }) => self.issue_cancel(attempt),
            Step::Action(Action::TimePasses { seconds }) => self.time_passes(seconds).await,
            Step::Fault(Fault::RunnerSkipsSeq) => self.skip_seq(),
            Step::Fault(Fault::ConnectionGoesHalfOpen) => {
                self.relay()?.freeze();
                self.frozen = true;
                Ok(())
            }
            Step::Fault(Fault::PlaneLosesUncommittedBlobs) => {
                match self.plane.lose_uncommitted_blobs() {
                    1 => Ok(()),
                    lost => Err(format!("the plane lost {lost} blobs, not the one uploaded")),
                }
            }
            Step::Fault(Fault::ConnectionDrops) => {
                self.plane.drop_stream(&self.runner);
                self.ended().await
            }
            Step::Fault(Fault::PlaneWithholdsAcks) => {
                self.plane.withhold_acks(&self.runner);
                Ok(())
            }
            Step::Expect(Expectation::AttemptStarted { attempt }) => self.started(attempt).await,
            Step::Expect(Expectation::Acked { seq }) => self.acked(seq).await,
            Step::Expect(Expectation::HelloAccepted { acked_seq }) => {
                match self.accepted.as_ref().map(|accepted| accepted.acked_seq) {
                    Some(found) if found == acked_seq => Ok(()),
                    found => Err(format!(
                        "the last HelloAccepted acknowledged {found:?}, not {acked_seq}"
                    )),
                }
            }
            Step::Expect(Expectation::PlaneRequestsResend { from }) => {
                self.logged(&format!("the plane asks to resend from seq {from}"))
                    .await
            }
            Step::Expect(Expectation::RunnerResendsFrom { seq }) => self.resent_from(seq).await,
            Step::Expect(Expectation::OldStreamSuperseded) => self.superseded().await,
            Step::Expect(Expectation::PlaneAsksForBlobs { seq }) => {
                self.logged(&format!("the plane needs 1 blobs for seq {seq}"))
                    .await
            }
            Step::Expect(Expectation::RunnerReuploadsBlobs { attempt }) => {
                self.reuploaded(attempt).await
            }
            Step::Expect(Expectation::RunnerReauthenticates) => {
                let number = self.number;
                self.logged(&format!("generation {number}: sent Reauthenticate"))
                    .await?;
                self.logged(&format!("generation {number}: reauthenticated"))
                    .await
            }
            Step::Expect(Expectation::StreamStaysOpen) => self.stays_open().await,
            Step::Expect(Expectation::DirectiveActedOnBeforeHeartbeat { attempt }) => {
                self.acted_on_before_heartbeat(attempt).await
            }
            Step::Expect(Expectation::Outcome {
                attempt,
                epoch,
                outcome: Outcome::Cancelled,
            }) => self.cancelled_outcome(attempt, epoch).await,
            _ => Err("the driver does not map this step".to_owned()),
        }
    }

    fn relay(&self) -> Result<&Relay, String> {
        self.relay
            .as_ref()
            .ok_or_else(|| "the scenario has no relay".to_owned())
    }

    /// The attempts the runner holds, as a `Hello` and a heartbeat list them.
    fn held_attempts(&self) -> Vec<wire::HeldAttempt> {
        self.held
            .iter()
            .map(|&(attempt, epoch)| wire::HeldAttempt {
                attempt_id: attempt_id(attempt),
                lease_epoch: epoch,
                phase: "running".to_owned(),
            })
            .collect()
    }

    /// The epoch the runner holds `attempt` at.
    fn epoch_of(&self, attempt: Attempt) -> Result<u64, String> {
        self.held
            .iter()
            .find(|(held, _)| *held == attempt)
            .map(|&(_, epoch)| epoch)
            .ok_or_else(|| format!("attempt {} was never assigned", attempt.0))
    }

    /// An event of `attempt`, fenced at the epoch the runner holds it at.
    fn fenced(
        &self,
        attempt: Attempt,
        body: wire::runner_event::Body,
    ) -> Result<wire::RunnerEvent, String> {
        Ok(wire::RunnerEvent {
            job_id: JOB_ID.to_owned(),
            attempt_id: attempt_id(attempt),
            lease_epoch: self.epoch_of(attempt)?,
            at: Some(prost_types::Timestamp::from(self.plane.now())),
            body: Some(body),
            ..wire::RunnerEvent::default()
        })
    }

    async fn report(&self, event: wire::RunnerEvent) -> Result<(), String> {
        bounded("report", self.link.report(event))
            .await?
            .map_err(|error| format!("report failed: {error}"))
    }

    /// The plane's stored events of the runner under the store's epoch.
    fn stored(&self) -> Vec<mintswarm_proto::fakes::plane::StoredEvent> {
        stored(&self.plane, &self.runner, &self.epoch)
    }

    /// Waits until the log holds `line`.
    async fn logged(&self, line: &str) -> Result<(), String> {
        eventually(&format!("the log line \"{line}\""), || {
            self.log.text().contains(line).then_some(())
        })
        .await
    }

    /// Waits until the link's generation is not open.
    async fn ended(&self) -> Result<(), String> {
        eventually("the link's generation ends", || {
            (!matches!(
                generation(&self.link).phase,
                Phase::Open(_) | Phase::Opening
            ))
            .then_some(())
        })
        .await
    }

    async fn connect(&mut self, next: Option<Step>) -> Result<(), String> {
        if next == Some(Step::Fault(Fault::PlaneWithholdsAcks)) {
            // The fake ends withheld acks at the Hello, so the delay holds the replay's acks.
            self.plane.delay_acks(&self.runner, HOUR);
        }
        self.replay_last = position(&self.store)?.last_seq;
        let hello = wire::Hello {
            held_attempts: self.held_attempts(),
            ..harness::hello_template(0)
        };
        let started = StdInstant::now();
        let accepted = loop {
            let answer = bounded("hello", self.link.hello(hello.clone())).await?;
            match answer {
                Ok(accepted) => break accepted,
                Err(LinkError::Failed(_) | LinkError::TimedOut | LinkError::Disconnected)
                    if self.frozen && started.elapsed() < harness::BOUND =>
                {
                    tokio::time::sleep(RETRY).await;
                }
                Err(error) => return Err(format!("the Hello was not accepted: {error}")),
            }
        };
        self.number = generation(&self.link).number;
        self.connected_at = self.log.text().len();
        self.accepted = Some(accepted);
        Ok(())
    }

    async fn emit(&self, count: u64) -> Result<(), String> {
        for _ in 0..count {
            self.report(harness::warning("scenario", self.plane.now()))
                .await?;
        }
        Ok(())
    }

    async fn assign(&mut self, attempt: Attempt, epoch: u64) -> Result<(), String> {
        let id = attempt_id(attempt);
        self.plane.assign(&self.runner, JOB_ID, &id, epoch);
        let assignments = bounded("claim", self.link.claim(1))
            .await?
            .map_err(|error| format!("claim failed: {error}"))?;
        let [assignment] = <[wire::Assignment; 1]>::try_from(assignments)
            .map_err(|found| format!("claim(1) returned {} assignments", found.len()))?;
        let found = match &assignment.work {
            Some(wire::assignment::Work::Stage(stage)) => (&stage.job_id, &stage.attempt_id),
            Some(wire::assignment::Work::Step(step)) => (&step.job_id, &step.attempt_id),
            None => return Err("the assignment carries no work".to_owned()),
        };
        let found_epoch = assignment.lease.as_ref().map_or(0, |lease| lease.epoch);
        if (found.0.as_str(), found.1.as_str(), found_epoch) != (JOB_ID, id.as_str(), epoch) {
            return Err(format!(
                "claim(1) returned job {} attempt {} at epoch {found_epoch}",
                found.0, found.1
            ));
        }
        self.held.retain(|(held, _)| *held != attempt);
        self.held.push((attempt, epoch));
        Ok(())
    }

    async fn started(&self, attempt: Attempt) -> Result<(), String> {
        let event = self.fenced(
            attempt,
            wire::runner_event::Body::Started(wire::AttemptStarted {}),
        )?;
        self.report(event).await?;
        let id = attempt_id(attempt);
        eventually("the plane stores attempt_started unfenced", || {
            self.stored()
                .iter()
                .any(|stored| {
                    !stored.fenced
                        && stored.event.attempt_id == id
                        && matches!(
                            stored.event.body,
                            Some(wire::runner_event::Body::Started(_))
                        )
                })
                .then_some(())
        })
        .await
    }

    async fn acked(&self, seq: u64) -> Result<(), String> {
        let acked = eventually(&format!("the store acknowledges seq {seq}"), || {
            let acked = position(&self.store)
                .map(|position| position.first_unacked_seq.saturating_sub(1))
                .unwrap_or(0);
            (acked >= seq).then_some(acked)
        })
        .await?;
        if acked != seq {
            return Err(format!("the store acknowledged {acked}, not {seq}"));
        }
        Ok(())
    }

    fn skip_seq(&mut self) -> Result<(), String> {
        let last = position(&self.store)?.last_seq;
        self.link.skip_seq_once(last + 1);
        self.duplicates = self.plane.counters().duplicates;
        Ok(())
    }

    async fn resent_from(&self, seq: u64) -> Result<(), String> {
        let last = position(&self.store)?.last_seq;
        let stored = eventually(&format!("the plane stores seq {seq} to {last}"), || {
            let stored = self.stored();
            let highest = stored.iter().map(|event| event.seq).max().unwrap_or(0);
            (stored.iter().any(|event| event.seq == seq) && highest >= last).then_some(stored)
        })
        .await?;
        for expected in 1..=last {
            let count = stored.iter().filter(|event| event.seq == expected).count();
            if count != 1 {
                return Err(format!("the plane holds seq {expected} {count} times"));
            }
        }
        let duplicates = self.plane.counters().duplicates;
        if duplicates != self.duplicates {
            return Err(format!(
                "the plane dropped {} duplicates since the skip: the resend began before seq {seq}",
                duplicates - self.duplicates
            ));
        }
        Ok(())
    }

    async fn superseded(&self) -> Result<(), String> {
        let superseded = eventually("the plane supersedes the old stream", || {
            let superseded = self.plane.superseded(&self.runner);
            (superseded >= 1).then_some(superseded)
        })
        .await?;
        if superseded != 1 {
            return Err(format!("the plane superseded {superseded} streams, not 1"));
        }
        Ok(())
    }

    /// The record `RunnerSendsRecordPut` names, fenced to `attempt`.
    fn record(&self, attempt: Attempt) -> Result<wire::RunnerEvent, String> {
        self.fenced(
            attempt,
            wire::runner_event::Body::Record(wire::RecordPut {
                kind: "scenario".to_owned(),
                version: 1,
                sha256: sha256_hex(RECORD),
                size: RECORD.len() as u64,
            }),
        )
    }

    async fn put_record(&self, attempt: Attempt) -> Result<(), String> {
        let record = self.record(attempt)?;
        bounded("put_record", self.link.put_record(record, RECORD.to_vec()))
            .await?
            .map_err(|error| format!("put_record failed: {error}"))
    }

    async fn upload_behind_a_hold(&mut self, attempt: Attempt) -> Result<(), String> {
        self.relay()?.hold();
        self.put_record(attempt).await?;
        eventually("the record's blob is uploaded", || {
            let counts = self.link.blob_counts();
            (counts.uploaded == 1 && counts.in_flight == 0).then_some(())
        })
        .await?;
        self.record_held = true;
        Ok(())
    }

    async fn upload_paused(&mut self, attempt: Attempt) -> Result<(), String> {
        let pause = UploadPause::new();
        self.link.pause_next_upload(&pause);
        self.put_record(attempt).await?;
        bounded("the upload to pause after its first chunk", pause.paused()).await?;
        self.pause = Some(pause);
        Ok(())
    }

    async fn reuploaded(&self, attempt: Attempt) -> Result<(), String> {
        eventually(
            "every NeedBlobs answered and the blob uploaded again",
            || {
                let counts = self.link.blob_counts();
                let text = self.log.text();
                let asked = text.matches("the plane needs ").count();
                let answered = text
                    .lines()
                    .filter(|line| {
                        line.contains("NeedBlobs for seq") && line.contains(": uploading")
                    })
                    .count();
                (counts.uploaded == 2 && counts.in_flight == 0 && asked >= 1 && asked == answered)
                    .then_some(())
            },
        )
        .await?;
        let id = attempt_id(attempt);
        let records = |stored: &[mintswarm_proto::fakes::plane::StoredEvent]| {
            stored
                .iter()
                .filter(|event| {
                    event.event.attempt_id == id
                        && matches!(event.event.body, Some(wire::runner_event::Body::Record(_)))
                })
                .map(|event| event.fenced)
                .collect::<Vec<_>>()
        };
        let found = records(&self.stored());
        if found != [false] {
            return Err(format!(
                "the plane holds the record as {found:?}, not once unfenced"
            ));
        }
        let duplicates = self.plane.counters().duplicates;
        if duplicates != 0 {
            return Err(format!("the plane dropped {duplicates} duplicates"));
        }
        let counts = self.link.blob_counts();
        let events = self.stored().len();
        tokio::time::sleep(QUIET).await;
        if self.link.blob_counts() != counts
            || self.stored().len() != events
            || self.plane.counters().duplicates != 0
        {
            return Err("the link sent again after the re-upload".to_owned());
        }
        Ok(())
    }

    async fn time_passes(&self, seconds: u64) -> Result<(), String> {
        let mut left = seconds;
        while left > 0 {
            let by = left.min(TIME_SLICE);
            left -= by;
            let last_seq = position(&self.store)?.last_seq;
            let hb = heartbeat_of(self.held_attempts(), last_seq);
            bounded("heartbeat", self.link.heartbeat(hb))
                .await?
                .map_err(|error| format!("heartbeat failed: {error}"))?;
            let by = Duration::from_secs(by);
            self.plane.advance(by).await;
            self.clock.advance(by);
        }
        Ok(())
    }

    async fn stays_open(&self) -> Result<(), String> {
        let current = generation(&self.link);
        if current.number != self.number || !matches!(current.phase, Phase::Open(_)) {
            return Err(format!(
                "generation {} is no longer open: {current:?}",
                self.number
            ));
        }
        let superseded = self.plane.superseded(&self.runner);
        if superseded != 0 {
            return Err(format!("the plane superseded {superseded} streams"));
        }
        let text = self.log.text();
        let since = text.get(self.connected_at..).unwrap_or_default();
        for end in ["GoAway", "the stream closed", "the stream ended"] {
            if since.contains(end) {
                return Err(format!("the log shows the stream's end: {since}"));
            }
        }
        let number = self.number;
        let acks = heartbeat_acks(&self.link, number)
            .ok_or_else(|| format!("generation {number}'s stream is gone"))?;
        self.link
            .send_timer_heartbeat(heartbeat_of(self.held_attempts(), 0));
        eventually("a heartbeat round trip on the same stream", || {
            (heartbeat_acks(&self.link, number) == Some(acks + 1)).then_some(())
        })
        .await
    }

    fn issue_cancel(&mut self, attempt: Attempt) -> Result<(), String> {
        let id = attempt_id(attempt);
        let lease_epoch = self
            .plane
            .attempt(&id)
            .map(|record| record.lease_epoch)
            .ok_or_else(|| format!("the plane does not know {id}"))?;
        *self
            .notified
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner) = Some(enable_notify(&self.link));
        let beats = self
            .plane
            .last_heartbeat(&self.runner)
            .map_or(0, |(count, _)| count);
        self.at_cancel = Some((beats, self.plane.now()));
        self.plane.issue_directive(
            &self.runner,
            wire::directive::Kind::Cancel(wire::directive::Cancel {
                attempt_id: id,
                lease_epoch,
            }),
        );
        Ok(())
    }

    async fn acted_on_before_heartbeat(&mut self, attempt: Attempt) -> Result<(), String> {
        let notified = self
            .notified
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| "no directive was issued".to_owned())?;
        let seconds = self
            .accepted
            .as_ref()
            .and_then(|accepted| accepted.timings)
            .map_or(0, |timings| timings.heartbeat_seconds);
        let period = Duration::from_secs(seconds.max(1).into());
        tokio::time::timeout(period, notified)
            .await
            .map_err(|_| "directive_notify did not fire within the heartbeat period".to_owned())?;

        let counts = self.link.blob_counts();
        if counts.uploaded != 0 || counts.in_flight == 0 {
            return Err(format!("the upload is no longer held: {counts:?}"));
        }
        let acked = bounded("acked", self.link.acked())
            .await?
            .map_err(|error| format!("acked failed: {error}"))?
            .0;
        if acked >= self.replay_last {
            return Err(format!(
                "acked is {acked}: the replay to {} is no longer in flight",
                self.replay_last
            ));
        }
        let (beats, at) = self
            .at_cancel
            .ok_or_else(|| "the Cancel's moment was not kept".to_owned())?;
        let now_beats = self
            .plane
            .last_heartbeat(&self.runner)
            .map_or(0, |(count, _)| count);
        if now_beats != beats || self.plane.now() != at {
            return Err("a heartbeat or a clock move came before the notify".to_owned());
        }

        let id = attempt_id(attempt);
        let last_seq = position(&self.store)?.last_seq;
        let directives = bounded(
            "heartbeat",
            self.link
                .heartbeat(heartbeat_of(self.held_attempts(), last_seq)),
        )
        .await?
        .map_err(|error| format!("heartbeat failed: {error}"))?;
        let cancel = directives
            .iter()
            .find(|directive| {
                matches!(&directive.kind, Some(wire::directive::Kind::Cancel(cancel))
                    if cancel.attempt_id == id)
            })
            .ok_or_else(|| format!("the heartbeat returned no Cancel for {id}"))?;
        let receipt = self.fenced(
            attempt,
            wire::runner_event::Body::Receipt(wire::DirectiveReceipt {
                directive_id: cancel.directive_id.clone(),
                disposition: wire::DirectiveDisposition::Cancelled.into(),
                detail: String::new(),
            }),
        )?;
        self.report(receipt).await?;
        self.cancelled = Some(cancel.directive_id.clone());
        Ok(())
    }

    async fn cancelled_outcome(&mut self, attempt: Attempt, epoch: u64) -> Result<(), String> {
        let directive_id = self
            .cancelled
            .clone()
            .ok_or_else(|| "no Cancel was receipted".to_owned())?;
        let id = attempt_id(attempt);
        let record = self.plane.attempt(&id);
        let holds = record.as_ref().is_some_and(|record| {
            matches!(record.state, AttemptState::Assigned | AttemptState::Started)
                && record.lease_epoch == epoch
                && record.expires_at > self.plane.now()
        });
        if !holds {
            return Err(format!(
                "the plane does not hold {id} at epoch {epoch}: {record:?}"
            ));
        }
        if let Some(pause) = self.pause.take() {
            pause.release();
            let uploaded = eventually("the released upload finishes", || {
                let counts = self.link.blob_counts();
                (counts.uploaded >= 1 && counts.in_flight == 0).then_some(counts.uploaded)
            })
            .await?;
            if uploaded != 1 {
                return Err(format!("the blob was uploaded {uploaded} times, not once"));
            }
        }
        let outcome = self.fenced(
            attempt,
            wire::runner_event::Body::Outcome(wire::AttemptOutcome {
                kind: wire::AttemptOutcomeKind::Cancelled.into(),
                reason: "cancelled by the plane".to_owned(),
                head: Some(HEAD.to_owned()),
            }),
        )?;
        self.report(outcome).await?;
        let is_receipt = |event: &wire::RunnerEvent| {
            matches!(&event.body, Some(wire::runner_event::Body::Receipt(receipt))
                if receipt.directive_id == directive_id
                    && receipt.disposition() == wire::DirectiveDisposition::Cancelled)
        };
        let is_outcome = |event: &wire::RunnerEvent| {
            event.attempt_id == id
                && matches!(event.body, Some(wire::runner_event::Body::Outcome(_)))
        };
        let stored = eventually("the plane stores the receipt and then the outcome", || {
            let stored = self.stored();
            let receipt = stored.iter().position(|event| is_receipt(&event.event));
            let outcome = stored.iter().position(|event| is_outcome(&event.event));
            matches!((receipt, outcome), (Some(receipt), Some(outcome)) if receipt < outcome)
                .then_some(stored)
        })
        .await?;
        let receipts = stored
            .iter()
            .filter(|event| is_receipt(&event.event))
            .count();
        let outcomes: Vec<bool> = stored
            .iter()
            .filter(|event| is_outcome(&event.event))
            .map(|event| event.fenced)
            .collect();
        if receipts != 1 || outcomes != [false] {
            return Err(format!(
                "the plane holds {receipts} receipts and outcomes fenced {outcomes:?}, not one each unfenced"
            ));
        }
        Ok(())
    }
}

/// The scenarios of the list `names` names, failing on a name the list does not hold.
fn listed(names: &[&str]) -> Vec<&'static Scenario> {
    names
        .iter()
        .map(|name| {
            SCENARIOS
                .iter()
                .find(|scenario| scenario.name == *name)
                .unwrap_or_else(|| panic!("the scenario list holds {name}"))
        })
        .collect()
}

/// Asserts that no scenario failed, printing each failure.
fn assert_passed(failures: &[ScenarioFailure]) {
    let report: Vec<String> = failures.iter().map(ToString::to_string).collect();
    assert!(failures.is_empty(), "{}", report.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_transport_only_scenarios_pass_against_the_link() {
    assert_passed(&run_all(&listed(TRANSPORT_ONLY)).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directive_latency_passes_with_an_upload_and_a_replay_in_flight() {
    assert_passed(&run_all(&listed(&["directive_latency"])).await);
}

/// A step the driver does not map.
const UNMAPPED: Step = Step::Fault(Fault::PushRejectedForAuthentication);

static UNMAPPED_ONE: Scenario = Scenario {
    name: "unmapped_one",
    summary: "a step the driver does not map",
    steps: &[UNMAPPED],
};

static UNMAPPED_TWO: Scenario = Scenario {
    name: "unmapped_two",
    summary: "another scenario with a step the driver does not map",
    steps: &[UNMAPPED],
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_driver_reports_every_failing_scenario() {
    let mut scenarios = vec![&UNMAPPED_ONE, &UNMAPPED_TWO];
    scenarios.extend(listed(&["seq_gap"]));
    let failures = run_all(&scenarios).await;
    let found: Vec<_> = failures
        .iter()
        .map(|failure| (failure.scenario, failure.index, failure.step))
        .collect();
    assert_eq!(
        found,
        [
            ("unmapped_one", Some(0), Some(UNMAPPED)),
            ("unmapped_two", Some(0), Some(UNMAPPED)),
        ],
        "{failures:?}"
    );
}

#[tokio::test]
async fn a_name_the_list_does_not_hold_fails_outside_the_steps() {
    let failure = run_scenario("no_such_scenario").await.unwrap_err();
    assert_eq!((failure.index, failure.step), (None, None), "{failure}");
}

#[test]
fn the_two_runs_cover_the_scenario_list() {
    assert!(
        LINK_LEVEL.iter().all(|name| !TRANSPORT_ONLY.contains(name)),
        "the two runs share a scenario"
    );
    let mut covered: Vec<&str> = LINK_LEVEL.iter().chain(TRANSPORT_ONLY).copied().collect();
    covered.sort_unstable();
    let mut names: Vec<&str> = SCENARIOS.iter().map(|scenario| scenario.name).collect();
    names.sort_unstable();
    let mut distinct = names.clone();
    distinct.dedup();
    assert_eq!(distinct, names, "a scenario name is listed twice");
    assert_eq!(covered, names);
    for scenario in SCENARIOS {
        let below = scenario.steps.iter().any(is_transport_only);
        assert_eq!(
            below,
            TRANSPORT_ONLY.contains(&scenario.name),
            "{} has a transport-only step: {below}",
            scenario.name
        );
    }
}
