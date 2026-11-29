//! A commit of whole-file changes on a base commit, made with plumbing alone: the blobs are
//! written to the store, a temporary index is read from the base's tree and updated, and
//! `commit-tree` makes the commit. No working tree and no ref is touched, so a tool can propose
//! a change from a checkout without disturbing it.

use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{Identity, RepoPath};

use super::env::success;
use super::read::id_text;
use super::{GitError, GitStore};

/// One file's new content, or `None` to delete it.
pub struct FileChange {
    /// The path, relative to the top of the tree.
    pub path: RepoPath,
    /// The new bytes, or `None` to delete the file.
    pub content: Option<Vec<u8>>,
}

impl GitStore {
    /// A new commit on `base` with `changes` applied, `message` as its message and `who` as
    /// its author and committer. A changed file keeps the mode `100644`.
    pub fn commit_files(
        &self,
        base: &RevId,
        changes: &[FileChange],
        message: &str,
        who: &Identity,
    ) -> Result<RevId, GitError> {
        let base = self.checked_id(base)?.to_owned();
        let index = tempfile::NamedTempFile::new().map_err(|source| GitError::Io {
            context: "cannot create a temporary index".to_owned(),
            source,
        })?;
        let index_path = index.path().to_owned();
        // update-index wants a work tree even for --cacheinfo, which never reads one: an empty
        // directory stands in, and nothing is ever written to it.
        let work_tree = tempfile::tempdir().map_err(|source| GitError::Io {
            context: "cannot create a temporary work tree".to_owned(),
            source,
        })?;
        let with_index = |args: &[&str]| {
            let mut command = self.command(args);
            command
                .env("GIT_INDEX_FILE", &index_path)
                .env("GIT_WORK_TREE", work_tree.path());
            command
        };
        success(
            "read-tree",
            self.output(with_index(&["read-tree", &base]), "read-tree")?,
        )?;
        for change in changes {
            let path = String::from_utf8(change.path.0.clone()).map_err(|_| {
                GitError::UnsafePath(String::from_utf8_lossy(&change.path.0).into_owned())
            })?;
            match &change.content {
                Some(bytes) => {
                    let out = success(
                        "hash-object",
                        self.output_with_input(
                            self.command(["hash-object", "-w", "--stdin"]),
                            "hash-object",
                            bytes,
                        )?,
                    )?;
                    let blob = id_text(self, out.trim_ascii_end(), "hash-object")?;
                    let info = format!("100644,{blob},{path}");
                    success(
                        "update-index",
                        self.output(
                            with_index(&["update-index", "--add", "--cacheinfo", &info]),
                            "update-index",
                        )?,
                    )?;
                }
                None => {
                    success(
                        "update-index",
                        self.output(
                            with_index(&["update-index", "--force-remove", "--", &path]),
                            "update-index",
                        )?,
                    )?;
                }
            }
        }
        let out = success(
            "write-tree",
            self.output(with_index(&["write-tree"]), "write-tree")?,
        )?;
        let tree = id_text(self, out.trim_ascii_end(), "write-tree")?;
        let mut command = self.command(["commit-tree", &tree, "-p", &base]);
        command
            .env("GIT_AUTHOR_NAME", &who.name)
            .env("GIT_AUTHOR_EMAIL", &who.email)
            .env("GIT_COMMITTER_NAME", &who.name)
            .env("GIT_COMMITTER_EMAIL", &who.email);
        let out = success(
            "commit-tree",
            self.output_with_input(command, "commit-tree", message.as_bytes())?,
        )?;
        Ok(RevId(id_text(self, out.trim_ascii_end(), "commit-tree")?))
    }
}
