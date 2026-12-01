//! The merge-base checkout `--checkout` names, and the `cargo metadata` read in it.
//!
//! [`check`] canonicalises the directory and requires that it is the top of a worktree, that its
//! `HEAD` is the merge base, and that `git status --porcelain --untracked-files=normal` prints
//! nothing: no modified tracked file and no untracked file that is not ignored, since an
//! untracked manifest would change the member graph unseen. [`metadata`] runs
//! `cargo metadata --format-version 1 --no-deps --offline` there, with the checkout as its
//! working directory so that rustup and Cargo take the merge base's toolchain file and Cargo
//! config, offline and with stdin closed. Neither needs the network.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mintswarm_domain::ids::RevId;
use mintswarm_rules::exit::Unusable;

use super::super::changed::failure;
use crate::exec::git::{GitError, GitStore};

/// The subset of `exec/git`'s dropped variables that locate the repository: those that would
/// point git at another repository, index, configuration or attribute source than the
/// checkout's own. The user's own configuration is kept.
const DROPPED_ENV: [&str; 13] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_ATTR_SOURCE",
];

/// `dir` canonicalised, when it is a clean checkout of `merge_base` at the top of its worktree.
pub fn check(dir: &Path, merge_base: &RevId) -> Result<PathBuf, Unusable> {
    let dir = std::fs::canonicalize(dir)
        .ok()
        .filter(|dir| dir.is_dir())
        .ok_or_else(|| Unusable::new("--checkout is not a directory"))?;
    let checkout = match GitStore::open_checkout(&dir) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => {
            return Err(Unusable::new("--checkout is not in a repository"));
        }
        Err(error) => return Err(failure(&error)),
    };
    if std::fs::canonicalize(&checkout.top).ok().as_deref() != Some(dir.as_path()) {
        return Err(Unusable::new("--checkout is not the top of its worktree"));
    }
    if checkout.head.as_ref() != Some(merge_base) {
        return Err(Unusable::new("--checkout is not at the merge base"));
    }
    let mut status = Command::new("git");
    for name in DROPPED_ENV {
        status.env_remove(name);
    }
    let output = status
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(["status", "--porcelain", "--untracked-files=normal", "-z"])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            tracing::warn!(error = %error, "cannot run git status");
            Unusable::new("the VCS failed")
        })?;
    if !output.status.success() {
        tracing::warn!(stderr = %String::from_utf8_lossy(&output.stderr), "git status failed");
        return Err(Unusable::new("the VCS failed"));
    }
    if !output.stdout.is_empty() {
        return Err(Unusable::new("--checkout is not clean"));
    }
    Ok(dir)
}

/// What `cargo metadata --format-version 1 --no-deps --offline` prints for the workspace whose
/// root manifest is `dir/Cargo.toml`.
pub fn metadata(dir: &Path) -> Result<Vec<u8>, Unusable> {
    let output = Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(dir.join("Cargo.toml"))
        .current_dir(dir)
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            tracing::warn!(error = %error, "cannot run cargo metadata");
            Unusable::new("cannot run cargo metadata in --checkout")
        })?;
    if !output.status.success() {
        tracing::warn!(stderr = %String::from_utf8_lossy(&output.stderr), "cargo metadata failed");
        return Err(Unusable::new("cargo metadata failed in --checkout"));
    }
    Ok(output.stdout)
}
