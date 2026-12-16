//! One supervised run of a harness CLI.
//!
//! - **Environment.** Built from empty with [`ENVIRONMENT`], each variable only when the setup has
//!   it, and the working directory is `/`, so no project's settings are found.
//! - **Limits.** A run has a deadline and may write [`OUTPUT_CAP`] bytes, which are read as they
//!   come.
//! - **Asking it to end.** The child leads its own process group. On the deadline, the cap or the
//!   stop signal its stdin is closed and the group gets SIGTERM, so that a CLI saving a refreshed
//!   login can finish; SIGKILL follows after [`END_GRACE`]. Once `codex app-server` has answered,
//!   its stdin is closed first and it has [`END_GRACE`] to exit by itself.
//! - **The last step of every run.** Once the leader has exited, reading stops at the end of the
//!   output or after [`LAST_READ`]. SIGKILL then goes to the group, and only after that is the
//!   leader reaped, so the group id cannot be reused before the signal.
//!
//! Nothing here blocks the thread, which the daemon shares between all its tasks.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use super::codex::{Conversation, Step};
use super::{Exit, Raw, Run, Setup};

/// The variables a child gets, each only when the setup's environment has it. No token, API key
/// or variable of mintswarm's own is among them.
const ENVIRONMENT: [&str; 9] = [
    "HOME",
    "PATH",
    "USER",
    "LOGNAME",
    "LANG",
    "TERM",
    "TMPDIR",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
];

/// The most bytes a run may write to its output streams together.
const OUTPUT_CAP: usize = 4 * 1024 * 1024;

/// How long a child may take to end after it was asked to.
const END_GRACE: Duration = Duration::from_secs(2);

/// How long the output is still read once the leader has exited, and how long reaping may take.
const LAST_READ: Duration = Duration::from_millis(500);

/// The pause between two checks whether the leader has exited.
const EXIT_CHECK: Duration = Duration::from_millis(20);

/// Runs `program` with `arguments`, keeping its standard error only when `keep_stderr` or
/// the setup says so, and holding `talk` over its standard input and output when there is one.
pub(super) async fn supervise(
    program: &str,
    arguments: &[&str],
    setup: &Setup,
    keep_stderr: bool,
    mut talk: Option<&mut Conversation>,
) -> Run {
    if setup.is_stopped() {
        return Run::without_output(Exit::Stopped);
    }
    let Some(path) = find(program, setup) else {
        return Run::without_output(Exit::Missing);
    };
    let piped = |wanted: bool| {
        if wanted {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    let environment = ENVIRONMENT.iter().filter_map(|name| {
        let value = setup.environment.get(&OsString::from(name))?;
        Some((name, value))
    });
    let spawned = Command::new(path)
        .args(arguments)
        .current_dir("/")
        .env_clear()
        .envs(environment)
        .stdin(piped(talk.is_some()))
        .stdout(Stdio::piped())
        .stderr(piped(keep_stderr || setup.keep_stderr))
        .process_group(0)
        .spawn();
    let Ok(mut child) = spawned else {
        return Run::without_output(Exit::Failed);
    };
    let mut stdin = child.stdin.take();
    let mut output = Output {
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        ..Output::default()
    };
    let mut group = Group {
        leader: child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw),
        child,
    };
    if let Some(talk) = &talk {
        say(&mut stdin, talk.opening()).await;
    }

    let deadline = Instant::now() + setup.deadline;
    let mut answered: Option<Instant> = None;
    // `None` when the child ended by itself or has answered.
    let early = loop {
        tokio::select! {
            biased;
            () = setup.stopped() => break Some(Exit::Stopped),
            watched = group.exited() => break watched.err().map(|_| Exit::Failed),
            () = sleep_until(answered.unwrap_or(deadline)) => {
                break answered.is_none().then_some(Exit::TimedOut);
            }
            () = output.read(), if output.is_open() => {
                if output.over {
                    break Some(Exit::TooMuchOutput);
                }
                let Some(talk) = talk.as_deref_mut() else { continue };
                while let (None, Some(line)) = (answered, output.line()) {
                    match talk.hear(line) {
                        Step::Wait => {}
                        Step::Say(messages) => say(&mut stdin, messages).await,
                        Step::Done => answered = Some(Instant::now() + setup.linger),
                    }
                }
            }
        }
    };

    drop(stdin);
    let asked = early.is_some() || !group.ended_within(END_GRACE, &mut output).await;
    if asked {
        group.signal(Signal::TERM);
        if !group.ended_within(END_GRACE, &mut output).await {
            group.signal(Signal::KILL);
        }
    }
    // A left-over child may hold the output open, so its end is not waited for.
    let _ = timeout(LAST_READ, output.drain()).await;
    group.signal(Signal::KILL);
    let status = group.reap().await;
    if let Some(talk) = talk {
        while let (None, Some(line)) = (answered, output.line()) {
            if matches!(talk.hear(line), Step::Done) {
                answered = Some(Instant::now());
            }
        }
    }
    let exit = match early {
        _ if setup.is_stopped() => Exit::Stopped,
        Some(early) => early,
        None if output.over && answered.is_none() => Exit::TooMuchOutput,
        None => status,
    };
    Run {
        exit,
        raw: output.raw,
    }
}

/// The executable file `program` on the setup's `PATH`. A relative entry is skipped, because it
/// would name a file below the daemon's own directory.
fn find(program: &str, setup: &Setup) -> Option<PathBuf> {
    let path = setup.environment.get(&OsString::from("PATH"))?;
    std::env::split_paths(path)
        .filter(|entry| entry.is_absolute())
        .map(|entry| entry.join(program))
        .find(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Writes `messages`, one line each. They are short enough never to fill the pipe, and a child
/// that has closed it shows in its exit or its silence.
async fn say(stdin: &mut Option<ChildStdin>, messages: &[&str]) {
    if let Some(stdin) = stdin {
        for message in messages {
            let _ = stdin.write_all(format!("{message}\n").as_bytes()).await;
        }
    }
}

/// The child and the process group it leads.
struct Group {
    child: Child,
    /// The leader's pid while it is not reaped, and so still names its group.
    leader: Option<Pid>,
}

impl Group {
    /// Signals the whole group. A group that is gone, or whose only process has exited, refuses
    /// the signal, which leaves nothing to do.
    fn signal(&self, signal: Signal) {
        if let Some(leader) = self.leader {
            let _ = rustix::process::kill_process_group(leader, signal);
        }
    }

    /// Waits until the leader has exited, without reaping it. An error means that it cannot be
    /// waited for, so its pid may name another process and is forgotten.
    async fn exited(&mut self) -> Result<(), Errno> {
        let leader = self.leader.ok_or(Errno::CHILD)?;
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        loop {
            match rustix::process::waitid(WaitId::Pid(leader), options) {
                Ok(Some(_)) => return Ok(()),
                Ok(None) | Err(Errno::INTR) => sleep(EXIT_CHECK).await,
                Err(error) => {
                    self.leader = None;
                    return Err(error);
                }
            }
        }
    }

    /// Whether the leader exits within `grace`. Its output is read on meanwhile, so that a full
    /// pipe does not hold it.
    async fn ended_within(&mut self, grace: Duration, output: &mut Output) -> bool {
        let end = Instant::now() + grace;
        loop {
            tokio::select! {
                biased;
                _ = self.exited() => return true,
                () = sleep_until(end) => return false,
                () = output.read(), if output.is_open() => {}
            }
        }
    }

    /// Reaps the leader, after the group's last signal.
    async fn reap(&mut self) -> Exit {
        match timeout(LAST_READ, self.child.wait()).await {
            Ok(Ok(status)) => {
                self.leader = None;
                Exit::Status(status.code())
            }
            Ok(Err(_)) | Err(_) => Exit::Failed,
        }
    }
}

impl Drop for Group {
    /// Only a run dropped before its end still has a leader: the daemon went without a shutdown,
    /// or the shutdown's grace ran out.
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}

/// A run's output streams and what was read of them.
#[derive(Default)]
struct Output {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    raw: Raw,
    /// How much of the standard output [`Output::line`] has given.
    given: usize,
    /// Whether the child wrote more than [`OUTPUT_CAP`]; the rest is read and dropped.
    over: bool,
}

impl Output {
    fn is_open(&self) -> bool {
        self.stdout.is_some() || self.stderr.is_some()
    }

    /// Reads one chunk of either stream, or notices that it ended.
    async fn read(&mut self) {
        let room = OUTPUT_CAP.saturating_sub(self.raw.stdout.len() + self.raw.stderr.len());
        let fits = tokio::select! {
            fits = read_chunk(&mut self.stdout, &mut self.raw.stdout, room) => fits,
            fits = read_chunk(&mut self.stderr, &mut self.raw.stderr, room) => fits,
        };
        self.over |= !fits;
    }

    /// Reads both streams to their ends.
    async fn drain(&mut self) {
        while self.is_open() {
            self.read().await;
        }
    }

    /// The next whole line of the standard output that was not given yet, without its line feed.
    fn line(&mut self) -> Option<&[u8]> {
        let rest = &self.raw.stdout[self.given..];
        let length = rest.iter().position(|&byte| byte == b'\n')?;
        self.given += length + 1;
        Some(&rest[..length])
    }
}

/// Appends one chunk of `stream` to `kept`, or closes the stream at its end. False when the chunk
/// does not fit in `room`, and is dropped. A stream that is closed already never answers.
async fn read_chunk<R: AsyncRead + Unpin>(
    stream: &mut Option<R>,
    kept: &mut Vec<u8>,
    room: usize,
) -> bool {
    let Some(open) = stream else {
        return std::future::pending().await;
    };
    let mut chunk = [0; 8192];
    match open.read(&mut chunk).await {
        Ok(0) | Err(_) => *stream = None,
        Ok(length) if length > room => return false,
        Ok(length) => kept.extend_from_slice(&chunk[..length]),
    }
    true
}
