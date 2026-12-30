//! The loopback listener of an oidc login's redirect (RFC 8252): a socket on `127.0.0.1` at a
//! port the system picks, whose URI `login` sends in `BeginLogin`.
//!
//! When the plane answers `redirect`, the issuer sends the browser back to
//! `http://127.0.0.1:<port>/callback` with the flow's `state` and a `code` or an `error`. The
//! listener answers each connection on its own and concurrently, giving each 10 s to send its
//! request: another path is `404` and a `state` other than the flow's is `400`, both ignored; an
//! `error` with the flow's `state` ends the login, and the first `code` with it gets a short page
//! and completes it. Dropping the listener closes the socket.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout};

/// The path the issuer redirects to.
const CALLBACK_PATH: &str = "/callback";

/// The most of a request the listener reads: its request line and headers.
const MAX_REQUEST: usize = 8 * 1024;

/// How long one connection may take to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What the issuer's redirect brought back with the flow's `state`.
#[derive(Debug, PartialEq, Eq)]
pub enum Callback {
    /// The authorisation code.
    Code(String),
    /// The issuer's `error`, such as `access_denied`.
    Error(String),
}

/// Why no callback came.
#[derive(Debug)]
pub enum Wait {
    /// None came within the time given.
    TimedOut,
    /// The socket failed.
    Failed(std::io::Error),
}

/// A listener on `127.0.0.1`, closed when dropped.
#[derive(Debug)]
pub struct Loopback {
    listener: TcpListener,
    uri: String,
}

impl Loopback {
    /// Binds `127.0.0.1:0`.
    ///
    /// # Errors
    ///
    /// The bind's error.
    pub async fn open() -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        Ok(Self {
            listener,
            uri: format!("http://127.0.0.1:{port}{CALLBACK_PATH}"),
        })
    }

    /// The redirect URI: `http://127.0.0.1:<port>/callback`.
    #[must_use]
    pub fn uri(&self) -> &str {
        &self.uri
    }

    /// Answers requests until one carries `state` with a `code` or an `error`, for at most
    /// `within`.
    ///
    /// # Errors
    ///
    /// [`Wait::TimedOut`] when none comes within `within`, and [`Wait::Failed`] when the socket
    /// fails.
    pub async fn wait(&self, state: &str, within: Duration) -> Result<Callback, Wait> {
        let deadline = sleep_until(Instant::now() + within);
        tokio::pin!(deadline);
        let state: Arc<str> = Arc::from(state);
        // Each connection is answered in its own task, so one that is idle or slow (a browser's
        // speculative preconnect, another local process) never holds the redirect back. The
        // tasks still running are aborted when the set drops.
        let mut answers = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        answers.spawn(answer(stream, Arc::clone(&state)));
                    }
                    Err(error) => return Err(Wait::Failed(error)),
                },
                // Every answer matches here: a refutable pattern would turn the branch off for
                // the rest of this `select!` on the first `None`, and hide a later callback.
                Some(joined) = answers.join_next(), if !answers.is_empty() => {
                    if let Ok(Some(callback)) = joined {
                        return Ok(callback);
                    }
                }
                () = &mut deadline => return Err(Wait::TimedOut),
            }
        }
    }
}

/// Reads one request from `stream` and answers it: the callback when it carries `state` with a
/// `code` or an `error`, and `None` for anything else.
async fn answer(mut stream: TcpStream, state: Arc<str>) -> Option<Callback> {
    let Ok(Some(target)) = timeout(REQUEST_TIMEOUT, request_target(&mut stream)).await else {
        respond(&mut stream, 400, "This is not a sign-in redirect.").await;
        return None;
    };
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    if path != CALLBACK_PATH {
        respond(&mut stream, 404, "Not found.").await;
        return None;
    }
    let parameter = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key)? == name).then(|| decode(value)).flatten()
        })
    };
    if parameter("state").as_deref() != Some(&*state) {
        respond(&mut stream, 400, "This redirect is not this sign-in's.").await;
        return None;
    }
    if let Some(error) = parameter("error") {
        respond(
            &mut stream,
            200,
            "The sign-in was refused. You can close this page.",
        )
        .await;
        return Some(Callback::Error(error));
    }
    match parameter("code") {
        Some(code) if !code.is_empty() => {
            respond(
                &mut stream,
                200,
                "Signed in to mintswarm. You can close this page and go back to the terminal.",
            )
            .await;
            Some(Callback::Code(code))
        }
        _ => {
            respond(&mut stream, 400, "This redirect carries no code.").await;
            None
        }
    }
}

/// The target of a `GET` request on `stream`, read up to the end of its headers; `None` for
/// another method, a request past [`MAX_REQUEST`] or a connection that closes first.
async fn request_target(stream: &mut TcpStream) -> Option<String> {
    let mut read = Vec::new();
    let mut buffer = [0_u8; 1024];
    while !read.windows(4).any(|window| window == b"\r\n\r\n") {
        let count = stream.read(&mut buffer).await.ok()?;
        if count == 0 || read.len() + count > MAX_REQUEST {
            return None;
        }
        read.extend_from_slice(&buffer[..count]);
    }
    let line = read.split(|byte| *byte == b'\r').next()?;
    let line = std::str::from_utf8(line).ok()?;
    let mut parts = line.split(' ');
    match (parts.next(), parts.next()) {
        (Some("GET"), Some(target)) => Some(target.to_owned()),
        _ => None,
    }
}

/// Writes a short plain-text answer with `status` and closes the connection.
async fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Bad Request",
    };
    let answer = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/plain; charset=utf-8\r\n\
         content-length: {}\r\ncache-control: no-store\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// `text` percent-decoded, with `+` as a space; `None` when it is not UTF-8 or a `%` is not
/// followed by two hex digits.
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
                decoded.push(u8::from_str_radix(hex, 16).ok()?);
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(decoded).ok()
}

/// The `state` query value of `url`, percent-decoded.
#[must_use]
pub fn state_of(url: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == "state").then(|| decode(value)).flatten()
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpStream;

    use super::{Callback, Loopback, decode, state_of};

    #[tokio::test]
    async fn an_idle_connection_does_not_hold_the_redirect_back() {
        let loopback = Loopback::open().await.expect("bind");
        let address = loopback.listener.local_addr().expect("address");
        let redirect = async {
            // Opened first and never sends a byte, as a browser's speculative preconnect.
            let _idle = TcpStream::connect(address).await.expect("idle connect");
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut stream = TcpStream::connect(address).await.expect("connect");
            stream
                .write_all(b"GET /callback?state=s-1&code=c-1 HTTP/1.1\r\nhost: x\r\n\r\n")
                .await
                .expect("write");
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer).await;
            answer
        };
        // Well under the 10 s a connection is given to send its request.
        let (callback, answer) =
            tokio::join!(loopback.wait("s-1", Duration::from_secs(3)), redirect);
        assert_eq!(
            callback.expect("callback"),
            Callback::Code("c-1".to_owned())
        );
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    }

    #[tokio::test]
    async fn a_refused_request_does_not_hide_a_later_callback() {
        let loopback = Loopback::open().await.expect("bind");
        let address = loopback.listener.local_addr().expect("address");
        let redirect = async {
            // The redirect's connection is accepted first and sends nothing yet.
            let mut stream = TcpStream::connect(address).await.expect("connect");
            tokio::time::sleep(Duration::from_millis(100)).await;
            // Then a wrong-path and a wrong-state request are answered.
            for request in [
                &b"GET /favicon.ico HTTP/1.1\r\nhost: x\r\n\r\n"[..],
                &b"GET /callback?state=other&code=c-0 HTTP/1.1\r\nhost: x\r\n\r\n"[..],
            ] {
                let mut other = TcpStream::connect(address).await.expect("other connect");
                other.write_all(request).await.expect("other write");
                let mut answer = String::new();
                let _ = other.read_to_string(&mut answer).await;
                assert!(answer.starts_with("HTTP/1.1 4"), "{answer}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            stream
                .write_all(b"GET /callback?state=s-1&code=c-1 HTTP/1.1\r\nhost: x\r\n\r\n")
                .await
                .expect("write");
            let mut answer = String::new();
            let _ = stream.read_to_string(&mut answer).await;
            answer
        };
        let started = tokio::time::Instant::now();
        let (callback, answer) =
            tokio::join!(loopback.wait("s-1", Duration::from_secs(5)), redirect);
        assert_eq!(
            callback.expect("callback"),
            Callback::Code("c-1".to_owned())
        );
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_query_value_is_percent_decoded() {
        assert_eq!(decode("a%2Fb+c").as_deref(), Some("a/b c"));
        assert_eq!(decode("bad%2"), None);
        assert_eq!(decode("bad%zz"), None);
    }

    #[test]
    fn the_state_is_read_from_the_authorise_url() {
        assert_eq!(
            state_of("https://id.example.test/authorize?client_id=c&state=s%2D1#x").as_deref(),
            Some("s-1")
        );
        assert_eq!(
            state_of("https://id.example.test/authorize?client_id=c"),
            None
        );
    }
}
