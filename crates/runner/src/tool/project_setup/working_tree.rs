//! A [`LocationReader`] over a checkout's working tree: it reads and lists one in-tree location's
//! files as they are on disk, uncommitted edits included, whatever commit it is asked for.
//!
//! It serves one location only: a location in the tree of the code repository it serves (its
//! host and locator, the locator compared in ASCII lower case, on the repository's work branch)
//! whose path is the one it was given. Any other location is refused with
//! [`RepoReadError::OutOfRepository`] before the disk is read. A file that is a symbolic link, a
//! directory or anything else that is not a regular file is refused with
//! [`RepoReadError::Transport`] without being followed, and so is a file whose directory,
//! symbolic links followed, resolves outside the location directory, so a read never leaves the
//! location.
//!
//! A directory is listed by walking it. One outside the location's path is refused, and so is one
//! that is a symbolic link or is reached through one. Below it the walk follows no symbolic link
//! and leaves out links, every entry named `.git` and every directory that holds a `.git` entry,
//! a nested repository or a worktree, such as the job worktrees under `.mintswarm/worktrees/`. A
//! file the repository tracks in such a directory is therefore left out too, with no error.

use std::ffi::OsStr;
use std::fs;
use std::future::{Future, ready};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use mintswarm_config::LocationReader;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{CodeRepository, Location};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_rules::io_phrase::read_phrase;

use super::in_tree;

/// The name of a git directory or file, which a listing never enters or lists.
const GIT: &str = ".git";

/// Reads one in-tree location of a code repository from the working tree whose top is `top`.
pub(crate) struct WorkingTreeReader<'a> {
    top: &'a Path,
    repository: &'a CodeRepository,
    location: &'a str,
}

impl<'a> WorkingTreeReader<'a> {
    /// A reader of the location at `location`, a path from the root of `repository`'s tree,
    /// from the working tree whose top is `top`.
    pub(crate) fn new(top: &'a Path, repository: &'a CodeRepository, location: &'a str) -> Self {
        WorkingTreeReader {
            top,
            repository,
            location,
        }
    }

    /// Whether this reader serves `location`: in the repository's tree, at its path.
    fn serves(&self, location: &Location) -> bool {
        in_tree(location, self.repository) && location.path == self.location
    }

    /// Whether the directory that holds `file`, shown as `shown`, resolves, symbolic links
    /// followed, to a directory under the location directory in the top; `false` when either is
    /// not there. A directory that resolves elsewhere is refused with
    /// [`RepoReadError::Transport`], naming the file.
    fn inside_location(&self, file: &Path, shown: &str) -> Result<bool, RepoReadError> {
        let resolve = |path: &Path| match path.canonicalize() {
            Ok(path) => Ok(Some(path)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(RepoReadError::Transport(format!(
                "cannot read {shown}: {}",
                read_phrase(error.kind())
            ))),
        };
        let Some(root) = resolve(&self.top.join(self.location))? else {
            return Ok(false);
        };
        let Some(parent) = file.parent() else {
            return Ok(false);
        };
        let Some(parent) = resolve(parent)? else {
            return Ok(false);
        };
        if parent.starts_with(&root) {
            Ok(true)
        } else {
            Err(RepoReadError::Transport(format!(
                "the directory of {shown} in the working tree resolves outside the location"
            )))
        }
    }

    fn read_now(
        &self,
        location: &Location,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !self.serves(location) {
            return Err(RepoReadError::OutOfRepository);
        }
        let shown = String::from_utf8_lossy(&path.0);
        let file = self.top.join(OsStr::from_bytes(&path.0));
        let unreadable = |error: io::Error| {
            RepoReadError::Transport(format!(
                "cannot read {shown}: {}",
                read_phrase(error.kind())
            ))
        };
        if !self.inside_location(&file, &shown)? {
            return Ok(None);
        }
        let metadata = match fs::symlink_metadata(&file) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(unreadable(error)),
        };
        let kind = metadata.file_type();
        let refused = if kind.is_symlink() {
            Some("a symbolic link")
        } else if kind.is_dir() {
            Some("a directory")
        } else if !kind.is_file() {
            Some("not a regular file")
        } else {
            None
        };
        if let Some(what) = refused {
            return Err(RepoReadError::Transport(format!(
                "{shown} in the working tree is {what}"
            )));
        }
        fs::read(&file).map(Some).map_err(unreadable)
    }

    fn list_now(
        &self,
        location: &Location,
        dir: &RepoPath,
    ) -> Result<Vec<RepoPath>, RepoReadError> {
        if !self.serves(location) {
            return Err(RepoReadError::OutOfRepository);
        }
        let location = RepoPath(self.location.as_bytes().to_vec());
        if *dir != location && !dir.is_inside(&location) {
            return Err(RepoReadError::Transport(format!(
                "{} in the working tree is outside the location",
                String::from_utf8_lossy(&dir.0)
            )));
        }
        let Some(root) = self.directory(dir)? else {
            return Ok(Vec::new());
        };
        let mut paths = Vec::new();
        let mut pending = vec![(root, dir.clone())];
        while let Some((directory, shown)) = pending.pop() {
            let unreadable = |error: io::Error| unlisted(&shown, &error);
            for entry in fs::read_dir(&directory).map_err(unreadable)? {
                let entry = entry.map_err(unreadable)?;
                let name = entry.file_name();
                if name == GIT {
                    continue;
                }
                let path = join(&shown, name.as_bytes());
                // The entry's own kind: a symbolic link is not followed.
                let kind = entry.file_type().map_err(|error| unlisted(&path, &error))?;
                if kind.is_file() {
                    paths.push(path);
                } else if kind.is_dir() {
                    let inner = entry.path();
                    if kind_of(&inner.join(GIT), &path)?.is_none() {
                        pending.push((inner, path));
                    }
                }
            }
        }
        paths.sort();
        Ok(paths)
    }

    /// The directory `dir` on disk, or `None` when there is none. A path with an empty, `.` or
    /// `..` segment is [`RepoReadError::InvalidPath`], and one that is a symbolic link, or is
    /// reached through one, is refused with [`RepoReadError::Transport`].
    fn directory(&self, dir: &RepoPath) -> Result<Option<PathBuf>, RepoReadError> {
        let mut directory = self.top.to_owned();
        if dir.0.is_empty() {
            return Ok(Some(directory));
        }
        let segments: Vec<&[u8]> = dir.0.split(|byte| *byte == b'/').collect();
        if segments
            .iter()
            .any(|segment| matches!(*segment, b"" | b"." | b".."))
        {
            return Err(RepoReadError::InvalidPath);
        }
        for segment in segments {
            directory.push(OsStr::from_bytes(segment));
            let Some(kind) = kind_of(&directory, dir)? else {
                return Ok(None);
            };
            if kind.is_symlink() {
                return Err(RepoReadError::Transport(format!(
                    "{} in the working tree is a symbolic link, or is reached through one",
                    String::from_utf8_lossy(&dir.0)
                )));
            }
            if !kind.is_dir() {
                return Ok(None);
            }
        }
        Ok(Some(directory))
    }
}

/// `name` in the directory `dir`, a path from the repository's root.
fn join(dir: &RepoPath, name: &[u8]) -> RepoPath {
    let mut path = dir.0.clone();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    RepoPath(path)
}

/// The kind of the entry at `path`, a symbolic link not followed, or `None` when there is none;
/// `shown` is the directory a failure names.
fn kind_of(path: &Path, shown: &RepoPath) -> Result<Option<fs::FileType>, RepoReadError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unlisted(shown, &error)),
    }
}

/// The error of a listing that failed with `error` at `shown`.
fn unlisted(shown: &RepoPath, error: &io::Error) -> RepoReadError {
    RepoReadError::Transport(format!(
        "cannot list {}: {}",
        String::from_utf8_lossy(&shown.0),
        read_phrase(error.kind())
    ))
}

impl LocationReader for WorkingTreeReader<'_> {
    fn read(
        &self,
        location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        ready(self.read_now(location, path))
    }

    fn list(
        &self,
        location: &Location,
        _commit: &RevId,
        dir: &RepoPath,
    ) -> impl Future<Output = Result<Vec<RepoPath>, RepoReadError>> + Send {
        ready(self.list_now(location, dir))
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::ids::RepoKey;
    use mintswarm_domain::setup::ProjectSetup;
    use mintswarm_domain::vcs::BranchName;

    use super::*;

    fn repository() -> CodeRepository {
        CodeRepository {
            repo_key: RepoKey::new("acme--widgets").expect("a repo key"),
            host: Host::Github,
            repository: "acme/widgets".to_owned(),
            installation_id: None,
            setup: ProjectSetup {
                work_branch: BranchName("main".to_owned()),
                required_ci: None,
            },
        }
    }

    fn location(repository: &str, path: &str) -> Location {
        Location {
            host: Host::Github,
            repository: repository.to_owned(),
            git_ref: BranchName("main".to_owned()),
            path: path.to_owned(),
            installation_id: None,
        }
    }

    fn read(top: &Path, location: &Location, path: &str) -> Result<Option<Vec<u8>>, RepoReadError> {
        let repository = repository();
        let reader = WorkingTreeReader::new(top, &repository, "factory");
        reader.read_now(location, &RepoPath(path.as_bytes().to_vec()))
    }

    fn tree() -> tempfile::TempDir {
        let top = tempfile::tempdir().expect("a temporary directory");
        fs::create_dir(top.path().join("factory")).expect("the location directory");
        fs::write(top.path().join("factory/config.yaml"), "gates: {}\n").expect("a document");
        top
    }

    #[test]
    fn a_served_file_is_read_from_the_working_tree() {
        let top = tree();
        let read = read(
            top.path(),
            &location("ACME/Widgets", "factory"),
            "factory/config.yaml",
        );
        assert_eq!(read, Ok(Some(b"gates: {}\n".to_vec())));
    }

    /// Writes a file at `path` under `top`, with its directories.
    fn put(top: &Path, path: &str) {
        let file = top.join(path);
        fs::create_dir_all(file.parent().expect("a directory")).expect("the directories");
        fs::write(file, "x").expect("a file");
    }

    /// The listing of `dir` in the location `factory` of the working tree `top`.
    fn list(top: &Path, dir: &str) -> Result<Vec<String>, RepoReadError> {
        let repository = repository();
        let reader = WorkingTreeReader::new(top, &repository, "factory");
        let dir = RepoPath(dir.as_bytes().to_vec());
        let paths = reader.list_now(&location("acme/widgets", "factory"), &dir)?;
        Ok(paths
            .into_iter()
            .map(|path| String::from_utf8(path.0).expect("a UTF-8 path"))
            .collect())
    }

    #[test]
    fn a_directory_lists_its_regular_files() {
        let top = tree();
        for path in [
            "factory/permissions/implement/shell/b.yaml",
            "factory/permissions/a.yaml",
            "factory/permissions-old/c.yaml",
            "other/d.yaml",
        ] {
            put(top.path(), path);
        }
        for (target, link) in [
            ("a.yaml", "factory/permissions/link.yaml"),
            ("implement", "factory/permissions/review"),
        ] {
            std::os::unix::fs::symlink(target, top.path().join(link)).expect("a symbolic link");
        }
        let permissions = [
            "factory/permissions/a.yaml",
            "factory/permissions/implement/shell/b.yaml",
        ]
        .map(str::to_owned);
        assert_eq!(
            list(top.path(), "factory/permissions"),
            Ok(permissions.to_vec())
        );
        let whole = list(top.path(), "factory").expect("the location lists");
        assert_eq!(whole.len(), 4, "{whole:?}");
        assert!(whole.contains(&"factory/config.yaml".to_owned()));
        for empty in [
            "factory/absent",
            "factory/config.yaml",
            "factory/config.yaml/x",
        ] {
            assert_eq!(list(top.path(), empty), Ok(Vec::new()), "{empty}");
        }
    }

    #[test]
    fn a_nested_repository_is_not_listed() {
        let top = tree();
        put(top.path(), "factory/worktrees/a/tracked.yaml");
        put(top.path(), "factory/worktrees/a/.git/config");
        put(top.path(), "factory/worktrees/b/deep/tracked.yaml");
        put(top.path(), "factory/worktrees/b/.git");
        put(top.path(), "factory/worktrees/kept.yaml");
        assert_eq!(
            list(top.path(), "factory"),
            Ok(vec![
                "factory/config.yaml".to_owned(),
                "factory/worktrees/kept.yaml".to_owned()
            ])
        );
    }

    #[test]
    fn a_linked_directory_is_refused_by_a_listing() {
        let top = tree();
        put(top.path(), "factory/real/shell/a.yaml");
        std::os::unix::fs::symlink("real", top.path().join("factory/permissions"))
            .expect("a symbolic link");
        for dir in ["factory/permissions", "factory/permissions/shell"] {
            let listed = list(top.path(), dir);
            assert!(
                matches!(listed, Err(RepoReadError::Transport(_))),
                "{dir}: {listed:?}"
            );
        }
    }

    #[test]
    fn a_listing_outside_the_location_is_refused() {
        let top = tree();
        put(top.path(), "factory-old/a.yaml");
        for dir in ["", "factory-old", "other"] {
            let listed = list(top.path(), dir);
            assert!(
                matches!(listed, Err(RepoReadError::Transport(_))),
                "{dir}: {listed:?}"
            );
        }
        for dir in [
            "factory/../factory-old",
            "factory/./a",
            "factory//a",
            "factory/",
        ] {
            assert_eq!(
                list(top.path(), dir),
                Err(RepoReadError::InvalidPath),
                "{dir}"
            );
        }
        let repository = repository();
        let reader = WorkingTreeReader::new(top.path(), &repository, "factory");
        let dir = RepoPath(b"factory".to_vec());
        for other in [
            location("acme/other", "factory"),
            location("acme/widgets", ".mintswarm"),
        ] {
            assert_eq!(
                reader.list_now(&other, &dir),
                Err(RepoReadError::OutOfRepository)
            );
        }
    }

    #[test]
    fn a_missing_file_is_none() {
        let top = tree();
        let read = read(
            top.path(),
            &location("acme/widgets", "factory"),
            "factory/settings.yaml",
        );
        assert_eq!(read, Ok(None));
    }

    #[test]
    fn another_repository_is_out_of_the_repository() {
        let top = tree();
        let read = read(
            top.path(),
            &location("acme/other", "factory"),
            "factory/config.yaml",
        );
        assert_eq!(read, Err(RepoReadError::OutOfRepository));
    }

    #[test]
    fn another_path_is_out_of_the_repository() {
        let top = tree();
        let read = read(
            top.path(),
            &location("acme/widgets", ".mintswarm"),
            "factory/config.yaml",
        );
        assert_eq!(read, Err(RepoReadError::OutOfRepository));
    }

    #[test]
    fn a_directory_is_refused() {
        let top = tree();
        fs::create_dir(top.path().join("factory/settings.yaml")).expect("a directory");
        let read = read(
            top.path(),
            &location("acme/widgets", "factory"),
            "factory/settings.yaml",
        );
        assert!(matches!(read, Err(RepoReadError::Transport(_))), "{read:?}");
    }

    #[test]
    fn a_linked_directory_out_of_the_top_is_refused_unread() {
        let top = tree();
        let outside = tempfile::tempdir().expect("a temporary directory");
        fs::write(outside.path().join("acme--widgets.yaml"), "gates: {}\n").expect("a target");
        std::os::unix::fs::symlink(outside.path(), top.path().join("factory/repositories"))
            .expect("a symbolic link");
        let read = read(
            top.path(),
            &location("acme/widgets", "factory"),
            "factory/repositories/acme--widgets.yaml",
        );
        assert!(matches!(read, Err(RepoReadError::Transport(_))), "{read:?}");
    }

    #[test]
    fn a_file_in_a_missing_directory_is_none() {
        let top = tree();
        let read = read(
            top.path(),
            &location("acme/widgets", "factory"),
            "factory/mappings/github.yaml",
        );
        assert_eq!(read, Ok(None));
    }

    #[test]
    fn a_symbolic_link_out_of_the_top_is_refused_unread() {
        let top = tree();
        let outside = tempfile::tempdir().expect("a temporary directory");
        let target = outside.path().join("secret.yaml");
        fs::write(&target, "gates: {}\n").expect("a target");
        std::os::unix::fs::symlink(&target, top.path().join("factory/settings.yaml"))
            .expect("a symbolic link");
        let read = read(
            top.path(),
            &location("acme/widgets", "factory"),
            "factory/settings.yaml",
        );
        assert!(matches!(read, Err(RepoReadError::Transport(_))), "{read:?}");
    }
}
