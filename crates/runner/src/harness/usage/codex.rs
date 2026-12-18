//! Codex: its login status and the three messages that ask `codex app-server` for the rate
//! limits.
//!
//! The messages are constants, and no other method is named here: the app server has one that
//! spends a credit, and others that open a thread.

use std::time::{Duration, SystemTime};

use mintswarm_proto::prost_types::Timestamp;
use serde_json::Value;

use super::{Exit, LoginClass, Outcome, Raw, Row, read_rows};

/// The variables that give Codex a key or an endpoint. `OPENAI_API_KEY` is not among them, since
/// people export it for other tools; the child never gets it.
pub(super) const VARIABLES: [&str; 2] = ["CODEX_API_KEY", "OPENAI_BASE_URL"];

/// The arguments that ask for the login status.
pub(super) const STATUS: &[&str] = &["login", "status"];

/// The arguments that start the app server on its standard input and output.
pub(super) const SERVER: &[&str] = &["app-server"];

/// The first message, with the id 0.
const INITIALIZE: &str = concat!(
    r#"{"id":0,"method":"initialize","params":{"clientInfo":{"name":"mintswarm-runner","version":""#,
    env!("CARGO_PKG_VERSION"),
    r#""}}}"#
);

/// The messages after the answer to the first; the question has the id 1.
const ASK: &[&str] = &[
    r#"{"method":"initialized"}"#,
    r#"{"id":1,"method":"account/rateLimits/read"}"#,
];

/// The last second a protobuf timestamp can hold, at the end of the year 9999.
const LAST_SECOND: f64 = 253_402_300_799.0;

/// The login `codex login status` tells on either stream; `None` when it tells none.
pub(super) fn login(raw: &Raw, status: Option<i32>) -> Option<LoginClass> {
    let text = [&raw.stdout, &raw.stderr]
        .map(|stream| String::from_utf8_lossy(stream).to_lowercase())
        .join("\n");
    if text.contains("not logged in") {
        return Some(LoginClass::LoggedOut);
    }
    let line = text.lines().find(|line| line.contains("logged in"))?;
    if line.contains("api key") {
        Some(LoginClass::Other)
    } else if line.contains("chatgpt") && status == Some(0) {
        Some(LoginClass::Subscription)
    } else {
        None
    }
}

/// What to do after a line of the app server.
pub(super) enum Step {
    /// Read on.
    Wait,
    /// Send these messages.
    Say(&'static [&'static str]),
    /// Nothing more is to be said.
    Done,
}

/// The exchange with the app server.
#[derive(Default)]
pub(super) struct Conversation {
    asked: bool,
    /// Whether the app server answered the opening message with an error.
    refused: bool,
    /// The answer to the question, with its `result` or its `error`.
    answer: Option<Value>,
}

impl Conversation {
    /// What is said first.
    pub(super) fn opening(&self) -> &'static [&'static str] {
        &[INITIALIZE]
    }

    /// Takes a line of the app server. Its notifications and its own questions name a method and
    /// are passed over.
    pub(super) fn hear(&mut self, line: &[u8]) -> Step {
        let Ok(message) = serde_json::from_slice::<Value>(line) else {
            return Step::Wait;
        };
        if message.get("method").is_some() {
            return Step::Wait;
        }
        match message["id"].as_u64() {
            Some(0) if !self.asked => {
                if message.get("error").is_some_and(|error| !error.is_null()) {
                    self.refused = true;
                    return Step::Done;
                }
                self.asked = true;
                Step::Say(ASK)
            }
            Some(1) if self.asked => {
                self.answer = Some(message);
                Step::Done
            }
            _ => Step::Wait,
        }
    }

    /// What came of the exchange, whose run ended with `exit`.
    pub(super) fn outcome(&self, exit: Exit) -> Outcome {
        if self.refused && exit != Exit::Stopped {
            return Outcome::NotOpened;
        }
        let Some(answer) = self.answer.as_ref().filter(|_| exit != Exit::Stopped) else {
            return Outcome::Ended(exit);
        };
        if answer.get("error").is_some_and(|error| !error.is_null()) {
            return Outcome::Refused;
        }
        // The answer's `rateLimitsByLimitId` is not read: the recording holds the same two windows
        // there, under one id.
        let Some(limits) = answer["result"]["rateLimits"].as_object() else {
            return Outcome::NoReport;
        };
        let windows = ["primary", "secondary"].map(|slot| Some((slot, limits.get(slot)?)));
        if windows.iter().all(Option::is_none) {
            return Outcome::NoReport;
        }
        let rows = windows
            .into_iter()
            .flatten()
            .filter(|(_, window)| !window.is_null())
            .map(|(slot, window)| row(slot, window))
            .collect();
        read_rows(rows, SystemTime::now())
    }
}

/// The window in `slot`, named after its length when it has one.
fn row(slot: &str, window: &Value) -> Row {
    let name = match window["windowDurationMins"].as_u64() {
        Some(300) => "five_hour".to_owned(),
        Some(10080) => "seven_day".to_owned(),
        Some(minutes @ 1..) => format!("{minutes}_minutes"),
        _ => slot.to_owned(),
    };
    Row {
        name: Some(name),
        used_percent: window["usedPercent"].as_f64(),
        resets_at: window["resetsAt"]
            .as_f64()
            .filter(|seconds| (1.0..=LAST_SECOND).contains(seconds))
            .map(|seconds| {
                Timestamp::from(SystemTime::UNIX_EPOCH + Duration::from_secs_f64(seconds))
            }),
    }
}
