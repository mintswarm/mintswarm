//! One supervised turn of an attempt: the adapter's launch spawned as the leader of its own
//! process group, its output read into the adapter's reader, and the run stopped at the
//! attempt's deadline, on a stall or on the pool's shutdown.
//!
//! - **Output.** Standard output is read line by line into the reader and kept whole. Standard
//!   error is kept up to the settings' cap, with a count of the bytes dropped, and written to
//!   the turn's own log in the harness directory: `stderr.log` for the first turn and
//!   `stderr-2.log` for the corrective one. Every byte of either stream is activity.
//! - **The stop ladder.** The adapter's interrupt signal goes to the group; SIGTERM follows when
//!   the leader has not exited within the interrupt wait, and SIGKILL when it has not exited
//!   within the term wait.
//! - **The last step of every turn.** Once the leader has exited, the output is read for a short
//!   last read. SIGKILL then goes to the group, and only after that is the leader reaped, as
//!   [`crate::exec::process_group`] says.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use rustix::process::Signal;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{ChildStderr, ChildStdout};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};

use super::SupervisorSettings;
use super::recover::{boot_id, start_time};
use super::sample::{Quiet, Verdict, sample};
use crate::exec::process_group::Group;
use crate::exec::store::AttemptGroup;
use crate::harness::adapter::{HarnessAdapter, Launch, StreamReader, Transcript};

/// How long the output is still read once the leader has exited, and how long reaping may take.
const LAST_READ: Duration = Duration::from_millis(500);

/// The file in the harness directory that gets the first turn's standard error.
pub const STDERR_LOG: &str = "stderr.log";

/// The file in the harness directory that gets the corrective turn's standard error.
pub const CORRECTIVE_STDERR_LOG: &str = "stderr-2.log";

/// Why the supervisor stopped a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The attempt's wall clock ran out.
    TimedOut,
    /// The group stayed quiet for the suspicion time and the grace after it.
    Stalled,
    /// The pool shut down.
    Cancelled,
}

/// What happened during a turn, as it happens.
#[derive(Debug)]
pub(super) enum TurnEvent<'a> {
    /// The leader was spawned and leads this group.
    Group(&'a AttemptGroup),
    /// The group has been quiet this long: a stall is suspected.
    Suspect(Duration),
}

/// How a turn ended.
#[derive(Debug)]
pub(super) struct TurnEnd {
    /// What the output told.
    pub(super) transcript: Transcript,
    /// Why the supervisor stopped it, when it did.
    pub(super) stop: Option<Stop>,
    /// The whole standard output.
    pub(super) stdout: Vec<u8>,
}

/// Runs one turn of `launch` until `deadline`. Only a launch that cannot be spawned is an error;
/// every run that started ends in a [`TurnEnd`].
pub(super) async fn run_turn(
    adapter: &dyn HarnessAdapter,
    launch: &Launch,
    deadline: Instant,
    settings: &SupervisorSettings,
    shutdown: &watch::Receiver<bool>,
    stderr_log: &Path,
    events: &mut dyn FnMut(TurnEvent<'_>),
) -> std::io::Result<TurnEnd> {
    let mut command = launch.command();
    command.stderr(Stdio::piped()).process_group(0);
    let mut child = command.spawn()?;
    let spawned = Instant::now();
    let mut streams = Streams {
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        cap: settings.stderr_cap,
        ..Streams::default()
    };
    let mut group = Group::from_child(child);
    if let Some(leader) = group.leader() {
        let pgid = leader.as_raw_pid();
        events(TurnEvent::Group(&AttemptGroup {
            pgid,
            boot_id: boot_id(),
            leader_started: start_time(pgid),
        }));
    }
    let mut reader = adapter.reader();
    let mut quiet = Quiet::new(spawned.into_std(), settings.suspect_after, settings.grace);
    let mut tick = interval_at(spawned + settings.sample_every, settings.sample_every);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut shutdown = shutdown.clone();

    let stop = loop {
        tokio::select! {
            biased;
            () = stopped(&mut shutdown) => break Some(Stop::Cancelled),
            () = sleep_until(deadline) => break Some(Stop::TimedOut),
            _ = group.exited() => break None,
            () = streams.read(), if streams.is_open() => {
                if streams.active {
                    quiet.activity(std::time::Instant::now());
                }
                streams.feed(&mut *reader);
            }
            _ = tick.tick() => {
                let Some(leader) = group.leader() else { continue };
                let now = std::time::Instant::now();
                match quiet.sample(sample(leader.as_raw_pid()), now) {
                    Some(Verdict::Suspect) => events(TurnEvent::Suspect(quiet.quiet_for(now))),
                    Some(Verdict::Stalled) => break Some(Stop::Stalled),
                    None => {}
                }
            }
        }
    };

    if stop.is_some() {
        group.signal(adapter.interrupt_signal());
        if !ended_within(
            &mut group,
            settings.interrupt_wait,
            &mut streams,
            &mut *reader,
        )
        .await
        {
            group.signal(Signal::TERM);
            if !ended_within(&mut group, settings.term_wait, &mut streams, &mut *reader).await {
                group.signal(Signal::KILL);
            }
        }
    }
    // A left-over member may hold the output open, so its end is not waited for.
    let _ = timeout(LAST_READ, streams.drain(&mut *reader)).await;
    group.signal(Signal::KILL);
    let _ = group.reap(LAST_READ).await;
    streams.finish(&mut *reader);
    write_stderr(stderr_log, &streams);
    Ok(TurnEnd {
        transcript: reader.finish(),
        stop,
        stdout: streams.stdout_raw,
    })
}

/// Waits until the pool shuts down. A pool that is gone without shutting down never stops the
/// turn: its drop sets the shutdown before the sender goes.
async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    if shutdown.wait_for(|stop| *stop).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Whether the leader of `group` exits within `grace`. The output is read on meanwhile, so that
/// a full pipe does not hold it.
async fn ended_within(
    group: &mut Group,
    grace: Duration,
    streams: &mut Streams,
    reader: &mut dyn StreamReader,
) -> bool {
    let end = Instant::now() + grace;
    loop {
        tokio::select! {
            biased;
            _ = group.exited() => return true,
            () = sleep_until(end) => return false,
            () = streams.read(), if streams.is_open() => streams.feed(reader),
        }
    }
}

/// Writes the kept standard error, and the count of the bytes dropped, to `path`. A failed write
/// loses only the log.
fn write_stderr(path: &Path, streams: &Streams) {
    let mut text = streams.stderr_kept.clone();
    if streams.stderr_dropped > 0 {
        text.extend_from_slice(
            format!("\n[{} more bytes dropped]\n", streams.stderr_dropped).as_bytes(),
        );
    }
    if let Err(error) = std::fs::write(path, text) {
        tracing::warn!(path = %path.display(), error = %error, "the harness's stderr was not kept");
    }
}

/// A turn's output streams and what was read of them.
#[derive(Default)]
struct Streams {
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
    /// The whole standard output.
    stdout_raw: Vec<u8>,
    /// How much of the standard output the reader has been given.
    given: usize,
    /// The standard error kept, at most `cap` bytes.
    stderr_kept: Vec<u8>,
    /// The standard error bytes beyond `cap`.
    stderr_dropped: u64,
    cap: usize,
    /// Whether the last read got bytes.
    active: bool,
}

impl Streams {
    fn is_open(&self) -> bool {
        self.stdout.is_some() || self.stderr.is_some()
    }

    /// Reads one chunk of either stream, or notices that it ended.
    async fn read(&mut self) {
        let mut out = [0; 8192];
        let mut err = [0; 8192];
        let (got, is_stdout) = tokio::select! {
            got = read_chunk(&mut self.stdout, &mut out) => (got, true),
            got = read_chunk(&mut self.stderr, &mut err) => (got, false),
        };
        self.active = got > 0;
        let bytes = if is_stdout { &out[..got] } else { &err[..got] };
        if is_stdout {
            self.stdout_raw.extend_from_slice(bytes);
        } else {
            let room = self.cap.saturating_sub(self.stderr_kept.len());
            let kept = bytes.len().min(room);
            self.stderr_kept.extend_from_slice(&bytes[..kept]);
            self.stderr_dropped += (bytes.len() - kept) as u64;
        }
    }

    /// Reads both streams to their ends.
    async fn drain(&mut self, reader: &mut dyn StreamReader) {
        while self.is_open() {
            self.read().await;
            self.feed(reader);
        }
    }

    /// Gives the reader every whole line of the standard output it was not given yet.
    fn feed(&mut self, reader: &mut dyn StreamReader) {
        while let Some(length) = self.stdout_raw[self.given..]
            .iter()
            .position(|&byte| byte == b'\n')
        {
            let line = &self.stdout_raw[self.given..self.given + length];
            reader.line(&String::from_utf8_lossy(line));
            self.given += length + 1;
        }
    }

    /// Gives the reader the last line, when the output ended without a line feed.
    fn finish(&mut self, reader: &mut dyn StreamReader) {
        self.feed(reader);
        if self.given < self.stdout_raw.len() {
            reader.line(&String::from_utf8_lossy(&self.stdout_raw[self.given..]));
            self.given = self.stdout_raw.len();
        }
    }
}

/// Reads one chunk of `stream` into `chunk` and returns its length, or closes the stream at its
/// end and returns 0. A stream that is closed already never answers.
async fn read_chunk<R: AsyncRead + Unpin>(stream: &mut Option<R>, chunk: &mut [u8]) -> usize {
    let Some(open) = stream else {
        return std::future::pending().await;
    };
    match open.read(chunk).await {
        Ok(0) | Err(_) => {
            *stream = None;
            0
        }
        Ok(length) => length,
    }
}
