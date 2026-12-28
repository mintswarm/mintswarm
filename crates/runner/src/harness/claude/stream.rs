//! The reader of Claude Code's stream-json output.
//!
//! Each line is read as a JSON value, and only the fields the adapter uses are taken, so a field
//! or an event kind a newer CLI adds never fails the read:
//!
//! - `system/init` gives the session id and the CLI version;
//! - `rate_limit_event` gives the rate-limit signal, the last one kept: its status, its limit
//!   type and `resetsAt` in Unix seconds, 0 or absent meaning no reset time, throttled when the
//!   status is `rejected`;
//! - `result` gives the final reply, absent on the error subtypes and when `is_error` is true,
//!   the terminal reason, and the usage from the result's own `usage` and `total_cost_usd`, never
//!   a sum of the message usages;
//! - `assistant` is read and gives nothing; any other kind, and a line that is not JSON, is
//!   counted in `other_events`.
//!
//! The outcome: subtype `success` without `is_error` succeeded. Otherwise, a success with an
//! error included, a throttled rate limit is throttled, `error_during_execution` with terminal
//! reason `aborted_streaming` is cancelled, and anything else, a missing result included, failed.

use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::Value;

use crate::harness::adapter::{RateLimit, StreamReader, Transcript, Usage};

/// The status of a rate-limit signal that stopped the run.
pub const REJECTED: &str = "rejected";

/// The result subtype of a run that finished.
pub const SUCCESS: &str = "success";

/// The result subtype of a run that ended early.
pub const ERROR_DURING_EXECUTION: &str = "error_during_execution";

/// The terminal reason of an interrupted run.
pub const ABORTED_STREAMING: &str = "aborted_streaming";

/// Reads one run's stream-json lines.
#[derive(Debug, Default)]
pub struct ClaudeReader {
    session_id: Option<String>,
    version: Option<String>,
    final_reply: Option<String>,
    usage: Option<Usage>,
    rate_limit: Option<RateLimit>,
    subtype: Option<String>,
    is_error: bool,
    terminal_reason: Option<String>,
    other_events: usize,
}

impl ClaudeReader {
    /// A reader that has read nothing.
    pub fn new() -> ClaudeReader {
        ClaudeReader::default()
    }

    fn init(&mut self, event: &Value) {
        self.session_id = text(event, "session_id").or(self.session_id.take());
        self.version = text(event, "claude_code_version").or(self.version.take());
    }

    fn rate_limit(&mut self, event: &Value) {
        let Some(info) = event.get("rate_limit_info") else {
            self.other_events += 1;
            return;
        };
        let status = text(info, "status").unwrap_or_default();
        let resets_at = info
            .get("resetsAt")
            .and_then(Value::as_u64)
            .filter(|seconds| *seconds != 0)
            .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds));
        self.rate_limit = Some(RateLimit {
            throttled: status == REJECTED,
            status,
            limit_type: text(info, "rateLimitType"),
            resets_at,
        });
    }

    fn result(&mut self, event: &Value) {
        self.subtype = text(event, "subtype");
        self.is_error = event.get("is_error").and_then(Value::as_bool) == Some(true);
        self.final_reply = text(event, "result").filter(|_| !self.is_error);
        self.terminal_reason = text(event, "terminal_reason");
        if self.session_id.is_none() {
            self.session_id = text(event, "session_id");
        }
        self.usage = event.get("usage").map(|usage| {
            let count = |key: &str| usage.get(key).and_then(Value::as_u64).unwrap_or(0);
            let cache_read = count("cache_read_input_tokens");
            let cache_creation = count("cache_creation_input_tokens");
            Usage {
                tokens: Tokens {
                    input: count("input_tokens") + cache_read + cache_creation,
                    output: count("output_tokens"),
                    cache_read,
                    cache_creation,
                },
                cost_usd: event
                    .get("total_cost_usd")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            }
        });
    }

    fn outcome(&self) -> AttemptOutcomeKind {
        let throttled = self
            .rate_limit
            .as_ref()
            .is_some_and(|limit| limit.throttled);
        match self.subtype.as_deref() {
            Some(SUCCESS) if !self.is_error => AttemptOutcomeKind::Succeeded,
            _ if throttled => AttemptOutcomeKind::Throttled,
            Some(ERROR_DURING_EXECUTION)
                if self.terminal_reason.as_deref() == Some(ABORTED_STREAMING) =>
            {
                AttemptOutcomeKind::Cancelled
            }
            _ => AttemptOutcomeKind::Failed,
        }
    }
}

impl StreamReader for ClaudeReader {
    fn line(&mut self, line: &str) {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            self.other_events += 1;
            return;
        };
        match (
            event.get("type").and_then(Value::as_str),
            event.get("subtype").and_then(Value::as_str),
        ) {
            (Some("system"), Some("init")) => self.init(&event),
            (Some("rate_limit_event"), _) => self.rate_limit(&event),
            (Some("result"), _) => self.result(&event),
            (Some("assistant"), _) => {}
            _ => self.other_events += 1,
        }
    }

    fn finish(self: Box<Self>) -> Transcript {
        let outcome = self.outcome();
        Transcript {
            session_id: self.session_id,
            version: self.version,
            final_reply: self.final_reply,
            usage: self.usage,
            rate_limit: self.rate_limit,
            outcome,
            terminal_reason: self.terminal_reason,
            other_events: self.other_events,
        }
    }
}

/// The string at `key` of `value`, if it is one.
fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}
