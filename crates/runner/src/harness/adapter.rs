//! The harness-neutral side of a harness adapter: the [`HarnessAdapter`] trait and the values it
//! hands its caller.
//!
//! An adapter never spawns or supervises a process. It builds a [`Launch`], which the caller
//! spawns and owns, reads the lines the caller reads from the process with a [`StreamReader`]
//! into a [`Transcript`], builds the corrective turn's launch, and sends its interrupt signal to
//! a process id it is given. It judges whether its harness can run from the harness probe's
//! result alone, as an [`Availability`], and never runs the harness to find out.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::SystemTime;

use mintswarm_config::StageFrontmatter;
use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use rustix::process::{Pid, Signal};

use crate::probe::Capabilities;

/// One harness's adapter.
pub trait HarnessAdapter {
    /// Whether the harness can run, from its probe result in `probes`.
    fn availability(&self, probes: &Capabilities) -> Availability;

    /// The launch of a stage's first turn, writing the attempt files it names.
    fn launch(&self, stage: &StageLaunch) -> Result<Launch, LaunchError>;

    /// The launch of the corrective turn: `first` resumed as `session`, with `message` as its
    /// prompt.
    fn correct(&self, first: &Launch, session: &str, message: &str) -> Launch;

    /// A reader of one run's output.
    fn reader(&self) -> Box<dyn StreamReader>;

    /// The signal that interrupts a running session.
    fn interrupt_signal(&self) -> Signal;

    /// Sends [`interrupt_signal`](Self::interrupt_signal) to the process `pid`.
    fn interrupt(&self, pid: Pid) -> io::Result<()>;
}

/// What a stage session is launched with.
#[derive(Clone, Debug)]
pub struct StageLaunch {
    /// The stage's frontmatter.
    pub frontmatter: StageFrontmatter,
    /// The stage's body, with its fragments spliced in.
    pub body: String,
    /// The project instructions, appended to the system prompt.
    pub instructions: String,
    /// The prompt of the first turn.
    pub prompt: String,
    /// The model, when it overrides the stage's tier.
    pub model: Option<String>,
    /// The effort, when one is set.
    pub effort: Option<String>,
    /// The turn limit, when one is set.
    pub max_turns: Option<u32>,
    /// The worktree the session runs in.
    pub worktree: PathBuf,
    /// The attempt's harness directory, which gets the attempt files.
    pub harness_dir: PathBuf,
    /// The attempt's tool directory, first on `PATH`.
    pub tool_dir: PathBuf,
}

/// A process to start: its program, arguments, whole environment and working directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// The program, resolved against the launch's `PATH`.
    pub program: PathBuf,
    /// The arguments, after the program.
    pub args: Vec<OsString>,
    /// Every variable the process gets.
    pub env: BTreeMap<OsString, OsString>,
    /// The working directory.
    pub cwd: PathBuf,
}

impl Launch {
    /// The command that starts the launch: an environment holding exactly [`env`](Self::env), its
    /// working directory and arguments, standard input from `/dev/null` and standard output piped.
    /// It sets nothing about process groups or limits, which belong to the caller.
    pub fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.program);
        command
            .env_clear()
            .envs(&self.env)
            .current_dir(&self.cwd)
            .args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        command
    }
}

/// Why a launch could not be built.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The harness's program is not on the launch's `PATH`.
    #[error("`{program}` is not on the launch's PATH")]
    Missing {
        /// The program looked for.
        program: String,
    },
    /// An attempt file could not be written.
    #[error("cannot write {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: io::Error,
    },
    /// The attempt's tool directory cannot go on `PATH`, for example because it holds a `:`.
    #[error("the tool directory {path} cannot go on PATH: {source}")]
    Path {
        /// The tool directory.
        path: PathBuf,
        /// Why it cannot.
        source: std::env::JoinPathsError,
    },
}

/// Reads one run's output, a line at a time.
pub trait StreamReader {
    /// Reads one line, without its line end. A line it cannot read is counted, never an error.
    fn line(&mut self, line: &str);

    /// What the lines read so far tell.
    fn finish(self: Box<Self>) -> Transcript;
}

/// What a run's output told.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    /// The session's id, which the corrective turn resumes.
    pub session_id: Option<String>,
    /// The harness version the session reported.
    pub version: Option<String>,
    /// The final reply, absent when the run ended without one.
    pub final_reply: Option<String>,
    /// The run's usage, as its result reported it.
    pub usage: Option<Usage>,
    /// The last rate-limit signal of the run.
    pub rate_limit: Option<RateLimit>,
    /// How the run ended.
    pub outcome: AttemptOutcomeKind,
    /// The harness's own word for how the run ended.
    pub terminal_reason: Option<String>,
    /// The lines of a kind the reader does not use, and the lines it could not read.
    pub other_events: usize,
}

/// A run's usage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    /// The tokens, by class.
    pub tokens: Tokens,
    /// The cost the harness reported, in US dollars.
    pub cost_usd: f64,
}

/// A rate-limit signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RateLimit {
    /// The harness's status word, such as `allowed` or `rejected`.
    pub status: String,
    /// Which limit the signal is about, such as `seven_day`.
    pub limit_type: Option<String>,
    /// When the limit resets, when the harness says.
    pub resets_at: Option<SystemTime>,
    /// Whether the limit stopped the run.
    pub throttled: bool,
}

/// Whether a harness can run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    /// The probe found the harness.
    Available {
        /// The version the probe found.
        version: Option<String>,
        /// Whether that version is one the adapter was validated against.
        validated: bool,
        /// Whether the harness is logged in, when the probe could tell.
        logged_in: Option<bool>,
        /// How the harness holds its credentials, when the probe could tell.
        credential_mode: Option<String>,
    },
    /// The harness cannot run.
    Unavailable {
        /// Why.
        reason: Unavailable,
    },
}

/// Why a harness cannot run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// There is no probe result for the harness.
    NoResult,
    /// The probe found nothing it could report.
    Unknown,
    /// The harness is logged out.
    LoggedOut,
}
