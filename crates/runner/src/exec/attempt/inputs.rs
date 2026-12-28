//! An attempt's job inputs: written fresh under `<tree>/.mintswarm/job/inputs/` before each
//! attempt, recorded as the attempt's input manifest, and hashed again after it.
//!
//! The write never follows a symlink: `.mintswarm`, `.mintswarm/job` and
//! `.mintswarm/job/inputs` in the tree must each be missing or a directory, and anything else in
//! their place, a symlink included, is refused before the first write.

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

/// The inputs directory, relative to the tree.
pub const INPUTS_DIR: [&str; 3] = [".mintswarm", "job", "inputs"];

/// The mode of every directory the write makes.
const DIR_MODE: u32 = 0o755;

/// The mode of every input file.
const FILE_MODE: u32 = 0o644;

/// What went wrong with an attempt's inputs.
#[derive(Debug, thiserror::Error)]
pub enum InputError {
    /// A path that is empty, absolute, or holds a segment other than a plain name, such as `.`,
    /// `..` or an empty one.
    #[error("the input path {0:?} is not a plain relative path")]
    Path(String),
    /// Two inputs at one path, or one input at a path another's directory needs.
    #[error("the input path {0:?} is given twice")]
    Twice(String),
    /// Something other than a directory, such as a symlink, where the inputs directory or one
    /// of its parents goes.
    #[error("{0} is not a directory")]
    Unsafe(PathBuf),
    /// A file operation failed. The text is `context` alone.
    #[error("{context}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

fn io(context: String) -> impl FnOnce(std::io::Error) -> InputError {
    move |source| InputError::Io { context, source }
}

/// One job input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputFile {
    /// Its path under the inputs directory.
    pub path: String,
    /// Its bytes.
    pub bytes: Vec<u8>,
    /// Where the bytes came from, as the manifest records it.
    pub source: String,
}

/// The job inputs an attempt gets, by path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InputSet {
    files: BTreeMap<String, InputFile>,
}

impl InputSet {
    /// The set of `files`. A path that is not a plain relative path, and one given twice, are
    /// refused.
    pub fn new(files: impl IntoIterator<Item = InputFile>) -> Result<InputSet, InputError> {
        let mut set = BTreeMap::new();
        for file in files {
            check_path(&file.path)?;
            let path = file.path.clone();
            if set.insert(path.clone(), file).is_some() {
                return Err(InputError::Twice(path));
            }
        }
        // A file whose path is another's directory would make the write fail half-way.
        let paths: Vec<&String> = set.keys().collect();
        for pair in paths.windows(2) {
            if pair[1].starts_with(&format!("{}/", pair[0])) {
                return Err(InputError::Twice(pair[0].clone()));
            }
        }
        Ok(InputSet { files: set })
    }

    /// The files, by path.
    pub fn files(&self) -> impl Iterator<Item = &InputFile> {
        self.files.values()
    }

    /// Writes the set fresh into `tree`: the inputs directory is removed and made again, and
    /// each file written with mode 0644. Returns the manifest of what was written.
    pub fn write_fresh(&self, tree: &Path) -> Result<Manifest, InputError> {
        let mut dir = tree.to_path_buf();
        for (index, part) in INPUTS_DIR.iter().enumerate() {
            dir.push(part);
            let last = index + 1 == INPUTS_DIR.len();
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.is_dir() => {
                    if last {
                        remove_all(&dir)?;
                        make_dir(&dir)?;
                    }
                }
                Ok(_) => return Err(InputError::Unsafe(dir)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => make_dir(&dir)?,
                Err(source) => {
                    return Err(InputError::Io {
                        context: format!("cannot read {}", dir.display()),
                        source,
                    });
                }
            }
        }
        let mut manifest = Manifest::default();
        for file in self.files.values() {
            let path = dir.join(&file.path);
            let mut parent = dir.clone();
            let parts: Vec<&str> = file.path.split('/').collect();
            for part in &parts[..parts.len() - 1] {
                parent.push(part);
                match std::fs::symlink_metadata(&parent) {
                    Ok(meta) if meta.is_dir() => {}
                    Ok(_) => return Err(InputError::Unsafe(parent)),
                    Err(_) => make_dir(&parent)?,
                }
            }
            let mut out = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(FILE_MODE)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(&path)
                .map_err(io(format!("cannot create {}", path.display())))?;
            out.write_all(&file.bytes)
                .map_err(io(format!("cannot write {}", path.display())))?;
            std::fs::set_permissions(&path, Permissions::from_mode(FILE_MODE))
                .map_err(io(format!("cannot set the mode of {}", path.display())))?;
            manifest.files.insert(
                file.path.clone(),
                ManifestEntry {
                    sha256: sha256_hex(&file.bytes),
                    source: file.source.clone(),
                },
            );
        }
        Ok(manifest)
    }
}

/// One file of a manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    /// The lowercase hex sha256 of the bytes written.
    pub sha256: String,
    /// Where the bytes came from.
    pub source: String,
}

/// The input manifest of one attempt: the path and sha256 of each input written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    /// The files, by path under the inputs directory.
    pub files: BTreeMap<String, ManifestEntry>,
}

/// How an input differs from the manifest after the attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The input's bytes changed, or something other than a file took its place.
    Changed(String),
    /// The input is gone.
    Removed(String),
    /// A path the manifest does not hold appeared.
    Added(String),
}

impl Change {
    /// The path under the inputs directory.
    pub fn path(&self) -> &str {
        match self {
            Change::Changed(path) | Change::Removed(path) | Change::Added(path) => path,
        }
    }

    /// What happened to it, in words.
    pub fn verb(&self) -> &'static str {
        match self {
            Change::Changed(_) => "changed",
            Change::Removed(_) => "removed",
            Change::Added(_) => "added",
        }
    }
}

/// The inputs directory of `tree`.
pub fn inputs_dir(tree: &Path) -> PathBuf {
    INPUTS_DIR
        .iter()
        .fold(tree.to_path_buf(), |path, part| path.join(part))
}

/// How the inputs in `tree` differ from `manifest`, by path. Nothing is followed through a
/// symlink: a symlink at an input's path is a change, and one anywhere else an addition.
pub fn changes(tree: &Path, manifest: &Manifest) -> Vec<Change> {
    let found = hashes(&inputs_dir(tree));
    let mut changes = Vec::new();
    for (path, entry) in &manifest.files {
        match found.get(path) {
            None => changes.push(Change::Removed(path.clone())),
            Some(Some(sha256)) if *sha256 == entry.sha256 => {}
            Some(_) => changes.push(Change::Changed(path.clone())),
        }
    }
    for path in found.keys() {
        if !manifest.files.contains_key(path) {
            changes.push(Change::Added(path.clone()));
        }
    }
    changes.sort_by(|a, b| a.path().cmp(b.path()));
    changes
}

/// Every entry below `dir` that is not a directory, by its `/`-joined path relative to `dir`:
/// a regular file with its sha256, anything else with `None`.
fn hashes(dir: &Path) -> BTreeMap<String, Option<String>> {
    let mut found = BTreeMap::new();
    let is_dir = std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir());
    if !is_dir {
        return found;
    }
    let mut pending = vec![String::new()];
    while let Some(relative) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(dir.join(&relative)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(kind) if kind.is_file() => {
                    let hash = std::fs::read(entry.path())
                        .ok()
                        .map(|bytes| sha256_hex(&bytes));
                    found.insert(path, hash);
                }
                _ => {
                    found.insert(path, None);
                }
            }
        }
    }
    found
}

/// Refuses a path that is not a plain relative one.
fn check_path(path: &str) -> Result<(), InputError> {
    // `Path::components` drops an interior `.`, so the segments are checked as written.
    let plain = !path.contains('\0')
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(())
    } else {
        Err(InputError::Path(path.to_owned()))
    }
}

/// The lowercase hex sha256 of `bytes`.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Makes `dir` with mode 0755 exactly.
pub(crate) fn make_dir(dir: &Path) -> Result<(), InputError> {
    DirBuilder::new()
        .mode(DIR_MODE)
        .create(dir)
        .map_err(io(format!("cannot create {}", dir.display())))?;
    std::fs::set_permissions(dir, Permissions::from_mode(DIR_MODE))
        .map_err(io(format!("cannot set the mode of {}", dir.display())))
}

/// Removes `dir` and everything in it, making each directory writable first and never following
/// a symlink.
pub(crate) fn remove_all(dir: &Path) -> Result<(), InputError> {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(InputError::Io {
                context: format!("cannot read {}", dir.display()),
                source,
            });
        }
    };
    if !meta.is_dir() {
        return std::fs::remove_file(dir).map_err(io(format!("cannot remove {}", dir.display())));
    }
    std::fs::set_permissions(dir, Permissions::from_mode(0o700))
        .map_err(io(format!("cannot set the mode of {}", dir.display())))?;
    let entries = std::fs::read_dir(dir).map_err(io(format!("cannot read {}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(io(format!("cannot read {}", dir.display())))?;
        remove_all(&entry.path())?;
    }
    std::fs::remove_dir(dir).map_err(io(format!("cannot remove {}", dir.display())))
}
