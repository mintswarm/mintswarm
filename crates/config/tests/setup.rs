//! The project setup file: `load_project_setup` and `BranchName::is_valid` against the case table
//! `conformance/project-setup.json`, which `.mintswarm/dogfood/github/selftest.sh` also runs
//! through `.mintswarm/dogfood/project-setup.py`, and the Rust-only `read_setup_trackers` beside
//! it.

#![cfg(test)]

use mintswarm_config::{Error, load_project_setup, read_setup_trackers};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{MappingName, ProjectId, RepoKey, TrackerKey};
use mintswarm_domain::project::{
    CodeRepository, Location, MemoryBackend, MemoryStore, ProjectDraft, ProjectMode, ProjectParts,
    ProjectRecordError, Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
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

fn tracker_key(key: &str) -> TrackerKey {
    TrackerKey::new(key).expect("a tracker key")
}

fn mapping_name(name: &str) -> MappingName {
    MappingName::new(name).expect("a mapping name")
}

/// The YAML of the table's `valid_documents` entry named `name`.
fn valid_document(name: &str) -> String {
    table()["valid_documents"]
        .as_array()
        .expect("valid_documents")
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no valid document {name:?}"))["yaml"]
        .as_str()
        .expect("a YAML text")
        .to_owned()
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
        let required_ci: Option<Vec<String>> = match &case["required_ci"] {
            Value::Null => None,
            Value::Array(names) => Some(
                names
                    .iter()
                    .map(|name| name.as_str().expect("a check name").to_owned())
                    .collect(),
            ),
            other => panic!("{name}: required_ci must be null or a list, not {other}"),
        };
        let record = load_project_setup(yaml).unwrap_or_else(|e| panic!("{name}: {e}"));
        let setup = &record.repositories()[0].setup;
        assert_eq!(
            setup.work_branch,
            BranchName(work_branch.to_owned()),
            "{name}"
        );
        assert_eq!(setup.required_ci, required_ci, "{name}");
        let in_force = required_ci.unwrap_or_else(|| vec!["gates".to_owned()]);
        assert_eq!(setup.required_ci(), in_force, "{name}");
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
        assert_eq!(tracker.mapping, mapping_name("default"));
        assert_eq!(tracker.target, None);
        assert_eq!(tracker.field_account, None);
        assert_eq!(tracker.installation_id, None);
    }
    for repository in record.repositories() {
        assert_eq!(repository.installation_id, None);
    }
}

#[test]
fn the_committed_setup_loads_into_its_draft_and_record() {
    const KEY: &str = "mintswarm--mintswarm";
    const REPO: &str = "mintswarm/mintswarm";
    let at_dot_mintswarm = Location {
        host: Host::Github,
        repository: REPO.to_owned(),
        git_ref: BranchName("master".to_owned()),
        path: ".mintswarm".to_owned(),
        installation_id: None,
    };
    let expected = ProjectDraft::new(ProjectParts {
        id: ProjectId("mintswarm".to_owned()),
        name: "mintswarm".to_owned(),
        owner: None,
        mode: ProjectMode::Owned,
        weight: 1,
        repositories: vec![CodeRepository {
            repo_key: repo_key(KEY),
            host: Host::Github,
            repository: REPO.to_owned(),
            installation_id: None,
            setup: ProjectSetup::new(BranchName("master".to_owned())).expect("a setup"),
        }],
        trackers: vec![Tracker {
            tracker_key: tracker_key(KEY),
            kind: Host::Github,
            locator: REPO.to_owned(),
            field_account: None,
            installation_id: None,
            role: TrackerRole::Tracking,
            mapping: mapping_name("default"),
            target: None,
        }],
        installations: Vec::new(),
        definitions: at_dot_mintswarm.clone(),
        settings: Some(at_dot_mintswarm.clone()),
        memories: MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: Host::Github,
            repository: REPO.to_owned(),
            branch: BranchName("mintswarm-memories".to_owned()),
            installation_id: None,
        },
        decision_tracker: tracker_key(KEY),
    })
    .expect("a draft");
    let draft = load_project_setup(&json(&table()["base"])).expect("the base loads");
    assert_eq!(draft, expected);
    let record = draft.into_record().expect("a record");
    assert_eq!(record.settings(), &at_dot_mintswarm);
}

#[test]
fn a_source_tracker_loads_with_its_role_mapping_and_target() {
    let draft = load_project_setup(&valid_document(
        "a source tracker with its role, mapping and target",
    ))
    .expect("loads");
    let record = draft.into_record().expect("a record");
    let source = &record.trackers()[1];
    assert_eq!(source.tracker_key, tracker_key("upstream"));
    assert_eq!(source.role, TrackerRole::Source);
    assert_eq!(source.mapping, mapping_name("upstream"));
    assert_eq!(source.target, Some(tracker_key("mintswarm--mintswarm")));
    let tracking = &record.trackers()[0];
    assert_eq!(tracking.role, TrackerRole::Tracking);
    assert_eq!(tracking.mapping, mapping_name("default"));
    assert_eq!(tracking.target, None);
}

#[test]
fn a_setup_without_settings_is_a_draft_that_makes_no_record() {
    let draft = load_project_setup(&valid_document(
        "no settings location, which loads as a draft",
    ))
    .expect("loads");
    assert_eq!(draft.settings(), None);
    let error = draft.into_record().expect_err("no settings location");
    assert_eq!(error, ProjectRecordError::SettingsLocationMissing);
    assert!(error.to_string().contains("locations.settings"), "{error}");
}

/// The table's `base` document with its `trackers` replaced by `trackers`, as YAML.
fn with_trackers(trackers: Value) -> String {
    let mut document = table()["base"].clone();
    document["trackers"] = trackers;
    json(&document)
}

#[test]
fn a_setup_whose_trackers_are_all_sources_reads_its_trackers_but_does_not_load() {
    let text = with_trackers(serde_json::json!([
        {"tracker_key": "upstream", "repo": "mintswarm/upstream", "role": "source",
         "target": "mintswarm--mintswarm"}
    ]));
    let read = read_setup_trackers(&text).expect("reads");
    assert_eq!(read.trackers.len(), 1);
    assert_eq!(read.trackers[0].role, TrackerRole::Source);
    assert_eq!(read.repositories.len(), 1);
    assert_eq!(
        read.repositories[0].repo_key,
        repo_key("mintswarm--mintswarm")
    );
    let error = load_project_setup(&text).unwrap_err();
    assert_eq!(error.path(), "trackers");
    assert!(
        error
            .to_string()
            .contains("has no tracker with the tracking role"),
        "{error}"
    );
}

#[test]
fn a_setup_with_no_trackers_reads_none_but_does_not_load() {
    let text = with_trackers(serde_json::json!([]));
    let read = read_setup_trackers(&text).expect("reads");
    assert!(read.trackers.is_empty());
    let error = load_project_setup(&text).unwrap_err();
    assert_eq!(error.path(), "trackers");
    assert!(error.to_string().contains("must not be empty"), "{error}");
}

#[test]
fn a_bad_repository_and_a_duplicate_tracker_are_refused_alike_by_both_reads() {
    let mut bad_repo = table()["base"].clone();
    bad_repo["repositories"][0]["repo"] = Value::String("no-slash".to_owned());
    let duplicate = with_trackers(serde_json::json!([
        {"tracker_key": "mintswarm--mintswarm", "repo": "mintswarm/mintswarm"},
        {"tracker_key": "mintswarm--mintswarm", "repo": "mintswarm/other"}
    ]));
    for text in [json(&bad_repo), duplicate] {
        let loaded = load_project_setup(&text).unwrap_err();
        let read = read_setup_trackers(&text).unwrap_err();
        assert!(matches!(read, Error::Schema { .. }), "{read:?}");
        assert_eq!(read.path(), loaded.path());
        assert_eq!(read.to_string(), loaded.to_string());
    }
}
