//! One task per `Connect` stream: a `select!` loop over the received
//! messages, the session's command channel and a sleep until its earliest
//! deadline, applying the session rules through the ledger.
//!
//! Responses go on an unbounded channel, so queuing one never awaits, and the
//! plane's mutex is never held across an `.await`.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tonic::codegen::tokio_stream::StreamExt as _;
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::{Status, Streaming};

use super::ledger::{EndReason, Ingested, SessionKey};
use super::{NEED_BLOBS, Plane};
use crate::check::{Receive, Rule};
use crate::runner::v1::{
    Assignment, ClaimRefusalReason, ClaimRefused, ClaimResult, ConnectRequest, ConnectResponse,
    CredentialResponse, Directive, GoAway, GoAwayReason, HeadRecorded, MemoryAssessmentRecorded,
    NoWork, Reauthenticated, Resend, RunnerMode, claim_result, connect_request, connect_response,
    hello_ack,
};

/// What the plane tells a session from outside its stream.
#[derive(Debug)]
pub(super) enum Command {
    /// Write a directive issued to the runner.
    Directive(Directive),
    /// Queue whatever falls due at the new plane time, then reply.
    Tick(oneshot::Sender<()>),
    /// A stored blob released a held event under `outbox_epoch`: send the due
    /// `Ack`, then `Resend{from}` when later events were discarded.
    Released {
        outbox_epoch: String,
        resend: Option<u64>,
    },
    /// The runner's acks are no longer withheld or delayed: send a pending
    /// `Ack` now.
    AcksReleased,
    /// Work was queued for the runner, or its step-kinds bypass changed:
    /// serve the open claims.
    WorkQueued,
    /// Send the answer to a held credential request.
    Credential(CredentialResponse),
    /// End the stream for the reason given.
    End(EndReason),
}

/// The response stream `Connect` returns.
pub(super) type Responses = UnboundedReceiverStream<Result<ConnectResponse, Status>>;

/// Spawns the session task for an authenticated stream and returns its
/// responses.
pub(super) fn spawn(
    plane: Arc<Plane>,
    runner_id: String,
    token_expiry: SystemTime,
    inbound: Streaming<ConnectRequest>,
) -> Responses {
    let (out, responses) = mpsc::unbounded_channel();
    let (commands, received) = mpsc::unbounded_channel();
    let key = plane.lock().spawn_session(commands.clone());
    let session = Session {
        plane,
        out,
        commands,
        runner_id,
        key,
        token_expiry,
        accepted: None,
        claims: Vec::new(),
        ack_due: None,
        ack_pending: false,
    };
    tokio::spawn(session.run(inbound, received));
    UnboundedReceiverStream::new(responses)
}

/// Whether the session's loop goes on.
#[derive(Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    Exit,
}

/// What an accepted `Hello` fixed for the session.
#[derive(Debug)]
struct Accepted {
    outbox_epoch: String,
    observer: bool,
    need_blobs: bool,
    /// The step kinds the `Hello` declared.
    step_kinds: Vec<i32>,
}

/// A claim waiting for work or for its `no_work`.
#[derive(Debug)]
struct OpenClaim {
    request_id: String,
    slots: u32,
    /// The plane time of its `no_work`.
    due: SystemTime,
}

/// One `Connect` stream's state.
struct Session {
    plane: Arc<Plane>,
    out: UnboundedSender<Result<ConnectResponse, Status>>,
    commands: UnboundedSender<Command>,
    runner_id: String,
    key: SessionKey,
    /// When the stream's access token expires, by the plane clock.
    token_expiry: SystemTime,
    accepted: Option<Accepted>,
    /// Open claims, oldest first.
    claims: Vec<OpenClaim>,
    /// When a delayed `Ack` is sent.
    ack_due: Option<SystemTime>,
    /// Whether an `Ack` waits for the runner's acks to be released.
    ack_pending: bool,
}

impl Session {
    async fn run(
        mut self,
        mut inbound: Streaming<ConnectRequest>,
        mut commands: UnboundedReceiver<Command>,
    ) {
        loop {
            let sleep = self.wall_sleep();
            let flow = tokio::select! {
                message = inbound.next() => match message {
                    Some(Ok(message)) => self.on_message(message),
                    // The runner closed the stream or the connection broke.
                    Some(Err(_)) | None => Flow::Exit,
                },
                command = commands.recv() => match command {
                    Some(command) => self.on_command(command),
                    None => Flow::Exit,
                },
                () = tokio::time::sleep(sleep.unwrap_or_default()), if sleep.is_some() => {
                    self.fire_due()
                }
            };
            if flow == Flow::Exit {
                break;
            }
        }
        self.plane.lock().leave_session(&self.runner_id, &self.key);
    }

    /// How long to sleep until the earliest deadline, on a wall clock; `None`
    /// on a frozen one, whose time moves only through ticks.
    fn wall_sleep(&self) -> Option<Duration> {
        if self.plane.frozen_clock {
            return None;
        }
        let deadline = self
            .claims
            .iter()
            .map(|claim| claim.due)
            .chain(self.ack_due)
            .chain(std::iter::once(self.token_expiry))
            .min()?;
        let now = self.plane.lock().clock.now();
        Some(deadline.duration_since(now).unwrap_or_default())
    }

    fn send(&self, body: connect_response::Body) {
        // A runner that stopped reading has closed its stream; the inbound
        // side ends the session.
        let _ = self.out.send(Ok(ConnectResponse { body: Some(body) }));
    }

    /// Sends `body` after checking it as the runner will, in debug builds.
    fn send_checked(&self, body: connect_response::Body) {
        let response = ConnectResponse { body: Some(body) };
        debug_assert!(
            response.clone().receive().is_ok(),
            "the fake plane built a response its receive check refuses: {response:?}"
        );
        let _ = self.out.send(Ok(response));
    }

    /// Sends a credential answer, checked unless a test has set a credential fault.
    fn send_credential(&self, response: CredentialResponse) {
        let body = connect_response::Body::CredentialResponse(response);
        if self.plane.lock().ledger.credentials.fault.is_some() {
            self.send(body);
        } else {
            self.send_checked(body);
        }
    }

    /// Answers the claim `request_id` with `assignments`.
    fn send_work(&self, request_id: String, assignments: Vec<Assignment>) {
        self.send_checked(connect_response::Body::ClaimResult(ClaimResult {
            request_id,
            assignments,
            result: None,
        }));
    }

    /// Answers each open claim, oldest first, that the runner's queue has
    /// work for.
    fn serve_claims(&mut self) -> Flow {
        let Some(accepted) = &self.accepted else {
            return Flow::Continue;
        };
        if accepted.observer {
            return Flow::Continue;
        }
        let step_kinds = accepted.step_kinds.clone();
        let mut open = Vec::new();
        for claim in std::mem::take(&mut self.claims) {
            let taken = {
                let mut state = self.plane.lock();
                self.plane.take_work(
                    &mut state,
                    &self.runner_id,
                    &self.key,
                    &step_kinds,
                    claim.slots,
                )
            };
            match taken {
                Err(reason) => return self.end(reason),
                Ok(work) if work.is_empty() => open.push(claim),
                Ok(work) => self.send_work(claim.request_id, work),
            }
        }
        self.claims = open;
        Flow::Continue
    }

    /// Ends the stream with `status`.
    fn fail(&self, status: Status) -> Flow {
        let _ = self.out.send(Err(status));
        Flow::Exit
    }

    /// Counts a refused message and ends the stream with `FAILED_PRECONDITION`.
    fn refuse(&self, detail: impl Into<String>) -> Flow {
        self.plane.lock().count_refused();
        self.fail(Status::failed_precondition(detail))
    }

    /// Ends the stream as the plane does for `reason`.
    fn end(&self, reason: EndReason) -> Flow {
        match reason {
            EndReason::Superseded => {
                self.send(go_away(GoAwayReason::Superseded));
                Flow::Exit
            }
            EndReason::Dropped => self.fail(Status::unavailable("the stream was dropped")),
            EndReason::Restarted => {
                self.send(go_away(GoAwayReason::Shutdown));
                self.fail(Status::unavailable("the plane is shutting down"))
            }
        }
    }

    fn on_command(&mut self, command: Command) -> Flow {
        match command {
            Command::Directive(directive) => {
                self.send(connect_response::Body::Directive(directive));
                Flow::Continue
            }
            Command::Tick(reply) => {
                let flow = self.fire_due();
                // The hook may have stopped waiting; nothing to do then.
                let _ = reply.send(());
                flow
            }
            Command::Released {
                outbox_epoch,
                resend,
            } => {
                if self
                    .accepted
                    .as_ref()
                    .is_some_and(|accepted| accepted.outbox_epoch == outbox_epoch)
                {
                    self.queue_ack();
                    if let Some(from) = resend {
                        self.send(connect_response::Body::Resend(Resend { from }));
                    }
                }
                Flow::Continue
            }
            Command::AcksReleased => {
                if self.ack_pending || self.ack_due.is_some() {
                    self.ack_pending = false;
                    self.ack_due = None;
                    self.queue_ack();
                }
                Flow::Continue
            }
            Command::WorkQueued => self.serve_claims(),
            Command::Credential(response) => {
                self.send_credential(response);
                Flow::Continue
            }
            Command::End(reason) => self.end(reason),
        }
    }

    /// Queues every claim result, `Ack` and `GoAway{token_expired}` due at
    /// the plane's current time.
    fn fire_due(&mut self) -> Flow {
        let now = self.plane.lock().clock.now();
        let (due, open): (Vec<_>, Vec<_>) = std::mem::take(&mut self.claims)
            .into_iter()
            .partition(|claim| claim.due <= now);
        self.claims = open;
        for claim in due {
            self.send(connect_response::Body::ClaimResult(ClaimResult {
                request_id: claim.request_id,
                assignments: Vec::new(),
                result: Some(claim_result::Result::NoWork(NoWork {})),
            }));
        }
        if self.ack_due.is_some_and(|at| at <= now) {
            self.ack_due = None;
            let (withheld, _) = self.plane.lock().ack_policy(&self.runner_id);
            if withheld {
                self.ack_pending = true;
            } else {
                self.send_ack();
            }
        }
        if self.token_expiry <= now {
            self.send(go_away(GoAwayReason::TokenExpired));
            return Flow::Exit;
        }
        Flow::Continue
    }

    /// Sends the `Ack` due after a batch now, after the runner's delay, or
    /// once its acks are released.
    fn queue_ack(&mut self) {
        let (withheld, delay, now) = {
            let mut state = self.plane.lock();
            let (withheld, delay) = state.ack_policy(&self.runner_id);
            (withheld, delay, state.clock.now())
        };
        if withheld {
            self.ack_pending = true;
        } else if !delay.is_zero() {
            self.ack_due.get_or_insert(now + delay);
        } else {
            self.send_ack();
        }
    }

    fn send_ack(&mut self) {
        let Some(accepted) = &self.accepted else {
            return;
        };
        let ack = self
            .plane
            .lock()
            .take_ack(&self.runner_id, &accepted.outbox_epoch);
        self.ack_pending = false;
        self.ack_due = None;
        self.send(connect_response::Body::Ack(ack));
    }

    fn on_message(&mut self, message: ConnectRequest) -> Flow {
        use connect_request::Body;

        let message = match message.receive() {
            Ok(message) => message,
            Err(error) if error.rule == Rule::NoBody && self.accepted.is_some() => {
                self.plane.lock().count_ignored();
                return Flow::Continue;
            }
            Err(error) => return self.refuse(error.to_string()),
        };
        // The receive check refuses an envelope without a body.
        let Some(body) = message.body else {
            return Flow::Continue;
        };
        if self.fire_due() == Flow::Exit {
            return Flow::Exit;
        }
        let Some(accepted) = &self.accepted else {
            return match body {
                Body::Hello(hello) => self.on_hello(&hello),
                _ => self.refuse("the first message on the stream is not Hello"),
            };
        };
        let observer = accepted.observer;
        let need_blobs = accepted.need_blobs;
        let outbox_epoch = accepted.outbox_epoch.clone();
        let step_kinds = accepted.step_kinds.clone();
        match body {
            Body::Hello(_) => self.refuse("a second Hello on the stream"),
            Body::Claim(claim) => {
                let outcome = {
                    let mut state = self.plane.lock();
                    self.plane
                        .claim(&state, &self.runner_id, &self.key)
                        .and_then(|due| {
                            if observer {
                                return Ok((due, Vec::new()));
                            }
                            let work = self.plane.take_work(
                                &mut state,
                                &self.runner_id,
                                &self.key,
                                &step_kinds,
                                claim.slots,
                            )?;
                            Ok((due, work))
                        })
                };
                self.claims
                    .retain(|open| open.request_id != claim.request_id);
                match outcome {
                    Err(reason) => self.end(reason),
                    Ok(_) if observer => {
                        self.send(connect_response::Body::ClaimResult(ClaimResult {
                            request_id: claim.request_id,
                            assignments: Vec::new(),
                            result: Some(claim_result::Result::Refused(ClaimRefused {
                                reason: ClaimRefusalReason::Observer.into(),
                            })),
                        }));
                        Flow::Continue
                    }
                    Ok((due, work)) if work.is_empty() => {
                        self.claims.push(OpenClaim {
                            request_id: claim.request_id,
                            slots: claim.slots,
                            due,
                        });
                        Flow::Continue
                    }
                    Ok((_, work)) => {
                        self.send_work(claim.request_id, work);
                        Flow::Continue
                    }
                }
            }
            Body::CancelClaim(cancel) => self.checked(|session| {
                session
                    .claims
                    .retain(|open| open.request_id != cancel.request_id);
            }),
            Body::Heartbeat(heartbeat) => {
                let ack = {
                    let mut state = self.plane.lock();
                    self.plane
                        .heartbeat(&mut state, &self.runner_id, &self.key, heartbeat)
                };
                match ack {
                    Ok(ack) => {
                        self.send(connect_response::Body::HeartbeatAck(ack));
                        Flow::Continue
                    }
                    Err(reason) => self.end(reason),
                }
            }
            Body::Events(batch) => {
                let ingested = {
                    let mut state = self.plane.lock();
                    self.plane.ingest(
                        &mut state,
                        &self.runner_id,
                        &self.key,
                        &outbox_epoch,
                        batch.events,
                        need_blobs,
                    )
                };
                match ingested {
                    Ok(ingested) => {
                        self.on_ingested(ingested);
                        Flow::Continue
                    }
                    Err(reason) => self.end(reason),
                }
            }
            Body::Reauthenticate(reauthenticate) => {
                let token = reauthenticate
                    .access_token
                    .as_ref()
                    .map_or("", |secret| secret.value.as_str());
                let expiry = {
                    let state = self.plane.lock();
                    self.plane
                        .reauthenticate(&state, &self.runner_id, &self.key, token)
                };
                match expiry {
                    Ok(Some(expires_at)) => {
                        self.token_expiry = expires_at;
                        self.send(connect_response::Body::Reauthenticated(Reauthenticated {
                            expires_at: Some(expires_at.into()),
                        }));
                        Flow::Continue
                    }
                    Ok(None) => self.fail(Status::unauthenticated(
                        "the refreshed access token is unknown, expired or another runner's",
                    )),
                    Err(reason) => self.end(reason),
                }
            }
            Body::Goodbye(_) => Flow::Exit,
            Body::CredentialRequest(request) => {
                let answer = {
                    let mut state = self.plane.lock();
                    self.plane
                        .credential(&mut state, &self.runner_id, &self.key, &request)
                };
                match answer {
                    Ok(Some(response)) => {
                        self.send_credential(response);
                        Flow::Continue
                    }
                    Ok(None) => Flow::Continue,
                    Err(reason) => self.end(reason),
                }
            }
            Body::HeadPushed(pushed) => self.checked(|stream| {
                stream.send(connect_response::Body::HeadRecorded(HeadRecorded {
                    request_id: pushed.request_id,
                    recorded: true,
                    detail: String::new(),
                }));
            }),
            Body::MemoryAssessed(assessed) => self.checked(|stream| {
                stream.send(connect_response::Body::MemoryAssessmentRecorded(
                    MemoryAssessmentRecorded {
                        record_id: assessed.request_id.clone(),
                        request_id: assessed.request_id,
                        recorded: true,
                        detail: String::new(),
                    },
                ));
            }),
            Body::Capabilities(update) => self.checked(|stream| {
                let mut state = stream.plane.lock();
                let runner = state.ledger.runner(&stream.runner_id);
                runner.capabilities_updates.push(update);
            }),
            Body::Telemetry(_) | Body::PermissionRequest(_) | Body::QuestionSetRequest(_) => {
                self.checked(|_| {})
            }
        }
    }

    /// Applies `apply` while the session is still registered, and ends it as
    /// its end reason says otherwise.
    fn checked(&mut self, apply: impl FnOnce(&mut Self)) -> Flow {
        let checked = self.plane.lock().check_session(&self.runner_id, &self.key);
        match checked {
            Ok(()) => {
                apply(self);
                Flow::Continue
            }
            Err(reason) => self.end(reason),
        }
    }

    fn on_hello(&mut self, hello: &crate::runner::v1::Hello) -> Flow {
        let ack = {
            let mut state = self.plane.lock();
            self.plane.hello(
                &mut state,
                &self.runner_id,
                &self.key,
                &self.commands,
                hello,
            )
        };
        match ack {
            Err(reason) => self.end(reason),
            Ok(ack) => {
                let accepted = match &ack.result {
                    Some(hello_ack::Result::Accepted(accepted)) => Some(Accepted {
                        outbox_epoch: hello.outbox_epoch.clone(),
                        observer: hello.mode == RunnerMode::Observer as i32,
                        need_blobs: accepted.features.iter().any(|f| f == NEED_BLOBS),
                        step_kinds: hello.step_kinds.clone(),
                    }),
                    _ => None,
                };
                self.send(connect_response::Body::HelloAck(ack));
                match accepted {
                    Some(accepted) => {
                        self.accepted = Some(accepted);
                        Flow::Continue
                    }
                    None => Flow::Exit,
                }
            }
        }
    }

    fn on_ingested(&mut self, ingested: Ingested) {
        if ingested.ack {
            self.queue_ack();
        }
        if let Some(need) = ingested.need_blobs {
            self.send(connect_response::Body::NeedBlobs(need));
        }
        if let Some(from) = ingested.resend {
            self.send(connect_response::Body::Resend(Resend { from }));
        }
    }
}

fn go_away(reason: GoAwayReason) -> connect_response::Body {
    connect_response::Body::GoAway(GoAway {
        reason: reason.into(),
        reconnect_after: None,
    })
}
