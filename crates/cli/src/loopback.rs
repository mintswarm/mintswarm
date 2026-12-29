//! The loopback listener of an oidc login's redirect (RFC 8252): a socket on `127.0.0.1` at a
//! port the system picks, whose URI `login` sends in `BeginLogin`.
//!
//! When the plane answers `redirect`, the issuer sends the browser back to
//! `http://127.0.0.1:<port>/callback` with the flow's `state` and a `code` or an `error`. The
//! listener answers each request on its own: another path is `404` and a `state` other than the
//! flow's is `400`, both ignored; an `error` with the flow's `state` ends the login, and the first
//! `code` with it gets a short page and completes it. Dropping the listener closes the socket.

use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, timeout, timeout_at};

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
        let deadline = Instant::now() + within;
        loop {
            let (stream, _) = match timeout_at(deadline, self.listener.accept()).await {
                Ok(Ok(accepted)) => accepted,
                Ok(Err(error)) => return Err(Wait::Failed(error)),
                Err(_) => return Err(Wait::TimedOut),
            };
            if let Some(callback) = answer(stream, state).await {
                return Ok(callback);
            }
        }
    }
}

/// Reads one request from `stream` and answers it: the callback when it carries `state` with a
/// `code` or an `error`, and `None` for anything else.
async fn answer(mut stream: TcpStream, state: &str) -> Option<Callback> {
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
    if parameter("state").as_deref() != Some(state) {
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
    use super::{decode, state_of};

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
