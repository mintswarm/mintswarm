//! The glossary checks: reading a repository's glossary and reporting its problems.
//!
//! The format is defined by the types in `mintswarm_domain::glossary`, which also check the
//! rules that span entries. This crate reads the files: `.mintswarm/glossary.yaml`, or every
//! `*.yaml` under `.mintswarm/glossary/`. A file that isn't a glossary is a problem, not an
//! error, so every file's problems are reported in one run. It is a library linked by
//! `mintswarm-glossary`, by `mintswarm-runner` and by `mintswarm-rules`.
//!
//! - [`changes`]: the changes a stage artefact's `## Glossary` section proposes.

pub mod changes;

use std::path::Path;

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::{self, DIR, FILE, Glossary, Problem};
use serde_json::Value;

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
        let decoded = std::fs::read_to_string(root.join(&path))
            .map_err(|e| format!("cannot read: {e}"))
            .and_then(|text| parse(&text));
        match decoded {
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

/// `text`, one glossary file, decoded; the error says what is wrong with it, without the path.
pub fn parse(text: &str) -> Result<Glossary, String> {
    let value = parse_yaml(text).map_err(|e| format!("not YAML: {e}"))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn lines(root: &Path) -> String {
        problems(root)
            .iter()
            .map(|problem| format!("{problem}\n"))
            .collect()
    }

    #[test]
    fn no_glossary_is_clean() {
        let dir = tempfile::tempdir().expect("a directory");
        assert!(problems(dir.path()).is_empty());
        assert!(load(dir.path()).0.is_empty());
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
        assert_eq!(load(dir.path()).0.len(), 1);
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
        assert!(out.contains("not both"), "{out}");
    }

    #[test]
    fn parse_requires_a_mapping() {
        assert!(parse("terms: []\n").is_ok());
        assert!(parse("- a list\n").is_err());
        assert!(parse("terms: [\n").is_err());
    }
}
