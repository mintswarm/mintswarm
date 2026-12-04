//! `mintswarm-runner tool gate-paths --setup FILE --location DIR`: the findings of
//! [`mintswarm_rules::gate_paths`], the paths each gate's command loads that its `paths` do not
//! cover, the unknown package names and the crate reads that leave their crate, from the
//! project config of the setup file `FILE`, the tree at `HEAD` and the workspace members.
//!
//! `FILE` and `DIR` are each given once, relative to the working directory or absolute. It opens
//! the working directory's repository as [`super::gate_select`] does and reads the project record
//! from `FILE` on the filesystem. `DIR` is the in-tree location directory, inside the top of the
//! worktree; each of the record's definitions and settings locations that is in the tree of the
//! checkout's repository must be at `DIR`, or the tool refuses. It loads the project config
//! through a working-tree location reader ([`WorkingTreeReader`]), so the location's documents
//! are read as they stand in the working tree, uncommitted edits included, and takes the
//! checkout repository's view and the paths of its source documents. It then lists the files of
//! the commit at `HEAD` and reads the scripts the rule follows from the same commit, so
//! uncommitted edits to them are not seen. When `Cargo.toml` is tracked at `HEAD`, it takes the
//! members from `cargo metadata --no-deps --offline` at the top of the worktree, which reads the
//! working tree's manifests; otherwise there are none. It takes no other argument.
//!
//! It enforces: it prints one line per finding on stdout and exits 1 when there is any, and
//! exits 0 with nothing on stdout when there is none. Any unusable input, a failed
//! `cargo metadata` among them, is one `gate-paths: ` line on stderr, exit 2 and nothing on
//! stdout. It makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::project::{CodeRepository, Location, ProjectRecord};
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::gate_paths::{self, Inputs};
use mintswarm_rules::gate_select::Graph;
use mintswarm_rules::io_phrase::read_phrase;

use super::changed::failure;
use super::check::file_flags;
use super::gate_select::{checkout, unloadable};
use super::project_setup::{
    SetupError, WorkingTreeReader, checkout_repository, load_blocking_with, record_from,
    source_paths,
};
use crate::exec::git::{GitError, GitStore};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-paths --setup FILE --location DIR";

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
    let [setup, location] = file_flags(argv, ["--setup", "--location"], cwd, USAGE)?;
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
    let shown = setup.display().to_string();
    let record = match record_from(&setup, &shown) {
        Ok(record) => record,
        Err(SetupError::Missing) => {
            return Err(Unusable::new(format!("cannot read {shown}: no such file")));
        }
        Err(error) => return Err(Unusable::new(error.to_string())),
    };
    let repository = checkout_repository(&record).map_err(Unusable::new)?;
    let location = in_tree(&checkout.top, &location)?;
    check_locations(&record, repository, &location)?;
    let reader = WorkingTreeReader::new(&checkout.top, repository, &location);
    let config = load_blocking_with(&reader, &record, &head)
        .map_err(|error| unloadable("the working tree", &record, error))?;
    let view = config.view(&repository.repo_key).ok_or_else(|| {
        Unusable::new(format!(
            "the project config has no view of {}",
            repository.repo_key
        ))
    })?;
    let sources = source_paths(view.sources());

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
    let findings = gate_paths::findings(
        Inputs::new(view.config(), &sources),
        members,
        &files,
        &mut read,
    )?;

    Ok(findings
        .iter()
        .map(|finding| format!("{finding}\n"))
        .collect())
}

/// The directory `dir` as a path from the top of the worktree `top`, `/`-separated and empty for
/// the top itself; refused when it cannot be resolved or is outside the top.
fn in_tree(top: &Path, dir: &Path) -> Result<String, Unusable> {
    let shown = dir.display();
    let resolve = |path: &Path| {
        path.canonicalize().map_err(|error| {
            Unusable::new(format!(
                "cannot resolve {}: {}",
                path.display(),
                read_phrase(error.kind())
            ))
        })
    };
    let top = resolve(top)?;
    let dir = resolve(dir)?;
    let relative = dir.strip_prefix(&top).map_err(|_| {
        Unusable::new(format!(
            "--location {shown} is outside the top of the worktree"
        ))
    })?;
    let parts: Option<Vec<&str>> = relative
        .components()
        .map(|component| component.as_os_str().to_str())
        .collect();
    parts
        .map(|parts| parts.join("/"))
        .ok_or_else(|| Unusable::new(format!("--location {shown} is not UTF-8")))
}

/// Each of `record`'s definitions and settings locations that is in the tree of `repository` is
/// at `location`; refused, naming the first that is not, its path and `--location`.
fn check_locations(
    record: &ProjectRecord,
    repository: &CodeRepository,
    location: &str,
) -> Result<(), Unusable> {
    let locations = [
        ("definitions", record.definitions()),
        ("settings", record.settings()),
    ];
    for (kind, at) in locations {
        if in_repository(at, repository) && at.path != location {
            return Err(Unusable::new(format!(
                "the {kind} location is at {:?}, not at --location {location:?}",
                at.path
            )));
        }
    }
    Ok(())
}

/// Whether `location` is in the tree of `repository`: its host and locator, the locator in any
/// ASCII case, on its work branch.
fn in_repository(location: &Location, repository: &CodeRepository) -> bool {
    location.host == repository.host
        && location
            .repository
            .eq_ignore_ascii_case(&repository.repository)
        && location.git_ref == repository.setup.work_branch
}
