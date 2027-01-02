//! `mintswarm-runner tool fact append [--json TEXT] | mintswarm-runner tool fact --worktree DIR end
//! --run ID --outcome PATH | mintswarm-runner tool fact --worktree DIR sweep --repo OWNER/NAME
//! --base COMMIT [--since DATE] | mintswarm-runner tool fact --worktree DIR backfill --repo
//! OWNER/NAME --base COMMIT --since DATE [--transcripts DIR ...] [--jobs DIR ...] [--rounds DIR
//! ...] [--github --work-branch BRANCH]`: `append` appends one fact to the fact journal and prints
//! its id; `end`, in [`end`], writes a stage run's spans from its transcript; `sweep`, in
//! [`sweep`], writes reconstructed stage runs for the transcripts of runs with no end;
//! `backfill`, in [`backfill`], writes reconstructed stage runs and judges' scores from backed-up
//! transcripts, job records and kept rounds, and, with `--github`, the facts of the GitHub
//! trail.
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
//! [`dispatch`] runs `tool fact end` through [`end`], the writer of a stage run's spans; `tool
//! fact sweep` through [`sweep`], the fact sweep; `tool fact backfill` through [`backfill`], the
//! fact backfill; `tool fact request` and `tool fact decision` through [`decision`], the writers of a decision's
//! request, its wait, the decision taken and the human wait span; `tool fact root` and `tool fact
//! append --repo --issue --base` through [`root`], which read the issue from GitHub; and every
//! other command line through [`run`]. Every writer appends through [`journal::append`], most
//! through [`write`]. Only `root`, `append --repo`, `sweep` and `backfill` read `MSW_TOKEN`, and
//! only `backfill --github` the App configs.
//!
//! `end`, `sweep`, `backfill`, `root` and `append --repo` work on a job's checkout: they require
//! `--worktree DIR` before the subcommand, whose repository holds the base commit and whose
//! config `end`, `sweep` and `backfill` read.
//! `request`, `decision` and plain `append` only write the journal, and refuse it.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{self, Fact};
use mintswarm_proto::otlp::{self, Origin};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::Value;

use serde::de::DeserializeOwned;

use crate::journal::{self, JournalError};
use crate::tool::run_gates::Env;

pub mod backfill;
pub mod decision;
pub mod end;
mod github;
pub mod item;
pub mod root;
pub mod sweep;

/// The usage line, printed for wrong arguments to `append` and for an unknown subcommand; it
/// lists every subcommand, as `main.rs` does.
pub const USAGE: &str = "usage: mintswarm-runner tool fact append [--json TEXT] | \
                         mintswarm-runner tool fact --worktree DIR append --repo OWNER/NAME --issue N --base COMMIT [--json TEXT] | \
                         mintswarm-runner tool fact --worktree DIR end --run ID --outcome PATH | \
                         mintswarm-runner tool fact --worktree DIR sweep --repo OWNER/NAME --base COMMIT [--since DATE] | \
                         mintswarm-runner tool fact --worktree DIR backfill --repo OWNER/NAME --base COMMIT --since DATE [--transcripts DIR ...] [--jobs DIR ...] [--rounds DIR ...] [--github --work-branch BRANCH] | \
                         mintswarm-runner tool fact request ... | \
                         mintswarm-runner tool fact decision ... | \
                         mintswarm-runner tool fact --worktree DIR root ...";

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

/// What `tool fact` reads from its environment: what `end` reads, the job's checkout, and the
/// environment and API the tracker-reading subcommands use.
pub struct Context<'a> {
    /// What `tool fact end` reads; its journal serves every subcommand.
    pub end: end::Context,
    /// The job's checkout `--worktree` names: required by `end`, `sweep`, `backfill`, `root` and
    /// `append --repo`, refused by the others.
    pub worktree: Option<PathBuf>,
    /// The environment, read for `MSW_TOKEN` by `root`, `append --repo`, `sweep` and `backfill`
    /// only.
    pub env: Env<'a>,
    /// The GitHub API `root`, `append --repo`, `sweep` and `backfill` read from.
    pub api_base: &'a str,
}

/// Runs `tool fact` on `argv`, the arguments after `tool fact`: `end ...` through [`end::run`],
/// `sweep ...` through [`sweep::sweep`], `backfill ...` through [`backfill::backfill`],
/// `request ...` and `decision ...` through [`decision`], `root ...` and `append` with `--repo`
/// through [`root`], anything else through [`run`] with `stdin` and the context's journal.
pub fn dispatch(
    argv: &[OsString],
    stdin: &mut impl Read,
    context: Context<'_>,
    origin: &Origin,
    clock: impl Fn() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let journal = &context.end.journal;
    let worktree = context.worktree.as_deref();
    let subcommand = match argv.split_first() {
        Some((command, rest)) if command == "append" && rest.iter().any(|a| a == "--repo") => {
            "append --repo"
        }
        Some((command, _)) => command.to_str().unwrap_or_default(),
        None => "",
    };
    let checkout = matches!(
        subcommand,
        "end" | "sweep" | "backfill" | "root" | "append --repo"
    );
    let refusal = match (worktree, checkout) {
        (None, true) => Some(format!(
            "fact {subcommand} works on the job's checkout and needs --worktree DIR"
        )),
        (Some(_), false) => Some(format!(
            "fact {} opens no checkout and takes no --worktree",
            if subcommand.is_empty() {
                "append"
            } else {
                subcommand
            }
        )),
        _ => None,
    };
    if let Some(message) = refusal {
        let message = format!("{message}; {USAGE}");
        let _ = writeln!(stderr, "fact: {message}");
        return Err(Unusable::new(message));
    }
    let tracker = |worktree| root::Tracker {
        worktree,
        env: context.env,
        api_base: context.api_base,
    };
    match (argv.split_first(), worktree) {
        (Some((command, rest)), Some(worktree)) if command == "end" => {
            end::run(rest, &context.end, worktree, origin, clock, stdout, stderr)
        }
        (Some((command, rest)), Some(worktree)) if command == "sweep" => sweep::sweep(
            rest,
            &context.end,
            tracker(worktree),
            origin,
            clock,
            stdout,
            stderr,
        ),
        (Some((command, rest)), Some(worktree)) if command == "backfill" => backfill::backfill(
            rest,
            &context.end,
            tracker(worktree),
            origin,
            clock,
            stdout,
            stderr,
        ),
        (Some((command, rest)), _) if command == "request" => {
            decision::request(rest, journal, origin, clock, stdout, stderr)
        }
        (Some((command, rest)), _) if command == "decision" => {
            decision::decision(rest, journal, origin, clock, stdout, stderr)
        }
        (Some((command, rest)), Some(worktree)) if command == "root" => root::root(
            rest,
            journal,
            tracker(worktree),
            origin,
            clock,
            stdout,
            stderr,
        ),
        (Some((command, rest)), Some(worktree)) if command == "append" => root::append_issue(
            rest,
            stdin,
            journal,
            tracker(worktree),
            origin,
            clock,
            stdout,
            stderr,
        ),
        _ => {
            let journal = match journal {
                Ok(dir) => Ok(dir.clone()),
                Err(_) => journal::directory(None, None),
            };
            run(argv, stdin, journal, origin, clock, stdout, stderr)
        }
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
    let fact = checked(&value)?;
    let dir = journal.map_err(|e| Unusable::new(e.to_string()))?;
    write(&fact, &dir, origin, clock)
}

/// `value` deserialised as a [`Fact`], or a refusal naming the member [`facts::refusal`] names,
/// `$` for the value as a whole.
pub(crate) fn checked(value: &Value) -> Result<Fact, Unusable> {
    serde_json::from_value(value.clone()).map_err(|e| {
        let refusal = facts::refusal(value).unwrap_or(facts::Refusal {
            path: "$".to_owned(),
            detail: e.to_string(),
        });
        Unusable::new(format!("{}: {}", refusal.path, refusal.detail))
    })
}

/// Encodes `fact` with `origin`, appends it to the journal `dir` through [`journal::append`],
/// reading `clock` under the lock, and returns its id: a log's fact id, a span's span id.
pub fn write(
    fact: &Fact,
    dir: &Path,
    origin: &Origin,
    clock: impl FnOnce() -> SystemTime,
) -> Result<String, Unusable> {
    let line = otlp::encode_line(fact, origin)
        .map_err(|e| Unusable::new(format!("cannot encode the fact: {e}")))?;
    journal::append(dir, &line, clock).map_err(|e| Unusable::new(e.to_string()))?;
    Ok(match fact.fact_id() {
        Some(id) => id.to_string(),
        None => fact.span_id().to_string(),
    })
}

/// Writes each of `facts` in order through [`write`], once every one encodes; their ids.
pub(crate) fn write_all(
    facts: &[Fact],
    dir: &Path,
    origin: &Origin,
    clock: &impl Fn() -> SystemTime,
) -> Result<Vec<String>, Stopped> {
    for fact in facts {
        otlp::encode_line(fact, origin)
            .map_err(|e| Unusable::new(format!("cannot encode the fact: {e}")))?;
    }
    facts
        .iter()
        .map(|fact| write(fact, dir, origin, clock).map_err(Stopped::from))
        .collect()
}

/// Why a subcommand wrote nothing more: input it cannot use, exit 2, or no fact for the item,
/// exit 1.
#[derive(Debug)]
pub(crate) enum Stopped {
    Unusable(Unusable),
    Hit(String),
}

impl From<Unusable> for Stopped {
    fn from(unusable: Unusable) -> Self {
        Stopped::Unusable(unusable)
    }
}

/// The outcome of a subcommand's `result`: its lines on stdout, or one `<name>: ` line on stderr.
pub(crate) fn finish(
    name: &str,
    result: Result<Vec<String>, Stopped>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match result {
        Ok(lines) => {
            for line in lines {
                let _ = writeln!(stdout, "{line}");
            }
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(Stopped::Hit(message)) => {
            let _ = writeln!(stderr, "{name}: {message}");
            Ok(Verdict::Hit)
        }
        Err(Stopped::Unusable(unusable)) => {
            let _ = writeln!(stderr, "{name}: {unusable}");
            Err(unusable)
        }
    }
}

/// `text` as the catalogue value of type `T`, or a refusal naming `flag`.
pub(crate) fn parse_value<T: DeserializeOwned>(flag: &str, text: &str) -> Result<T, Unusable> {
    serde_json::from_value(Value::from(text))
        .map_err(|_| Unusable::new(format!("{flag}: {text:?} is not a catalogue value")))
}

/// A positive decimal issue or PR number.
pub(crate) fn issue_number(text: &str) -> Result<u64, Unusable> {
    text.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && !text.starts_with('+') && !text.starts_with('0'))
        .ok_or_else(|| {
            Unusable::new(format!(
                "--issue must be a positive decimal integer: {text:?}"
            ))
        })
}

/// `time` in Unix nanoseconds.
pub(crate) fn now_nanos(time: SystemTime) -> Result<u64, Unusable> {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_nanos()).ok())
        .ok_or_else(|| Unusable::new("the clock reads before the Unix epoch"))
}

/// Every fact of the item `key` in the journal `dir`, oldest day first and in line order within
/// a day; each skipped part is one `<name>: <path>: skipped <reason>` line on `stderr`.
pub(crate) fn item_facts(
    dir: &Path,
    key: &ItemKey,
    name: &str,
    stderr: &mut impl Write,
) -> Result<Vec<Fact>, Unusable> {
    let mut days = Vec::new();
    for day in otlp::journal::read(dir).map_err(|e| Unusable::new(e.to_string()))? {
        let day = day.map_err(|e| Unusable::new(e.to_string()))?;
        for skipped in &day.skipped {
            let _ = writeln!(
                stderr,
                "{name}: {}: skipped {}",
                skipped.path.display(),
                skipped.reason
            );
        }
        days.push(day.into_facts());
    }
    Ok(days
        .into_iter()
        .rev()
        .flatten()
        .filter(|fact| fact.item().key() == key)
        .collect())
}

/// The flags of a subcommand: each valued, each given once unless it may repeat.
#[derive(Debug)]
pub(crate) struct Flags {
    values: Vec<(String, String)>,
}

impl Flags {
    /// `argv` read as `required` and `optional` flags, each followed by its value; only the
    /// flags in `repeated` may be given more than once.
    pub(crate) fn parse(
        argv: &[OsString],
        required: &[&str],
        optional: &[&str],
        repeated: &[&str],
        usage: &str,
    ) -> Result<Flags, Unusable> {
        let refuse = |why: String| Unusable::new(format!("{why}; {usage}"));
        let mut values: Vec<(String, String)> = Vec::new();
        let mut rest = argv.iter();
        while let Some(flag) = rest.next() {
            let flag = flag
                .to_str()
                .ok_or_else(|| refuse("arguments must be UTF-8".to_owned()))?;
            if !required.contains(&flag) && !optional.contains(&flag) {
                return Err(refuse(format!("unknown argument {flag:?}")));
            }
            if !repeated.contains(&flag) && values.iter().any(|(known, _)| known == flag) {
                return Err(refuse(format!("{flag} given twice")));
            }
            let value = rest
                .next()
                .and_then(|value| value.to_str())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| refuse(format!("{flag} needs a value")))?;
            values.push((flag.to_owned(), value.to_owned()));
        }
        if let Some(missing) = required
            .iter()
            .find(|flag| !values.iter().any(|(known, _)| known == *flag))
        {
            return Err(refuse(format!("missing {missing}")));
        }
        Ok(Flags { values })
    }

    /// The value of `flag`, the first when it repeats.
    pub(crate) fn get(&self, flag: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(known, _)| known == flag)
            .map(|(_, value)| value.as_str())
    }

    /// Every value of `flag`, in order.
    pub(crate) fn all(&self, flag: &str) -> Vec<&str> {
        self.values
            .iter()
            .filter(|(known, _)| known == flag)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    /// The value of a required flag, which [`Flags::parse`] checked.
    pub(crate) fn required(&self, flag: &str) -> &str {
        self.get(flag).unwrap_or_default()
    }
}
