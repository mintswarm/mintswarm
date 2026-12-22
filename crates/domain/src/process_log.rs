//! The process's log of warnings: each `tracing` event at warn or error, of any target, is one
//! JSON line on stderr. Lower levels and spans are not written.
//!
//! Only `main` calls [`install`], never library code: the subscriber is the whole process's, and
//! tests install subscribers of their own.
//!
//! No code of a crate whose `main` installs the log, `mintswarm-server` and `mintswarm-runner`, may
//! hold the stderr lock (`stderr().lock()`): an event raised on another thread would block until
//! the lock is dropped. Each crate's `clippy.toml` refuses it.

use std::fmt;
use std::io::Write;
use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Map, Number, Value};
use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

use crate::time::format_rfc3339_utc;

/// Installs the subscriber that writes each event's line to stderr.
///
/// # Panics
///
/// When the process already has a global subscriber.
pub fn install() {
    tracing::subscriber::set_global_default(ProcessLog::new(to_stderr))
        .expect("main installs the only global subscriber, once");
}

/// Writes `line` and its line break to stderr in one call, so that no other line splits it. A
/// failed write is ignored: a closed stderr must not end a command.
fn to_stderr(line: &str) {
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

/// A `tracing` subscriber that gives its sink each event at warn or error as one compact JSON
/// line without its line break: `at` in RFC 3339 UTC, `level`, `target`, `message` and the
/// event's own fields.
///
/// A number or a boolean stays one; any other value is text. A field named `at`, `level` or
/// `target` is written as `field_at`, `field_level` or `field_target`.
#[derive(Debug)]
pub struct ProcessLog<W> {
    sink: W,
}

impl<W: Fn(&str) + Send + Sync + 'static> ProcessLog<W> {
    /// The subscriber writing to `sink`.
    pub fn new(sink: W) -> Self {
        Self { sink }
    }
}

#[derive(Serialize)]
struct Line<'a> {
    at: String,
    level: &'a str,
    target: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<Value>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

/// An event's fields, its message included, as JSON values.
#[derive(Default)]
struct Fields(Map<String, Value>);

impl Fields {
    fn put(&mut self, field: &Field, value: Value) {
        let name = match field.name() {
            name @ ("at" | "level" | "target") => format!("field_{name}"),
            name => name.to_owned(),
        };
        self.0.insert(name, value);
    }
}

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.put(field, Value::String(format!("{value:?}")));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.put(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.put(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.put(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.put(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        // JSON has no number for an infinity or a NaN.
        let value =
            Number::from_f64(value).map_or_else(|| Value::String(value.to_string()), Value::Number);
        self.put(field, value);
    }
}

impl<W: Fn(&str) + Send + Sync + 'static> Subscriber for ProcessLog<W> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() <= Level::WARN
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::WARN)
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let metadata = event.metadata();
        let mut fields = Fields::default();
        event.record(&mut fields);
        let line = Line {
            at: format_rfc3339_utc(SystemTime::now()),
            level: metadata.level().as_str(),
            target: metadata.target(),
            message: fields.0.remove("message"),
            fields: fields.0,
        };
        // Serialising text, numbers and booleans under string keys cannot fail.
        if let Ok(line) = serde_json::to_string(&line) {
            (self.sink)(&line);
        }
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}
