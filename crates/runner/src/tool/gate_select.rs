//! `mintswarm-runner tool gate-select`: the gates [`mintswarm_rules::gate_select`] selects for a
//! change, from git alone, printed as the gates.json document.
//!
//! It opens the working directory's repository as [`super::pr_labels`] does. The base is a full
//! commit id; the head is `HEAD`, the default, or a full commit id; the tree, the commit
//! `.mintswarm/config.yaml` is read at, is a full commit id and defaults to the head. Nothing
//! else, such as a branch name or a short id, is resolved, and the tree need not relate to the
//! base or the head. The changed paths are those [`super::changed`] gives, from the merge base of
//! base and head to head: both paths of a rename and every deleted path count. They are taken
//! with `--all` too, so the `selection` block always counts them.
//!
//! The gate list, the commands and `paths` come from `.mintswarm/config.yaml` at the tree; each
//! gate's `crates` and `pipeline.gates.crate_inputs` from the same file at the merge base, read
//! as no declarations when the merge base has none. `--checkout DIR` names a checkout of the
//! merge base: it must be the top of a worktree, at the merge base, with no modified tracked
//! file and no untracked file that is not ignored ([`checkout`]). When the merge base declares
//! crates in diff mode, the tool runs `cargo metadata` there for the member graph; without
//! `--checkout` it then refuses, so the crate gates fail closed.
//!
//! `--cache DIR` and `--no-cache`, which exclude each other, are accepted for protocol 2's
//! interface; until the gate result cache lands nothing is looked up, every unit has no key and
//! is not cached, and the `selection` block's `cache` is `off: <reason>`.
//!
//! On success it prints the document as JSON on stdout and exits 0; any unusable input is one
//! `gate-select: ` line on stderr, exit 2 and nothing on stdout. It makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::gate_select::{
    self, Base, CONFIG, Document, Gates, Graph, Header, Mode, PROTOCOL,
};

use super::changed::{self, failure, setup_error};
use super::msw_vcs::{JobScope, checked_base};
use super::plan_args::{self, Spec};
use crate::exec::git::{GitError, GitStore};

mod checkout;

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-select --base COMMIT [--head COMMIT] [--tree COMMIT] [--all] [--checkout DIR] [--cache DIR] [--no-cache]";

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
/// working directory `cwd`, writing the document to `stdout` or the one error line to `stderr`.
/// Failures to write either are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match decide(argv, cwd) {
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
    let cache = match (args.get("--cache"), no_cache) {
        (Some(_), true) => {
            return Err(Unusable::new(format!(
                "--cache and {NO_CACHE} exclude each other; {USAGE}"
            )));
        }
        (None, true) => "off: --no-cache",
        (None, false) => "off: no --cache given",
        (Some(_), false) => "off: no lookup in this build",
    };

    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err(Unusable::new("not in a repository")),
        Err(error) => return Err(failure(&error)),
    };
    let store = &checkout.store;
    let base = checked_base(store, args.required("--base"))
        .map_err(|setup| setup_error(&setup, "--base"))?;
    let head = match args.get("--head") {
        None | Some("HEAD") => checkout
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

    let config = store
        .read_blob(&tree, &RepoPath(CONFIG.as_bytes().to_vec()))
        .map_err(|error| failure(&error))?
        .ok_or_else(|| Unusable::new(format!("no {CONFIG} at the tree")))?;
    let config = gate_select::load(&config)?;
    let at_merge_base = store
        .read_blob(&scope.merge_base, &RepoPath(CONFIG.as_bytes().to_vec()))
        .map_err(|error| failure(&error))?;
    let declarations = gate_select::load_at_merge_base(at_merge_base.as_deref())?;
    let paths = changed::paths(store, &scope)?;

    let checkout = args
        .get("--checkout")
        .map(|dir| checkout::check(Path::new(dir), &scope.merge_base))
        .transpose()?;
    let graph = match &checkout {
        Some(dir) if gate_select::needs_graph(&declarations, mode) => {
            Some(Graph::from_metadata(&checkout::metadata(dir)?)?)
        }
        _ => None,
    };
    let selection = gate_select::select_from(
        Gates::from(&config),
        Base {
            declarations: &declarations,
            graph: graph.as_ref(),
        },
        &paths,
        mode,
    )?;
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
            cache: cache.to_owned(),
        },
    };
    let mut text = serde_json::to_string(&document)
        .map_err(|_| Unusable::new("cannot serialise the selection"))?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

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
