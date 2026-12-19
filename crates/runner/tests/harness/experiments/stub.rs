//! The scripted model: an HTTP server on the container's loopback that answers each request of a
//! harness with the script's next reply, and keeps every request. It sends only tool calls of the
//! fixed lists in `claude.rs` and `codex.rs`, and refuses any credential but the run's dummy.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Response, StatusCode, header};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::runtime::Runtime;

use crate::{Outcome, anthropic, responses};

/// One call of a source's fixed list: its id there, the tool, and the input as JSON. `{run}`
/// stands for the session's directory, and `{id}` for the id that the last tool result names, in
/// `{number}` as a number.
pub type Listed = (&'static str, &'static str, &'static str);

/// One tool call the model makes.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// Its id in the conversation, which names the listed call.
    pub id: String,
    pub tool: String,
    pub input: Value,
}

impl Call {
    /// The call that `listed` holds under `id`, or an error: the stub sends nothing else.
    pub fn listed(list: &[Listed], id: &str, run: &str) -> Outcome<Call> {
        let found = list.iter().find(|(name, ..)| *name == id);
        let (_, tool, input) = found.ok_or_else(|| format!("no listed tool call {id}"))?;
        let mut input = match serde_json::from_str(input) {
            Ok(input @ Value::Object(_)) => input,
            _ => json!(input),
        };
        fill(&mut input, "{run}", run);
        Ok(Call {
            id: Call::id_of(id),
            tool: (*tool).to_owned(),
            input,
        })
    }
}

impl Call {
    /// The conversation's id of the listed call `id`.
    pub fn id_of(id: &str) -> String {
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
        format!("call_{}", id.chars().map(plain).collect::<String>())
    }
}

/// Puts `text` in place of `placeholder` in every string of `value`.
fn fill(value: &mut Value, placeholder: &str, text: &str) {
    match value {
        Value::String(held) if held == "{number}" && placeholder == "{id}" => {
            *value = json!(text.parse::<u64>().unwrap_or(0));
        }
        Value::String(held) => *held = held.replace(placeholder, text),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| fill(item, placeholder, text)),
        Value::Object(fields) => {
            let fields = fields.values_mut();
            fields.for_each(|field| fill(field, placeholder, text));
        }
        _ => {}
    }
}

/// One reply of the model: the tool calls it makes at once, or plain text when there is none.
pub type Reply = Vec<Call>;

/// A request a harness made.
#[derive(Debug, Clone)]
pub struct Received {
    pub body: Value,
    /// Whether it took a reply from the script: a request that offers tools.
    pub scripted: bool,
    /// Whether it held the dummy credential.
    pub credential: bool,
}

impl Received {
    /// Whether the request's text holds `needle`.
    pub fn holds(&self, needle: &str) -> bool {
        // A marker holds no character that JSON escapes.
        self.body.to_string().contains(needle)
    }
}

#[derive(Debug, Default)]
struct Shared {
    script: VecDeque<Reply>,
    received: Vec<Received>,
    /// The headers that held another credential than the dummy, by name.
    foreign: Vec<String>,
    dummy: String,
}

/// A running stub.
pub struct Stub {
    runtime: Option<Runtime>,
    shared: Arc<Mutex<Shared>>,
    pub address: String,
}

/// What the text of a reply without a tool call is.
pub const FINISHED: &str = "stub-finished";

impl Stub {
    /// Starts a stub that plays `script` and takes only `dummy` as a credential.
    pub fn start(script: Vec<Reply>, dummy: &str) -> Outcome<Stub> {
        let shared = Arc::new(Mutex::new(Shared {
            script: script.into(),
            dummy: dummy.to_owned(),
            ..Shared::default()
        }));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let listener = runtime.block_on(TcpListener::bind("127.0.0.1:0"))?;
        let address = listener.local_addr()?.to_string();
        let router = axum::Router::new()
            .fallback(answer)
            .with_state(shared.clone());
        runtime.spawn(async move { axum::serve(listener, router).await });
        Ok(Stub {
            runtime: Some(runtime),
            shared,
            address,
        })
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The requests so far that took a reply from the script.
    pub fn scripted(&self) -> Vec<Received> {
        let mut received = self.shared().received.clone();
        received.retain(|request| request.scripted);
        received
    }

    /// Fails when a request held a credential other than the dummy. The text names the header.
    pub fn check_credentials(&self) -> Outcome<()> {
        match self.shared().foreign.as_slice() {
            [] => Ok(()),
            headers => Err(format!("a credential other than the dummy in {headers:?}").into()),
        }
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// The headers that carry a credential.
const CREDENTIALS: [&str; 3] = ["authorization", "x-api-key", "cookie"];

/// The credential headers of `headers` whose value is not `dummy`.
pub fn foreign_credentials(headers: &HeaderMap, dummy: &str) -> Vec<String> {
    let mut foreign = Vec::new();
    for name in CREDENTIALS {
        for value in headers.get_all(name) {
            let value = value.to_str().unwrap_or("");
            if value.strip_prefix("Bearer ").unwrap_or(value) != dummy {
                foreign.push(name.to_owned());
            }
        }
    }
    foreign
}

/// Whether the request offers the model tools. Codex puts them in an item of the input for some
/// models.
fn offers_tools(body: &Value) -> bool {
    let some = |tools: &Value| tools.as_array().is_some_and(|tools| !tools.is_empty());
    let mut input = body["input"].as_array().into_iter().flatten();
    some(&body["tools"]) || input.any(|item| some(&item["tools"]))
}

async fn answer(State(shared): State<Arc<Mutex<Shared>>>, request: Request) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_owned();
    let bytes = to_bytes(body, 64 << 20).await.unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let offers_tools = offers_tools(&body);
    let streams = path.ends_with("/v1/messages") || path.ends_with("/responses");
    let scripted = streams && offers_tools;

    let (reply, number) = {
        let mut shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
        let foreign = foreign_credentials(&parts.headers, &shared.dummy);
        if !foreign.is_empty() {
            shared.foreign.extend(foreign);
            return plain(
                StatusCode::UNAUTHORIZED,
                json!({ "error": "not the dummy" }),
            );
        }
        let mut reply = match scripted {
            true => shared.script.pop_front().unwrap_or_default(),
            false => Reply::new(),
        };
        if let Some(id) = anthropic::named_id(&body).or_else(|| responses::session_id(&body)) {
            reply
                .iter_mut()
                .for_each(|call| fill(&mut call.input, "{id}", &id));
        }
        shared.received.push(Received {
            body: body.clone(),
            scripted,
            credential: CREDENTIALS
                .iter()
                .any(|name| parts.headers.contains_key(*name)),
        });
        (reply, shared.received.len())
    };
    match path.as_str() {
        path if path.ends_with("/v1/messages") => events(anthropic::stream(&reply, number, &body)),
        path if path.ends_with("/responses") => events(responses::stream(&reply, number, &body)),
        path if path.ends_with("/count_tokens") => {
            plain(StatusCode::OK, json!({"input_tokens": 9}))
        }
        _ => plain(StatusCode::NOT_FOUND, json!({ "error": "not served" })),
    }
}

fn plain(status: StatusCode, body: Value) -> Response<Body> {
    reply(status, "application/json", body.to_string())
}

fn reply(status: StatusCode, kind: &str, body: String) -> Response<Body> {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    if let Ok(kind) = kind.parse() {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
}

/// `events` as a server-sent stream, each under its own type.
fn events(events: Vec<Value>) -> Response<Body> {
    let body = events.iter().map(|event| {
        let kind = event["type"].as_str().unwrap_or("message");
        format!("event: {kind}\ndata: {event}\n\n")
    });
    reply(StatusCode::OK, "text/event-stream", body.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &[Listed] = &[
        ("one", "Bash", r#"{"command":"ls {run}/work"}"#),
        ("patch", "apply_patch", "*** Begin Patch"),
    ];

    #[test]
    fn only_a_listed_call_is_made() {
        let call = Call::listed(LIST, "one", "/run/x").unwrap();
        let input = json!({ "command": "ls /run/x/work" });
        let expected = Call {
            id: "call_one".into(),
            tool: "Bash".into(),
            input,
        };
        assert_eq!(call, expected);
        assert_eq!(
            Call::listed(LIST, "patch", "").unwrap().input,
            "*** Begin Patch"
        );
        assert!(Call::listed(LIST, "two", "/run/x").is_err());
    }

    #[test]
    fn a_credential_other_than_the_dummy_is_named_by_its_header() {
        for name in CREDENTIALS {
            let mut headers = HeaderMap::new();
            headers.insert(name, "Bearer dummy".parse().unwrap());
            assert!(foreign_credentials(&headers, "dummy").is_empty(), "{name}");
            headers.insert(name, "Bearer secret-value".parse().unwrap());
            let foreign = foreign_credentials(&headers, "dummy");
            assert_eq!(foreign.len(), 1, "{name}");
            assert!(!foreign[0].contains("secret-value"));
        }
    }

    #[test]
    fn a_foreign_credential_fails_the_run() {
        let stub = Stub::start(Vec::new(), "dummy").unwrap();
        assert!(stub.check_credentials().is_ok());
        stub.shared().foreign.push("authorization".into());
        assert!(stub.check_credentials().is_err());
    }

    #[test]
    fn a_request_offers_tools_at_its_top_or_in_its_input() {
        assert!(offers_tools(&json!({ "tools": [{}] })));
        assert!(offers_tools(&json!({ "input": [{ "tools": [{}] }] })));
        assert!(!offers_tools(
            &json!({ "tools": [], "input": [{ "role": "user" }] })
        ));
    }
}
