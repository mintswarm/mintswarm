//! `mintswarm-glossary`: the glossary checks, which need nothing of the runner.
//!
//! - `check --glossary G [--glossary G]... --root R` reads the glossary forms G, each a single
//!   file or a directory of `*.yaml` files, and reads nothing else; a form that does not exist
//!   is skipped, a form given twice (compared by its path components, `.` ignored) is a usage
//!   error, and more than one form holding files is a problem. It resolves each entry's
//!   `refs` against the directory R. It prints one problem per line on stdout and exits 0 when
//!   there are none, 1 when it finds problems, and 2 on a usage error, when no G exists or when
//!   R isn't a directory.

use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: mintswarm-glossary check --glossary G [--glossary G]... --root R";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match args.as_slice() {
        [command, rest @ ..] if command == "check" => check_args(rest),
        _ => None,
    };
    let Some((glossaries, root)) = parsed else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    check(&glossaries, root)
}

/// `check`'s flags: `--glossary` at least once and `--root` exactly once, in any order.
fn check_args(args: &[String]) -> Option<(Vec<PathBuf>, PathBuf)> {
    let mut glossaries = Vec::new();
    let mut root = None;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = PathBuf::from(args.next()?);
        match flag.as_str() {
            "--glossary" => glossaries.push(value),
            "--root" if root.is_none() => root = Some(value),
            _ => return None,
        }
    }
    if glossaries.is_empty() {
        return None;
    }
    Some((glossaries, root?))
}

/// A path's components without `.`, so that `./a/b/` and `a/b` compare equal while `..`, the
/// root and any prefix still tell paths apart.
fn components(path: &Path) -> Vec<Component<'_>> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// The first glossary form given a second time, if any.
fn repeated(glossaries: &[PathBuf]) -> Option<&PathBuf> {
    glossaries.iter().enumerate().find_map(|(index, glossary)| {
        glossaries[..index]
            .iter()
            .any(|earlier| components(earlier) == components(glossary))
            .then_some(glossary)
    })
}

fn check(glossaries: &[PathBuf], root: PathBuf) -> ExitCode {
    if let Some(glossary) = repeated(glossaries) {
        eprintln!("mintswarm-glossary: {} is given twice", glossary.display());
        return ExitCode::from(2);
    }
    if !root.is_dir() {
        eprintln!("mintswarm-glossary: {} is not a directory", root.display());
        return ExitCode::from(2);
    }
    if !glossaries.iter().any(|g| g.exists()) {
        eprintln!("mintswarm-glossary: no given glossary exists");
        return ExitCode::from(2);
    }
    let problems = mintswarm_glossary::check(glossaries, &root);
    for problem in &problems {
        println!("{problem}");
    }
    if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
