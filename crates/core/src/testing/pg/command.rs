//! Running a program with a limit: a program that does not end in time is killed and reaped, and
//! the error names the step it was run for.
//!
//! Output goes to unnamed temporary files, never through pipes: a program cannot block on a full
//! pipe, and a process it leaves behind cannot hold the harness by keeping one open.

use std::fs::File;
use std::io::{Read, Seek};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use super::PgHarnessError;

/// How long to wait between two looks at a running program.
const POLL_INTERVAL: Duration = Duration::from_millis(10);
/// How long a killed program is waited for.
const REAP_LIMIT: Duration = Duration::from_secs(5);

/// Starts `command`.
pub(crate) fn spawn(command: &mut Command) -> Result<Child, PgHarnessError> {
    command.spawn().map_err(|source| PgHarnessError::Spawn {
        program: command.get_program().display().to_string(),
        source,
    })
}

/// Runs `command` with its standard input closed and returns its exit status.
pub(crate) fn status(
    step: &str,
    command: &mut Command,
    limit: Duration,
) -> Result<ExitStatus, PgHarnessError> {
    let mut child = spawn(command.stdin(Stdio::null()))?;
    finish(step, &mut child, limit)
}

/// Runs `command` as [`status`] does and returns what it wrote as well.
pub(crate) fn output(
    step: &str,
    command: &mut Command,
    limit: Duration,
) -> Result<Output, PgHarnessError> {
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    command
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?);
    let status = status(step, command, limit)?;
    Ok(Output {
        status,
        stdout: contents(stdout)?,
        stderr: contents(stderr)?,
    })
}

/// Waits for `child` to end. At the limit it is killed, and the error names `step`.
pub(crate) fn finish(
    step: &str,
    child: &mut Child,
    limit: Duration,
) -> Result<ExitStatus, PgHarnessError> {
    if let Some(status) = wait(child, limit)? {
        return Ok(status);
    }
    kill(child);
    Err(PgHarnessError::TimedOut {
        step: step.to_owned(),
        waited: limit,
    })
}

/// Kills `child` and reaps it. One that is still not reaped after [`REAP_LIMIT`] is left.
pub(crate) fn kill(child: &mut Child) {
    // Best effort: the error that led here is the one worth reporting.
    let _ = child.kill();
    let _ = wait(child, REAP_LIMIT);
}

/// Polls `child` until it ends, or gives `None` at the limit.
fn wait(child: &mut Child, limit: Duration) -> std::io::Result<Option<ExitStatus>> {
    let begun = Instant::now();
    loop {
        let status = child.try_wait()?;
        if status.is_some() || begun.elapsed() >= limit {
            return Ok(status);
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// The whole of `file`, which a program has written to.
fn contents(mut file: File) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Writes an executable `sh` script named `name` in `dir`, to stand in for a program.
#[cfg(test)]
pub(crate) fn fake(dir: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    #[test]
    fn output_larger_than_a_pipe_is_read_whole() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "head -c 1000000 /dev/zero; echo problem >&2; exit 3"]);
        let output = output("a long answer", &mut command, Duration::from_secs(30)).unwrap();
        assert_eq!(output.stdout.len(), 1_000_000);
        assert_eq!(output.stderr, b"problem\n");
        assert_eq!(output.status.code(), Some(3));
    }

    #[test]
    fn a_silent_program_is_killed_reaped_and_named() {
        let mut child = spawn(Command::new("sleep").arg("60")).unwrap();
        let err = finish("a silent program", &mut child, Duration::from_millis(200)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "gave up after 200ms waiting for a silent program"
        );
        let status = child.try_wait().unwrap().expect("the child is reaped");
        assert_eq!(status.signal(), Some(9));
    }

    #[test]
    fn a_process_left_behind_does_not_hold_the_harness() {
        let begun = Instant::now();
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30 & echo done"]);
        let output = output("a short answer", &mut command, Duration::from_secs(20)).unwrap();
        assert_eq!(output.stdout, b"done\n");
        assert!(begun.elapsed() < Duration::from_secs(30));
    }
}
