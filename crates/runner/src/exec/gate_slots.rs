//! The machine's gate slots: how many gate runs may run at once on one machine, and the fair,
//! bounded wait for a free one.
//!
//! **Settings.** [`resolve`] takes each setting from the first source that has it: the
//! environment ([`SLOTS_ENV`], [`WAIT_ENV`]), then `runner.yaml` in the given directory, read
//! only when some setting is not overridden, then the default: [`default_slots`] and
//! [`DEFAULT_GATE_WAIT`]. [`resolve_here`] does so for this process.
//!
//! **Slots.** A slot is an exclusive `flock` on `slot-<i>`, for `i` below the slot count, in
//! `<root>/mintswarm-<uid>/gate-slots`, a per-user directory outside every clone, so that every
//! clone and the runner's own work roots share them. The kernel drops the lock when its holder
//! exits or dies, so a dead holder needs no cleanup step. [`SLOT_ROOT`] is the root in
//! production.
//!
//! **Queue.** Waiters keep arrival order on a chained queue. Under the lock of the file `queue`,
//! which holds the next ticket number, a waiter removes the `wait-<n>` files whose holders died,
//! takes a ticket and creates, locks and stamps its own `wait-<ticket>`. It is the head of the
//! queue once no wait file with a smaller ticket is still locked, and only the head tries the
//! slots, so a later arrival never overtakes it. Every wait polls with try-locks, backing off
//! from 5 ms to 200 ms, under one deadline from the start of [`GateSlots::acquire`]; reaching it
//! is [`Unusable`], exit class 2. The holder pids written into the files are only ever read back
//! from them, for the notice and the deadline line.
//!
//! Every file is opened relative to the verified directory, never through a symbolic link, and
//! close-on-exec, and every lock is checked once taken: the locked file must still be the one
//! the name points to.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::num::{NonZeroU32, NonZeroUsize};
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mintswarm_config::{RunnerConfig, load_runner_config};
use mintswarm_rules::exit::Unusable;
use rustix::fs::{AtFlags, FileType, FlockOperation, Mode, OFlags};
use rustix::io::Errno;

use crate::runner_dir::RUNNER_YAML;

/// The environment variable that overrides the slot count.
pub const SLOTS_ENV: &str = "MSW_GATE_SLOTS";

/// The environment variable that overrides the wait deadline, in whole seconds.
pub const WAIT_ENV: &str = "MSW_GATE_WAIT_SECS";

/// The wait deadline when no source gives one.
pub const DEFAULT_GATE_WAIT: Duration = Duration::from_secs(1800);

/// The directory the per-user slot directory is created in, in production.
pub const SLOT_ROOT: &str = "/tmp";

/// The first and the longest pause between two polls.
const BACKOFF: (Duration, Duration) = (Duration::from_millis(5), Duration::from_millis(200));

/// The name of the ticket lock.
const QUEUE: &str = "queue";

/// The prefix of a waiter's file.
const WAIT_PREFIX: &str = "wait-";

/// The prefix of a slot's file.
const SLOT_PREFIX: &str = "slot-";

/// How many gate runs may hold a slot at once, and how long a run waits for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateSlotSettings {
    /// The number of slots.
    pub slots: NonZeroU32,
    /// The deadline of a wait, from its start.
    pub wait: Duration,
}

/// The default slot count: a quarter of the CPUs, rounded down, and at least 1; 1 when the CPU
/// count is unknown.
pub fn default_slots(cpus: Option<NonZeroUsize>) -> NonZeroU32 {
    let quarter = cpus.map_or(0, |cpus| cpus.get() / 4);
    u32::try_from(quarter)
        .ok()
        .and_then(NonZeroU32::new)
        .unwrap_or(NonZeroU32::MIN)
}

/// The settings from the first source that has each: `env` ([`SLOTS_ENV`], [`WAIT_ENV`]), then
/// `runner.yaml` in `dir`, then [`default_slots`] of `cpus` and [`DEFAULT_GATE_WAIT`].
///
/// `runner.yaml` is read only when some setting is not overridden, and is then validated as a
/// whole. An override that is not a positive integer, or a wait above
/// [`RunnerConfig::MAX_GATE_WAIT`], is [`Unusable`] naming the variable, and a `runner.yaml`
/// that cannot be read or is not a valid runner config is [`Unusable`] as
/// `runner.yaml: <error>`.
pub fn resolve(
    env: &dyn Fn(&str) -> Option<OsString>,
    dir: &Path,
    cpus: Option<NonZeroUsize>,
) -> Result<GateSlotSettings, Unusable> {
    let slots = env(SLOTS_ENV)
        .map(|value| positive(SLOTS_ENV, &value))
        .transpose()?
        .map(|n| {
            u32::try_from(n)
                .ok()
                .and_then(NonZeroU32::new)
                .ok_or_else(|| Unusable::new(format!("{SLOTS_ENV}: {n} is too large")))
        })
        .transpose()?;
    let wait = env(WAIT_ENV)
        .map(|value| positive(WAIT_ENV, &value))
        .transpose()?
        .map(|n| {
            Some(Duration::from_secs(n))
                .filter(|wait| *wait <= RunnerConfig::MAX_GATE_WAIT)
                .ok_or_else(|| {
                    Unusable::new(format!(
                        "{WAIT_ENV}: {n} is above the longest wait, {} s",
                        RunnerConfig::MAX_GATE_WAIT.as_secs()
                    ))
                })
        })
        .transpose()?;
    let (file_slots, file_wait) = if slots.is_some() && wait.is_some() {
        (None, None)
    } else {
        match read_runner_yaml(dir)? {
            Some(config) => (config.gate_slots(), config.gate_wait()),
            None => (None, None),
        }
    };
    Ok(GateSlotSettings {
        slots: slots.or(file_slots).unwrap_or_else(|| default_slots(cpus)),
        wait: wait.or(file_wait).unwrap_or(DEFAULT_GATE_WAIT),
    })
}

/// [`resolve`] with this process's environment, working directory and CPU count.
pub fn resolve_here() -> Result<GateSlotSettings, Unusable> {
    let dir = std::env::current_dir()
        .map_err(|e| Unusable::new(format!("cannot read the working directory: {e}")))?;
    let cpus = std::thread::available_parallelism().ok();
    resolve(&|name| std::env::var_os(name), &dir, cpus)
}

/// The override `value` of `name` as an integer of 1 or more.
fn positive(name: &str, value: &OsString) -> Result<u64, Unusable> {
    value
        .to_str()
        .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|text| text.parse::<u64>().ok())
        .filter(|&n| n >= 1)
        .ok_or_else(|| {
            Unusable::new(format!(
                "{name}: must be an integer of 1 or more, not {:?}",
                value.to_string_lossy()
            ))
        })
}

/// The runner config in `dir`'s `runner.yaml`, `None` when there is none.
fn read_runner_yaml(dir: &Path) -> Result<Option<RunnerConfig>, Unusable> {
    let text = match std::fs::read_to_string(dir.join(RUNNER_YAML)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Unusable::new(format!("{RUNNER_YAML}: {e}"))),
    };
    load_runner_config(&text)
        .map(Some)
        .map_err(|e| Unusable::new(format!("{RUNNER_YAML}: {e}")))
}

/// The slot directory of one user, opened and verified.
#[derive(Debug)]
pub struct GateSlots {
    dir: File,
    path: PathBuf,
    settings: GateSlotSettings,
}

/// A held gate slot; dropping it frees the slot.
#[derive(Debug)]
pub struct GateSlot {
    file: File,
    index: u32,
    path: PathBuf,
}

impl GateSlot {
    /// The slot's index, from 0.
    pub fn index(&self) -> u32 {
        self.index
    }

    /// The slot's lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The open lock file, for the tests of its flags.
    #[cfg(test)]
    pub(crate) fn file(&self) -> &File {
        &self.file
    }
}

impl Drop for GateSlot {
    fn drop(&mut self) {
        // Empty the pid before the close releases the lock.
        let _ = self.file.set_len(0);
    }
}

/// What a try-lock gave.
#[derive(Debug)]
pub(crate) enum Lock {
    /// The lock is held, on the file the name points to.
    Held(File),
    /// Another open file holds it.
    Busy,
    /// The name no longer points to the locked file; try again.
    Replaced,
    /// The name does not exist: it was not to be created, or it was removed between the
    /// exclusive create and the reopen.
    Gone,
}

impl GateSlots {
    /// Opens the slot directory `<root>/mintswarm-<uid>/gate-slots`, creating each level with
    /// mode 0700.
    ///
    /// Each level is opened without following a symbolic link and must be a directory owned by
    /// this user; it is then set to mode 0700. Anything else is [`Unusable`].
    pub fn open(root: &Path, settings: GateSlotSettings) -> Result<GateSlots, Unusable> {
        let uid = rustix::process::getuid().as_raw();
        let mut path = root.to_path_buf();
        let mut dir: OwnedFd = rustix::fs::open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| failure(&path, "cannot open", e))?;
        for name in [format!("mintswarm-{uid}"), "gate-slots".to_owned()] {
            path.push(&name);
            match rustix::fs::mkdirat(&dir, name.as_str(), Mode::from_raw_mode(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(e) => return Err(failure(&path, "cannot create", e)),
            }
            let level = rustix::fs::openat(
                &dir,
                name.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| match e {
                Errno::LOOP | Errno::NOTDIR => {
                    Unusable::new(format!("{} is not a directory", path.display()))
                }
                e => failure(&path, "cannot open", e),
            })?;
            let stat = rustix::fs::fstat(&level).map_err(|e| failure(&path, "cannot stat", e))?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
                return Err(Unusable::new(format!(
                    "{} is not a directory",
                    path.display()
                )));
            }
            if stat.st_uid != uid {
                return Err(Unusable::new(format!(
                    "{} is owned by uid {}, not {uid}",
                    path.display(),
                    stat.st_uid
                )));
            }
            rustix::fs::fchmod(&level, Mode::from_raw_mode(0o700))
                .map_err(|e| failure(&path, "cannot set the mode of", e))?;
            dir = level;
        }
        Ok(GateSlots {
            dir: File::from(dir),
            path,
            settings,
        })
    }

    /// The slot directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Waits in arrival order for a free slot and takes it.
    ///
    /// The first time it has to wait after taking its ticket, it writes one line to `notice`
    /// naming the lock it waits on and that lock's holder pid. When the wait reaches
    /// `settings.wait` from the start of the call it returns [`Unusable`], one line naming the
    /// lock it was waiting on; it leaves the queue in every case. A deadline too far ahead for
    /// the clock is [`Unusable`] before anything is touched.
    pub fn acquire(&self, notice: &mut dyn Write) -> Result<GateSlot, Unusable> {
        let mut wait = Wait::new(self.settings.wait).ok_or_else(|| {
            Unusable::new(format!(
                "the gate slot wait of {} s is too long for the clock",
                self.settings.wait.as_secs_f64()
            ))
        })?;
        let entry = self.join_queue(&mut wait)?;
        let mut noticed = false;
        loop {
            let blocker = match self.earlier_waiter(entry.ticket)? {
                Some(blocker) => blocker,
                None => match self.free_slot()? {
                    Ok(slot) => {
                        drop(entry);
                        return Ok(slot);
                    }
                    Err(blocker) => blocker,
                },
            };
            let pid = self.holder_pid(&blocker);
            if !noticed {
                noticed = true;
                let _ = writeln!(
                    notice,
                    "waiting for a gate slot: {} is held by pid {pid}",
                    self.path.join(&blocker).display()
                );
                let _ = notice.flush();
            }
            if !wait.pause() {
                return Err(self.deadline(&blocker, &pid));
            }
        }
    }

    /// Takes the ticket lock, sweeps the dead waiters, and enters the queue with the next
    /// ticket.
    fn join_queue(&self, wait: &mut Wait) -> Result<QueueEntry<'_>, Unusable> {
        let queue = loop {
            match self.try_lock(QUEUE, true, FlockOperation::NonBlockingLockExclusive)? {
                Lock::Held(file) => break file,
                Lock::Busy | Lock::Replaced | Lock::Gone => {
                    if !wait.pause() {
                        return Err(self.deadline(QUEUE, "unknown"));
                    }
                }
            }
        };
        let mut highest = None;
        for (ticket, name) in self.waiters()? {
            match self.try_lock(&name, false, FlockOperation::NonBlockingLockExclusive)? {
                Lock::Gone => {}
                Lock::Held(_dead) => {
                    match rustix::fs::unlinkat(&self.dir, name.as_str(), AtFlags::empty()) {
                        Ok(()) | Err(Errno::NOENT) => {}
                        Err(e) => return Err(failure(&self.path.join(&name), "cannot remove", e)),
                    }
                }
                Lock::Busy | Lock::Replaced => highest = highest.max(Some(ticket)),
            }
        }
        let mut text = String::new();
        (&queue)
            .read_to_string(&mut text)
            .map_err(|e| self.io_failure(QUEUE, "cannot read", e))?;
        let counter = text.trim().parse::<u64>().unwrap_or(0);
        let ticket = counter.max(highest.map_or(0, |n| n.saturating_add(1)));
        stamp(&queue, &ticket.saturating_add(1).to_string())
            .map_err(|e| self.io_failure(QUEUE, "cannot write", e))?;
        let name = format!("{WAIT_PREFIX}{ticket}");
        let file = match self.try_lock(&name, true, FlockOperation::NonBlockingLockExclusive)? {
            Lock::Held(file) => file,
            Lock::Busy | Lock::Replaced | Lock::Gone => {
                return Err(Unusable::new(format!(
                    "{} is locked by another waiter",
                    self.path.join(&name).display()
                )));
            }
        };
        let entry = QueueEntry {
            slots: self,
            name,
            ticket,
            file,
        };
        stamp(&entry.file, &std::process::id().to_string())
            .map_err(|e| self.io_failure(&entry.name, "cannot write", e))?;
        drop(queue);
        Ok(entry)
    }

    /// The tickets and names of the wait files, by ticket.
    fn waiters(&self) -> Result<Vec<(u64, String)>, Unusable> {
        let dir = rustix::fs::Dir::read_from(&self.dir)
            .map_err(|e| failure(&self.path, "cannot list", e))?;
        let mut waiters = Vec::new();
        for entry in dir {
            let entry = entry.map_err(|e| failure(&self.path, "cannot list", e))?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            if let Some(ticket) = name
                .strip_prefix(WAIT_PREFIX)
                .and_then(|n| n.parse::<u64>().ok())
            {
                waiters.push((ticket, name.to_owned()));
            }
        }
        waiters.sort();
        Ok(waiters)
    }

    /// The name of the nearest wait file before `ticket` whose holder still waits, if any.
    fn earlier_waiter(&self, ticket: u64) -> Result<Option<String>, Unusable> {
        let mut nearest = None;
        for (earlier, name) in self.waiters()? {
            if earlier >= ticket {
                break;
            }
            match self.try_lock(&name, false, FlockOperation::NonBlockingLockShared)? {
                // Its holder died or left; the shared lock is dropped at once.
                Lock::Held(_) | Lock::Gone => {}
                Lock::Busy | Lock::Replaced => nearest = Some(name),
            }
        }
        Ok(nearest)
    }

    /// The first free slot, taken and stamped, or the name of the first held one.
    fn free_slot(&self) -> Result<Result<GateSlot, String>, Unusable> {
        let mut first_held = None;
        for index in 0..self.settings.slots.get() {
            let name = format!("{SLOT_PREFIX}{index}");
            match self.try_lock(&name, true, FlockOperation::NonBlockingLockExclusive)? {
                Lock::Held(file) => {
                    stamp(&file, &std::process::id().to_string())
                        .map_err(|e| self.io_failure(&name, "cannot write", e))?;
                    return Ok(Ok(GateSlot {
                        file,
                        index,
                        path: self.path.join(&name),
                    }));
                }
                Lock::Busy | Lock::Replaced | Lock::Gone => {
                    first_held.get_or_insert(name);
                }
            }
        }
        Ok(Err(first_held.unwrap_or_else(|| format!("{SLOT_PREFIX}0"))))
    }

    /// Opens `name`, creating it with mode 0600 when `create`, and try-locks it with `op`;
    /// [`Lock::Gone`] when it does not exist and is not created, or when it was removed between
    /// the exclusive create and the reopen.
    pub(crate) fn try_lock(
        &self,
        name: &str,
        create: bool,
        op: FlockOperation,
    ) -> Result<Lock, Unusable> {
        match self.open_file(name, create)? {
            Some(file) => self.lock_checked(name, file, op),
            None => Ok(Lock::Gone),
        }
    }

    /// Opens `name` read-write and close-on-exec without following a symbolic link, creating
    /// it with mode 0600 when `create`; `None` when it does not exist and is not created, or
    /// when it was removed between the exclusive create and the reopen.
    ///
    /// A name to be created is created exclusively and, when it already exists, opened again
    /// without creating: concurrent non-exclusive creates relative to a directory can fail
    /// with ENOENT on macOS.
    pub(crate) fn open_file(&self, name: &str, create: bool) -> Result<Option<File>, Unusable> {
        // Non-blocking, so a FIFO in a lock file's place cannot stall the open.
        let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let mode = Mode::from_raw_mode(0o600);
        if create {
            match rustix::fs::openat(&self.dir, name, flags | OFlags::CREATE | OFlags::EXCL, mode) {
                Ok(fd) => return Ok(Some(File::from(fd))),
                Err(Errno::EXIST) => {}
                Err(e) => return Err(failure(&self.path.join(name), "cannot open", e)),
            }
        }
        // The name exists, or is not to be created: open it as it is.
        match rustix::fs::openat(&self.dir, name, flags, mode) {
            Ok(fd) => Ok(Some(File::from(fd))),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(failure(&self.path.join(name), "cannot open", e)),
        }
    }

    /// Try-locks `file`, opened from `name`, with `op`, and checks that `name` still points to
    /// it; a mismatch is [`Lock::Replaced`] and drops the lock.
    ///
    /// Before and after locking, the file must be a regular file owned by this user with no
    /// other link, or it is [`Unusable`]; one with no link left was removed after the open and
    /// is [`Lock::Replaced`].
    pub(crate) fn lock_checked(
        &self,
        name: &str,
        file: File,
        op: FlockOperation,
    ) -> Result<Lock, Unusable> {
        if !self.plain_file(name, &file)? {
            return Ok(Lock::Replaced);
        }
        match rustix::fs::flock(&file, op) {
            Ok(()) => {}
            Err(Errno::WOULDBLOCK) => return Ok(Lock::Busy),
            Err(e) => return Err(failure(&self.path.join(name), "cannot lock", e)),
        }
        if !self.plain_file(name, &file)? {
            return Ok(Lock::Replaced);
        }
        let held = rustix::fs::fstat(&file)
            .map_err(|e| failure(&self.path.join(name), "cannot stat", e))?;
        match rustix::fs::statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(named) if (named.st_dev, named.st_ino) == (held.st_dev, held.st_ino) => {
                Ok(Lock::Held(file))
            }
            Ok(_) | Err(Errno::NOENT) => Ok(Lock::Replaced),
            Err(e) => Err(failure(&self.path.join(name), "cannot stat", e)),
        }
    }

    /// Whether `file`, opened from `name`, is still linked: [`Unusable`] unless it is a regular
    /// file owned by this user with at most one link, and `false` when it has none.
    fn plain_file(&self, name: &str, file: &File) -> Result<bool, Unusable> {
        let path = self.path.join(name);
        let stat = rustix::fs::fstat(file).map_err(|e| failure(&path, "cannot stat", e))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(Unusable::new(format!(
                "{} is not a regular file",
                path.display()
            )));
        }
        let uid = rustix::process::getuid().as_raw();
        if stat.st_uid != uid {
            return Err(Unusable::new(format!(
                "{} is owned by uid {}, not {uid}",
                path.display(),
                stat.st_uid
            )));
        }
        match stat.st_nlink {
            0 => Ok(false),
            1 => Ok(true),
            links => Err(Unusable::new(format!(
                "{} has {links} links, not 1",
                path.display()
            ))),
        }
    }

    /// The pid stamped in `name`, or `unknown` when it is empty, unparsable, unreadable or not
    /// a regular file.
    pub(crate) fn holder_pid(&self, name: &str) -> String {
        let Ok(fd) = rustix::fs::openat(
            &self.dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            return "unknown".to_owned();
        };
        let file = File::from(fd);
        let regular = rustix::fs::fstat(&file)
            .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile);
        let mut text = String::new();
        if !regular || (&file).read_to_string(&mut text).is_err() {
            return "unknown".to_owned();
        }
        match text.trim().parse::<u32>() {
            Ok(pid) if pid > 0 => pid.to_string(),
            _ => "unknown".to_owned(),
        }
    }

    /// The deadline line for a wait on `name`, held by `pid`.
    fn deadline(&self, name: &str, pid: &str) -> Unusable {
        Unusable::new(format!(
            "gate slot wait reached its {} s deadline on {}, held by pid {pid}",
            self.settings.wait.as_secs_f64(),
            self.path.join(name).display()
        ))
    }

    /// An IO failure on `name` in the slot directory.
    fn io_failure(&self, name: &str, what: &str, e: io::Error) -> Unusable {
        Unusable::new(format!("{what} {}: {e}", self.path.join(name).display()))
    }
}

/// A failure of a call on `path`.
fn failure(path: &Path, what: &str, e: Errno) -> Unusable {
    Unusable::new(format!("{what} {}: {}", path.display(), io::Error::from(e)))
}

/// Replaces the content of `file` with `text`.
fn stamp(file: &File, text: &str) -> io::Result<()> {
    file.write_all_at(text.as_bytes(), 0)?;
    file.set_len(text.len() as u64)
}

/// A waiter's place in the queue: its locked wait file, removed when it leaves.
struct QueueEntry<'a> {
    slots: &'a GateSlots,
    name: String,
    ticket: u64,
    file: File,
}

impl Drop for QueueEntry<'_> {
    fn drop(&mut self) {
        // Unlink while the lock is still held, so no other waiter sweeps a name it reuses.
        // The file is closed after this, which releases the lock.
        let _ = rustix::fs::unlinkat(&self.slots.dir, self.name.as_str(), AtFlags::empty());
    }
}

/// One deadline, and the backoff between polls.
struct Wait {
    deadline: Instant,
    next: Duration,
}

impl Wait {
    /// A wait that ends `limit` from now; `None` when the clock cannot represent that time.
    fn new(limit: Duration) -> Option<Wait> {
        Some(Wait {
            deadline: Instant::now().checked_add(limit)?,
            next: BACKOFF.0,
        })
    }

    /// Sleeps for the next backoff step, never past the deadline; `false` once the deadline is
    /// reached.
    fn pause(&mut self) -> bool {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(self.next.min(left));
        self.next = (self.next * 2).min(BACKOFF.1);
        true
    }
}

#[cfg(test)]
mod tests;
