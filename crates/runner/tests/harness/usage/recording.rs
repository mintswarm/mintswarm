//! The steps of the example `record_usage`, which `usage_record.rs` runs against stand-in CLIs.
//!
//! The recorder asks each harness with the poll's own `login` and `report`, so a recording shows
//! what the poll sees. Raw output stays in memory. What is written is built up from it by
//! [`Sieve`]: field names and words from closed lists, percentages, window lengths, and reset
//! times that are replaced by fixed ones in 2030. [`check`] then reads the finished text again,
//! apart from the sieve, and a file is moved into place only when it passes.
//!
//! What is printed besides the files is made of fixed words, numbers, and the names and types of
//! the fields that were left out, each name only when it looks like a schema's.

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_runner::harness::usage::{Exit, LoginClass, Outcome, Run, Setup, login, report, run};
use serde_json::{Map, Value};

/// How long the app server's input stays open after its answer in the check of the MCP servers,
/// so that a server started in the background can leave its mark.
const LINGER: Duration = Duration::from_secs(5);

/// The name of the stand-in MCP server.
const STAND_IN: &str = "msw_stand_in";

/// The fields that hold further fields.
const OBJECTS: [&str; 11] = [
    "message",
    "usage",
    "usage_report",
    "rate_limits",
    "scope",
    "model",
    "surface",
    "result",
    "rateLimits",
    "primary",
    "secondary",
];

/// The fields that are kept when they are null.
const NULLABLE: [&str; 8] = [
    "scope",
    "model",
    "surface",
    "primary",
    "secondary",
    "resets_at",
    "resetsAt",
    "windowDurationMins",
];

/// The kinds of limit that are kept by name.
const KINDS: [&str; 3] = ["session", "weekly_all", "weekly_scoped"];

/// The model names that are kept.
const MODELS: [&str; 15] = [
    "Opus",
    "Sonnet",
    "Haiku",
    "Opus 4",
    "Opus 4.1",
    "Opus 4.5",
    "Opus 5",
    "Opus 5.5",
    "Sonnet 4",
    "Sonnet 4.5",
    "Sonnet 5",
    "Sonnet 5.5",
    "Haiku 4.5",
    "Haiku 5",
    "Haiku 5.5",
];

/// The words kept in a field, by the field's name.
const WORDS: [(&str, &[&str]); 6] = [
    ("type", &["system", "assistant", "result"]),
    ("subtype", &["init", "success"]),
    ("role", &["assistant"]),
    ("model", &["<synthetic>"]),
    ("kind", &KINDS),
    ("display_name", &MODELS),
];

/// The words of a login status that are printed, in this spelling.
const STATUS_WORDS: [&str; 45] = [
    "logged",
    "in",
    "out",
    "not",
    "using",
    "with",
    "as",
    "an",
    "a",
    "the",
    "to",
    "is",
    "are",
    "you",
    "signed",
    "sign",
    "login",
    "log",
    "account",
    "subscription",
    "status",
    "ChatGPT",
    "API",
    "key",
    "token",
    "access",
    "device",
    "code",
    "error",
    "unknown",
    "unrecognized",
    "command",
    "subcommand",
    "run",
    "usage",
    "loggedIn",
    "authMethod",
    "apiProvider",
    "claude",
    "ai",
    "firstParty",
    "true",
    "false",
    "null",
    "codex",
];

/// The first second of 2030, and a day.
const FIXED: u64 = 1_893_456_000;
const DAY: u64 = 86_400;

/// How many fixed times there are: the days of January 2030 that one digit pair tells apart.
const DAYS: u64 = 28;

/// The longest window length that is kept, a year in minutes.
const LONGEST: u64 = 525_600;

/// Records each harness into `out` and prints the files and the summary to `terminal`. Gives
/// whether both harnesses were recorded. `host` is the machine's name, which, like the home and
/// the user of `setup`'s environment, no file may hold.
pub async fn record(
    setup: &Setup,
    host: &str,
    out: &Path,
    terminal: &mut impl Write,
) -> io::Result<bool> {
    let private = private(setup, host);
    std::fs::create_dir_all(out)?;
    let mut summary = Vec::new();
    let mut complete = true;
    for (harness, name) in [(Harness::Claude, "claude"), (Harness::Codex, "codex")] {
        let file = out.join(format!("{name}.jsonl"));
        // No file of an earlier recording may pass for this one's.
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
        let (text, lines) = one(harness, setup, &private).await;
        summary.extend(lines.into_iter().map(|line| format!("{name}: {line}")));
        let Some(text) = text else {
            complete = false;
            continue;
        };
        let mut new = tempfile::NamedTempFile::new_in(out)?;
        new.write_all(text.as_bytes())?;
        new.persist(&file).map_err(|error| error.error)?;
        write!(terminal, "== {name}.jsonl\n{text}")?;
    }
    summary.push(format!("codex: MCP servers: {}", mcp_servers(setup).await?));
    writeln!(terminal, "== summary\n{}", summary.join("\n"))?;
    terminal.flush()?;
    Ok(complete)
}

/// Records one harness: the checked text, when there is one, and the summary lines.
async fn one(harness: Harness, setup: &Setup, private: &[String]) -> (Option<String>, Vec<String>) {
    let started = Instant::now();
    let login = login(harness, setup).await;
    let checked = started.elapsed().as_secs_f64();
    let mut lines = vec![format!("login {}", login_text(login.class))];
    if login.class != LoginClass::Subscription {
        lines.push(format!("NOT RECORDED; the login check took {checked:.1} s"));
        if let (LoginClass::Unknown | LoginClass::Ended(Exit::Status(_)), Some(run)) =
            (login.class, &login.status)
        {
            lines.extend(shape(run, private));
        }
        return (None, lines);
    }

    let started = Instant::now();
    let report = report(harness, setup).await;
    let took = started.elapsed().as_secs_f64();
    lines.push(format!(
        "the login check took {checked:.1} s, the report {took:.1} s"
    ));
    let read = matches!(report.outcome, Outcome::Read { .. });
    let mut sieve = Sieve {
        private,
        // Without a readable report, the fields inside those left out are told too.
        deep: !read,
        names: Vec::new(),
        keys: Vec::new(),
        left_out: BTreeSet::new(),
        times: 0,
    };
    let mut text = String::new();
    for line in report.raw.stdout.split(|&byte| byte == b'\n') {
        let Ok(Value::Object(line)) = serde_json::from_slice(line) else {
            continue;
        };
        if let Some(servers) = line.get("mcp_servers").and_then(Value::as_array) {
            lines.push(format!("MCP servers reported: {}", servers.len()));
        }
        // A line of the app server that names a method is no answer.
        if harness == Harness::Codex && line.contains_key("method") {
            continue;
        }
        let kept = sieve.object(&line, "");
        if !kept.is_empty() {
            text.push_str(&format!("{}\n", Value::Object(kept)));
        }
    }
    let left_out: Vec<String> = sieve.left_out.into_iter().collect();
    let checked = check(&text, private);
    let (text, outcome) = match (read, checked) {
        (true, Ok(())) => (Some(text), "recorded".to_owned()),
        (true, Err(why)) => (None, format!("NOT RECORDED, the check found {why}")),
        (false, _) => (None, "NOT RECORDED".to_owned()),
    };
    lines.insert(0, format!("{outcome}; {}", outcome_text(&report.outcome)));
    lines.push(format!("left out: {}", left_out.join(", ")));
    (text, lines)
}

/// What is known of a login, in fixed words.
fn login_text(class: LoginClass) -> String {
    match class {
        LoginClass::Subscription => {
            "by a subscription; the provider and the wording are the expected ones".to_owned()
        }
        LoginClass::Variable(name) => format!("not checked, because {name} is set"),
        LoginClass::Other => "by a key or with another provider".to_owned(),
        LoginClass::LoggedOut => "missing: logged out".to_owned(),
        LoginClass::Unknown => "unknown: the wording is not the expected one".to_owned(),
        LoginClass::Ended(exit) => format!("unknown: the check {}", exit_text(exit)),
    }
}

/// What came of asking for the limits, in fixed words.
fn outcome_text(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Read { limits, unreadable } => {
            format!(
                "{} limits read, {unreadable} rows not readable",
                limits.len()
            )
        }
        Outcome::Unreadable(rows) => format!("none of the report's {rows} rows is readable"),
        Outcome::NoReport => "no report found".to_owned(),
        Outcome::Refused => "the question was refused".to_owned(),
        Outcome::ModelTurn => "the poll made a MODEL TURN".to_owned(),
        Outcome::Ended(exit) => format!("the poll {}", exit_text(*exit)),
    }
}

fn exit_text(exit: Exit) -> String {
    match exit {
        Exit::Status(Some(status)) => format!("ended with exit status {status}"),
        Exit::Status(None) => "ended by a signal".to_owned(),
        Exit::Missing => "found no such CLI on the PATH".to_owned(),
        Exit::Failed => "could not run the CLI".to_owned(),
        Exit::TimedOut => "timed out".to_owned(),
        Exit::TooMuchOutput => "got too much output".to_owned(),
        Exit::Stopped => "was stopped".to_owned(),
    }
}

/// The shape of a login status that was not understood: how it exited, and for each stream how
/// many lines it has and the words of the first 20, those outside [`STATUS_WORDS`] as numbers.
fn shape(run: &Run, private: &[String]) -> Vec<String> {
    let mut unknown = Vec::new();
    let mut lines = vec![format!("the status command {}", exit_text(run.exit))];
    for (name, stream) in [("stdout", &run.raw.stdout), ("stderr", &run.raw.stderr)] {
        let text = String::from_utf8_lossy(stream);
        lines.push(format!("{name} has {} lines", text.lines().count()));
        for line in text.lines().take(20) {
            let words: Vec<String> = line
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(|word| {
                    STATUS_WORDS
                        .iter()
                        .find(|known| known.eq_ignore_ascii_case(word))
                        .filter(|_| !holds_any(word, private))
                        .map_or_else(|| numbered(&mut unknown, "word", word), ToString::to_string)
                })
                .collect();
            lines.push(format!("{name} line: {}", words.join(" ")));
        }
    }
    lines
}

/// `<what:N>`, with N the place of `value` among the values seen before it.
fn numbered(seen: &mut Vec<String>, what: &str, value: &str) -> String {
    let place = seen.iter().position(|old| old == value).unwrap_or_else(|| {
        seen.push(value.to_owned());
        seen.len() - 1
    });
    format!("<{what}:{}>", place + 1)
}

/// Builds the kept part of a CLI's lines and collects the rest's names and types.
struct Sieve<'a> {
    private: &'a [String],
    /// Whether the fields inside a field that is left out are told too.
    deep: bool,
    names: Vec<String>,
    keys: Vec<String>,
    left_out: BTreeSet<String>,
    times: u64,
}

impl Sieve<'_> {
    /// The kept fields of `fields`, which are at `path`.
    fn object(&mut self, fields: &Map<String, Value>, path: &str) -> Map<String, Value> {
        let mut kept = Map::new();
        for (name, value) in fields {
            match self.field(name, value, path) {
                Some(value) => {
                    kept.insert(name.clone(), value);
                }
                None => self.leave_out(name, value, path),
            }
        }
        kept
    }

    /// What is kept of one field, built from known values; `None` leaves it out.
    fn field(&mut self, name: &str, value: &Value, path: &str) -> Option<Value> {
        let below = format!("{path}{name}.");
        match value {
            Value::Null if NULLABLE.contains(&name) => Some(Value::Null),
            Value::Object(fields) if OBJECTS.contains(&name) => {
                Some(Value::Object(self.object(fields, &below)))
            }
            Value::Array(rows) if name == "limits" => {
                let rows: Vec<Value> = rows
                    .iter()
                    .filter_map(Value::as_object)
                    .map(|row| Value::Object(self.object(row, &below)))
                    .collect();
                Some(Value::from(rows))
            }
            Value::Bool(_) if name == "is_error" => Some(value.clone()),
            Value::String(text) => match name {
                "resets_at" => self.time(text).map(Value::from),
                _ => {
                    let (_, words) = WORDS.iter().find(|(field, _)| *field == name)?;
                    match words.iter().find(|word| *word == text) {
                        Some(word) => Some((*word).into()),
                        None if matches!(name, "kind" | "display_name") => {
                            Some(numbered(&mut self.names, "name", text).into())
                        }
                        None => None,
                    }
                }
            },
            Value::Number(number) => match name {
                "resetsAt" | "resets_at" => self.seconds(number.as_f64()?).map(Value::from),
                _ => is_kept_number(name, value).then(|| value.clone()),
            },
            _ => None,
        }
    }

    /// The next fixed time, in seconds.
    fn next(&mut self) -> u64 {
        let seconds = FIXED + self.times % DAYS * DAY;
        self.times += 1;
        seconds
    }

    /// A fixed time in the spelling of `text`, when that is a time at all: as many digits of a
    /// second, and `Z` or an offset, which is always that of UTC.
    fn time(&mut self, text: &str) -> Option<String> {
        text.parse::<Timestamp>().ok()?;
        let fraction = text.split_once('.').map_or(0, |(_, rest)| {
            rest.bytes().take_while(u8::is_ascii_digit).count()
        });
        let day = (self.next() - FIXED) / DAY + 1;
        let dot = if fraction == 0 { "" } else { "." };
        let zeros = "0".repeat(fraction);
        let offset = if text.ends_with(['Z', 'z']) {
            "Z"
        } else {
            "+00:00"
        };
        Some(format!("2030-01-{day:02}T00:00:00{dot}{zeros}{offset}"))
    }

    /// A fixed time in the unit of `number`, when that is a time in seconds or milliseconds.
    fn seconds(&mut self, number: f64) -> Option<u64> {
        if (1e9..1e10).contains(&number) {
            Some(self.next())
        } else if (1e12..1e13).contains(&number) {
            Some(self.next() * 1000)
        } else {
            None
        }
    }

    /// Notes a field that is left out, by its path and type.
    fn leave_out(&mut self, name: &str, value: &Value, path: &str) {
        let is_schema_like = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name.chars().all(|c| c.is_ascii_alphabetic() || c == '_')
            && !holds_any(name, self.private);
        let name = if is_schema_like {
            name.to_owned()
        } else {
            numbered(&mut self.keys, "key", name)
        };
        let kind = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        self.left_out.insert(format!("{path}{name} {kind}"));
        if self.deep {
            let below = format!("{path}{name}.");
            let items = match value {
                Value::Array(items) => items.iter().collect(),
                _ => vec![value],
            };
            for fields in items.into_iter().filter_map(Value::as_object) {
                for (name, value) in fields {
                    self.leave_out(name, value, &below);
                }
            }
        }
    }
}

/// Whether the number `value` of the field `name` is one that may be written.
fn is_kept_number(name: &str, value: &Value) -> bool {
    match name {
        "percent" | "usedPercent" => value
            .as_f64()
            .is_some_and(|percent| (0.0..=1000.0).contains(&percent)),
        "windowDurationMins" => value
            .as_u64()
            .is_some_and(|minutes| (1..=LONGEST).contains(&minutes)),
        "id" => value.as_u64().is_some_and(|id| id <= 1),
        "output_tokens" => value.as_u64() == Some(0),
        _ => false,
    }
}

/// Whether `text`, a recording, holds nothing but the closed set of field names, words, numbers
/// and fixed times, and none of `private` and no e-mail address. The error says what it holds in
/// fixed words.
pub fn check(text: &str, private: &[String]) -> Result<(), &'static str> {
    if text.contains('@') || holds_any(text, private) {
        return Err("an e-mail address, the home, the user or the host");
    }
    if text.lines().count() == 0 {
        return Err("no line");
    }
    for line in text.lines() {
        let Ok(Value::Object(fields)) = serde_json::from_str(line) else {
            return Err("a line that is no JSON object");
        };
        // A field given twice would be read once only. No word of the closed set holds this.
        if check_fields(&fields)? != line.matches("\":").count() {
            return Err("a field that is given twice");
        }
    }
    Ok(())
}

/// Checks `fields` and gives how many there are, those inside them included.
fn check_fields(fields: &Map<String, Value>) -> Result<usize, &'static str> {
    let mut count = fields.len();
    for (name, value) in fields {
        let name = name.as_str();
        let is_known = match value {
            Value::Null => NULLABLE.contains(&name),
            Value::Bool(_) => name == "is_error",
            Value::Number(number) => {
                is_kept_number(name, value)
                    || (matches!(name, "resetsAt" | "resets_at")
                        && number.as_u64().is_some_and(is_fixed_second))
            }
            Value::String(text) if name == "resets_at" => is_fixed_time(text),
            Value::String(text) => {
                WORDS
                    .iter()
                    .any(|(field, words)| *field == name && words.contains(&text.as_str()))
                    || (matches!(name, "kind" | "display_name") && is_numbered_name(text))
            }
            Value::Object(fields) => {
                count += check_fields(fields)?;
                OBJECTS.contains(&name)
            }
            Value::Array(rows) => {
                for row in rows {
                    let row = row.as_object().ok_or("a row that is no object")?;
                    count += check_fields(row)?;
                }
                name == "limits"
            }
        };
        if !is_known {
            return Err("a field or a value outside the closed set");
        }
    }
    Ok(count)
}

fn is_numbered_name(text: &str) -> bool {
    text.strip_prefix("<name:")
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|number| {
            (1..=2).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn is_fixed_second(number: u64) -> bool {
    (0..DAYS).any(|day| {
        let seconds = FIXED + day * DAY;
        number == seconds || number == seconds * 1000
    })
}

fn is_fixed_time(text: &str) -> bool {
    let Some((day, rest)) = text
        .strip_prefix("2030-01-")
        .and_then(|rest| rest.split_once("T00:00:00"))
    else {
        return false;
    };
    let rest = rest.strip_suffix('Z').or(rest.strip_suffix("+00:00"));
    let is_day = day.len() == 2 && day.parse().is_ok_and(|day| (1..=DAYS).contains(&day));
    is_day
        && rest.is_some_and(|fraction| {
            fraction.is_empty()
                || (fraction.len() > 1
                    && fraction.starts_with('.')
                    && fraction[1..].bytes().all(|byte| byte == b'0'))
        })
}

/// What no file may hold of the machine: the home, the user's names and the host's.
fn private(setup: &Setup, host: &str) -> Vec<String> {
    let mut private: Vec<String> = ["HOME", "USER", "LOGNAME"]
        .into_iter()
        .filter_map(|name| setup.environment.get(std::ffi::OsStr::new(name)))
        .map(|value| value.to_string_lossy().into_owned())
        .collect();
    private.push(host.to_owned());
    private.extend(host.split('.').next().map(str::to_owned));
    private.retain(|value| !value.is_empty());
    private
}

/// Whether `text` holds one of `private` as a word of its own, in any case.
fn holds_any(text: &str, private: &[String]) -> bool {
    let text = text.to_lowercase();
    private.iter().any(|value| {
        let value = value.to_lowercase();
        text.match_indices(&value).any(|(start, found)| {
            let before = text[..start].chars().next_back();
            let after = text[start + found.len()..].chars().next();
            ![before, after]
                .into_iter()
                .flatten()
                .any(char::is_alphanumeric)
        })
    })
}

/// Whether `codex app-server` starts the MCP servers of its config when it is only asked for the
/// rate limits, with a config of the recorder's own in a temporary directory without a login. Its
/// one server is a stand-in that leaves a mark.
async fn mcp_servers(setup: &Setup) -> io::Result<&'static str> {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir()?;
    let (server, mark) = (home.path().join("server"), home.path().join("started"));
    std::fs::write(&server, "#!/bin/sh\n: > \"${0%/*}/started\"\n")?;
    std::fs::set_permissions(&server, std::fs::Permissions::from_mode(0o755))?;
    // A JSON string is a TOML one too.
    let command = Value::from(server.to_string_lossy());
    std::fs::write(
        home.path().join("config.toml"),
        format!("[mcp_servers.{STAND_IN}]\ncommand = {command}\n"),
    )?;
    let mut setup = setup.clone();
    setup
        .environment
        .insert("CODEX_HOME".into(), home.path().into());
    setup.linger = LINGER;

    // A mark that the stand-in itself cannot leave would say nothing later.
    let mut alone = setup.clone();
    alone.environment.insert("PATH".into(), home.path().into());
    run("server", &[], &alone).await;
    let is_marking = mark.exists();

    let listed = run("codex", &["mcp", "list"], &setup).await;
    let is_listed = listed.exit == Exit::Status(Some(0))
        && String::from_utf8_lossy(&listed.raw.stdout).contains(STAND_IN);
    // Listing a server may start it, which says nothing of the app server.
    if mark.exists() {
        std::fs::remove_file(&mark)?;
    }
    let outcome = report(Harness::Codex, &setup).await.outcome;
    let is_answered = matches!(
        outcome,
        Outcome::Read { .. } | Outcome::Unreadable(_) | Outcome::NoReport | Outcome::Refused
    );
    Ok(if mark.exists() {
        "started"
    } else if is_marking && is_listed && is_answered {
        "not started without a login"
    } else {
        "not shown"
    })
}
