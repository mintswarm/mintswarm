//! Tests of the gate slot settings, the lock helper and the acquirer's source.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use mintswarm_rules::exit;
use rustix::fs::FlockOperation;
use rustix::io::FdFlags;
use tempfile::TempDir;

use super::{
    DEFAULT_GATE_WAIT, GateSlotSettings, GateSlots, Lock, SLOTS_ENV, WAIT_ENV, default_slots,
    resolve,
};

/// A fake environment holding `vars`.
fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
    let vars: BTreeMap<String, OsString> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), OsString::from(v)))
        .collect();
    move |name| vars.get(name).cloned()
}

/// A directory holding `runner.yaml` with `text`, or none when `text` is `None`.
fn dir_with(text: Option<&str>) -> TempDir {
    let dir = TempDir::new().unwrap();
    if let Some(text) = text {
        std::fs::write(dir.path().join("runner.yaml"), text).unwrap();
    }
    dir
}

fn cpus(n: usize) -> Option<NonZeroUsize> {
    NonZeroUsize::new(n)
}

fn slots(n: u32) -> NonZeroU32 {
    NonZeroU32::new(n).unwrap()
}

#[test]
fn overrides_win_over_runner_yaml() {
    let dir = dir_with(Some("gate_slots: 3\ngate_wait: 60\n"));
    let settings = resolve(
        &env(&[(SLOTS_ENV, "5"), (WAIT_ENV, "90")]),
        dir.path(),
        cpus(64),
    )
    .unwrap();
    assert_eq!(settings.slots, slots(5));
    assert_eq!(settings.wait, Duration::from_secs(90));
}

#[test]
fn both_overrides_skip_a_broken_runner_yaml() {
    let dir = dir_with(Some("gate_slots: 0\n"));
    let settings = resolve(
        &env(&[(SLOTS_ENV, "2"), (WAIT_ENV, "10")]),
        dir.path(),
        cpus(8),
    )
    .unwrap();
    assert_eq!(settings.slots, slots(2));
    assert_eq!(settings.wait, Duration::from_secs(10));
}

#[test]
fn each_key_is_overridden_on_its_own() {
    let dir = dir_with(Some("gate_slots: 3\ngate_wait: 60\n"));
    let settings = resolve(&env(&[(SLOTS_ENV, "5")]), dir.path(), cpus(64)).unwrap();
    assert_eq!(settings.slots, slots(5));
    assert_eq!(settings.wait, Duration::from_secs(60));

    let settings = resolve(&env(&[(WAIT_ENV, "7")]), dir.path(), cpus(64)).unwrap();
    assert_eq!(settings.slots, slots(3));
    assert_eq!(settings.wait, Duration::from_secs(7));
}

#[test]
fn runner_yaml_is_used_without_overrides() {
    let dir = dir_with(Some("gate_slots: 3\ngate_wait: 60\n"));
    let settings = resolve(&env(&[]), dir.path(), cpus(64)).unwrap();
    assert_eq!(settings.slots, slots(3));
    assert_eq!(settings.wait, Duration::from_secs(60));

    // A key runner.yaml leaves out falls back to its default.
    let dir = dir_with(Some("workers: 2\n"));
    let settings = resolve(&env(&[]), dir.path(), cpus(16)).unwrap();
    assert_eq!(settings.slots, slots(4));
    assert_eq!(settings.wait, DEFAULT_GATE_WAIT);
}

#[test]
fn defaults_without_any_source() {
    let dir = dir_with(None);
    let settings = resolve(&env(&[]), dir.path(), cpus(16)).unwrap();
    assert_eq!(
        settings,
        GateSlotSettings {
            slots: slots(4),
            wait: Duration::from_secs(1800),
        }
    );
    assert_eq!(DEFAULT_GATE_WAIT, Duration::from_secs(1800));
}

#[test]
fn default_slots_are_a_quarter_of_the_cpus() {
    for (cpus_count, expected) in [
        (None, 1),
        (Some(1), 1),
        (Some(3), 1),
        (Some(4), 1),
        (Some(16), 4),
        (Some(64), 16),
    ] {
        assert_eq!(
            default_slots(cpus_count.and_then(cpus)),
            slots(expected),
            "{cpus_count:?}"
        );
    }
}

/// A `runner.yaml` text, the overrides, and the start of the message they give.
type Case<'a> = (Option<&'a str>, &'a [(&'a str, &'a str)], &'a str);

#[test]
fn invalid_settings_are_exit_class_2() {
    let cases: [Case<'_>; 9] = [
        (Some("gate_slots: 0\n"), &[], "runner.yaml: gate_slots"),
        (Some("gate_wait: abc\n"), &[], "runner.yaml: gate_wait"),
        (Some("gate_slots: [\n"), &[], "runner.yaml: "),
        (None, &[(SLOTS_ENV, "0")], SLOTS_ENV),
        (None, &[(WAIT_ENV, "x")], WAIT_ENV),
        (None, &[(SLOTS_ENV, "-2")], SLOTS_ENV),
        (None, &[(WAIT_ENV, "18446744073709551615")], WAIT_ENV),
        (None, &[(WAIT_ENV, "604801")], WAIT_ENV),
        (
            Some("gate_wait: 18446744073709551615\n"),
            &[],
            "runner.yaml: gate_wait",
        ),
    ];
    for (yaml, vars, prefix) in cases {
        let dir = dir_with(yaml);
        let error = resolve(&env(vars), dir.path(), cpus(8)).unwrap_err();
        assert!(
            error.message().starts_with(prefix),
            "{yaml:?} {vars:?}: {}",
            error.message()
        );
        assert_eq!(exit::code(&Err(error)), 2, "{yaml:?} {vars:?}");
    }
}

/// An opened slot directory under a fresh root, with `n` slots and a `wait` deadline.
fn open_slots(n: u32, wait: Duration) -> (TempDir, GateSlots) {
    let root = TempDir::new().unwrap();
    let slots = GateSlots::open(
        root.path(),
        GateSlotSettings {
            slots: slots(n),
            wait,
        },
    )
    .unwrap();
    (root, slots)
}

#[test]
fn a_held_slot_is_close_on_exec() {
    let (_root, gate_slots) = open_slots(1, Duration::from_secs(5));
    let slot = gate_slots.acquire(&mut Vec::new()).unwrap();
    let flags = rustix::io::fcntl_getfd(slot.file()).unwrap();
    assert!(flags.contains(FdFlags::CLOEXEC));
    assert_eq!(
        gate_slots.holder_pid("slot-0"),
        std::process::id().to_string()
    );
    drop(slot);
    assert_eq!(gate_slots.holder_pid("slot-0"), "unknown");
}

#[test]
fn a_replaced_name_fails_the_inode_check() {
    let (_root, gate_slots) = open_slots(1, Duration::from_secs(5));
    let file = gate_slots.open_file("slot-0", true).unwrap().unwrap();
    let path = gate_slots.path().join("slot-0");
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"").unwrap();
    let lock = gate_slots
        .lock_checked("slot-0", file, FlockOperation::NonBlockingLockExclusive)
        .unwrap();
    assert!(matches!(lock, Lock::Replaced), "{lock:?}");
}

#[test]
fn a_deleted_free_slot_is_recreated() {
    let (_root, gate_slots) = open_slots(1, Duration::from_secs(5));
    drop(gate_slots.acquire(&mut Vec::new()).unwrap());
    let path = gate_slots.path().join("slot-0");
    std::fs::remove_file(&path).unwrap();
    let slot = gate_slots.acquire(&mut Vec::new()).unwrap();
    assert_eq!(slot.index(), 0);
    assert_eq!(slot.path(), path);
    assert!(path.is_file());
}

#[test]
fn an_uncontended_acquire_writes_no_notice_and_leaves_no_wait_file() {
    let (_root, gate_slots) = open_slots(2, Duration::from_secs(5));
    let mut notice = Vec::new();
    let first = gate_slots.acquire(&mut notice).unwrap();
    let second = gate_slots.acquire(&mut notice).unwrap();
    assert_eq!((first.index(), second.index()), (0, 1));
    assert!(notice.is_empty());
    let waiters: Vec<_> = std::fs::read_dir(gate_slots.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("wait-"))
        .collect();
    assert!(waiters.is_empty(), "{waiters:?}");
}

#[test]
fn concurrent_first_acquires_on_an_empty_root_all_get_a_slot() {
    const THREADS: usize = 8;
    for round in 0..20 {
        let root = Arc::new(TempDir::new().unwrap());
        let barrier = Arc::new(Barrier::new(THREADS));
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let root = Arc::clone(&root);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let gate_slots = GateSlots::open(
                        root.path(),
                        GateSlotSettings {
                            slots: slots(8),
                            wait: Duration::from_secs(30),
                        },
                    )?;
                    gate_slots.acquire(&mut std::io::sink())
                })
            })
            .collect();
        // Every slot stays held until all the joins are checked.
        let held: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();
        for result in &held {
            assert!(result.is_ok(), "round {round}: {result:?}");
        }
    }
}

#[test]
fn the_pid_reader_gives_unknown_for_garbage() {
    let (_root, gate_slots) = open_slots(1, Duration::from_secs(5));
    let path = gate_slots.path().join("slot-0");
    for text in ["", "abc", "0", "-3"] {
        std::fs::write(&path, text).unwrap();
        assert_eq!(gate_slots.holder_pid("slot-0"), "unknown", "{text:?}");
    }
    assert_eq!(gate_slots.holder_pid("missing"), "unknown");
    std::fs::write(&path, "1234\n").unwrap();
    assert_eq!(gate_slots.holder_pid("slot-0"), "1234");
}

#[test]
fn acquirer_never_reads_process_list() {
    let source = include_str!("../../gate_slots.rs");
    for token in [
        "\"/proc", "pgrep", "\"ps\"", "Command", "sysinfo", "libproc", "kill(",
    ] {
        assert!(!source.contains(token), "the acquirer names {token}");
    }
}

#[test]
fn a_deadline_beyond_the_clock_is_exit_class_2() {
    let (_root, gate_slots) = open_slots(1, Duration::MAX);
    let error = gate_slots.acquire(&mut Vec::new()).unwrap_err();
    assert!(!error.message().contains('\n'), "{}", error.message());
    assert_eq!(exit::code(&Err(error)), 2);
    // Nothing was touched: no queue file and no slot file.
    assert_eq!(std::fs::read_dir(gate_slots.path()).unwrap().count(), 0);
}

/// Asserts that acquiring fails with exit class 2 and a message naming `slot-0`.
fn assert_slot_0_refused(gate_slots: &GateSlots) {
    let error = gate_slots.acquire(&mut Vec::new()).unwrap_err();
    let slot = gate_slots.path().join("slot-0");
    assert!(
        error.message().contains(&slot.display().to_string()),
        "{}",
        error.message()
    );
    assert_eq!(exit::code(&Err(error)), 2);
}

#[test]
fn a_fifo_in_place_of_a_slot_is_refused_without_blocking() {
    let (_root, gate_slots) = open_slots(1, Duration::from_secs(5));
    let slot = gate_slots.path().join("slot-0");
    let status = std::process::Command::new("mkfifo")
        .arg(&slot)
        .status()
        .unwrap();
    assert!(status.success(), "mkfifo failed: {status}");
    assert_slot_0_refused(&gate_slots);
    assert_eq!(gate_slots.holder_pid("slot-0"), "unknown");
}

#[test]
fn a_directory_in_place_of_a_slot_is_refused() {
    let (_root, gate_slots) = open_slots(1, Duration::from_secs(5));
    std::fs::create_dir(gate_slots.path().join("slot-0")).unwrap();
    assert_slot_0_refused(&gate_slots);
}

#[test]
fn a_hard_linked_slot_is_refused_and_left_alone() {
    let (root, gate_slots) = open_slots(1, Duration::from_secs(5));
    let other = root.path().join("other");
    std::fs::write(&other, b"keep me").unwrap();
    std::fs::hard_link(&other, gate_slots.path().join("slot-0")).unwrap();
    assert_slot_0_refused(&gate_slots);
    assert_eq!(std::fs::read(&other).unwrap(), b"keep me");
}
