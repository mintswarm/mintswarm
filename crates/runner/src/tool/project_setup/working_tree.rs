//! A [`LocationReader`] over a checkout's working tree: it reads one in-tree location's files as
//! they are on disk, uncommitted edits included, whatever commit it is asked for.
//!
//! It serves one location only: a location in the tree of the code repository it serves (its
//! host and locator, the locator compared in ASCII lower case, on the repository's work branch)
//! whose path is the one it was given. Any other location is refused with
//! [`RepoReadError::OutOfRepository`] before the disk is read. A file that is a symbolic link, a
//! directory or anything else that is not a regular file is refused with
//! [`RepoReadError::Transport`] without being followed, and so is a file whose directory,
//! symbolic links followed, resolves outside the location directory, so a read never leaves the
//! location.

use std::ffi::OsStr;
use std::fs;
use std::future::{Future, ready};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use mintswarm_config::LocationReader;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{CodeRepository, Location};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_rules::io_phrase::read_phrase;

use super::in_tree;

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
