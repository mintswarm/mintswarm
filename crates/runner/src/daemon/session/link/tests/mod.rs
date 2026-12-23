//! The link's reader dispatch, its generation channel and its push guard, without a plane: each
//! test installs a stream by hand and feeds the reader's dispatch the messages a plane would
//! send.

use std::time::Duration;

use mintswarm_proto::prost_types;
use mintswarm_proto::runner::v1::{directive, hello_ack};

use super::*;

mod blobs;
mod codec;
mod conformance;
mod harness;
mod outbox;
mod scenarios;

const MS: Duration = Duration::from_millis(1);

/// How long a test waits for something that must not happen.
const QUIET: Duration = Duration::from_millis(20);

/// A link to no plane, with the default 40 s push guard.
fn link() -> Link {
    Link::new(
        LinkSettings {
            plane_address: "http://127.0.0.1:9".to_owned(),
            call_timeout: Duration::from_secs(1),
            push_guard: Duration::from_secs(40),
            store: None,
            tokens: None,
            blobs: None,
        },
        None,
        SharedLog::new(std::io::sink()),
    )
}

/// What is sent on an installed stream: its control lane and its event lane.
struct Sent {
    control: mpsc::UnboundedReceiver<wire::ConnectRequest>,
    events: mpsc::Receiver<EventFrame>,
}

impl Sent {
    /// The next message sent on the control lane.
    fn try_recv(&mut self) -> Result<wire::ConnectRequest, mpsc::error::TryRecvError> {
        self.control.try_recv()
    }
}

/// Installs a stream as generation `number`, `Opening`, and returns what is sent on it.
fn opening(link: &Link, number: u64) -> Sent {
    let (outbound, control) = mpsc::unbounded_channel();
    let (events, event_lane) = mpsc::channel(1);
    assert!(link.shared.publish(number, Phase::Opening));
    link.shared.lock().stream = Some(Stream {
        number,
        outbound,
        events: Some(events),
        signals: None,
        open: false,
        presented: None,
        pending: Pending::default(),
        reader: None,
        heartbeat_acks: 0,
    });
    Sent {
        control,
        events: event_lane,
    }
}

/// Installs a stream as generation `number` and opens it with a `HelloAccepted`, as its reader
/// would, and returns what is sent on it.
fn open(link: &Link, number: u64) -> Sent {
    let sent = opening(link, number);
    assert_eq!(dispatch(link, number, hello_accepted(Vec::new())), None);
    assert!(matches!(current(link).phase, Phase::Open(_)));
    sent
}

fn hello_accepted(pending_directives: Vec<wire::Directive>) -> connect_response::Body {
    connect_response::Body::HelloAck(wire::HelloAck {
        result: Some(hello_ack::Result::Accepted(wire::HelloAccepted {
            session_id: "session-1".to_owned(),
            limits: Some(wire::SessionLimits::default()),
            timings: Some(wire::SessionTimings::default()),
            repositories: vec![wire::ProjectRepository {
                repo_key: "app".to_owned(),
                remote: "git@github.com:o/app.git".to_owned(),
                work_branch: "main".to_owned(),
            }],
            pending_directives,
            ..wire::HelloAccepted::default()
        })),
    })
}

fn rejected(status: wire::HelloRejectionStatus) -> connect_response::Body {
    connect_response::Body::HelloAck(wire::HelloAck {
        result: Some(hello_ack::Result::Rejected(wire::HelloRejected {
            status: status.into(),
            ..wire::HelloRejected::default()
        })),
    })
}

/// A `Cancel` directive with `directive_id`.
fn cancel(directive_id: &str) -> wire::Directive {
    wire::Directive {
        directive_id: directive_id.to_owned(),
        kind: Some(directive::Kind::Cancel(directive::Cancel {
            attempt_id: "attempt-1".to_owned(),
            lease_epoch: 1,
        })),
    }
}

/// Feeds generation `number`'s reader one message.
fn dispatch(link: &Link, number: u64, body: connect_response::Body) -> Option<StreamEnd> {
    link.shared.dispatch(
        number,
        wire::ConnectResponse { body: Some(body) },
        &mut None,
    )
}

fn current(link: &Link) -> Generation {
    link.shared.generation.borrow().clone()
}

/// Whether the notify handle holds a permit.
async fn notified(link: &Link) -> bool {
    tokio::time::timeout(QUIET, link.directive_notify().notified())
        .await
        .is_ok()
}

/// The `request_id` of the next message sent, which must be the one `id` picks.
fn sent_id(sent: &mut Sent, id: impl Fn(connect_request::Body) -> Option<String>) -> String {
    let request = sent.try_recv().expect("a message was sent");
    id(request.body.expect("a body")).expect("the expected message")
}

fn heartbeat() -> wire::Heartbeat {
    wire::Heartbeat {
        state: wire::RunnerState::Online.into(),
        ..wire::Heartbeat::default()
    }
}

#[tokio::test]
async fn a_message_failing_its_receive_check_reaches_no_caller() {
    let link = link();
    let mut sent = open(&link, 1);
    let confirmed = link.shared.lock().confirmed;

    // a directive without its id is not queued and leaves no notify permit
    assert_eq!(
        dispatch(&link, 1, connect_response::Body::Directive(cancel(""))),
        None
    );
    assert!(link.shared.lock().directives.is_empty());
    assert!(!notified(&link).await);

    // a claim result whose assignment fails its check answers the claim as malformed
    let claim = link.claim(2);
    let request_id = sent_id(&mut sent, |body| match body {
        connect_request::Body::Claim(claim) => Some(claim.request_id),
        _ => None,
    });
    let malformed = wire::ClaimResult {
        request_id,
        assignments: vec![wire::Assignment::default()],
        result: None,
    };
    assert_eq!(
        dispatch(&link, 1, connect_response::Body::ClaimResult(malformed)),
        None
    );
    let answer = claim.await;
    assert!(
        matches!(&answer, Err(LinkError::Malformed(error)) if error.field.contains("assignments")),
        "{answer:?}"
    );

    // a heartbeat ack without its plane time leaves the guard's clock alone
    assert_eq!(
        dispatch(
            &link,
            1,
            connect_response::Body::HeartbeatAck(wire::HeartbeatAck::default())
        ),
        None
    );
    assert_eq!(link.last_heartbeat_ack(), None);
    assert_eq!(link.shared.lock().confirmed, confirmed);

    // and the stream stays open
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), []);
}

#[tokio::test]
async fn a_repeated_directive_id_is_not_queued_again() {
    let link = link();
    let _sent = open(&link, 1);

    for _ in 0..2 {
        dispatch(&link, 1, connect_response::Body::Directive(cancel("d-1")));
    }
    assert!(notified(&link).await);
    assert!(!notified(&link).await, "one permit for one directive");
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), [cancel("d-1")]);

    // handed over once: neither a push nor a HelloAccepted's pending list brings it back
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-1")));
    let _sent = opening(&link, 2);
    dispatch(&link, 2, hello_accepted(vec![cancel("d-1"), cancel("d-2")]));
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), [cancel("d-2")]);
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), []);
}

#[tokio::test]
async fn a_hello_accepted_hands_its_pending_directives_to_the_open_emptied() {
    let link = link();
    let _sent = opening(&link, 1);
    let (ack, acked) = oneshot::channel();
    let mut ack = Some(ack);
    link.shared.dispatch(
        1,
        wire::ConnectResponse {
            body: Some(hello_accepted(vec![cancel("d-1")])),
        },
        &mut ack,
    );
    let accepted = acked.await.unwrap().unwrap();
    assert!(accepted.pending_directives.is_empty());
    let Phase::Open(published) = current(&link).phase else {
        panic!("the generation is open");
    };
    assert!(published.pending_directives.is_empty());
    assert!(notified(&link).await);
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), [cancel("d-1")]);
}

#[tokio::test(start_paused = true)]
async fn the_guard_refuses_a_fenced_push_and_passes_an_unfenced_one() {
    let push = |fence: Option<wire::CredentialFence>| wire::CredentialRequest {
        fence,
        binding: Some(credential_request::Binding::Push(
            wire::PushBinding::default(),
        )),
        ..wire::CredentialRequest::default()
    };
    let fence = wire::CredentialFence {
        job_id: "job-1".to_owned(),
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 1,
    };
    let link = link();
    let mut sent = open(&link, 1);
    let is_credential = |body| match body {
        connect_request::Body::CredentialRequest(request) => Some(request.request_id),
        _ => None,
    };

    tokio::time::advance(Duration::from_secs(39)).await;
    let _within = link.credential(push(Some(fence.clone())));
    sent_id(&mut sent, is_credential);

    tokio::time::advance(Duration::from_secs(2)).await;
    let refused = link.credential(push(Some(fence.clone()))).await;
    assert!(
        matches!(refused, Err(LinkError::LeaseUnconfirmed)),
        "{refused:?}"
    );
    assert!(sent.try_recv().is_err(), "a refused push is not sent");
    let _unfenced = link.credential(push(None));
    sent_id(&mut sent, is_credential);

    // a heartbeat ack restarts the guard's clock
    dispatch(
        &link,
        1,
        connect_response::Body::HeartbeatAck(wire::HeartbeatAck {
            plane_time: Some(prost_types::Timestamp::default()),
            ..wire::HeartbeatAck::default()
        }),
    );
    assert_eq!(link.last_heartbeat_ack(), Some(Instant::now()));
    let _fenced = link.credential(push(Some(fence)));
    sent_id(&mut sent, is_credential);
}

#[tokio::test]
async fn a_replaced_streams_end_publishes_nothing_while_a_lost_one_publishes_lost() {
    let link = link();
    let _sent = open(&link, 1);
    // an open reserves the next generation and takes the stream
    assert!(link.shared.publish(2, Phase::Opening));
    let replaced = link.shared.lock().stream.take();
    assert!(replaced.is_some());
    link.shared.end(1, StreamEnd::Lost);
    assert_eq!(
        current(&link),
        Generation {
            number: 2,
            phase: Phase::Opening
        }
    );

    let link = self::link();
    let _sent = open(&link, 1);
    link.shared.end(1, StreamEnd::Lost);
    assert_eq!(current(&link).phase, Phase::Ended(StreamEnd::Lost));
    assert!(matches!(
        link.heartbeat(heartbeat()).await,
        Err(LinkError::Disconnected)
    ));
}

#[test]
fn a_rejection_followed_by_the_end_leaves_the_rejection() {
    let link = link();
    let _sent = opening(&link, 1);
    let upgrade = wire::HelloRejectionStatus::UpgradeRequired;
    assert_eq!(
        dispatch(&link, 1, rejected(upgrade)),
        Some(StreamEnd::Rejected(upgrade))
    );
    link.shared.end(1, StreamEnd::Lost);
    assert_eq!(
        current(&link),
        Generation {
            number: 1,
            phase: Phase::Ended(StreamEnd::Rejected(upgrade))
        }
    );
    assert!(link.upgrade_required());
}

#[tokio::test]
async fn upgrade_required_outlasts_a_newer_generation_and_stops_every_open() {
    let link = link();
    let _sent = opening(&link, 1);
    let upgrade = wire::HelloRejectionStatus::UpgradeRequired;
    dispatch(&link, 1, rejected(upgrade));
    // a newer generation replaces the rejection on the channel, which keeps only the latest
    assert!(link.shared.publish(2, Phase::Opening));
    assert!(link.upgrade_required(), "the rejection is kept for good");

    let answer = link.hello(wire::Hello::default()).await;
    assert!(
        matches!(&answer, Err(LinkError::Rejected(rejected)) if rejected.status == upgrade as i32),
        "{answer:?}"
    );
    link.reopen(wire::Hello::default(), 2).await;
    assert_eq!(current(&link).number, 2, "no stream is opened after it");
}

#[test]
fn another_rejection_is_not_kept() {
    let link = link();
    let _sent = opening(&link, 1);
    let mismatch = wire::HelloRejectionStatus::RepositoryMismatch;
    assert_eq!(
        dispatch(&link, 1, rejected(mismatch)),
        Some(StreamEnd::Rejected(mismatch))
    );
    assert!(!link.upgrade_required());
}

#[test]
fn a_lost_generation_is_not_reopened_by_a_late_open() {
    let link = link();
    let accepted = Phase::Open(Arc::new(wire::HelloAccepted::default()));
    assert!(link.shared.publish(1, Phase::Opening));
    assert!(link.shared.publish(1, Phase::Ended(StreamEnd::Lost)));
    assert!(!link.shared.publish(1, accepted.clone()));
    assert!(!link.shared.publish(1, Phase::Opening));
    assert!(!link.shared.publish(1, Phase::Ended(StreamEnd::Failed)));
    assert_eq!(current(&link).phase, Phase::Ended(StreamEnd::Lost));

    assert!(link.shared.publish(2, Phase::Opening));
    assert!(!link.shared.publish(1, accepted.clone()));
    assert!(!link.shared.publish(1, Phase::Ended(StreamEnd::Replaced)));
    assert_eq!(
        current(&link),
        Generation {
            number: 2,
            phase: Phase::Opening
        }
    );
    assert!(link.shared.publish(2, accepted.clone()));
    assert!(!link.shared.publish(2, accepted));
}

#[test]
fn a_hello_whose_generation_ended_before_open_is_disconnected() {
    let accepted = wire::HelloAccepted {
        session_id: "session-1".to_owned(),
        ..wire::HelloAccepted::default()
    };
    let at = |number, phase| Generation { number, phase };
    let open = Phase::Open(Arc::new(accepted.clone()));

    let ended = opened(&at(1, Phase::Ended(StreamEnd::Lost)), 1, accepted.clone());
    assert!(matches!(ended, Err(LinkError::Disconnected)), "{ended:?}");
    let newer = opened(&at(2, Phase::Opening), 1, accepted.clone());
    assert!(matches!(newer, Err(LinkError::Disconnected)), "{newer:?}");
    let opened = opened(&at(1, open), 1, accepted.clone());
    assert_eq!(opened.unwrap(), accepted);
}

#[tokio::test]
async fn a_head_recorded_answers_its_report_through_the_reader() {
    let link = link();
    let mut sent = open(&link, 1);
    let report = |request_id: &str| wire::HeadPushed {
        request_id: request_id.to_owned(),
        ..wire::HeadPushed::default()
    };
    let kept = link.report_head(report("h-1"));
    let refused = link.report_head(report("h-2"));
    for _ in 0..2 {
        sent.try_recv().expect("the report was sent");
    }
    let recorded = |request_id: &str, recorded: bool, detail: &str| {
        connect_response::Body::HeadRecorded(wire::HeadRecorded {
            request_id: request_id.to_owned(),
            recorded,
            detail: detail.to_owned(),
        })
    };
    assert_eq!(dispatch(&link, 1, recorded("h-1", true, "")), None);
    assert_eq!(
        dispatch(&link, 1, recorded("h-2", false, "no such key")),
        None
    );
    assert!(matches!(kept.await, Ok(())));
    assert!(matches!(
        refused.await,
        Err(ReportError::NotRecorded(detail)) if detail == "no such key"
    ));
    let mut state = link.shared.lock();
    assert!(state.open_stream().unwrap().pending.reports.is_empty());
}

#[test]
fn a_go_away_ends_the_stream_with_its_reconnect_after() {
    let link = link();
    let _sent = open(&link, 1);
    let go_away = connect_response::Body::GoAway(wire::GoAway {
        reason: wire::GoAwayReason::Shutdown.into(),
        reconnect_after: Some(prost_types::Duration {
            seconds: 0,
            nanos: 5_000_000,
        }),
    });
    let end = dispatch(&link, 1, go_away);
    assert_eq!(end, Some(StreamEnd::GoAway(Some(5 * MS))));
    link.shared.end(1, StreamEnd::GoAway(Some(5 * MS)));
    assert_eq!(
        current(&link).phase,
        Phase::Ended(StreamEnd::GoAway(Some(5 * MS)))
    );
}

#[tokio::test]
async fn the_end_fails_every_waiting_request_as_disconnected() {
    let link = link();
    let _sent = open(&link, 1);
    let claim = link.claim(1);
    let credential = link.credential(wire::CredentialRequest::default());
    link.shared.end(1, StreamEnd::Lost);
    assert!(matches!(claim.await, Err(LinkError::Disconnected)));
    assert!(matches!(credential.await, Err(LinkError::Disconnected)));
}

#[tokio::test]
async fn a_closed_link_ends_its_generation_and_a_late_accept_does_not_open_it() {
    let link = link();
    let _sent = open(&link, 1);
    let claim = link.claim(1);
    link.close();
    assert_eq!(current(&link).phase, Phase::Ended(StreamEnd::Lost));
    assert!(matches!(claim.await, Err(LinkError::Disconnected)));

    // a reader that reads its HelloAccepted after the close neither opens nor answers the open
    let (ack, acked) = oneshot::channel();
    let mut ack = Some(ack);
    link.shared.dispatch(
        1,
        wire::ConnectResponse {
            body: Some(hello_accepted(Vec::new())),
        },
        &mut ack,
    );
    assert_eq!(current(&link).phase, Phase::Ended(StreamEnd::Lost));
    assert!(ack.is_some(), "the open is not answered");
    drop(ack);
    assert!(acked.await.is_err(), "the open sees its reply dropped");
    assert!(matches!(
        link.heartbeat(heartbeat()).await,
        Err(LinkError::Disconnected)
    ));
}

#[tokio::test]
async fn an_accept_for_a_stream_no_longer_current_does_not_open_it() {
    let link = link();
    let _sent = opening(&link, 1);
    // the open abandoned the stream, which takes it and ends the generation as failed
    link.shared.abandon(1, StreamEnd::Failed);
    let (ack, acked) = oneshot::channel();
    let mut ack = Some(ack);
    link.shared.dispatch(
        1,
        wire::ConnectResponse {
            body: Some(hello_accepted(Vec::new())),
        },
        &mut ack,
    );
    assert_eq!(current(&link).phase, Phase::Ended(StreamEnd::Failed));
    assert!(ack.is_some(), "the open is not answered");
    drop(ack);
    assert!(acked.await.is_err(), "the open sees its reply dropped");
}

#[test]
fn reauthenticated_keeps_the_generation_open() {
    let link = link();
    let _sent = open(&link, 1);
    let reauthenticated = connect_response::Body::Reauthenticated(wire::Reauthenticated {
        expires_at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
    });
    assert_eq!(dispatch(&link, 1, reauthenticated), None);
    let current = current(&link);
    assert_eq!(current.number, 1);
    assert!(matches!(current.phase, Phase::Open(_)), "{current:?}");
    assert!(link.shared.lock().open_stream().is_some());
}

/// How long a test waits for something that must happen.
const BOUND: Duration = Duration::from_secs(10);

fn secret(value: &str) -> Secret {
    Secret {
        value: value.to_owned(),
    }
}

/// Spawns generation `number`'s refresher at a 10 ms period, starting from the token `one`,
/// with a fetch that gives `one` at its first call and `two` at every later one.
fn refresher(link: &Link, number: u64) -> JoinHandle<()> {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fetch = move || {
        let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { Ok(secret(if call == 0 { "one" } else { "two" })) }
    };
    tokio::spawn(refresh::run(
        Arc::clone(&link.shared),
        number,
        Some(secret("one")),
        10 * MS,
        fetch,
    ))
}

/// The token of the next `Reauthenticate` sent, within [`BOUND`].
async fn reauthenticated_with(sent: &mut Sent) -> String {
    let request = tokio::time::timeout(BOUND, sent.control.recv())
        .await
        .expect("a message within the bound")
        .expect("the control lane is open");
    match request.body {
        Some(connect_request::Body::Reauthenticate(reauthenticate)) => {
            reauthenticate.access_token.expect("a token").value
        }
        other => panic!("a Reauthenticate, not {other:?}"),
    }
}

/// Waits, at most [`BOUND`], for `task` to finish.
async fn finishes(task: JoinHandle<()>) {
    tokio::time::timeout(BOUND, task)
        .await
        .expect("the refresher stops within the bound")
        .expect("the refresher does not panic");
}

#[tokio::test]
async fn the_refresher_ends_with_its_generation_and_sends_only_on_a_change() {
    let link = link();
    let mut sent = open(&link, 1);
    let task = refresher(&link, 1);
    assert_eq!(reauthenticated_with(&mut sent).await, "two");
    // the same token again is not presented again
    tokio::time::sleep(5 * QUIET).await;
    assert!(
        sent.try_recv().is_err(),
        "one Reauthenticate for one change"
    );
    link.shared.end(1, StreamEnd::Lost);
    finishes(task).await;

    let link = self::link();
    let mut sent = open(&link, 1);
    let task = refresher(&link, 1);
    assert_eq!(reauthenticated_with(&mut sent).await, "two");
    link.close();
    finishes(task).await;

    // a newer generation stops the older one's refresher before it sends anything
    let link = self::link();
    let mut first = open(&link, 1);
    let task = refresher(&link, 1);
    let _second = open(&link, 2);
    finishes(task).await;
    assert!(
        first.try_recv().is_err(),
        "nothing went to a replaced stream"
    );
}
