//! The fake plane's protocol rules for the `Connect` side, as synchronous
//! functions over the shared [`State`]: the lease table, the outbox cursors,
//! the event log, the directive store, the counters and the session registry.
//!
//! A session calls them with the plane's mutex held and nothing awaited in
//! between, then queues what they return. Every call after `Hello` takes the
//! session's [`SessionKey`] and refuses, with an [`EndReason`], a session that
//! is no longer the runner's registered one.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc::UnboundedSender;

use super::assign::Dispatch;
use super::credentials::Credentials;
use super::stream::Command;
use super::{Plane, RESTART_GRACE, Restart, State};
use crate::runner::v1::{
    Ack, CapabilitiesUpdate, Directive, Heartbeat, HeartbeatAck, Hello, HelloAccepted, HelloAck,
    HelloRejected, HelloRejectionStatus, LeaseState, NeedBlobs, PlaneAttemptState,
    PlaneHeldAttempt, RunnerEvent, SessionLimits, SessionTimings, directive, hello_ack,
    lease_state, runner_event,
};

/// The largest message either side sends on a stream: 4 MiB.
const MAX_MESSAGE_BYTES: u64 = 4 * 1024 * 1024;

/// How many outbox items may be unacknowledged on a stream at once.
const MAX_IN_FLIGHT_EVENTS: u32 = 1024;

/// How many bytes of outbox items may be unacknowledged at once: 4 MiB.
const MAX_IN_FLIGHT_BYTES: u64 = 4 * 1024 * 1024;

/// How far an attempt in the fake's lease table has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptState {
    /// Granted, with no `attempt_started` stored.
    Assigned,
    /// The runner reported `attempt_started`.
    Started,
    /// The plane took the lease back; the attempt's events are fenced.
    Revoked,
    /// A new outbox epoch made the plane treat the attempt as lost; its events
    /// are fenced.
    Lost,
    /// The runner reported the attempt's outcome.
    Finished,
}

/// One row of the fake's lease table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptRecord {
    /// The runner holding the attempt.
    pub runner_id: String,
    /// The attempt's job.
    pub job_id: String,
    /// The attempt's current lease epoch.
    pub lease_epoch: u64,
    /// When the lease runs out unless renewed, by the plane clock.
    pub expires_at: SystemTime,
    /// How far the attempt has got.
    pub state: AttemptState,
}

impl AttemptRecord {
    /// Whether the attempt's runner still holds it: `Assigned` or `Started`.
    pub(super) fn held(&self) -> bool {
        matches!(self.state, AttemptState::Assigned | AttemptState::Started)
    }
}

/// One event the fake stored, fenced or not.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    /// The outbox epoch it was sent under.
    pub outbox_epoch: String,
    /// Its outbox `seq`.
    pub seq: u64,
    /// Whether its fence was stale, so it changed no attempt state.
    pub fenced: bool,
    /// The event as received.
    pub event: RunnerEvent,
}

/// The fake's counts of received messages it did not apply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Messages that failed the receive checks or came out of order, each of
    /// which closed its stream.
    pub refused: u64,
    /// Envelopes with no body case this build knows, after `Hello`.
    pub ignored: u64,
    /// Events at or below the stored `seq`, dropped.
    pub duplicates: u64,
}

/// Why a session ends at the plane's initiative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EndReason {
    /// A newer stream for the same runner was accepted.
    Superseded,
    /// The `drop_stream` hook ended it.
    Dropped,
    /// The plane restarted or shut down.
    Restarted,
}

/// A session's identity: the plane generation it was spawned in and its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionKey {
    pub(super) generation: u64,
    pub(super) session_id: String,
}

/// The `Connect` side of the plane's state.
#[derive(Debug, Default)]
pub(super) struct Ledger {
    /// Bumped by every restart.
    pub(super) generation: u64,
    /// The number of sessions spawned, which numbers the next session id.
    session_count: u64,
    /// The number of directives issued, which numbers the next directive id.
    directive_count: u64,
    /// Every running session's command sender, by session id.
    pub(super) live: HashMap<String, UnboundedSender<Command>>,
    /// Each runner's accepted session.
    registry: HashMap<String, Registered>,
    /// Why each replaced, dropped or orphaned live session ends, by session id.
    end_reasons: HashMap<String, EndReason>,
    /// The lease table, by attempt id.
    pub(super) attempts: HashMap<String, AttemptRecord>,
    /// Each runner's outbox state and ack policy.
    runners: HashMap<String, RunnerLedger>,
    /// The event log, with each event's runner.
    pub(super) events: Vec<(String, StoredEvent)>,
    /// The directive store, in issue order.
    directives: Vec<DirectiveRecord>,
    /// The counters.
    pub(super) counters: Counters,
    /// The runners' queues and stored assignments.
    pub(super) dispatch: Dispatch,
    /// The held push requests and armed grants.
    pub(super) credentials: Credentials,
}

/// A runner's accepted session.
#[derive(Debug)]
struct Registered {
    key: SessionKey,
    commands: UnboundedSender<Command>,
}

/// A runner's outbox state and ack policy.
#[derive(Debug, Default)]
pub(super) struct RunnerLedger {
    /// The outbox epoch of the runner's last accepted `Hello` or seeded lease.
    pub(super) outbox_epoch: Option<String>,
    /// Whether `Ack`s are held back until the next accepted `Hello`.
    pub(super) acks_withheld: bool,
    /// How long after its batch each `Ack` is sent.
    pub(super) ack_delay: Duration,
    /// The cursors, by outbox epoch.
    cursors: HashMap<String, Cursor>,
    /// The last heartbeat and how many there were.
    pub(super) last_heartbeat: Option<(u64, Heartbeat)>,
    /// The last accepted `Hello`.
    pub(super) last_hello: Option<Hello>,
    /// Every `CapabilitiesUpdate` received on an accepted session, in order.
    pub(super) capabilities_updates: Vec<CapabilitiesUpdate>,
    /// How many of the runner's registered sessions an accepted `Hello` superseded.
    pub(super) superseded: u64,
}

/// One outbox epoch's cursors.
#[derive(Debug, Default)]
struct Cursor {
    /// The highest `seq` stored with every earlier one.
    stored: u64,
    /// The `seq` of the last `Ack` queued.
    acked: u64,
    /// The event at `stored + 1` that waits for blobs.
    held: Option<Hold>,
}

/// An event held until the blobs it names arrive.
#[derive(Debug)]
struct Hold {
    event: RunnerEvent,
    /// Whether later events of its batch were discarded.
    discarded: bool,
}

/// An issued directive.
#[derive(Debug)]
struct DirectiveRecord {
    runner_id: String,
    directive: Directive,
    receipted: bool,
}

/// What a batch of events comes to.
#[derive(Debug, Default)]
pub(super) struct Ingested {
    /// Whether an `Ack` is due after the batch.
    pub(super) ack: bool,
    /// The `seq` to ask the runner to resend from, after a gap.
    pub(super) resend: Option<u64>,
    /// The blobs to ask for, for a held event.
    pub(super) need_blobs: Option<NeedBlobs>,
}

/// A hold that a stored blob released, for the runner's live session.
#[derive(Debug)]
pub(super) struct Released {
    pub(super) outbox_epoch: String,
    /// The `seq` to ask the runner to resend from, when the held event's batch
    /// had later events discarded.
    pub(super) resend: Option<u64>,
}

impl Ledger {
    /// The runner's outbox state, created empty when the fake holds none.
    pub(super) fn runner(&mut self, runner_id: &str) -> &mut RunnerLedger {
        self.runners.entry(runner_id.to_owned()).or_default()
    }

    /// Sends `command` to the runner's accepted session, if it has one.
    pub(super) fn command(&self, runner_id: &str, command: Command) {
        if let Some(registered) = self.registry.get(runner_id) {
            // A session that ended has left nothing to tell.
            let _ = registered.commands.send(command);
        }
    }

    /// The runner's directives that no receipt has cleared, in issue order.
    pub(super) fn pending_directives(&self, runner_id: &str) -> Vec<Directive> {
        self.directives
            .iter()
            .filter(|record| record.runner_id == runner_id && !record.receipted)
            .map(|record| record.directive.clone())
            .collect()
    }

    /// The recorded end reason of a refused session, or the fallback:
    /// `Restarted` when its generation is gone, `Dropped` otherwise.
    fn refusal(&self, key: &SessionKey) -> EndReason {
        match self.end_reasons.get(&key.session_id) {
            Some(&reason) => reason,
            None if key.generation != self.generation => EndReason::Restarted,
            None => EndReason::Dropped,
        }
    }

    /// Whether `key` is still the runner's registered session.
    pub(super) fn check(&self, runner_id: &str, key: &SessionKey) -> Result<(), EndReason> {
        match self.registry.get(runner_id) {
            Some(registered) if registered.key == *key && key.generation == self.generation => {
                Ok(())
            }
            _ => Err(self.refusal(key)),
        }
    }

    /// Stores `event` with its fence verdict and, unless it is fenced, applies
    /// its effect; a receipt from the directive's own runner clears it either
    /// way.
    fn store(&mut self, runner_id: &str, outbox_epoch: &str, event: RunnerEvent) {
        use runner_event::Body;

        let fenced = !event.attempt_id.is_empty()
            && self.attempts.get(&event.attempt_id).is_none_or(|attempt| {
                attempt.runner_id != runner_id
                    || attempt.lease_epoch != event.lease_epoch
                    || matches!(attempt.state, AttemptState::Revoked | AttemptState::Lost)
            });
        match &event.body {
            Some(Body::Receipt(receipt)) => {
                if let Some(record) = self.directives.iter_mut().find(|record| {
                    record.runner_id == runner_id
                        && record.directive.directive_id == receipt.directive_id
                }) {
                    record.receipted = true;
                }
            }
            Some(Body::Started(_)) if !fenced => {
                if let Some(attempt) = self.attempts.get_mut(&event.attempt_id)
                    && attempt.state == AttemptState::Assigned
                {
                    attempt.state = AttemptState::Started;
                }
            }
            Some(Body::Outcome(_)) if !fenced => {
                if let Some(attempt) = self.attempts.get_mut(&event.attempt_id) {
                    attempt.state = AttemptState::Finished;
                }
            }
            _ => {}
        }
        self.events.push((
            runner_id.to_owned(),
            StoredEvent {
                outbox_epoch: outbox_epoch.to_owned(),
                seq: event.seq,
                fenced,
                event,
            },
        ));
    }
}

/// The sha256 of every blob `event` names.
fn named_blobs(event: &RunnerEvent) -> Vec<&str> {
    use runner_event::Body;

    match &event.body {
        Some(Body::Record(record)) => vec![record.sha256.as_str()],
        Some(Body::Artefact(artefact)) => vec![artefact.sha256.as_str()],
        Some(Body::Suspended(suspended)) => suspended
            .checkpoint
            .iter()
            .flat_map(|checkpoint| checkpoint.files.iter().map(|file| file.sha256.as_str()))
            .collect(),
        _ => Vec::new(),
    }
}

impl State {
    /// The sha256 of every blob `event` names that the fake lacks, each once.
    fn missing_blobs(&self, event: &RunnerEvent) -> Vec<String> {
        let mut missing: Vec<String> = Vec::new();
        for sha256 in named_blobs(event) {
            if !self.blobs.contains_key(sha256) && !missing.iter().any(|m| m == sha256) {
                missing.push(sha256.to_owned());
            }
        }
        missing
    }

    /// Mints a session: its key and a place in the live set.
    pub(super) fn spawn_session(&mut self, commands: UnboundedSender<Command>) -> SessionKey {
        let ledger = &mut self.ledger;
        ledger.session_count = ledger.session_count.saturating_add(1);
        let key = SessionKey {
            generation: ledger.generation,
            session_id: format!("session-{}", ledger.session_count),
        };
        ledger.live.insert(key.session_id.clone(), commands);
        key
    }

    /// Takes a session that ended out of the live set and, if it is still
    /// registered, out of the registry.
    pub(super) fn leave_session(&mut self, runner_id: &str, key: &SessionKey) {
        let ledger = &mut self.ledger;
        ledger.live.remove(&key.session_id);
        ledger.end_reasons.remove(&key.session_id);
        ledger.credentials.drop_session(key);
        if ledger
            .registry
            .get(runner_id)
            .is_some_and(|registered| registered.key == *key)
        {
            ledger.registry.remove(runner_id);
        }
    }

    /// Ends the runner's registered session for `reason`.
    pub(super) fn unregister(&mut self, runner_id: &str, reason: EndReason) {
        let ledger = &mut self.ledger;
        if let Some(registered) = ledger.registry.remove(runner_id) {
            ledger.credentials.drop_session(&registered.key);
            ledger
                .end_reasons
                .insert(registered.key.session_id.clone(), reason);
            // A session that ended has nothing to close.
            let _ = registered.commands.send(Command::End(reason));
        }
    }

    /// Stores a directive for the runner and pushes it to its accepted
    /// session, in one critical section.
    pub(super) fn issue_directive(&mut self, runner_id: &str, kind: directive::Kind) -> String {
        let ledger = &mut self.ledger;
        ledger.directive_count = ledger.directive_count.saturating_add(1);
        let directive = Directive {
            directive_id: format!("directive-{}", ledger.directive_count),
            kind: Some(kind),
        };
        let id = directive.directive_id.clone();
        ledger.command(runner_id, Command::Directive(directive.clone()));
        ledger.directives.push(DirectiveRecord {
            runner_id: runner_id.to_owned(),
            directive,
            receipted: false,
        });
        id
    }

    /// Restarts the plane: bumps the generation, orphans every registered
    /// session, ends every live one, and keeps or clears the state.
    pub(super) fn restart(&mut self, restart: Restart) {
        let now = self.clock.now();
        let ledger = &mut self.ledger;
        ledger.generation = ledger.generation.saturating_add(1);
        for (_, registered) in ledger.registry.drain() {
            ledger.credentials.drop_session(&registered.key);
            ledger
                .end_reasons
                .insert(registered.key.session_id, EndReason::Restarted);
        }
        for session in ledger.live.values() {
            // A session that ended has nothing to close.
            let _ = session.send(Command::End(EndReason::Restarted));
        }
        match restart {
            Restart::WithState => {
                let grace = now + RESTART_GRACE;
                for attempt in ledger.attempts.values_mut().filter(|a| a.held()) {
                    attempt.expires_at = attempt.expires_at.max(grace);
                }
            }
            Restart::WithoutState => {
                ledger.attempts.clear();
                ledger.runners.clear();
                ledger.events.clear();
                ledger.directives.clear();
                ledger.dispatch.clear();
                ledger.credentials.clear();
                self.blobs.clear();
            }
        }
    }

    /// Drops the blobs no stored event and no hold names; returns how many.
    pub(super) fn lose_uncommitted_blobs(&mut self) -> usize {
        let held = self
            .ledger
            .runners
            .values()
            .flat_map(|runner| runner.cursors.values())
            .filter_map(|cursor| cursor.held.as_ref())
            .map(|hold| &hold.event);
        let stored = self.ledger.events.iter().map(|(_, stored)| &stored.event);
        let committed: HashSet<String> = held
            .chain(stored)
            .flat_map(named_blobs)
            .map(str::to_owned)
            .collect();
        let before = self.blobs.len();
        self.blobs.retain(|sha256, _| committed.contains(sha256));
        before.saturating_sub(self.blobs.len())
    }

    /// Stores every held event whose blobs are now all present, and returns
    /// what each runner's live session must be told.
    pub(super) fn release_holds(&mut self) -> Vec<(String, Released)> {
        let mut ready = Vec::new();
        for (runner_id, runner) in &self.ledger.runners {
            for (epoch, cursor) in &runner.cursors {
                if let Some(hold) = &cursor.held
                    && self.missing_blobs(&hold.event).is_empty()
                {
                    ready.push((runner_id.clone(), epoch.clone()));
                }
            }
        }
        let mut released = Vec::new();
        for (runner_id, epoch) in ready {
            let Some(hold) = self
                .ledger
                .runners
                .get_mut(&runner_id)
                .and_then(|runner| runner.cursors.get_mut(&epoch))
                .and_then(|cursor| {
                    let hold = cursor.held.take()?;
                    cursor.stored = hold.event.seq;
                    Some(hold)
                })
            else {
                continue;
            };
            let resend = hold.discarded.then(|| hold.event.seq.saturating_add(1));
            self.ledger.store(&runner_id, &epoch, hold.event);
            released.push((
                runner_id,
                Released {
                    outbox_epoch: epoch,
                    resend,
                },
            ));
        }
        released
    }

    /// The runner's ack policy: whether acks are withheld, and their delay.
    pub(super) fn ack_policy(&mut self, runner_id: &str) -> (bool, Duration) {
        let runner = self.ledger.runner(runner_id);
        (runner.acks_withheld, runner.ack_delay)
    }

    /// The `Ack` to send now: the epoch's `stored`, which becomes its `acked`.
    pub(super) fn take_ack(&mut self, runner_id: &str, outbox_epoch: &str) -> Ack {
        let cursor = self
            .ledger
            .runner(runner_id)
            .cursors
            .entry(outbox_epoch.to_owned())
            .or_default();
        cursor.acked = cursor.stored;
        Ack { seq: cursor.stored }
    }

    /// Whether `key` is still the runner's registered session; refuses it
    /// with its end reason otherwise.
    pub(super) fn check_session(&self, runner_id: &str, key: &SessionKey) -> Result<(), EndReason> {
        self.ledger.check(runner_id, key)
    }

    /// Counts a refused message.
    pub(super) fn count_refused(&mut self) {
        let counters = &mut self.ledger.counters;
        counters.refused = counters.refused.saturating_add(1);
    }

    /// Counts an ignored envelope.
    pub(super) fn count_ignored(&mut self) {
        let counters = &mut self.ledger.counters;
        counters.ignored = counters.ignored.saturating_add(1);
    }
}

impl Plane {
    /// Accepts or rejects a session's `Hello` (session rules 3 and 4); an
    /// accepted session is registered, superseding the runner's older one.
    pub(super) fn hello(
        &self,
        state: &mut State,
        runner_id: &str,
        key: &SessionKey,
        commands: &UnboundedSender<Command>,
        hello: &Hello,
    ) -> Result<HelloAck, EndReason> {
        if key.generation != state.ledger.generation {
            return Err(state.ledger.refusal(key));
        }
        if hello.protocol_minor < self.min_protocol_minor {
            return Ok(rejected(HelloRejected {
                status: HelloRejectionStatus::UpgradeRequired.into(),
                detail: format!(
                    "protocol minor {} is below the lowest accepted, {}",
                    hello.protocol_minor, self.min_protocol_minor
                ),
                min_protocol_minor: self.min_protocol_minor,
                plane_version: String::new(),
            }));
        }
        if let Some(unknown) = hello.repositories.iter().find(|held| {
            !self
                .repositories
                .iter()
                .any(|repository| repository.remote == held.remote)
        }) {
            return Ok(rejected(HelloRejected {
                status: HelloRejectionStatus::RepositoryMismatch.into(),
                detail: format!("{} is not among the project's repositories", unknown.remote),
                min_protocol_minor: 0,
                plane_version: String::new(),
            }));
        }

        let now = state.clock.now();
        let ledger = &mut state.ledger;
        let runner = ledger.runners.entry(runner_id.to_owned()).or_default();
        let new_epoch = runner
            .outbox_epoch
            .as_ref()
            .is_some_and(|epoch| *epoch != hello.outbox_epoch);
        runner.outbox_epoch = Some(hello.outbox_epoch.clone());
        runner.acks_withheld = false;
        runner.last_hello = Some(hello.clone());
        let seed = if hello.first_unacked_seq == 0 {
            hello.last_seq
        } else {
            hello.first_unacked_seq.saturating_sub(1)
        };
        let cursor = runner
            .cursors
            .entry(hello.outbox_epoch.clone())
            .or_insert_with(|| Cursor {
                stored: seed,
                acked: seed,
                held: None,
            });
        let acked_seq = cursor.acked;
        if new_epoch {
            for attempt in ledger
                .attempts
                .values_mut()
                .filter(|attempt| attempt.runner_id == runner_id && attempt.held())
            {
                attempt.state = AttemptState::Lost;
            }
        }

        let mut held_attempts: Vec<PlaneHeldAttempt> = ledger
            .attempts
            .iter()
            .filter(|(_, attempt)| {
                attempt.runner_id == runner_id && attempt.held() && now < attempt.expires_at
            })
            .map(|(attempt_id, attempt)| PlaneHeldAttempt {
                attempt_id: attempt_id.clone(),
                lease_epoch: attempt.lease_epoch,
                state: match attempt.state {
                    AttemptState::Started => PlaneAttemptState::Started,
                    _ => PlaneAttemptState::Assigned,
                }
                .into(),
            })
            .collect();
        held_attempts.sort_by(|a, b| a.attempt_id.cmp(&b.attempt_id));
        let features = hello
            .features
            .iter()
            .filter(|feature| self.features.contains(feature))
            .cloned()
            .collect();
        let accepted = HelloAccepted {
            session_id: key.session_id.clone(),
            protocol_minor: self.protocol_minor,
            features,
            acked_seq,
            limits: Some(SessionLimits {
                max_message_bytes: MAX_MESSAGE_BYTES,
                max_blob_bytes: self.max_blob_bytes,
                max_in_flight_events: MAX_IN_FLIGHT_EVENTS,
                max_in_flight_bytes: MAX_IN_FLIGHT_BYTES,
                claim_wait_seconds: self.claim_wait_seconds,
            }),
            timings: Some(SessionTimings {
                heartbeat_seconds: self.heartbeat_seconds,
                lease_seconds: self.lease_seconds,
                metrics_seconds: self.metrics_seconds,
            }),
            held_attempts,
            pending_directives: ledger.pending_directives(runner_id),
            repositories: self.repositories.clone(),
            memory_store: self.memory_store.clone(),
            definitions: self.definitions.clone(),
            settings: self.settings.clone(),
        };

        let registered = Registered {
            key: key.clone(),
            commands: commands.clone(),
        };
        if let Some(older) = ledger.registry.insert(runner_id.to_owned(), registered) {
            ledger.runner(runner_id).superseded += 1;
            ledger.credentials.drop_session(&older.key);
            ledger
                .end_reasons
                .insert(older.key.session_id.clone(), EndReason::Superseded);
            // A session that ended has nothing to close.
            let _ = older.commands.send(Command::End(EndReason::Superseded));
        }
        if !new_epoch {
            Self::requeue_unstarted(state, runner_id);
        }
        Ok(HelloAck {
            result: Some(hello_ack::Result::Accepted(accepted)),
        })
    }

    /// The plane time by which a claim is answered `no_work`.
    pub(super) fn claim(
        &self,
        state: &State,
        runner_id: &str,
        key: &SessionKey,
    ) -> Result<SystemTime, EndReason> {
        state.ledger.check(runner_id, key)?;
        Ok(state.clock.now() + Duration::from_secs(self.claim_wait_seconds.into()))
    }

    /// Keeps the heartbeat and renews each held attempt whose fence is current (session rule 7).
    pub(super) fn heartbeat(
        &self,
        state: &mut State,
        runner_id: &str,
        key: &SessionKey,
        heartbeat: Heartbeat,
    ) -> Result<HeartbeatAck, EndReason> {
        state.ledger.check(runner_id, key)?;
        let held = heartbeat.held.clone();
        let last = &mut state.ledger.runner(runner_id).last_heartbeat;
        let count = last.as_ref().map_or(0, |(count, _)| *count) + 1;
        *last = Some((count, heartbeat));
        let now = state.clock.now();
        let renewed_until = now + Duration::from_secs(self.lease_seconds.into());
        let leases = held
            .iter()
            .map(|held| {
                let lease = match state.ledger.attempts.get_mut(&held.attempt_id) {
                    Some(attempt)
                        if attempt.runner_id == runner_id
                            && attempt.lease_epoch == held.lease_epoch
                            && attempt.held()
                            && now < attempt.expires_at =>
                    {
                        attempt.expires_at = renewed_until;
                        lease_state::State::ExpiresAt(renewed_until.into())
                    }
                    _ => lease_state::State::Revoked(lease_state::Revoked {}),
                };
                LeaseState {
                    attempt_id: held.attempt_id.clone(),
                    lease_epoch: held.lease_epoch,
                    state: Some(lease),
                }
            })
            .collect();
        Ok(HeartbeatAck {
            leases,
            plane_time: Some(now.into()),
            resend_capabilities: false,
        })
    }

    /// Ingests a batch of events under the session's outbox epoch (session
    /// rules 8 and 9).
    pub(super) fn ingest(
        &self,
        state: &mut State,
        runner_id: &str,
        key: &SessionKey,
        outbox_epoch: &str,
        events: Vec<RunnerEvent>,
        need_blobs: bool,
    ) -> Result<Ingested, EndReason> {
        state.ledger.check(runner_id, key)?;
        let mut cursor = state
            .ledger
            .runner(runner_id)
            .cursors
            .remove(outbox_epoch)
            .unwrap_or_default();
        let mut ingested = Ingested::default();
        let mut duplicate = false;
        let count = events.len();
        for (index, event) in events.into_iter().enumerate() {
            let next = cursor.stored.saturating_add(1);
            if event.seq <= cursor.stored {
                duplicate = true;
                let counters = &mut state.ledger.counters;
                counters.duplicates = counters.duplicates.saturating_add(1);
                continue;
            }
            if event.seq > next {
                ingested.resend = Some(next);
                break;
            }
            let missing = state.missing_blobs(&event);
            if !missing.is_empty() {
                if need_blobs {
                    ingested.need_blobs = Some(NeedBlobs {
                        seq: event.seq,
                        sha256: missing,
                    });
                }
                let discarded = index.saturating_add(1) < count
                    || cursor.held.as_ref().is_some_and(|hold| hold.discarded);
                cursor.held = Some(Hold { event, discarded });
                break;
            }
            cursor.held = None;
            cursor.stored = event.seq;
            state.ledger.store(runner_id, outbox_epoch, event);
        }
        ingested.ack = cursor.stored > cursor.acked || duplicate;
        state
            .ledger
            .runner(runner_id)
            .cursors
            .insert(outbox_epoch.to_owned(), cursor);
        Ok(ingested)
    }

    /// The expiry of `token` when it is a valid access token of the runner.
    pub(super) fn reauthenticate(
        &self,
        state: &State,
        runner_id: &str,
        key: &SessionKey,
        token: &str,
    ) -> Result<Option<SystemTime>, EndReason> {
        state.ledger.check(runner_id, key)?;
        let now = state.clock.now();
        Ok(state
            .access_tokens
            .get(token)
            .filter(|access| access.runner_id == runner_id && now < access.expires_at)
            .map(|access| access.expires_at))
    }
}

fn rejected(rejected: HelloRejected) -> HelloAck {
    HelloAck {
        result: Some(hello_ack::Result::Rejected(rejected)),
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    use super::super::FakePlane;
    use super::*;
    use crate::runner::v1::{ProjectRepository, RunnerMode};

    const RUNNER: &str = "runner-1";

    fn plane() -> Plane {
        let repository = ProjectRepository {
            repo_key: "app".to_owned(),
            remote: "git@github.com:o/app.git".to_owned(),
            work_branch: "main".to_owned(),
        };
        FakePlane::new("acme", [repository])
            .frozen_clock()
            .into_plane("audience".to_owned())
    }

    /// A session in the live set, with its sender and the receiving end of
    /// its command channel.
    struct Session {
        key: SessionKey,
        commands: UnboundedSender<Command>,
        received: UnboundedReceiver<Command>,
    }

    fn spawn(state: &mut State) -> Session {
        let (commands, received) = mpsc::unbounded_channel();
        let key = state.spawn_session(commands.clone());
        Session {
            key,
            commands,
            received,
        }
    }

    fn hello() -> Hello {
        Hello {
            runner_version: "0.1.0".to_owned(),
            outbox_epoch: "epoch-a".to_owned(),
            mode: RunnerMode::Worker.into(),
            ..Hello::default()
        }
    }

    /// Spawns a session and has its `Hello` accepted.
    fn accepted(plane: &Plane, state: &mut State) -> Session {
        let session = spawn(state);
        let ack = plane
            .hello(state, RUNNER, &session.key, &session.commands, &hello())
            .unwrap();
        assert!(matches!(ack.result, Some(hello_ack::Result::Accepted(_))));
        session
    }

    /// What heartbeat, ingest, claim, reauthenticate and the bare session
    /// check each answer for `key`, with the answers' values dropped.
    fn calls(plane: &Plane, state: &mut State, key: &SessionKey) -> Vec<Result<(), EndReason>> {
        vec![
            plane
                .heartbeat(state, RUNNER, key, Heartbeat::default())
                .map(drop),
            plane
                .ingest(state, RUNNER, key, "epoch-a", Vec::new(), false)
                .map(drop),
            plane.claim(state, RUNNER, key).map(drop),
            plane.reauthenticate(state, RUNNER, key, "none").map(drop),
            state.check_session(RUNNER, key),
        ]
    }

    fn all(result: Result<(), EndReason>) -> Vec<Result<(), EndReason>> {
        vec![result; 5]
    }

    #[test]
    fn a_superseded_session_is_refused_as_superseded() {
        let plane = plane();
        let mut state = plane.lock();
        let mut first = accepted(&plane, &mut state);
        let second = accepted(&plane, &mut state);

        assert_eq!(
            calls(&plane, &mut state, &first.key),
            all(Err(EndReason::Superseded))
        );
        assert_eq!(calls(&plane, &mut state, &second.key), all(Ok(())));
        assert!(matches!(
            first.received.try_recv(),
            Ok(Command::End(EndReason::Superseded))
        ));
    }

    #[test]
    fn a_dropped_session_is_refused_as_dropped() {
        let plane = plane();
        let mut state = plane.lock();
        let mut session = accepted(&plane, &mut state);

        state.unregister(RUNNER, EndReason::Dropped);

        assert_eq!(
            calls(&plane, &mut state, &session.key),
            all(Err(EndReason::Dropped))
        );
        assert!(matches!(
            session.received.try_recv(),
            Ok(Command::End(EndReason::Dropped))
        ));
    }

    #[test]
    fn a_session_orphaned_by_a_restart_is_refused_as_restarted() {
        let plane = plane();
        let mut state = plane.lock();
        let accepted = accepted(&plane, &mut state);
        let silent = spawn(&mut state);

        state.restart(Restart::WithState);

        assert_eq!(
            calls(&plane, &mut state, &accepted.key),
            all(Err(EndReason::Restarted))
        );
        let refused = plane.hello(&mut state, RUNNER, &silent.key, &silent.commands, &hello());
        assert_eq!(refused.map(drop), Err(EndReason::Restarted));
    }

    #[test]
    fn without_a_recorded_reason_the_fallback_follows_the_generation() {
        let plane = plane();
        let mut state = plane.lock();

        let never_registered = spawn(&mut state);
        assert_eq!(
            calls(&plane, &mut state, &never_registered.key),
            all(Err(EndReason::Dropped))
        );

        let superseded = accepted(&plane, &mut state);
        let _newer = accepted(&plane, &mut state);
        state.leave_session(RUNNER, &superseded.key);
        assert_eq!(
            calls(&plane, &mut state, &superseded.key),
            all(Err(EndReason::Dropped)),
            "the reason left with the session"
        );

        let orphaned = accepted(&plane, &mut state);
        state.restart(Restart::WithState);
        state.leave_session(RUNNER, &orphaned.key);
        assert_eq!(
            calls(&plane, &mut state, &orphaned.key),
            all(Err(EndReason::Restarted))
        );
    }
}
