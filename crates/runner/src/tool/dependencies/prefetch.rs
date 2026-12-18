//! `mintswarm-runner tool prefetch`: fetches registry metadata and package source for the review
//! stage's dependency verdict, the port of `dependencies/prefetch.py`.
//!
//! ```text
//! mintswarm-runner tool prefetch --dir DIR
//! ```
//!
//! Run by the dispatching session after `tool new-packages`, with network access to the registry
//! hosts only. The arguments follow [`plan_args`](crate::tool::plan_args): `--dir` once, as
//! `--dir value`. It first removes `DIR/prefetch.json`, `DIR/cargo`, `DIR/npm` and
//! `DIR/.archive.partial` left by an earlier run: a symlink or a file is unlinked, never followed,
//! and a directory is removed recursively. With no `DIR/packages.json` it prints
//! `no packages.json` and exits 0. Two runs on one `DIR` at once are not supported.
//!
//! Every request goes through the [`Transport`] it is given, which the binary builds over
//! [`Host::REGISTRY`]: `crates.io`, `index.crates.io`, `static.crates.io` and
//! `registry.npmjs.org`, over HTTPS, with no proxy, redirect or credential. A package that is not
//! from the public registry, has a name or version outside the registry's rules, or has no
//! lockfile hash is `refused` with no request.
//!
//! A package's archive, of at most 512 MiB, is downloaded into `DIR/.archive.partial`, created
//! afresh at mode 0600 and unlinked as soon as it is open, so that no failure leaves it behind; a
//! file that cannot be created exits 2. The archive is read from there through [`Archive::open`],
//! which checks the Cargo.lock `checksum` or the pnpm `integrity` (sha512 only) before anything
//! else, then applies the member rules in a streamed pass. The files to copy are checked against
//! the copy bounds first, then loaded in one more pass. Any fetch error, mismatch, unsafe archive,
//! ambiguous archive (one that the package manager could read in another way), oversized response
//! or failed write or read of the archive makes the package `failed`. Otherwise it is `fetched`.
//! The crate's `Cargo.toml` is parsed in-process with `toml`; the tool runs no program and
//! executes nothing from the package.
//!
//! For a fetched package it writes `DIR/<ecosystem>/<name>@<version>/`, under a temporary sibling
//! name renamed into place, holding `metadata.json` (`registry`: the trimmed registry metadata;
//! `found`: the build or install code found; `build_time`: `none`, that list, `partial` when the
//! copied code references files that were not copied, or `undetermined`; `files`: what was
//! copied) and `files/1.txt`, `files/2.txt`, … (the manifest and the build or install code, mode
//! 0644). `DIR/prefetch.json` lists every package with its `status`, `reason` and `dir`. Both are
//! written as Python's `json.dumps(indent=2, sort_keys=True)` writes them, with a final newline.
//!
//! Errors go to stderr as `prefetch: <message>`. Exits 0 whatever happens to single packages, and
//! 2 on bad arguments, a malformed `packages.json` or an output that cannot be written.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::json::{Style, to_file_text, to_json};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::archive::{Archive, ArchiveError, Expected, Limits};
use super::transport::{self, Host, Transport};
use crate::tool::atomic_write;
use crate::tool::plan_args::{self, Spec};

pub(super) use self::registry::{Packument, first_max, quote, scalar, sort_key};
use self::registry::{crate_package, npm_package};
use self::select::{build_time, crate_selection, npm_selection};

mod registry;
mod select;

/// The usage line, given with every argument refusal.
pub const USAGE: &str = "usage: mintswarm-runner tool prefetch --dir DIR";

const SPEC: Spec = Spec {
    required: &["--dir"],
    optional: &[],
    usage: USAGE,
    issue: false,
};

/// The user agent of every request.
const USER_AGENT: &str = "mintswarm-dependency-prefetch";
/// One mebibyte.
const MIB: usize = 1024 * 1024;
/// The most bytes a crate archive or npm tarball may have.
const ARCHIVE_CAP: u64 = 512 * MIB as u64;
/// The most bytes one copied file may have.
const COPY_CAP: u64 = MIB as u64;
/// The most bytes the copied files may have together.
const COPY_TOTAL: u64 = 16 * MIB as u64;
/// The most characters a recorded text keeps.
const TEXT_CAP: usize = 500;
/// The input file's name under `--dir`.
const PACKAGES: &str = "packages.json";
/// The record file's name under `--dir`.
const RECORD: &str = "prefetch.json";
/// The file under `--dir` a package's archive is downloaded into, unlinked once it is open.
const PACKED: &str = ".archive.partial";
/// The outputs of an earlier run, removed first.
const STALE: [&str; 4] = [RECORD, "cargo", "npm", PACKED];
/// How the output files are laid out: Python's `json.dumps(indent=2, sort_keys=True)`.
pub(super) const STYLE: Style = Style {
    indent: Some(2),
    ensure_ascii: true,
    sort_keys: true,
};

/// The package ecosystems.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Ecosystem {
    Cargo,
    Npm,
}

impl Ecosystem {
    pub(super) fn name(self) -> &'static str {
        match self {
            Ecosystem::Cargo => "cargo",
            Ecosystem::Npm => "npm",
        }
    }
}

/// One package of `packages.json`, in the shape new-packages writes.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    /// The package's ecosystem.
    pub(super) ecosystem: Ecosystem,
    /// The lockfile that lists it.
    pub(super) lockfile: String,
    /// Its name in its registry.
    pub(super) name: String,
    /// Its locked version.
    pub(super) version: String,
    /// The lockfile's source of it.
    pub(super) source: String,
    /// Whether it comes from the public registry.
    pub(super) registry: bool,
    /// The Cargo.lock checksum, for a crate.
    pub(super) checksum: Option<String>,
    /// The pnpm integrity, for an npm package.
    pub(super) integrity: Option<String>,
    /// Whether a manifest names it directly: `None` when `packages.json` does not say so as a
    /// JSON boolean.
    pub(super) direct: Option<bool>,
}

impl Entry {
    /// The lockfile hash the archive must match: the checksum of a crate, the integrity of an
    /// npm package.
    fn digest(&self) -> Option<&str> {
        match self.ecosystem {
            Ecosystem::Cargo => self.checksum.as_deref(),
            Ecosystem::Npm => self.integrity.as_deref(),
        }
    }
}

/// What became of a package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Fetched,
    Refused,
    Failed,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Fetched => "fetched",
            Status::Refused => "refused",
            Status::Failed => "failed",
        }
    }
}

/// A package that cannot be prefetched, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PackageError {
    status: Status,
    reason: String,
}

impl PackageError {
    fn failed(reason: impl Into<String>) -> Self {
        Self {
            status: Status::Failed,
            reason: reason.into(),
        }
    }

    fn refused(reason: impl Into<String>) -> Self {
        Self {
            status: Status::Refused,
            reason: reason.into(),
        }
    }
}

impl From<ArchiveError> for PackageError {
    fn from(error: ArchiveError) -> Self {
        PackageError::failed(error.to_string())
    }
}

/// A package's outcome: its status, reason and directory.
#[derive(Clone, Debug)]
struct Outcomes {
    status: Status,
    reason: String,
    dir: Option<String>,
}

/// A copied file: its archive path and its bytes.
type Copied = (String, Vec<u8>);

/// The live transport, narrowed to the registry hosts. When it cannot be built, a transport
/// whose every request fails with that setup error, so each package that would be fetched is
/// recorded `failed`.
pub fn live_transport() -> Box<dyn Transport> {
    transport::live(&Host::REGISTRY, USER_AGENT)
}

/// The `--dir` directory as the messages show it, normalised as Python's `Path` normalises it:
/// `.` components dropped, and `.` for an empty result. A file under it is shown as Python's `/`
/// joins it, with no `./` before a file of `.`.
pub(super) struct Shown(PathBuf);

impl Shown {
    /// The shown form of the directory `given`.
    pub(super) fn new(given: &str) -> Self {
        Self(
            Path::new(given)
                .components()
                .filter(|part| *part != Component::CurDir)
                .collect(),
        )
    }

    /// The directory as shown.
    pub(super) fn dir(&self) -> String {
        if self.0.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            self.0.display().to_string()
        }
    }

    /// The file `name` under the directory, as shown.
    pub(super) fn file(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
}

/// What a successful run prints.
enum Done {
    /// There is no `packages.json`.
    NoPackages,
    /// The record was written, with its counts of fetched, refused and failed packages.
    Written {
        fetched: usize,
        refused: usize,
        failed: usize,
        record: String,
    },
}

/// Run the tool with `argv`, the arguments after `prefetch`, in `cwd`, fetching through
/// `transport`.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
    transport: &dyn Transport,
) -> Outcome {
    match execute(argv, cwd, transport) {
        Ok(done) => {
            let line = match done {
                Done::NoPackages => "no packages.json".to_owned(),
                Done::Written {
                    fetched,
                    refused,
                    failed,
                    record,
                } => format!("{fetched} fetched, {refused} refused, {failed} failed: {record}"),
            };
            let _ = writeln!(stdout, "{line}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "prefetch: {unusable}");
            Err(unusable)
        }
    }
}

fn execute(argv: &[OsString], cwd: &Path, transport: &dyn Transport) -> Result<Done, Unusable> {
    let args = plan_args::parse(argv, &SPEC)?;
    let given = args.required("--dir");
    let shown = Shown::new(given);
    let shown_file = |name: &str| shown.file(name);
    let shown_dir = shown.dir();
    let out = cwd.join(given);
    for stale in STALE {
        remove(&out.join(stale))
            .map_err(|error| Unusable::new(format!("cannot remove the stale output: {error}")))?;
    }
    let packages_path = out.join(PACKAGES);
    if !fs::metadata(&packages_path).is_ok_and(|meta| meta.is_file()) {
        return Ok(Done::NoPackages);
    }
    let entries = load(&packages_path, &shown_file(PACKAGES))?;
    let mut records = Vec::with_capacity(entries.len());
    let mut done: HashMap<(Ecosystem, String, String), (Option<String>, Outcomes)> = HashMap::new();
    for entry in &entries {
        let key = (entry.ecosystem, entry.name.clone(), entry.version.clone());
        let digest = entry.digest().map(str::to_owned);
        let outcome = if let Some(why) = refusal(entry) {
            Outcomes {
                status: Status::Refused,
                reason: why,
                dir: None,
            }
        } else if let Some((seen, outcome)) = done.get(&key) {
            if *seen == digest {
                outcome.clone()
            } else {
                Outcomes {
                    status: Status::Failed,
                    reason: "another lockfile entry for this version has a different hash"
                        .to_owned(),
                    dir: None,
                }
            }
        } else {
            let packed = packed_file(&out.join(PACKED)).map_err(|error| {
                Unusable::new(format!("cannot create {}: {error}", shown_file(PACKED)))
            })?;
            let outcome = match prefetch(entry, transport, packed) {
                Ok((metadata, copied)) => {
                    let relative = format!(
                        "{}/{}@{}",
                        entry.ecosystem.name(),
                        entry.name,
                        entry.version
                    );
                    let target = out.join(&relative);
                    write_package(&target, metadata, &copied).map_err(|error| {
                        Unusable::new(format!(
                            "cannot write {}@{}: {error}",
                            entry.name, entry.version
                        ))
                    })?;
                    Outcomes {
                        status: Status::Fetched,
                        reason: String::new(),
                        dir: Some(relative),
                    }
                }
                Err(error) => Outcomes {
                    status: error.status,
                    reason: error.reason,
                    dir: None,
                },
            };
            done.insert(key, (digest, outcome.clone()));
            outcome
        };
        records.push(record(entry, &outcome));
    }
    let count = |status: Status| {
        records
            .iter()
            .filter(|record| record["status"] == status.name())
            .count()
    };
    let (fetched, refused, failed) = (
        count(Status::Fetched),
        count(Status::Refused),
        count(Status::Failed),
    );
    let record_shown = shown_file(RECORD);
    write_json(&out.join(RECORD), &json!({ "packages": records }), true)
        .map_err(|error| Unusable::new(format!("cannot write {record_shown}: {error}")))?;
    Ok(Done::Written {
        fetched,
        refused,
        failed,
        record: format!("{shown_dir}/{RECORD}"),
    })
}

/// The `prefetch.json` record of `entry` with `outcome`.
fn record(entry: &Entry, outcome: &Outcomes) -> Value {
    json!({
        "ecosystem": entry.ecosystem.name(),
        "lockfile": entry.lockfile,
        "name": entry.name,
        "version": entry.version,
        "status": outcome.status.name(),
        "reason": outcome.reason,
        "dir": outcome.dir,
    })
}

/// Removes `path`: a symlink or a file is unlinked and never followed, and a directory is
/// removed recursively. A path that does not exist is left alone.
pub(super) fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

/// The packages of `packages.json` at `path`, shown as `shown`, each checked to have the shape
/// new-packages writes.
pub(super) fn load(path: &Path, shown: &str) -> Result<Vec<Entry>, Unusable> {
    let text = fs::read_to_string(path)
        .map_err(|error| Unusable::new(format!("{shown} cannot be read: {error}")))?;
    let data: Value = serde_json::from_str(&text)
        .map_err(|error| Unusable::new(format!("{shown} cannot be read: {error}")))?;
    let Some(Value::Array(packages)) = data.get("packages") else {
        return Err(Unusable::new(format!("{shown} has no packages list")));
    };
    packages
        .iter()
        .enumerate()
        .map(|(index, package)| {
            entry(package).ok_or_else(|| {
                Unusable::new(format!(
                    "{shown}: package {} is not the shape new-packages writes",
                    index + 1
                ))
            })
        })
        .collect()
}

/// `package` as an [`Entry`], when it has the shape new-packages writes.
fn entry(package: &Value) -> Option<Entry> {
    let object = package.as_object()?;
    let text = |key: &str| object.get(key)?.as_str().map(str::to_owned);
    let hash = |key: &str| match object.get(key)? {
        Value::Null => Some(None),
        Value::String(value) => Some(Some(value.clone())),
        _ => None,
    };
    let ecosystem = match object.get("ecosystem")?.as_str()? {
        "cargo" => Ecosystem::Cargo,
        "npm" => Ecosystem::Npm,
        _ => return None,
    };
    Some(Entry {
        ecosystem,
        lockfile: text("lockfile")?,
        name: text("name")?,
        version: text("version")?,
        source: text("source")?,
        registry: object.get("registry")?.as_bool()?,
        checksum: hash("checksum")?,
        integrity: hash("integrity")?,
        direct: object.get("direct").and_then(Value::as_bool),
    })
}

/// Whether `name` follows the crates.io name rule: `[A-Za-z0-9][A-Za-z0-9_-]{0,63}`.
pub(super) fn crate_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Whether `part` follows `[a-z0-9~-][a-z0-9._~-]*`, the part of an npm name after the scope.
fn npm_part(part: &str) -> bool {
    let lead =
        |byte: &u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"~-".contains(byte);
    let mut bytes = part.bytes();
    bytes.next().is_some_and(|byte| lead(&byte))
        && bytes.all(|byte| lead(&byte) || matches!(byte, b'.' | b'_'))
}

/// Whether `name` follows the npm name rule: `(@<part>/)?<part>`.
pub(super) fn npm_name(name: &str) -> bool {
    match name.strip_prefix('@') {
        Some(scoped) => scoped
            .split_once('/')
            .is_some_and(|(scope, rest)| npm_part(scope) && npm_part(rest)),
        None => npm_part(name),
    }
}

/// Whether `version` follows the version rule: `[0-9A-Za-z][0-9A-Za-z.+-]{0,63}`.
pub(super) fn version_rule(version: &str) -> bool {
    let bytes = version.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'))
}

/// Why `entry` is refused with no request, or `None`.
fn refusal(entry: &Entry) -> Option<String> {
    if !entry.registry {
        let source: String = entry.source.chars().take(TEXT_CAP).collect();
        return Some(format!("not from the public registry: {source}"));
    }
    let empty = |hash: &Option<String>| hash.as_deref().is_none_or(str::is_empty);
    match entry.ecosystem {
        Ecosystem::Cargo => {
            if !crate_name(&entry.name) {
                return Some("the name breaks the crates.io name rule".to_owned());
            }
            if empty(&entry.checksum) {
                return Some("Cargo.lock has no checksum for it".to_owned());
            }
        }
        Ecosystem::Npm => {
            if entry.name.chars().count() > 214 || !npm_name(&entry.name) {
                return Some("the name breaks the npm name rule".to_owned());
            }
            if empty(&entry.integrity) {
                return Some("pnpm-lock.yaml has no integrity for it".to_owned());
            }
        }
    }
    if !version_rule(&entry.version) {
        return Some("the version breaks the version rule".to_owned());
    }
    None
}

/// A new file at `path`, at mode 0600, already unlinked: it lives as long as the handle.
fn packed_file(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    fs::remove_file(path)?;
    Ok(file)
}

/// The `metadata.json` content and the copied files of `entry`, which [`refusal`] has passed;
/// its archive is downloaded into `packed`, a new file.
fn prefetch(
    entry: &Entry,
    transport: &dyn Transport,
    mut packed: fs::File,
) -> Result<(Value, Vec<Copied>), PackageError> {
    let limits = Limits::default();
    let digest = entry.digest().unwrap_or_default();
    let (trimmed, mut archive, selection) = match entry.ecosystem {
        Ecosystem::Cargo => {
            let trimmed = crate_package(transport, &entry.name, &entry.version, &mut packed)?;
            let top = format!("{}-{}", entry.name, entry.version);
            let archive = Archive::open(packed, &Expected::Checksum(digest), Some(&top), &limits)?;
            let selection = crate_selection(&archive)?;
            (trimmed, archive, selection)
        }
        Ecosystem::Npm => {
            let trimmed = npm_package(transport, &entry.name, &entry.version, digest, &mut packed)?;
            let archive = Archive::open(packed, &Expected::Integrity(digest), None, &limits)?;
            let selection = npm_selection(&archive)?;
            (trimmed, archive, selection)
        }
    };
    let mut total = 0u64;
    for path in &selection.selected {
        let size = archive
            .size(path)
            .ok_or_else(|| ArchiveError::NoFile(path.clone()))?;
        if size > COPY_CAP {
            return Err(PackageError::failed(format!(
                "{path} is over {COPY_CAP} bytes"
            )));
        }
        total += size;
        if total > COPY_TOTAL {
            return Err(PackageError::failed(format!(
                "the selected files are over {COPY_TOTAL} bytes together"
            )));
        }
    }
    archive.load(&selection.selected)?;
    let copied = selection
        .selected
        .iter()
        .map(|path| Ok((path.clone(), archive.read(path)?.to_vec())))
        .collect::<Result<Vec<Copied>, ArchiveError>>()?;
    let build_time = build_time(entry.ecosystem, &archive, &copied, &selection)?;
    let metadata = json!({
        "registry": trimmed,
        "build_time": build_time,
        "found": selection.found,
    });
    Ok((metadata, copied))
}

/// `bytes` in lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Writes `value` to `path` as Python's `json.dumps(indent=2, sort_keys=True)` writes it, with
/// a final newline, at mode 0644; atomically when `atomic` is set.
pub(super) fn write_json(path: &Path, value: &Value, atomic: bool) -> io::Result<()> {
    let json = to_json(value).map_err(io::Error::other)?;
    let text = to_file_text(&json, STYLE);
    if atomic {
        atomic_write::write(path, text.as_bytes())?;
    } else {
        fs::write(path, text.as_bytes())?;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o644))
}

/// Writes the package directory `target` under a temporary sibling name, then renames it into
/// place. The temporary directory is removed on any error.
fn write_package(target: &Path, metadata: Value, copied: &[Copied]) -> io::Result<()> {
    let parent = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = target
        .file_name()
        .ok_or(io::ErrorKind::InvalidInput)?
        .to_string_lossy();
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".{name}.partial"));
    remove(&temporary)?;
    let written =
        fill_package(&temporary, metadata, copied).and_then(|()| fs::rename(&temporary, target));
    if written.is_err() {
        let _ = remove(&temporary);
    }
    written
}

/// Writes `files/N.txt` and `metadata.json` into the new directory `dir`.
fn fill_package(dir: &Path, metadata: Value, copied: &[Copied]) -> io::Result<()> {
    let files = dir.join("files");
    fs::create_dir_all(&files)?;
    let mut listed = Vec::with_capacity(copied.len());
    for (number, (path, data)) in (1..).zip(copied) {
        let file = files.join(format!("{number}.txt"));
        fs::write(&file, data)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
        listed.push(json!({
            "archive_path": path,
            "file": format!("files/{number}.txt"),
            "bytes": data.len(),
            "sha256": hex(&Sha256::digest(data)),
        }));
    }
    let mut metadata = match metadata {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    metadata.insert("files".to_owned(), Value::Array(listed));
    write_json(&dir.join("metadata.json"), &Value::Object(metadata), false)
}

#[cfg(test)]
mod tests;
