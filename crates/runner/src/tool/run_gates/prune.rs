//! The build prune of a gates round: the Cargo build directory pruned to what the round used.
//!
//! **Before the first gate**, [`prepare`] takes the target directory from
//! `cargo metadata --no-deps --offline` ([`target_directory`]), checks with a probe file that a
//! read moves an access time there ([`atime_works`]), and [`reset_access_times`]: every file and
//! unit directory under each profile directory's `.fingerprint` (depth 1 or 2 under the target:
//! `debug`, `<triple>/release`), and every regular file at the top of each profile directory, such
//! as the `.d` files, gets an access time [`RESET_MARGIN_NS`] below its modification time, so that
//! Cargo's next read moves it to now. That reset sets the status-change time of those top-level
//! files, so for one whose status-change time is still the reset's at the prune, only its access
//! and modification times count; one changed or created since, such as a copy Cargo uplifted
//! during the round, which keeps its source's access and modification times, counts as used.
//!
//! **After the last gate**, [`prune`] takes each profile directory's `.cargo-lock` (`flock`,
//! retried for up to the lock wait, then skipped with a note) and prunes it against the floor,
//! the round's start floored to a second:
//!
//! - a unit, a `.fingerprint/<name>-<hash>` directory, was used when the newest access or
//!   modification time of it and its files is not older than the floor;
//! - each unused hash no used unit shares is removed whole: its `.fingerprint` and `build`
//!   directories and the `deps` and `examples` entries named `<anything>-<hash>`, whole or
//!   followed by `.`;
//! - so is each such `build`, `deps` or `examples` entry whose hashes name no used unit (an
//!   orphan, as when its unit is gone) when the newest access or modification time of it and of
//!   its own entries, a directory counting by its modification time alone, is older;
//! - so is each `deps` `*.rcgu.o` object file, whatever its hash, whose newest access or
//!   modification time is older and that no current link refers to. On macOS a linked binary's
//!   debug map points at the objects its link wrote, so one stays while its binary,
//!   `deps/<stem>` (the name up to the first `.`), stays and it is not older than that binary's
//!   dep-info `deps/<stem>.d`, which every compile of the binary rewrites before its objects. It
//!   is removed when that binary is gone or pruned in the round, or when it is older than the
//!   dep-info;
//! - so is a regular file at the top of the profile directory that shares its inode with one of
//!   those removed `build`, `deps` or `examples` files, whatever its times;
//! - so is each `incremental` entry when the newest access or modification time of it and of its
//!   own entries, a directory counting by its modification time alone, is older;
//! - and so are the other profile entries whose newest access, modification or status-change
//!   time is older, except `.cargo-lock` and a regular file sharing its inode with a kept `deps`
//!   or `examples` file.
//!
//! Nothing else is touched, and the prune never changes the round's exit code. [`line`] renders
//! its one line.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, DirEntry, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, CWD, FlockOperation, Timespec, Timestamps};
use rustix::io::Errno;

use crate::tool::gate_select::checkout;

/// How long a profile's `.cargo-lock` is retried before the profile is skipped.
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(60);

/// How far below its modification time the reset puts an access time, in nanoseconds.
pub(super) const RESET_MARGIN_NS: i128 = 2_000_000_000;

/// One second in nanoseconds.
const NS: i128 = 1_000_000_000;

/// The pause between two tries of a held `.cargo-lock`.
const LOCK_PAUSE: Duration = Duration::from_millis(100);

/// The profile entries the last rule leaves to the others.
const PROFILE_KEPT: [&str; 6] = [
    ".cargo-lock",
    ".fingerprint",
    "build",
    "deps",
    "examples",
    "incremental",
];

/// Each top-level regular file the reset touched, by device and inode, with its status-change
/// time in nanoseconds after the reset.
pub(super) type Reset = HashMap<(u64, u64), i128>;

/// A prepared prune: the target directory and the reset's map.
#[derive(Debug)]
pub(super) struct Prepared {
    /// Cargo's target directory.
    pub target: PathBuf,
    /// The reset's map.
    pub reset: Reset,
}

/// What a prune removed, and its notes on skipped profiles and errors.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Pruned {
    /// The units removed.
    pub units: usize,
    /// The bytes removed.
    pub bytes: u64,
    /// One note per skipped profile or error.
    pub notes: Vec<String>,
}

/// The prune of the round run in `cwd`, prepared; the reason it is skipped otherwise.
pub(super) fn prepare(cwd: &Path) -> Result<Prepared, String> {
    let target = target_directory(cwd)?;
    if !target.is_dir() {
        return Err(format!(
            "no target directory {} at the round's start",
            target.display()
        ));
    }
    let cannot = |e: io::Error| format!("cannot prepare {}: {e}", target.display());
    if !atime_works(&target).map_err(cannot)? {
        return Err(format!("no access times on {}", target.display()));
    }
    let reset = reset_access_times(&target).map_err(cannot)?;
    Ok(Prepared { target, reset })
}

/// Cargo's target directory for the workspace at `cwd`; why there is none otherwise.
pub(super) fn target_directory(cwd: &Path) -> Result<PathBuf, String> {
    let metadata = checkout::metadata(cwd, "").map_err(|e| format!("no Cargo workspace: {e}"))?;
    serde_json::from_slice::<serde_json::Value>(&metadata)
        .ok()
        .and_then(|metadata| metadata["target_directory"].as_str().map(PathBuf::from))
        .filter(|target| !target.as_os_str().is_empty())
        .ok_or_else(|| "no Cargo workspace: unreadable cargo metadata output".to_owned())
}

/// Whether reading a file in `target` moves its access time forward; no probe file is left.
pub(super) fn atime_works(target: &Path) -> io::Result<bool> {
    let probe = tempfile::Builder::new()
        .prefix(".run-gates-atime-")
        .tempfile_in(target)?;
    fs::write(probe.path(), b"atime probe\n")?;
    reset_time(probe.path())?;
    let before = fs::symlink_metadata(probe.path())?;
    fs::read(probe.path())?;
    let after = fs::symlink_metadata(probe.path())?;
    Ok(atime(&after) > atime(&before))
}

/// The directories at depth 1 or 2 under `target` that hold Cargo's `.fingerprint`, sorted.
fn profile_dirs(target: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for first in subdirectories(target)? {
        if first.join(".fingerprint").is_dir() {
            found.push(first);
            continue;
        }
        found.extend(
            subdirectories(&first)?
                .into_iter()
                .filter(|second| second.join(".fingerprint").is_dir()),
        );
    }
    Ok(found)
}

/// The directories in `dir` that are no symbolic link, sorted.
fn subdirectories(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Sets the access time of every fingerprint entry, unit directory and top-level regular file of
/// each profile directory under `target` [`RESET_MARGIN_NS`] below its modification time; the map
/// of those top-level files to their status-change times after it.
pub(super) fn reset_access_times(target: &Path) -> io::Result<Reset> {
    let mut reset = Reset::new();
    for profile in profile_dirs(target)? {
        for entry in fs::read_dir(&profile)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                reset_time(&entry.path())?;
                let meta = fs::symlink_metadata(entry.path())?;
                reset.insert((meta.dev(), meta.ino()), ctime(&meta));
            }
        }
        for unit in fs::read_dir(profile.join(".fingerprint"))? {
            let unit = unit?;
            if !unit.file_type()?.is_dir() {
                continue;
            }
            for entry in fs::read_dir(unit.path())? {
                reset_time(&entry?.path())?;
            }
            reset_time(&unit.path())?;
        }
    }
    Ok(reset)
}

/// Sets the access time of `path`, not followed, [`RESET_MARGIN_NS`] below its modification time.
pub(super) fn reset_time(path: &Path) -> io::Result<()> {
    let modified = mtime(&fs::symlink_metadata(path)?);
    set_times(path, modified - RESET_MARGIN_NS, modified)
}

/// Sets the access and modification times of `path`, not followed, in nanoseconds since the
/// epoch.
pub(super) fn set_times(path: &Path, access: i128, modified: i128) -> io::Result<()> {
    let times = Timestamps {
        last_access: timespec(access)?,
        last_modification: timespec(modified)?,
    };
    rustix::fs::utimensat(CWD, path, &times, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)
}

/// `ns` nanoseconds since the epoch as a timespec.
fn timespec(ns: i128) -> io::Result<Timespec> {
    let out_of_range = || io::Error::new(ErrorKind::InvalidInput, "a time out of range");
    Ok(Timespec {
        tv_sec: i64::try_from(ns.div_euclid(NS)).map_err(|_| out_of_range())?,
        tv_nsec: ns.rem_euclid(NS).try_into().map_err(|_| out_of_range())?,
    })
}

/// The access time of `meta`, in nanoseconds since the epoch.
pub(super) fn atime(meta: &Metadata) -> i128 {
    i128::from(meta.atime()) * NS + i128::from(meta.atime_nsec())
}

/// The modification time of `meta`, in nanoseconds since the epoch.
pub(super) fn mtime(meta: &Metadata) -> i128 {
    i128::from(meta.mtime()) * NS + i128::from(meta.mtime_nsec())
}

/// The status-change time of `meta`, in nanoseconds since the epoch.
pub(super) fn ctime(meta: &Metadata) -> i128 {
    i128::from(meta.ctime()) * NS + i128::from(meta.ctime_nsec())
}

/// The newest access or modification time of `meta`, and its status-change time `with_change`.
fn last_use(meta: &Metadata, with_change: bool) -> i128 {
    let used = atime(meta).max(mtime(meta));
    if with_change {
        used.max(ctime(meta))
    } else {
        used
    }
}

/// A file's newest access or modification time; a directory's modification time alone, since any
/// listing of it may move its access time.
fn dated_use(meta: &Metadata) -> i128 {
    if meta.is_dir() {
        mtime(meta)
    } else {
        last_use(meta, false)
    }
}

/// The last use of `path` and, for a directory, of its own entries, each by [`dated_use`].
fn entry_use(path: &Path) -> io::Result<i128> {
    let meta = fs::symlink_metadata(path)?;
    let mut newest = dated_use(&meta);
    if meta.is_dir() {
        for child in fs::read_dir(path)? {
            newest = newest.max(dated_use(&child?.metadata()?));
        }
    }
    Ok(newest)
}

/// The hashes in `name`: each `-` and lowercase hexadecimal digits followed by `.` or the end.
fn hashes(name: &str) -> BTreeSet<&str> {
    let bytes = name.as_bytes();
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let mut found = BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'-' {
            let end = (i + 1..bytes.len())
                .find(|&j| !hex(bytes[j]))
                .unwrap_or(bytes.len());
            if end > i + 1 && (end == bytes.len() || bytes[end] == b'.') {
                found.insert(&name[i + 1..end]);
                i = end;
                continue;
            }
        }
        i += 1;
    }
    found
}

/// Whether `entry`, a `deps/*.rcgu.o` object in `deps`, is left over: last used before `floor`
/// and its binary gone, among `gone`, or newer than the object's binary's dep-info.
fn leftover_object(
    deps: &Path,
    entry: &DirEntry,
    gone: &HashSet<OsString>,
    floor: i128,
) -> io::Result<bool> {
    if entry_use(&entry.path())? >= floor {
        return Ok(false);
    }
    let name = entry.file_name();
    let name = name.to_string_lossy();
    let stem = name.split('.').next().unwrap_or_default();
    if gone.contains(&OsString::from(stem)) || !deps.join(stem).exists() {
        return Ok(true);
    }
    match fs::metadata(deps.join(format!("{stem}.d"))) {
        Ok(dep_info) => Ok(mtime(&entry.metadata()?) < mtime(&dep_info)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Removes `path`, a file or a whole directory, not followed; the bytes it held.
fn remove(path: &Path) -> io::Result<u64> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let result = if meta.is_dir() {
        tree_size(path).and_then(|size| fs::remove_dir_all(path).map(|()| size))
    } else {
        fs::remove_file(path).map(|()| meta.len())
    };
    match result {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
        result => result,
    }
}

/// The sizes of every entry under the directory `dir`, not followed.
fn tree_size(dir: &Path) -> io::Result<u64> {
    let mut size = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        size += meta.len();
        if meta.is_dir() {
            size += tree_size(&entry.path())?;
        }
    }
    Ok(size)
}

/// The profile's `.cargo-lock`, held exclusively; `None` when it stayed held for `wait`.
fn lock_profile(profile: &Path, wait: Duration) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(profile.join(".cargo-lock"))?;
    let deadline = Instant::now() + wait;
    loop {
        match rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Some(file)),
            Err(Errno::WOULDBLOCK) if Instant::now() >= deadline => return Ok(None),
            Err(Errno::WOULDBLOCK | Errno::INTR) => std::thread::sleep(LOCK_PAUSE),
            Err(e) => return Err(e.into()),
        }
    }
}

/// The removed and kept inodes of the keyed folders, which the top-level rules read.
#[derive(Default)]
struct Inodes {
    pruned: HashSet<(u64, u64)>,
    kept: HashSet<(u64, u64)>,
}

impl Inodes {
    /// Removes `entry` of the `keyed` folder when `doomed`, noting a removed file's inode;
    /// otherwise notes a kept `deps` or `examples` file's inode. The bytes removed.
    fn drop(&mut self, entry: &DirEntry, doomed: bool, keyed: &str) -> io::Result<u64> {
        let meta = entry.metadata()?;
        let inode = (meta.dev(), meta.ino());
        if !doomed {
            if keyed != "build" && meta.is_file() {
                self.kept.insert(inode);
            }
            return Ok(0);
        }
        if meta.is_file() {
            self.pruned.insert(inode);
        }
        remove(&entry.path())
    }
}

/// Prunes one locked profile directory against `floor`; the units and bytes removed.
fn prune_profile(profile: &Path, floor: i128, reset: &Reset) -> io::Result<(usize, u64)> {
    let fingerprint = profile.join(".fingerprint");
    let mut used = HashSet::new();
    let mut unused: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for unit in fs::read_dir(&fingerprint)? {
        let unit = unit?;
        let meta = unit.metadata()?;
        let name = unit.file_name();
        let Some((_, hash)) = name.to_str().and_then(|name| name.rsplit_once('-')) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let mut newest = last_use(&meta, false);
        for entry in fs::read_dir(unit.path())? {
            newest = newest.max(last_use(&entry?.metadata()?, false));
        }
        if newest >= floor {
            used.insert(hash.to_owned());
        } else {
            unused.entry(hash.to_owned()).or_default().push(unit.path());
        }
    }
    let stale: HashSet<&str> = unused
        .keys()
        .map(String::as_str)
        .filter(|hash| !used.contains(*hash))
        .collect();
    let mut units = 0;
    let mut removed = 0;
    for hash in &stale {
        for unit in &unused[*hash] {
            units += 1;
            removed += remove(unit)?;
        }
    }

    let mut inodes = Inodes::default();
    for keyed in ["build", "deps", "examples"] {
        let folder = profile.join(keyed);
        if !folder.is_dir() {
            continue;
        }
        let mut objects = Vec::new();
        let mut gone = HashSet::new();
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if keyed == "deps" && text.ends_with(".rcgu.o") {
                objects.push(entry);
                continue;
            }
            let named = hashes(&text);
            let doomed = named.iter().any(|hash| stale.contains(hash))
                || (!named.is_empty()
                    && !named.iter().any(|hash| used.contains(*hash))
                    && entry_use(&entry.path())? < floor);
            if doomed {
                gone.insert(name.clone());
            }
            removed += inodes.drop(&entry, doomed, keyed)?;
        }
        // Objects go last: whether one is left over depends on whether its binary went.
        for entry in objects {
            let doomed = leftover_object(&folder, &entry, &gone, floor)?;
            removed += inodes.drop(&entry, doomed, keyed)?;
        }
    }

    let incremental = profile.join("incremental");
    if fs::symlink_metadata(&incremental).is_ok_and(|meta| meta.is_dir()) {
        for entry in fs::read_dir(&incremental)? {
            let path = entry?.path();
            if entry_use(&path)? < floor {
                removed += remove(&path)?;
            }
        }
    }

    for entry in fs::read_dir(profile)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| PROFILE_KEPT.contains(&name))
        {
            continue;
        }
        let meta = entry.metadata()?;
        let inode = (meta.dev(), meta.ino());
        let regular = meta.is_file();
        // A hard link to a file pruned above: its unlink set the shared inode's status-change
        // time, so its times say nothing.
        if regular && inodes.pruned.contains(&inode) {
            removed += remove(&entry.path())?;
            continue;
        }
        // The reset set a top-level file's status-change time: it counts only when changed since.
        let untouched = regular && reset.get(&inode) == Some(&ctime(&meta));
        if last_use(&meta, !untouched) >= floor {
            continue;
        }
        if regular && inodes.kept.contains(&inode) {
            continue;
        }
        removed += remove(&entry.path())?;
    }
    Ok((units, removed))
}

/// Prunes every profile directory under `target` of what the round did not use since `floor`, in
/// nanoseconds since the epoch, each under its `.cargo-lock`, tried for `lock_wait`.
pub(super) fn prune(target: &Path, floor: i128, reset: &Reset, lock_wait: Duration) -> Pruned {
    let mut pruned = Pruned::default();
    let profiles = profile_dirs(target).unwrap_or_else(|e| {
        pruned
            .notes
            .push(format!("cannot list {}: {e}", target.display()));
        Vec::new()
    });
    for profile in profiles {
        let name = profile.strip_prefix(target).unwrap_or(&profile).display();
        let lock = match lock_profile(&profile, lock_wait) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                pruned.notes.push(format!(
                    "{name} skipped: .cargo-lock held for {} s",
                    lock_wait.as_secs_f64()
                ));
                continue;
            }
            Err(e) => {
                pruned
                    .notes
                    .push(format!("{name} skipped: cannot lock: {e}"));
                continue;
            }
        };
        match prune_profile(&profile, floor, reset) {
            Ok((units, bytes)) => {
                pruned.units += units;
                pruned.bytes += bytes;
            }
            Err(e) => pruned
                .notes
                .push(format!("{name}: error while pruning: {e}")),
        }
        drop(lock);
    }
    pruned
}

/// The round's `build prune: ` line: what the prune of `target` removed, with its notes, or why
/// it was skipped.
pub(super) fn line(result: Result<(&Path, &Pruned), &str>) -> String {
    match result {
        Ok((target, pruned)) => {
            let mut line = format!(
                "build prune: removed {} units ({:.1} MB) from {}",
                pruned.units,
                pruned.bytes as f64 / 1_000_000.0,
                target.display()
            );
            for note in &pruned.notes {
                line.push_str("; ");
                line.push_str(note);
            }
            line
        }
        Err(reason) => format!("build prune: skipped ({reason})"),
    }
}
