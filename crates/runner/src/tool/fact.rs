//! `mintswarm-runner tool fact append [--json TEXT] | mintswarm-runner tool fact end --run ID
//! --outcome PATH`: `append` appends one fact to the fact journal and prints its id; `end`, in
//! [`end`], writes a stage run's spans from its transcript.
//!
//! The rest of this page describes `append`.
//!
//! The fact is read as JSON from `--json`, or without it from the whole of stdin. It is
//! deserialised into [`Fact`], which is the whole validation: the types
//! `api/schemas/fact.schema.json` is generated from. The tool encodes it with
//! [`otlp::encode_line`] and the runner's [`origin`], appends the line through
//! [`journal::append`] and prints the fact id of a log, or the span id of a span, with a newline.
//! It exits 0.
//!
//! Wrong arguments, text that is not one JSON value, a fact that does not deserialise, one that
//! does not encode, and a journal that cannot be resolved or written, are one `fact append: `
//! line on stderr, exit 2 and nothing on stdout. A refused fact's line is `fact append: <path>:
//! <detail>`, the path the member [`facts::refusal`] names, or `$` for the text as a whole.
//! Nothing is written to the journal before the line is encoded, and every refusal leaves the
//! journal as it was, except a failed `fsync` of the day file: the whole line is written by then
//! and may remain, so a retry may write it twice, which deduplication on read absorbs.
//!
//! [`dispatch`] runs `tool fact end` through [`end`], the writer of a stage run's spans, and
//! every other command line through [`run`].

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::SystemTime;

use mintswarm_domain::facts::{self, Fact};
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::Value;

use crate::journal::{self, JournalError};

pub mod end;

/// The usage line, printed for wrong arguments to `append` and for an unknown subcommand; it
/// lists both subcommands, as `main.rs` does.
pub const USAGE: &str = "usage: mintswarm-runner tool fact append [--json TEXT] | \
                         mintswarm-runner tool fact end --run ID --outcome PATH";

/// The `service.name` of the facts the runner writes.
pub const SERVICE_NAME: &str = "mintswarm-runner";

/// The runner process as a writer: its name and version, a fresh UUIDv7 as its instance id,
/// and the machine's `uname` node name.
pub fn origin() -> Origin {
    Origin {
        service_name: SERVICE_NAME.to_owned(),
        service_version: env!("CARGO_PKG_VERSION").to_owned(),
        instance_id: uuid::Uuid::now_v7().to_string(),
        host_name: rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned(),
    }
}

/// Runs `tool fact` on `argv`, the arguments after `tool fact`: `end ...` through [`end::run`]
/// with `context`, anything else through [`run`] with `stdin` and the context's journal.
pub fn dispatch(
    argv: &[OsString],
    stdin: &mut impl Read,
    context: end::Context,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match argv.split_first() {
        Some((command, rest)) if command == "end" => {
            end::run(rest, &context, origin, clock, stdout, stderr)
        }
        _ => run(argv, stdin, context.journal, origin, clock, stdout, stderr),
    }
}

/// Runs the tool on `argv`, the arguments after `tool fact` exactly as given. `stdin` is read
/// only without `--json`; `journal` is the directory [`journal::directory`] resolved; `origin`
/// writes the line and `clock` is read under the journal's lock. Failures to write either
/// stream are ignored.
pub fn run(
    argv: &[OsString],
    stdin: &mut impl Read,
    journal: Result<PathBuf, JournalError>,
    origin: &Origin,
    clock: impl FnOnce() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match append(argv, stdin, journal, origin, clock) {
        Ok(id) => {
            let _ = writeln!(stdout, "{id}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "fact append: {unusable}");
            Err(unusable)
        }
    }
}

/// The id a run prints.
fn append(
    argv: &[OsString],
    stdin: &mut impl Read,
    journal: Result<PathBuf, JournalError>,
    origin: &Origin,
    clock: impl FnOnce() -> SystemTime,
) -> Result<String, Unusable> {
    let text = match argv {
        [command] if command == "append" => {
            let mut text = String::new();
            stdin
                .read_to_string(&mut text)
                .map_err(|e| Unusable::new(format!("$: cannot read stdin: {e}")))?;
            text
        }
        [command, flag, json] if command == "append" && flag == "--json" => json
            .to_str()
            .ok_or_else(|| Unusable::new("$: --json is not UTF-8"))?
            .to_owned(),
        _ => return Err(Unusable::new(USAGE)),
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| Unusable::new(format!("$: not one JSON value: {e}")))?;
    let fact: Fact = serde_json::from_value(value.clone()).map_err(|e| {
        let refusal = facts::refusal(&value).unwrap_or(facts::Refusal {
            path: "$".to_owned(),
            detail: e.to_string(),
        });
        Unusable::new(format!("{}: {}", refusal.path, refusal.detail))
    })?;
    let line = otlp::encode_line(&fact, origin)
        .map_err(|e| Unusable::new(format!("cannot encode the fact: {e}")))?;
    let dir = journal.map_err(|e| Unusable::new(e.to_string()))?;
    journal::append(&dir, &line, clock).map_err(|e| Unusable::new(e.to_string()))?;
    Ok(match fact.fact_id() {
        Some(id) => id.to_string(),
        None => fact.span_id().to_string(),
    })
}
