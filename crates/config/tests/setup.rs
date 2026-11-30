//! The project setup file: `load_project_setup` and `BranchName::is_valid` against the case table
//! `conformance/project-setup.json`, which `.mintswarm/dogfood/github/selftest.sh` also runs
//! through `.mintswarm/dogfood/project-setup.py`, and the live setup file.

#![cfg(test)]

use mintswarm_config::{Error, load_project_setup};
use mintswarm_domain::ids::{RepoKey, TrackerKey};
use mintswarm_domain::project::{ProjectMode, TrackerRole};
use mintswarm_domain::vcs::BranchName;
use serde_json::Value;

const TABLE: &str = include_str!("conformance/project-setup.json");

fn table() -> Value {
    serde_json::from_str(TABLE).expect("project-setup.json is JSON")
}

fn names(list: &str) -> Vec<String> {
    let names: Vec<String> = table()[list]
        .as_array()
        .expect("a list of names")
        .iter()
        .map(|name| name.as_str().expect("a name").to_owned())
        .collect();
    assert!(!names.is_empty(), "{list} is empty");
    names
}

/// The table's `branch_keys`: where in `base` a branch name goes, and the path it is refused at.
fn branch_keys() -> Vec<(Vec<Value>, String)> {
    let keys: Vec<(Vec<Value>, String)> = table()["branch_keys"]
        .as_array()
        .expect("branch_keys")
        .iter()
        .map(|key| {
            (
                key["at"].as_array().expect("an at").clone(),
                key["path"].as_str().expect("a path").to_owned(),
            )
        })
        .collect();
    assert!(!keys.is_empty(), "branch_keys is empty");
    keys
}

/// `text` as a JSON string with every character outside printable ASCII, and `"` and `\`, as
/// `\uXXXX` (with UTF-16 surrogate pairs above U+FFFF), so that a YAML reader takes it unchanged.
fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        if (' '..='~').contains(&c) && c != '"' && c != '\\' {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out.push('"');
    out
}

/// `value` as JSON, which is valid YAML, with every string written by [`json_string`].
fn json(value: &Value) -> String {
    match value {
        Value::String(text) => json_string(text),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(json).collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(map) => {
            let entries: Vec<String> = map
                .iter()
                .map(|(key, value)| format!("{}:{}", json_string(key), json(value)))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => other.to_string(),
    }
}

/// The table's `base` document with `name` at `at`, as YAML.
fn with_name(at: &[Value], name: &str) -> String {
    let mut document = table()["base"].clone();
    let mut node = &mut document;
    for step in at {
        node = match step {
            Value::String(key) => &mut node[key.as_str()],
            Value::Number(index) => &mut node[index.as_u64().expect("an index") as usize],
            other => panic!("not a step: {other}"),
        };
    }
    *node = Value::String(name.to_owned());
    json(&document)
}

fn repo_key(key: &str) -> RepoKey {
    RepoKey::new(key).expect("a repo key")
}

const WORK_BRANCH: &str = "repositories[0].work_branch";

#[test]
fn the_helper_escapes_every_character_outside_printable_ascii() {
    assert_eq!(json_string("a\u{85}b"), r#""a\u0085b""#);
    assert_eq!(json_string("a\"\\\u{7f}"), "\"a\\u0022\\u005c\\u007f\"");
    assert_eq!(json_string("\u{1f600}"), "\"\\ud83d\\ude00\"");
    for name in ["a\u{85}b", "a\"\\\u{7f}", "\u{1f600}", "é"] {
        let back: String = serde_json::from_str(&json_string(name)).unwrap();
        assert_eq!(back, name);
    }
}

#[test]
fn valid_names_are_valid_and_load_at_every_branch_key() {
    for (at, path) in branch_keys() {
        for name in names("valid_names") {
            assert!(BranchName::is_valid(&name), "{name:?}");
            let record = load_project_setup(&with_name(&at, &name))
                .unwrap_or_else(|e| panic!("{path}: {name:?}: {e}"));
            if path == WORK_BRANCH {
                assert_eq!(
                    record.work_branch(&repo_key("mintswarm--mintswarm")),
                    Some(&BranchName(name))
                );
            }
        }
    }
}

#[test]
fn invalid_names_are_refused_at_every_branch_key() {
    for (at, path) in branch_keys() {
        for list in ["invalid_names", "invalid_by_rule"] {
            for name in names(list) {
                assert!(!BranchName::is_valid(&name), "{list}: {name:?}");
                let error = load_project_setup(&with_name(&at, &name)).unwrap_err();
                assert!(matches!(error, Error::Schema { .. }), "{name:?}: {error:?}");
                assert_eq!(error.path(), path, "{list}: {name:?}");
            }
        }
    }
}

#[test]
fn documents_fail_at_their_paths() {
    let documents = table()["documents"].as_array().expect("documents").clone();
    assert!(!documents.is_empty());
    for case in documents {
        let name = case["name"].as_str().expect("a name");
        let yaml = case["yaml"].as_str().expect("a YAML text");
        let path = case["path"].as_str().expect("a path");
        let error = load_project_setup(yaml).unwrap_err();
        assert!(matches!(error, Error::Schema { .. }), "{name}: {error:?}");
        assert_eq!(error.path(), path, "{name}");
    }
}

#[test]
fn valid_documents_load() {
    let documents = table()["valid_documents"]
        .as_array()
        .expect("valid_documents")
        .clone();
    assert!(!documents.is_empty());
    for case in documents {
        let name = case["name"].as_str().expect("a name");
        let yaml = case["yaml"].as_str().expect("a YAML text");
        let work_branch = case["work_branch"].as_str().expect("a work branch");
        let record = load_project_setup(yaml).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            record.repositories()[0].setup.work_branch,
            BranchName(work_branch.to_owned()),
            "{name}"
        );
    }
}

#[test]
fn every_repository_has_its_own_work_branch() {
    let record = load_project_setup(
        "project: acme\n\
         repositories:\n\
         \x20 - { repo_key: acme--first, repo: Acme/First, work_branch: master }\n\
         \x20 - { repo_key: acme--second, repo: Acme/Second, work_branch: develop }\n\
         trackers: [{ tracker_key: acme--first, repo: Acme/First }]\n\
         locations:\n\
         \x20 definitions: { repo: Acme/First, ref: master, path: .mintswarm }\n\
         \x20 settings: { repo: Acme/First, ref: master, path: .mintswarm }\n\
         memories: { backend: github-branch, repo: Acme/First, branch: mintswarm-memories }\n\
         decision_tracker: acme--first\n",
    )
    .unwrap();
    assert_eq!(
        record.work_branch(&repo_key("acme--first")),
        Some(&BranchName("master".to_owned()))
    );
    assert_eq!(
        record.work_branch(&repo_key("acme--second")),
        Some(&BranchName("develop".to_owned()))
    );
}

#[test]
fn the_fields_the_file_does_not_name_are_filled_in() {
    let base = json(&table()["base"]);
    let record = load_project_setup(&base).unwrap();
    assert_eq!(record.id().0, "mintswarm");
    assert_eq!(record.name(), "mintswarm");
    assert_eq!(record.owner(), None);
    assert_eq!(record.mode(), ProjectMode::Owned);
    assert_eq!(record.weight(), 1);
    assert!(record.installations().is_empty());
    for tracker in record.trackers() {
        assert_eq!(tracker.role, TrackerRole::Tracking);
        assert_eq!(tracker.mapping, "default");
        assert_eq!(tracker.field_account, None);
        assert_eq!(tracker.installation_id, None);
    }
    for repository in record.repositories() {
        assert_eq!(repository.installation_id, None);
    }
}

#[test]
fn the_live_setup_is_mintswarm() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.mintswarm/dogfood/project-setup.yaml");
    let text = std::fs::read_to_string(&file).expect("the live setup file reads");
    let record = load_project_setup(&text).unwrap();
    assert_eq!(
        record.work_branch(&repo_key("mintswarm--mintswarm")),
        Some(&BranchName("master".to_owned()))
    );
    assert!(record.in_tree(record.definitions()));
    assert_eq!(
        record.decision_tracker(),
        &TrackerKey::new("mintswarm--mintswarm").unwrap()
    );
    assert_eq!(
        record.memories().branch,
        BranchName("mintswarm-memories".to_owned())
    );
}
