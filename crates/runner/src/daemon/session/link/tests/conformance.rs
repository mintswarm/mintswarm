//! The conformance suite of `crates/proto` against the runner's link and a `RunningFakePlane`
//! that checks bearer tokens, from a joined runner.
//!
//! The suite plays the runner's outbox, numbering its events from 1 on epochs it names itself,
//! while the link numbers them in its own store, where `Link::heartbeat` also appends a
//! `DirectiveReceipt{DELIVERED}` for each directive it hands over. [`ConformanceLink`] sits
//! between the two: it appends each new suite event through the link and records the store seq
//! it lands on, leaves the suite's replays to the link, which replays from its store, records
//! each hand-over with the store seqs around it, binds each suite epoch to a store epoch, and
//! maps what the link and the plane answer back to the suite's seqs and epochs. Whatever breaks
//! those rules is a violation, kept for the run's test to assert on.
//!
//! [`Target::settle`] is the barrier the suite reads after: the plane has stored every appended
//! seq, a heartbeat sent after them has come back on the stream, and, unless the plane withholds
//! acks, the store has taken the plane's `Ack`. It assumes that no event is held at the plane for
//! its blobs, which holds because no link-level case sends a `RecordPut`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use mintswarm_proto::fakes::conformance::{self, ConformanceTarget, LINK_LEVEL};
use mintswarm_proto::fakes::plane::{
    AttemptRecord, DEV_RUNNER_ID, FakePlane, Restart, RunningFakePlane, SeededLease, StoredEvent,
};
use tempfile::TempDir;

use super::harness::{
    self, BOUND, Channels, Log, TestClock, eventually, generation, heartbeat_acks, heartbeat_of,
    open_store, position, position_blocking, stored_link, token_source,
};
use super::*;
use crate::plane_auth::RunnerIdentity;

/// The violations of the adapter's rules, shared by every target of a run.
type Violations = Arc<Mutex<Vec<String>>>;

/// The holder a re-granted lease goes to.
const OTHER_RUNNER: &str = "conformance-other-runner";

/// Why a call of the adapter failed.
#[derive(Debug, thiserror::Error)]
enum TargetError {
    /// The link's own error.
    #[error(transparent)]
    Link(#[from] LinkError),
    /// The call broke one of the adapter's rules.
    #[error("the adapter refused the call: {0}")]
    Mapping(String),
    /// The link call ran past the bound.
    #[error("{0} ran past the bound")]
    TimedOut(&'static str),
}

/// Where a suite event goes.
#[derive(Debug, PartialEq, Eq)]
enum Routing {
    /// A new event: appended through the link.
    Append,
    /// The suite's replay of an event already appended: the link replays it itself.
    Resend,
}

/// One `Link::heartbeat` call that handed directives over: their ids, in order, and the store's
/// last seq before and after the call.
#[derive(Debug, Clone)]
struct HandOver {
    directives: Vec<String>,
    before: u64,
    after: u64,
}

/// One suite epoch's outbox: each suite event with the store seq it was appended at, and the
/// hand-overs.
#[derive(Debug, Default)]
struct OutboxMap {
    /// The suite events, by suite seq less one, each with its store seq.
    events: Vec<(wire::RunnerEvent, u64)>,
    handovers: Vec<HandOver>,
}

impl OutboxMap {
    /// Where `event`, numbered by the suite, goes (R1 to R3).
    fn route(&self, event: &wire::RunnerEvent) -> Result<Routing, String> {
        let len = self.events.len() as u64;
        let seq = event.seq;
        if seq == len + 1 {
            return Ok(Routing::Append);
        }
        if (1..=len).contains(&seq) {
            let (recorded, _) = &self.events[usize::try_from(seq - 1).unwrap_or(usize::MAX)];
            return if recorded == event {
                Ok(Routing::Resend)
            } else {
                Err(format!(
                    "the suite resent seq {seq} unlike the event it first sent"
                ))
            };
        }
        Err(format!("the suite sent seq {seq} after seq {len}: a gap"))
    }

    /// Records `event` appended between the store's last seqs `before` and `after` (R1).
    fn appended(
        &mut self,
        event: wire::RunnerEvent,
        before: u64,
        after: u64,
    ) -> Result<(), String> {
        if after != before + 1 {
            return Err(format!(
                "suite seq {} went to store seq {after}, not the store's next seq {}",
                event.seq,
                before + 1
            ));
        }
        self.events.push((event, after));
        Ok(())
    }

    /// The suite seq a store's acknowledged seq covers: the highest stored at or below it (R4).
    fn acked(&self, store_acked: u64) -> u64 {
        self.events
            .iter()
            .zip(1..)
            .take_while(|((_, at), _)| *at <= store_acked)
            .last()
            .map_or(0, |(_, seq)| seq)
    }

    /// Records a hand-over (R6).
    fn handed_over(&mut self, directives: Vec<String>, before: u64, after: u64) {
        if !directives.is_empty() {
            self.handovers.push(HandOver {
                directives,
                before,
                after,
            });
        }
    }

    /// The suite seq and event stored at `store_seq`.
    fn suite_event(&self, store_seq: u64) -> Option<(u64, &wire::RunnerEvent)> {
        self.events
            .iter()
            .zip(1..)
            .find(|((_, at), _)| *at == store_seq)
            .map(|((event, _), seq)| (seq, event))
    }
}

/// A suite epoch bound to a store epoch.
#[derive(Debug)]
struct Epoch {
    suite: String,
    store: String,
    outbox: OutboxMap,
}

/// What a `Hello`'s suite epoch asks of the adapter (R5).
#[derive(Debug, PartialEq, Eq)]
enum Bind {
    /// The first `Hello`: bind its epoch to the current store's.
    First,
    /// The current epoch again.
    Keep,
    /// A new epoch after a restart: open a fresh store and link, and bind it to theirs.
    Fresh,
}

/// The suite epochs, in the order they were bound; the last is current.
#[derive(Debug, Default)]
struct EpochMap {
    epochs: Vec<Epoch>,
}

impl EpochMap {
    /// What a `Hello` naming `suite` asks, `restarted` when the runner restarted since the last.
    fn bind(&self, suite: &str, restarted: bool) -> Result<Bind, String> {
        match self.epochs.last() {
            None => Ok(Bind::First),
            Some(current) if current.suite == suite => Ok(Bind::Keep),
            Some(_) if self.epochs.iter().any(|epoch| epoch.suite == suite) => {
                Err(format!("the suite went back to its earlier epoch {suite}"))
            }
            Some(_) if restarted => Ok(Bind::Fresh),
            Some(current) => Err(format!(
                "the suite named epoch {suite} after {} without a restart",
                current.suite
            )),
        }
    }

    /// Binds `suite` to `store`, as the current epoch.
    fn push(&mut self, suite: String, store: String) {
        self.epochs.push(Epoch {
            suite,
            store,
            outbox: OutboxMap::default(),
        });
    }

    fn current(&mut self) -> Option<&mut Epoch> {
        self.epochs.last_mut()
    }

    /// The plane's stored events mapped to the suite's epochs and seqs, in arrival order, and
    /// the violations among them (R7).
    fn events(&self, stored: Vec<StoredEvent>) -> (Vec<StoredEvent>, Vec<String>) {
        let mut left: Vec<Vec<Vec<String>>> = self
            .epochs
            .iter()
            .map(|epoch| {
                epoch
                    .outbox
                    .handovers
                    .iter()
                    .map(|handover| handover.directives.clone())
                    .collect()
            })
            .collect();
        let mut mapped = Vec::new();
        let mut violations = Vec::new();
        for event in stored {
            let Some(index) = self
                .epochs
                .iter()
                .position(|epoch| epoch.store == event.outbox_epoch)
            else {
                violations.push(format!(
                    "the plane stored seq {} under the unknown store epoch {}",
                    event.seq, event.outbox_epoch
                ));
                continue;
            };
            let epoch = &self.epochs[index];
            match epoch.outbox.suite_event(event.seq) {
                Some((seq, recorded)) => {
                    let found = wire::RunnerEvent { seq, ..event.event };
                    if found != *recorded {
                        violations.push(format!(
                            "the plane stored store seq {} unlike suite seq {seq}",
                            event.seq
                        ));
                    }
                    mapped.push(StoredEvent {
                        outbox_epoch: epoch.suite.clone(),
                        seq,
                        fenced: event.fenced,
                        event: found,
                    });
                }
                None => {
                    let handed = delivered(&event.event).is_some_and(|id| {
                        take_receipt(&epoch.outbox.handovers, &mut left[index], id, event.seq)
                    });
                    if !handed {
                        violations.push(format!(
                            "the plane stored store seq {} that the suite did not send: {:?}",
                            event.seq, event.event.body
                        ));
                    }
                }
            }
        }
        (mapped, violations)
    }
}

/// The directive id of a `DirectiveReceipt{DELIVERED}`.
fn delivered(event: &wire::RunnerEvent) -> Option<&str> {
    match &event.body {
        Some(wire::runner_event::Body::Receipt(receipt))
            if receipt.disposition() == wire::DirectiveDisposition::Delivered =>
        {
            Some(receipt.directive_id.as_str())
        }
        _ => None,
    }
}

/// Takes `id` from the directives `left` of a hand-over whose seq range holds `seq`; `false`
/// when none does.
fn take_receipt(handovers: &[HandOver], left: &mut [Vec<String>], id: &str, seq: u64) -> bool {
    for (handover, left) in handovers.iter().zip(left.iter_mut()) {
        if seq > handover.before
            && seq <= handover.after
            && let Some(place) = left.iter().position(|directive| directive == id)
        {
            left.remove(place);
            return true;
        }
    }
    false
}

/// What the adapter makes stores and links from.
struct Maker {
    root: PathBuf,
    stores: AtomicUsize,
    channels: Channels,
    identity: Option<Arc<RunnerIdentity>>,
    clock: TestClock,
    log: Log,
}

impl Maker {
    /// A store in a fresh directory.
    fn store(&self) -> Result<Arc<Mutex<Store>>, String> {
        let number = self.stores.fetch_add(1, Ordering::SeqCst);
        open_store(&self.root.join(format!("store-{number}")))
    }

    /// A link over `store`, with a token source of its own when the runner joined.
    fn link(&self, store: &Arc<Mutex<Store>>) -> Arc<Link> {
        let tokens = self
            .identity
            .as_ref()
            .map(|identity| token_source(identity, &self.channels, &self.clock));
        Arc::new(stored_link(store, tokens, &self.channels, &self.log))
    }
}

/// The adapter's state behind its mutex, never held across an `.await`.
struct Inner {
    link: Arc<Link>,
    store: Arc<Mutex<Store>>,
    /// Whether the runner restarted since the last `Hello`.
    restarted: bool,
    /// Whether the plane withholds acks, until the next accepted `Hello`.
    acks_withheld: bool,
    /// The heartbeats sent on each generation of the current link.
    beats: HashMap<u64, u64>,
    epochs: EpochMap,
}

/// The `PlaneLink` the suite drives: the runner's link behind the adapter's rules.
struct ConformanceLink {
    inner: Mutex<Inner>,
    maker: Maker,
    violations: Violations,
}

impl ConformanceLink {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current link and its store.
    fn current(&self) -> (Arc<Link>, Arc<Mutex<Store>>) {
        let inner = self.lock();
        (Arc::clone(&inner.link), Arc::clone(&inner.store))
    }

    fn violation(&self, violation: String) {
        self.violations
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(violation);
    }

    /// Records `violation` and gives the error that refuses the call.
    fn refuse(&self, violation: String) -> TargetError {
        self.violation(violation.clone());
        TargetError::Mapping(violation)
    }

    /// Replaces the current link with `link` over `store`, closing the old one.
    fn replace(&self, link: Arc<Link>, store: Arc<Mutex<Store>>) {
        let old = {
            let mut inner = self.lock();
            inner.beats.clear();
            inner.store = store;
            std::mem::replace(&mut inner.link, link)
        };
        old.close();
    }

    /// The runner restarts: a new link on the same store.
    fn restart(&self) {
        let store = Arc::clone(&self.lock().store);
        let link = self.maker.link(&store);
        self.replace(link, store);
        self.lock().restarted = true;
    }

    /// Counts one more heartbeat on generation `number`, and gives the count.
    fn count_beat(&self, number: u64) -> u64 {
        let mut inner = self.lock();
        let beats = inner.beats.entry(number).or_default();
        *beats += 1;
        *beats
    }

    /// The store's last seq.
    async fn last_seq(&self, store: &Arc<Mutex<Store>>) -> Result<u64, TargetError> {
        position_blocking(store)
            .await
            .map(|position| position.last_seq)
            .map_err(|error| self.refuse(error))
    }

    /// Appends `event` through the link, or leaves the suite's replay to it.
    async fn send(
        &self,
        event: wire::RunnerEvent,
        bytes: Option<Vec<u8>>,
    ) -> Result<(), TargetError> {
        let routing = match self.lock().epochs.current() {
            Some(epoch) => epoch.outbox.route(&event),
            None => Err(format!("the suite sent seq {} before any Hello", event.seq)),
        };
        if routing.map_err(|violation| self.refuse(violation))? == Routing::Resend {
            return Ok(());
        }
        let (link, store) = self.current();
        let before = self.last_seq(&store).await?;
        match bytes {
            Some(bytes) => call("put_record", link.put_record(event.clone(), bytes)).await?,
            None => call("report", link.report(event.clone())).await?,
        }
        let after = self.last_seq(&store).await?;
        let recorded = match self.lock().epochs.current() {
            Some(epoch) => epoch.outbox.appended(event, before, after),
            None => Err("the epoch went away during an append".to_owned()),
        };
        recorded.map_err(|violation| self.refuse(violation))
    }
}

impl Drop for ConformanceLink {
    fn drop(&mut self) {
        self.lock().link.close();
    }
}

/// Runs a link call within [`BOUND`].
async fn call<T>(
    what: &'static str,
    future: impl Future<Output = Result<T, LinkError>>,
) -> Result<T, TargetError> {
    match tokio::time::timeout(BOUND, future).await {
        Ok(result) => result.map_err(TargetError::Link),
        Err(_) => Err(TargetError::TimedOut(what)),
    }
}

impl PlaneLink for ConformanceLink {
    type Error = TargetError;

    async fn hello(&self, hello: wire::Hello) -> Result<wire::HelloAccepted, TargetError> {
        let suite = hello.outbox_epoch.clone();
        let bind = {
            let inner = self.lock();
            inner.epochs.bind(&suite, inner.restarted)
        };
        let bind = bind.map_err(|violation| self.refuse(violation))?;
        if bind == Bind::Fresh {
            let store = self.maker.store().map_err(|error| self.refuse(error))?;
            let link = self.maker.link(&store);
            self.replace(link, store);
        }
        let (link, store) = self.current();
        if bind != Bind::Keep {
            let epoch = position_blocking(&store)
                .await
                .map_err(|error| self.refuse(error))?
                .outbox_epoch;
            self.lock().epochs.push(suite, epoch);
        }
        self.lock().restarted = false;
        let mut accepted = call("hello", link.hello(hello)).await?;
        let mut inner = self.lock();
        inner.acks_withheld = false;
        if let Some(epoch) = inner.epochs.current() {
            accepted.acked_seq = epoch.outbox.acked(accepted.acked_seq);
        }
        Ok(accepted)
    }

    async fn claim(&self, slots: u32) -> Result<Vec<wire::Assignment>, TargetError> {
        let (link, _) = self.current();
        call("claim", link.claim(slots)).await
    }

    async fn heartbeat(&self, hb: wire::Heartbeat) -> Result<Vec<wire::Directive>, TargetError> {
        let (link, store) = self.current();
        let number = generation(&link).number;
        let before = self.last_seq(&store).await?;
        let hb = wire::Heartbeat {
            last_seq: before,
            ..hb
        };
        let result = call("heartbeat", link.heartbeat(hb)).await;
        if !matches!(result, Err(TargetError::Link(LinkError::Disconnected))) {
            self.count_beat(number);
        }
        let directives = result?;
        let after = self.last_seq(&store).await?;
        if let Some(epoch) = self.lock().epochs.current() {
            let ids = directives
                .iter()
                .map(|directive| directive.directive_id.clone())
                .collect();
            epoch.outbox.handed_over(ids, before, after);
        }
        Ok(directives)
    }

    async fn report(&self, ev: wire::RunnerEvent) -> Result<(), TargetError> {
        self.send(ev, None).await
    }

    async fn put_record(&self, ev: wire::RunnerEvent, bytes: Vec<u8>) -> Result<(), TargetError> {
        self.send(ev, Some(bytes)).await
    }

    async fn credential(
        &self,
        req: wire::CredentialRequest,
    ) -> Result<wire::Credential, TargetError> {
        let (link, _) = self.current();
        call("credential", link.credential(req)).await
    }

    async fn acked(&self) -> Result<Seq, TargetError> {
        let (link, _) = self.current();
        let store_acked = call("acked", link.acked()).await?.0;
        let acked = self
            .lock()
            .epochs
            .current()
            .map_or(0, |epoch| epoch.outbox.acked(store_acked));
        Ok(Seq(acked))
    }

    fn directive_notify(&self) -> Arc<Notify> {
        self.current().0.directive_notify()
    }
}

/// A fresh plane, a runner on it and the adapter over its link: one conformance case's target.
struct Target {
    plane: RunningFakePlane,
    runner: String,
    link: ConformanceLink,
    clock: TestClock,
    protocol_minor: u32,
    /// Holds the runner directory and the stores.
    _tmp: TempDir,
}

impl Target {
    /// A checking fake and a joined runner, whose blob calls and stream carry its tokens.
    async fn checking(violations: &Violations) -> Target {
        Target::start(harness::checking(), false, violations)
            .await
            .expect("the checking target starts")
    }

    /// A development fake that rejects a `Hello` below minor 1, and a link without tokens.
    async fn development(violations: &Violations) -> Target {
        Target::start(harness::development_outdated(), true, violations)
            .await
            .expect("the development target starts")
    }

    async fn start(
        plane: FakePlane,
        development: bool,
        violations: &Violations,
    ) -> Result<Target, String> {
        let plane = plane
            .start()
            .await
            .map_err(|error| format!("the fake does not start: {error}"))?;
        let (tmp, runner, identity, protocol_minor) = if development {
            let tmp = TempDir::new().map_err(|error| format!("no directory: {error}"))?;
            (tmp, DEV_RUNNER_ID.to_owned(), None, 1)
        } else {
            let joined = harness::joined(&plane).await?;
            (joined.tmp, joined.runner_id, Some(joined.identity), 0)
        };
        let clock = TestClock::new(plane.now());
        let maker = Maker {
            root: tmp.path().to_path_buf(),
            stores: AtomicUsize::new(0),
            channels: Channels::new(plane.url(), plane.url(), None)?,
            identity,
            clock: clock.clone(),
            log: Log::default(),
        };
        let store = maker.store()?;
        let link = maker.link(&store);
        Ok(Target {
            plane,
            runner,
            link: ConformanceLink {
                inner: Mutex::new(Inner {
                    link,
                    store,
                    restarted: false,
                    acks_withheld: false,
                    beats: HashMap::new(),
                    epochs: EpochMap::default(),
                }),
                maker,
                violations: Arc::clone(violations),
            },
            clock,
            protocol_minor,
            _tmp: tmp,
        })
    }

    /// Waits until the current link's generation is not open; a timeout is a violation of
    /// `hook`.
    async fn ended(&self, hook: &str) {
        let (link, _) = self.link.current();
        let ended = eventually(&format!("{hook}: the link's generation ends"), || {
            (!matches!(generation(&link).phase, Phase::Open(_) | Phase::Opening)).then_some(())
        })
        .await;
        if let Err(error) = ended {
            self.link.violation(error);
        }
    }

    /// The highest seq the plane has stored under the store epoch `epoch`.
    fn highest_stored(&self, epoch: &str) -> u64 {
        harness::stored(&self.plane, &self.runner, epoch)
            .iter()
            .map(|event| event.seq)
            .max()
            .unwrap_or(0)
    }
}

impl ConformanceTarget for Target {
    type Link = ConformanceLink;

    fn link(&self) -> &ConformanceLink {
        &self.link
    }

    fn hello_template(&self) -> wire::Hello {
        harness::hello_template(self.protocol_minor)
    }

    fn outdated_protocol_minor(&self) -> u32 {
        self.protocol_minor.saturating_sub(1)
    }

    fn hello_rejected(&self, error: &TargetError) -> Option<wire::HelloRejected> {
        match error {
            TargetError::Link(LinkError::Rejected(rejected)) => Some(rejected.clone()),
            _ => None,
        }
    }

    async fn assign(&self, job_id: &str, attempt_id: &str, epoch: u64) {
        self.plane.assign(&self.runner, job_id, attempt_id, epoch);
    }

    async fn revoke_lease(&self, attempt_id: &str) {
        self.plane.revoke_lease(attempt_id);
    }

    async fn regrant_lease(&self, attempt_id: &str, epoch: u64) {
        let job_id = self
            .plane
            .attempt(attempt_id)
            .map_or_else(String::new, |record| record.job_id);
        self.plane.seed_lease(SeededLease {
            runner_id: OTHER_RUNNER.to_owned(),
            job_id,
            attempt_id: attempt_id.to_owned(),
            lease_epoch: epoch,
            state: wire::PlaneAttemptState::Started,
            expires_at: None,
            outbox_epoch: None,
        });
    }

    async fn issue_cancel(&self, attempt_id: &str) {
        let Some(lease_epoch) = self
            .plane
            .attempt(attempt_id)
            .map(|record| record.lease_epoch)
        else {
            self.link.violation(format!(
                "issue_cancel: the plane does not know {attempt_id}"
            ));
            return;
        };
        let id = self.plane.issue_directive(
            &self.runner,
            wire::directive::Kind::Cancel(wire::directive::Cancel {
                attempt_id: attempt_id.to_owned(),
                lease_epoch,
            }),
        );
        let (link, _) = self.link.current();
        if !matches!(generation(&link).phase, Phase::Open(_)) {
            return;
        }
        let queued = eventually("issue_cancel: the link queues the directive", || {
            let state = link.shared.lock();
            (state.queued.contains(&id) || state.handed.contains(&id)).then_some(())
        })
        .await;
        if let Err(error) = queued {
            self.link.violation(error);
        }
    }

    async fn grant_push_credential(&self, attempt_id: &str, expires_in: Duration) {
        self.plane.grant_push_credential(attempt_id, expires_in);
    }

    async fn withhold_acks(&self) {
        self.plane.withhold_acks(&self.runner);
        self.link.lock().acks_withheld = true;
    }

    async fn advance(&self, by: Duration) {
        self.plane.advance(by).await;
        self.clock.advance(by);
    }

    async fn restart_plane(&self) {
        self.plane.restart(Restart::WithState);
        self.ended("restart_plane").await;
    }

    async fn restart_runner(&self) {
        self.link.restart();
    }

    async fn drop_connection(&self) {
        self.plane.drop_stream(&self.runner);
        self.ended("drop_connection").await;
    }

    async fn settle(&self) {
        let (link, store) = self.link.current();
        let current = generation(&link);
        if !matches!(current.phase, Phase::Open(_)) {
            return;
        }
        let number = current.number;
        let gone = || {
            let now = generation(&link);
            now.number != number || !matches!(now.phase, Phase::Open(_))
        };

        // The event lane: the plane has handled every appended event.
        let at = match position_blocking(&store).await {
            Ok(at) => at,
            Err(error) => {
                self.link.violation(format!("settle: {error}"));
                return;
            }
        };
        let last = at.last_seq;
        let stored = eventually("settle: the plane stores every appended seq", || {
            (gone() || self.highest_stored(&at.outbox_epoch) >= last).then_some(())
        })
        .await;
        if let Err(error) = stored {
            return self.link.violation(error);
        }
        if gone() {
            return;
        }

        // The control lane: a heartbeat sent after them has come back.
        let count = self.link.count_beat(number);
        link.send_timer_heartbeat(heartbeat_of(Vec::new(), last));
        let answered = eventually("settle: the barrier's HeartbeatAck", || {
            heartbeat_acks(&link, number)
                .is_none_or(|acks| acks >= count)
                .then_some(())
        })
        .await;
        if let Err(error) = answered {
            return self.link.violation(error);
        }

        // The store has taken the plane's Ack.
        if self.link.lock().acks_withheld {
            return;
        }
        let acked = eventually("settle: the store acknowledges every appended seq", || {
            let acked = position(&store)
                .map(|position| position.first_unacked_seq.saturating_sub(1))
                .unwrap_or(0);
            (gone() || acked >= last).then_some(())
        })
        .await;
        if let Err(error) = acked {
            self.link.violation(error);
        }
    }

    fn now(&self) -> SystemTime {
        self.plane.now()
    }

    fn events(&self) -> Vec<StoredEvent> {
        let stored = self.plane.events(&self.runner);
        let (mapped, violations) = self.link.lock().epochs.events(stored);
        for violation in violations {
            self.link.violation(violation);
        }
        mapped
    }

    fn attempt(&self, attempt_id: &str) -> Option<AttemptRecord> {
        self.plane.attempt(attempt_id)
    }
}

// The adapter's maps, without a plane.

/// A suite warning numbered `seq`.
fn suite_event(seq: u64, message: &str) -> wire::RunnerEvent {
    wire::RunnerEvent {
        seq,
        ..harness::warning(message, SystemTime::UNIX_EPOCH)
    }
}

/// `event` as the plane stores it under `epoch` at store seq `at`.
fn stored_at(epoch: &str, at: u64, event: &wire::RunnerEvent) -> StoredEvent {
    StoredEvent {
        outbox_epoch: epoch.to_owned(),
        seq: at,
        fenced: false,
        event: wire::RunnerEvent {
            seq: at,
            ..event.clone()
        },
    }
}

/// The receipt `Link::heartbeat` writes for directive `id`.
fn link_receipt(id: &str) -> wire::RunnerEvent {
    super::super::outbox::delivered(&cancel(id))
}

#[test]
fn an_append_on_another_store_seq_is_refused() {
    let mut map = OutboxMap::default();
    let first = suite_event(1, "one");
    assert_eq!(map.route(&first), Ok(Routing::Append));
    let refused = map.appended(first, 0, 2).unwrap_err();
    assert!(refused.contains("not the store's next seq 1"), "{refused}");
    assert!(map.events.is_empty());
    map.appended(suite_event(1, "one"), 0, 1).unwrap();
    assert_eq!(map.events.len(), 1);
}

#[test]
fn a_resend_unlike_the_original_is_a_violation() {
    let mut map = OutboxMap::default();
    map.appended(suite_event(1, "one"), 0, 1).unwrap();
    assert_eq!(map.route(&suite_event(1, "one")), Ok(Routing::Resend));
    let refused = map.route(&suite_event(1, "changed")).unwrap_err();
    assert!(
        refused.contains("unlike the event it first sent"),
        "{refused}"
    );
}

#[test]
fn a_gap_in_the_suite_seqs_is_a_violation() {
    let mut map = OutboxMap::default();
    assert!(map.route(&suite_event(2, "two")).is_err());
    assert!(map.route(&suite_event(0, "none")).is_err());
    map.appended(suite_event(1, "one"), 0, 1).unwrap();
    assert!(map.route(&suite_event(3, "three")).is_err());
    assert_eq!(map.route(&suite_event(2, "two")), Ok(Routing::Append));
}

#[test]
fn acked_maps_down_past_the_links_receipts() {
    let mut map = OutboxMap::default();
    map.appended(suite_event(1, "one"), 0, 1).unwrap();
    // the link's receipt takes store seq 2
    map.handed_over(vec!["d-1".to_owned()], 1, 2);
    map.appended(suite_event(2, "two"), 2, 3).unwrap();
    let acked: Vec<u64> = (0..=4).map(|at| map.acked(at)).collect();
    assert_eq!(acked, [0, 1, 1, 2, 2]);
}

/// An epoch map with suite seq 1 at store seq 1, a hand-over of `d-1` over store seqs 2 and 3,
/// and suite seq 2 at store seq 4.
fn handed_map() -> (EpochMap, [wire::RunnerEvent; 2]) {
    let mut epochs = EpochMap::default();
    epochs.push("suite-1".to_owned(), "store-1".to_owned());
    let events = [suite_event(1, "one"), suite_event(2, "two")];
    let outbox = &mut epochs.current().unwrap().outbox;
    outbox.appended(events[0].clone(), 0, 1).unwrap();
    outbox.handed_over(vec!["d-1".to_owned()], 1, 3);
    outbox.appended(events[1].clone(), 3, 4).unwrap();
    (epochs, events)
}

#[test]
fn events_leave_out_only_the_links_delivered_receipts() {
    let (epochs, [one, two]) = handed_map();
    let receipt = link_receipt("d-1");
    let seqs = |mapped: &[StoredEvent]| mapped.iter().map(|event| event.seq).collect::<Vec<_>>();

    let (mapped, violations) = epochs.events(vec![
        stored_at("store-1", 1, &one),
        stored_at("store-1", 2, &receipt),
        stored_at("store-1", 4, &two),
    ]);
    assert_eq!(violations, Vec::<String>::new());
    assert_eq!(seqs(&mapped), [1, 2]);
    assert!(mapped.iter().all(|event| event.outbox_epoch == "suite-1"));
    assert_eq!(mapped[1].event, two);

    // a duplicate of a suite event is kept twice
    let (mapped, violations) = epochs.events(vec![
        stored_at("store-1", 1, &one),
        stored_at("store-1", 1, &one),
    ]);
    assert!(violations.is_empty(), "{violations:?}");
    assert_eq!(seqs(&mapped), [1, 1]);

    let violated = |stored: Vec<StoredEvent>| {
        let (_, violations) = epochs.events(stored);
        assert_eq!(violations.len(), 1, "{violations:?}");
    };
    // a second receipt for the same hand-over
    violated(vec![
        stored_at("store-1", 2, &receipt),
        stored_at("store-1", 3, &receipt),
    ]);
    // a receipt for a directive no recorded heartbeat returned
    violated(vec![stored_at("store-1", 2, &link_receipt("d-9"))]);
    // a receipt outside its hand-over's range
    violated(vec![stored_at("store-1", 5, &receipt)]);
    // a foreign warning
    violated(vec![stored_at("store-1", 3, &suite_event(0, "foreign"))]);
    // a changed body
    violated(vec![stored_at("store-1", 1, &suite_event(1, "changed"))]);
    // an unknown epoch
    violated(vec![stored_at("store-x", 1, &one)]);
}

#[test]
fn a_new_suite_epoch_without_a_restart_is_a_violation() {
    let mut epochs = EpochMap::default();
    assert_eq!(epochs.bind("suite-1", false), Ok(Bind::First));
    epochs.push("suite-1".to_owned(), "store-1".to_owned());
    assert_eq!(epochs.bind("suite-1", false), Ok(Bind::Keep));
    assert_eq!(epochs.bind("suite-1", true), Ok(Bind::Keep));
    let refused = epochs.bind("suite-2", false).unwrap_err();
    assert!(refused.contains("without a restart"), "{refused}");
    assert_eq!(epochs.bind("suite-2", true), Ok(Bind::Fresh));
    epochs.push("suite-2".to_owned(), "store-2".to_owned());
    assert!(epochs.bind("suite-1", true).is_err());
}

// The target against the fake plane.

/// Accepts a `Hello` on the suite epoch `suite-1` through `target`'s adapter.
async fn connected(target: &Target) {
    let hello = wire::Hello {
        outbox_epoch: "suite-1".to_owned(),
        ..target.hello_template()
    };
    target
        .link()
        .hello(hello)
        .await
        .expect("the Hello is accepted");
}

fn violations_of(violations: &Violations) -> Vec<String> {
    violations
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settle_makes_one_read_enough() {
    let violations = Violations::default();
    let target = Target::checking(&violations).await;
    connected(&target).await;
    let mut last = 0;
    for _round in 0..10 {
        for _ in 0..50 {
            last += 1;
            let event = suite_event(last, "settle");
            target.link().report(event).await.unwrap();
        }
        target.settle().await;
        assert_eq!(target.link().acked().await.unwrap(), Seq(last));
        let mut seqs: Vec<u64> = target.events().iter().map(|event| event.seq).collect();
        assert_eq!(seqs.len() as u64, last);
        seqs.dedup();
        assert_eq!(seqs, (1..=last).collect::<Vec<_>>());
    }
    assert_eq!(violations_of(&violations), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_the_suite_did_not_send_is_a_violation() {
    let violations = Violations::default();
    let target = Target::checking(&violations).await;
    connected(&target).await;
    target.link().report(suite_event(1, "one")).await.unwrap();
    let (_, store) = target.link().current();
    store
        .lock()
        .unwrap()
        .append_link_event(&harness::warning("foreign", SystemTime::UNIX_EPOCH))
        .unwrap();
    target.link().report(suite_event(2, "two")).await.unwrap();
    target.settle().await;
    let seqs: Vec<u64> = target.events().iter().map(|event| event.seq).collect();
    assert_eq!(seqs, [1, 2]);
    let violations = violations_of(&violations);
    assert_eq!(violations.len(), 1, "{violations:?}");
    assert!(violations[0].contains("did not send"), "{violations:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_link_level_case_passes_against_the_link_and_the_fake_plane() {
    let violations = Violations::default();
    let made = AtomicUsize::new(0);
    let report = conformance::run(|| {
        let case = made.fetch_add(1, Ordering::SeqCst);
        let violations = Arc::clone(&violations);
        async move {
            if LINK_LEVEL.get(case) == Some(&"upgrade_required") {
                Target::development(&violations).await
            } else {
                Target::checking(&violations).await
            }
        }
    })
    .await;
    assert!(report.passed(), "{report}");
    assert_eq!(made.load(Ordering::SeqCst), LINK_LEVEL.len());
    assert_eq!(violations_of(&violations), Vec::<String>::new(), "{report}");
}
