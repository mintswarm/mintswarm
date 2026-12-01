//! The round's internals and the build prune, on fixture target directories under a temporary
//! directory with explicit times and an explicit floor.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::FlockOperation;
use tempfile::TempDir;

use super::prune::{self, Pruned, Reset};
use super::*;

/// One second in nanoseconds.
const NS: i128 = 1_000_000_000;
/// The floor of the fixtures that need no status-change time.
const FLOOR: i128 = 1_700_000_000 * NS;
/// A time before the floor.
const OLD: i128 = FLOOR - 100 * NS;
/// A time after the floor.
const NEW: i128 = FLOOR + 100 * NS;

/// A target directory with one profile, `debug`.
struct Target {
    dir: TempDir,
}

impl Target {
    fn new() -> Target {
        let target = Target {
            dir: TempDir::new().expect("a temporary directory"),
        };
        fs::create_dir_all(target.profile().join(".fingerprint")).expect("the profile");
        target
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn profile(&self) -> PathBuf {
        self.path().join("debug")
    }

    /// A file at `rel` in the profile, with access and modification times `at`.
    fn file(&self, rel: &str, at: i128) -> PathBuf {
        let path = self.profile().join(rel);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        fs::write(&path, b"0123456789").expect("the file");
        prune::set_times(&path, at, at).expect("the times");
        path
    }

    /// A directory at `rel` in the profile holding one file, both with times `at`.
    fn dir(&self, rel: &str, at: i128) -> PathBuf {
        let path = self.profile().join(rel);
        self.file(&format!("{rel}/inner"), at);
        prune::set_times(&path, at, at).expect("the times");
        path
    }

    /// A unit `.fingerprint/<name>` used at `at`.
    fn unit(&self, name: &str, at: i128) -> PathBuf {
        self.dir(&format!(".fingerprint/{name}"), at)
    }

    /// The prune against [`FLOOR`] with `reset`.
    fn prune(&self, reset: &Reset) -> Pruned {
        prune::prune(self.path(), FLOOR, reset, prune::LOCK_WAIT)
    }

    fn has(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.profile().join(rel)).is_ok()
    }
}

/// The reset map entry of `path` as it stands.
fn reset_entry(reset: &mut Reset, path: &Path) {
    let meta = fs::symlink_metadata(path).expect("metadata");
    reset.insert((meta.dev(), meta.ino()), prune::ctime(&meta));
}

#[test]
fn a_used_unit_stays_and_a_stale_one_goes_with_its_entries() {
    let target = Target::new();
    target.unit("alpha-aaaa", NEW);
    target.unit("beta-bbbb", OLD);
    target.dir("build/beta-bbbb", NEW);
    target.file("deps/libbeta-bbbb.rlib", NEW);
    target.file("deps/beta-bbbb.d", NEW);
    target.file("examples/ex-bbbb", NEW);
    target.file("deps/libalpha-aaaa.rlib", OLD);

    let pruned = target.prune(&Reset::new());
    assert_eq!(pruned.units, 1);
    assert!(pruned.bytes > 0);
    assert!(pruned.notes.is_empty(), "{:?}", pruned.notes);
    for gone in [
        ".fingerprint/beta-bbbb",
        "build/beta-bbbb",
        "deps/libbeta-bbbb.rlib",
        "deps/beta-bbbb.d",
        "examples/ex-bbbb",
    ] {
        assert!(!target.has(gone), "{gone} is removed");
    }
    assert!(target.has(".fingerprint/alpha-aaaa"));
    assert!(target.has("deps/libalpha-aaaa.rlib"));
}

#[test]
fn a_stale_hash_a_used_unit_shares_stays() {
    let target = Target::new();
    target.unit("alpha-cccc", NEW);
    target.unit("alpha-build-cccc", OLD);
    target.file("deps/libalpha-cccc.rlib", OLD);

    let pruned = target.prune(&Reset::new());
    assert_eq!(pruned.units, 0);
    assert!(target.has(".fingerprint/alpha-build-cccc"));
    assert!(target.has("deps/libalpha-cccc.rlib"));
}

#[test]
fn orphans_go_and_stay_by_their_own_times() {
    let target = Target::new();
    target.file("deps/libgone-dddd.rlib", OLD);
    target.file("deps/libgone-eeee.rlib", NEW);
    target.dir("build/gone-ffff", OLD);
    target.dir("build/gone-abab", NEW);
    target.file("deps/plain.txt", OLD);

    target.prune(&Reset::new());
    assert!(!target.has("deps/libgone-dddd.rlib"));
    assert!(!target.has("build/gone-ffff"));
    assert!(target.has("deps/libgone-eeee.rlib"));
    assert!(target.has("build/gone-abab"));
    assert!(
        target.has("deps/plain.txt"),
        "a name without a hash is no orphan"
    );
}

#[test]
fn object_files_follow_their_binary() {
    let target = Target::new();
    target.unit("bin-1111", NEW);
    target.file("deps/bin-1111", OLD);
    target.file("deps/bin-1111.d", OLD);
    target.file("deps/bin-1111.a.rcgu.o", OLD);
    target.file("deps/bin-1111.b.rcgu.o", OLD - 10 * NS);
    target.file("deps/lost-2222.x.rcgu.o", OLD);
    target.unit("dead-3333", OLD);
    target.file("deps/dead-3333", OLD);
    target.file("deps/dead-3333.y.rcgu.o", OLD);
    target.file("deps/none-4444.z.rcgu.o", NEW);

    target.prune(&Reset::new());
    assert!(target.has("deps/bin-1111.a.rcgu.o"), "kept with its binary");
    assert!(
        !target.has("deps/bin-1111.b.rcgu.o"),
        "older than the dep-info"
    );
    assert!(!target.has("deps/lost-2222.x.rcgu.o"), "its binary is gone");
    assert!(!target.has("deps/dead-3333"));
    assert!(
        !target.has("deps/dead-3333.y.rcgu.o"),
        "its binary is pruned in the round"
    );
    assert!(target.has("deps/none-4444.z.rcgu.o"), "used in the round");
}

#[test]
fn top_level_links_follow_the_inode_they_share() {
    let target = Target::new();
    target.unit("dead-5555", OLD);
    let dead = target.file("deps/dead-5555", OLD);
    fs::hard_link(&dead, target.profile().join("dead")).expect("a link");
    target.unit("live-6666", NEW);
    let live = target.file("deps/live-6666", OLD);
    fs::hard_link(&live, target.profile().join("live")).expect("a link");
    let other = target.file("other", OLD);
    let mut reset = Reset::new();
    reset_entry(&mut reset, &live);
    reset_entry(&mut reset, &other);

    target.prune(&reset);
    assert!(!target.has("dead"), "shares an inode with a pruned file");
    assert!(target.has("live"), "shares an inode with a kept deps file");
    assert!(!target.has("other"), "untouched and older than the floor");
}

#[test]
fn a_top_level_file_changed_since_the_reset_counts_as_used() {
    let target = Target::new();
    let untouched = target.file("untouched", OLD);
    let changed = target.file("changed", OLD);
    let reset = prune::reset_access_times(target.path()).expect("the reset");
    let meta = fs::symlink_metadata(&changed).expect("metadata");
    let reset_ctime = reset[&(meta.dev(), meta.ino())];
    let mut floor = None;
    for turn in 0..200 {
        let mode = if turn % 2 == 0 { 0o600 } else { 0o644 };
        fs::set_permissions(&changed, fs::Permissions::from_mode(mode)).expect("the mode");
        let now = prune::ctime(&fs::symlink_metadata(&changed).expect("metadata"));
        if now != reset_ctime {
            floor = Some(now);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let floor = floor.expect("the status-change time moves within 200 tries");
    let copy = target.file("copy", OLD);

    prune::prune(target.path(), floor, &reset, prune::LOCK_WAIT);
    assert!(!untouched.exists(), "only its old times count");
    assert!(changed.exists(), "changed since the reset");
    assert!(copy.exists(), "created since the reset");
}

#[test]
fn incremental_entries_go_by_their_times() {
    let target = Target::new();
    target.dir("incremental/a-old", OLD);
    target.dir("incremental/b-new", NEW);

    target.prune(&Reset::new());
    assert!(!target.has("incremental/a-old"));
    assert!(target.has("incremental/b-new"));
}

#[test]
fn a_held_cargo_lock_skips_its_profile() {
    let target = Target::new();
    target.unit("beta-bbbb", OLD);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(target.profile().join(".cargo-lock"))
        .expect("the lock file");
    rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive).expect("the lock");

    let pruned = prune::prune(
        target.path(),
        FLOOR,
        &Reset::new(),
        Duration::from_millis(200),
    );
    assert_eq!(pruned.units, 0);
    assert_eq!(pruned.notes, ["debug skipped: .cargo-lock held for 0.2 s"]);
    assert!(target.has(".fingerprint/beta-bbbb"));
}

#[test]
fn the_reset_puts_access_times_below_modification_times() {
    let target = Target::new();
    let unit = target.unit("alpha-aaaa", OLD);
    let top = target.file("alpha.d", OLD);
    let deep = target.file("deps/libalpha-aaaa.rlib", OLD);

    let reset = prune::reset_access_times(target.path()).expect("the reset");
    for path in [unit.join("inner"), unit.clone(), top.clone()] {
        let meta = fs::symlink_metadata(&path).expect("metadata");
        assert_eq!(
            prune::atime(&meta),
            prune::mtime(&meta) - prune::RESET_MARGIN_NS,
            "{}",
            path.display()
        );
    }
    let meta = fs::symlink_metadata(&deep).expect("metadata");
    assert_eq!(prune::atime(&meta), OLD, "a deps file is not reset");
    let meta = fs::symlink_metadata(&top).expect("metadata");
    assert_eq!(
        reset.get(&(meta.dev(), meta.ino())),
        Some(&prune::ctime(&meta))
    );
    assert_eq!(reset.len(), 1);
}

#[test]
fn the_access_time_probe_leaves_nothing_behind() {
    let dir = TempDir::new().expect("a temporary directory");
    prune::atime_works(dir.path()).expect("the probe runs");
    assert_eq!(fs::read_dir(dir.path()).expect("a listing").count(), 0);
}

#[test]
fn the_prune_line_has_two_forms() {
    let pruned = Pruned {
        units: 3,
        bytes: 2_500_000,
        notes: vec!["release skipped: cannot lock: denied".to_owned()],
    };
    assert_eq!(
        prune::line(Ok((Path::new("/t"), &pruned))),
        "build prune: removed 3 units (2.5 MB) from /t; release skipped: cannot lock: denied"
    );
    assert_eq!(prune::line(Err("off")), "build prune: skipped (off)");
}

#[test]
fn the_input_is_refused_unless_it_names_gates_with_commands() {
    for bad in [
        &b"not json"[..],
        br#"{"other": []}"#,
        br#"{"gates": []}"#,
        br#"{"gates": [{"name": "", "command": "true"}]}"#,
        br#"{"gates": [{"name": "a"}]}"#,
        br#"{"gates": [{"name": "a", "command": "true", "timeout": 0}]}"#,
        br#"{"gates": [{"name": "a", "command": "true", "timeout": -1}]}"#,
        br#"{"gates": [{"name": "a", "command": "true", "timeout": "5"}]}"#,
        br#"{"gates": [{"name": 1, "command": "true"}]}"#,
    ] {
        let refused = parse_input(bad).expect_err("refused");
        assert!(
            refused
                .to_string()
                .starts_with("unusable .mintswarm/job/inputs/gates.json: "),
            "{refused}"
        );
    }
    let gates = parse_input(
        br#"{"gates": [{"name": "a", "command": "true", "timeout": 1.5, "run": true}]}"#,
    )
    .expect("usable");
    assert_eq!(gates[0].timeout(), Duration::from_millis(1500));
    assert_eq!(gates[0].timeout_seconds().to_string(), "1.5");
}

#[test]
fn the_tail_keeps_the_last_lines() {
    let mut tail = Tail::default();
    for n in 0..250 {
        tail.push(format!("line {n}\r\n").as_bytes());
    }
    tail.push(b"unterminated");
    let lines = tail.lines();
    assert_eq!(lines.len(), TAIL_LINES);
    assert_eq!(lines[0], "line 51");
    assert_eq!(lines[TAIL_LINES - 1], "unterminated");

    let mut split = Tail::default();
    split.push(b"one\ntw");
    split.push(b"o\n");
    assert_eq!(split.lines(), ["one", "two"]);
}

#[test]
fn every_gate_runs_the_workspace() {
    assert_eq!(
        every_gate_command("cargo nextest run {packages} && cargo test --doc {lib_packages}"),
        "cargo nextest run --workspace && cargo test --doc --workspace"
    );
}

#[test]
fn hashes_are_hex_runs_after_a_dash() {
    let target = Target::new();
    // `deps` names with and without hashes: only the hashed old one is an orphan.
    target.file("deps/libx-0a1b.so.1", OLD);
    target.file("deps/libx-zz.rlib", OLD);
    target.file("deps/libx-ABCD", OLD);
    target.prune(&Reset::new());
    assert!(!target.has("deps/libx-0a1b.so.1"));
    assert!(target.has("deps/libx-zz.rlib"));
    assert!(target.has("deps/libx-ABCD"));
}

#[test]
fn a_leader_exit_is_seen_without_reaping_it() {
    let mut child = Command::new("true").spawn().expect("true runs");
    let leader = Pid::from_child(&child);
    assert_eq!(
        watch_leader(leader, Instant::now() + Duration::from_secs(10)),
        Leader::Exited
    );
    assert!(
        child.try_wait().expect("a status").is_some(),
        "the leader was still there to reap"
    );
}

#[test]
fn a_running_leader_is_seen_running_at_the_deadline() {
    let mut child = Command::new("sleep").arg("10").spawn().expect("sleep runs");
    let leader = Pid::from_child(&child);
    assert_eq!(
        watch_leader(leader, Instant::now() + Duration::from_millis(50)),
        Leader::Running
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_reaped_leader_is_not_waitable() {
    let mut child = Command::new("true").spawn().expect("true runs");
    let leader = Pid::from_child(&child);
    child.wait().expect("the leader is reaped");
    assert!(matches!(
        watch_leader(leader, Instant::now() + Duration::from_secs(10)),
        Leader::NotWaitable(_)
    ));
}
