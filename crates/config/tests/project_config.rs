//! `load_project_config` over a fake `LocationReader`: the home refusals, unique component names,
//! required and optional documents, the sources recorded, and the transitional path that splits
//! today's `config.yaml`, checked against the documents built from it.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, ready};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use mintswarm_config::{
    DocumentKind, LocationKind, LocationReader, Pins, ProjectConfig, ProjectConfigError,
    STAGES_FILE, TENETS_FILE, leaf_paths, load_project_config, load_project_setup, normalise,
    parse_yaml, split,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::vcs::RepoPath;
use serde_json::{Map, Value};

/// Today's `.mintswarm/config.yaml`, as the conformance snapshot holds it.
const CONFIG_YAML: &str = include_str!("conformance/repo-config.yaml");

const DEFINITIONS_PIN: &str = "1111111111111111111111111111111111111111";
const SETTINGS_PIN: &str = "2222222222222222222222222222222222222222";

/// Files by repository, commit and path.
#[derive(Default)]
struct FakeReader {
    files: BTreeMap<(String, String, String), Vec<u8>>,
}

impl FakeReader {
    fn put(&mut self, location: &Location, commit: &str, name: &str, text: &str) {
        let path = if location.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", location.path)
        };
        self.files.insert(
            (location.repository.clone(), commit.to_owned(), path),
            text.as_bytes().to_vec(),
        );
    }
}

impl LocationReader for FakeReader {
    fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let path = String::from_utf8(path.0.clone()).expect("a UTF-8 path");
        ready(Ok(self
            .files
            .get(&(location.repository.clone(), commit.0.clone(), path))
            .cloned()))
    }
}

/// Runs a future that never waits.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

fn pins() -> Pins {
    Pins {
        definitions: RevId(DEFINITIONS_PIN.to_owned()),
        settings: RevId(SETTINGS_PIN.to_owned()),
    }
}

/// A project with `repos` repositories, keyed `a`, `b`…, one tracker keyed `issues`, and its
/// two locations at `definitions` and `settings`, each `(repo, path)`.
fn project(repos: &[&str], definitions: (&str, &str), settings: (&str, &str)) -> ProjectRecord {
    let repositories: String = repos
        .iter()
        .map(|key| format!("  - {{ repo_key: {key}, repo: o/{key}, work_branch: main }}\n"))
        .collect();
    let text = format!(
        "project: p\nrepositories:\n{repositories}trackers:\n  - {{ tracker_key: issues, repo: o/issues }}\n\
         locations:\n  definitions: {{ repo: {}, ref: main, path: \"{}\" }}\n  settings: {{ repo: {}, ref: main, path: \"{}\" }}\n\
         memories: {{ backend: github-branch, repo: o/s, branch: mem }}\ndecision_tracker: issues\n",
        definitions.0, definitions.1, settings.0, settings.1
    );
    load_project_setup(&text)
        .expect("a valid setup")
        .into_record()
        .expect("a settings location")
}

/// One repository `a`, definitions at `o/a` `.mintswarm`, settings at the root of `o/s`.
fn one_repo() -> ProjectRecord {
    project(&["a"], ("o/a", ".mintswarm"), ("o/s", ""))
}

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n      limits: { files: 10, lines: 500, new_files: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";
const TRACKER: &str = "tracker:\n  kind: github\n";

/// A reader with every document of `project`: `definitions.yaml` empty, the repository files
/// from `repositories` by key, `settings.yaml` from `settings` and the tracker file.
fn documents(project: &ProjectRecord, repositories: &[(&str, &str)], settings: &str) -> FakeReader {
    let mut reader = FakeReader::default();
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "definitions.yaml",
        "{}\n",
    );
    for (key, text) in repositories {
        reader.put(
            project.definitions(),
            DEFINITIONS_PIN,
            &format!("repositories/{key}.yaml"),
            text,
        );
    }
    reader.put(project.settings(), SETTINGS_PIN, "settings.yaml", settings);
    reader.put(
        project.settings(),
        SETTINGS_PIN,
        "trackers/issues.yaml",
        TRACKER,
    );
    reader
}

fn load(reader: &FakeReader, project: &ProjectRecord) -> Result<ProjectConfig, ProjectConfigError> {
    block_on(load_project_config(reader, project, &pins()))
}

#[test]
fn settings_holding_component_paths_names_the_repository_file() {
    let project = one_repo();
    let settings = format!("{SETTINGS}components:\n  api:\n    paths: [\"x/**\"]\n");
    let reader = documents(&project, &[("a", REPOSITORY)], &settings);
    let error = load(&reader, &project).expect_err("a misplaced key is refused");
    let ProjectConfigError::Misplaced { key, home, .. } = &error else {
        panic!("not Misplaced: {error}");
    };
    assert_eq!(key, "components.api.paths");
    assert_eq!(*home, DocumentKind::Repository);
    assert_eq!(home.location_kind(), LocationKind::Definitions);
    let text = error.to_string();
    assert!(text.contains("repositories/<repo-key>.yaml"), "{text}");
    assert!(text.contains("the definitions location"), "{text}");
}

#[test]
fn repository_file_holding_landing_mode_names_settings() {
    let project = one_repo();
    let repository = format!("{REPOSITORY}pipeline:\n  landing:\n    mode: human\n");
    let reader = documents(&project, &[("a", &repository)], SETTINGS);
    let error = load(&reader, &project).expect_err("a misplaced key is refused");
    let ProjectConfigError::Misplaced { key, home, .. } = &error else {
        panic!("not Misplaced: {error}");
    };
    assert_eq!(key, "pipeline.landing.mode");
    assert_eq!(*home, DocumentKind::Settings);
    assert_eq!(home.location_kind(), LocationKind::Settings);
    let text = error.to_string();
    assert!(text.contains("settings.yaml"), "{text}");
    assert!(text.contains("the settings location"), "{text}");
}

#[test]
fn duplicate_component_names_both_files() {
    let project = project(&["a", "b"], ("o/a", ".mintswarm"), ("o/s", ""));
    let reader = documents(&project, &[("a", REPOSITORY), ("b", REPOSITORY)], SETTINGS);
    let error = load(&reader, &project).expect_err("a duplicate component is refused");
    let ProjectConfigError::DuplicateComponent {
        name,
        first,
        second,
    } = &error
    else {
        panic!("not DuplicateComponent: {error}");
    };
    assert_eq!(name, "api");
    assert_eq!(first, "repositories/a.yaml");
    assert_eq!(second, "repositories/b.yaml");
    let text = error.to_string();
    assert!(text.contains("repositories/a.yaml") && text.contains("repositories/b.yaml"));
}

#[test]
fn one_location_for_both_kinds_loads() {
    let project = project(&["a"], ("o/a", ".mintswarm"), ("o/a", ".mintswarm"));

    // Ordinary documents, all under one path.
    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let config = load(&reader, &project).expect("the documents load");
    let sources = [
        config.definitions().source(),
        config.repositories()[0].1.source(),
        config.settings().source(),
        config.trackers()[0].1.source(),
    ];
    let names: BTreeSet<&str> = sources.iter().map(|source| source.name.as_str()).collect();
    let paths: BTreeSet<&RepoPath> = sources.iter().map(|source| &source.path).collect();
    assert_eq!(names.len(), 4);
    assert_eq!(paths.len(), 4);
    let kinds: Vec<LocationKind> = sources.iter().map(|source| source.kind).collect();
    assert_eq!(
        kinds,
        [
            LocationKind::Definitions,
            LocationKind::Definitions,
            LocationKind::Settings,
            LocationKind::Settings,
        ]
    );

    // Only config.yaml at that location.
    let mut reader = FakeReader::default();
    for commit in [DEFINITIONS_PIN, SETTINGS_PIN] {
        reader.put(project.definitions(), commit, "config.yaml", CONFIG_YAML);
    }
    let config = load(&reader, &project).expect("config.yaml loads");
    let sources = [
        config.definitions().source(),
        config.repositories()[0].1.source(),
        config.settings().source(),
        config.trackers()[0].1.source(),
    ];
    let names: BTreeSet<&str> = sources.iter().map(|source| source.name.as_str()).collect();
    assert_eq!(names.len(), 4);
    let kinds: Vec<LocationKind> = sources.iter().map(|source| source.kind).collect();
    assert_eq!(
        kinds,
        [
            LocationKind::Definitions,
            LocationKind::Definitions,
            LocationKind::Settings,
            LocationKind::Settings,
        ]
    );
    let config_path = RepoPath(b".mintswarm/config.yaml".to_vec());
    for source in sources {
        assert_eq!(source.path, config_path);
        assert_eq!(source.sha256, sha256_hex(CONFIG_YAML.as_bytes()));
    }
}

#[test]
fn sources_record_location_commit_and_sha256() {
    let project = one_repo();
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        STAGES_FILE,
        "# Stages\n",
    );
    let config = load(&reader, &project).expect("the documents load");
    let served = [
        (config.definitions().source(), "{}\n"),
        (config.repositories()[0].1.source(), REPOSITORY),
        (config.settings().source(), SETTINGS),
        (config.trackers()[0].1.source(), TRACKER),
    ];
    for (source, text) in served {
        let (location, pin) = match source.kind {
            LocationKind::Definitions => (project.definitions(), DEFINITIONS_PIN),
            LocationKind::Settings => (project.settings(), SETTINGS_PIN),
        };
        assert_eq!(&source.location, location, "{}", source.name);
        assert_eq!(source.commit.0, pin, "{}", source.name);
        assert_eq!(
            source.sha256,
            sha256_hex(text.as_bytes()),
            "{}",
            source.name
        );
    }
    assert_eq!(
        config.settings().source().path,
        RepoPath(b"settings.yaml".to_vec())
    );
    let stages = config.file(STAGES_FILE).expect("stages.md is listed");
    let entry = stages.entry.as_ref().expect("stages.md is present");
    assert_eq!(entry.bytes, b"# Stages\n");
    assert_eq!(entry.source.sha256, sha256_hex(b"# Stages\n"));
    assert_eq!(entry.source.commit.0, DEFINITIONS_PIN);
    let tenets = config.file(TENETS_FILE).expect("tenets.yaml is listed");
    assert!(tenets.entry.is_none());
}

#[test]
fn missing_settings_is_an_error() {
    let project = one_repo();
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader
        .files
        .retain(|(_, _, path), _| path != "settings.yaml");
    let error = load(&reader, &project).expect_err("a missing settings.yaml is refused");
    assert_eq!(
        error,
        ProjectConfigError::Missing {
            document: "settings.yaml".to_owned(),
            kind: LocationKind::Settings,
            path: "settings.yaml".to_owned(),
        }
    );
}

#[test]
fn missing_repository_file_is_an_error() {
    let project = project(&["a", "b"], ("o/a", ".mintswarm"), ("o/s", ""));
    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let error = load(&reader, &project).expect_err("a missing repository file is refused");
    assert_eq!(
        error,
        ProjectConfigError::Missing {
            document: "repositories/b.yaml".to_owned(),
            kind: LocationKind::Definitions,
            path: ".mintswarm/repositories/b.yaml".to_owned(),
        }
    );
}

#[test]
fn null_stage_block_splits_and_assembles() {
    let value = parse_yaml(&format!("{REPOSITORY}{SETTINGS}")).expect("YAML");
    let mut with_null = value.as_object().expect("a mapping").clone();
    with_null
        .get_mut("pipeline")
        .and_then(Value::as_object_mut)
        .expect("a pipeline")
        .insert("analyse".to_owned(), Value::Null);
    let parts = split(&Value::Object(with_null)).expect("the config splits");
    for kind in DocumentKind::ALL {
        assert!(
            parts.document(kind).pointer("/pipeline/analyse").is_none(),
            "{kind} holds pipeline.analyse"
        );
    }

    let project = one_repo();
    let repository = format!("{REPOSITORY}pipeline:\n  gates: null\n");
    let settings = SETTINGS.replace("pipeline:\n", "pipeline:\n  analyse: null\n");
    let reader = documents(&project, &[("a", &repository)], &settings);
    load(&reader, &project).expect("null stage blocks load");
}

#[test]
fn empty_component_is_declared() {
    let project = one_repo();
    let repository = "components:\n  api: {}\n";
    let documents_split = split(&parse_yaml(repository).expect("YAML")).expect("it splits");
    assert_eq!(
        documents_split.repository.pointer("/components/api"),
        Some(&Value::Object(Map::new()))
    );
    let settings = SETTINGS.replace(
        "      mode: human\n",
        "      mode: human\n      require_human: { components: [api] }\n",
    );
    let reader = documents(&project, &[("a", repository)], &settings);
    let config = load(&reader, &project).expect("an empty component is declared");
    let typed = config
        .repository(&RepoKey::new("a").expect("a key"))
        .expect("repository a")
        .typed();
    assert!(
        typed
            .components
            .as_ref()
            .is_some_and(|components| components.contains_key("api"))
    );
}

#[test]
fn null_component_is_refused() {
    let project = one_repo();
    let repository = "components:\n  api: null\n";
    for settings in [
        SETTINGS.to_owned(),
        format!("{SETTINGS}components:\n  api:\n    reviewers: [someone]\n"),
    ] {
        let reader = documents(&project, &[("a", repository)], &settings);
        let error = load(&reader, &project).expect_err("a null component is refused");
        let ProjectConfigError::Document { document, error } = &error else {
            panic!("not Document: {error}");
        };
        assert_eq!(document, "repositories/a.yaml");
        assert_eq!(error.path(), "components.api");
    }
}

/// Merges `from` into `into`, mappings key by key.
fn deep_merge(into: &mut Value, from: &Value) {
    match (into, from) {
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in from {
                match into.get_mut(key) {
                    Some(existing) => deep_merge(existing, value),
                    None => {
                        into.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (into, from) => *into = from.clone(),
    }
}

#[test]
fn transitional_config_matches_split_documents() {
    let project = one_repo();

    // Through the transitional path.
    let mut transitional = FakeReader::default();
    transitional.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "config.yaml",
        CONFIG_YAML,
    );
    transitional.put(project.settings(), SETTINGS_PIN, "config.yaml", CONFIG_YAML);
    let from_config = load(&transitional, &project).expect("config.yaml loads");

    // Through the documents built from it.
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let documents = split(&file).expect("the config splits");
    let text = |kind| serde_json::to_string_pretty(documents.document(kind)).expect("JSON");
    let mut ordinary = FakeReader::default();
    ordinary.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "definitions.yaml",
        &text(DocumentKind::Definitions),
    );
    ordinary.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "repositories/a.yaml",
        &text(DocumentKind::Repository),
    );
    ordinary.put(
        project.settings(),
        SETTINGS_PIN,
        "settings.yaml",
        &text(DocumentKind::Settings),
    );
    ordinary.put(
        project.settings(),
        SETTINGS_PIN,
        "trackers/issues.yaml",
        &text(DocumentKind::Tracker),
    );
    let from_documents = load(&ordinary, &project).expect("the documents load");

    // Key by key, each document is the same on both paths.
    assert_eq!(
        normalise(from_config.definitions().value()),
        normalise(from_documents.definitions().value())
    );
    assert_eq!(
        from_config.definitions().typed(),
        from_documents.definitions().typed()
    );
    assert_eq!(
        normalise(from_config.repositories()[0].1.value()),
        normalise(from_documents.repositories()[0].1.value())
    );
    assert_eq!(
        from_config.repositories()[0].1.typed(),
        from_documents.repositories()[0].1.typed()
    );
    assert_eq!(
        normalise(from_config.settings().value()),
        normalise(from_documents.settings().value())
    );
    assert_eq!(
        from_config.settings().typed(),
        from_documents.settings().typed()
    );
    assert_eq!(
        normalise(from_config.trackers()[0].1.value()),
        normalise(from_documents.trackers()[0].1.value())
    );
    assert_eq!(
        from_config.trackers()[0].1.typed(),
        from_documents.trackers()[0].1.typed()
    );

    // Nothing is dropped or duplicated.
    let values = [
        from_documents.definitions().value(),
        from_documents.repositories()[0].1.value(),
        from_documents.settings().value(),
        from_documents.trackers()[0].1.value(),
    ];
    let mut seen = BTreeSet::new();
    for value in values {
        for path in leaf_paths(value) {
            assert!(seen.insert(path.clone()), "{path} is in two documents");
        }
    }
    assert!(!seen.is_empty());
    let mut merged = Value::Object(Map::new());
    for value in values {
        deep_merge(&mut merged, &normalise(value));
    }
    assert_eq!(merged, normalise(&file));
}
