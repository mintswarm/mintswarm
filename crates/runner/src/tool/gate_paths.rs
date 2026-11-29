//! `mintswarm-runner tool gate-paths`: the files each gate's command loads that its `paths` do
//! not cover, by [`mintswarm_rules::gate_paths`], from the tree at `HEAD`.
//!
//! It opens the working directory's repository as [`super::gate_select`] does, reads
//! `.mintswarm/config.yaml` at `HEAD`, lists the commit's files and reads those the rule follows
//! from the same commit, so uncommitted edits are not seen. It takes no arguments.
//!
//! It prints one line per finding on stdout and exits 0 whatever it finds: it reports and does
//! not enforce. Any unusable input is one `gate-paths: ` line on stderr, exit 2 and nothing on
//! stdout. It makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::gate_paths;
use mintswarm_rules::gate_select::{self, CONFIG, Gates};

use super::changed::failure;
use crate::exec::git::{GitError, GitStore};

/// The usage line, appended to the argument refusal.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-paths";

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
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "gate-paths: {unusable}");
            Err(unusable)
        }
    }
}

/// The findings, one line each, or why there are none.
fn report(argv: &[OsString], cwd: &Path) -> Result<String, Unusable> {
    if !argv.is_empty() {
        return Err(Unusable::new(format!("takes no arguments; {USAGE}")));
    }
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

    let config = store
        .read_blob(&head, &RepoPath(CONFIG.as_bytes().to_vec()))
        .map_err(|error| failure(&error))?
        .ok_or_else(|| Unusable::new(format!("no {CONFIG} at HEAD")))?;
    let config = gate_select::load(&config)?;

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
    let findings = gate_paths::findings(Gates::from(&config), &files, &mut read)?;

    Ok(findings
        .iter()
        .map(|finding| format!("{finding}\n"))
        .collect())
}
