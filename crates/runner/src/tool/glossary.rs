//! `mintswarm-runner tool glossary`: the project's glossary (`mintswarm_domain::glossary`).
//!
//! - `check` reads the glossary in the working directory, which is the top of the repository:
//!   `.mintswarm/glossary.yaml`, or every `*.yaml` under `.mintswarm/glossary/`. It prints one
//!   problem per line on stdout and exits 1 when there are problems, 0 when there are none or
//!   the repository has no glossary, and 2, with one `glossary: ` line on stderr, on a usage
//!   error. A file that isn't a glossary is a problem, not a usage error, so every file's
//!   problems are reported in one run.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::{self, DIR, FILE, Glossary, Problem};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::Value;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool glossary check";

/// The glossary files of the repository at `root`, each with its path relative to the root, in
/// path order. Both a single file and a directory is a problem, as is a file that can't be read
/// or decoded; the files that do decode are returned with the problems.
pub fn load(root: &Path) -> (Vec<(String, Glossary)>, Vec<Problem>) {
    let mut paths = Vec::new();
    let mut problems = Vec::new();
    let single = root.join(FILE).is_file();
    let dir = root.join(DIR);
    if dir.is_dir() {
        let mut found: Vec<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".yaml"))
            .map(|name| format!("{DIR}/{name}"))
            .collect();
        found.sort();
        if single && !found.is_empty() {
            problems.push(Problem {
                file: FILE.to_owned(),
                term: None,
                message: format!("a glossary is one file or the files under {DIR}/, not both"),
            });
        }
        paths.extend(found);
    }
    if single {
        paths.insert(0, FILE.to_owned());
    }
    let mut files = Vec::new();
    for path in paths {
        match read(root, &path) {
            Ok(glossary) => files.push((path, glossary)),
            Err(message) => problems.push(Problem {
                file: path,
                term: None,
                message,
            }),
        }
    }
    (files, problems)
}

fn read(root: &Path, path: &str) -> Result<Glossary, String> {
    let text = std::fs::read_to_string(root.join(path)).map_err(|e| format!("cannot read: {e}"))?;
    let value = parse_yaml(&text).map_err(|e| format!("not YAML: {e}"))?;
    // serde lets a struct deserialise from a list, field by field: require the mapping.
    if !matches!(value, Value::Object(_)) {
        return Err("must be a mapping with a terms list".to_owned());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// Every problem of the glossary at `root`: the files' own, then the rules that span entries.
pub fn problems(root: &Path) -> Vec<Problem> {
    let (files, mut problems) = load(root);
    problems.extend(glossary::check(&files, |path| root.join(path).exists()));
    problems
}

/// Runs `tool glossary` with the arguments after it.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let args: Vec<&str> = argv.iter().filter_map(|a| a.to_str()).collect();
    if args.len() != argv.len() || args != ["check"] {
        let unusable = Unusable::new(USAGE.to_owned());
        let _ = writeln!(stderr, "glossary: {unusable}");
        return Err(unusable);
    }
    let found = problems(cwd);
    for problem in &found {
        let _ = writeln!(stdout, "{problem}");
    }
    let _ = stdout.flush();
    if found.is_empty() {
        Ok(Verdict::Clean)
    } else {
        Ok(Verdict::Hit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn outcome(root: &Path, args: &[&str]) -> (Outcome, String) {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = run(&argv, root, &mut out, &mut err);
        (outcome, String::from_utf8(out).expect("UTF-8"))
    }

    #[test]
    fn no_glossary_is_clean() {
        let dir = tempfile::tempdir().expect("a directory");
        assert_eq!(outcome(dir.path(), &["check"]).0, Ok(Verdict::Clean));
    }

    #[test]
    fn a_valid_glossary_is_clean() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), "docs/k.md", "k\n");
        write(
            dir.path(),
            FILE,
            "terms:\n  - term: \"keeper\"\n    definition: \"Merges.\"\n    kind: \"project\"\n    refs: [\"docs/k.md\"]\n    replaces: [\"steward\"]\n",
        );
        assert_eq!(
            outcome(dir.path(), &["check"]),
            (Ok(Verdict::Clean), String::new())
        );
    }

    #[test]
    fn every_file_is_checked_and_problems_are_hits() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), &format!("{DIR}/a.yaml"), "- not a mapping\n");
        write(
            dir.path(),
            &format!("{DIR}/b.yaml"),
            "terms:\n  - term: \"bee\"\n    definition: \"Files.\"\n    kind: \"project\"\n    see: [\"nowhere\"]\n",
        );
        let (verdict, out) = outcome(dir.path(), &["check"]);
        assert_eq!(verdict, Ok(Verdict::Hit));
        assert!(
            out.contains(".mintswarm/glossary/a.yaml: must be a mapping"),
            "{out}"
        );
        assert!(
            out.contains(".mintswarm/glossary/b.yaml: bee: see names nowhere"),
            "{out}"
        );
    }

    #[test]
    fn a_file_and_a_directory_is_a_problem() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), FILE, "terms: []\n");
        write(dir.path(), &format!("{DIR}/a.yaml"), "terms: []\n");
        let (verdict, out) = outcome(dir.path(), &["check"]);
        assert_eq!(verdict, Ok(Verdict::Hit));
        assert!(out.contains("not both"), "{out}");
    }

    #[test]
    fn anything_but_check_is_a_usage_error() {
        let dir = tempfile::tempdir().expect("a directory");
        assert!(outcome(dir.path(), &[]).0.is_err());
        assert!(outcome(dir.path(), &["check", "extra"]).0.is_err());
    }
}
