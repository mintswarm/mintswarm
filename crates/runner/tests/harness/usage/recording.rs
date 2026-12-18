//! The steps of the example `record_usage`, which `usage_record.rs` runs against stand-in CLIs.
//!
//! The recorder asks each harness with the poll's own `login` and `report`, so a recording shows
//! what the poll sees. Raw output stays in memory, and what leaves it is built up by [`Sieve`]:
//!
//! - **The files** hold field names and words from closed lists, percentages, window lengths, and
//!   reset times replaced by fixed ones in 2030. [`check`] reads the finished text again, apart
//!   from the sieve, and the poll's own parser must find the same limits in it.
//! - **The terminal** shows the files and a summary: fixed words, counts, and the shape of every
//!   field that is not in the file. A name or a word is shown only when it is made of [`WORDS`],
//!   and the words of a free text only when the harness is not recorded.
//!
//! Anything else is a numbered placeholder, the same for the same text within a run.

use std::collections::BTreeSet;
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_runner::harness::usage::{
    Exit, LoginClass, Outcome, Report, Run, Setup, login, read, report, run,
};
use serde_json::{Map, Number, Value};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

/// How long the app server's input stays open after its answer in the check of the MCP servers,
/// so that a server started in the background can leave its mark.
const LINGER: Duration = Duration::from_secs(5);

/// The name of the stand-in MCP server.
const STAND_IN: &str = "msw_stand_in";

/// The field Claude Code's report is in, and Codex's map of further limits by their ids.
const REPORT: &str = "usage_report";
const BY_ID: &str = "rateLimitsByLimitId";

/// The fields that hold further fields, which are kept in a file.
const OBJECTS: &str = "message usage usage_report rate_limits scope model surface result \
    rateLimits rateLimitsByLimitId primary secondary";

/// The fields that are kept when they are null.
const NULLABLE: &str =
    "scope model surface primary secondary resets_at resetsAt windowDurationMins";

/// The kinds of limit that are kept by name.
const KINDS: &str = "session weekly_all weekly_scoped five_hour seven_day hourly daily weekly \
    monthly weekly_opus weekly_sonnet weekly_haiku weekly_model weekly_surface weekly_overage \
    seven_day_opus seven_day_sonnet seven_day_haiku seven_day_oauth_apps seven_day_cowork \
    session_all session_scoped daily_all monthly_all team_daily team_weekly team_monthly \
    extra_usage overage spend credits";

/// The words that names and texts are shown in: those of the reports' schemas, of a login status
/// and of a CLI's refusal.
const WORDS: &str = "a access account active additional after agent agents ai all allowance allowed amount an and \
    annual api apikey app apps argument arguments as assistant at attribution auth \
    authentication authorization available balance be bedrock behavior behaviors block blocked \
    blocks business by bytes cache cannot cap capped cents chat chatgpt check claude cli client \
    code codex command commands config configuration connect connection console content context \
    control cost could count created creation credit credits currency current cwd daily data \
    date day days denials denied detail details device directory disabled display duration edu \
    email enabled end ended enterprise entitlement error errors exceeded exhausted expected \
    expired expires extra failed false family fast fetch file first five flag folder for format \
    found foundry fraction free from given has have hint home hour hourly hours id identity in \
    individual info init input install installed invalid is it items json key kind last left \
    length limit limits line list local log logged login logout max mcp measured message \
    messages method min mins minutes missing mode model models month monthly ms must name \
    network no not null num number oauth observed of on online only option options or org \
    organization os out output overage overall page param params parse party path pct percent \
    percentage permission permissions persistence personal plan platform please plugin plugins \
    plus primary print pro project projects prompt provider quota quotas rate ratio raw reached \
    read reason refresh remaining report reported request required reset resets response result \
    results retry role run safe scope scoped scopes secondary seconds server servers service \
    session sessions set setting settings setup severity share sign signed size skill skills \
    slash source sources spend spent sqlite start started startup state status stderr stdin \
    stdout stop stream strict style subagent subagents subcommand subscription subtype success \
    sum summary supported surface surfaces synthetic system team terminal text the third this \
    thread tier time timed timeout title to token tokens tool tools total true trust trusted try \
    turns type unable unauthorized unavailable unexpected unit unknown unlimited unrecognized \
    unsupported until update updated url usage usd use used user using utilization uuid valid \
    value values verbose version vertex was web week weekly weeks window windows with workload \
    workspace workspaces you your";

/// Those of [`WORDS`] that name a plan. They are shown in field names and kinds only, since a text
/// with one may tell the account's own.
const PLANS: &str = "max pro plus team business enterprise edu free personal individual";

/// The fields whose text is shown by its words: those that a CLI fills from a list of its own, and
/// the free texts, which it writes itself and which are needed only when there is no report.
const TOLD: &str = "authMethod apiProvider type subtype status method";
const FREE: &str = "result text message error reason";

/// What a field name holds, in lower case, when it is about money. Neither its size nor that of
/// the fields inside it is told.
const MONEY: [&str; 14] = [
    "extra_usage",
    "usd",
    "cents",
    "price",
    "dollar",
    "currency",
    "extrausage",
    "spend",
    "spent",
    "cost",
    "credit",
    "balance",
    "amount",
    "overage",
];

/// The words of a time.
const TIME_WORDS: &str = "jan feb mar apr may jun jul aug sep sept oct nov dec january february \
    march april june july august september october november december mon tue wed thu fri sat sun \
    monday tuesday wednesday thursday friday saturday sunday am pm at on in t z utc gmt d day \
    days h hr hrs hour hours m min mins minute minutes s sec secs second seconds ms week weeks \
    today tomorrow reset resets";

/// The first second of 2030, and a day.
const FIXED: u64 = 1_893_456_000;
const DAY: u64 = 86_400;

/// How many fixed times there are: the days of January 2030 that one digit pair tells apart.
const DAYS: u64 = 28;

/// The longest window length that is kept, a year in minutes.
const LONGEST: u64 = 525_600;

/// The most lines of a stream, words of a line, fields of a map and shapes of a harness shown.
const MAX_LINES: usize = 20;
const MAX_WORDS: usize = 40;
const MAX_KEYS: usize = 8;
const MAX_SHAPES: usize = 400;

/// Records each harness into `out` and prints to `terminal` what is done, the files and a
/// summary, each as soon as it is known. Gives whether both harnesses were recorded and nothing
/// stopped it. `host` is the machine's name, which, like the home and the user of `setup`'s
/// environment, is never written.
pub async fn record(
    setup: &Setup,
    host: &str,
    out: &Path,
    terminal: &mut impl Write,
) -> io::Result<bool> {
    let setup = Setup {
        keep_stderr: true,
        ..setup.clone()
    };
    let harnesses = [(Harness::Claude, "claude"), (Harness::Codex, "codex")];
    std::fs::create_dir_all(out)?;
    for (_, name) in harnesses {
        // No file of an earlier recording may pass for this one's.
        let file = out.join(format!("{name}.jsonl"));
        if file.exists() {
            std::fs::remove_file(&file)?;
        }
    }
    let mut masks = Masks {
        private: private(&setup, host),
        seen: Vec::new(),
    };
    let mut complete = true;
    for (harness, name) in harnesses {
        let (text, mut lines) = one(harness, name, &setup, &mut masks, terminal).await?;
        let mut is_written = false;
        if let Some(text) = &text {
            write!(terminal, "== {name}.jsonl\n{text}== end of {name}.jsonl\n")?;
            match write_file(out, name, text) {
                Ok(()) => is_written = true,
                Err(error) => {
                    let why = format!("NOT RECORDED; the file cannot be written: {}", error.kind());
                    lines[0] = why;
                }
            }
        }
        complete &= is_written;
        for line in lines {
            say(terminal, name, &line)?;
        }
    }
    say(terminal, "codex", "running the check of the MCP servers")?;
    let servers = mcp_servers(&setup).await.unwrap_or("not shown");
    say(terminal, "codex", &format!("MCP servers: {servers}"))?;
    let is_stopped = setup.stop.as_ref().is_some_and(|stop| *stop.borrow());
    Ok(complete && !is_stopped)
}

/// A stop signal for [`Setup::stop`] that SIGINT, SIGTERM and SIGHUP set, so that the CLI under
/// way ends with the recorder.
pub fn stop_on_signals() -> io::Result<watch::Receiver<bool>> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
        }
        stop.send_replace(true);
    });
    Ok(stopped)
}

fn say(terminal: &mut impl Write, name: &str, line: &str) -> io::Result<()> {
    writeln!(terminal, "{name}: {line}")?;
    terminal.flush()
}

fn write_file(out: &Path, name: &str, text: &str) -> io::Result<()> {
    let mut new = tempfile::NamedTempFile::new_in(out)?;
    new.write_all(text.as_bytes())?;
    new.persist(out.join(format!("{name}.jsonl")))
        .map_err(|error| error.error)?;
    Ok(())
}

/// Records one harness: the text of its file, when it may be written, and the summary lines.
async fn one(
    harness: Harness,
    name: &str,
    setup: &Setup,
    masks: &mut Masks,
    terminal: &mut impl Write,
) -> io::Result<(Option<String>, Vec<String>)> {
    say(terminal, name, "running the version command")?;
    let version = version(&run(name, &["--version"], setup).await);
    let version = format!("version {}", version.as_deref().unwrap_or("not told"));

    say(terminal, name, "running the login check")?;
    let started = Instant::now();
    let login = login(harness, setup).await;
    let checked = started.elapsed().as_secs_f64();
    if login.class != LoginClass::Subscription {
        let mut lines = vec![
            format!("NOT RECORDED; login {}", login_text(login.class)),
            version,
            format!("the login check took {checked:.1} s"),
        ];
        if let Some(run) = &login.status {
            lines.push(format!(
                "WARNING: not the expected login; the status command {}, and this is its answer:",
                exit_text(run.exit)
            ));
            lines.extend(login_shape(run, masks));
        }
        return Ok((None, lines));
    }

    say(terminal, name, "running the usage report")?;
    let started = Instant::now();
    let report = report(harness, setup).await;
    let took = started.elapsed().as_secs_f64();
    let (text, mut lines) = sift(harness, &report, masks);
    let login = login_text(login.class);
    lines.splice(
        1..1,
        [
            version,
            format!("login {login}"),
            format!("the login check took {checked:.1} s, the report {took:.1} s"),
        ],
    );
    Ok((text, lines))
}

/// The version in the output of a `--version` command: three numbers with dots, with
/// the mark of a pre-release or not, and no more.
fn version(run: &Run) -> Option<String> {
    let text = String::from_utf8_lossy(&run.raw.stdout);
    let is_number =
        |text: &str| (1..=4).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    let is_version = |word: &&str| {
        let (numbers, mark) = word.split_once('-').unwrap_or((word, "rc"));
        let number = ["alpha", "beta", "rc"]
            .iter()
            .find_map(|name| mark.strip_prefix(name));
        let is_mark = number.is_some_and(|number| {
            number.is_empty() || is_number(number.strip_prefix('.').unwrap_or(number))
        });
        is_mark && numbers.split('.').count() == 3 && numbers.split('.').all(is_number)
    };
    text.split_whitespace().find(is_version).map(str::to_owned)
}

/// The text of `harness`'s file, when the report is one to record, and what is told of it. The
/// first line says which. The words of free texts are told only when nothing is recorded.
pub fn sift(harness: Harness, report: &Report, masks: &mut Masks) -> (Option<String>, Vec<String>) {
    let (text, lines) = sift_once(harness, report, masks, false);
    if text.is_some() {
        return (text, lines);
    }
    sift_once(harness, report, masks, true)
}

fn sift_once(
    harness: Harness,
    report: &Report,
    masks: &mut Masks,
    tells_free: bool,
) -> (Option<String>, Vec<String>) {
    let mut sieve = Sieve {
        masks,
        tells_free,
        warnings: Vec::new(),
        shapes: Vec::new(),
        seen: BTreeSet::new(),
        more: 0,
        times: 0,
    };
    let mut text = String::new();
    let mut servers = Vec::new();
    let mut others = Vec::new();
    for line in report.raw.stdout.split(|&byte| byte == b'\n') {
        let Ok(Value::Object(line)) = serde_json::from_slice(line) else {
            if !line.trim_ascii().is_empty() {
                others.push(line);
            }
            continue;
        };
        if let Some(reported) = line.get("mcp_servers").and_then(Value::as_array) {
            servers.push(format!("MCP servers reported: {}", reported.len()));
        }
        // A line of the app server that names a method is no answer.
        if harness == Harness::Codex && line.contains_key("method") {
            sieve.tell_fields(&line, "");
            continue;
        }
        let kept = sieve.object(&line, "");
        if !kept.is_empty() {
            text.push_str(&format!("{}\n", Value::Object(kept)));
        }
    }

    let outcome = outcome_text(&report.outcome);
    let refused = match &report.outcome {
        Outcome::Read { limits, .. } if limits.is_empty() => Some("the report is empty".to_owned()),
        Outcome::Read { .. } => check(&text, &sieve.masks.private)
            .map_err(|why| format!("the check found {why}"))
            .and_then(|()| {
                is_same(&report.outcome, &read(harness, text.as_bytes()))
                    .then_some(())
                    .ok_or_else(|| "the file would not read as the report does".to_owned())
            })
            .err(),
        _ => Some("there is no report to record".to_owned()),
    };
    let mut lines = vec![match &refused {
        None => format!("recorded; {outcome}"),
        Some(why) => format!("NOT RECORDED, {why}; {outcome}"),
    }];
    lines.append(&mut servers);
    if let Outcome::Read { limits, unreadable } = &report.outcome {
        if *unreadable > 0 {
            lines.push(format!("WARNING: {unreadable} rows are not readable"));
        }
        let timeless = limits.iter().filter(|limit| limit.resets_at.is_none());
        let timeless = timeless.count();
        if timeless > 0 {
            lines.push(format!(
                "WARNING: {timeless} limits have no readable reset time"
            ));
        }
    }
    lines.append(&mut sieve.warnings);
    if !others.is_empty() {
        let count = others.len();
        lines.push(format!("WARNING: {count} lines are no JSON object"));
    }
    let shapes = std::mem::take(&mut sieve.shapes);
    lines.extend(
        shapes
            .iter()
            .map(|shape| format!("not in the file: {shape}")),
    );
    if sieve.more > 0 {
        lines.push(format!("not in the file: {} more", sieve.more));
    }
    if refused.is_some() {
        lines.extend(shape("stdout", &others.join(&b'\n'), masks));
        lines.extend(shape("stderr", &report.raw.stderr, masks));
    }
    (refused.is_none().then_some(text), lines)
}

/// Whether the file reads as the report did: the same limits in the same order, but for their
/// times and the names that are masked.
fn is_same(report: &Outcome, file: &Outcome) -> bool {
    let (
        Outcome::Read { limits, unreadable },
        Outcome::Read {
            limits: again,
            unreadable: still,
        },
    ) = (report, file)
    else {
        return false;
    };
    unreadable == still
        && limits.len() == again.len()
        && limits.iter().zip(again).all(|(limit, again)| {
            (limit.name == again.name || again.name.contains("name_"))
                && limit.used_percent == again.used_percent
                && limit.resets_at.is_some() == again.resets_at.is_some()
        })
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
            let limits = limits.len();
            format!("{limits} limits read, {unreadable} rows not readable")
        }
        Outcome::Unreadable(rows) => format!("none of the report's {rows} rows is readable"),
        Outcome::NoReport => "no report found".to_owned(),
        Outcome::Refused => "the question was refused".to_owned(),
        Outcome::NotOpened => "the app server refused the opening message".to_owned(),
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

/// The shape of a login status: the fields of its JSON object, or else the words of its lines.
fn login_shape(run: &Run, masks: &mut Masks) -> Vec<String> {
    let text = String::from_utf8_lossy(&run.raw.stdout);
    let object = text.find('{').zip(text.rfind('}')).and_then(|(from, to)| {
        serde_json::from_str::<Map<String, Value>>(text.get(from..=to)?).ok()
    });
    let Some(object) = object else {
        let mut lines = shape("stdout", &run.raw.stdout, masks);
        lines.extend(shape("stderr", &run.raw.stderr, masks));
        return lines;
    };
    let mut sieve = Sieve {
        masks,
        tells_free: true,
        warnings: Vec::new(),
        shapes: Vec::new(),
        seen: BTreeSet::new(),
        more: 0,
        times: 0,
    };
    sieve.tell_fields(&object, "");
    let mut lines = sieve.shapes;
    lines.extend(shape("stderr", &run.raw.stderr, masks));
    lines
}

/// How many lines the stream `name` has, and the words of the first of them.
fn shape(name: &str, stream: &[u8], masks: &mut Masks) -> Vec<String> {
    let text = String::from_utf8_lossy(stream);
    let mut lines = vec![format!("{name} has {} such lines", text.lines().count())];
    for line in text.lines().take(MAX_LINES) {
        lines.push(format!("{name} line: {}", masks.words(line, false)));
    }
    lines
}

/// The texts that were not shown, and those that never may be.
pub struct Masks {
    /// What of the machine no text may show, as [`private`] gives it.
    pub private: Vec<String>,
    /// The masked texts, whose places are their numbers.
    pub seen: Vec<String>,
}

impl Masks {
    /// `<what:N>`, with the same N for the same `text`, whatever it stands for.
    fn mask(&mut self, what: &str, text: &str) -> String {
        let place = self.seen.iter().position(|old| old == text);
        let place = place.unwrap_or_else(|| {
            self.seen.push(text.to_owned());
            self.seen.len() - 1
        });
        format!("<{what}:{}>", place + 1)
    }

    /// The field name `name`, when it is made of known words, and a placeholder otherwise. In a
    /// map only a name that the reports are known to use is shown.
    fn key(&mut self, name: &str, is_map: bool) -> String {
        let is_known = if is_map {
            holds(OBJECTS, name) || holds(KINDS, name)
        } else {
            is_name(name)
        };
        if is_known && !holds_any(name, &self.private) {
            name.to_owned()
        } else {
            self.mask("key", name)
        }
    }

    /// The words of `text`, the known ones as they are and the others masked, with the signs
    /// between them. An address, a path and a long word are masked whole. Of the
    /// known words, those of [`PLANS`] are shown only when `shows_plans` says so.
    fn words(&mut self, text: &str, shows_plans: bool) -> String {
        let mut shown = Vec::new();
        for word in text.split_whitespace().take(MAX_WORDS) {
            let has_path = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '/')
                != "/usage"
                && word.match_indices('/').any(|(at, _)| {
                    let before = word[..at].chars().next_back();
                    !before.is_some_and(char::is_alphanumeric)
                });
            if has_path
                || word.contains(['@', '\\', '~'])
                || word.len() > 80
                || holds_any(word, &self.private)
            {
                shown.push(self.mask("word", word));
                continue;
            }
            let mut out = String::new();
            let mut run = String::new();
            for c in word.chars().chain(['\0']) {
                if c.is_alphanumeric() {
                    run.push(c);
                    continue;
                }
                let is_plan = parts(&run).iter().any(|part| holds(PLANS, part));
                if is_word(&run) && (shows_plans || !is_plan) {
                    out.push_str(&run);
                } else if !run.is_empty() {
                    out.push_str(&self.mask("word", &run));
                }
                run.clear();
                if c.is_ascii_punctuation() {
                    out.push(c);
                }
            }
            shown.push(out);
        }
        if text.split_whitespace().nth(MAX_WORDS).is_some() {
            shown.push("and more".to_owned());
        }
        shown.join(" ")
    }
}

/// Whether `name` is a field name made of known words.
fn is_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase()) && name.split('_').all(is_word)
}

/// Whether `word`, or each of its [`parts`], is in [`WORDS`].
fn is_word(word: &str) -> bool {
    holds(WORDS, &word.to_lowercase()) || parts(word).iter().all(|part| holds(WORDS, part))
}

/// `word` in lower case, parted between each small letter and a capital one.
fn parts(word: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut last = ' ';
    for c in word.chars() {
        if last.is_lowercase() && c.is_uppercase() {
            parts.push(String::new());
        }
        if let Some(part) = parts.last_mut() {
            part.extend(c.to_lowercase());
        }
        last = c;
    }
    parts
}

/// Whether `word` is in `list`, whose words are parted by spaces.
fn holds(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|known| known == word)
}

/// Builds the kept part of a CLI's lines and tells the shape of the rest.
struct Sieve<'a> {
    masks: &'a mut Masks,
    /// Whether the known words of a free text are told, and not only how many it has.
    tells_free: bool,
    warnings: Vec<String>,
    /// The shapes in the order they were found, each once.
    shapes: Vec<String>,
    seen: BTreeSet<String>,
    /// How many shapes were found beyond [`MAX_SHAPES`].
    more: usize,
    times: u64,
}

impl Sieve<'_> {
    /// The kept fields of `fields`, which are at `path`.
    fn object(&mut self, fields: &Map<String, Value>, path: &str) -> Map<String, Value> {
        let is_map = is_map(fields);
        let mut kept = Map::new();
        for (name, value) in fields {
            let shown = self.masks.key(name, is_map);
            let shown = if holds(OBJECTS, name) || !holds_report(value) {
                shown
            } else {
                // The report's parents are kept, but only known names and placeholders are written.
                self.masks.mask("key", name)
            };
            match self.field(name, value, &format!("{path}{shown}")) {
                Some(value) => {
                    kept.insert(shown, value);
                }
                None => self.tell(name, value, &format!("{path}{shown}")),
            }
        }
        kept
    }

    /// What is kept of one field, built from known values; `None` leaves it out.
    fn field(&mut self, name: &str, value: &Value, path: &str) -> Option<Value> {
        let below = format!("{path}.");
        match value {
            Value::Null if holds(NULLABLE, name) => Some(Value::Null),
            Value::Object(windows) if name == BY_ID => {
                let mut kept = Map::new();
                for (id, value) in windows {
                    let id = self.masks.mask("key", id);
                    let path = format!("{below}{id}");
                    if let Value::Object(fields) = value {
                        kept.insert(id, self.object(fields, &format!("{path}.")).into());
                    } else {
                        self.tell("", value, &path);
                    }
                }
                Some(Value::Object(kept))
            }
            Value::Object(fields) if holds(OBJECTS, name) || holds_report(value) => {
                Some(Value::Object(self.object(fields, &below)))
            }
            Value::Array(rows) if name == "limits" => Some(self.rows(rows, path)),
            Value::Array(rows) if holds_report(value) => Some(self.rows(rows, path)),
            Value::Bool(_) if name == "is_error" => Some(value.clone()),
            Value::String(text) => match name {
                "resets_at" => self.time(text).map(Value::from),
                // A name without a letter or digit is none to the parser either.
                "kind" | "display_name"
                    if (name == "display_name" || path.ends_with("limits[].kind"))
                        && text.contains(|c: char| c.is_ascii_alphanumeric()) =>
                {
                    if is_kept_word(name, text) {
                        return Some(value.clone());
                    }
                    let mask = self.masks.mask("name", text);
                    let words = self.masks.words(text, name == "kind");
                    let warning = format!("WARNING: {path} {mask} is an unknown name: {words}");
                    if !self.warnings.contains(&warning) {
                        self.warnings.push(warning);
                    }
                    Some(mask.into())
                }
                _ => is_kept_word(name, text).then(|| value.clone()),
            },
            Value::Number(number) => match name {
                "resetsAt" | "resets_at" => self.seconds(number.as_f64()?).map(Value::from),
                _ => is_kept_number(name, value).then(|| value.clone()),
            },
            _ => None,
        }
    }

    /// The kept rows of an array. A row that is no object stays as null, which no parser reads.
    fn rows(&mut self, rows: &[Value], path: &str) -> Value {
        let rows = rows.iter().map(|row| match row {
            Value::Object(fields) => Value::Object(self.object(fields, &format!("{path}[]."))),
            Value::Array(rows) if holds_report(row) => self.rows(rows, &format!("{path}[]")),
            _ => {
                self.tell("", row, &format!("{path}[]"));
                Value::Null
            }
        });
        Value::Array(rows.collect())
    }

    /// The next fixed time, in seconds.
    fn next(&mut self) -> u64 {
        let seconds = FIXED + self.times % DAYS * DAY;
        self.times += 1;
        seconds
    }

    /// A fixed time in the spelling of `text`, when that is a date, with or without a time and
    /// an offset, which becomes that of UTC.
    fn time(&mut self, text: &str) -> Option<String> {
        let rest = text.get(10..)?;
        if digits(&text[..10]) != "9999-99-99" {
            return None;
        }
        let rest = digits(rest).replace('9', "0").replace('-', "+");
        let fixed = |day| format!("2030-01-{day:02}{rest}");
        is_fixed_time(&fixed(1)).then(|| fixed((self.next() - FIXED) / DAY + 1))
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

    /// Tells the shape of each of `fields`, which are at `path`, or of the first keys of a map.
    fn tell_fields(&mut self, fields: &Map<String, Value>, path: &str) {
        let is_map = is_map(fields);
        let mut masked = 0;
        for (name, value) in fields {
            let shown = self.masks.key(name, is_map);
            if is_map && shown != *name {
                masked += 1;
                if masked > MAX_KEYS {
                    continue;
                }
            }
            self.tell(name, value, &format!("{path}{shown}"));
        }
        if masked > MAX_KEYS {
            self.note(format!("{path}<key> {} more", masked - MAX_KEYS));
        }
    }

    /// Tells the shape of `value`, whose field is `name`, or empty in an array, and is shown as
    /// `path`.
    fn tell(&mut self, name: &str, value: &Value, path: &str) {
        let shape = match value {
            Value::Null => "null".to_owned(),
            Value::Bool(value) => value.to_string(),
            Value::Number(number) => number_shape(name, number, path),
            Value::String(text) if holds(FREE, name) && !self.tells_free => {
                format!("text of {} words", text.split_whitespace().count())
            }
            Value::String(text) if holds(TOLD, name) || holds(FREE, name) => {
                format!("text: {}", self.masks.words(text, false))
            }
            Value::String(text) => match time_pattern(name, text) {
                Some(pattern) => format!("text like a time: {pattern}"),
                None => "text".to_owned(),
            },
            Value::Array(items) => format!("array of {}", items.len()),
            Value::Object(fields) => format!("object of {}", fields.len()),
        };
        self.note(format!("{path} {shape}"));
        match value {
            Value::Array(items) => {
                for item in items {
                    self.tell("", item, &format!("{path}[]"));
                }
            }
            Value::Object(fields) => self.tell_fields(fields, &format!("{path}.")),
            _ => {}
        }
    }

    fn note(&mut self, shape: String) {
        if self.seen.contains(&shape) {
            return;
        }
        if self.shapes.len() < MAX_SHAPES {
            self.seen.insert(shape.clone());
            self.shapes.push(shape);
        } else {
            self.more += 1;
        }
    }
}

/// Whether `fields` may be a map, whose keys are somebody's own names: every field holds further
/// fields, and not every name is made of known words.
fn is_map(fields: &Map<String, Value>) -> bool {
    fields.values().all(Value::is_object) && !fields.keys().all(|name| is_name(name))
}

/// Whether the poll's parser finds Claude Code's report somewhere inside `value`.
fn holds_report(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.get(REPORT).is_some_and(Value::is_object) || fields.values().any(holds_report)
        }
        Value::Array(items) => items.iter().any(holds_report),
        _ => false,
    }
}

/// Whether `name` is the name of an identifier, of which only the type is told.
fn is_identifier(name: &str) -> bool {
    let name = name.to_lowercase();
    [
        "id", "ids", "uuid", "email", "phone", "serial", "key", "number",
    ]
    .iter()
    .any(|end| name.ends_with(end))
}

/// Whether a number is whole, and how many digits it has before the point. An error's code is a
/// constant of the protocol and is told itself. Of an amount of money nothing is told.
fn number_shape(name: &str, number: &Number, path: &str) -> String {
    let place = format!("{path} {name}").to_lowercase();
    if MONEY.iter().any(|word| place.contains(word)) {
        return "number".to_owned();
    }
    let value = number.as_f64().unwrap_or(f64::MAX);
    if path.ends_with("error.code") && value.fract() == 0.0 && value.abs() < 1e5 {
        return format!("number {value}");
    }
    let size = value.abs().trunc();
    if is_identifier(name) || size >= 1e13 {
        return "number".to_owned();
    }
    let sign = if value < 0.0 { "negative " } else { "" };
    let kind = if value.fract() == 0.0 {
        "whole"
    } else {
        "fractional"
    };
    let digits = if size == 0.0 {
        0
    } else {
        format!("{size:.0}").len()
    };
    format!("{sign}{kind} number, {digits} digits before the point")
}

/// `text` with each digit as 9 and the rest as it is.
fn digits(text: &str) -> String {
    let digit = |c: char| if c.is_ascii_digit() { '9' } else { c };
    text.chars().map(digit).collect()
}

/// The pattern of a text that looks like a time, each digit as 9 and each letter of a word of
/// [`TIME_WORDS`] as a, without the other words, which may name a place. Nothing is told of an
/// identifier, an address or a long number, unless the field is that of a reset time.
fn time_pattern(name: &str, text: &str) -> Option<String> {
    let is_number = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if is_number {
        let is_epoch = name.to_lowercase().starts_with("reset") && matches!(text.len(), 10 | 13);
        return is_epoch.then(|| digits(text));
    }
    if is_identifier(name) || text.len() > 64 || !text.contains(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let mut out = String::new();
    let (mut known, mut unknown) = (0, 0);
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let same = |c: char| {
            if first.is_ascii_digit() {
                c.is_ascii_digit()
            } else {
                first.is_alphabetic() && c.is_alphabetic()
            }
        };
        let length = rest.find(|c| !same(c)).unwrap_or(rest.len());
        let length = length.max(first.len_utf8());
        let (run, after) = rest.split_at(length);
        if first.is_ascii_digit() {
            let is_fraction = out.ends_with('.') && run.len() <= 9;
            if out.ends_with('>') || (run.len() > 4 && !is_fraction) {
                return None;
            }
            out.push_str(&digits(run));
        } else if holds(TIME_WORDS, &run.to_lowercase()) {
            known += 1;
            out.push_str(&"a".repeat(run.len()));
        } else if first.is_alphabetic() {
            unknown += 1;
            if out.ends_with('9') || unknown > 3 {
                return None;
            }
            out.push_str("<word>");
        } else if " :.,+-/()".contains(first) {
            out.push(first);
        } else {
            return None;
        }
        rest = after;
    }
    let looks_like_one = known > 0 || out.contains("9:99") || out.contains("9999-99-99");
    looks_like_one.then_some(out)
}

/// Whether the word `text` of the field `name` is one that may be written.
fn is_kept_word(name: &str, text: &str) -> bool {
    match name {
        "type" => matches!(text, "system" | "assistant" | "result"),
        "subtype" => matches!(text, "init" | "success"),
        "role" => text == "assistant",
        "model" => text == "<synthetic>",
        "kind" => holds(KINDS, text),
        "display_name" => is_model(text),
        _ => false,
    }
}

/// Whether `text` is a name of a model or of a surface: a known one, with a version or not.
fn is_model(text: &str) -> bool {
    if matches!(text, "Claude Code" | "Claude Design" | "Cowork" | "Chat") {
        return true;
    }
    let text = text.strip_prefix("Claude ").unwrap_or(text);
    let (family, version) = text.split_once(' ').unwrap_or((text, "0"));
    let is_number =
        |text: &str| (1..=2).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit());
    matches!(family, "Opus" | "Sonnet" | "Haiku")
        && version.split('.').count() <= 2
        && version.split('.').all(is_number)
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
            Value::Null => holds(NULLABLE, name),
            Value::Bool(_) => name == "is_error",
            Value::Number(number) => {
                is_kept_number(name, value)
                    || (matches!(name, "resetsAt" | "resets_at")
                        && number.as_u64().is_some_and(is_fixed_second))
            }
            Value::String(text) if name == "resets_at" => is_fixed_time(text),
            Value::String(text) => {
                is_kept_word(name, text)
                    || (matches!(name, "kind" | "display_name") && is_masked("name", text))
            }
            Value::Object(fields) => {
                count += check_fields(fields)?;
                holds(OBJECTS, name) || is_masked("key", name)
            }
            Value::Array(rows) => {
                count += check_rows(rows)?;
                name == "limits" || is_masked("key", name)
            }
        };
        if !is_known {
            return Err("a field or a value outside the closed set");
        }
    }
    Ok(count)
}

/// Checks the rows of an array and gives how many fields they have.
fn check_rows(rows: &[Value]) -> Result<usize, &'static str> {
    rows.iter().try_fold(0, |count, row| match row {
        Value::Null => Ok(count),
        Value::Object(fields) => Ok(count + check_fields(fields)?),
        Value::Array(rows) => Ok(count + check_rows(rows)?),
        _ => Err("a row that is no object"),
    })
}

fn is_masked(what: &str, text: &str) -> bool {
    text.strip_prefix(&format!("<{what}:"))
        .and_then(|rest| rest.strip_suffix('>'))
        .is_some_and(|number| {
            (1..=4).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit())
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
        .and_then(|rest| rest.split_at_checked(2))
    else {
        return false;
    };
    if !day.parse().is_ok_and(|day| (1..=DAYS).contains(&day)) || day.starts_with('+') {
        return false;
    }
    let Some(time) = rest.strip_prefix(['T', 't', ' ']) else {
        return rest.is_empty();
    };
    let time = ["Z", "z", "+00:00", "+0000", "+00"]
        .iter()
        .find_map(|offset| time.strip_suffix(offset))
        .unwrap_or(time);
    let fraction = time.strip_prefix("00:00:00.");
    matches!(time, "00:00" | "00:00:00")
        || fraction
            .is_some_and(|zeros| (1..=9).contains(&zeros.len()) && zeros.bytes().all(|b| b == b'0'))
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
        Outcome::Read { .. }
            | Outcome::Unreadable(_)
            | Outcome::NoReport
            | Outcome::Refused
            | Outcome::NotOpened
    );
    Ok(if mark.exists() {
        "started"
    } else if is_marking && is_listed && is_answered {
        "not started without a login"
    } else {
        "not shown"
    })
}
