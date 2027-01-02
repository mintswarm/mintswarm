//! `migrate check`: the migration tree on disk checked against the tree at the merge base of a
//! revision and `HEAD`, read through git.
//!
//! [`run`] finds the merge base with `git merge-base`, lists and reads the tree's files at it
//! with `git ls-tree` and `git cat-file`, reads the tree on disk as the branch, and gives both
//! to [`check_against_base`]. The revision is refused when it starts with `-`, so git never
//! reads it as an option, and every later command names the resolved commit only.

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_core::migrations::{
    BaseRefused, BranchCheck, TreeError, check_against_base, read_tree,
};

/// What `migrate check` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The merge base of the revision and `HEAD`, as a full object name.
    pub merge_base: String,
    /// The check of the tree on disk against the tree at the merge base.
    pub check: BranchCheck,
}

/// Why `migrate check` cannot check the branch, as opposed to refusing it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckRunError {
    /// The tree's folder is missing or cannot be resolved.
    #[error("{}: the migration tree cannot be found", .tree.display())]
    NoTree {
        /// The tree as given.
        tree: PathBuf,
    },
    /// The tree is not inside a git work tree.
    #[error("{}: the migration tree is not inside a git work tree", .tree.display())]
    NotRepository {
        /// The tree, canonicalised.
        tree: PathBuf,
    },
    /// The revision starts with `-`, so git could read it as an option.
    #[error("{rev:?}: a revision cannot start with `-`")]
    OptionLike {
        /// The revision as given.
        rev: String,
    },
    /// The revision names no commit.
    #[error("{rev:?}: names no commit")]
    UnknownRev {
        /// The revision as given.
        rev: String,
    },
    /// The revision and `HEAD` have no common ancestor.
    #[error(
        "{rev:?} and HEAD have no merge base; they share no history, or a shallow clone needs more history fetched"
    )]
    NoMergeBase {
        /// The revision as given.
        rev: String,
    },
    /// A git command failed or could not run.
    #[error("git {command} failed: {detail}")]
    Git {
        /// The command and its arguments.
        command: String,
        /// Its stderr, or why it could not run.
        detail: String,
    },
    /// An entry of the tree at the merge base is not a regular file.
    #[error("{path}: at the merge base, the entry is not a regular file (mode {mode})")]
    NotAFile {
        /// The entry, relative to the repository root.
        path: String,
        /// Its mode.
        mode: String,
    },
    /// The tree on disk cannot be read.
    #[error("{0}")]
    Unreadable(TreeError),
    /// The tree at the merge base is refused by the validation.
    #[error("{0}")]
    BaseRefused(BaseRefused),
}

/// Checks the migration tree at `tree` against the tree at the merge base of `rev` and `HEAD`.
pub fn run(tree: &Path, rev: &str) -> Result<Report, CheckRunError> {
    if rev.starts_with('-') {
        return Err(CheckRunError::OptionLike {
            rev: rev.to_owned(),
        });
    }
    let root = tree
        .canonicalize()
        .ok()
        .filter(|root| root.is_dir())
        .ok_or_else(|| CheckRunError::NoTree {
            tree: tree.to_path_buf(),
        })?;
    let top = git(&root, &["rev-parse", "--show-toplevel"])
        .ok()
        .and_then(|top| PathBuf::from(top.trim_end()).canonicalize().ok())
        .ok_or_else(|| CheckRunError::NotRepository { tree: root.clone() })?;
    let relative = root
        .strip_prefix(&top)
        .map_err(|_| CheckRunError::NotRepository { tree: root.clone() })?
        .to_str()
        .ok_or_else(|| CheckRunError::NotRepository { tree: root.clone() })?
        .replace(std::path::MAIN_SEPARATOR, "/");

    let commit = git(
        &root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .map_err(|_| CheckRunError::UnknownRev {
        rev: rev.to_owned(),
    })?;
    let commit = commit.trim_end();
    let merge_base = git(&root, &["merge-base", commit, "HEAD"]).map_err(|error| match error {
        // merge-base exits 1 with no output when there is none.
        GitFailure::Status(Some(1)) => CheckRunError::NoMergeBase {
            rev: rev.to_owned(),
        },
        error => error.into_run_error(&["merge-base", commit, "HEAD"]),
    })?;
    let merge_base = merge_base.trim_end().to_owned();

    let base = base_files(&root, &merge_base, &relative)?;
    let branch = read_tree(&root).map_err(CheckRunError::Unreadable)?;
    let base: Vec<(&str, &[u8])> = base
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
        .collect();
    let branch: Vec<(&str, &[u8])> = branch
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes.as_slice()))
        .collect();
    let check = check_against_base(&base, &branch).map_err(CheckRunError::BaseRefused)?;
    Ok(Report { merge_base, check })
}

/// The files under `relative` at `commit`, as `(path relative to the tree root, bytes)` pairs.
/// A tree missing at the commit is empty.
fn base_files(
    root: &Path,
    commit: &str,
    relative: &str,
) -> Result<Vec<(String, Vec<u8>)>, CheckRunError> {
    let mut args = vec!["ls-tree", "-r", "-z", "--full-tree", commit];
    if !relative.is_empty() {
        args.extend(["--", relative]);
    }
    let listing = git(root, &args).map_err(|error| error.into_run_error(&args))?;
    let prefix = if relative.is_empty() {
        String::new()
    } else {
        format!("{relative}/")
    };
    let mut files = Vec::new();
    for entry in listing.split('\0').filter(|entry| !entry.is_empty()) {
        let malformed = || CheckRunError::Git {
            command: args.join(" "),
            detail: format!("unexpected entry {entry:?}"),
        };
        let (meta, path) = entry.split_once('\t').ok_or_else(malformed)?;
        let mut fields = meta.split(' ');
        let (Some(mode), Some(kind), Some(object)) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(malformed());
        };
        if kind != "blob" || !matches!(mode, "100644" | "100755") {
            return Err(CheckRunError::NotAFile {
                path: path.to_owned(),
                mode: mode.to_owned(),
            });
        }
        let Some(key) = path.strip_prefix(&prefix) else {
            return Err(malformed());
        };
        let read = ["cat-file", "blob", object];
        let bytes = git_bytes(root, &read).map_err(|error| error.into_run_error(&read))?;
        files.push((key.to_owned(), bytes));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}

/// Why a git command gave no output.
enum GitFailure {
    /// It could not start.
    Spawn(String),
    /// It exited with this status.
    Status(Option<i32>),
    /// It failed, with its stderr.
    Stderr(String),
    /// Its output is not UTF-8.
    NotUtf8,
}

impl GitFailure {
    fn into_run_error(self, args: &[&str]) -> CheckRunError {
        CheckRunError::Git {
            command: args.join(" "),
            detail: self.to_string(),
        }
    }
}

impl fmt::Display for GitFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "could not run git: {error}"),
            Self::Status(Some(code)) => write!(f, "exit status {code}"),
            Self::Status(None) => f.write_str("killed by a signal"),
            Self::Stderr(stderr) => f.write_str(stderr.trim_end()),
            Self::NotUtf8 => f.write_str("the output is not UTF-8"),
        }
    }
}

/// Runs git in `dir` and gives its stdout as text.
fn git(dir: &Path, args: &[&str]) -> Result<String, GitFailure> {
    String::from_utf8(git_bytes(dir, args)?).map_err(|_| GitFailure::NotUtf8)
}

/// Runs git in `dir` and gives its stdout. A failure with stderr gives the stderr, and one
/// without gives the exit status.
fn git_bytes(dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitFailure> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| GitFailure::Spawn(error.to_string()))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.trim().is_empty() {
        Err(GitFailure::Status(output.status.code()))
    } else {
        Err(GitFailure::Stderr(stderr.into_owned()))
    }
}
