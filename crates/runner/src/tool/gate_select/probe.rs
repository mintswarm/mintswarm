//! The toolchain probes: the merge base's `pipeline.gates.toolchain` commands, run once per
//! selection, whose outcome enters every gate key.
//!
//! [`run_all`] gives the host, `<os>-<arch>` from the platform the runner was built for, and each
//! probe with its [`probe_hash`]. Each probe is split like a gate command and run without a
//! shell, in the working directory, with stdin closed, under the runner's neutral environment
//! (`PATH` and the other variables kept) plus `RUSTUP_AUTO_INSTALL=0`, so that a missing rustup
//! toolchain hashes as a failure instead of being installed. It runs in its own process group.
//!
//! One deadline, [`LIMIT`], bounds the exit and both pipe readers. At the deadline the process
//! group gets SIGKILL:
//!
//! - while the child is still unreaped, so that its pid still holds the group id, and the child
//!   is then reaped;
//! - after the child was reaped, only while a reader is still pending: some process still holds
//!   the pipe, normally a grandchild in the group, and a group id is not reused while the group
//!   has members. A group with no member left (`ESRCH`) means there is nothing to kill.
//!
//! The readers are left detached, and the probe hashes as timed out, a child that exited while a
//! grandchild holds a pipe included. A probe that does not split or start hashes as not started,
//! one a signal ended as signalled, one whose stdout or stderr cannot be read to its end as read
//! failed, and one that prints more than [`CAP`] on either stream as over the limit. A read that
//! a signal interrupts is retried, not counted as a failure.

use std::io::{self, ErrorKind, Read};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use mintswarm_config::shlex_split;
use mintswarm_rules::gate_select::key::probe_hash;
use mintswarm_rules::gate_select::{ProbeStatus, Toolchain};

use crate::exec::git::remove_dropped_env;

/// How long a probe may run.
pub const LIMIT: Duration = Duration::from_secs(30);
/// How many bytes a probe may print on each stream.
pub const CAP: usize = 1 << 20;
/// How often the child's exit is polled while it runs.
const POLL: Duration = Duration::from_millis(10);

/// How one probe ended, with what it printed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    /// How it ended.
    pub status: ProbeStatus,
    /// Its stdout; empty unless it exited or a signal ended it.
    pub stdout: Vec<u8>,
    /// Its stderr; empty unless it exited or a signal ended it.
    pub stderr: Vec<u8>,
}

impl Probe {
    fn failed(status: ProbeStatus) -> Probe {
        Probe {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }
}

/// The host and each of `commands`, in order, with the hash of its run in `cwd`.
pub fn run_all(commands: &[String], cwd: &Path) -> Toolchain {
    Toolchain {
        host: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        probes: commands
            .iter()
            .map(|command| {
                let probe = run_one(command, cwd, LIMIT, CAP);
                let hash = probe_hash(probe.status, &probe.stdout, &probe.stderr);
                (command.clone(), hash)
            })
            .collect(),
    }
}

/// Which stream a reader read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stream {
    Stdout,
    Stderr,
}

/// Runs `command` in `cwd`, as the module describes, within `limit`, keeping at most `cap`
/// bytes of each stream.
pub fn run_one(command: &str, cwd: &Path, limit: Duration, cap: usize) -> Probe {
    let Ok(words) = shlex_split(command) else {
        return Probe::failed(ProbeStatus::NotStarted);
    };
    let Some((program, args)) = words.split_first() else {
        return Probe::failed(ProbeStatus::NotStarted);
    };
    let mut process = Command::new(program);
    remove_dropped_env(&mut process);
    process
        .args(args)
        .env("RUSTUP_AUTO_INSTALL", "0")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let deadline = Instant::now() + limit;
    let Ok(mut child) = process.spawn() else {
        return Probe::failed(ProbeStatus::NotStarted);
    };
    let (sender, receiver) = mpsc::channel();
    let pipes = [
        child
            .stdout
            .take()
            .map(|pipe| (Stream::Stdout, Box::new(pipe) as Box<dyn Read + Send>)),
        child
            .stderr
            .take()
            .map(|pipe| (Stream::Stderr, Box::new(pipe) as Box<dyn Read + Send>)),
    ];
    for (stream, pipe) in pipes.into_iter().flatten() {
        let sender = sender.clone();
        std::thread::spawn(move || {
            let _ = sender.send((stream, drain(pipe, cap)));
        });
    }
    drop(sender);
    match wait(&mut child, &receiver, deadline) {
        Ok((status, stdout, stderr)) => finished(status, stdout, stderr),
        Err(Pending { reader }) => {
            let group = rustix::process::Pid::from_child(&child);
            if matches!(child.try_wait(), Ok(None)) {
                // The child is unreaped, so its pid still names its process group.
                kill_group(group);
                let _ = child.wait();
            } else if reader {
                // A process still holds a pipe, so the group normally still has a member.
                kill_group(group);
            }
            Probe::failed(ProbeStatus::TimedOut)
        }
    }
}

/// Sends SIGKILL to the process group `group`; a group with no member left is nothing to do.
fn kill_group(group: rustix::process::Pid) {
    match rustix::process::kill_process_group(group, rustix::process::Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(error) => tracing::warn!(error = %error, "cannot kill a toolchain probe's group"),
    }
}

/// What was still awaited at the deadline.
struct Pending {
    /// Whether a pipe reader had not finished.
    reader: bool,
}

/// What a reader gives: the bytes kept, and whether the stream went past the cap; or the error
/// that stopped the read before the end of the stream.
type Drained = io::Result<(Vec<u8>, bool)>;

/// Reads `pipe` to its end, keeping at most `cap` bytes; an interrupted read is retried, and any
/// other read error is returned.
fn drain(mut pipe: Box<dyn Read + Send>, cap: usize) -> Drained {
    let mut kept = Vec::new();
    let mut over = false;
    let mut buffer = [0u8; 8192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
            Ok(read) => {
                let room = cap.saturating_sub(kept.len());
                if read > room {
                    over = true;
                }
                kept.extend_from_slice(&buffer[..read.min(room)]);
            }
        }
    }
    Ok((kept, over))
}

/// The child's exit and both streams, or what was still pending when the deadline came first.
fn wait(
    child: &mut Child,
    receiver: &Receiver<(Stream, Drained)>,
    deadline: Instant,
) -> Result<(ExitStatus, Drained, Drained), Pending> {
    let mut status = None;
    let mut stdout = None;
    let mut stderr = None;
    loop {
        if status.is_none()
            && let Ok(Some(exited)) = child.try_wait()
        {
            status = Some(exited);
        }
        if let (Some(exited), true, true) = (status, stdout.is_some(), stderr.is_some())
            && let (Some(out), Some(err)) = (stdout.take(), stderr.take())
        {
            return Ok((exited, out, err));
        }
        let left = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero());
        let Some(left) = left else {
            return Err(Pending {
                reader: stdout.is_none() || stderr.is_none(),
            });
        };
        let slice = if status.is_none() {
            left.min(POLL)
        } else {
            left
        };
        match receiver.recv_timeout(slice) {
            Ok((Stream::Stdout, drained)) => stdout = Some(drained),
            Ok((Stream::Stderr, drained)) => stderr = Some(drained),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // Both readers are done; only the exit is left to wait for.
                if status.is_none() {
                    std::thread::sleep(left.min(POLL));
                }
            }
        }
    }
}

/// The probe of a child that ended with `status` and printed `stdout` and `stderr`.
/// A stream that could not be read to its end makes the probe a read failure, whatever its exit.
fn finished(status: ExitStatus, stdout: Drained, stderr: Drained) -> Probe {
    let (Ok((stdout, over_out)), Ok((stderr, over_err))) = (stdout, stderr) else {
        return Probe::failed(ProbeStatus::ReadFailed);
    };
    if over_out || over_err {
        return Probe::failed(ProbeStatus::OutputOverLimit);
    }
    // On Unix a status without a code is one a signal ended.
    let status = status
        .code()
        .map_or(ProbeStatus::Signalled, ProbeStatus::Exited);
    Probe {
        status,
        stdout,
        stderr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(200);

    fn here() -> std::path::PathBuf {
        std::env::current_dir().expect("a working directory")
    }

    #[test]
    fn a_missing_binary_does_not_start() {
        let probe = run_one("msw-no-such-probe-binary --version", &here(), SHORT, CAP);
        assert_eq!(probe, Probe::failed(ProbeStatus::NotStarted));
        let probe = run_one("echo 'unclosed", &here(), SHORT, CAP);
        assert_eq!(probe.status, ProbeStatus::NotStarted);
    }

    #[test]
    fn a_slow_probe_times_out_within_the_deadline() {
        let started = Instant::now();
        let probe = run_one("sleep 5", &here(), SHORT, CAP);
        assert_eq!(probe, Probe::failed(ProbeStatus::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_grandchild_holding_a_pipe_times_out_and_is_killed() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let pid_file = dir.path().join("grandchild.pid");
        let command = format!(
            "sh -c 'sleep 5 & echo $! > \"$0\"; echo x' {}",
            pid_file.display()
        );
        let started = Instant::now();
        let probe = run_one(&command, &here(), SHORT, CAP);
        assert_eq!(probe, Probe::failed(ProbeStatus::TimedOut));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .expect("the grandchild wrote its pid")
            .trim()
            .parse()
            .expect("a pid");
        let pid = rustix::process::Pid::from_raw(pid).expect("a non-zero pid");
        // The killed grandchild is reparented and reaped shortly; until then it is a zombie.
        let gone = (0..200).any(|_| {
            let gone = rustix::process::test_kill_process(pid).is_err();
            if !gone {
                std::thread::sleep(Duration::from_millis(10));
            }
            gone
        });
        assert!(gone, "the grandchild {pid:?} still runs");
    }

    #[test]
    fn a_probe_a_signal_ends_is_signalled() {
        let probe = run_one(
            "sh -c 'kill -KILL $$'",
            &here(),
            Duration::from_secs(10),
            CAP,
        );
        assert_eq!(probe.status, ProbeStatus::Signalled);
    }

    #[test]
    fn output_over_the_cap_is_over_the_limit() {
        let probe = run_one("echo hello", &here(), Duration::from_secs(10), 4);
        assert_eq!(probe, Probe::failed(ProbeStatus::OutputOverLimit));
    }

    #[test]
    fn an_exit_keeps_its_code_and_output() {
        let probe = run_one("echo hello", &here(), Duration::from_secs(10), CAP);
        assert_eq!(
            probe,
            Probe {
                status: ProbeStatus::Exited(0),
                stdout: b"hello\n".to_vec(),
                stderr: Vec::new(),
            }
        );
    }

    /// A reader that gives `steps` in turn, then the end of the stream.
    struct Steps(std::collections::VecDeque<io::Result<&'static [u8]>>);

    impl Read for Steps {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            match self.0.pop_front() {
                None => Ok(0),
                Some(Err(error)) => Err(error),
                Some(Ok(bytes)) => {
                    buffer[..bytes.len()].copy_from_slice(bytes);
                    Ok(bytes.len())
                }
            }
        }
    }

    fn steps(items: Vec<io::Result<&'static [u8]>>) -> Box<dyn Read + Send> {
        Box::new(Steps(items.into()))
    }

    #[test]
    fn drain_retries_interrupted_reads_and_returns_other_errors() {
        let interrupted = steps(vec![
            Ok(b"he"),
            Err(io::Error::from(ErrorKind::Interrupted)),
            Ok(b"llo"),
        ]);
        assert_eq!(
            drain(interrupted, CAP).expect("an interrupted read is retried"),
            (b"hello".to_vec(), false)
        );
        let failed = steps(vec![Ok(b"he"), Err(io::Error::other("the pipe broke"))]);
        assert!(drain(failed, CAP).is_err());
    }

    #[test]
    fn a_failed_read_hashes_as_a_read_failure() {
        use std::os::unix::process::ExitStatusExt;

        let exited = ExitStatus::from_raw(0);
        let read = || -> Drained { Ok((b"hello\n".to_vec(), false)) };
        let failed = || -> Drained { Err(io::Error::other("the pipe broke")) };
        assert_eq!(
            finished(exited, failed(), read()),
            Probe::failed(ProbeStatus::ReadFailed)
        );
        assert_eq!(
            finished(exited, read(), failed()),
            Probe::failed(ProbeStatus::ReadFailed)
        );
        assert_eq!(
            finished(exited, failed(), Ok((Vec::new(), true))),
            Probe::failed(ProbeStatus::ReadFailed)
        );
        assert_eq!(
            finished(exited, read(), Ok((Vec::new(), false))).status,
            ProbeStatus::Exited(0)
        );
    }

    #[test]
    fn the_host_is_os_and_architecture() {
        let toolchain = run_all(&["echo hello".to_owned()], &here());
        assert_eq!(
            toolchain.host,
            format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
        );
        assert_eq!(
            toolchain.probes,
            [(
                "echo hello".to_owned(),
                probe_hash(ProbeStatus::Exited(0), b"hello\n", b"")
            )]
        );
    }
}
