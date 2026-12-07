//! The cargo sweep of a gates round: cargo-sweep removes from the Cargo build directory what the
//! round did not use.
//!
//! **Before the first gate**, [`prepare`] reads the target directory, the workspace root and the
//! member directories from `cargo metadata --no-deps --offline` ([`workspace`]), checks with a
//! probe file that a read moves an access time in the target ([`atime_works`]) and that
//! `cargo sweep --version` runs, and [`reset_access_times`]: every file under each profile
//! directory's `.fingerprint/<unit>/` (profiles at depth 1 or 2 under the target: `debug`,
//! `<triple>/release`) gets an access time [`RESET_MARGIN_NS`] below its modification time. On
//! APFS and Linux `relatime`, a read leaves alone an access time already newer than the
//! modification time, so without the reset a unit the round only reads would look unused; after
//! it, Cargo's next read moves the time to now. It then records the stamp with
//! `cargo sweep --stamp STAMPDIR`, STAMPDIR a fresh temporary directory outside the repository.
//!
//! **After the last gate**, [`sweep`] takes every profile directory's `.cargo-lock` (`flock`, each
//! retried until [`LOCK_WAIT`] from the first try, then the sweep skipped with a reason), so no
//! cargo build in the same target loses files mid-build, and while it holds them all runs
//! `cargo sweep --recursive --file STAMPDIR PROJECTDIR`, PROJECTDIR the member directory, other
//! than the workspace root, with the fewest files: the walk only has to find one manifest whose
//! metadata names the workspace's target.
//!
//! The round prints one line, [`line`]: `cargo sweep: <target>`, `cargo sweep: skipped
//! (<reason>)` or `cargo sweep: failed (<reason>)`. Its exit code never depends on the sweep.

use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, CWD, FlockOperation, Timespec, Timestamps};
use rustix::io::Errno;
use tempfile::TempDir;

/// How far below its modification time the reset puts an access time, in nanoseconds.
pub(super) const RESET_MARGIN_NS: i128 = 2_000_000_000;

/// One second in nanoseconds.
const NS: i128 = 1_000_000_000;

/// How long the sweep waits for the profiles' `.cargo-lock`s before it is skipped.
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(60);

/// The pause between two tries of a held `.cargo-lock`.
const LOCK_PAUSE: Duration = Duration::from_millis(100);

/// Why the round does not sweep: skipped before the gates, or failed at either end.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NoSweep {
    /// Skipped, for this reason.
    Skipped(String),
    /// Failed, for this reason.
    Failed(String),
}

/// A prepared sweep: the stamp recorded, the cargo-sweep run still to come.
#[derive(Debug)]
pub(super) struct Prepared {
    /// The cargo program.
    cargo: OsString,
    /// Cargo's target directory.
    pub target: PathBuf,
    /// The directory cargo-sweep walks for a manifest.
    pub project: PathBuf,
    /// The directory holding the stamp, removed when dropped.
    stamp: TempDir,
}

/// The workspace `cargo metadata` describes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Workspace {
    /// Cargo's target directory.
    pub target: PathBuf,
    /// The workspace root.
    pub root: PathBuf,
    /// The directories of the members' manifests.
    pub members: Vec<PathBuf>,
}

/// The sweep of the round run in `cwd` with the cargo program `cargo`, prepared up to its stamp;
/// why it is not otherwise.
pub(super) fn prepare(cwd: &Path, cargo: &OsStr) -> Result<Prepared, NoSweep> {
    let skipped = NoSweep::Skipped;
    let workspace = workspace(cwd, cargo).map_err(skipped)?;
    let target = workspace.target;
    if !target.is_dir() {
        return Err(skipped(format!(
            "no target directory {} at the round's start",
            target.display()
        )));
    }
    let cannot =
        |e: io::Error| NoSweep::Failed(format!("cannot prepare {}: {e}", target.display()));
    if !atime_works(&target).map_err(cannot)? {
        return Err(skipped(format!("no access times on {}", target.display())));
    }
    sweep_command(cargo, cwd, &[OsStr::new("--version")])
        .map_err(|why| skipped(format!("no cargo-sweep: {why}")))?;
    reset_access_times(&target).map_err(cannot)?;
    let stamp = tempfile::Builder::new()
        .prefix("msw-cargo-sweep-")
        .tempdir()
        .map_err(cannot)?;
    sweep_command(
        cargo,
        cwd,
        &[OsStr::new("--stamp"), stamp.path().as_os_str()],
    )
    .map_err(|why| NoSweep::Failed(format!("cannot stamp: {why}")))?;
    let project = project_dir(&workspace.root, &workspace.members);
    Ok(Prepared {
        cargo: cargo.to_owned(),
        target,
        project,
        stamp,
    })
}

/// Runs cargo-sweep on `prepared`'s target, in `cwd`, against its stamp, while it holds every
/// profile's `.cargo-lock`, each tried until `lock_wait` from the first try.
pub(super) fn sweep(prepared: &Prepared, cwd: &Path, lock_wait: Duration) -> Result<(), NoSweep> {
    let target = &prepared.target;
    let profiles = profile_dirs(target)
        .map_err(|e| NoSweep::Failed(format!("cannot list {}: {e}", target.display())))?;
    let deadline = Instant::now() + lock_wait;
    let mut locks = Vec::with_capacity(profiles.len());
    for profile in &profiles {
        let name = profile.strip_prefix(target).unwrap_or(profile).display();
        match lock_profile(profile, deadline) {
            Ok(Some(lock)) => locks.push(lock),
            Ok(None) => {
                return Err(NoSweep::Skipped(format!(
                    "{name} .cargo-lock held for {} s",
                    lock_wait.as_secs_f64()
                )));
            }
            Err(e) => return Err(NoSweep::Failed(format!("cannot lock {name}: {e}"))),
        }
    }
    let swept = sweep_command(
        &prepared.cargo,
        cwd,
        &[
            OsStr::new("--recursive"),
            OsStr::new("--file"),
            prepared.stamp.path().as_os_str(),
            prepared.project.as_os_str(),
        ],
    )
    .map_err(NoSweep::Failed);
    drop(locks);
    swept
}

/// The profile's `.cargo-lock`, held exclusively; `None` when it stayed held until `deadline`.
fn lock_profile(profile: &Path, deadline: Instant) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(profile.join(".cargo-lock"))?;
    loop {
        match rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(Some(file)),
            Err(Errno::WOULDBLOCK) if Instant::now() >= deadline => return Ok(None),
            Err(Errno::WOULDBLOCK | Errno::INTR) => std::thread::sleep(LOCK_PAUSE),
            Err(e) => return Err(e.into()),
        }
    }
}

/// The round's `cargo sweep: ` line.
pub(super) fn line(result: Result<&Path, &NoSweep>) -> String {
    match result {
        Ok(target) => format!("cargo sweep: {}", target.display()),
        Err(NoSweep::Skipped(reason)) => format!("cargo sweep: skipped ({reason})"),
        Err(NoSweep::Failed(reason)) => format!("cargo sweep: failed ({reason})"),
    }
}

/// Runs `cargo sweep ARGS` in `cwd`, its output dropped; why it failed otherwise.
fn sweep_command(cargo: &OsStr, cwd: &Path, args: &[&OsStr]) -> Result<(), String> {
    let output = Command::new(cargo)
        .arg("sweep")
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run cargo sweep: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let first = String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned);
    let status = match output.status.code() {
        Some(code) => format!("cargo sweep exited {code}"),
        None => "cargo sweep was killed".to_owned(),
    };
    Err(match first {
        Some(first) => format!("{status}: {first}"),
        None => status,
    })
}

/// The workspace at `cwd` as `cargo metadata --no-deps --offline`, run with `cargo`, gives it;
/// why there is none otherwise.
pub(super) fn workspace(cwd: &Path, cargo: &OsStr) -> Result<Workspace, String> {
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(cwd.join("Cargo.toml"))
        .current_dir(cwd)
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("no Cargo workspace: cannot run cargo metadata: {e}"))?;
    if !output.status.success() {
        return Err("no Cargo workspace: cargo metadata failed".to_owned());
    }
    let unreadable = || "no Cargo workspace: unreadable cargo metadata output".to_owned();
    let metadata: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|_| unreadable())?;
    let path = |key: &str| {
        metadata[key]
            .as_str()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    };
    let (Some(target), Some(root)) = (path("target_directory"), path("workspace_root")) else {
        return Err(unreadable());
    };
    let members = metadata["packages"]
        .as_array()
        .map(|packages| {
            packages
                .iter()
                .filter_map(|package| package["manifest_path"].as_str())
                .filter_map(|manifest| Path::new(manifest).parent().map(Path::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Ok(Workspace {
        target,
        root,
        members,
    })
}

/// The member directory of `members`, other than `root`, holding the fewest files, the first of
/// them on a tie; `root` when there is none.
pub(super) fn project_dir(root: &Path, members: &[PathBuf]) -> PathBuf {
    members
        .iter()
        .filter(|member| member.as_path() != root)
        .map(|member| (file_count(member), member))
        .min_by_key(|(count, _)| *count)
        .map_or_else(|| root.to_owned(), |(_, member)| member.clone())
}

/// How many files are under `dir`, not followed, hidden directories left out as cargo-sweep
/// leaves them out of its walk; unreadable entries are not counted.
fn file_count(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                if entry.file_name().to_string_lossy().starts_with('.') {
                    0
                } else {
                    file_count(&entry.path())
                }
            }
            Ok(_) => 1,
            Err(_) => 0,
        })
        .sum()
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

/// The directories at depth 1 or 2 under `target` that hold Cargo's `.fingerprint`, sorted; none
/// when `target` is missing.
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

/// The directories in `dir` that are no symbolic link, sorted; none when `dir` is missing.
fn subdirectories(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// Sets the access time of every file under each profile's `.fingerprint/<unit>/` under `target`
/// [`RESET_MARGIN_NS`] below its modification time; a missing target or profile resets nothing.
pub(super) fn reset_access_times(target: &Path) -> io::Result<()> {
    for profile in profile_dirs(target)? {
        for unit in subdirectories(&profile.join(".fingerprint"))? {
            for entry in fs::read_dir(&unit)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    reset_time(&entry.path())?;
                }
            }
        }
    }
    Ok(())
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
