//! `mintswarm-runner tool gate-paths --config FILE`: the findings of
//! [`mintswarm_rules::gate_paths`], the paths each gate's command loads that its `paths` do not
//! cover, the unknown package names and the crate reads that leave their crate, from the config
//! in `FILE`, the tree at `HEAD` and the workspace members.
//!
//! It reads the config from `FILE` on the filesystem, a path relative to the working directory
//! or absolute, given once. It then opens the working directory's repository as
//! [`super::gate_select`] does, lists the files of the commit at `HEAD` and reads those the rule
//! follows from the same commit, so uncommitted edits to them are not seen. When `Cargo.toml` is
//! tracked at `HEAD`, it takes the members from `cargo metadata --no-deps --offline` at the top
//! of the worktree, which reads the working tree's manifests; otherwise there are none. It takes
//! no other argument.
//!
//! It enforces: it prints one line per finding on stdout and exits 1 when there is any, and
//! exits 0 with nothing on stdout when there is none. Any unusable input, a failed
//! `cargo metadata` among them, is one `gate-paths: ` line on stderr, exit 2 and nothing on
//! stdout. It makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_config::{Error as ConfigError, RepoConfig, load_repo_config};
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::gate_paths::{self, Inputs};
use mintswarm_rules::gate_select::Graph;

use super::changed::failure;
use super::check::{file_flags, read};
use super::gate_select::checkout;
use crate::exec::git::{GitError, GitStore};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-paths --config FILE";

/// The git mode of a gitlink, which has no bytes to read.
const GITLINK: u32 = 0o160000;

/// Runs the tool on `argv`, the arguments after `tool gate-paths` exactly as given, in the
/// working directory `cwd`, writing the findings to `stdout` or the one error line to `stderr`.
/// Failures to write either are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match report(argv, cwd) {
        Ok(text) => {
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(if text.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            })
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "gate-paths: {unusable}");
            Err(unusable)
        }
    }
}

/// The findings, one line each, or why there are none.
fn report(argv: &[OsString], cwd: &Path) -> Result<String, Unusable> {
    let [path] = file_flags(argv, ["--config"], cwd, USAGE)?;
    let config = load(&read(&path)?, &path)?;
    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err(Unusable::new("not in a repository")),
        Err(error) => return Err(failure(&error)),
    };
    let store = &checkout.store;
    let head = checkout
        .head
        .clone()
        .ok_or_else(|| Unusable::new("HEAD is not a commit"))?;

    let files: Vec<String> = store
        .list_tree(&head)
        .map_err(|error| failure(&error))?
        .into_iter()
        .filter(|entry| entry.mode != GITLINK)
        .filter_map(|entry| String::from_utf8(entry.path.0).ok())
        .collect();
    let mut read = |path: &str| {
        store
            .read_blob(&head, &RepoPath(path.as_bytes().to_vec()))
            .map_err(|error| failure(&error))
    };
    let graph = if files.iter().any(|file| file == "Cargo.toml") {
        Some(Graph::from_metadata(&checkout::metadata(
            &checkout.top,
            "",
        )?)?)
    } else {
        None
    };
    let members = graph.as_ref().map_or(&[][..], Graph::members);
    let findings = gate_paths::findings(Inputs::from(&config), members, &files, &mut read)?;

    Ok(findings
        .iter()
        .map(|finding| format!("{finding}\n"))
        .collect())
}

/// The config in `bytes`, read from `path`, or why it does not load, naming `path`: not UTF-8,
/// not valid YAML (by its class alone), or the loader's schema error.
fn load(bytes: &[u8], path: &Path) -> Result<RepoConfig, Unusable> {
    let shown = path.display();
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("config: {shown} is not UTF-8")))?;
    load_repo_config(text).map_err(|error| {
        Unusable::new(match error {
            ConfigError::Yaml { .. } => format!("config: {shown} is not valid YAML"),
            ConfigError::Schema { .. } => format!("config: {shown}: {error}"),
        })
    })
}
