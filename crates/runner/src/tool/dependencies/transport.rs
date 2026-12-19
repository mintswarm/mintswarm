//! The dependency transport: the only HTTP client of the dependency tools.
//!
//! [`HttpsTransport`] sends HTTPS `GET` requests to the hosts its caller allows, a subset of
//! [`Host::ALL`], and `POST` requests only to [`QUERYBATCH`]. Before anything is sent it refuses
//! another scheme, another host (look-alikes and IP literals included), an explicit port and
//! userinfo, checked on the URL exactly as given, before any normalisation; and a `POST` to any
//! other URL. Requests to the crates.io hosts start at least [`CRATES_PAUSE`] apart, timed by a
//! [`Clock`]. After sending it refuses a redirect status and a body over the caller's cap. The
//! live client times each read, not the whole request, so a large body on a slow link arrives
//! while a stalled response fails. [`Transport::download`] hands a `GET`'s body to its caller's
//! sink chunk by chunk, under the same policy, so a large body need not be held in memory.
//!
//! The client uses no proxy, follows no redirect, keeps no cookies and sends no credential,
//! whatever the environment holds: one private function, `request_headers`, builds every header
//! a request carries. Every failure is a [`TransportError`], whose [`TransportError::Refused`]
//! class holds the refusals of this policy apart from send, status and body failures.

use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::redirect::Policy;

/// The only URL a `POST` may go to: OSV's batch query.
pub const QUERYBATCH: &str = "https://api.osv.dev/v1/querybatch";

/// The least time between the starts of two requests to the crates.io hosts, as crates.io's
/// crawler policy asks.
pub const CRATES_PAUSE: Duration = Duration::from_secs(1);

/// How long opening a connection may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the live client waits for each read: from sending the request to its headers, and
/// then between the frames of its body. It bounds a stalled response, not a slow one: a body that
/// keeps arriving may take longer as a whole, and only the caller's cap bounds its size.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A host the transport may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Host {
    /// `crates.io`, the crates registry's API.
    Crates,
    /// `index.crates.io`, the sparse crates index.
    IndexCrates,
    /// `static.crates.io`, the crate archives.
    StaticCrates,
    /// `registry.npmjs.org`, the npm registry.
    Npm,
    /// `api.osv.dev`, the OSV advisory database.
    Osv,
}

impl Host {
    /// The package registries' hosts: every host but `api.osv.dev`.
    pub const REGISTRY: [Host; 4] = [
        Host::Crates,
        Host::IndexCrates,
        Host::StaticCrates,
        Host::Npm,
    ];

    /// Every host the transport may ever reach.
    pub const ALL: [Host; 5] = [
        Host::Crates,
        Host::IndexCrates,
        Host::StaticCrates,
        Host::Npm,
        Host::Osv,
    ];

    /// The host's name, as a URL's authority gives it.
    pub fn name(self) -> &'static str {
        match self {
            Host::Crates => "crates.io",
            Host::IndexCrates => "index.crates.io",
            Host::StaticCrates => "static.crates.io",
            Host::Npm => "registry.npmjs.org",
            Host::Osv => "api.osv.dev",
        }
    }

    /// Whether requests to the host wait for [`CRATES_PAUSE`].
    fn is_crates(self) -> bool {
        matches!(self, Host::Crates | Host::IndexCrates | Host::StaticCrates)
    }
}

/// An HTTP method the transport sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `GET`, with no body.
    Get,
    /// `POST`, with a JSON body, only to [`QUERYBATCH`].
    Post,
}

/// Why the transport refused a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The URL does not start with `https://`.
    Scheme,
    /// The URL names a host outside the transport's set, or does not parse to that host.
    Host,
    /// The URL gives an explicit port.
    Port,
    /// The URL carries userinfo.
    Userinfo,
    /// A `POST` to a URL other than [`QUERYBATCH`], a `POST` without a body or a `GET` with one.
    Method,
    /// The response is a redirect.
    Redirect,
    /// The response body is longer than the caller's cap.
    OverCap,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::Scheme => "the URL is not https",
            Refusal::Host => "the host is not allowed",
            Refusal::Port => "the URL gives an explicit port",
            Refusal::Userinfo => "the URL carries userinfo",
            Refusal::Method => "the method is not allowed for this URL",
            Refusal::Redirect => "the response is a redirect",
            Refusal::OverCap => "the response is over the cap",
        })
    }
}

/// A failed request.
#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    /// The transport's policy refused the request or its response.
    #[error("refused: {0}")]
    Refused(Refusal),
    /// The transport could not be built.
    #[error("the transport could not be built: {0}")]
    Setup(String),
    /// The request could not be sent, or no response came.
    #[error("the request failed: {0}")]
    Send(String),
    /// The response has a status other than a success or a redirect.
    #[error("the response has status {0}")]
    Status(u16),
    /// The response body could not be read.
    #[error("the response body could not be read: {0}")]
    Body(String),
    /// The caller's sink could not store a chunk of the body.
    #[error("the response body could not be stored: {0}")]
    Sink(String),
}

/// Where [`Transport::download`] hands a body: each chunk in order, returning why it cannot store
/// one.
pub type Sink<'a> = dyn FnMut(&[u8]) -> Result<(), String> + 'a;

/// Something that sends checked HTTPS requests: [`HttpsTransport`], or a test double.
pub trait Transport: Send + Sync {
    /// The body of `url`'s response to `method` with `body`, at most `cap` bytes long.
    ///
    /// # Errors
    ///
    /// [`TransportError::Refused`] when the policy refuses the request or its response, and
    /// another [`TransportError`] when it cannot be sent or its response read.
    fn request(
        &self,
        method: Method,
        url: &str,
        cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError>;

    /// Hands the body of `url`'s response to a `GET` to `sink`, at most `cap` bytes long.
    ///
    /// This form requests the whole body and hands it over at once; [`HttpsTransport`] hands
    /// over each chunk as it arrives.
    ///
    /// # Errors
    ///
    /// As [`Transport::request`], and [`TransportError::Sink`] when `sink` refuses a chunk.
    fn download(&self, url: &str, cap: u64, sink: &mut Sink<'_>) -> Result<(), TransportError> {
        let body = self.request(
            Method::Get,
            url,
            usize::try_from(cap).unwrap_or(usize::MAX),
            None,
        )?;
        sink(&body).map_err(TransportError::Sink)
    }
}

/// The time source of the crates.io pause.
pub trait Clock: Send + Sync {
    /// The current instant.
    fn now(&self) -> Instant;
    /// Wait for `duration`.
    fn sleep(&self, duration: Duration);
}

/// The system's monotonic clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// A response the sender received: its status, its declared length and its body in chunks.
trait Reply {
    /// The status code.
    fn status(&self) -> u16;
    /// The declared body length, when the response gives one.
    fn content_length(&self) -> Option<u64>;
    /// The next chunk of the body, or `None` at its end.
    fn chunk(&mut self) -> Result<Option<Vec<u8>>, TransportError>;
}

/// What sends a request that has passed every check: the live client, or a test double.
trait Sender: Send + Sync {
    /// Send `method` to `url` with `body`.
    fn send<'a>(
        &'a self,
        method: Method,
        url: reqwest::Url,
        body: Option<&[u8]>,
    ) -> Result<Box<dyn Reply + 'a>, TransportError>;
}

/// The HTTPS transport.
pub struct HttpsTransport {
    /// The hosts this transport may reach.
    hosts: Vec<Host>,
    sender: Box<dyn Sender>,
    clock: Box<dyn Clock>,
    /// The start slot of the latest crates.io request, when there has been one.
    crates_slot: Mutex<Option<Instant>>,
}

impl fmt::Debug for HttpsTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpsTransport")
            .field("hosts", &self.hosts)
            .finish_non_exhaustive()
    }
}

impl HttpsTransport {
    /// A live transport that may reach `hosts` only, sending `user_agent` as its user agent.
    ///
    /// # Errors
    ///
    /// [`TransportError::Setup`] when `user_agent` is not a valid header value, or the runtime
    /// or the client cannot be built.
    pub fn new(hosts: &[Host], user_agent: &str) -> Result<Self, TransportError> {
        let sender = LiveSender::new(user_agent, client_builder(READ_TIMEOUT))?;
        Ok(Self::assemble(
            hosts,
            Box::new(sender),
            Box::new(SystemClock),
        ))
    }

    fn assemble(hosts: &[Host], sender: Box<dyn Sender>, clock: Box<dyn Clock>) -> Self {
        Self {
            hosts: hosts.to_vec(),
            sender,
            clock,
            crates_slot: Mutex::new(None),
        }
    }

    /// The parsed URL and host of `url`, when every check before sending passes.
    fn check(
        &self,
        method: Method,
        url: &str,
        body: Option<&[u8]>,
    ) -> Result<(reqwest::Url, Host), TransportError> {
        let refused = TransportError::Refused;
        let rest = url
            .strip_prefix("https://")
            .ok_or(refused(Refusal::Scheme))?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let host = match self.hosts.iter().find(|host| host.name() == authority) {
            Some(host) => *host,
            None if authority.contains('@') => return Err(refused(Refusal::Userinfo)),
            None => {
                let named = authority
                    .split_once(':')
                    .is_some_and(|(name, _)| self.hosts.iter().any(|host| host.name() == name));
                return Err(refused(if named { Refusal::Port } else { Refusal::Host }));
            }
        };
        let parsed = reqwest::Url::parse(url).map_err(|_| refused(Refusal::Host))?;
        if parsed.scheme() != "https" {
            return Err(refused(Refusal::Scheme));
        }
        if parsed.host_str() != Some(host.name()) {
            return Err(refused(Refusal::Host));
        }
        if parsed.port().is_some() {
            return Err(refused(Refusal::Port));
        }
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(refused(Refusal::Userinfo));
        }
        let allowed = match method {
            Method::Get => body.is_none(),
            Method::Post => body.is_some() && url == QUERYBATCH,
        };
        if !allowed {
            return Err(refused(Refusal::Method));
        }
        Ok((parsed, host))
    }

    /// Wait for the next crates.io start slot. The slot is reserved under the lock and waited
    /// for outside it, so concurrent requests get distinct slots at least [`CRATES_PAUSE`]
    /// apart, and requests to other hosts never wait.
    fn pause(&self) {
        let now = self.clock.now();
        let next = {
            let mut slot = self
                .crates_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let next = slot.map_or(now, |last| now.max(last + CRATES_PAUSE));
            *slot = Some(next);
            next
        };
        if next > now {
            self.clock.sleep(next - now);
        }
    }

    /// Sends `method` to `url` with `body` under every check, and hands the response body to
    /// `sink` chunk by chunk, refusing it once it is over `cap` bytes.
    fn exchange(
        &self,
        method: Method,
        url: &str,
        cap: u64,
        body: Option<&[u8]>,
        sink: &mut Sink<'_>,
    ) -> Result<(), TransportError> {
        let (parsed, host) = self.check(method, url, body)?;
        if host.is_crates() {
            self.pause();
        }
        let mut reply = self.sender.send(method, parsed, body)?;
        let status = reply.status();
        if (300..400).contains(&status) {
            return Err(TransportError::Refused(Refusal::Redirect));
        }
        if !(200..300).contains(&status) {
            return Err(TransportError::Status(status));
        }
        if reply.content_length().is_some_and(|length| length > cap) {
            return Err(TransportError::Refused(Refusal::OverCap));
        }
        let mut received = 0u64;
        while let Some(chunk) = reply.chunk()? {
            let length = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            if length > cap - received {
                return Err(TransportError::Refused(Refusal::OverCap));
            }
            received += length;
            sink(&chunk).map_err(TransportError::Sink)?;
        }
        Ok(())
    }
}

impl Transport for HttpsTransport {
    fn request(
        &self,
        method: Method,
        url: &str,
        cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        let mut out = Vec::new();
        let limit = u64::try_from(cap).unwrap_or(u64::MAX);
        self.exchange(method, url, limit, body, &mut |chunk: &[u8]| {
            out.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(out)
    }

    fn download(&self, url: &str, cap: u64, sink: &mut Sink<'_>) -> Result<(), TransportError> {
        self.exchange(Method::Get, url, cap, None, sink)
    }
}

/// The live client's builder: no proxy, no redirect, the connect timeout and `read` as the
/// per-read timeout, and nothing else, so the client adds no header, cookie or credential of its
/// own. The read timeout is armed when the request is executed and reset on each body frame, so a
/// large body on a slow link still arrives while a stalled one fails.
fn client_builder(read: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(read)
}

/// Every header a request carries: the user agent, `Accept`, which replaces the client's
/// built-in default, and for a `POST` the JSON content type.
fn request_headers(method: Method, user_agent: &HeaderValue) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, user_agent.clone());
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    if method == Method::Post {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    headers
}

/// The request the live client sends for `method` to `url` with `body`.
fn build_request(
    client: &reqwest::Client,
    user_agent: &HeaderValue,
    method: Method,
    url: reqwest::Url,
    body: Option<&[u8]>,
) -> Result<reqwest::Request, TransportError> {
    let verb = match method {
        Method::Get => reqwest::Method::GET,
        Method::Post => reqwest::Method::POST,
    };
    let mut builder = client
        .request(verb, url)
        .headers(request_headers(method, user_agent));
    if let Some(body) = body {
        builder = builder.body(body.to_vec());
    }
    builder
        .build()
        .map_err(|error| TransportError::Send(error.to_string()))
}

/// The live sender: a reqwest client driven by a current-thread runtime of its own. The client
/// is declared first, so it is dropped while the runtime still exists.
struct LiveSender {
    client: reqwest::Client,
    user_agent: HeaderValue,
    runtime: tokio::runtime::Runtime,
}

impl LiveSender {
    fn new(user_agent: &str, builder: reqwest::ClientBuilder) -> Result<Self, TransportError> {
        let user_agent = HeaderValue::from_str(user_agent)
            .map_err(|error| TransportError::Setup(error.to_string()))?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .map_err(|error| TransportError::Setup(error.to_string()))?;
        let client = builder
            .build()
            .map_err(|error| TransportError::Setup(error.to_string()))?;
        Ok(Self {
            client,
            user_agent,
            runtime,
        })
    }
}

impl Sender for LiveSender {
    fn send<'a>(
        &'a self,
        method: Method,
        url: reqwest::Url,
        body: Option<&[u8]>,
    ) -> Result<Box<dyn Reply + 'a>, TransportError> {
        let request = build_request(&self.client, &self.user_agent, method, url, body)?;
        // `execute` arms the read timeout as it is called, so it is called inside the runtime.
        let response = self
            .runtime
            .block_on(async { self.client.execute(request).await })
            .map_err(|error| TransportError::Send(error.to_string()))?;
        Ok(Box::new(LiveReply {
            runtime: &self.runtime,
            response,
        }))
    }
}

/// A live response, its body read through the sender's runtime.
struct LiveReply<'a> {
    runtime: &'a tokio::runtime::Runtime,
    response: reqwest::Response,
}

impl Reply for LiveReply<'_> {
    fn status(&self) -> u16 {
        self.response.status().as_u16()
    }

    fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    fn chunk(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        self.runtime
            .block_on(self.response.chunk())
            .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
            .map_err(|error| TransportError::Body(error.to_string()))
    }
}

/// A transport whose every request fails because the live one could not be built.
#[derive(Debug)]
pub struct Unavailable(pub String);

impl Transport for Unavailable {
    fn request(
        &self,
        _method: Method,
        _url: &str,
        _cap: usize,
        _body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        Err(TransportError::Setup(self.0.clone()))
    }
}

/// The live transport, narrowed to `hosts` and sending `user_agent`. When it cannot be built, an
/// [`Unavailable`] transport whose every request fails with that setup error, so each request a
/// tool would make fails as a request, not the run.
pub fn live(hosts: &[Host], user_agent: &str) -> Box<dyn Transport> {
    match HttpsTransport::new(hosts, user_agent) {
        Ok(transport) => Box::new(transport),
        Err(TransportError::Setup(message)) => Box::new(Unavailable(message)),
        Err(error) => Box::new(Unavailable(error.to_string())),
    }
}

#[cfg(test)]
impl HttpsTransport {
    /// A transport over a test sender and clock.
    fn with_parts(hosts: &[Host], sender: Box<dyn Sender>, clock: Box<dyn Clock>) -> Self {
        Self::assemble(hosts, sender, clock)
    }

    /// A live transport whose client resolves `domain` to `addr`.
    fn resolving(
        hosts: &[Host],
        user_agent: &str,
        domain: &str,
        addr: std::net::SocketAddr,
    ) -> Result<Self, TransportError> {
        let sender = LiveSender::new(
            user_agent,
            client_builder(READ_TIMEOUT).resolve(domain, addr),
        )?;
        Ok(Self::assemble(
            hosts,
            Box::new(sender),
            Box::new(SystemClock),
        ))
    }
}

/// The request the live client would send, for header inspection.
#[cfg(test)]
fn inspect(
    user_agent: &str,
    method: Method,
    url: &str,
    body: Option<&[u8]>,
) -> Result<reqwest::Request, TransportError> {
    let sender = LiveSender::new(user_agent, client_builder(READ_TIMEOUT))?;
    let url = reqwest::Url::parse(url).map_err(|error| TransportError::Send(error.to_string()))?;
    build_request(&sender.client, &sender.user_agent, method, url, body)
}

#[cfg(test)]
mod tests;
