//! The gate slot directory and the acquirer across processes: a released or killed holder frees
//! its slot, waiters keep arrival order, and a wait ends at its deadline with exit class 2.
//!
//! Each multi-process test runs this binary's ignored `slot_child` test in child processes and
//! waits on the lines they print, never on a fixed sleep.

use std::io::{BufRead, BufReader, Read, Write};
use std::num::NonZeroU32;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

use mintswarm_rules::exit;
use mintswarm_runner::exec::gate_slots::{GateSlotSettings, GateSlots};
use tempfile::TempDir;

/// The variable that hands the child its root, which also tells it to run.
const ROOT_ENV: &str = "MINTSWARM_TEST_GATE_SLOTS_ROOT";
/// The variable that hands the child the slot count.
const COUNT_ENV: &str = "MINTSWARM_TEST_GATE_SLOTS_COUNT";

/// How long the parent waits for any one line from a child.
const BOUND: Duration = Duration::from_secs(20);

/// The settings with `n` slots and a `wait` deadline.
fn settings(n: u32, wait: Duration) -> GateSlotSettings {
    GateSlotSettings {
        slots: NonZeroU32::new(n).expect("a positive slot count"),
        wait,
    }
}

/// The slot directory under `root`, with `n` slots and a generous deadline.
fn open(root: &Path, n: u32) -> GateSlots {
    GateSlots::open(root, settings(n, BOUND)).expect("the slot directory opens")
}

/// The per-user level under `root`.
fn user_dir(root: &Path) -> PathBuf {
    root.join(format!("mintswarm-{}", rustix::process::getuid().as_raw()))
}

/// The permission bits of `path`.
fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("the path exists")
        .permissions()
        .mode()
        & 0o7777
}

/// Writes `WAITING` on its own line the first time anything is written to it.
struct Sentinel(bool);

impl Write for Sentinel {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.0 {
            self.0 = true;
            println!("\nWAITING");
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        std::io::stdout().flush()
    }
}

/// Not a test of its own: the multi-process tests run it in child processes. It waits for a
/// slot under [`ROOT_ENV`], printing `WAITING` once its notice is written and `ACQUIRED <index>`
/// once it holds a slot, and holds it until its standard input closes. Without [`ROOT_ENV`] it
/// does nothing.
#[test]
#[ignore = "a helper run by other tests in a child process"]
fn slot_child() {
    let Some(root) = std::env::var_os(ROOT_ENV) else {
        return;
    };
    let count: u32 = std::env::var(COUNT_ENV).unwrap().parse().unwrap();
    let slots = open(Path::new(&root), count);
    match slots.acquire(&mut Sentinel(false)) {
        Ok(slot) => {
            println!("\nACQUIRED {}", slot.index());
            let mut rest = Vec::new();
            std::io::stdin().read_to_end(&mut rest).unwrap();
            drop(slot);
        }
        Err(error) => println!("\nFAILED {}", error.message()),
    }
}

/// A child running [`slot_child`]; killed when dropped.
struct Waiter {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Waiter {
    /// Starts a child tagged `tag` that waits for one of `count` slots under `root`, sending its
    /// sentinel lines to `events`.
    fn spawn(
        tag: &'static str,
        root: &Path,
        count: u32,
        events: &Sender<(&'static str, String)>,
    ) -> Waiter {
        let mut child = Command::new(std::env::current_exe().expect("the test binary"))
            .args([
                "slot_child",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ROOT_ENV, root)
            .env(COUNT_ENV, count.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("the child starts");
        let stdout = BufReader::new(child.stdout.take().expect("a piped stdout"));
        let events = events.clone();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                let Ok(line) = line else { break };
                if ["WAITING", "ACQUIRED", "FAILED"]
                    .iter()
                    .any(|word| line.starts_with(word))
                    && events.send((tag, line)).is_err()
                {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        Waiter { child, stdin }
    }

    /// Closes the child's standard input, so it frees its slot and exits.
    fn release(&mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().expect("the child is reaped");
        assert!(status.success(), "the child failed: {status}");
    }

    /// Kills the child with SIGKILL and reaps it.
    fn sigkill(&mut self) {
        self.child.kill().expect("the child is killed");
        self.child.wait().expect("the child is reaped");
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The next event, within [`BOUND`].
fn next(events: &Receiver<(&'static str, String)>) -> (&'static str, String) {
    match events.recv_timeout(BOUND) {
        Ok(event) => event,
        Err(RecvTimeoutError::Timeout) => panic!("no event within {BOUND:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("every child has gone"),
    }
}

/// Asserts that the next event is `line` from `tag`.
fn expect(events: &Receiver<(&'static str, String)>, tag: &str, line: &str) {
    let event = next(events);
    assert_eq!((event.0, event.1.as_str()), (tag, line));
}

#[test]
fn open_creates_both_levels_at_0700_and_reopens() {
    let root = TempDir::new().unwrap();
    let user = user_dir(root.path());
    std::fs::DirBuilder::new()
        .mode(0o755)
        .create(&user)
        .unwrap();
    std::fs::DirBuilder::new()
        .mode(0o755)
        .create(user.join("gate-slots"))
        .unwrap();
    std::fs::set_permissions(&user, std::fs::Permissions::from_mode(0o755)).unwrap();
    let slots = open(root.path(), 1);
    assert_eq!(slots.path(), user.join("gate-slots"));
    assert_eq!(mode_of(&user), 0o700);
    assert_eq!(mode_of(&user.join("gate-slots")), 0o700);
    open(root.path(), 1);

    let fresh = TempDir::new().unwrap();
    let slots = open(fresh.path(), 1);
    assert_eq!(mode_of(&user_dir(fresh.path())), 0o700);
    assert_eq!(mode_of(slots.path()), 0o700);
}

#[test]
fn a_symlink_at_either_level_is_refused() {
    let root = TempDir::new().unwrap();
    let target = root.path().join("target");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&target)
        .unwrap();
    std::os::unix::fs::symlink(&target, user_dir(root.path())).unwrap();
    let error = GateSlots::open(root.path(), settings(1, BOUND)).unwrap_err();
    assert_eq!(exit::code(&Err(error)), 2);

    let root = TempDir::new().unwrap();
    let target = root.path().join("target");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&target)
        .unwrap();
    let user = user_dir(root.path());
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&user)
        .unwrap();
    std::os::unix::fs::symlink(&target, user.join("gate-slots")).unwrap();
    let error = GateSlots::open(root.path(), settings(1, BOUND)).unwrap_err();
    assert_eq!(exit::code(&Err(error)), 2);
}

#[test]
fn waiter_gets_released_slot() {
    let root = TempDir::new().unwrap();
    let slots = open(root.path(), 2);
    let first = slots.acquire(&mut Vec::new()).unwrap();
    let second = slots.acquire(&mut Vec::new()).unwrap();
    let (tx, events) = channel();
    let mut waiter = Waiter::spawn("B", root.path(), 2, &tx);
    expect(&events, "B", "WAITING");
    assert!(
        events.try_recv().is_err(),
        "B got a slot while both were held"
    );
    drop(second);
    expect(&events, "B", "ACQUIRED 1");
    waiter.release();
    drop(first);
}

#[test]
fn sigkill_frees_slot() {
    let root = TempDir::new().unwrap();
    let (tx, events) = channel();
    let mut holder = Waiter::spawn("A", root.path(), 1, &tx);
    expect(&events, "A", "ACQUIRED 0");
    holder.sigkill();
    let slots = GateSlots::open(root.path(), settings(1, Duration::from_millis(500))).unwrap();
    let slot = slots.acquire(&mut Vec::new()).unwrap();
    assert_eq!(slot.index(), 0);
}

#[test]
fn killed_waiter_leaves_queue() {
    let root = TempDir::new().unwrap();
    let slots = open(root.path(), 1);
    let held = slots.acquire(&mut Vec::new()).unwrap();
    let (tx, events) = channel();
    let mut b = Waiter::spawn("B", root.path(), 1, &tx);
    expect(&events, "B", "WAITING");
    let mut c = Waiter::spawn("C", root.path(), 1, &tx);
    expect(&events, "C", "WAITING");
    b.sigkill();
    drop(held);
    expect(&events, "C", "ACQUIRED 0");
    c.release();
}

#[test]
fn queued_runs_keep_arrival_order() {
    let root = TempDir::new().unwrap();
    let slots = open(root.path(), 2);
    let first = slots.acquire(&mut Vec::new()).unwrap();
    let second = slots.acquire(&mut Vec::new()).unwrap();
    let (tx, events) = channel();
    let mut b = Waiter::spawn("B", root.path(), 2, &tx);
    expect(&events, "B", "WAITING");
    let mut c = Waiter::spawn("C", root.path(), 2, &tx);
    expect(&events, "C", "WAITING");
    let mut d = Waiter::spawn("D", root.path(), 2, &tx);
    expect(&events, "D", "WAITING");
    drop(first);
    expect(&events, "B", "ACQUIRED 0");
    drop(second);
    expect(&events, "C", "ACQUIRED 1");
    b.release();
    expect(&events, "D", "ACQUIRED 0");
    c.release();
    d.release();
}

#[test]
fn deadline_is_exit_class_2_with_one_line() {
    let root = TempDir::new().unwrap();
    let slots = GateSlots::open(root.path(), settings(1, Duration::from_millis(300))).unwrap();
    let held = slots.acquire(&mut Vec::new()).unwrap();
    let mut notice = Vec::new();
    let error = slots.acquire(&mut notice).unwrap_err();
    let message = error.message().to_owned();
    assert!(!message.contains('\n'), "{message}");
    let slot_path = slots.path().join("slot-0");
    assert!(
        message.contains(&slot_path.display().to_string()),
        "{message}"
    );
    assert!(
        message.contains(&format!("pid {}", std::process::id())),
        "{message}"
    );
    assert_eq!(exit::code(&Err(error)), 2);
    let notice = String::from_utf8(notice).unwrap();
    assert_eq!(notice.lines().count(), 1, "{notice}");
    assert!(
        notice.contains(&slot_path.display().to_string()),
        "{notice}"
    );
    drop(held);
    // The timed-out waiter left the queue: the next acquire takes the slot at once.
    let mut quiet = Vec::new();
    slots.acquire(&mut quiet).unwrap();
    assert!(quiet.is_empty());
}
