//! A scripted HTTP responder on a local port, for tests of GitHub clients: it records each
//! request and answers from a script of replies, one per request. The github tests use it as a
//! support module, and other crates' tests reach it as `mintswarm_github::test_fixtures::responder`
//! behind the `test-fixtures` feature.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A request the responder received.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    /// Header names in lower case, with their values.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A scripted body, made when it is sent from the requests received by then, its own the last.
type Body = Box<dyn FnOnce(&[Request]) -> String + Send>;

/// A scripted reply: its status, extra response headers and body. Status [`DROP`] closes the
/// connection without an answer.
type Reply = (u16, Vec<(String, String)>, Body);

/// The scripted status that drops the connection after reading the request.
const DROP: u16 = 0;

/// An HTTP/1.1 responder on a local port that serves one connection at a time, records each
/// request and answers from a script of `(status, headers, body)` replies, one per request.
pub struct Responder {
    pub base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    script: Arc<Mutex<Vec<Reply>>>,
}

impl Responder {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("cannot bind the responder");
        let base = format!(
            "http://{}",
            listener.local_addr().expect("the responder has no address")
        );
        let requests = Arc::new(Mutex::new(Vec::new()));
        let script: Arc<Mutex<Vec<Reply>>> = Arc::new(Mutex::new(Vec::new()));
        let (recorded, replies) = (Arc::clone(&requests), Arc::clone(&script));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(request) = read_request(&mut stream).await else {
                    continue;
                };
                recorded.lock().expect("poisoned").push(request);
                let (status, headers, body) = {
                    let mut replies = replies.lock().expect("poisoned");
                    if replies.is_empty() {
                        (
                            500,
                            Vec::new(),
                            Box::new(|_: &[Request]| {
                                String::from("{\"message\":\"no reply scripted\"}")
                            }) as Body,
                        )
                    } else {
                        replies.remove(0)
                    }
                };
                let body = body(&recorded.lock().expect("poisoned"));
                if status == DROP {
                    drop(stream);
                    continue;
                }
                let mut response = format!("HTTP/1.1 {status} Scripted\r\n");
                for (name, value) in &headers {
                    response.push_str(&format!("{name}: {value}\r\n"));
                }
                if status == 304 {
                    // A 304 has no body and no length.
                    response.push_str("Connection: close\r\n\r\n");
                } else {
                    response.push_str(&format!(
                        "Content-Type: application/json\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    ));
                }
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            base,
            requests,
            script,
        }
    }

    /// Queues a reply with no extra headers.
    pub fn reply(&self, status: u16, body: impl Into<String>) {
        self.reply_with(status, &[], body);
    }

    /// Queues a reply whose body `body` makes when it is sent, from the requests received by then,
    /// the one it answers last: for a reply that repeats what a client sent.
    pub fn reply_from(
        &self,
        status: u16,
        body: impl FnOnce(&[Request]) -> String + Send + 'static,
    ) {
        self.script
            .lock()
            .expect("poisoned")
            .push((status, Vec::new(), Box::new(body)));
    }

    /// Queues a reply with extra response headers, such as `ETag` or `retry-after`.
    pub fn reply_with(&self, status: u16, headers: &[(&str, &str)], body: impl Into<String>) {
        let headers = headers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let body = body.into();
        self.script
            .lock()
            .expect("poisoned")
            .push((status, headers, Box::new(move |_| body)));
    }

    /// Queues a dropped connection: the request is read and the connection closed unanswered.
    pub fn drop_connection(&self) {
        self.reply(DROP, "");
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("poisoned").clone()
    }
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8(data[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let method = start.next()?.to_owned();
    let path = start.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}
