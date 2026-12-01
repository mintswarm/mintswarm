//! `mintswarm-runner tool check otlp-boundary --manifests PATH… --sources PATH… [--except PATH…]`:
//! checks that no manifest adds an OTLP crate and that no source outside the exceptions names
//! the generated OTLP types. It reads only the paths it is given and holds no project's own
//! values: the gate names the manifests, the sources and the exceptions.
//!
//! A file names OTLP when it holds the word `opentelemetry` bounded by characters other than
//! ASCII letters, digits and `_`, and not followed by `.io`: a schema URL and an identifier that
//! merely contains the word pass.
//!
//! # Arguments
//!
//! Each flag may repeat; `--manifests` and `--sources` need at least one value.
//!
//! - `--manifests PATH`: a file is itself; a directory gives its own `Cargo.toml` and the
//!   `Cargo.toml` of each immediate subdirectory that has one. `--except` does not apply.
//! - `--sources PATH`: every `.rs` file and every file named `Cargo.toml` under it, recursively,
//!   without following symlinked directories.
//! - `--except PATH`: a source that equals or lies under it is not checked. Paths are compared
//!   component by component after both are joined to the working directory, so an exception
//!   `a/b` does not cover `a/bc`.
//!
//! A `--manifests` or `--sources` path that does not exist reads as empty.
//!
//! # Output
//!
//! The output is stable; gates and tests diff it. On stdout come the findings, one line each:
//! first `manifest: <path>` for each manifest that names OTLP, then `source: <path>` for each
//! source that does, each block sorted. `<path>` is the argument as given joined with the path
//! below it, using `/`. A file in both sets is reported once in each block.
//!
//! It exits 1 with any finding and 0 with none. A missing or unknown argument, a missing value,
//! or a file or directory it cannot read, is one `check otlp-boundary: ` line on stderr, exit 2
//! and nothing on stdout.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::{path_flags, read};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool check otlp-boundary --manifests PATH... --sources PATH... [--except PATH...]";

/// The word that names OTLP.
const WORD: &[u8] = b"opentelemetry";

/// The suffix after which [`WORD`] is a web address, not a name.
const WEB: &[u8] = b".io";

/// Cargo's manifest file name.
const MANIFEST: &str = "Cargo.toml";

/// The extension of a Rust source.
const SOURCE_EXTENSION: &str = "rs";

/// A file to check: the path it is reported as, and where it is read from.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Found {
    shown: String,
    path: PathBuf,
}

/// Runs the check on `argv`, the arguments after `tool check otlp-boundary` exactly as given, in
/// the working directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match check(argv, cwd) {
        Ok(findings) => {
            for line in &findings {
                let _ = writeln!(stdout, "{line}");
            }
            let _ = stdout.flush();
            Ok(if findings.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            })
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "check otlp-boundary: {unusable}");
            Err(unusable)
        }
    }
}

fn check(argv: &[OsString], cwd: &Path) -> Result<Vec<String>, Unusable> {
    let flags = path_flags(argv, &["--manifests", "--sources"], &["--except"], USAGE)?;
    let [manifest_args, source_args, except_args] = <[Vec<PathBuf>; 3]>::try_from(flags)
        .map_err(|_| Unusable::new(format!("unexpected arguments; {USAGE}")))?;
    let excepted: Vec<PathBuf> = except_args.iter().map(|path| cwd.join(path)).collect();

    let mut manifests = BTreeSet::new();
    for given in &manifest_args {
        collect_manifests(given, cwd, &mut manifests)?;
    }
    let mut sources = BTreeSet::new();
    for given in &source_args {
        let path = cwd.join(given);
        collect_sources(&shown(given), &path, &excepted, &mut sources)?;
    }

    let mut findings = Vec::new();
    for (condition, set) in [("manifest", &manifests), ("source", &sources)] {
        let mut hits = BTreeSet::new();
        for found in set {
            if names_otlp(&read(&found.path)?) {
                hits.insert(&found.shown);
            }
        }
        findings.extend(
            hits.into_iter()
                .map(|shown| format!("{condition}: {shown}")),
        );
    }
    Ok(findings)
}

/// The manifests the `--manifests` argument `given` stands for, added to `out`.
fn collect_manifests(given: &Path, cwd: &Path, out: &mut BTreeSet<Found>) -> Result<(), Unusable> {
    let path = cwd.join(given);
    let shown = shown(given);
    let Some(metadata) = stat(&path, Follow::Yes)? else {
        return Ok(());
    };
    if !metadata.is_dir() {
        out.insert(Found { shown, path });
        return Ok(());
    }
    let own = path.join(MANIFEST);
    if is_file(&own)? {
        out.insert(Found {
            shown: below(&shown, MANIFEST),
            path: own,
        });
    }
    for (name, entry) in entries(&path)? {
        let manifest = entry.join(MANIFEST);
        let is_dir = stat(&entry, Follow::Yes)?.is_some_and(|found| found.is_dir());
        if is_dir && is_file(&manifest)? {
            out.insert(Found {
                shown: below(&below(&shown, &name), MANIFEST),
                path: manifest,
            });
        }
    }
    Ok(())
}

/// The sources at or under `path`, shown as `shown`, that no path of `excepted` covers, added
/// to `out`.
fn collect_sources(
    shown: &str,
    path: &Path,
    excepted: &[PathBuf],
    out: &mut BTreeSet<Found>,
) -> Result<(), Unusable> {
    if excepted.iter().any(|except| path.starts_with(except)) {
        return Ok(());
    }
    let Some(metadata) = stat(path, Follow::No)? else {
        return Ok(());
    };
    if metadata.is_dir() {
        for (name, entry) in entries(path)? {
            collect_sources(&below(shown, &name), &entry, excepted, out)?;
        }
    } else if is_source(path) && is_file(path)? {
        out.insert(Found {
            shown: shown.to_owned(),
            path: path.to_owned(),
        });
    }
    Ok(())
}

/// Whether [`stat`] follows a symlink to what it points at.
#[derive(Clone, Copy)]
enum Follow {
    Yes,
    No,
}

/// The metadata of `path`, of the symlink itself unless `follow` says otherwise: none when the
/// path does not exist, and any other failure as why it cannot be read.
fn stat(path: &Path, follow: Follow) -> Result<Option<fs::Metadata>, Unusable> {
    let read = match follow {
        Follow::Yes => fs::metadata(path),
        Follow::No => fs::symlink_metadata(path),
    };
    match read {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Unusable::new(format!(
            "cannot read {}: {error}",
            path.display()
        ))),
    }
}

/// Whether `path`, following symlinks, is a file; a path that does not exist is not.
fn is_file(path: &Path) -> Result<bool, Unusable> {
    Ok(stat(path, Follow::Yes)?.is_some_and(|found| found.is_file()))
}

/// Whether the file at `path` is a source by its name.
fn is_source(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == MANIFEST)
        || path
            .extension()
            .is_some_and(|extension| extension == SOURCE_EXTENSION)
}

/// The entries of the directory `dir`, each as its name and its path, sorted by name.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, Unusable> {
    let unreadable =
        |error: std::io::Error| Unusable::new(format!("cannot read {}: {error}", dir.display()));
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        entries.push((
            entry.file_name().to_string_lossy().into_owned(),
            entry.path(),
        ));
    }
    entries.sort();
    Ok(entries)
}

/// The argument `given` as it is shown, with `/` between its components.
fn shown(given: &Path) -> String {
    let text = given.to_string_lossy();
    let trimmed = text.trim_end_matches(std::path::MAIN_SEPARATOR);
    let trimmed = if trimmed.is_empty() { &text } else { trimmed };
    trimmed.replace(std::path::MAIN_SEPARATOR, "/")
}

/// `name` below the shown path `parent`.
fn below(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// Whether `bytes` hold [`WORD`] bounded by characters other than ASCII letters, digits and `_`,
/// and not followed by [`WEB`].
fn names_otlp(bytes: &[u8]) -> bool {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    (0..bytes.len().saturating_sub(WORD.len() - 1)).any(|at| {
        let end = at + WORD.len();
        bytes[at..end] == *WORD
            && (at == 0 || !is_word(bytes[at - 1]))
            && bytes.get(end).is_none_or(|b| !is_word(*b))
            && !bytes[end..].starts_with(WEB)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_word_rule_names_the_bounded_word_only() {
        assert!(names_otlp(b"use mintswarm_proto::{opentelemetry as o};"));
        assert!(names_otlp(b"opentelemetry-proto = \"0.33\""));
        assert!(names_otlp(b"package = \"opentelemetry\""));
        assert!(names_otlp(b"opentelemetry"));
        assert!(!names_otlp(b"https://opentelemetry.io/schemas/1.40.0"));
        assert!(!names_otlp(b"my_opentelemetry_thing"));
        assert!(!names_otlp(b"OTLP"));
        assert!(!names_otlp(b"opentelemetr"));
        assert!(!names_otlp(b""));
    }

    /// Runs the check in `cwd` with `args`, the arguments after its name, and gives its outcome
    /// and stdout.
    fn run_in(cwd: &Path, args: &[&str]) -> (Outcome, String) {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let outcome = run(&argv, cwd, &mut stdout, &mut stderr);
        (outcome, String::from_utf8(stdout).expect("stdout is UTF-8"))
    }

    #[cfg(unix)]
    #[test]
    fn an_entry_it_cannot_read_is_unusable() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let sealed = dir.path().join("sealed");
        fs::create_dir_all(sealed.join("inner")).expect("the tree is written");
        fs::write(sealed.join(MANIFEST), "").expect("the tree is written");
        fs::write(sealed.join("lib.rs"), "").expect("the tree is written");
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o600))
            .expect("the permissions are set");
        // Listable but not enterable: its entries can be named but not read, unless the test
        // runs with the rights to read them anyway.
        let blocked = fs::symlink_metadata(sealed.join(MANIFEST)).is_err();
        let cases = [
            ["--manifests", "sealed", "--sources", "absent"],
            ["--manifests", "absent", "--sources", "sealed"],
        ];
        let outcomes: Vec<(Outcome, String)> =
            cases.iter().map(|args| run_in(dir.path(), args)).collect();
        fs::set_permissions(&sealed, fs::Permissions::from_mode(0o755))
            .expect("the permissions are restored");
        if !blocked {
            return;
        }
        for (args, (outcome, out)) in cases.iter().zip(outcomes) {
            assert!(outcome.is_err(), "{args:?}");
            assert_eq!(out, "", "{args:?}");
        }
    }

    #[test]
    fn a_path_that_does_not_exist_reads_as_empty() {
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let (outcome, out) = run_in(
            dir.path(),
            &["--manifests", "absent", "--sources", "absent"],
        );
        assert!(matches!(outcome, Ok(Verdict::Clean)));
        assert_eq!(out, "");
    }

    #[test]
    fn shown_paths_use_slashes_without_a_trailing_one() {
        assert_eq!(shown(Path::new("a/")), "a");
        assert_eq!(below(&shown(Path::new("a")), "b.rs"), "a/b.rs");
        assert_eq!(below("/", "b.rs"), "/b.rs");
    }
}
