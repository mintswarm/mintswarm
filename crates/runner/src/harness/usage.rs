//! The usage poll: the limits of the harness accounts signed in on this machine, asked of each
//! CLI without a model turn.
//!
//! [`Polls::spawn`] starts one task per enabled harness, which polls at once and then at an
//! interval. One poll is:
//!
//! 1. A harness with a key, a token or an endpoint of its own in the daemon's environment is not
//!    polled, nor one whose CLI says that its login is no subscription ([`login`]).
//! 2. `claude -p /usage` or `codex app-server` gives the report, and its readable rows become
//!    limits, each with the time it was read ([`report`]). The CLI runs apart from the
//!    operator's settings and projects ([`run`]).
//! 3. The limits are put where the session's heartbeat reads them. After a failure the last good
//!    ones stay, with their own time. A harness that is logged out or not on a subscription has
//!    none.
//!
//! Claude Code is not polled again before the daemon restarts once its output showed a model turn.
//!
//! [`Setup`], [`login`], [`report`], [`read`] and [`run`] are public for the recorder, the example
//! `record_usage`, and the integration tests: the recorder calls the poll's own code, so that a
//! recording shows what the poll would see. The log and every error class are free of CLI output.

mod child;
mod claude;
mod codex;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::io::Write;
use std::time::{Duration, SystemTime};

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::usage::Limit;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How long one run of a CLI may take before it is ended.
pub const DEADLINE: Duration = Duration::from_secs(60);

/// The most limits one report gives.
const MAX_LIMITS: usize = 16;

/// The longest name of a limit, in characters.
const MAX_NAME: usize = 40;

/// What a poll runs with. Nothing below it reads the process environment.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The environment the login is judged by, and from which a child gets its few variables.
    pub environment: BTreeMap<OsString, OsString>,
    /// How long one run may take: [`DEADLINE`], or less in a test.
    pub deadline: Duration,
    /// Set to true, it ends a run under way gently and lets no other start. A closed channel
    /// counts as set.
    pub stop: Option<watch::Receiver<bool>>,
    /// How long the standard input of `codex app-server` stays open after its answer: zero but
    /// in the recorder's check of the MCP servers.
    pub linger: Duration,
    /// Whether every run keeps its standard error: false but in the recorder. The poll keeps
    /// only that of `codex login status`, which tells the login there.
    pub keep_stderr: bool,
}

impl Setup {
    /// A setup over `environment` with the poll's own limits and no stop signal.
    pub fn new(environment: BTreeMap<OsString, OsString>) -> Setup {
        Setup {
            environment,
            deadline: DEADLINE,
            stop: None,
            linger: Duration::ZERO,
            keep_stderr: false,
        }
    }

    fn is_stopped(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|stop| *stop.borrow() || stop.has_changed().is_err())
    }

    /// Waits for the stop signal, forever without one.
    async fn stopped(&self) {
        match &self.stop {
            None => std::future::pending().await,
            Some(stop) => {
                let _ = stop.clone().wait_for(|stopped| *stopped).await;
            }
        }
    }

    /// The first of `names` that the environment sets to something.
    fn first_set(&self, names: &[&'static str]) -> Option<&'static str> {
        names.iter().copied().find(|name| {
            self.environment
                .get(&OsString::from(name))
                .is_some_and(|value| !value.is_empty())
        })
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The program exited with this status, or by a signal.
    Status(Option<i32>),
    /// No executable of that name is on the setup's `PATH`.
    Missing,
    /// The program could not be started or waited for.
    Failed,
    /// It was ended at the deadline.
    TimedOut,
    /// It was ended because it wrote too much.
    TooMuchOutput,
    /// It was ended, or not started, because the stop signal was set.
    Stopped,
}

/// What a CLI wrote. It can hold account details, so its `Debug` shows only how much there is.
#[derive(Default, Clone)]
pub struct Raw {
    /// The standard output.
    pub stdout: Vec<u8>,
    /// The standard error, when the run keeps it.
    pub stderr: Vec<u8>,
}

impl fmt::Debug for Raw {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (stdout, stderr) = (self.stdout.len(), self.stderr.len());
        write!(f, "Raw({stdout} and {stderr} bytes)")
    }
}

/// One supervised run.
#[derive(Debug, Clone)]
pub struct Run {
    /// How it ended.
    pub exit: Exit,
    /// What it wrote.
    pub raw: Raw,
}

impl Run {
    fn without_output(exit: Exit) -> Run {
        Run {
            exit,
            raw: Raw::default(),
        }
    }
}

/// Runs `program`, found on the setup's `PATH`, with `arguments`, supervised as every run of the
/// poll is, with no standard input.
pub async fn run(program: &str, arguments: &[&str], setup: &Setup) -> Run {
    child::supervise(program, arguments, setup, false, None).await
}

/// What is known of a harness's login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginClass {
    /// A stored subscription login, the only one that is polled.
    Subscription,
    /// This variable gives the CLI a key, a token or an endpoint; the CLI was not asked.
    Variable(&'static str),
    /// A login by an API key or with another provider.
    Other,
    /// Logged out.
    LoggedOut,
    /// The CLI answered, and the answer does not tell the login.
    Unknown,
    /// The status command ended so, without telling the login.
    Ended(Exit),
}

/// A harness's login, with the run of the status command when there was one.
#[derive(Debug, Clone)]
pub struct Login {
    /// What is known of the login.
    pub class: LoginClass,
    /// The status command's run; `None` when a variable decided.
    pub status: Option<Run>,
}

/// The login of `harness`: by the environment, and else as its CLI tells it.
pub async fn login(harness: Harness, setup: &Setup) -> Login {
    let (variables, program, arguments, keep_stderr) = match harness {
        Harness::Claude => (&claude::VARIABLES[..], "claude", claude::STATUS, false),
        Harness::Codex => (&codex::VARIABLES[..], "codex", codex::STATUS, true),
    };
    if let Some(name) = setup.first_set(variables) {
        return Login {
            class: LoginClass::Variable(name),
            status: None,
        };
    }
    let run = child::supervise(program, arguments, setup, keep_stderr, None).await;
    let class = match run.exit {
        Exit::Status(status) => {
            let told = match harness {
                Harness::Claude => claude::login(&run.raw),
                Harness::Codex => codex::login(&run.raw, status),
            };
            match (told, status) {
                (Some(class), _) => class,
                (None, Some(0)) => LoginClass::Unknown,
                (None, _) => LoginClass::Ended(run.exit),
            }
        }
        exit => LoginClass::Ended(exit),
    };
    Login {
        class,
        status: Some(run),
    }
}

/// What came of asking a harness for its limits.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// A report with at least one readable limit, or with no row at all.
    Read {
        /// The limits, each measured now.
        limits: Vec<Limit>,
        /// How many rows could not be read and are left out.
        unreadable: usize,
    },
    /// A report of this many rows, none of them readable.
    Unreadable(usize),
    /// The CLI answered without a report.
    NoReport,
    /// Codex answered the question for the limits with an error.
    Refused,
    /// Codex's app server refused the opening message, so it was asked nothing.
    NotOpened,
    /// Claude Code's output shows a model turn.
    ModelTurn,
    /// The run ended so, without an answer.
    Ended(Exit),
}

/// What a harness answered, with the run that asked it.
#[derive(Debug, Clone)]
pub struct Report {
    /// What came of it.
    pub outcome: Outcome,
    /// What the CLI wrote.
    pub raw: Raw,
}

/// Asks `harness` for its account's limits, whatever its login.
pub async fn report(harness: Harness, setup: &Setup) -> Report {
    let (outcome, run) = match harness {
        Harness::Claude => {
            let run = run("claude", claude::USAGE, setup).await;
            (claude::outcome(&run), run)
        }
        Harness::Codex => {
            let mut talk = codex::Conversation::default();
            let run = child::supervise("codex", codex::SERVER, setup, false, Some(&mut talk)).await;
            (talk.outcome(run.exit), run)
        }
    };
    let raw = run.raw;
    Report { outcome, raw }
}

/// What the poll reads in `stdout`, as if a run of `harness`'s CLI had written it and ended well.
pub fn read(harness: Harness, stdout: &[u8]) -> Outcome {
    let exit = Exit::Status(Some(0));
    match harness {
        Harness::Claude => {
            let stdout = stdout.to_vec();
            let stderr = Vec::new();
            claude::outcome(&Run {
                exit,
                raw: Raw { stdout, stderr },
            })
        }
        Harness::Codex => {
            let mut talk = codex::Conversation::default();
            for line in stdout.split(|&byte| byte == b'\n') {
                talk.hear(line);
            }
            talk.outcome(exit)
        }
    }
}

/// One row of a report as its harness gives it, before it is judged.
struct Row {
    /// The limit's name, before the naming rule; `None` when the row has none that is usable.
    name: Option<String>,
    used_percent: Option<f64>,
    resets_at: Option<Timestamp>,
}

/// The limits of a report's `rows`, measured at `now`. A row without a usable name or without a
/// finite percentage of 0 or more is left out and counted, so no figure is made up.
fn read_rows(rows: Vec<Row>, now: SystemTime) -> Outcome {
    let found = rows.len();
    let mut limits: Vec<Limit> = Vec::new();
    let mut unreadable = 0;
    for row in rows {
        let (Some(name), Some(used_percent)) = (
            row.name.filter(|name| is_usable(name)),
            row.used_percent
                .filter(|used| used.is_finite() && *used >= 0.0),
        ) else {
            unreadable += 1;
            continue;
        };
        let name = normalised(&name);
        if limits.len() < MAX_LIMITS && limits.iter().all(|limit| limit.name != name) {
            limits.push(Limit {
                name,
                used_percent,
                resets_at: row.resets_at,
                observed_at: Some(now.into()),
            });
        }
    }
    if found > 0 && limits.is_empty() {
        return Outcome::Unreadable(unreadable);
    }
    Outcome::Read { limits, unreadable }
}

/// Whether the naming rule leaves a letter or digit of `name`.
fn is_usable(name: &str) -> bool {
    name.to_lowercase()
        .chars()
        .any(|c| matches!(c, 'a'..='z' | '0'..='9'))
}

/// `name` in lower case, each run of characters other than `a-z` and `0-9` one `_`, cut at
/// [`MAX_NAME`] characters.
fn normalised(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if matches!(c, 'a'..='z' | '0'..='9') {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.truncate(MAX_NAME);
    out
}

/// What one poll came to.
#[derive(Debug, Clone, PartialEq)]
enum Polled {
    /// The login kept the harness from being asked.
    NotAsked(LoginClass),
    /// The harness was asked.
    Asked(Outcome),
}

/// Polls `harness` once.
async fn poll(harness: Harness, setup: &Setup) -> Polled {
    match login(harness, setup).await.class {
        LoginClass::Subscription => Polled::Asked(report(harness, setup).await.outcome),
        class => Polled::NotAsked(class),
    }
}

impl Polled {
    /// Whether the stop signal ended the poll, which is then no outcome.
    fn is_stopped(&self) -> bool {
        matches!(
            self,
            Polled::NotAsked(LoginClass::Ended(Exit::Stopped))
                | Polled::Asked(Outcome::Ended(Exit::Stopped))
        )
    }

    /// The harness's figures after this poll; `None` keeps the last good ones.
    fn figures(&self) -> Option<Vec<Limit>> {
        match self {
            Polled::Asked(Outcome::Read { limits, .. }) => Some(limits.clone()),
            Polled::Asked(Outcome::ModelTurn)
            | Polled::NotAsked(
                LoginClass::Variable(_) | LoginClass::Other | LoginClass::LoggedOut,
            ) => Some(Vec::new()),
            Polled::Asked(_) | Polled::NotAsked(_) => None,
        }
    }
}

/// The outcome's class and a count for the log, never a word of the CLI's.
impl fmt::Display for Polled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Polled::NotAsked(LoginClass::Variable(name)) => write!(
                f,
                "not polled, {name} is set: only a stored subscription login is polled, not a \
                 key, a token or an endpoint"
            ),
            Polled::NotAsked(LoginClass::Other) => {
                f.write_str("not polled, the login is no subscription")
            }
            Polled::NotAsked(LoginClass::LoggedOut) => f.write_str("not polled, logged out"),
            Polled::NotAsked(LoginClass::Unknown) => {
                f.write_str("not polled, the login status was not understood")
            }
            Polled::NotAsked(LoginClass::Ended(exit)) => {
                write!(f, "the login check {}", ended(*exit))
            }
            Polled::NotAsked(LoginClass::Subscription) => f.write_str("signed in"),
            Polled::Asked(Outcome::Read { limits, unreadable }) => {
                let limits = limits.len();
                write!(f, "{limits} limits read, {unreadable} rows not readable")
            }
            Polled::Asked(Outcome::Unreadable(rows)) => {
                write!(f, "none of the report's {rows} rows is readable")
            }
            Polled::Asked(Outcome::NoReport) => f.write_str("the answer holds no report"),
            Polled::Asked(Outcome::Refused) => f.write_str("the question was refused"),
            Polled::Asked(Outcome::NotOpened) => {
                f.write_str("the app server refused the opening message")
            }
            Polled::Asked(Outcome::ModelTurn) => {
                f.write_str("the poll made a model turn; not polling again before a restart")
            }
            Polled::Asked(Outcome::Ended(exit)) => write!(f, "the poll {}", ended(*exit)),
        }
    }
}

/// How a run ended, for the log.
fn ended(exit: Exit) -> String {
    match exit {
        Exit::Status(Some(status)) => format!("failed with exit status {status}"),
        Exit::Status(None) => "failed by a signal".to_owned(),
        Exit::Missing => "failed: the CLI is not on this runner's PATH".to_owned(),
        Exit::Failed => "failed: the CLI could not be run".to_owned(),
        Exit::TimedOut => "timed out".to_owned(),
        Exit::TooMuchOutput => "failed: the CLI wrote too much".to_owned(),
        Exit::Stopped => "was stopped".to_owned(),
    }
}

/// The running poll tasks. Dropping them kills a CLI under way at once.
#[derive(Debug)]
pub(crate) struct Polls {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Polls {
    /// Starts a task for each of `harnesses` on the current tokio runtime, which polls at once
    /// and `interval` after each poll, with the CLIs found in `environment` and logging to `log`.
    /// Gives each task's latest limits beside them, in the order of `harnesses`.
    pub(crate) fn spawn(
        harnesses: &[Harness],
        interval: Duration,
        environment: BTreeMap<OsString, OsString>,
        log: impl Write + Clone + Send + 'static,
    ) -> (Polls, Vec<watch::Receiver<Vec<Limit>>>) {
        let (stop, stopped) = watch::channel(false);
        let setup = Setup {
            stop: Some(stopped),
            ..Setup::new(environment)
        };
        let (tasks, limits) = harnesses
            .iter()
            .map(|&harness| {
                let (latest, limits) = watch::channel(Vec::new());
                let task = keep_polling(harness, interval, setup.clone(), latest, log.clone());
                (tokio::spawn(task), limits)
            })
            .unzip();
        (Polls { stop, tasks }, limits)
    }

    /// Sets the stop signal, waits at most `grace` for the tasks to end and aborts what is left.
    pub(crate) async fn shutdown(&mut self, grace: Duration) {
        self.stop.send_replace(true);
        let end = tokio::time::Instant::now() + grace;
        for mut task in self.tasks.drain(..) {
            if tokio::time::timeout_at(end, &mut task).await.is_err() {
                task.abort();
            }
        }
    }
}

impl Drop for Polls {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Polls `harness` until the stop signal or a model turn, giving its figures to `latest`.
async fn keep_polling(
    harness: Harness,
    interval: Duration,
    setup: Setup,
    latest: watch::Sender<Vec<Limit>>,
    mut log: impl Write,
) {
    let name = harness.name();
    let mut last = String::new();
    loop {
        let polled = poll(harness, &setup).await;
        if polled.is_stopped() {
            return;
        }
        if let Some(figures) = polled.figures() {
            latest.send_replace(figures);
        }
        let line = polled.to_string();
        if line != last {
            // A log that cannot be written leaves the poll running.
            let _ = writeln!(log, "mintswarm-runner: {name} usage: {line}");
            let _ = log.flush();
            last = line;
        }
        if polled == Polled::Asked(Outcome::ModelTurn) {
            return;
        }
        tokio::select! {
            () = setup.stopped() => return,
            () = tokio::time::sleep(interval) => {}
        }
    }
}
