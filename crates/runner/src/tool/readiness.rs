//! `mintswarm-runner tool readiness --worktree DIR --ref REF [--json PATH] [--run-gates]`, the port
//! of `.mintswarm/dogfood/readiness/check.py`.
//!
//! It reports, at the commit REF resolves to in the worktree's repository, which pipeline
//! features the repository is missing, as the signals of [`mintswarm_rules::readiness`]. The commit
//! is read through git alone, with the neutral git environment of [`GitStore`]: the file list with
//! `ls-tree`, blobs with `cat-file`, and the config parsed with [`parse_yaml`], section by section,
//! never with the strict loader. The config's path is
//! [`CONFIG_FILE`](mintswarm_config::CONFIG_FILE) under the definitions location's path of the
//! setup file at the commit, or under [`DEFINITIONS_DIR`] when the commit holds no setup file; no
//! file is read from the working tree, and a setup file that is unusable, or whose definitions are
//! out of the tree, is unusable input. No script under `.mintswarm/dogfood/`
//! and no `yq` is run: agents-drift renders with [`render_agents`]'s renderer over a temporary copy
//! of the commit's stage sources and agents.
//!
//! `--ref` is required, `--json` and `--run-gates` optional; each is given at most once. Anything
//! else, an empty value, a value that is an argument name or a REF starting with `-` is unusable
//! input. The first action is to delete any stale file at each PATH that follows a `--json` in the
//! arguments.
//!
//! With `--run-gates`, after the static signals, each gate gates-run accepts runs as [`gates`]
//! describes, giving one `gates gate:<name>` signal each, or one failing `gates gate-run` signal
//! when there is none.
//!
//! The verdict, written to PATH with `--json` through [`atomic_write::write`], has the keys
//! `tool`, `version`, `ref`, `config`, `verdict` and `signals`, in that order. One line per signal
//! is printed, then `readiness: ready` or `readiness: gaps`.
//!
//! Exits 0 when every signal passes, 1 when any fails, and 2 on unusable input with one
//! `readiness: <cause>` line on stderr, nothing on stdout and no verdict: bad arguments, a stale
//! verdict that cannot be deleted, a directory outside a repository, a ref that does not resolve
//! to a commit, a tracked path that is not UTF-8, a config that is not a regular file, not UTF-8,
//! not YAML or not a mapping at the top, git failing, a temporary copy that cannot be written, a
//! gate worktree that cannot be added or removed, or SIGTERM, SIGINT or SIGHUP during the gates.

pub mod gates;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use mintswarm_config::{DEFINITIONS_DIR, parse_yaml};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::io_phrase::write_phrase;
use mintswarm_rules::py::repr_str;
use mintswarm_rules::readiness::{
    self, Drift, Entry, REGULAR, RENDERED_AGENTS, Reads, STAGE_SOURCES, Tree,
};
use serde_json::Value;

use super::project_setup::{SetupError, checkout_repository, config_file_under, record_at};
use super::{atomic_write, render_agents};
use crate::exec::git::GitStore;

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool readiness --worktree DIR --ref REF [--json PATH] [--run-gates]";

/// The arguments the tool takes.
const ARGS: [&str; 3] = ["--ref", "--json", "--run-gates"];

/// The arguments that take a value.
const VALUED: [&str; 2] = ["--ref", "--json"];

/// The drift lines agents-drift reports.
const DRIFT_PREFIXES: [&str; 3] = ["missing: ", "differs: ", "orphan: "];

/// Runs the tool on `argv`, the arguments after `tool readiness` exactly as given, in the working
/// directory `worktree`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match readiness(argv, worktree) {
        Ok((verdict, lines)) => {
            let _ = stdout.write_all(lines.as_bytes());
            let _ = stdout.flush();
            Ok(verdict)
        }
        Err(unusable) => {
            let message = one_line(unusable.message());
            let _ = writeln!(stderr, "readiness: {message}");
            Err(Unusable::new(message))
        }
    }
}

/// `text` with every run of whitespace made one space.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The parsed arguments.
#[derive(Debug)]
struct Args {
    reference: String,
    json: Option<String>,
    run_gates: bool,
}

/// The arguments as UTF-8 text.
fn texts(argv: &[OsString]) -> Result<Vec<String>, Unusable> {
    argv.iter()
        .map(|arg| {
            arg.to_str().map(str::to_owned).ok_or_else(|| {
                Unusable::new(format!(
                    "argument {} is not UTF-8; {USAGE}",
                    repr_str(&arg.to_string_lossy())
                ))
            })
        })
        .collect()
}

/// Every PATH that follows a `--json`, even in arguments that do not parse.
fn stale_targets(argv: &[OsString]) -> Vec<&OsString> {
    argv.windows(2)
        .filter(|pair| {
            pair[0] == "--json" && !pair[1].is_empty() && !ARGS.iter().any(|name| pair[1] == **name)
        })
        .map(|pair| &pair[1])
        .collect()
}

/// Deletes the stale file at every `--json` PATH.
fn remove_stale(argv: &[OsString], cwd: &Path) -> Result<(), Unusable> {
    for target in stale_targets(argv) {
        match std::fs::remove_file(cwd.join(target)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Unusable::new(format!(
                    "cannot delete the stale verdict {}: {}",
                    Path::new(target).display(),
                    write_phrase(error.kind())
                )));
            }
        }
    }
    Ok(())
}

fn parse_args(argv: &[String]) -> Result<Args, Unusable> {
    let mut given: BTreeMap<&str, Option<&str>> = BTreeMap::new();
    let mut i = 0;
    while i < argv.len() {
        let name = argv[i].as_str();
        if !ARGS.contains(&name) {
            return Err(Unusable::new(format!(
                "unknown argument {}; {USAGE}",
                repr_str(name)
            )));
        }
        if given.contains_key(name) {
            return Err(Unusable::new(format!("{name} given twice; {USAGE}")));
        }
        if !VALUED.contains(&name) {
            given.insert(name, None);
            i += 1;
            continue;
        }
        match argv.get(i + 1) {
            Some(value) if !value.is_empty() && !ARGS.contains(&value.as_str()) => {
                given.insert(name, Some(value));
                i += 2;
            }
            _ => return Err(Unusable::new(format!("{name} needs a value; {USAGE}"))),
        }
    }
    let Some(Some(reference)) = given.get("--ref") else {
        return Err(Unusable::new(format!("missing --ref; {USAGE}")));
    };
    if reference.starts_with('-') {
        return Err(Unusable::new(format!(
            "--ref must not start with '-': {}",
            repr_str(reference)
        )));
    }
    Ok(Args {
        reference: (*reference).to_owned(),
        json: given.get("--json").copied().flatten().map(str::to_owned),
        run_gates: given.contains_key("--run-gates"),
    })
}

/// A git failure as unusable input, in the adapter's own words.
fn git_failure(error: impl std::fmt::Display) -> Unusable {
    Unusable::new(error.to_string())
}

/// The verdict and the printed lines of a run.
fn readiness(argv: &[OsString], cwd: &Path) -> Result<(Verdict, String), Unusable> {
    remove_stale(argv, cwd)?;
    let args = parse_args(&texts(argv)?)?;
    let checkout = GitStore::open_checkout(cwd).map_err(git_failure)?;
    let store = &checkout.store;
    let commit = store
        .resolve_rev(&args.reference)
        .map_err(git_failure)?
        .ok_or_else(|| {
            Unusable::new(format!(
                "ref {} does not resolve to a commit",
                repr_str(&args.reference)
            ))
        })?;
    let mut entries = Vec::new();
    for entry in store.list_tree(&commit).map_err(git_failure)? {
        let path = String::from_utf8(entry.path.0).map_err(|error| {
            Unusable::new(format!(
                "a tracked path at {} is not UTF-8: {}",
                commit.0,
                repr_str(&String::from_utf8_lossy(error.as_bytes()))
            ))
        })?;
        entries.push(Entry {
            path,
            mode: entry.mode,
        });
    }
    let tree = Tree::new(entries);
    let config_path = config_path(store, &commit)?;
    let config = read_config(store, &commit, &tree, &config_path)?;
    let reads = GitReads {
        store,
        commit: &commit,
        cache: RefCell::new(BTreeMap::new()),
    };
    let mut signals = readiness::evaluate(&commit.0, &tree, &config_path, config.as_ref(), &reads)?;
    if args.run_gates {
        let mut ran = gates::run(store, &commit, &config_path, config.as_ref())?;
        signals.append(&mut ran.signals);
        // A signal that arrives after the gates still stops the run before the verdict.
        ran.terminate.check()?;
    }
    if let Some(path) = &args.json {
        let shown = config.as_ref().map(|_| config_path.as_str());
        let text = readiness::verdict(&args.reference, &commit.0, shown, &signals);
        atomic_write::write(&cwd.join(path), text.as_bytes()).map_err(|error| {
            Unusable::new(format!(
                "cannot write the verdict {path}: {}",
                write_phrase(error.kind())
            ))
        })?;
    }
    let verdict = if readiness::ready(&signals) {
        Verdict::Clean
    } else {
        Verdict::Hit
    };
    Ok((verdict, readiness::lines(&signals)))
}

/// The config's path, from the setup file at `commit` in `store`:
/// [`CONFIG_FILE`](mintswarm_config::CONFIG_FILE) under its definitions location's path, or under
/// [`DEFINITIONS_DIR`] when the commit holds no setup file; a setup file that is unusable, or
/// whose definitions are out of the tree, is unusable.
fn config_path(store: &GitStore, commit: &RevId) -> Result<String, Unusable> {
    match record_at(store, commit, &commit.0) {
        Ok(record) => {
            checkout_repository(&record).map_err(Unusable::new)?;
            Ok(config_file_under(&record.definitions().path))
        }
        Err(SetupError::Missing) => Ok(config_file_under(DEFINITIONS_DIR)),
        Err(error) => Err(Unusable::new(error.to_string())),
    }
}

/// The config at `path` in the commit, `None` when it has none; a config that is not a regular
/// file, not UTF-8, not YAML or not a mapping at the top is unusable.
fn read_config(
    store: &GitStore,
    commit: &RevId,
    tree: &Tree,
    path: &str,
) -> Result<Option<Value>, Unusable> {
    let Some(&mode) = tree.modes.get(path) else {
        return Ok(None);
    };
    let at = &commit.0;
    if !REGULAR.contains(&mode) {
        return Err(Unusable::new(format!(
            "{path} at {at} is not a regular file (mode {mode:06o})"
        )));
    }
    let bytes = store
        .read_blob(commit, &RepoPath(path.as_bytes().to_vec()))
        .map_err(git_failure)?
        .ok_or_else(|| Unusable::new(format!("{path} at {at} cannot be read")))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("{path} at {at} is not UTF-8")))?;
    // A YAML failure is worded from its class alone: its message may carry the parser's text.
    let value =
        parse_yaml(&text).map_err(|_| Unusable::new(format!("{path} at {at} is not YAML")))?;
    if !value.is_object() {
        return Err(Unusable::new(format!(
            "{path} at {at} is not a mapping at the top"
        )));
    }
    Ok(Some(value))
}

/// The signals' reads over the commit.
struct GitReads<'a> {
    store: &'a GitStore,
    commit: &'a RevId,
    cache: RefCell<BTreeMap<String, Vec<u8>>>,
}

impl Reads for GitReads<'_> {
    fn blob(&self, path: &str) -> Result<Vec<u8>, Unusable> {
        if let Some(bytes) = self.cache.borrow().get(path) {
            return Ok(bytes.clone());
        }
        let bytes = self
            .store
            .read_blob(self.commit, &RepoPath(path.as_bytes().to_vec()))
            .map_err(git_failure)?
            .ok_or_else(|| Unusable::new(format!("{path} at {} is no blob", self.commit.0)))?;
        self.cache
            .borrow_mut()
            .insert(path.to_owned(), bytes.clone());
        Ok(bytes)
    }

    fn on_path(&self, tool: &str) -> bool {
        on_path(tool, std::env::var_os("PATH"))
    }

    fn render(&self, selected: &[String]) -> Result<Drift, Unusable> {
        let copy = tempfile::Builder::new()
            .prefix("msw-readiness-")
            .tempdir()
            .map_err(|error| {
                Unusable::new(format!(
                    "cannot make a temporary copy of the stage agents: {}",
                    write_phrase(error.kind())
                ))
            })?;
        let root = copy.path();
        let cannot_write = |path: &str, error: std::io::Error| {
            Unusable::new(format!(
                "cannot copy {path} to a temporary directory: {}",
                write_phrase(error.kind())
            ))
        };
        for dir in [STAGE_SOURCES, RENDERED_AGENTS] {
            std::fs::create_dir_all(root.join(dir)).map_err(|error| cannot_write(dir, error))?;
        }
        for path in selected {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|error| cannot_write(path, error))?;
            }
            std::fs::write(&target, self.blob(path)?).map_err(|error| cannot_write(path, error))?;
        }
        let clean = |text: &str| {
            let root = root.to_string_lossy();
            text.replace(&format!("{root}/"), "")
                .replace(root.as_ref(), "<copy>")
        };
        let drift = render_agents::render(root)
            .and_then(|rendered| render_agents::drift_lines(root, &rendered));
        let outcome = match drift {
            Ok(lines) => Drift::Lines(
                lines
                    .into_iter()
                    .filter(|line| DRIFT_PREFIXES.iter().any(|prefix| line.starts_with(prefix)))
                    .map(|line| clean(&line))
                    .collect(),
            ),
            Err(unusable) => Drift::SourceError(one_line(&clean(unusable.message()))),
        };
        // The copy is removed when it goes out of scope; a failure to remove it is not the
        // signal's.
        drop(copy);
        Ok(outcome)
    }
}

/// Whether an executable file named `tool` is in one of the directories of `path`, as Python's
/// `shutil.which` finds it.
fn on_path(tool: &str, path: Option<OsString>) -> bool {
    let Some(path) = path else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let dir = if dir.as_os_str().as_bytes().is_empty() {
            Path::new(".").to_owned()
        } else {
            dir
        };
        std::fs::metadata(dir.join(tool))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}
