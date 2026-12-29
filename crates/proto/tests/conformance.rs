//! The conformance suite against an in-memory plane link: every link-level
//! case passes, the case list matches the scenario list, and links that
//! return malformed messages or break the protocol fail the cases they
//! should, at the steps they should.

#![cfg(test)]

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::ids::Seq;
use mintswarm_proto::PlaneLink;
use mintswarm_proto::check::Rule;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::fakes::conformance::{
    self, ConformanceTarget, Failure, LINK_LEVEL, Reason, Report, is_transport_only,
};
use mintswarm_proto::fakes::plane::{AttemptRecord, AttemptState, StoredEvent};
use mintswarm_proto::fakes::scenarios::{Action, Attempt, Expectation, Fault, SCENARIOS, Step};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1 as wire;
use tokio::sync::Notify;

/// This runner's id in the in-memory plane's lease table.
const RUNNER: &str = "runner";

/// The lowest protocol minor the in-memory plane accepts.
const MIN_PROTOCOL_MINOR: u32 = 1;

/// How long a lease runs after each renewal.
const LEASE_SECONDS: u32 = 60;

/// How often the runner heartbeats.
const HEARTBEAT_SECONDS: u32 = 10;

/// How long a plane restart extends each live lease, at least.
const RESTART_GRACE: Duration = Duration::from_secs(120);

// The in-memory plane.

/// One outbox epoch's cursor: the highest seq stored and the highest
/// acknowledged.
#[derive(Debug, Clone, Copy, Default)]
struct Cursor {
    stored: u64,
    acked: u64,
}

/// The in-memory plane's state, shared by its link and its target.
#[derive(Debug)]
struct Plane {
    now: SystemTime,
    connected: bool,
    sessions: u32,
    outbox_epoch: Option<String>,
    cursors: HashMap<String, Cursor>,
    acks_withheld: bool,
    events: Vec<StoredEvent>,
    attempts: HashMap<String, AttemptRecord>,
    queued: Vec<wire::Assignment>,
    directives: Vec<wire::Directive>,
    issued: u32,
    push_grants: HashMap<String, Duration>,
}

impl Plane {
    fn new() -> Self {
        Plane {
            now: UNIX_EPOCH + Duration::from_secs(1_800_000_000),
            connected: false,
            sessions: 0,
            outbox_epoch: None,
            cursors: HashMap::new(),
            acks_withheld: false,
            events: Vec::new(),
            attempts: HashMap::new(),
            queued: Vec::new(),
            directives: Vec::new(),
            issued: 0,
            push_grants: HashMap::new(),
        }
    }

    fn lease_end(&self) -> SystemTime {
        self.now + Duration::from_secs(LEASE_SECONDS.into())
    }

    /// Whether the plane holds `attempt_id`'s lease at `epoch` now.
    fn holds(&self, attempt_id: &str, epoch: u64) -> bool {
        self.attempts.get(attempt_id).is_some_and(|record| {
            held(record) && record.lease_epoch == epoch && record.expires_at > self.now
        })
    }

    fn cursor(&mut self) -> &mut Cursor {
        let epoch = self.outbox_epoch.clone().unwrap_or_default();
        self.cursors.entry(epoch).or_default()
    }

    fn connected(&self) -> Result<(), LinkError> {
        if self.connected {
            Ok(())
        } else {
            Err(LinkError::NotConnected)
        }
    }

    fn hello(&mut self, hello: &wire::Hello) -> Result<wire::HelloAccepted, LinkError> {
        if hello.protocol_minor < MIN_PROTOCOL_MINOR {
            return Err(LinkError::Rejected(wire::HelloRejected {
                status: wire::HelloRejectionStatus::UpgradeRequired.into(),
                detail: "upgrade the runner".to_owned(),
                min_protocol_minor: MIN_PROTOCOL_MINOR,
                plane_version: "conformance".to_owned(),
            }));
        }
        if self
            .outbox_epoch
            .as_ref()
            .is_some_and(|epoch| *epoch != hello.outbox_epoch)
        {
            for record in self.attempts.values_mut() {
                if record.runner_id == RUNNER && held(record) {
                    record.state = AttemptState::Lost;
                }
            }
        }
        self.outbox_epoch = Some(hello.outbox_epoch.clone());
        let seed = match hello.first_unacked_seq {
            0 => hello.last_seq,
            first => first - 1,
        };
        let cursor = *self
            .cursors
            .entry(hello.outbox_epoch.clone())
            .or_insert(Cursor {
                stored: seed,
                acked: seed,
            });
        self.connected = true;
        self.acks_withheld = false;
        self.sessions += 1;
        let held_attempts = self
            .attempts
            .iter()
            .filter(|(_, record)| record.runner_id == RUNNER && held(record))
            .map(|(id, record)| wire::PlaneHeldAttempt {
                attempt_id: id.clone(),
                lease_epoch: record.lease_epoch,
                state: match record.state {
                    AttemptState::Started => wire::PlaneAttemptState::Started,
                    _ => wire::PlaneAttemptState::Assigned,
                }
                .into(),
            })
            .collect();
        Ok(wire::HelloAccepted {
            session_id: format!("session-{}", self.sessions),
            protocol_minor: MIN_PROTOCOL_MINOR,
            features: Vec::new(),
            acked_seq: cursor.acked,
            limits: Some(wire::SessionLimits::default()),
            timings: Some(wire::SessionTimings {
                heartbeat_seconds: HEARTBEAT_SECONDS,
                lease_seconds: LEASE_SECONDS,
                metrics_seconds: 30,
            }),
            held_attempts,
            pending_directives: self.directives.clone(),
            repositories: vec![wire::ProjectRepository {
                repo_key: "app".to_owned(),
                remote: "https://example.com/app.git".to_owned(),
                work_branch: "main".to_owned(),
            }],
            memory_store: Some(wire::MemoryStoreLocation {
                remote: "https://example.com/memory.git".to_owned(),
                branch: "memory".to_owned(),
            }),
            definitions: Some(wire::ProjectLocation {
                remote: "https://example.com/app.git".to_owned(),
                git_ref: "main".to_owned(),
                path: ".mintswarm".to_owned(),
            }),
            settings: Some(wire::ProjectLocation {
                remote: "https://example.com/app.git".to_owned(),
                git_ref: "mintswarm-settings".to_owned(),
                path: String::new(),
            }),
        })
    }

    /// Renews each listed lease the plane still holds at its epoch, and
    /// returns the directives no receipt has cleared.
    fn heartbeat(&mut self, held: &[wire::HeldAttempt]) -> Vec<wire::Directive> {
        let end = self.lease_end();
        for attempt in held {
            if self.holds(&attempt.attempt_id, attempt.lease_epoch)
                && let Some(record) = self.attempts.get_mut(&attempt.attempt_id)
            {
                record.expires_at = end;
            }
        }
        self.directives.clone()
    }

    /// Stores a contiguous event once, fenced when the plane no longer holds
    /// its lease, and acknowledges cumulatively unless acks are withheld.
    fn ingest(&mut self, event: wire::RunnerEvent) -> Result<(), LinkError> {
        let stored = self.cursor().stored;
        if event.seq > stored + 1 {
            return Err(LinkError::Gap {
                expected: stored + 1,
                got: event.seq,
            });
        }
        if event.seq == stored + 1 {
            let fenced =
                !event.attempt_id.is_empty() && !self.holds(&event.attempt_id, event.lease_epoch);
            if !fenced {
                self.apply(&event);
            }
            if let Some(wire::runner_event::Body::Receipt(receipt)) = &event.body {
                self.directives
                    .retain(|directive| directive.directive_id != receipt.directive_id);
            }
            self.events.push(StoredEvent {
                outbox_epoch: self.outbox_epoch.clone().unwrap_or_default(),
                seq: event.seq,
                fenced,
                event,
            });
            self.cursor().stored += 1;
        }
        if !self.acks_withheld {
            let cursor = self.cursor();
            cursor.acked = cursor.stored;
        }
        Ok(())
    }

    /// Applies an unfenced event to its attempt's state.
    fn apply(&mut self, event: &wire::RunnerEvent) {
        use wire::runner_event::Body;
        let Some(record) = self.attempts.get_mut(&event.attempt_id) else {
            return;
        };
        match &event.body {
            Some(Body::Started(_)) => record.state = AttemptState::Started,
            Some(Body::Outcome(_) | Body::StartFailed(_)) => record.state = AttemptState::Finished,
            _ => {}
        }
    }

    fn credential(
        &mut self,
        request: &wire::CredentialRequest,
    ) -> Result<wire::Credential, LinkError> {
        // The in-memory link serves fenced push grants only.
        let Some(fence) = &request.fence else {
            return Err(LinkError::Denied(wire::CredentialDenialReason::Policy));
        };
        let Some(expires_in) = self.push_grants.remove(&fence.attempt_id) else {
            return Err(LinkError::Denied(wire::CredentialDenialReason::Unavailable));
        };
        if !self.holds(&fence.attempt_id, fence.lease_epoch) {
            return Err(LinkError::Denied(wire::CredentialDenialReason::StaleFence));
        }
        Ok(wire::Credential {
            token: Some(Secret {
                value: "push-token".to_owned(),
            }),
            expires_at: Some(Timestamp::from(self.now + expires_in)),
            permissions: vec!["contents: write".to_owned()],
        })
    }
}

fn held(record: &AttemptRecord) -> bool {
    matches!(record.state, AttemptState::Assigned | AttemptState::Started)
}

type Shared = Arc<Mutex<Plane>>;

fn lock(plane: &Shared) -> MutexGuard<'_, Plane> {
    plane.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a call to the in-memory link fails with.
#[derive(Debug)]
enum LinkError {
    /// The plane rejected the `Hello`.
    Rejected(wire::HelloRejected),
    /// The plane denied the credential request.
    Denied(wire::CredentialDenialReason),
    /// The call came while no session was open.
    NotConnected,
    /// An event skipped a seq.
    Gap { expected: u64, got: u64 },
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LinkError::Rejected(rejected) => write!(f, "hello rejected: {:?}", rejected.status()),
            LinkError::Denied(reason) => write!(f, "credential denied: {reason:?}"),
            LinkError::NotConnected => f.write_str("no session is open"),
            LinkError::Gap { expected, got } => {
                write!(f, "seq {got} sent where {expected} was due")
            }
        }
    }
}

impl std::error::Error for LinkError {}

/// The in-memory plane link.
#[derive(Debug, Clone)]
struct InMemoryLink {
    plane: Shared,
    notify: Arc<Notify>,
}

impl PlaneLink for InMemoryLink {
    type Error = LinkError;

    async fn hello(&self, hello: wire::Hello) -> Result<wire::HelloAccepted, LinkError> {
        lock(&self.plane).hello(&hello)
    }

    async fn claim(&self, slots: u32) -> Result<Vec<wire::Assignment>, LinkError> {
        let mut plane = lock(&self.plane);
        plane.connected()?;
        let take = plane.queued.len().min(slots as usize);
        Ok(plane.queued.drain(..take).collect())
    }

    async fn heartbeat(&self, hb: wire::Heartbeat) -> Result<Vec<wire::Directive>, LinkError> {
        let mut plane = lock(&self.plane);
        plane.connected()?;
        Ok(plane.heartbeat(&hb.held))
    }

    async fn report(&self, ev: wire::RunnerEvent) -> Result<(), LinkError> {
        let mut plane = lock(&self.plane);
        plane.connected()?;
        plane.ingest(ev)
    }

    async fn put_record(&self, ev: wire::RunnerEvent, _bytes: Vec<u8>) -> Result<(), LinkError> {
        let mut plane = lock(&self.plane);
        plane.connected()?;
        plane.ingest(ev)
    }

    async fn credential(
        &self,
        req: wire::CredentialRequest,
    ) -> Result<wire::Credential, LinkError> {
        let mut plane = lock(&self.plane);
        plane.connected()?;
        plane.credential(&req)
    }

    async fn acked(&self) -> Result<Seq, LinkError> {
        Ok(Seq(lock(&self.plane).cursor().acked))
    }

    fn directive_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }
}

/// How a test link departs from the in-memory link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tamper {
    /// Blanks `HelloAccepted.session_id`.
    BlankSessionId,
    /// Blanks the `directive_id` of each directive `heartbeat` returns.
    BlankDirectiveIds,
    /// Reports `acked` as 0, always.
    AckedStuck,
    /// Answers `heartbeat` with no directives, without reaching the plane, so
    /// no lease is renewed.
    NoRenewal,
    /// Sets `HelloAccepted.timings.heartbeat_seconds` to 0.
    ZeroHeartbeat,
}

/// The in-memory link with one departure.
#[derive(Debug, Clone)]
struct Tampered {
    inner: InMemoryLink,
    tamper: Tamper,
}

impl PlaneLink for Tampered {
    type Error = LinkError;

    async fn hello(&self, hello: wire::Hello) -> Result<wire::HelloAccepted, LinkError> {
        let mut accepted = self.inner.hello(hello).await?;
        match self.tamper {
            Tamper::BlankSessionId => accepted.session_id.clear(),
            Tamper::ZeroHeartbeat => {
                if let Some(timings) = accepted.timings.as_mut() {
                    timings.heartbeat_seconds = 0;
                }
            }
            _ => {}
        }
        Ok(accepted)
    }

    async fn claim(&self, slots: u32) -> Result<Vec<wire::Assignment>, LinkError> {
        self.inner.claim(slots).await
    }

    async fn heartbeat(&self, hb: wire::Heartbeat) -> Result<Vec<wire::Directive>, LinkError> {
        match self.tamper {
            Tamper::NoRenewal => Ok(Vec::new()),
            Tamper::BlankDirectiveIds => {
                let mut directives = self.inner.heartbeat(hb).await?;
                for directive in &mut directives {
                    directive.directive_id.clear();
                }
                Ok(directives)
            }
            _ => self.inner.heartbeat(hb).await,
        }
    }

    async fn report(&self, ev: wire::RunnerEvent) -> Result<(), LinkError> {
        self.inner.report(ev).await
    }

    async fn put_record(&self, ev: wire::RunnerEvent, bytes: Vec<u8>) -> Result<(), LinkError> {
        self.inner.put_record(ev, bytes).await
    }

    async fn credential(
        &self,
        req: wire::CredentialRequest,
    ) -> Result<wire::Credential, LinkError> {
        self.inner.credential(req).await
    }

    async fn acked(&self) -> Result<Seq, LinkError> {
        match self.tamper {
            Tamper::AckedStuck => Ok(Seq(0)),
            _ => self.inner.acked().await,
        }
    }

    fn directive_notify(&self) -> Arc<Notify> {
        self.inner.directive_notify()
    }
}

/// The in-memory plane's conformance target, over the link `L`.
struct InMemoryTarget<L> {
    plane: Shared,
    notify: Arc<Notify>,
    link: L,
}

impl InMemoryTarget<InMemoryLink> {
    fn new() -> Self {
        let plane = Arc::new(Mutex::new(Plane::new()));
        let notify = Arc::new(Notify::new());
        let link = InMemoryLink {
            plane: Arc::clone(&plane),
            notify: Arc::clone(&notify),
        };
        InMemoryTarget {
            plane,
            notify,
            link,
        }
    }
}

impl InMemoryTarget<Tampered> {
    fn tampered(tamper: Tamper) -> Self {
        let InMemoryTarget {
            plane,
            notify,
            link,
        } = InMemoryTarget::new();
        InMemoryTarget {
            plane,
            notify,
            link: Tampered {
                inner: link,
                tamper,
            },
        }
    }
}

impl<L: PlaneLink<Error = LinkError>> ConformanceTarget for InMemoryTarget<L> {
    type Link = L;

    fn link(&self) -> &L {
        &self.link
    }

    fn hello_template(&self) -> wire::Hello {
        wire::Hello {
            runner_version: "0.1.0".to_owned(),
            protocol_minor: MIN_PROTOCOL_MINOR,
            step_kinds: vec![wire::StepKind::Push.into()],
            mode: wire::RunnerMode::Worker.into(),
            workers_total: 1,
            ..wire::Hello::default()
        }
    }

    fn outdated_protocol_minor(&self) -> u32 {
        MIN_PROTOCOL_MINOR - 1
    }

    fn hello_rejected(&self, error: &LinkError) -> Option<wire::HelloRejected> {
        match error {
            LinkError::Rejected(rejected) => Some(rejected.clone()),
            _ => None,
        }
    }

    async fn assign(&self, job_id: &str, attempt_id: &str, epoch: u64) {
        let mut plane = lock(&self.plane);
        let expires_at = plane.lease_end();
        let kept = plane
            .attempts
            .get(attempt_id)
            .is_some_and(|record| held(record) && record.lease_epoch == epoch);
        if !kept {
            plane.attempts.insert(
                attempt_id.to_owned(),
                AttemptRecord {
                    runner_id: RUNNER.to_owned(),
                    job_id: job_id.to_owned(),
                    lease_epoch: epoch,
                    expires_at,
                    state: AttemptState::Assigned,
                },
            );
        }
        let expires_at = plane
            .attempts
            .get(attempt_id)
            .map_or(expires_at, |record| record.expires_at);
        plane.queued.push(wire::Assignment {
            work: Some(wire::assignment::Work::Stage(wire::StageJob {
                job_id: job_id.to_owned(),
                attempt_id: attempt_id.to_owned(),
                issue: 468,
                components: vec!["api".to_owned()],
                stage: "implement".to_owned(),
                harness: "claude".to_owned(),
                model: "opus".to_owned(),
                effort: None,
                base: "ab".repeat(20),
                instructions: "implement the plan".to_owned(),
                artefact: wire::ArtefactKind::Handoff.into(),
                round: 1,
                inputs: Vec::new(),
                policy_sha256: "cd".repeat(32),
                item_rules: Vec::new(),
                tracker: None,
                sources: None,
            })),
            lease: Some(wire::Lease {
                epoch,
                expires_at: Some(Timestamp::from(expires_at)),
            }),
            checkpoint: None,
            attempt_number: 1,
            api_key: None,
        });
    }

    async fn revoke_lease(&self, attempt_id: &str) {
        if let Some(record) = lock(&self.plane).attempts.get_mut(attempt_id) {
            record.state = AttemptState::Revoked;
        }
    }

    async fn regrant_lease(&self, attempt_id: &str, epoch: u64) {
        let mut plane = lock(&self.plane);
        let expires_at = plane.lease_end();
        if let Some(record) = plane.attempts.get_mut(attempt_id) {
            record.runner_id = "another-runner".to_owned();
            record.lease_epoch = epoch;
            record.expires_at = expires_at;
            record.state = AttemptState::Assigned;
        }
    }

    async fn issue_cancel(&self, attempt_id: &str) {
        let mut plane = lock(&self.plane);
        let Some(lease_epoch) = plane
            .attempts
            .get(attempt_id)
            .map(|record| record.lease_epoch)
        else {
            return;
        };
        plane.issued += 1;
        let directive = wire::Directive {
            directive_id: format!("directive-{}", plane.issued),
            kind: Some(wire::directive::Kind::Cancel(wire::directive::Cancel {
                attempt_id: attempt_id.to_owned(),
                lease_epoch,
            })),
        };
        plane.directives.push(directive);
        self.notify.notify_one();
    }

    async fn grant_push_credential(&self, attempt_id: &str, expires_in: Duration) {
        lock(&self.plane)
            .push_grants
            .insert(attempt_id.to_owned(), expires_in);
    }

    async fn withhold_acks(&self) {
        lock(&self.plane).acks_withheld = true;
    }

    async fn advance(&self, by: Duration) {
        lock(&self.plane).now += by;
    }

    async fn restart_plane(&self) {
        let mut plane = lock(&self.plane);
        plane.connected = false;
        let grace = plane.now + RESTART_GRACE;
        for record in plane.attempts.values_mut() {
            if held(record) {
                record.expires_at = record.expires_at.max(grace);
            }
        }
    }

    async fn restart_runner(&self) {
        lock(&self.plane).connected = false;
    }

    async fn drop_connection(&self) {
        lock(&self.plane).connected = false;
    }

    // Every call takes effect before it returns.
    async fn settle(&self) {}

    fn now(&self) -> SystemTime {
        lock(&self.plane).now
    }

    fn events(&self) -> Vec<StoredEvent> {
        lock(&self.plane).events.clone()
    }

    fn attempt(&self, attempt_id: &str) -> Option<AttemptRecord> {
        lock(&self.plane).attempts.get(attempt_id).cloned()
    }
}

// The tests.

async fn run_tampered(tamper: Tamper) -> Report {
    conformance::run(|| async move { InMemoryTarget::tampered(tamper) }).await
}

/// The case of `scenario`, which the report must hold.
fn case<'r>(report: &'r Report, scenario: &str) -> &'r Result<(), Failure> {
    &report
        .case(scenario)
        .unwrap_or_else(|| panic!("the report holds {scenario}"))
        .result
}

/// The failing step of `scenario`'s case, as its index, step and reason.
fn failed_step<'r>(report: &'r Report, scenario: &str) -> (usize, &'r Step, &'r Reason) {
    match case(report, scenario) {
        Err(Failure::Step {
            index,
            step,
            reason,
        }) => (*index, step, reason),
        other => panic!("{scenario} fails at a step, not {other:?}\n{report}"),
    }
}

/// Asserts that `scenario` failed with a receive error from `call` on
/// `message`'s `field` under `rule`.
fn refused(report: &Report, scenario: &str, call: &str, message: &str, field: &str, rule: Rule) {
    let (_, _, reason) = failed_step(report, scenario);
    let Reason::Receive { call: found, error } = reason else {
        panic!("{scenario} fails a receive check, not {reason}\n{report}");
    };
    assert_eq!(
        (
            *found,
            error.message.as_str(),
            error.field.as_str(),
            &error.rule
        ),
        (call, message, field, &rule),
        "{scenario}: {error}"
    );
}

/// Asserts that every case other than those in `failing` passed.
fn others_pass(report: &Report, failing: &[&str]) {
    for name in LINK_LEVEL.iter().filter(|name| !failing.contains(name)) {
        assert!(case(report, name).is_ok(), "{name} passes\n{report}");
    }
}

#[tokio::test]
async fn every_link_level_case_passes_against_the_in_memory_link() {
    let report = conformance::run(|| async { InMemoryTarget::new() }).await;
    let names: Vec<&str> = report.cases.iter().map(|case| case.scenario).collect();
    assert_eq!(names, LINK_LEVEL);
    for name in LINK_LEVEL {
        assert!(case(&report, name).is_ok(), "{name} passes\n{report}");
    }
    assert!(report.passed(), "{report}");
    for name in LINK_LEVEL {
        assert!(
            report.to_string().contains(&format!("{name}: passed")),
            "{report}"
        );
    }
}

#[test]
fn the_link_level_cases_are_scenarios_without_transport_only_steps() {
    let names: Vec<&str> = SCENARIOS.iter().map(|scenario| scenario.name).collect();
    for name in LINK_LEVEL {
        assert!(names.contains(name), "{name} is in SCENARIOS");
    }
    // #152 §5 rule 5's cases come first.
    assert_eq!(
        &LINK_LEVEL[..5],
        &[
            "reconnect_and_replay",
            "lease_lost_mid_step",
            "duplicate_assignment",
            "cancel_during_commit",
            "push_credential_expired",
        ]
    );
    // In SCENARIOS order.
    let positions: Vec<usize> = LINK_LEVEL
        .iter()
        .filter_map(|name| names.iter().position(|found| found == name))
        .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));

    let a = Attempt::A;
    let transport_only = [
        Step::Fault(Fault::ConnectionGoesHalfOpen),
        Step::Fault(Fault::PlaneLosesUncommittedBlobs),
        Step::Fault(Fault::RunnerSkipsSeq),
        Step::Expect(Expectation::OldStreamSuperseded),
        Step::Expect(Expectation::PlaneRequestsResend { from: 1 }),
        Step::Expect(Expectation::PlaneAsksForBlobs { seq: 1 }),
        Step::Expect(Expectation::RunnerReuploadsBlobs { attempt: a }),
        Step::Expect(Expectation::RunnerReauthenticates),
        Step::Expect(Expectation::StreamStaysOpen),
    ];
    for step in &transport_only {
        assert!(is_transport_only(step), "{step:?} is transport-only");
    }
    let listed = |step: &Step| transport_only.iter().any(|t| variant(t) == variant(step));
    for scenario in SCENARIOS {
        for step in scenario.steps {
            assert_eq!(
                is_transport_only(step),
                listed(step),
                "{}: {step:?}",
                scenario.name
            );
            if LINK_LEVEL.contains(&scenario.name) {
                assert!(!is_transport_only(step), "{}: {step:?}", scenario.name);
            }
        }
    }
}

/// A step's variant, as its `Debug` text up to its fields: for example
/// `Expect(PlaneRequestsResend`.
fn variant(step: &Step) -> String {
    let debug = format!("{step:?}");
    debug
        .split([' ', '{'])
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn a_link_returning_a_blank_session_id_fails_every_case_that_connects() {
    let report = run_tampered(Tamper::BlankSessionId).await;
    for name in LINK_LEVEL
        .iter()
        .filter(|name| **name != "upgrade_required")
    {
        refused(
            &report,
            name,
            "hello",
            "mintswarm.runner.v1.HelloAccepted",
            "session_id",
            Rule::EmptyId,
        );
    }
    assert!(case(&report, "upgrade_required").is_ok(), "{report}");
}

#[tokio::test]
async fn a_link_returning_a_blank_directive_id_fails_the_cancel_cases() {
    let report = run_tampered(Tamper::BlankDirectiveIds).await;
    let failing = ["cancel_during_commit", "directive_latency"];
    for name in failing {
        refused(
            &report,
            name,
            "heartbeat",
            "mintswarm.runner.v1.Directive",
            "directive_id",
            Rule::EmptyId,
        );
    }
    others_pass(&report, &failing);
}

#[tokio::test]
async fn a_link_whose_acked_never_advances_fails_reconnect_and_replay() {
    let report = run_tampered(Tamper::AckedStuck).await;
    let (index, step, reason) = failed_step(&report, "reconnect_and_replay");
    assert_eq!(index, 2, "{report}");
    assert_eq!(*step, Step::Expect(Expectation::Acked { seq: 5 }));
    assert!(matches!(reason, Reason::Unmet(_)), "{reason}");
}

#[tokio::test]
async fn a_link_whose_heartbeat_renews_no_lease_fails_the_push_credential_refresh() {
    let report = run_tampered(Tamper::NoRenewal).await;
    let (index, step, reason) = failed_step(&report, "push_credential_expired");
    let steps = SCENARIOS
        .iter()
        .find(|scenario| scenario.name == "push_credential_expired")
        .map(|scenario| scenario.steps)
        .unwrap_or_default();
    let time_passes = steps
        .iter()
        .position(|step| *step == Step::Action(Action::TimePasses { seconds: 120 }))
        .unwrap_or(usize::MAX);
    assert!(index >= time_passes, "{report}");
    assert!(
        matches!(step, Step::Action(Action::PlaneGrantsPushCredential { .. })),
        "{step:?}"
    );
    assert!(
        matches!(
            reason,
            Reason::Link {
                call: "credential",
                ..
            }
        ),
        "{reason}"
    );
}

#[tokio::test]
async fn a_link_with_a_zero_heartbeat_interval_fails_at_the_first_connect() {
    let report = run_tampered(Tamper::ZeroHeartbeat).await;
    for name in LINK_LEVEL
        .iter()
        .filter(|name| **name != "upgrade_required")
    {
        let (index, step, reason) = failed_step(&report, name);
        assert_eq!(index, 0, "{name}\n{report}");
        assert_eq!(*step, Step::Action(Action::RunnerConnects));
        assert!(matches!(reason, Reason::Unmet(_)), "{name}: {reason}");
    }
    assert!(case(&report, "upgrade_required").is_ok(), "{report}");
}
