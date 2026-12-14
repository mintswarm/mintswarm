//! `mintswarm-runner tool gate-select`: the gates [`mintswarm_rules::gate_select`] selects for a
//! change, from git alone, printed as the gates.json document.
//!
//! It opens the worktree's repository as [`super::pr_labels`] does. The base is a full
//! commit id; the head is `HEAD`, the default, or a full commit id; the tree, the commit the
//! project config is read at, is a full commit id and defaults to the head. Nothing
//! else, such as a branch name or a short id, is resolved, and the tree need not relate to the
//! base or the head. The changed paths are those [`super::changed`] gives, from the merge base of
//! base and head to head: both paths of a rename and every deleted path count. They are taken
//! with `--all` too, so the `selection` block always counts them.
//!
//! The project record comes from the setup file at the merge base, read from the git store and
//! never from the work tree, so a change to the setup file is read as the history it starts from
//! sets the project up; the project config is loaded through the git location reader
//! (`project_setup`). The gate list, the commands and `paths` come from the checkout
//! repository's view at the tree, and the paths of the view's
//! source documents are the paths whose change runs every gate; each gate's `crates` and
//! `pipeline.gates.crate_inputs` come from the view at the merge base, read as no declarations
//! when a document the merge base needs is missing there. `--checkout DIR` names a checkout of the
//! merge base: it must be the top of a worktree, at the merge base, with no modified tracked
//! file and no untracked file that is not ignored ([`checkout`]). When the merge base declares
//! crates in diff mode, the tool runs `cargo metadata` there for the member graph; without
//! `--checkout` it then refuses, so the crate gates fail closed.
//!
//! `--cache DIR` and `--no-cache` exclude each other. Without `--cache`, no key is computed and
//! nothing is looked up: every unit has no key and is not cached, and the `selection` block's
//! `cache` is `off: no --cache given`, or `off: --no-cache`. With `--cache DIR`, resolved against
//! the job's worktree, the first of these run-wide conditions that holds sets `cache` to its
//! reason and leaves every key null:
//!
//! - `--all`: `off: full run requested`;
//! - the working tree is not clean, as [`checkout::is_clean`] reads it: `off: the working tree is
//!   not clean`;
//! - `HEAD` is not the selection's head: `off: HEAD is not the head`;
//! - a path at the head is not UTF-8: `off: a path at the head is not UTF-8`.
//!
//! Otherwise the tool lists the head's tree, runs the merge base's toolchain probes ([`probe`]),
//! gives each unit its key with [`gate_select::select_keyed`], looks every key up in the
//! [`gate_cache`](crate::gate_cache) under `DIR`, marks the units a recorded pass covers with
//! [`gate_select::mark`], and sets `cache` to `used`.
//!
//! On success it prints the document as JSON on stdout and exits 0; any unusable input is one
//! `gate-select: ` line on stderr, exit 2 and nothing on stdout. It makes no network call of its
//! own; the toolchain probes are the merge base's commands, run with `RUSTUP_AUTO_INSTALL=0` so
//! that a missing rustup toolchain hashes as a failure instead of being installed.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::{Error as ConfigError, ProjectConfigError, RepoConfig};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::vcs::{TreeEntry, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::gate_select::{
    self, Base, Declarations, Document, Gates, Graph, Header, Input, Keying, Mode, PROTOCOL, Pass,
    Selection,
};

use super::changed::{self, failure, setup_error};
use super::msw_vcs::{JobScope, checked_base};
use super::plan_args::{self, Spec};
use super::project_setup::{
    self, LoadError, checkout_repository, checkout_view, document_path, load_blocking, source_paths,
};
use crate::exec::git::{Checkout, GitError, GitStore};

pub(super) mod checkout;
mod probe;

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-select --worktree DIR --base COMMIT [--head COMMIT] [--tree COMMIT] [--all] [--checkout DIR] [--cache DIR] [--no-cache]";

/// The switch that selects every gate.
const ALL: &str = "--all";
/// The switch that bypasses the gate result cache.
const NO_CACHE: &str = "--no-cache";
/// The switches, which take no value.
const SWITCHES: [&str; 2] = [ALL, NO_CACHE];

/// The flags with values.
const SPEC: Spec = Spec {
    required: &["--base"],
    optional: &["--head", "--tree", "--checkout", "--cache"],
    usage: USAGE,
    issue: false,
};

/// Runs the tool on `argv`, the arguments after `tool gate-select` exactly as given, in the
/// job's worktree `worktree`, writing the document to `stdout` or the one error line to `stderr`.
/// Failures to write either are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match decide(argv, worktree) {
        Ok(text) => {
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "gate-select: {unusable}");
            Err(unusable)
        }
    }
}

/// `argv` without the [`SWITCHES`], and which of them were given, in [`SWITCHES`]' order. A
/// switch is taken only where a flag stands, so a flag's value is never taken for one; giving one
/// twice is refused, with `usage` after the reason.
pub(super) fn switch(
    argv: &[OsString],
    usage: &str,
) -> Result<(Vec<OsString>, [bool; 2]), Unusable> {
    let mut rest = Vec::with_capacity(argv.len());
    let mut given = [false; 2];
    let mut i = 0;
    while i < argv.len() {
        if let Some(index) = SWITCHES.iter().position(|switch| argv[i] == *switch) {
            if given[index] {
                let name = SWITCHES[index];
                return Err(Unusable::new(format!("{name} given twice; {usage}")));
            }
            given[index] = true;
            i += 1;
        } else {
            rest.extend(argv[i..].iter().take(2).cloned());
            i += 2;
        }
    }
    Ok((rest, given))
}

/// The document's JSON and a newline, or why there is none.
fn decide(argv: &[OsString], cwd: &Path) -> Result<String, Unusable> {
    let (argv, [all, no_cache]) = switch(argv, USAGE)?;
    let args = plan_args::parse(&argv, &SPEC)?;
    let mode = if all { Mode::All } else { Mode::Diff };
    let cache_dir: Option<PathBuf> = match (args.get("--cache"), no_cache) {
        (Some(_), true) => {
            return Err(Unusable::new(format!(
                "--cache and {NO_CACHE} exclude each other; {USAGE}"
            )));
        }
        (None, _) => None,
        (Some(dir), false) => Some(cwd.join(dir)),
    };

    let repo = open(cwd)?;
    let store = &repo.store;
    let base = checked_base(store, args.required("--base"))
        .map_err(|setup| setup_error(&setup, "--base"))?;
    let head = match args.get("--head") {
        None | Some("HEAD") => repo
            .head
            .clone()
            .ok_or_else(|| Unusable::new("--head is not a commit"))?,
        Some(head) => checked_base(store, head).map_err(|setup| setup_error(&setup, "--head"))?,
    };
    let tree = match args.get("--tree") {
        None => head.clone(),
        Some(tree) => checked_base(store, tree).map_err(|setup| setup_error(&setup, "--tree"))?,
    };
    let scope = JobScope::new(store, base, head).map_err(|setup| setup_error(&setup, ""))?;
    let (config, sources, declarations, paths) = read_inputs(store, &scope, &tree)?;

    let checkout = args
        .get("--checkout")
        .map(|dir| checkout::check(Path::new(dir), &scope.merge_base))
        .transpose()?;
    let graph = match &checkout {
        Some(dir) if gate_select::needs_graph(&declarations, mode) => Some(Graph::from_metadata(
            &checkout::metadata(dir, " in --checkout")?,
        )?),
        _ => None,
    };
    let cache = match &cache_dir {
        None if no_cache => Err("--no-cache"),
        None => Err("no --cache given"),
        Some(_) if all => Err("full run requested"),
        Some(dir) => Ok(dir.as_path()),
    };
    let (selection, cache) = Sources {
        repo: &repo,
        head: &scope.head,
        config: &config,
        sources: &sources,
        declarations: &declarations,
        graph: graph.as_ref(),
        paths: &paths,
        mode,
        cwd,
    }
    .select(cache)?;
    let document = Document {
        gates: selection.gates,
        selection: Header {
            protocol: PROTOCOL,
            base: scope.base.0,
            merge_base: scope.merge_base.0,
            head: scope.head.0,
            tree: tree.0,
            mode,
            changed: paths.len() as u64,
            cache,
        },
    };
    let mut text = serde_json::to_string(&document)
        .map_err(|_| Unusable::new("cannot serialise the selection"))?;
    text.push('\n');
    Ok(text)
}

/// What [`local`] selected: the selection, the head it was made at, and the `cache` value the
/// gates.json `selection` block would carry, `used` or `off: <reason>`.
pub(super) struct Local {
    /// The selection.
    pub selection: Selection,
    /// The head it was made at, `HEAD` when it was made.
    pub head: RevId,
    /// `used`, or `off: ` and why the cache was not used.
    pub cache: String,
}

/// The selection for the change from `base`, a full commit id, to `HEAD` in the worktree of
/// `cwd`, in diff mode: the config read at `HEAD`, the declarations at the merge base, and, when
/// they need it, the member graph `cargo metadata` gives at the top of the worktree, as it stands.
/// With `cache`, the gate result cache directory, the passes recorded there are looked up and
/// marked as `tool gate-select --worktree DIR --cache` does; without it, nothing is. This is
/// [`super::run_gates`]' local selection.
pub(super) fn local(cwd: &Path, base: &str, cache: Option<&Path>) -> Result<Local, Unusable> {
    let repo = open(cwd)?;
    let store = &repo.store;
    let base = checked_base(store, base).map_err(|setup| setup_error(&setup, "the base"))?;
    let head = repo
        .head
        .clone()
        .ok_or_else(|| Unusable::new("HEAD is not a commit"))?;
    let scope =
        JobScope::new(store, base, head.clone()).map_err(|setup| setup_error(&setup, ""))?;
    let (config, sources, declarations, paths) = read_inputs(store, &scope, &head)?;
    let graph = if gate_select::needs_graph(&declarations, Mode::Diff) {
        Some(Graph::from_metadata(&checkout::metadata(
            &repo.top,
            " at the head",
        )?)?)
    } else {
        None
    };
    let (selection, cache) = Sources {
        repo: &repo,
        head: &head,
        config: &config,
        sources: &sources,
        declarations: &declarations,
        graph: graph.as_ref(),
        paths: &paths,
        mode: Mode::Diff,
        cwd,
    }
    .select(cache.ok_or("no --cache given"))?;
    Ok(Local {
        selection,
        head,
        cache,
    })
}

/// What a selection is made from: the repository, the head, the config at the tree and the
/// paths of its source documents, the merge base's declarations and member graph, the changed
/// paths and the mode, with `cwd` the directory the toolchain probes run in.
struct Sources<'a> {
    repo: &'a Checkout,
    head: &'a RevId,
    config: &'a RepoConfig,
    sources: &'a [String],
    declarations: &'a Declarations,
    graph: Option<&'a Graph>,
    paths: &'a [String],
    mode: Mode,
    cwd: &'a Path,
}

impl Sources<'_> {
    /// The selection and the `selection` block's `cache`. `cache` is the gate result cache
    /// directory, or why it is off; with a directory, the first of the module's run-wide
    /// conditions that holds turns it off too, and otherwise every key is looked up there and the
    /// units a recorded pass covers are marked.
    fn select(&self, cache: Result<&Path, &str>) -> Result<(Selection, String), Unusable> {
        let gates = Gates::new(self.config, self.sources);
        let base = Base {
            declarations: self.declarations,
            graph: self.graph,
        };
        let off = |reason: &str| -> Result<_, Unusable> {
            Ok((
                gate_select::select_from(gates, base, self.paths, self.mode)?,
                format!("off: {reason}"),
            ))
        };
        let dir = match cache {
            Err(reason) => return off(reason),
            Ok(dir) => dir,
        };
        if !checkout::is_clean(&self.repo.top)? {
            return off("the working tree is not clean");
        }
        if self.repo.head.as_ref() != Some(self.head) {
            return off("HEAD is not the head");
        }
        let entries = self
            .repo
            .store
            .list_tree(self.head)
            .map_err(|error| failure(&error))?;
        let Some(inputs) = inputs(entries) else {
            return off("a path at the head is not UTF-8");
        };
        let toolchain = probe::run_all(&self.declarations.toolchain, self.cwd);
        let keying = Keying {
            inputs: &inputs,
            object_format: self.repo.store.object_format(),
            toolchain: &toolchain,
            tree_crate_inputs: self.config.crate_inputs(),
            tree_toolchain: self.config.toolchain(),
        };
        let mut selection = gate_select::select_keyed(gates, base, self.paths, self.mode, &keying)?;
        let passes: BTreeMap<String, Pass> = selection
            .gates
            .iter()
            .flat_map(|gate| &gate.units)
            .filter_map(|unit| unit.key.as_ref())
            .filter_map(|key| Some((key.clone(), crate::gate_cache::lookup(dir, key)?)))
            .collect();
        gate_select::mark(&mut selection, gates, &passes);
        Ok((selection, "used".to_owned()))
    }
}

/// The checkout of the worktree `cwd` is in.
fn open(cwd: &Path) -> Result<Checkout, Unusable> {
    match GitStore::open_checkout(cwd) {
        Ok(checkout) => Ok(checkout),
        Err(GitError::NotInRepository(_)) => Err(Unusable::new("not in a repository")),
        Err(error) => Err(failure(&error)),
    }
}

/// The config at `tree` and the paths of its source documents, the declarations at the merge
/// base of `scope`, and the paths its change touches, with the project record read at the merge
/// base ([`record_at`]).
fn read_inputs(
    store: &GitStore,
    scope: &JobScope,
    tree: &RevId,
) -> Result<(RepoConfig, Vec<String>, Declarations, Vec<String>), Unusable> {
    let record = record_at(store, &scope.merge_base)?;
    let (config, sources) = view_at(store, &record, tree, "the tree")?;
    let declarations = declarations_at(store, &record, &scope.merge_base)?;
    let paths = changed::paths(store, scope)?;
    Ok((config, sources, declarations, paths))
}

/// The project record of the setup file at `merge_base`, read from the git store, never from the
/// work tree. The merge base is the newest commit of the change's history that the base's
/// history holds too, so a change to the setup file never decides how the change is read.
pub(super) fn record_at(store: &GitStore, merge_base: &RevId) -> Result<ProjectRecord, Unusable> {
    let at = "the merge base";
    project_setup::record_at(store, merge_base, at).map_err(|error| Unusable::new(error.at(at)))
}

/// The checkout repository's config at `commit` and the distinct paths of its source documents,
/// in order, for `record`; a project config that does not load is worded with `at`, such as
/// `the tree`, as [`unloadable`] words it.
pub(super) fn view_at(
    store: &GitStore,
    record: &ProjectRecord,
    commit: &RevId,
    at: &str,
) -> Result<(RepoConfig, Vec<String>), Unusable> {
    let config =
        load_blocking(store, record, commit).map_err(|error| unloadable(at, record, error))?;
    let repository = checkout_repository(record).map_err(Unusable::new)?;
    let view = checkout_view(&config, repository).map_err(Unusable::new)?;
    Ok((view.config().clone(), source_paths(view.sources())))
}

/// The declarations of the checkout repository's config at `merge_base`, for `record`: none
/// when a document the load needs is missing there, and otherwise as [`view_at`] reads them,
/// worded at `the merge base`.
fn declarations_at(
    store: &GitStore,
    record: &ProjectRecord,
    merge_base: &RevId,
) -> Result<Declarations, Unusable> {
    match load_blocking(store, record, merge_base) {
        Err(LoadError::Config(ProjectConfigError::Missing { .. })) => Ok(Declarations::default()),
        Err(error) => Err(unloadable("the merge base", record, error)),
        Ok(config) => {
            let repository = checkout_repository(record).map_err(Unusable::new)?;
            let view = checkout_view(&config, repository).map_err(Unusable::new)?;
            Ok(Declarations::from(view.config()))
        }
    }
}

/// Our loader's message for a document that is not UTF-8 text.
const NOT_UTF8_TEXT: &str = "is not UTF-8 text";

/// The project config of `record` that does not load at `at`, such as `the tree`, as the tools
/// word it after `config: `: a document our loader finds not UTF-8 is `<path> at <at> is not
/// UTF-8`, any other YAML failure `<path> at <at> is not valid YAML`, by its class alone, with
/// `<path>` the document's [`document_path`]; any other refusal is `the project config at <at>
/// does not load: ` and the loader's message. A setup failure keeps its own message.
pub(super) fn unloadable(at: &str, record: &ProjectRecord, error: LoadError) -> Unusable {
    Unusable::new(match error {
        LoadError::Setup(message) => message,
        LoadError::Config(ProjectConfigError::Document {
            document,
            error: error @ ConfigError::Yaml { .. },
        }) => {
            let path = document_path(record, &document);
            if error.message() == NOT_UTF8_TEXT {
                format!("config: {path} at {at} is not UTF-8")
            } else {
                format!("config: {path} at {at} is not valid YAML")
            }
        }
        LoadError::Config(error) => {
            format!("config: the project config at {at} does not load: {error}")
        }
    })
}

/// The head's tree `entries` as key inputs, or `None` when a path is not UTF-8.
fn inputs(entries: Vec<TreeEntry>) -> Option<Vec<Input>> {
    entries
        .into_iter()
        .map(|entry| {
            Some(Input {
                path: String::from_utf8(entry.path.0).ok()?,
                mode: entry.mode,
                blob: entry.blob.0,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use mintswarm_config::{CONFIG_FILE, DEFINITIONS_DIR, load_project_setup};

    use super::super::project_setup::{WorkingTreeReader, load_blocking_with};
    use super::*;

    #[test]
    fn the_loader_words_a_non_utf8_document_as_not_utf8_text() {
        let config = format!("{DEFINITIONS_DIR}/{CONFIG_FILE}");
        let top = tempfile::tempdir().expect("a temporary directory");
        std::fs::create_dir(top.path().join(DEFINITIONS_DIR)).expect("the location directory");
        std::fs::write(top.path().join(&config), b"\xff\n").expect("a config");
        let record = load_project_setup(&format!(
            "project: widgets\n\
             repositories:\n\
             \x20 - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: main }}\n\
             trackers:\n  - {{ tracker_key: acme--widgets, repo: acme/widgets }}\n\
             locations:\n\
             \x20 definitions: {{ repo: acme/widgets, ref: main, path: {DEFINITIONS_DIR} }}\n\
             \x20 settings: {{ repo: acme/widgets, ref: main, path: {DEFINITIONS_DIR} }}\n\
             memories:\n\
             \x20 {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}\n\
             decision_tracker: acme--widgets\n",
        ))
        .expect("the setup file loads")
        .into_record()
        .expect("the setup file is a record");
        let repository = project_setup::checkout_repository(&record).expect("in tree");
        let reader = WorkingTreeReader::new(top.path(), repository, DEFINITIONS_DIR);
        let error = load_blocking_with(&reader, &record, &RevId("0".repeat(40)))
            .expect_err("a config that is not UTF-8 does not load");
        match &error {
            LoadError::Config(ProjectConfigError::Document {
                error: error @ ConfigError::Yaml { .. },
                ..
            }) => assert_eq!(error.message(), NOT_UTF8_TEXT),
            other => panic!("a YAML document error, not {other:?}"),
        }
        assert_eq!(
            unloadable("the working tree", &record, error).message(),
            format!("config: {config} at the working tree is not UTF-8")
        );
    }

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn all_is_taken_at_flag_positions_only() {
        assert_eq!(
            switch(&os(&["--all", "--base", "b"]), USAGE).expect("arguments"),
            (os(&["--base", "b"]), [true, false])
        );
        assert_eq!(
            switch(&os(&["--base", "b", "--all"]), USAGE).expect("arguments"),
            (os(&["--base", "b"]), [true, false])
        );
        assert_eq!(
            switch(&os(&["--head", "--all"]), USAGE).expect("arguments"),
            (os(&["--head", "--all"]), [false, false])
        );
        assert!(switch(&os(&["--all", "--all"]), USAGE).is_err());
    }

    #[test]
    fn no_cache_is_a_switch_like_all() {
        assert_eq!(
            switch(&os(&["--no-cache", "--base", "b", "--all"]), USAGE).expect("arguments"),
            (os(&["--base", "b"]), [true, true])
        );
        assert_eq!(
            switch(&os(&["--cache", "--no-cache", "--base", "b"]), USAGE).expect("arguments"),
            (
                os(&["--cache", "--no-cache", "--base", "b"]),
                [false, false]
            )
        );
        assert!(switch(&os(&["--no-cache", "--base", "b", "--no-cache"]), USAGE).is_err());
    }
}
