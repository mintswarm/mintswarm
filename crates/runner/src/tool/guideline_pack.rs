//! `mintswarm-runner tool guideline-pack --worktree DIR check [--root DIR] [--base REF]` and
//! `mintswarm-runner tool guideline-pack --worktree DIR render PACK [--root DIR] [name=value ...]`,
//! the port of `packs/pack.py`: it checks the guideline packs against `defaults/packs/README.md`,
//! and renders one, over [`mintswarm_rules::guideline_pack`], whose doc lists the rules.
//!
//! Inputs:
//!
//! - DIR, the pack root, default `defaults/packs` relative to the job's worktree, which must
//!   be a directory. Its entries are seen by walking the filesystem with `symlink_metadata`, so
//!   untracked files count; a symlink is never followed, and only a symlink in the root itself is
//!   resolved, to tell whether it points at a directory.
//! - REF, given to `check`, enables the version rule: the root must be inside a git work tree,
//!   REF must name a commit, and REF and `HEAD` must have exactly one merge base. [`git`] reads
//!   which packs changed since it and their `pack.yaml` there.
//! - `render`: PACK, the id of one pack under DIR, then `name=value` arguments, each name once.
//!
//! The arguments are read as `pack.py` reads them: `--root` and `--base` take the next argument
//! as their value, which must not be empty or start with `-`, and each is given at most once;
//! `render` takes PACK first, before any `name=value`, and `--root` anywhere.
//!
//! Output: `check` prints one `<pack id>: <rule>: <detail>` line per violation and then its
//! `check:` lines on stdout, exiting 0 or 1. `render` prints the JSON object on stdout only when
//! the pack renders, exiting 0; its violations go to stderr, exiting 1. Unusable input (an unknown
//! or repeated argument, an option without a value, an argument that is not UTF-8, a missing root,
//! a root outside a git work tree with `--base`, an unresolvable REF, not exactly one merge base,
//! a git failure, a merge-base `pack.yaml` whose version cannot be read, an unknown PACK, an
//! argument without `=`, a repeated or undeclared name or an ill-typed value) is one
//! `guideline-pack: <reason>` line on stderr and exit 2. It runs no process but git, and git only
//! for `--base`.

pub mod git;
#[cfg(test)]
mod live;

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;

use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::guideline_pack::{self, EntryKind, Rendered, Tree};
use mintswarm_rules::py::repr_str;

/// The pack root when `--root` is not given, relative to the job's worktree.
pub const DEFAULT_ROOT: &str = "defaults/packs";

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool guideline-pack --worktree DIR check [--root DIR] [--base REF] | mintswarm-runner tool guideline-pack --worktree DIR render PACK [--root DIR] [name=value ...]";

/// Runs the tool on `argv`, the arguments after `tool guideline-pack` exactly as given, in the
/// job's worktree `worktree`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let outcome = command(argv, worktree).map(|output| {
        for line in &output.stdout {
            let _ = writeln!(stdout, "{line}");
        }
        for line in &output.stderr {
            let _ = writeln!(stderr, "{line}");
        }
        output.verdict
    });
    let _ = stdout.flush();
    if let Err(unusable) = &outcome {
        let _ = writeln!(stderr, "guideline-pack: {unusable}");
    }
    outcome
}

/// What a usable run prints and its verdict.
struct Output {
    stdout: Vec<String>,
    stderr: Vec<String>,
    verdict: Verdict,
}

fn command(argv: &[OsString], cwd: &Path) -> Result<Output, Unusable> {
    let argv: Vec<String> = argv
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or_else(|| Unusable::new(format!("arguments must be UTF-8; {USAGE}")))?;
    match argv.split_first() {
        Some((first, rest)) if first == "check" => check(rest, cwd),
        Some((first, rest)) if first == "render" => render(rest, cwd),
        _ => Err(Unusable::new(USAGE)),
    }
}

/// The options given, each with its value.
#[derive(Default)]
struct Options {
    root: Option<String>,
    base: Option<String>,
}

/// Reads the option at `argv[i]` and its value into `options`; the index after them.
fn option_value(argv: &[String], i: usize, options: &mut Options) -> Result<usize, Unusable> {
    let name = argv[i].as_str();
    let slot = match name {
        "--root" => &mut options.root,
        _ => &mut options.base,
    };
    if slot.is_some() {
        return Err(Unusable::new(format!("{name} given twice; {USAGE}")));
    }
    match argv.get(i + 1) {
        Some(value) if !value.is_empty() && !value.starts_with('-') => {
            *slot = Some(value.clone());
            Ok(i + 2)
        }
        _ => Err(Unusable::new(format!("{name} needs a value; {USAGE}"))),
    }
}

/// The pack root, which must be a directory, and how it is shown.
fn pack_root(options: &Options, cwd: &Path) -> Result<(std::path::PathBuf, String), Unusable> {
    let shown = options.root.as_deref().unwrap_or(DEFAULT_ROOT).to_owned();
    let root = cwd.join(&shown);
    if !root.is_dir() {
        return Err(Unusable::new(format!(
            "the pack root {} is not a directory",
            repr_str(&shown)
        )));
    }
    Ok((root, shown))
}

fn check(argv: &[String], cwd: &Path) -> Result<Output, Unusable> {
    let mut options = Options::default();
    let mut i = 0;
    while i < argv.len() {
        if argv[i] != "--root" && argv[i] != "--base" {
            return Err(Unusable::new(format!(
                "unknown argument {}; {USAGE}",
                repr_str(&argv[i])
            )));
        }
        i = option_value(argv, i, &mut options)?;
    }
    let (root, shown) = pack_root(&options, cwd)?;
    let base = match &options.base {
        Some(reference) => Some(git::Base::open(&root, &shown, reference)?),
        None => None,
    };
    let tree = walk(&root)?;
    let histories = match &base {
        Some(base) => Some(base.histories(&tree.pack_ids())?),
        None => None,
    };
    let report = guideline_pack::check(&tree, histories.as_ref())?;
    Ok(Output {
        stdout: report.lines(),
        stderr: Vec::new(),
        verdict: report.verdict(),
    })
}

fn render(argv: &[String], cwd: &Path) -> Result<Output, Unusable> {
    let mut options = Options::default();
    let mut pack_id: Option<String> = None;
    let mut given: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        if arg == "--root" {
            i = option_value(argv, i, &mut options)?;
            continue;
        }
        if pack_id.is_none() {
            if arg.starts_with('-') || arg.contains('=') {
                return Err(Unusable::new(format!(
                    "render needs a PACK first, not {}; {USAGE}",
                    repr_str(arg)
                )));
            }
            pack_id = Some(arg.clone());
        } else if let Some((name, value)) = arg.split_once('=') {
            if given.iter().any(|(seen, _)| seen == name) {
                return Err(Unusable::new(format!("{name} given twice")));
            }
            given.push((name.to_owned(), value.to_owned()));
        } else {
            return Err(Unusable::new(format!(
                "{} is not name=value",
                repr_str(arg)
            )));
        }
        i += 1;
    }
    let pack_id = pack_id.ok_or_else(|| Unusable::new(format!("render needs a PACK; {USAGE}")))?;
    let (root, shown) = pack_root(&options, cwd)?;
    let tree = walk(&root)?;
    if !tree.is_pack(&pack_id) {
        return Err(Unusable::new(format!(
            "no pack {} under {shown}",
            repr_str(&pack_id)
        )));
    }
    Ok(match guideline_pack::render(&tree, &pack_id, &given)? {
        Rendered::Json(text) => Output {
            stdout: vec![text],
            stderr: Vec::new(),
            verdict: Verdict::Clean,
        },
        Rendered::Violations(found) => Output {
            stdout: Vec::new(),
            stderr: found.iter().map(ToString::to_string).collect(),
            verdict: Verdict::Hit,
        },
    })
}

/// The pack root's entries, by an lstat walk: each pack directory's whole content, and the
/// root's other entries without their bytes, which no rule reads.
pub fn walk(root: &Path) -> Result<Tree, Unusable> {
    let mut tree = Tree::new();
    for (name, path) in read_dir(root)? {
        let meta = lstat(&path)?;
        let kind = if meta.file_type().is_symlink() {
            EntryKind::Symlink {
                to_dir: fs::metadata(&path).is_ok_and(|meta| meta.is_dir()),
            }
        } else if meta.is_dir() {
            walk_dir(&path, &name, &mut tree)?;
            EntryKind::Dir
        } else if meta.is_file() {
            EntryKind::File(Vec::new())
        } else {
            EntryKind::Other
        };
        tree.insert(name, kind);
    }
    Ok(tree)
}

/// Adds every entry under the directory `dir`, `rel` in the tree, with the bytes of its files.
fn walk_dir(dir: &Path, rel: &str, tree: &mut Tree) -> Result<(), Unusable> {
    for (name, path) in read_dir(dir)? {
        let sub = format!("{rel}/{name}");
        let meta = lstat(&path)?;
        let kind = if meta.file_type().is_symlink() {
            EntryKind::Symlink {
                to_dir: fs::metadata(&path).is_ok_and(|meta| meta.is_dir()),
            }
        } else if meta.is_dir() {
            walk_dir(&path, &sub, tree)?;
            EntryKind::Dir
        } else if meta.is_file() {
            let bytes = fs::read(&path).map_err(|error| cannot_read(&path, &error))?;
            EntryKind::File(bytes)
        } else {
            EntryKind::Other
        };
        tree.insert(sub, kind);
    }
    Ok(())
}

fn cannot_read(path: &Path, error: &std::io::Error) -> Unusable {
    Unusable::new(format!("cannot read {}: {error}", path.display()))
}

fn lstat(path: &Path) -> Result<fs::Metadata, Unusable> {
    fs::symlink_metadata(path).map_err(|error| cannot_read(path, &error))
}

/// The names in `dir` with their paths; a name that is not UTF-8 is taken lossily.
fn read_dir(dir: &Path) -> Result<Vec<(String, std::path::PathBuf)>, Unusable> {
    let entries = fs::read_dir(dir).map_err(|error| cannot_read(dir, &error))?;
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| cannot_read(dir, &error))?;
        out.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
    }
    Ok(out)
}
