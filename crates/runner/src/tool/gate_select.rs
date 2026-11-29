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
//! On success it prints the document as JSON on stdout and exits 0; any unusable input is one
//! `gate-select: ` line on stderr, exit 2 and nothing on stdout. It makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_domain::vcs::{RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::gate_select::{self, CONFIG, Document, Gates, Header, Mode, PROTOCOL};

use super::changed::{self, failure, setup_error};
use super::msw_vcs::{JobScope, checked_base};
use super::plan_args::{self, Spec};
use crate::exec::git::{GitError, GitStore};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool gate-select --base COMMIT [--head COMMIT] [--tree COMMIT] [--all]";

/// The switch that selects every gate.
const ALL: &str = "--all";

/// The flags with values.
const SPEC: Spec = Spec {
    required: &["--base"],
    optional: &["--head", "--tree"],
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

/// `argv` without `--all`, and whether it was given. `--all` is taken only where a flag stands,
/// so a flag's value is never taken for it; giving it twice is refused.
fn switch(argv: &[OsString]) -> Result<(Vec<OsString>, bool), Unusable> {
    let mut rest = Vec::with_capacity(argv.len());
    let mut all = false;
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == ALL {
            if all {
                return Err(Unusable::new(format!("{ALL} given twice; {USAGE}")));
            }
            all = true;
            i += 1;
        } else {
            rest.extend(argv[i..].iter().take(2).cloned());
            i += 2;
        }
    }
    Ok((rest, all))
}

/// The document's JSON and a newline, or why there is none.
fn decide(argv: &[OsString], cwd: &Path) -> Result<String, Unusable> {
    let (argv, all) = switch(argv)?;
    let args = plan_args::parse(&argv, &SPEC)?;
    let mode = if all { Mode::All } else { Mode::Diff };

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
    let paths = changed::paths(store, &scope)?;

    let selection = gate_select::select(Gates::from(&config), &paths, mode)?;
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
            switch(&os(&["--all", "--base", "b"])).expect("arguments"),
            (os(&["--base", "b"]), true)
        );
        assert_eq!(
            switch(&os(&["--base", "b", "--all"])).expect("arguments"),
            (os(&["--base", "b"]), true)
        );
        assert_eq!(
            switch(&os(&["--head", "--all"])).expect("arguments"),
            (os(&["--head", "--all"]), false)
        );
        assert!(switch(&os(&["--all", "--all"])).is_err());
    }
}
