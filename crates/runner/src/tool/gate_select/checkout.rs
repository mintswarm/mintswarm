//! The merge-base checkout `--checkout` names, and the `cargo metadata` read in it.
//!
//! [`check`] canonicalises the directory and requires that it is the top of a worktree, that its
//! `HEAD` is the merge base, and that `git status --porcelain --untracked-files=normal` prints
//! nothing ([`is_clean`]): no modified tracked file and no untracked file that is not ignored,
//! since an untracked manifest would change the member graph unseen. [`metadata`] runs
//! `cargo metadata --format-version 1 --no-deps --offline` there, with the checkout as its
//! working directory so that rustup and Cargo take the merge base's toolchain file and Cargo
//! config, offline and with stdin closed. Neither needs the network.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use mintswarm_domain::ids::RevId;
use mintswarm_rules::exit::Unusable;

use super::super::changed::failure;
use crate::exec::git::{GitError, GitStore, remove_dropped_env, replace_urls, stderr_start};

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
    if !is_clean(&dir)? {
        return Err(Unusable::new("--checkout is not clean"));
    }
    Ok(dir)
}

/// Whether `git status --porcelain --untracked-files=normal` prints nothing in `dir`: no
/// modified tracked file and no untracked file that is not ignored.
pub fn is_clean(dir: &Path) -> Result<bool, Unusable> {
    // The runner's neutral environment drops the variables that would point git at another
    // repository, index, configuration or attribute source; the user's own configuration is kept.
    let mut status = Command::new("git");
    remove_dropped_env(&mut status);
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
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            tracing::warn!(error = %error, "cannot run git status");
            Unusable::new("the VCS failed")
        })?;
    if !output.status.success() {
        tracing::warn!(stderr = %stderr_start(&output), "git status failed");
        return Err(Unusable::new("the VCS failed"));
    }
    Ok(output.stdout.is_empty())
}

/// What `cargo metadata --format-version 1 --no-deps --offline` prints for the workspace whose
/// root manifest is `dir/Cargo.toml`. Its errors end in `context`, such as ` in --checkout`.
pub fn metadata(dir: &Path, context: &str) -> Result<Vec<u8>, Unusable> {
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
            Unusable::new(format!("cannot run cargo metadata{context}"))
        })?;
    if !output.status.success() {
        tracing::warn!(stderr = %cargo_stderr(&output), "cargo metadata failed");
        return Err(Unusable::new(format!("cargo metadata failed{context}")));
    }
    Ok(output.stdout)
}

/// The start of what Cargo wrote to standard error, without what can hold a token: the lines it
/// quotes from a file, which start with digits or spaces and then a vertical bar, are dropped, and
/// each URL is replaced by `[url]`. The file's name, the position and the cause stay.
fn cargo_stderr(output: &Output) -> String {
    let quoted = |line: &&str| {
        line.trim_start_matches(|c: char| c == ' ' || c.is_ascii_digit())
            .starts_with('|')
    };
    let start = stderr_start(output);
    let kept: Vec<&str> = start.lines().filter(|line| !quoted(line)).collect();
    replace_urls(&kept.join("\n"))
}
