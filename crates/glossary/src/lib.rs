//! The glossary checks and edits: reading a repository's glossary and reporting its problems,
//! applying glossary changes to a glossary text, and writing a glossary PR's title and body.
//!
//! The format is defined by the types in `mintswarm_domain::glossary`, which also check the
//! rules that span entries. This crate reads the files of the glossary forms it is given, each a
//! single file (a repository's `.mintswarm/glossary.yaml`) or a directory of `*.yaml` files (its
//! `.mintswarm/glossary/`), and reads nothing else. A file that isn't a glossary is a problem,
//! not an error, so every file's problems are reported in one run. It is a library linked by
//! `mintswarm-glossary`, by `mintswarm-runner` and by `mintswarm-rules`.
//!
//! - [`apply`](mod@apply): applying glossary changes and writing a glossary PR's title and body.
//! - [`changes`]: the changes file `tool glossary propose --changes` reads.

pub mod apply;
pub mod changes;

pub use apply::{MARKER, Summary, apply, body, decode, entry_block, title};

use std::path::{Path, PathBuf};

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::{self, Glossary, Problem};
use serde_json::Value;

/// The files of one glossary form: the path itself when it is a file, every `*.yaml` directly
/// in it in path order when it is a directory, and nothing when it does not exist.
fn form_files(form: &Path) -> Vec<PathBuf> {
    if form.is_file() {
        return vec![form.to_path_buf()];
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(form)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "yaml"))
        .collect();
    found.sort();
    found
}

/// The glossary files of the forms `glossaries` names, each with its path as given (joined with
/// the file name for a directory), in the order of the forms. More than one form holding files
/// is a problem, as is a file that can't be read or decoded; the files that do decode are
/// returned with the problems. The forms are expected to be distinct paths.
pub fn load(glossaries: &[PathBuf]) -> (Vec<(String, Glossary)>, Vec<Problem>) {
    let mut problems = Vec::new();
    let forms: Vec<(&PathBuf, Vec<PathBuf>)> = glossaries
        .iter()
        .map(|form| (form, form_files(form)))
        .filter(|(_, files)| !files.is_empty())
        .collect();
    if let [(first, _), _, ..] = forms.as_slice() {
        let names: Vec<String> = forms
            .iter()
            .map(|(form, _)| form.display().to_string())
            .collect();
        problems.push(Problem {
            file: first.display().to_string(),
            term: None,
            message: format!(
                "a glossary is one form, a file or the files of one directory, but more than one holds files: {}",
                names.join(", ")
            ),
        });
    }
    let mut files = Vec::new();
    for path in forms.into_iter().flat_map(|(_, files)| files) {
        let shown = path.display().to_string();
        let decoded = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read: {e}"))
            .and_then(|text| parse(&text));
        match decoded {
            Ok(glossary) => files.push((shown, glossary)),
            Err(message) => problems.push(Problem {
                file: shown,
                term: None,
                message,
            }),
        }
    }
    (files, problems)
}

/// `text`, one glossary file, decoded; the error says what is wrong with it, without the path.
pub fn parse(text: &str) -> Result<Glossary, String> {
    let value = parse_yaml(text).map_err(|e| format!("not YAML: {e}"))?;
    // serde lets a struct deserialise from a list, field by field: require the mapping.
    if !matches!(value, Value::Object(_)) {
        return Err("must be a mapping with a terms list".to_owned());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

/// Every problem of the glossary forms `glossaries`: the files' own, then the rules that span
/// entries, with each `refs` path resolved against `root`.
pub fn check(glossaries: &[PathBuf], root: &Path) -> Vec<Problem> {
    let (files, mut problems) = load(glossaries);
    problems.extend(glossary::check(&files, |path| root.join(path).exists()));
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use mintswarm_domain::glossary::{DIR, FILE};

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    /// Both forms of the glossary under `root`, as the gate passes them.
    fn forms(root: &Path) -> Vec<PathBuf> {
        vec![root.join(FILE), root.join(DIR)]
    }

    fn lines(root: &Path) -> String {
        check(&forms(root), root)
            .iter()
            .map(|problem| format!("{problem}\n"))
            .collect()
    }

    #[test]
    fn no_glossary_is_clean() {
        let dir = tempfile::tempdir().expect("a directory");
        assert!(check(&forms(dir.path()), dir.path()).is_empty());
        assert!(load(&forms(dir.path())).0.is_empty());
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
        assert_eq!(lines(dir.path()), "");
        assert_eq!(load(&forms(dir.path())).0.len(), 1);
    }

    #[test]
    fn every_file_is_checked() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), &format!("{DIR}/a.yaml"), "- not a mapping\n");
        write(
            dir.path(),
            &format!("{DIR}/b.yaml"),
            "terms:\n  - term: \"bee\"\n    definition: \"Files.\"\n    kind: \"project\"\n    see: [\"nowhere\"]\n",
        );
        let out = lines(dir.path());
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
        let out = lines(dir.path());
        assert!(out.contains("more than one holds files"), "{out}");
    }

    #[test]
    fn a_missing_form_beside_an_existing_one_is_skipped() {
        let dir = tempfile::tempdir().expect("a directory");
        write(dir.path(), FILE, "terms: []\n");
        let glossaries = [dir.path().join(FILE), dir.path().join("absent")];
        assert!(check(&glossaries, dir.path()).is_empty());
        assert_eq!(load(&glossaries).0.len(), 1);
    }

    #[test]
    fn parse_requires_a_mapping() {
        assert!(parse("terms: []\n").is_ok());
        assert!(parse("- a list\n").is_err());
        assert!(parse("terms: [\n").is_err());
    }
}
