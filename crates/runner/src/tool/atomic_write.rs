//! The runner's one single-file atomic writer. The bytes go to a temporary file beside the
//! target, named `.<name>.` and a random suffix, which is synced and then renamed onto the target,
//! so a reader of the target sees either its previous contents or the new ones, never a part of
//! them, after a killed process as well as after a crash.
//!
//! [`stage`] writes and syncs the temporary file, and [`Staged::persist`] renames it into place;
//! [`write`] does both. [`Staged::persist_noclobber`] renames it only when the target does not
//! exist yet, for files that are written once and never replaced. Callers that write several files
//! all or none, as [`save_output::write_both`](super::save_output::write_both) does, stage every
//! file first and persist them in turn.

use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

/// A file written and synced beside its target, not yet renamed onto it. Dropping it removes the
/// temporary file and leaves the target as it was.
#[derive(Debug)]
pub struct Staged {
    temp: NamedTempFile,
    path: PathBuf,
}

impl Staged {
    /// The target the file is renamed onto by [`Staged::persist`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Sets the temporary file's permissions, which it keeps when it is renamed onto its target.
    pub fn set_permissions(&self, permissions: fs::Permissions) -> io::Result<()> {
        self.temp.as_file().set_permissions(permissions)
    }

    /// Renames the temporary file onto its target, replacing what was there. On an error the
    /// temporary file is removed and the target is left as it was.
    pub fn persist(self) -> io::Result<()> {
        self.temp
            .persist(&self.path)
            .map(drop)
            .map_err(|failed| failed.error)
    }

    /// Renames the temporary file onto its target only when the target does not exist, with the
    /// platform's no-replace rename. An existing target is [`ErrorKind::AlreadyExists`] and keeps
    /// its bytes. On every error the temporary file is removed.
    pub fn persist_noclobber(self) -> io::Result<()> {
        self.temp
            .persist_noclobber(&self.path)
            .map(drop)
            .map_err(|failed| failed.error)
    }
}

/// Writes `bytes` to a temporary file beside `path`, named `.<name>.` and a random suffix, and
/// syncs it. The parent directories of `path` are created as needed. A `path` that names no file,
/// as `/` or `..` do, is [`ErrorKind::InvalidInput`]. On an error no temporary file is left.
pub fn stage(path: &Path, bytes: &[u8]) -> io::Result<Staged> {
    let name = path.file_name().ok_or(ErrorKind::InvalidInput)?;
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    fs::create_dir_all(dir)?;
    let mut prefix = OsString::from(".");
    prefix.push(name);
    prefix.push(".");
    // the temporary is removed when it is dropped, so an early return leaves none behind
    let mut temp = tempfile::Builder::new().prefix(&prefix).tempfile_in(dir)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    Ok(Staged {
        temp,
        path: path.to_owned(),
    })
}

/// Replaces the contents of `path` with `bytes` atomically: [`stage`], then [`Staged::persist`].
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(path, bytes)?.persist()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut found: Vec<String> = fs::read_dir(dir)
            .expect("the directory is readable")
            .map(|entry| {
                entry
                    .expect("an entry is readable")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn write_replaces_the_contents() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("record.json");
        fs::write(&path, "old\n").expect("a previous file");
        write(&path, b"new\n").expect("the file is written");
        assert_eq!(fs::read_to_string(&path).expect("the file"), "new\n");
        assert_eq!(names(dir.path()), ["record.json"]);
    }

    #[test]
    fn a_dropped_stage_leaves_the_previous_file_and_no_temporary() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("record.json");
        fs::write(&path, "old\n").expect("a previous file");
        let staged = stage(&path, b"new\n").expect("the file is staged");
        assert_eq!(staged.path(), path);
        assert_eq!(
            names(dir.path()).len(),
            2,
            "the temporary sits beside the file"
        );
        drop(staged);
        assert_eq!(fs::read_to_string(&path).expect("the file"), "old\n");
        assert_eq!(names(dir.path()), ["record.json"]);
    }

    #[test]
    fn the_temporary_is_named_after_the_target() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("record.json");
        let _staged = stage(&path, b"new\n").expect("the file is staged");
        let found = names(dir.path());
        assert_eq!(found.len(), 1);
        assert!(found[0].starts_with(".record.json."), "{found:?}");
    }

    #[test]
    fn parent_directories_are_created() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("a/b/record.json");
        write(&path, b"new\n").expect("the file is written");
        assert_eq!(fs::read_to_string(&path).expect("the file"), "new\n");
    }

    #[test]
    fn a_path_without_a_name_is_refused() {
        let error = stage(Path::new("/"), b"x").expect_err("`/` names no file");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
    }

    #[test]
    fn persist_noclobber_refuses_an_existing_target() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("record.json");
        fs::write(&path, "old\n").expect("a previous file");
        let error = stage(&path, b"new\n")
            .expect("the file is staged")
            .persist_noclobber()
            .expect_err("the target exists");
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).expect("the file"), "old\n");
        assert_eq!(names(dir.path()), ["record.json"]);
    }

    #[test]
    fn persist_noclobber_writes_a_new_target() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("v1/ab/record.json");
        stage(&path, b"new\n")
            .expect("the file is staged")
            .persist_noclobber()
            .expect("the target is absent");
        assert_eq!(fs::read_to_string(&path).expect("the file"), "new\n");
        assert_eq!(names(&dir.path().join("v1/ab")), ["record.json"]);
    }

    #[test]
    fn a_failed_persist_leaves_no_temporary() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("record.json");
        fs::create_dir(&path).expect("a directory where the file goes");
        fs::write(path.join("keep"), "").expect("a file that keeps the directory non-empty");
        assert!(write(&path, b"new\n").is_err());
        assert_eq!(names(dir.path()), ["record.json"]);
    }
}
