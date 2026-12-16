//! `subscribe` of `web/packages/api` against a served plane: `serve::host` over a
//! `MemoryWatchLog`, with `ApiListener::watch_only` on a loopback socket, and `node` running the
//! bundled probe `build/web/api/subscribe-probe.mjs`, which writes each message it gets as one
//! JSON line.
//!
//! A missing `node` or bundle fails the test; build the bundle with
//! `pnpm --dir web/packages/api build:probe`. Compiled only with the `web-api-interop` feature,
//! which the `rust-test-web-api-interop` gate turns on after it builds the bundle.
#![cfg(feature = "web-api-interop")]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::watch::{
    AppendOutcome, ITEM_CHANGED_KIND, MemoryWatchLog, ProjectSenders, Retention, Senders,
    WEBHOOK_KIND, WatchLog,
};
use mintswarm_proto::watch::v1::{ItemKind, PlaneItemChanged, Subject, WatchEvent, watch_event};
use mintswarm_server::serve::{ApiListener, ServeError, host};
use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// How long an appended event may take to reach the probe: the host's head poll is 1 second.
const EVENT_WAIT: Duration = Duration::from_secs(3);

/// How long the probe may take to start and catch up, and the host and the probe to stop.
const START_WAIT: Duration = Duration::from_secs(10);

/// `serve::host` over a [`MemoryWatchLog`], its API listener on a loopback socket.
struct Plane {
    api: SocketAddr,
    store: Arc<MemoryWatchLog>,
    receiver: Receiver,
    host: JoinHandle<Result<(), ServeError>>,
}

impl Plane {
    async fn start() -> Self {
        let secret = Secret::new(b"a test secret".to_vec()).expect("the secret is not empty");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let api = listener.local_addr().expect("bound");
        let store = Arc::new(MemoryWatchLog::new());
        let retention = Retention::new(Duration::from_secs(86_400), 100).expect("valid retention");
        let host = tokio::spawn(host(
            Arc::clone(&store),
            ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
            deliveries,
            ApiListener::watch_only(listener),
            retention,
            None,
            |_| {},
        ));
        Self {
            api,
            store,
            receiver,
            host,
        }
    }

    /// Appends `event` and gives its id.
    async fn append(&self, event: WatchEvent) -> String {
        match self
            .store
            .append(event, Vec::new(), None, SystemTime::now())
            .await
            .expect("the store appends")
        {
            AppendOutcome::Appended(id) => id.to_string(),
            AppendOutcome::Duplicate => panic!("an append without a delivery is never a duplicate"),
        }
    }

    /// Stops the host cleanly.
    async fn stop(self) {
        self.receiver.close_queue();
        timeout(START_WAIT, self.host)
            .await
            .expect("the host stops in time")
            .expect("the host task completes")
            .expect("the host stops cleanly");
    }
}

/// The `plane.item_changed` event of issue `number`.
fn item_changed(number: u64) -> WatchEvent {
    WatchEvent {
        kind: ITEM_CHANGED_KIND.to_owned(),
        subject: Some(Subject {
            repository: "octo/repo".to_owned(),
            item_kind: ItemKind::Issue.into(),
            number,
            ..Subject::default()
        }),
        body: Some(watch_event::Body::PlaneItemChanged(PlaneItemChanged {})),
        ..WatchEvent::default()
    }
}

/// The bundled probe, which the gate builds before it runs this test.
fn bundle() -> PathBuf {
    // gate-inputs: none
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root");
    let bundle = root.join("build/web/api/subscribe-probe.mjs");
    assert!(
        bundle.is_file(),
        "the probe bundle {} is missing: build it with `pnpm --dir web/packages/api build:probe`",
        bundle.display()
    );
    bundle
}

/// The probe running as a child process, killed when dropped.
struct Probe {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Probe {
    /// Runs the probe subscribed to `plane`'s `plane.item_changed` events, and reads up to the
    /// `CAUGHT_UP` mark.
    async fn caught_up(plane: &Plane) -> Self {
        let mut child = Command::new("node")
            .arg(bundle())
            .arg(format!("http://{}", plane.api))
            .arg(ITEM_CHANGED_KIND)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("node is needed to run the probe");
        let stdout = child.stdout.take().expect("a piped stdout");
        let mut probe = Self {
            child,
            lines: BufReader::new(stdout).lines(),
        };
        let first = probe.next(START_WAIT).await;
        assert_eq!(
            first.pointer("/response/mark/kind").and_then(Value::as_str),
            Some("MARK_KIND_CAUGHT_UP"),
            "a stream started now first says it is caught up: {first}"
        );
        probe
    }

    /// The next line, within `within`.
    async fn next(&mut self, within: Duration) -> Value {
        let line = timeout(within, self.lines.next_line())
            .await
            .unwrap_or_else(|_| panic!("a line within {within:?}"))
            .expect("the probe's stdout reads")
            .expect("the probe's stdout is open");
        serde_json::from_str(&line)
            .unwrap_or_else(|error| panic!("a JSON line, not {line:?}: {error}"))
    }

    /// The next event, past any mark, within [`EVENT_WAIT`].
    async fn event(&mut self) -> Value {
        let deadline = Instant::now() + EVENT_WAIT;
        loop {
            let line = self
                .next(deadline.saturating_duration_since(Instant::now()))
                .await;
            if line.pointer("/response/mark").is_none() {
                return line
                    .pointer("/response/event")
                    .unwrap_or_else(|| panic!("an event, not {line}"))
                    .clone();
            }
        }
    }
}

/// Checks that `event` is the `plane.item_changed` event `id` of issue `number`.
fn assert_item_changed(event: &Value, id: &str, number: &str) {
    assert_eq!(event["id"], id, "{event}");
    assert_eq!(event["kind"], ITEM_CHANGED_KIND, "{event}");
    assert_eq!(event["subject"]["number"], number, "{event}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_client_gets_item_changed_events_as_they_are_appended_and_no_other_kind() {
    let plane = Plane::start().await;
    let mut probe = Probe::caught_up(&plane).await;

    let first = plane.append(item_changed(42)).await;
    assert_item_changed(&probe.event().await, &first, "42");

    plane
        .append(WatchEvent {
            kind: WEBHOOK_KIND.to_owned(),
            ..WatchEvent::default()
        })
        .await;
    let second = plane.append(item_changed(43)).await;
    assert_item_changed(&probe.event().await, &second, "43");

    probe.child.kill().await.expect("the probe is killed");
    plane.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopping_plane_ends_the_subscription_with_unavailable() {
    let plane = Plane::start().await;
    let mut probe = Probe::caught_up(&plane).await;

    plane.stop().await;

    let last = probe.next(START_WAIT).await;
    assert_eq!(last["error"]["code"], 14, "UNAVAILABLE: {last}");
    let status = timeout(START_WAIT, probe.child.wait())
        .await
        .expect("the probe exits in time")
        .expect("the probe is waited on");
    assert_eq!(status.code(), Some(1));
}
