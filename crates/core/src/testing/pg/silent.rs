//! Servers that stop answering, for the tests of what waits for an answer: [`silent_server`],
//! which never answers, and [`Relay`], which stands in front of a real server and stops passing
//! its answers on half-way, holds its connections until it is opened, or passes one answer on
//! late.
//!
//! Both read what a client sends message by message, as the Postgres protocol frames it: the
//! startup message is its length and its body, and every later one is a type byte, the length and
//! the body. A statement's text is in a message only when the statement is sent as a simple query
//! or first prepared on the connection.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::sync::{Notify, watch};
use tokio_postgres::config::Host;
use tokio_postgres::{Config, NoTls};

use super::{STEP_LIMIT, within};

/// `AuthenticationOk` and `ReadyForQuery`: all a client needs to count as connected.
pub(crate) const GREETING: &[u8] = b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I";

/// The result of `wait`, which fails the test when it takes longer than one of the harness's steps
/// may: an outer bound far above every answer limit a test sets or ends early.
pub(crate) async fn bounded<T>(wait: impl Future<Output = T>) -> T {
    within("the awaited calls", STEP_LIMIT, wait)
        .await
        .expect("the calls end")
}

/// A pool to the server of `config`.
pub(crate) fn pool(config: &Config) -> Pool {
    Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// What a silent server or relay heard from its clients after it went silent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    /// The messages, lossily as text, the startup messages left out.
    pub(crate) messages: Vec<String>,
    /// How many of its silent connections their clients have closed.
    pub(crate) closed: usize,
}

/// A server that accepts every connection and never answers.
pub(crate) struct SilentServer {
    config: Config,
    heard: watch::Receiver<Heard>,
}

impl SilentServer {
    /// The connection settings for the server.
    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    /// Everything the clients sent, once one of them has closed its connection.
    pub(crate) async fn heard(&self) -> Heard {
        once_closed(&self.heard, 1).await
    }

    /// Everything the clients sent, once `closed` of them have closed their connections.
    pub(crate) async fn heard_closed(&self, closed: usize) -> Heard {
        once_closed(&self.heard, closed).await
    }
}

/// A server that accepts every connection, sends `greeting` and then never answers.
pub(crate) async fn silent_server(greeting: &'static [u8]) -> SilentServer {
    let (listener, config) = loopback(Config::new().user("postgres")).await;
    let (sink, heard) = watch::channel(Heard::default());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.expect("a client connects");
            let sink = sink.clone();
            tokio::spawn(async move {
                socket
                    .write_all(greeting)
                    .await
                    .expect("the greeting is sent");
                let mut messages = Messages::new(socket);
                if let Ok(Some(_startup)) = messages.next().await {
                    messages.listen(&sink).await;
                }
            });
        }
    });
    SilentServer { config, heard }
}

/// What a [`Relay`] does with the message it goes silent on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Last {
    /// The server gets it, and its answer is lost.
    Passed,
    /// The server never gets it.
    Held,
    /// The server gets it, and the client's connection is closed.
    Closed,
}

/// A relay on a loopback port in front of a test server. Once a connection has sent a message
/// that holds the arming text, its first later message that holds the trigger text is the last
/// one: from then on the client gets nothing more. That happens on one connection only; every
/// other one keeps working, before and after.
///
/// A [held](Relay::held) relay instead holds every connection with no greeting until it is
/// opened, and a [delaying](Relay::delaying) one passes the answer to the trigger on late.
pub(crate) struct Relay {
    config: Config,
    silence: Arc<Notify>,
    heard: watch::Receiver<Heard>,
    /// Whether a held relay passes its new connections on.
    opened: Arc<AtomicBool>,
}

/// What a relay does on the trigger.
#[derive(Clone, Copy, Debug)]
enum Turn {
    /// Goes silent as [`Last`] says.
    Silent(Last),
    /// Passes the trigger's request on, and its answer after the delay.
    Delay(Duration),
}

/// What one relay's connections share.
struct Script {
    upstream: Config,
    arming: &'static str,
    trigger: &'static str,
    turn: Turn,
    /// Whether a connection has met its trigger already.
    spent: AtomicBool,
    silence: Arc<Notify>,
    sink: watch::Sender<Heard>,
}

impl Relay {
    /// A relay to the server of `upstream`, which goes silent as `last` says on the first message
    /// with `trigger` on a connection that has sent `arming`.
    pub(crate) async fn start(
        upstream: &Config,
        arming: &'static str,
        trigger: &'static str,
        last: Last,
    ) -> Self {
        Self::scripted(upstream, arming, trigger, Turn::Silent(last)).await
    }

    /// A relay to the server of `upstream` that passes everything on, except that on the first
    /// connection that has sent `arming` it passes the answer to the first message with `trigger`
    /// on only after `delay`.
    pub(crate) async fn delaying(
        upstream: &Config,
        arming: &'static str,
        trigger: &'static str,
        delay: Duration,
    ) -> Self {
        Self::scripted(upstream, arming, trigger, Turn::Delay(delay)).await
    }

    async fn scripted(
        upstream: &Config,
        arming: &'static str,
        trigger: &'static str,
        turn: Turn,
    ) -> Self {
        let (listener, config) = loopback(upstream).await;
        let (sink, heard) = watch::channel(Heard::default());
        let silence = Arc::new(Notify::new());
        let script = Arc::new(Script {
            upstream: upstream.clone(),
            arming,
            trigger,
            turn,
            spent: AtomicBool::new(false),
            silence: Arc::clone(&silence),
            sink,
        });
        tokio::spawn(async move {
            loop {
                let (client, _) = listener.accept().await.expect("a client connects");
                let script = Arc::clone(&script);
                // A connection that fails ends: its client sees that it closed.
                tokio::spawn(async move { script.relay(client).await });
            }
        });
        Self {
            config,
            silence,
            heard,
            opened: Arc::new(AtomicBool::new(true)),
        }
    }

    /// A relay to the server of `upstream` that accepts every connection and sends nothing on it
    /// until [`Relay::open`], recording each such connection that its client closes. Connections
    /// accepted after [`Relay::open`] pass through to `upstream` unchanged.
    pub(crate) async fn held(upstream: &Config) -> Self {
        let (listener, config) = loopback(upstream).await;
        let (sink, heard) = watch::channel(Heard::default());
        let opened = Arc::new(AtomicBool::new(false));
        let upstream = upstream.clone();
        let open = Arc::clone(&opened);
        tokio::spawn(async move {
            loop {
                let (mut client, _) = listener.accept().await.expect("a client connects");
                if open.load(Ordering::SeqCst) {
                    let upstream = upstream.clone();
                    tokio::spawn(async move {
                        let mut server = connect(&upstream).await?;
                        tokio::io::copy_bidirectional(&mut client, &mut server).await?;
                        io::Result::Ok(())
                    });
                    continue;
                }
                let sink = sink.clone();
                tokio::spawn(async move {
                    let mut messages = Messages::new(client);
                    if let Ok(Some(_startup)) = messages.next().await {
                        messages.listen(&sink).await;
                    } else {
                        sink.send_modify(|heard| heard.closed += 1);
                    }
                });
            }
        });
        Self {
            config,
            silence: Arc::new(Notify::new()),
            heard,
            opened,
        }
    }

    /// Lets a held relay pass the connections it accepts from now on through.
    pub(crate) fn open(&self) {
        self.opened.store(true, Ordering::SeqCst);
    }

    /// The connection settings for the server behind the relay.
    pub(crate) fn config(&self) -> &Config {
        &self.config
    }

    /// Given with [`Notify::notify_waiters`] once the relay has gone silent, after the last
    /// message was passed on if it is to be, so it wakes only the waits that exist by then. Never
    /// given for [`Last::Closed`], where the client sees the connection close.
    pub(crate) fn silence(&self) -> Arc<Notify> {
        Arc::clone(&self.silence)
    }

    /// What the client sent after the last message, once it has closed the connection.
    pub(crate) async fn heard(&self) -> Heard {
        once_closed(&self.heard, 1).await
    }

    /// What the clients sent after the last message, once `closed` of them have closed their
    /// connections: for a held relay, its held connections.
    pub(crate) async fn heard_closed(&self, closed: usize) -> Heard {
        once_closed(&self.heard, closed).await
    }
}

impl Script {
    /// Passes messages and answers on until the last message, then goes silent as told, or
    /// delays the answer to the trigger and goes on.
    async fn relay(&self, mut client: TcpStream) -> io::Result<()> {
        client.set_nodelay(true)?;
        let (from_client, mut to_client) = client.split();
        let mut from_client = Messages::new(from_client);
        let mut server = connect(&self.upstream).await?;
        let mut answer = vec![0; 8192];
        let mut armed = false;
        loop {
            let mut last = loop {
                tokio::select! {
                    read = server.read(&mut answer) => match read? {
                        0 => return Ok(()),
                        read => to_client.write_all(&answer[..read]).await?,
                    },
                    message = from_client.next() => {
                        let Some(message) = message? else {
                            return Ok(());
                        };
                        let text = String::from_utf8_lossy(&message);
                        if armed && text.contains(self.trigger) && !self.spent.swap(true, Ordering::SeqCst)
                        {
                            break message;
                        }
                        armed |= text.contains(self.arming);
                        server.write_all(&message).await?;
                    }
                }
            };
            // The messages that prepare a statement are one request, which a `Sync` ends.
            let mut kind = last[0];
            while kind != b'Q' && kind != b'S' {
                let Some(message) = from_client.next().await? else {
                    return Ok(());
                };
                kind = message[0];
                last.extend(message);
            }
            let last_kind = match self.turn {
                Turn::Delay(delay) => {
                    // The answer waits in the socket while nothing reads it; the trigger is spent,
                    // so the loop passes everything on from now on.
                    server.write_all(&last).await?;
                    tokio::time::sleep(delay).await;
                    continue;
                }
                Turn::Silent(last_kind) => last_kind,
            };
            if last_kind != Last::Held {
                server.write_all(&last).await?;
            }
            if last_kind != Last::Closed {
                self.silence.notify_waiters();
                from_client.listen(&self.sink).await;
            }
            return Ok(());
        }
    }
}

/// A connection to the server of `upstream`, over TCP or a Unix socket as its settings say.
async fn connect(upstream: &Config) -> io::Result<Box<dyn Socket>> {
    let port = upstream.get_ports().first().copied().unwrap_or(5432);
    match upstream.get_hosts().first() {
        Some(Host::Tcp(host)) => {
            let socket = TcpStream::connect((host.as_str(), port)).await?;
            socket.set_nodelay(true)?;
            Ok(Box::new(socket))
        }
        Some(Host::Unix(dir)) => Ok(Box::new(
            UnixStream::connect(dir.join(format!(".s.PGSQL.{port}"))).await?,
        )),
        None => Err(io::Error::other("the settings name no host")),
    }
}

/// A connection to a server, whatever its transport.
trait Socket: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Socket for T {}

/// The messages a client sends, read from `from`.
struct Messages<R> {
    from: R,
    /// What was read and not given yet.
    read: Vec<u8>,
    /// Whether the startup message, which has no type byte, was given.
    started: bool,
}

impl<R: AsyncRead + Unpin> Messages<R> {
    fn new(from: R) -> Self {
        Self {
            from,
            read: Vec::new(),
            started: false,
        }
    }

    /// The next message whole, or `None` once the client has closed the connection. A dropped
    /// call loses nothing.
    async fn next(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some(message) = self.take() {
                return Ok(Some(message));
            }
            let mut chunk = [0; 4096];
            match self.from.read(&mut chunk).await? {
                0 => return Ok(None),
                read => self.read.extend_from_slice(&chunk[..read]),
            }
        }
    }

    /// The first message of what was read, when it is there whole.
    fn take(&mut self) -> Option<Vec<u8>> {
        let kind = usize::from(self.started);
        let length = self.read.get(kind..kind + 4)?.try_into().ok()?;
        let end = kind + usize::try_from(u32::from_be_bytes(length)).ok()?;
        if self.read.len() < end {
            return None;
        }
        self.started = true;
        let rest = self.read.split_off(end);
        Some(std::mem::replace(&mut self.read, rest))
    }

    /// Adds each further message to `sink`, and at last that the client closed the connection.
    async fn listen(&mut self, sink: &watch::Sender<Heard>) {
        while let Ok(Some(message)) = self.next().await {
            let text = String::from_utf8_lossy(&message).into_owned();
            sink.send_modify(|heard| heard.messages.push(text));
        }
        sink.send_modify(|heard| heard.closed += 1);
    }
}

/// A listener on a loopback port, and `settings` pointed at it.
async fn loopback(settings: &Config) -> (TcpListener, Config) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port is free");
    let port = listener.local_addr().expect("the listener is bound").port();
    let mut config = Config::new();
    config.host("127.0.0.1").port(port);
    if let Some(user) = settings.get_user() {
        config.user(user);
    }
    if let Some(password) = settings.get_password() {
        config.password(password);
    }
    if let Some(name) = settings.get_dbname() {
        config.dbname(name);
    }
    (listener, config)
}

/// What `heard` holds once `closed` clients have closed their connections.
async fn once_closed(heard: &watch::Receiver<Heard>, closed: usize) -> Heard {
    heard
        .clone()
        .wait_for(|heard| heard.closed >= closed)
        .await
        .expect("the server runs until the test ends")
        .clone()
}
