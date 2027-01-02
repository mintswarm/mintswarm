//! `load_project_config` and `load_tracker_mapping` over a fake `LocationReader`: the home
//! refusals, unique component names, required and optional documents, the sources recorded, the
//! tracker mappings each tracker names, read once per name at the pinned settings commit, and
//! the transitional path that splits today's `config.yaml`, checked against the documents built
//! from it. Also `trust.yaml`, the actions of `settings.yaml` and the repository settings
//! documents, which name App roles, and the slug-to-role pairs of the transitional split; and
//! the per-repository view, with the tracker's mapping and the record's kind, and the typed
//! mapping sections in both state forms. Also `load_formatters`, which reads only the document
//! that homes `pipeline.gates.format`, at the definitions location, and
//! `LoadContext::from_config`, whose tracker action names are the config's `tracker.actions`,
//! whose settings tree is `settings.yaml`, its `approval` knobs included, which the config checks,
//! whose resolved settings take each program key from its home document, which a compiled
//! program holds, whose ceiling is the config's, and which equals `LoadContext::from_documents`
//! over the loaded documents of a config without a ceiling. Also
//! `stage_capabilities` over the stage files of a loaded config, and `ceiling.yaml`, read from its
//! own file beside the documents or the transitional `config.yaml` and refused without content.
//! Also the App-role resolver over a record's installations: a role with no installation on the
//! repository's account, one on another account or of another role, is
//! unresolved, one installed on the account in any case resolves, and unmapped actions are an
//! error; and the repository settings document check, naming the repo key of a missing document.
//! Also `read_project_settings`, the settings-only read, and `read_component_names`, the
//! definitions-only read of the component names, each over a reader that refuses every path
//! outside its location, and each giving what the full load gives.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::{Future, ready};
use std::pin::pin;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use mintswarm_config::{
    Action, DEFAULT_DEADMISSION_GRACE, Document, DocumentKind, HomeError, IntakeTrust,
    LoadContextFromConfig, LocationKind, LocationReader, MappingDocument, MemoryKnob, MemoryMode,
    People, Pins, ProjectConfig, ProjectConfigError, ProjectSettings, RECORD_HOMES,
    REQUIRED_OPTIONS, RepoConfig, RoleActionTable, SINGLE_FILES, STAGE_FILES, STAGES_FILE,
    StageDefinitionError, TENETS_FILE, TrackerMapping, TrustPermission, UnmappedApp,
    UnresolvedRole, leaf_paths, load_formatters, load_project_config, load_project_setup,
    load_repo_config, load_tracker_mapping, missing_repository_settings, normalise, parse_yaml,
    read_component_names, read_project_settings, role_installation, split, stage_capabilities,
    unresolved_roles,
};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{InstallationId, MappingName, RepoKey, RevId, TrackerKey};
use mintswarm_domain::permissions::{Capability, Ceiling};
use mintswarm_domain::pipeline::load::{
    ContextCeiling, DocumentSet, LoadContext, LoadInput, RepositorySettings, ResolvedSettings,
    compile,
};
use mintswarm_domain::project::{
    AppRole, Installation, Location, ProjectDraft, ProjectParts, ProjectRecord,
};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::{Entry, EntryKind, Listing, RepoPath};
use serde_json::{Map, Value, json};

/// Today's `.mintswarm/config.yaml`, as the conformance snapshot holds it.
const CONFIG_YAML: &str = include_str!("conformance/repo-config.yaml");

const DEFINITIONS_PIN: &str = "1111111111111111111111111111111111111111";
const SETTINGS_PIN: &str = "2222222222222222222222222222222222222222";
/// An older settings commit a `ReadPoint` pins.
const PINNED_SETTINGS: &str = "3333333333333333333333333333333333333333";

/// Files by repository, commit and path, counting the reads of each path.
#[derive(Default)]
struct FakeReader {
    files: BTreeMap<(String, String, String), Vec<u8>>,
    /// The kinds of the entries that are no regular files, by the same keys.
    entries: BTreeMap<(String, String, String), EntryKind>,
    /// The error every listing answers with, when set.
    list_error: Option<RepoReadError>,
    reads: Mutex<BTreeMap<String, usize>>,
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

    /// Puts an entry of `kind` at `path`, from the repository's root; a file put there stays what a
    /// read gives, as a host gives a link's target.
    fn put_entry(&mut self, location: &Location, commit: &str, path: &str, kind: EntryKind) {
        self.entries.insert(
            (
                location.repository.clone(),
                commit.to_owned(),
                path.to_owned(),
            ),
            kind,
        );
    }

    /// How many times `path` was read, at any commit.
    fn reads_of(&self, path: &str) -> usize {
        let reads = self.reads.lock().expect("the read counts");
        reads.get(path).copied().unwrap_or_default()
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
        *self
            .reads
            .lock()
            .expect("the read counts")
            .entry(path.clone())
            .or_default() += 1;
        ready(Ok(self
            .files
            .get(&(location.repository.clone(), commit.0.clone(), path))
            .cloned()))
    }

    fn list(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send {
        if let Some(error) = &self.list_error {
            return ready(Err(error.clone()));
        }
        let served = |(repository, at, _): &&(String, String, String)| {
            *repository == location.repository && *at == commit.0
        };
        let entry = |path: &str, kind| Entry {
            path: RepoPath(path.as_bytes().to_vec()),
            kind,
        };
        let files = self.files.keys().filter(served);
        let files = files.filter(|key| !self.entries.contains_key(*key));
        let kinds = self.entries.iter().filter(|(key, _)| served(key));
        let entries: Vec<Entry> = files
            .map(|(_, _, path)| entry(path, EntryKind::File))
            .chain(kinds.map(|((_, _, path), kind)| entry(path, *kind)))
            .collect();
        // It cannot say what a repository or a commit it holds nothing of has.
        ready(if entries.is_empty() {
            Err(RepoReadError::Inaccessible)
        } else {
            Ok(Listing::of_entries(path, entries))
        })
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

/// A project with `repos` repositories, keyed `a`, `b`…, one tracker keyed `issues` naming the
/// mapping `default`, and its two locations at `definitions` and `settings`, each `(repo, path)`.
fn project(repos: &[&str], definitions: (&str, &str), settings: (&str, &str)) -> ProjectRecord {
    project_with_trackers(repos, &[("issues", "default")], definitions, settings)
}

/// A project with `repos` repositories, the tracking trackers `trackers`, each
/// `(tracker_key, mapping)`, the first the decision tracker, and its two locations at
/// `definitions` and `settings`, each `(repo, path)`.
fn project_with_trackers(
    repos: &[&str],
    trackers: &[(&str, &str)],
    definitions: (&str, &str),
    settings: (&str, &str),
) -> ProjectRecord {
    let repositories: String = repos
        .iter()
        .map(|key| format!("  - {{ repo_key: {key}, repo: o/{key}, work_branch: main }}\n"))
        .collect();
    let tracker_entries: String = trackers
        .iter()
        .map(|(key, mapping)| {
            format!("  - {{ tracker_key: {key}, repo: o/t-{key}, mapping: {mapping} }}\n")
        })
        .collect();
    let text = format!(
        "project: p\nrepositories:\n{repositories}trackers:\n{tracker_entries}\
         locations:\n  definitions: {{ repo: {}, ref: main, path: \"{}\" }}\n  settings: {{ repo: {}, ref: main, path: \"{}\" }}\n\
         memories: {{ backend: github-branch, repo: o/s, branch: mem }}\ndecision_tracker: {}\n",
        definitions.0, definitions.1, settings.0, settings.1, trackers[0].0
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

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";
const MAPPING: &str = "kinds:\n  source: labels\n";

/// A reader with every document of `project`: `definitions.yaml` empty, the repository files
/// from `repositories` by key, `settings.yaml` from `settings` and `mappings/default.yaml`.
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
        "mappings/default.yaml",
        MAPPING,
    );
    reader
}

fn tracker(key: &str) -> TrackerKey {
    TrackerKey::new(key).expect("a tracker key")
}

fn mapping_name(name: &str) -> MappingName {
    MappingName::new(name).expect("a mapping name")
}

/// The mapping the tracker keyed `key` names.
fn mapping_of<'a>(config: &'a ProjectConfig, key: &str) -> &'a Document<MappingDocument> {
    config
        .mapping_of(&tracker(key))
        .expect("the tracker's mapping")
}

fn load_mapping(
    reader: &FakeReader,
    project: &ProjectRecord,
    key: &str,
    settings: &str,
) -> Result<Document<MappingDocument>, ProjectConfigError> {
    block_on(load_tracker_mapping(
        reader,
        project,
        &tracker(key),
        &RevId(settings.to_owned()),
    ))
}

fn load(reader: &FakeReader, project: &ProjectRecord) -> Result<ProjectConfig, ProjectConfigError> {
    load_with(reader, project, None)
}

fn load_with(
    reader: &FakeReader,
    project: &ProjectRecord,
    apps: Option<&[(String, AppRole)]>,
) -> Result<ProjectConfig, ProjectConfigError> {
    block_on(load_project_config(reader, project, &pins(), apps))
}

/// The App slug the base config trusts to merge.
const KEEPER_SLUG: &str = "mintswarm-dev-keeper";

/// The pair the plane passes for the base config: its keeper's slug, mapped to `keeper`.
fn keeper_pairs() -> Vec<(String, AppRole)> {
    vec![(KEEPER_SLUG.to_owned(), AppRole::Keeper)]
}

/// Pairs that omit the base config's keeper slug.
fn other_pairs() -> Vec<(String, AppRole)> {
    vec![("other-app".to_owned(), AppRole::Keeper)]
}

fn repo_key(key: &str) -> RepoKey {
    RepoKey::new(key).expect("a repo key")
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
fn a_missing_review_cap_names_settings() {
    let project = one_repo();
    let settings = SETTINGS.replace("  plan-review: { max_rounds: 3 }\n", "");
    assert_ne!(settings, SETTINGS);
    let reader = documents(&project, &[("a", REPOSITORY)], &settings);
    let error = load(&reader, &project).expect_err("a missing review cap is refused");
    let text = error.to_string();
    assert!(text.contains("pipeline.plan-review.max_rounds"), "{text}");
    assert!(text.contains("settings.yaml"), "{text}");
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
        mapping_of(&config, "issues").source(),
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
        mapping_of(&config, "issues").source(),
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
        (mapping_of(&config, "issues").source(), MAPPING),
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
fn stage_files_are_read_at_the_definitions_commit() {
    let project = one_repo();
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "pipelines/agents/plan.md",
        "# Plan\n",
    );
    // The same file at the settings commit is never read.
    reader.put(
        project.definitions(),
        SETTINGS_PIN,
        "pipelines/agents/review.md",
        "# Review\n",
    );
    let config = load(&reader, &project).expect("the documents load");
    let names: Vec<&str> = config.files().iter().map(|file| file.name).collect();
    let expected: Vec<&str> = SINGLE_FILES.into_iter().chain(STAGE_FILES).collect();
    assert_eq!(names, expected);
    for name in STAGE_FILES {
        assert_eq!(reader.reads_of(&format!(".mintswarm/{name}")), 1, "{name}");
    }
    let plan = config
        .file("pipelines/agents/plan.md")
        .expect("pipelines/agents/plan.md is listed");
    assert_eq!(
        plan.path,
        RepoPath(b".mintswarm/pipelines/agents/plan.md".to_vec())
    );
    let entry = plan
        .entry
        .as_ref()
        .expect("pipelines/agents/plan.md is present");
    assert_eq!(entry.bytes, b"# Plan\n");
    assert_eq!(entry.source.kind, LocationKind::Definitions);
    assert_eq!(entry.source.commit.0, DEFINITIONS_PIN);
    assert_eq!(entry.source.sha256, sha256_hex(b"# Plan\n"));
    let review = config
        .file("pipelines/agents/review.md")
        .expect("pipelines/agents/review.md is listed");
    assert!(review.entry.is_none());
}

#[test]
fn stage_capabilities_names_the_file_of_an_unknown_capability() {
    let project = project(&["a"], ("o/a", "factory"), ("o/s", ""));
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "pipelines/agents/plan.md",
        "---\nname: plan\ndescription: d\ncapabilities: [read, fly]\ntier: strong\n---\n# Plan\n",
    );
    let config = load(&reader, &project).expect("the documents load");
    let error = stage_capabilities(|name| {
        let file = config.file(name)?;
        let path = String::from_utf8_lossy(&file.path.0).into_owned();
        Some((path, file.entry.as_ref()?.bytes.as_slice()))
    })
    .expect_err("an unknown capability is refused");
    assert!(
        matches!(
            &error.error,
            StageDefinitionError::UnknownCapabilities(names) if names == &["fly"]
        ),
        "{error}"
    );
    assert_eq!(
        error.to_string(),
        "factory/pipelines/agents/plan.md: unknown capabilities: fly"
    );
}

#[test]
fn an_absent_stage_file_is_a_single_file_without_entry() {
    let project = one_repo();
    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let config = load(&reader, &project).expect("the documents load");
    for name in STAGE_FILES {
        let file = config.file(name).expect("every stage file is listed");
        assert!(file.entry.is_none(), "{name}");
        assert_eq!(
            file.path,
            RepoPath(format!(".mintswarm/{name}").into_bytes()),
            "{name}"
        );
    }
    let stages = config.file(STAGES_FILE).expect("stages.md is listed");
    assert_eq!(stages.path, RepoPath(b".mintswarm/stages.md".to_vec()));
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
    let parts = split(&Value::Object(with_null), None).expect("the config splits");
    for kind in DocumentKind::ALL {
        assert!(
            parts
                .document(kind)
                .is_none_or(|document| document.pointer("/pipeline/analyse").is_none()),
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
    let documents_split = split(&parse_yaml(repository).expect("YAML"), None).expect("it splits");
    assert_eq!(
        documents_split.repository.pointer("/components/api"),
        Some(&Value::Object(Map::new()))
    );
    let settings = format!("{SETTINGS}components:\n  api:\n    reviewers: [someone]\n");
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

/// A reader with the documents `split` builds from the config `file` for `project`, the App
/// pairs `pairs` naming its slugs' roles.
fn split_documents(
    project: &ProjectRecord,
    file: &Value,
    pairs: &[(String, AppRole)],
) -> FakeReader {
    let documents = split(file, Some(pairs)).expect("the config splits");
    let text = |kind| {
        let document = documents
            .document(kind)
            .expect("the split yields the document");
        serde_json::to_string_pretty(&document).expect("JSON")
    };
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
        "mappings/default.yaml",
        &text(DocumentKind::Mapping),
    );
    ordinary.put(
        project.settings(),
        SETTINGS_PIN,
        "trust.yaml",
        &text(DocumentKind::Trust),
    );
    ordinary.put(
        project.settings(),
        SETTINGS_PIN,
        "repository-settings/a.yaml",
        &text(DocumentKind::RepositorySettings),
    );
    ordinary
}

#[test]
fn transitional_config_matches_split_documents() {
    let project = one_repo();
    let pairs = keeper_pairs();
    let a = repo_key("a");

    // Through the transitional path.
    let mut transitional = FakeReader::default();
    transitional.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "config.yaml",
        CONFIG_YAML,
    );
    transitional.put(project.settings(), SETTINGS_PIN, "config.yaml", CONFIG_YAML);
    let from_config = load_with(&transitional, &project, Some(&pairs)).expect("config.yaml loads");

    // Through the documents built from it.
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let ordinary = split_documents(&project, &file, &pairs);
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
        normalise(mapping_of(&from_config, "issues").value()),
        normalise(mapping_of(&from_documents, "issues").value())
    );
    assert_eq!(
        mapping_of(&from_config, "issues").typed(),
        mapping_of(&from_documents, "issues").typed()
    );
    let trust = |config: &ProjectConfig| config.trust().expect("trust.yaml").clone();
    assert_eq!(trust(&from_config).value(), trust(&from_documents).value());
    assert_eq!(trust(&from_config).typed(), trust(&from_documents).typed());
    assert_eq!(from_config.intake_trust(), from_documents.intake_trust());
    let repository_settings = |config: &ProjectConfig| {
        config
            .repository_settings(&a)
            .expect("the repository settings document")
            .clone()
    };
    assert_eq!(
        repository_settings(&from_config).value(),
        repository_settings(&from_documents).value()
    );
    assert_eq!(
        repository_settings(&from_config).typed(),
        repository_settings(&from_documents).typed()
    );
    assert_eq!(from_config.actions(), from_documents.actions());
    assert_eq!(
        from_config.repository_actions(&a),
        from_documents.repository_actions(&a)
    );

    // Nothing is dropped or duplicated, but the keys homed in the project record; the actions,
    // whose slugs become roles, are compared on their own below.
    let mapping = mapping_of(&from_documents, "issues").value().clone();
    let values = [
        (
            DocumentKind::Definitions,
            from_documents.definitions().value().clone(),
        ),
        (
            DocumentKind::Repository,
            from_documents.repositories()[0].1.value().clone(),
        ),
        (
            DocumentKind::Settings,
            from_documents.settings().value().clone(),
        ),
        (DocumentKind::Mapping, mapping.clone()),
        (DocumentKind::Trust, trust(&from_documents).value().clone()),
        (
            DocumentKind::RepositorySettings,
            repository_settings(&from_documents).value().clone(),
        ),
    ];
    let mut seen = BTreeSet::new();
    for (kind, value) in &values {
        for path in leaf_paths(value, *kind) {
            assert!(seen.insert(path.clone()), "{path} is in two documents");
        }
    }
    assert!(seen.contains("tracker.kinds"));
    assert!(seen.contains("tracker.ingest"));
    assert!(seen.contains("tracker.actions"));
    assert!(seen.contains("actions"));
    let mut merged = Value::Object(Map::new());
    for (kind, value) in &values {
        let value = match kind {
            DocumentKind::RepositorySettings => continue,
            DocumentKind::Mapping | DocumentKind::Trust => {
                Value::Object(Map::from_iter([("tracker".to_owned(), value.clone())]))
            }
            DocumentKind::Settings => {
                let mut settings = normalise(value);
                if let Value::Object(map) = &mut settings {
                    map.remove("actions");
                }
                settings
            }
            _ => normalise(value),
        };
        deep_merge(&mut merged, &value);
    }
    let mut expected = normalise(&file);
    let legacy_actions = expected
        .pointer_mut("/tracker")
        .and_then(Value::as_object_mut)
        .and_then(|tracker| tracker.remove("actions"))
        .expect("config.yaml has tracker.actions");
    for path in RECORD_HOMES {
        let keys: Vec<&str> = path.split('.').collect();
        let (last, parents) = keys.split_last().expect("a key path");
        let parent = parents
            .iter()
            .try_fold(&mut expected, |value, key| value.get_mut(*key))
            .and_then(Value::as_object_mut)
            .expect("the record key's parent");
        assert!(parent.remove(*last).is_some(), "{path} is in config.yaml");
    }
    assert_eq!(merged, expected);

    // Each legacy row is in its action's home, with its App slugs as roles.
    let project_actions = from_documents
        .settings()
        .value()
        .get("actions")
        .expect("settings.yaml actions");
    let repository_actions = repository_settings(&from_documents)
        .value()
        .get("actions")
        .cloned()
        .expect("the repository settings actions");
    for action in Action::ALL {
        let name = action.as_str();
        let mut row = legacy_actions.get(name).cloned().expect("a legacy row");
        if action == Action::Merge {
            assert_eq!(row["apps"], json!([KEEPER_SLUG]));
            row["apps"] = json!(["keeper"]);
        }
        let (home, other) = match action.home() {
            DocumentKind::Settings => (project_actions, &repository_actions),
            _ => (&repository_actions, project_actions),
        };
        assert_eq!(home.get(name), Some(&row), "{name}");
        assert_eq!(other.get(name), None, "{name}");
    }
}

/// A reader with `definitions.yaml`, the repository file `a` and `settings.yaml` of `project`,
/// and the mappings `mappings`, each `(name, text)`, at the settings pin.
fn with_mappings(project: &ProjectRecord, mappings: &[(&str, &str)]) -> FakeReader {
    let mut reader = documents(project, &[("a", REPOSITORY)], SETTINGS);
    reader
        .files
        .retain(|(_, _, path), _| !path.starts_with("mappings/"));
    for (name, text) in mappings {
        reader.put(
            project.settings(),
            SETTINGS_PIN,
            &format!("mappings/{name}.yaml"),
            text,
        );
    }
    reader
}

#[test]
fn shared_mapping_is_read_once() {
    let project = project_with_trackers(
        &["a"],
        &[("one", "default"), ("two", "default"), ("three", "other")],
        ("o/a", ".mintswarm"),
        ("o/s", ""),
    );
    let other = "kinds:\n  source: issue_types\n";
    let reader = with_mappings(&project, &[("default", MAPPING), ("other", other)]);
    let config = load(&reader, &project).expect("the documents load");
    let expected = parse_yaml(MAPPING).expect("YAML");
    for key in ["one", "two"] {
        let mapping = mapping_of(&config, key);
        assert_eq!(mapping.value(), &expected, "{key}");
        assert_eq!(mapping.source().name, "mappings/default.yaml", "{key}");
    }
    assert_eq!(reader.reads_of("mappings/default.yaml"), 1);
    assert_eq!(reader.reads_of("mappings/other.yaml"), 1);
    let names: Vec<&str> = config
        .mappings()
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["default", "other"]);
}

#[test]
fn trackers_naming_different_mappings_get_their_own() {
    let project = project_with_trackers(
        &["a"],
        &[("one", "a"), ("two", "b")],
        ("o/a", ".mintswarm"),
        ("o/s", ""),
    );
    let a = "kinds:\n  source: labels\n";
    let b = "kinds:\n  source: issue_types\n";
    let reader = with_mappings(&project, &[("a", a), ("b", b)]);
    let config = load(&reader, &project).expect("the documents load");
    for (key, name, text) in [("one", "a", a), ("two", "b", b)] {
        let mapping = mapping_of(&config, key);
        assert_eq!(mapping.value(), &parse_yaml(text).expect("YAML"), "{key}");
        assert_eq!(mapping.source().name, format!("mappings/{name}.yaml"));
        assert_eq!(
            config.mapping(&mapping_name(name)).map(Document::value),
            Some(mapping.value())
        );
    }
}

#[test]
fn mapping_refuses_keys_homed_elsewhere() {
    let project = one_repo();

    let reader = with_mappings(&project, &[("default", "kind: github\n")]);
    let error = load(&reader, &project).expect_err("kind is refused");
    assert_eq!(
        error,
        ProjectConfigError::InRecord {
            document: "mappings/default.yaml".to_owned(),
            key: "kind".to_owned(),
        }
    );
    assert!(error.to_string().contains("the project record"), "{error}");

    for (text, key, expected_home) in [
        ("ingest:\n  match: any\n", "ingest", DocumentKind::Trust),
        ("actions: {}\n", "actions", DocumentKind::RepositorySettings),
    ] {
        let reader = with_mappings(&project, &[("default", text)]);
        let error = load(&reader, &project).expect_err("a misplaced key is refused");
        let ProjectConfigError::Misplaced {
            document,
            key: found_key,
            home,
            home_key,
            ..
        } = &error
        else {
            panic!("not Misplaced: {error}");
        };
        assert_eq!(document, "mappings/default.yaml");
        assert_eq!(found_key, key);
        assert_eq!(*home, expected_home);
        assert_eq!(home_key, key);
        let message = error.to_string();
        assert!(
            message.contains(&format!("its home is {expected_home}")),
            "{message}"
        );
        assert!(message.ends_with(&format!("as {key}")), "{message}");
    }

    for (text, home, home_key) in [
        ("kinds:\n  source: labels\n", DocumentKind::Mapping, "kinds"),
        ("ingest:\n  match: any\n", DocumentKind::Trust, "ingest"),
    ] {
        let settings = format!("{SETTINGS}{text}");
        let reader = documents(&project, &[("a", REPOSITORY)], &settings);
        let error = load(&reader, &project).expect_err("a misplaced key is refused");
        let ProjectConfigError::Misplaced {
            document,
            key,
            home: found_home,
            home_key: found_home_key,
            ..
        } = &error
        else {
            panic!("not Misplaced: {error}");
        };
        assert_eq!(document, "settings.yaml");
        assert_eq!(Some(key.as_str()), text.split(':').next());
        assert_eq!(*found_home, home);
        assert_eq!(found_home_key, home_key);
        let message = error.to_string();
        assert!(message.contains(&home.to_string()), "{message}");
        assert!(message.ends_with(&format!("as {home_key}")), "{message}");
    }
}

#[test]
fn empty_mapping_loads() {
    let project = one_repo();
    // An empty mapping and a null document; a file with no YAML document is refused for every
    // document alike.
    for text in ["{}\n", "~\n"] {
        let reader = with_mappings(&project, &[("default", text)]);
        let config = load(&reader, &project).expect("an empty mapping loads");
        assert_eq!(
            mapping_of(&config, "issues").typed(),
            &MappingDocument::default()
        );
    }
}

#[test]
fn pinned_settings_commit_gives_its_mapping() {
    let project = one_repo();
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let pinned = "kinds:\n  source: issue_types\n";
    reader.put(
        project.settings(),
        PINNED_SETTINGS,
        "settings.yaml",
        SETTINGS,
    );
    reader.put(
        project.settings(),
        PINNED_SETTINGS,
        "mappings/default.yaml",
        pinned,
    );
    for (commit, text) in [(SETTINGS_PIN, MAPPING), (PINNED_SETTINGS, pinned)] {
        let pins = Pins {
            definitions: RevId(DEFINITIONS_PIN.to_owned()),
            settings: RevId(commit.to_owned()),
        };
        let config = block_on(load_project_config(&reader, &project, &pins, None))
            .expect("the documents load");
        let expected = parse_yaml(text).expect("YAML");
        let mapping = mapping_of(&config, "issues");
        assert_eq!(mapping.value(), &expected, "{commit}");
        assert_eq!(mapping.source().commit.0, commit);
        let alone = load_mapping(&reader, &project, "issues", commit).expect("the mapping loads");
        assert_eq!(alone.value(), &expected, "{commit}");
        assert_eq!(alone.source().commit.0, commit);
    }
}

/// Asserts `error` is a missing mapping `mapping` named by `tracker`, naming both.
fn assert_missing_mapping(error: &ProjectConfigError, tracker_key: &str, mapping: &str) {
    let ProjectConfigError::MissingMapping {
        tracker: found_tracker,
        mapping: found_mapping,
        path,
    } = error
    else {
        panic!("not MissingMapping: {error}");
    };
    assert_eq!(found_tracker, &tracker(tracker_key));
    assert_eq!(found_mapping, &mapping_name(mapping));
    assert_eq!(path, &format!("mappings/{mapping}.yaml"));
    let text = error.to_string();
    assert!(text.contains(&format!("tracker {tracker_key} ")), "{text}");
    assert!(text.contains(&format!("mapping {mapping},")), "{text}");
}

#[test]
fn missing_mapping_names_tracker_and_mapping() {
    // A document set.
    let project = project_with_trackers(
        &["a"],
        &[("one", "default"), ("two", "other"), ("three", "other")],
        ("o/a", ".mintswarm"),
        ("o/s", ""),
    );
    let reader = with_mappings(&project, &[("default", MAPPING)]);
    let error = load(&reader, &project).expect_err("a missing mapping is refused");
    assert_missing_mapping(&error, "two", "other");

    // The transitional split, which yields the mapping default only.
    let project = project_with_trackers(
        &["a"],
        &[("issues", "other")],
        ("o/a", ".mintswarm"),
        ("o/s", ""),
    );
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader
        .files
        .retain(|(repository, _, _), _| repository != "o/s");
    reader.put(project.settings(), SETTINGS_PIN, "config.yaml", CONFIG_YAML);
    let error = load(&reader, &project).expect_err("a missing mapping is refused");
    assert_missing_mapping(&error, "issues", "other");
    let error = load_mapping(&reader, &project, "issues", SETTINGS_PIN)
        .expect_err("a missing mapping is refused");
    assert_missing_mapping(&error, "issues", "other");
}

/// The seven mapping sections.
const SECTIONS: [&str; 7] = [
    "kinds",
    "components",
    "state",
    "plan_verdict",
    "decomp_verdict",
    "short_title",
    "fields",
];

/// A reader holding the conformance `config.yaml` alone at both locations of `project`.
fn config_only(project: &ProjectRecord) -> FakeReader {
    let mut reader = FakeReader::default();
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "config.yaml",
        CONFIG_YAML,
    );
    reader.put(project.settings(), SETTINGS_PIN, "config.yaml", CONFIG_YAML);
    reader
}

#[test]
fn transitional_split_yields_default_mapping() {
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let tracker_block = file
        .get("tracker")
        .and_then(Value::as_object)
        .expect("a tracker block");
    let expected: Map<String, Value> = SECTIONS
        .iter()
        .map(|key| {
            let value = tracker_block.get(*key).expect("the section is set");
            ((*key).to_owned(), value.clone())
        })
        .collect();
    let expected = Value::Object(expected);

    assert_eq!(
        split(&file, None).expect("the config splits").mapping,
        expected
    );

    let project = one_repo();
    let config = load(&config_only(&project), &project).expect("config.yaml loads");
    let mapping = mapping_of(&config, "issues");
    assert_eq!(mapping.value(), &expected);
    assert_eq!(mapping.source().name, "mappings/default.yaml");
    assert_eq!(mapping.source().path, RepoPath(b"config.yaml".to_vec()));
    assert_eq!(
        config.mappings().len(),
        1,
        "the split yields one mapping, default"
    );
    assert_eq!(config.mappings()[0].0, mapping_name("default"));
}

/// A state block's location keys in labels mode.
const STATE_LOCATION: &str = "state:\n  source: labels\n  label: \"s:{option}\"\n  status: off\n";

#[test]
fn mapping_state_takes_either_form() {
    let project = one_repo();
    let options: String = REQUIRED_OPTIONS
        .iter()
        .map(|name| format!("    - {{ name: {name} }}\n"))
        .collect();
    let flat = format!("{STATE_LOCATION}  options:\n{options}");
    let sectioned = format!(
        "{STATE_LOCATION}  states:\n    queued: {{ option: waiting, status: Todo }}\n  extra:\n    - {{ name: plan approved }}\n"
    );
    for text in [&flat, &sectioned] {
        let reader = with_mappings(&project, &[("default", text)]);
        load(&reader, &project).expect("the state form loads");
    }

    for (text, path, words) in [
        (
            format!("{sectioned}  options:\n{options}"),
            "state",
            "both forms",
        ),
        (
            format!("{sectioned}  bogus: 1\n"),
            "state.bogus",
            "unknown key",
        ),
    ] {
        let reader = with_mappings(&project, &[("default", &text)]);
        let error = load(&reader, &project).expect_err("the state block is refused");
        let ProjectConfigError::Document { document, error } = &error else {
            panic!("not Document: {error}");
        };
        assert_eq!(document, "mappings/default.yaml");
        assert_eq!(error.path(), path);
        assert!(error.message().contains(words), "{error}");
    }
}

#[test]
fn bad_mapping_section_names_the_mapping() {
    let project = one_repo();
    let reader = with_mappings(&project, &[("default", "kinds:\n  source: nonsense\n")]);
    let error = load(&reader, &project).expect_err("a bad section is refused");
    let ProjectConfigError::Document { document, error } = &error else {
        panic!("not Document: {error}");
    };
    assert_eq!(document, "mappings/default.yaml");
    assert_eq!(error.path(), "kinds.source");
}

#[test]
fn mapping_kinds_read_goal_and_idea() {
    let project = one_repo();
    let reader = with_mappings(
        &project,
        &[(
            "default",
            "kinds:\n  source: labels\n  goal: { label: \"kind:goal\" }\n  idea: { label: \"kind:idea\" }\n",
        )],
    );
    let config = load(&reader, &project).expect("the documents load");
    let mapping = TrackerMapping::from_document(mapping_of(&config, "issues").typed())
        .expect("the mapping's sections check");
    let kinds = mapping.kinds().expect("the mapping has kinds");
    assert_eq!(kinds.goal(), Some("kind:goal"));
    assert_eq!(kinds.idea(), Some("kind:idea"));
}

#[test]
fn tracker_mapping_from_config_yaml() {
    let project = one_repo();
    let reader = config_only(&project);
    let config = load(&reader, &project).expect("config.yaml loads");
    let alone = load_mapping(&reader, &project, "issues", SETTINGS_PIN).expect("the mapping loads");
    let mapping = mapping_of(&config, "issues");
    assert_eq!(alone.value(), mapping.value());
    assert_eq!(alone.typed(), mapping.typed());
    assert_eq!(alone.source(), mapping.source());
}

#[test]
fn tracker_mapping_missing_names_tracker_and_mapping() {
    let project = project_with_trackers(
        &["a"],
        &[("issues", "absent")],
        ("o/a", ".mintswarm"),
        ("o/s", ""),
    );
    let reader = with_mappings(&project, &[("default", MAPPING)]);
    let error = load_mapping(&reader, &project, "issues", SETTINGS_PIN)
        .expect_err("a missing mapping is refused");
    assert_missing_mapping(&error, "issues", "absent");
}

#[test]
fn tracker_mapping_unknown_tracker() {
    let project = one_repo();
    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let error = load_mapping(&reader, &project, "elsewhere", SETTINGS_PIN)
        .expect_err("an unknown tracker is refused");
    assert_eq!(
        error,
        ProjectConfigError::UnknownTracker {
            tracker: tracker("elsewhere"),
        }
    );
    assert!(error.to_string().contains("elsewhere"), "{error}");
}

#[test]
fn entry_points_agree_without_settings() {
    let project = one_repo();
    let mut reader = config_only(&project);
    reader.put(
        project.settings(),
        SETTINGS_PIN,
        "mappings/default.yaml",
        MAPPING,
    );
    let config = load(&reader, &project).expect("config.yaml loads");
    let alone = load_mapping(&reader, &project, "issues", SETTINGS_PIN).expect("the mapping loads");
    let mapping = mapping_of(&config, "issues");
    assert_eq!(alone.value(), mapping.value());
    assert_eq!(alone.source(), mapping.source());
    assert_eq!(alone.source().path, RepoPath(b"config.yaml".to_vec()));
    assert_ne!(alone.value(), &parse_yaml(MAPPING).expect("YAML"));
}

/// A reader with every document of `one_repo`, plus `extra` at the settings pin, each
/// `(name, text)`.
fn with_settings_files(project: &ProjectRecord, extra: &[(&str, &str)]) -> FakeReader {
    let mut reader = documents(project, &[("a", REPOSITORY)], SETTINGS);
    for (name, text) in extra {
        reader.put(project.settings(), SETTINGS_PIN, name, text);
    }
    reader
}

/// `error` as a `Document` error: its document, path and message.
fn document_error(error: &ProjectConfigError) -> (&str, &str, &str) {
    let ProjectConfigError::Document { document, error } = error else {
        panic!("not Document: {error}");
    };
    (document, error.path(), error.message())
}

#[test]
fn trust_permission_is_checked_and_defaults_to_write() {
    let project = one_repo();
    for value in ["read", "triage", "owner", "3", "~"] {
        let trust = format!("ingest:\n  trusted:\n    permission: {value}\n");
        let reader = with_settings_files(&project, &[("trust.yaml", &trust)]);
        let error = load(&reader, &project).expect_err("the permission is refused");
        let (document, path, message) = document_error(&error);
        assert_eq!(document, "trust.yaml", "{value}");
        assert_eq!(path, "ingest.trusted.permission", "{value}");
        assert!(
            message.starts_with("must be one of write, maintain, admin, none, not "),
            "{message}"
        );
    }

    for (name, permission) in [
        ("write", TrustPermission::Write),
        ("maintain", TrustPermission::Maintain),
        ("admin", TrustPermission::Admin),
        ("none", TrustPermission::Off),
    ] {
        let trust = format!("ingest:\n  trusted:\n    permission: {name}\n");
        let reader = with_settings_files(&project, &[("trust.yaml", &trust)]);
        let config = load(&reader, &project).expect("the permission loads");
        assert_eq!(config.intake_trust().permission, permission, "{name}");
    }

    let trust = "ingest:\n  trusted:\n    labels: [mintswarm]\n    authors: [zmij]\n";
    let reader = with_settings_files(&project, &[("trust.yaml", trust)]);
    let config = load(&reader, &project).expect("trust.yaml loads");
    assert_eq!(config.intake_trust().permission, TrustPermission::Write);
    assert_eq!(config.intake_trust().labels, ["mintswarm"]);
    assert_eq!(
        config.trust().map(|trust| trust.source().name.as_str()),
        Some("trust.yaml")
    );

    // An absent trust.yaml trusts nothing.
    let config = load(&with_settings_files(&project, &[]), &project).expect("the documents load");
    assert!(config.trust().is_none());
    assert_eq!(config.intake_trust(), &IntakeTrust::default());
}

/// A valid row of `action`, naming no App.
fn row_of(action: Action) -> &'static str {
    match action {
        Action::ApprovePlan | Action::ApproveDesign | Action::ApproveDecomposition => {
            "{ people: issue_owner, apps: [] }"
        }
        Action::ApprovePr => "{ people: codeowners, apps: [] }",
        Action::Merge => "{ people: none, apps: [] }",
    }
}

/// The document an actions block of `kind` is read from, and the reader holding `block` there.
fn actions_reader(
    project: &ProjectRecord,
    kind: DocumentKind,
    block: &str,
) -> (&'static str, FakeReader) {
    let text = format!("actions:\n{block}");
    match kind {
        DocumentKind::Settings => {
            let settings = format!("{SETTINGS}{text}");
            let reader = documents(project, &[("a", REPOSITORY)], &settings);
            ("settings.yaml", reader)
        }
        _ => (
            "repository-settings/a.yaml",
            with_settings_files(project, &[("repository-settings/a.yaml", &text)]),
        ),
    }
}

/// Asserts `error` is `Misplaced` in `document` of kind `found`, at `actions.<name>`, homed in
/// `home`, and that its text names that home.
fn assert_action_misplaced(
    error: &ProjectConfigError,
    document: &str,
    found: DocumentKind,
    name: &str,
    home: DocumentKind,
) {
    let key = format!("actions.{name}");
    assert_eq!(
        error,
        &ProjectConfigError::Misplaced {
            document: document.to_owned(),
            found,
            key: key.clone(),
            home,
            home_key: key.clone(),
        }
    );
    let text = error.to_string();
    assert!(text.contains(&format!("its home is {home}")), "{text}");
    assert!(text.ends_with(&format!(", as {key}")), "{text}");
}

#[test]
fn action_in_the_wrong_document_names_its_home() {
    let project = one_repo();
    for action in Action::ALL {
        let found = match action.home() {
            DocumentKind::Settings => DocumentKind::RepositorySettings,
            _ => DocumentKind::Settings,
        };
        let name = action.as_str();
        let (document, reader) =
            actions_reader(&project, found, &format!("  {name}: {}\n", row_of(action)));
        let error = load(&reader, &project).expect_err("the action is refused");
        assert_action_misplaced(&error, document, found, name, action.home());
    }
}

#[test]
fn mixed_actions_block_names_the_first_misplaced_home() {
    let project = one_repo();
    // In settings.yaml, the project rows pass and the first misplaced row in key order, the
    // order of the action names, names its home. The block is written in that order.
    let block: String = [
        Action::ApproveDecomposition,
        Action::ApproveDesign,
        Action::ApprovePlan,
        Action::ApprovePr,
        Action::Merge,
    ]
    .iter()
    .map(|action| format!("  {}: {}\n", action.as_str(), row_of(*action)))
    .collect();
    let (document, reader) = actions_reader(&project, DocumentKind::Settings, &block);
    let error = load(&reader, &project).expect_err("a mixed block is refused");
    assert_action_misplaced(
        &error,
        document,
        DocumentKind::Settings,
        "approve_pr",
        DocumentKind::RepositorySettings,
    );

    let (document, reader) = actions_reader(&project, DocumentKind::RepositorySettings, &block);
    let error = load(&reader, &project).expect_err("a mixed block is refused");
    assert_action_misplaced(
        &error,
        document,
        DocumentKind::RepositorySettings,
        "approve_decomposition",
        DocumentKind::Settings,
    );
}

#[test]
fn actions_name_app_roles_not_slugs() {
    let project = one_repo();
    let not_a_role = "is not an App role: one of bee, keeper, sign-in";
    let only_merge = "only merge may name an App, and only keeper";
    for kind in [DocumentKind::Settings, DocumentKind::RepositorySettings] {
        for action in Action::ALL
            .into_iter()
            .filter(|action| action.home() == kind)
        {
            let name = action.as_str();
            let people = match action {
                Action::ApprovePr => "codeowners",
                Action::Merge => "none",
                _ => "issue_owner",
            };
            let mut refused = vec![
                (format!("[{KEEPER_SLUG}]"), not_a_role, "apps"),
                ("[bee]".to_owned(), only_merge, "apps"),
                ("[sign-in]".to_owned(), only_merge, "apps"),
                ("[keeper, keeper]".to_owned(), "is listed twice", "apps"),
            ];
            if action != Action::Merge {
                refused.push(("[keeper]".to_owned(), only_merge, "apps"));
            }
            for (apps, words, key) in refused {
                let block = format!("  {name}: {{ people: {people}, apps: {apps} }}\n");
                let (document, reader) = actions_reader(&project, kind, &block);
                let error = load(&reader, &project).expect_err("the apps are refused");
                let (found, path, message) = document_error(&error);
                assert_eq!(found, document, "{name} {apps}");
                assert_eq!(path, format!("actions.{name}.{key}"), "{name} {apps}");
                assert!(message.contains(words), "{name} {apps}: {message}");
            }

            let block = format!("  {name}: {{ apps: [] }}\n");
            let (_, reader) = actions_reader(&project, kind, &block);
            let error = load(&reader, &project).expect_err("people is required");
            let (_, path, message) = document_error(&error);
            assert_eq!(path, format!("actions.{name}.people"));
            assert_eq!(message, "is missing");
        }
    }

    let block = "  merge: { people: none, apps: [keeper] }\n";
    let (_, reader) = actions_reader(&project, DocumentKind::RepositorySettings, block);
    let config = load(&reader, &project).expect("merge may name keeper");
    let table = config
        .repository_actions(&repo_key("a"))
        .expect("mapped actions")
        .expect("repository a");
    assert_eq!(table.get(Action::Merge).apps, [AppRole::Keeper]);
    assert_eq!(table.get(Action::ApprovePr), &Default::default());
}

#[test]
fn actions_are_never_read_from_the_repository_file() {
    let project = one_repo();
    let merge = "{ people: none, apps: [keeper] }";
    for (text, key) in [
        (format!("actions:\n  merge: {merge}\n"), "actions.merge"),
        (
            format!("tracker:\n  actions:\n    merge: {merge}\n"),
            "tracker.actions.merge",
        ),
    ] {
        let repository = format!("{REPOSITORY}{text}");
        let reader = documents(&project, &[("a", &repository)], SETTINGS);
        let error = load(&reader, &project).expect_err("actions in the repository file");
        let ProjectConfigError::Misplaced {
            document,
            found,
            key: found_key,
            home,
            home_key,
        } = &error
        else {
            panic!("not Misplaced: {error}");
        };
        assert_eq!(document, "repositories/a.yaml");
        assert_eq!(*found, DocumentKind::Repository);
        assert_eq!(found_key, key);
        assert_eq!(*home, DocumentKind::RepositorySettings);
        assert_eq!(home_key, "actions.merge");
    }

    let text = format!("actions:\n  merge: {merge}\n");
    let reader = with_settings_files(&project, &[("repository-settings/a.yaml", &text)]);
    let config = load(&reader, &project).expect("the documents load");
    let a = repo_key("a");
    let table = config
        .repository_actions(&a)
        .expect("mapped actions")
        .expect("repository a");
    assert_eq!(table.get(Action::Merge).apps, [AppRole::Keeper]);
    assert_eq!(reader.reads_of("repository-settings/a.yaml"), 1);
    let document = config.repository_settings(&a).expect("the document");
    assert_eq!(document.source().name, "repository-settings/a.yaml");
    assert_eq!(document.source().kind, LocationKind::Settings);
    assert_eq!(
        config
            .repository(&a)
            .map(|file| file.source().name.as_str()),
        Some("repositories/a.yaml")
    );

    // Absent, the document trusts no one; an unknown repository has no actions.
    let config = load(&with_settings_files(&project, &[]), &project).expect("the documents load");
    assert_eq!(
        config.repository_actions(&a),
        Ok(Some(&RoleActionTable::default()))
    );
    assert!(config.repository_settings(&a).is_none());
    assert_eq!(config.repository_actions(&repo_key("b")), Ok(None));
    assert_eq!(config.actions(), Ok(&RoleActionTable::default()));
}

#[test]
fn base_config_keeps_its_slugs() {
    let config = load_repo_config(CONFIG_YAML).expect("the base config loads");
    assert_eq!(config.actions().get(Action::Merge).apps, [KEEPER_SLUG]);
    let project = one_repo();
    load(&config_only(&project), &project).expect("config.yaml loads without pairs");
}

#[test]
fn transitional_split_maps_slugs_to_roles() {
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let pairs = keeper_pairs();
    let documents = split(&file, Some(&pairs)).expect("the config splits");
    let repository_settings = documents
        .document(DocumentKind::RepositorySettings)
        .expect("mapped actions");
    assert_eq!(
        repository_settings.pointer("/actions/merge/apps"),
        Some(&json!(["keeper"]))
    );
    let settings = documents
        .document(DocumentKind::Settings)
        .expect("settings.yaml");
    assert_eq!(
        settings.pointer("/actions/approve_plan/people"),
        Some(&json!("issue_owner"))
    );
    assert!(settings.pointer("/actions/merge").is_none());

    let project = one_repo();
    let config = load_with(&config_only(&project), &project, Some(&pairs)).expect("it loads");
    let table = config
        .repository_actions(&repo_key("a"))
        .expect("mapped actions")
        .expect("repository a");
    assert_eq!(table.get(Action::Merge).apps, [AppRole::Keeper]);
    assert_eq!(table.get(Action::ApprovePr).people, People::Codeowners);
    let actions = config.actions().expect("mapped actions");
    assert_eq!(actions.get(Action::ApprovePlan).people, People::IssueOwner);
    assert_eq!(actions.get(Action::Merge), &Default::default());

    let other = other_pairs();
    assert_eq!(
        split(&file, Some(&other)),
        Err(HomeError::UnmappedApp {
            slug: KEEPER_SLUG.to_owned()
        })
    );
    let error =
        load_with(&config_only(&project), &project, Some(&other)).expect_err("an unmapped slug");
    assert_eq!(
        error,
        ProjectConfigError::UnmappedApp {
            document: "config.yaml".to_owned(),
            slug: KEEPER_SLUG.to_owned(),
        }
    );
    assert!(error.to_string().contains(KEEPER_SLUG), "{error}");
}

#[test]
fn transitional_split_without_pairs_leaves_actions_unmapped() {
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let pairs = keeper_pairs();
    let without = split(&file, None).expect("the config splits");
    let with = split(&file, Some(&pairs)).expect("the config splits");
    assert_eq!(without.definitions, with.definitions);
    assert_eq!(without.repository, with.repository);
    assert_eq!(without.settings, with.settings);
    assert_eq!(without.mapping, with.mapping);
    assert_eq!(without.trust, with.trust);
    assert!(without.settings.get("actions").is_none());
    assert_eq!(
        without.document(DocumentKind::Settings),
        Some(without.settings.clone())
    );
    assert_eq!(without.document(DocumentKind::RepositorySettings), None);
    assert_eq!(
        without.actions,
        Err(UnmappedApp {
            slug: KEEPER_SLUG.to_owned()
        })
    );

    let project = one_repo();
    let config = load(&config_only(&project), &project).expect("config.yaml loads");
    let unmapped = ProjectConfigError::UnmappedApp {
        document: "config.yaml".to_owned(),
        slug: KEEPER_SLUG.to_owned(),
    };
    assert_eq!(config.actions(), Err(unmapped.clone()));
    assert_eq!(config.repository_actions(&repo_key("a")), Err(unmapped));
    assert!(config.repository_settings(&repo_key("a")).is_none());
    assert!(config.trust().is_some());

    // A block that names no slug is mapped without pairs.
    let no_slug = CONFIG_YAML.replace(&format!("[{KEEPER_SLUG}]"), "[]");
    let file = parse_yaml(&no_slug).expect("YAML");
    let documents = split(&file, None).expect("the config splits");
    assert_eq!(
        documents
            .document(DocumentKind::RepositorySettings)
            .and_then(|document| document.pointer("/actions/merge/apps").cloned()),
        Some(json!([]))
    );
}

#[test]
fn definitions_split_ignores_pairs() {
    let project = one_repo();
    let mut reader = documents(&project, &[], SETTINGS);
    reader
        .files
        .retain(|(repository, _, _), _| repository != "o/a");
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "config.yaml",
        CONFIG_YAML,
    );
    let other = other_pairs();
    let config = load_with(&reader, &project, Some(&other)).expect("the definitions split loads");
    assert_eq!(
        config.definitions().source().path,
        RepoPath(b".mintswarm/config.yaml".to_vec())
    );
    assert_eq!(config.actions(), Ok(&RoleActionTable::default()));
}

#[test]
fn malformed_legacy_actions_are_refused() {
    let merge = format!("{{ people: none,        apps: [{KEEPER_SLUG}] }}");
    assert!(CONFIG_YAML.contains(&merge), "the base merge row");
    let project = one_repo();
    for (row, path) in [
        (
            format!("{{ people: nobody, apps: [{KEEPER_SLUG}] }}"),
            "tracker.actions.merge.people",
        ),
        (
            format!("{{ people: none, apps: {KEEPER_SLUG} }}"),
            "tracker.actions.merge.apps",
        ),
    ] {
        let text = CONFIG_YAML.replace(&merge, &row);
        let mut reader = FakeReader::default();
        reader.put(project.definitions(), DEFINITIONS_PIN, "config.yaml", &text);
        reader.put(project.settings(), SETTINGS_PIN, "config.yaml", &text);
        let pairs = keeper_pairs();
        for apps in [None, Some(&pairs[..])] {
            let error = load_with(&reader, &project, apps).expect_err("the row is refused");
            let (document, found_path, _) = document_error(&error);
            assert_eq!(document, "config.yaml", "{row}");
            assert_eq!(found_path, path, "{row}");
            let Err(HomeError::Schema(error)) = split(&parse_yaml(&text).expect("YAML"), apps)
            else {
                panic!("the split does not refuse {row}");
            };
            assert_eq!(error.path(), path);
        }
    }
}

#[test]
fn the_optional_settings_documents_keep_the_path_read_present_or_absent() {
    let project = project(&["a", "b"], ("o/a", ".mintswarm"), ("o/s", "cfg"));
    let web = "components:\n  web:\n    paths: [\"web/**\"]\n";
    let mut reader = documents(&project, &[("a", REPOSITORY), ("b", web)], SETTINGS);
    let settings_text = "actions:\n  merge: { people: none, apps: [] }\n";
    reader.put(
        project.settings(),
        SETTINGS_PIN,
        "repository-settings/b.yaml",
        settings_text,
    );
    let config = load(&reader, &project).expect("the documents load");
    let trust = config.trust_document();
    assert_eq!(trust.name, "trust.yaml");
    assert_eq!(trust.path, RepoPath(b"cfg/trust.yaml".to_vec()));
    assert!(trust.document.is_none());
    let listed: Vec<(&str, &str, Option<&str>)> = config
        .repository_settings_documents()
        .iter()
        .map(|(key, optional)| {
            (
                key.as_str(),
                std::str::from_utf8(&optional.path.0).expect("a UTF-8 path"),
                optional
                    .document
                    .as_ref()
                    .map(|document| document.source().sha256.as_str()),
            )
        })
        .collect();
    let sha256 = sha256_hex(settings_text.as_bytes());
    assert_eq!(
        listed,
        [
            ("a", "cfg/repository-settings/a.yaml", None),
            ("b", "cfg/repository-settings/b.yaml", Some(sha256.as_str())),
        ]
    );
}

/// A purpose-built `config.yaml` whose view must equal it: `tracker.kind` is the record's, the
/// tracker block holds mapping keys and neither intake trust nor actions, which the view leaves
/// to `trust.yaml` and the actions blocks, and no fixed-name block is empty.
const VIEW_CONFIG: &str = "tracker:
  kind: github
  kinds:
    source: labels
    plan: { label: plan }
  state:
    source: labels
    label: \"s:{option}\"
    status: off
    options:
      - { name: none }
      - { name: queued }
      - { name: blocked }
      - { name: planning }
      - { name: awaiting approval }
      - { name: implementing }
      - { name: in review }
      - { name: awaiting merge }
      - { name: escalated }
      - { name: done }
      - { name: plan approved }
  short_title:
    source: labels
    label: \"t:{option}\"
components:
  api:
    paths: [\"api/**\"]
    reviewers: [ada]
pipeline:
  plan:
    agent: { harness: claude }
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
  gates:
    run:
      - name: check
        command: \"true\"
";

/// The config of `text` without `tracker.ingest` and `tracker.actions`, which the split sends to
/// `trust.yaml` and the actions blocks, outside the view.
fn without_trust_and_actions(text: &str) -> RepoConfig {
    let mut value = parse_yaml(text).expect("the config is YAML");
    if let Some(tracker) = value.get_mut("tracker").and_then(Value::as_object_mut) {
        tracker.remove("ingest");
        tracker.remove("actions");
    }
    RepoConfig::from_value(value).expect("the config loads alone")
}

/// The transitional view of `text`, as `config.yaml` alone at both locations of one
/// repository's project whose definitions sit at `o/a` `.mintswarm`: the config of `text`,
/// without intake trust and actions.
fn transitional_view(text: &str) {
    let project = project(&["a"], ("o/a", ".mintswarm"), ("o/a", ".mintswarm"));
    let mut reader = FakeReader::default();
    for commit in [DEFINITIONS_PIN, SETTINGS_PIN] {
        reader.put(project.definitions(), commit, "config.yaml", text);
    }
    let config = load(&reader, &project).expect("config.yaml loads");
    let view = config.view(&repo_key("a")).expect("the repository's view");
    assert_eq!(view.config(), &without_trust_and_actions(text));
    assert_eq!(view.sources().len(), 4);
    for source in view.sources() {
        assert_eq!(source.path, RepoPath(b".mintswarm/config.yaml".to_vec()));
        assert_eq!(source.sha256, sha256_hex(text.as_bytes()));
    }
    let names: Vec<&str> = view
        .sources()
        .iter()
        .map(|source| source.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "definitions.yaml",
            "repositories/a.yaml",
            "settings.yaml",
            "mappings/default.yaml"
        ]
    );
}

#[test]
fn the_transitional_view_is_the_config() {
    transitional_view(VIEW_CONFIG);
    assert_eq!(
        without_trust_and_actions(VIEW_CONFIG),
        load_repo_config(VIEW_CONFIG).expect("the config loads alone")
    );
}

#[test]
fn the_snapshot_view_is_the_snapshot() {
    transitional_view(CONFIG_YAML);
}

#[test]
fn the_view_takes_a_flat_state_and_leaves_a_section_state_out() {
    let project = one_repo();
    let options: String = REQUIRED_OPTIONS
        .iter()
        .map(|name| format!("    - {{ name: {name} }}\n"))
        .collect();
    let flat = format!("{STATE_LOCATION}  options:\n{options}");
    let reader = with_mappings(&project, &[("default", &flat)]);
    let config = load(&reader, &project).expect("the documents load");
    let view = config.view(&repo_key("a")).expect("the view");
    let state = view
        .config()
        .state()
        .expect("the flat state is in the view");
    let names: Vec<&str> = state.options.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, REQUIRED_OPTIONS);
    assert_eq!(view.sources()[3].name, "mappings/default.yaml");

    let sectioned = format!("{STATE_LOCATION}  states:\n    queued: {{ option: waiting }}\n");
    let reader = with_mappings(&project, &[("default", &sectioned)]);
    let config = load(&reader, &project).expect("a section-form state loads");
    let view = config.view(&repo_key("a")).expect("the view");
    assert!(view.config().state().is_none());
    assert!(view.config().value()["tracker"].get("state").is_none());
}

#[test]
fn the_view_takes_the_record_kind() {
    let project = one_repo();
    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let config = load(&reader, &project).expect("the documents load");
    let view = config.view(&repo_key("a")).expect("the view");
    assert_eq!(view.config().value()["tracker"]["kind"], "github");
    assert!(config.view(&repo_key("b")).is_none());
}

#[test]
fn a_repository_takes_its_own_tracker_else_the_decision_tracker() {
    let text = "project: p
repositories:
  - { repo_key: a, repo: o/a, work_branch: main }
  - { repo_key: b, repo: o/b, work_branch: main }
trackers:
  - { tracker_key: issues, repo: o/t, mapping: default }
  - { tracker_key: own, repo: O/A, mapping: own }
locations:
  definitions: { repo: o/a, ref: main, path: .mintswarm }
  settings: { repo: o/s, ref: main, path: \"\" }
memories: { backend: github-branch, repo: o/s, branch: mem }
decision_tracker: issues
";
    let project = load_project_setup(text)
        .expect("a valid setup")
        .into_record()
        .expect("a settings location");
    let mut reader = documents(
        &project,
        &[("a", REPOSITORY), ("b", "components:\n  web: {}\n")],
        SETTINGS,
    );
    reader.put(
        project.settings(),
        SETTINGS_PIN,
        "mappings/own.yaml",
        "kinds:\n  source: issue_types\n",
    );
    let config = load(&reader, &project).expect("the documents load");
    let source_of = |key: &str| {
        let view = config.view(&repo_key(key)).expect("the view");
        (
            view.config().value()["tracker"]["kinds"]["source"].clone(),
            view.sources()[3].name.clone(),
        )
    };
    assert_eq!(
        source_of("a"),
        (Value::from("issue_types"), "mappings/own.yaml".to_owned())
    );
    assert_eq!(
        source_of("b"),
        (Value::from("labels"), "mappings/default.yaml".to_owned())
    );
}

#[test]
fn both_state_forms_give_the_same_options() {
    let flat = parse_yaml(
        "state:
  source: labels
  label: \"s:{option}\"
  status: issue_status
  options:
    - { name: none }
    - { name: waiting, status: Todo }
    - { name: blocked }
    - { name: planning }
    - { name: awaiting approval }
    - { name: implementing, status: In progress }
    - { name: in review }
    - { name: awaiting merge }
    - { name: escalated }
    - { name: done, status: Done }
    - { name: queued }
",
    )
    .expect("YAML");
    let sectioned = parse_yaml(
        "state:
  source: labels
  label: \"s:{option}\"
  status: issue_status
  states:
    implementing: { status: In progress }
    done: { status: Done }
    queued: { option: waiting, status: Todo }
  extra:
    - { name: queued }
",
    )
    .expect("YAML");
    let typed = |value: Value| {
        let document: MappingDocument = serde_json::from_value(value).expect("a mapping");
        TrackerMapping::from_document(&document).expect("the mapping is typed")
    };
    let flat = typed(flat);
    let sectioned = typed(sectioned);
    let (flat, sectioned) = (
        flat.state().expect("a flat state"),
        sectioned.state().expect("a section state"),
    );
    let names = |state: &mintswarm_config::StateSettings| -> BTreeSet<String> {
        state.options.iter().map(|o| o.name.clone()).collect()
    };
    assert_eq!(names(flat), names(sectioned));
    for option in &flat.options {
        assert_eq!(
            sectioned.option(&option.name).map(|o| &o.status),
            Some(&option.status),
            "{}",
            option.name
        );
    }
    assert_eq!(flat.source, sectioned.source);
    assert_eq!(flat.status, sectioned.status);
}

/// The unknown key the formatter-only read leaves unread, under `pipeline`.
const UNKNOWN_BLOCK: &str = "no-such-block";

/// The formatters of `one_repo`'s repository `a`, read by `load_formatters` at the definitions
/// pin.
fn formatters_of(
    reader: &FakeReader,
    project: &ProjectRecord,
) -> Result<Vec<mintswarm_config::Formatter>, ProjectConfigError> {
    block_on(load_formatters(
        reader,
        project,
        &RevId(DEFINITIONS_PIN.to_owned()),
        &repo_key("a"),
    ))
}

/// `value` with `pipeline.no-such-block: { x: 1 }`, as YAML text.
fn with_unknown_block(mut value: Value) -> String {
    value
        .as_object_mut()
        .expect("a mapping")
        .entry("pipeline")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .expect("a pipeline mapping")
        .insert(UNKNOWN_BLOCK.to_owned(), json!({"x": 1}));
    serde_json::to_string_pretty(&value).expect("a JSON value serialises")
}

/// Asserts that `load_formatters` read nothing at the settings location: no settings document
/// by name, and no path outside `.mintswarm/`, where `one_repo` keeps its definitions.
fn assert_settings_unread(reader: &FakeReader) {
    for name in [
        "settings.yaml",
        "trust.yaml",
        "mappings/default.yaml",
        "repository-settings/a.yaml",
    ] {
        assert_eq!(reader.reads_of(name), 0, "{name} was read");
    }
    let reads = reader.reads.lock().expect("the read counts");
    for path in reads.keys() {
        assert!(path.starts_with(".mintswarm/"), "{path} was read");
    }
}

#[test]
fn formatters_of_a_transitional_config_skip_an_unknown_key() {
    let project = one_repo();
    let text = with_unknown_block(parse_yaml(CONFIG_YAML).expect("the config is YAML"));
    let mut reader = FakeReader::default();
    reader.put(project.definitions(), DEFINITIONS_PIN, "config.yaml", &text);
    let expected = load_repo_config(CONFIG_YAML)
        .expect("the snapshot loads")
        .formatters()
        .to_vec();
    assert!(!expected.is_empty());
    assert_eq!(
        formatters_of(&reader, &project).expect("the formatters load"),
        expected
    );
    assert_settings_unread(&reader);
    reader.put(project.settings(), SETTINGS_PIN, "config.yaml", &text);
    let error = load(&reader, &project).expect_err("the full load refuses the unknown key");
    let (document, path, _) = document_error(&error);
    assert_eq!(document, "config.yaml");
    assert_eq!(path, format!("pipeline.{UNKNOWN_BLOCK}"));
}

#[test]
fn formatters_come_from_the_repository_document() {
    let project = one_repo();
    let format = json!({"pipeline": {"gates": {"format": [{
        "name": "upper",
        "command": "upper",
        "paths": ["**/*.fmt"],
        "gate": "no-such-gate",
    }]}}});
    let mut repository = parse_yaml(REPOSITORY).expect("YAML");
    repository
        .as_object_mut()
        .expect("a mapping")
        .extend(format.as_object().expect("a mapping").clone());
    let plain = serde_json::to_string_pretty(&repository).expect("a JSON value serialises");
    let reader = documents(&project, &[("a", &plain)], SETTINGS);
    let formatters = formatters_of(&reader, &project).expect("the formatters load");
    assert_eq!(formatters.len(), 1);
    assert_eq!(formatters[0].name, "upper");
    assert_settings_unread(&reader);

    let unknown = with_unknown_block(repository);
    let reader = documents(&project, &[("a", &unknown)], SETTINGS);
    let formatters = formatters_of(&reader, &project).expect("the unknown key is not read");
    assert_eq!(formatters.len(), 1);
    assert_settings_unread(&reader);
    let error = load(&reader, &project).expect_err("the full load refuses the unknown key");
    let (document, path, _) = document_error(&error);
    assert_eq!(document, "repositories/a.yaml");
    assert_eq!(path, format!("pipeline.{UNKNOWN_BLOCK}"));
}

#[test]
fn formatters_need_the_repository_document_beside_definitions() {
    let project = one_repo();
    let reader = documents(&project, &[], SETTINGS);
    let error = formatters_of(&reader, &project).expect_err("the repository document is missing");
    assert_eq!(
        error,
        ProjectConfigError::Missing {
            document: "repositories/a.yaml".to_owned(),
            kind: LocationKind::Definitions,
            path: ".mintswarm/repositories/a.yaml".to_owned(),
        }
    );
    assert_settings_unread(&reader);
}

#[test]
fn formatters_without_a_definitions_document_are_missing_definitions() {
    let project = one_repo();
    let mut reader = FakeReader::default();
    reader.put(project.settings(), SETTINGS_PIN, "settings.yaml", SETTINGS);
    let error = formatters_of(&reader, &project).expect_err("no definitions document");
    assert_eq!(
        error,
        ProjectConfigError::Missing {
            document: DocumentKind::Definitions.template().to_owned(),
            kind: LocationKind::Definitions,
            path: ".mintswarm/definitions.yaml".to_owned(),
        }
    );
    assert_settings_unread(&reader);
}

#[test]
fn from_config_yields_the_tracker_action_names_of_the_conformance_config() {
    let project = one_repo();
    let mut reader = FakeReader::default();
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "config.yaml",
        CONFIG_YAML,
    );
    reader.put(project.settings(), SETTINGS_PIN, "config.yaml", CONFIG_YAML);
    let config = load_with(&reader, &project, Some(&keeper_pairs())).expect("config.yaml loads");
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let written: BTreeSet<String> = file["tracker"]["actions"]
        .as_object()
        .expect("the config writes tracker.actions")
        .keys()
        .cloned()
        .collect();
    assert!(
        written.contains("approve_pr") && written.contains("merge"),
        "{written:?}"
    );
    assert_eq!(LoadContext::from_config(&config).tracker_actions, written);
}

#[test]
fn load_context_from_config_resolves_the_program_settings() {
    let project = project(&["a", "b", "c"], ("o/a", ".mintswarm"), ("o/s", ""));
    let settings = format!(
        "{SETTINGS}  agent: {{ model: opus }}\n  gates:\n    agent: {{ model: sonnet, effort: low }}\n    summary: agent\n    report: ~\n"
    );
    let a = "components: {}\npipeline:\n  non_production: [\"**/tests/**\"]\n  gates:\n    tests: selftests\n    run_all: [\"Cargo.lock\"]\n";
    let b =
        "components: {}\npipeline:\n  gates:\n    toolchain: [\"cargo --version\"]\n    tests: ~\n";
    let c = "components: {}\npipeline:\n  gates:\n    run: ~\n";
    let reader = documents(&project, &[("a", a), ("b", b), ("c", c)], &settings);
    let config = load(&reader, &project).expect("the documents load");
    let resolved = LoadContext::from_config(&config).resolved;

    let mut expected = ResolvedSettings::default();
    expected.agent = Some(json!({ "model": "opus" }));
    expected.gates = BTreeMap::from([
        (
            "agent".to_owned(),
            json!({ "model": "sonnet", "effort": "low" }),
        ),
        ("summary".to_owned(), json!("agent")),
    ]);
    let mut first = RepositorySettings::default();
    first.non_production = Some(json!(["**/tests/**"]));
    first.gates = BTreeMap::from([
        ("tests".to_owned(), json!("selftests")),
        ("run_all".to_owned(), json!(["Cargo.lock"])),
    ]);
    let mut second = RepositorySettings::default();
    second.gates = BTreeMap::from([("toolchain".to_owned(), json!(["cargo --version"]))]);
    expected.repositories = BTreeMap::from([(repo_key("a"), first), (repo_key("b"), second)]);
    assert_eq!(resolved, expected);
}

#[test]
fn the_program_holds_the_resolved_settings() {
    let project = one_repo();
    let mut reader = FakeReader::default();
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "config.yaml",
        CONFIG_YAML,
    );
    reader.put(project.settings(), SETTINGS_PIN, "config.yaml", CONFIG_YAML);
    let config = load_with(&reader, &project, Some(&keeper_pairs())).expect("config.yaml loads");
    let context = LoadContext::from_config(&config);
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    assert_eq!(
        context.resolved.gates.get("agent"),
        Some(&file["pipeline"]["gates"]["agent"])
    );
    let repository = &context.resolved.repositories[&repo_key("a")];
    assert_eq!(
        repository.non_production.as_ref(),
        Some(&file["pipeline"]["non_production"])
    );
    assert_eq!(
        repository.gates.get("tests"),
        Some(&file["pipeline"]["gates"]["tests"])
    );
    let path = "pipelines/a.yaml".to_owned();
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![(path.clone(), json!({ "version": 1 }))],
            listing: [(path, sha256_hex(b"version: 1\n"))].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    };
    let program = compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert_eq!(program.settings, context.resolved);
}

#[test]
fn a_null_settings_key_compiles_to_the_same_bytes() {
    let project = one_repo();
    let repository = "components: {}\npipeline:\n  gates:\n    tests: selftests\n";
    let compiled: Vec<Vec<u8>> = [
        "",
        "  gates:\n    report: ~\n",
        "  gates:\n    summary: ~\n",
    ]
    .into_iter()
    .map(|extra| {
        let settings = format!("{SETTINGS}{extra}");
        let reader = documents(&project, &[("a", repository)], &settings);
        let config = load(&reader, &project).expect("the documents load");
        let path = "pipelines/a.yaml".to_owned();
        let input = LoadInput {
            project: DocumentSet {
                documents: vec![(path.clone(), json!({ "version": 1 }))],
                listing: [(path, sha256_hex(b"version: 1\n"))].into(),
                contents: Default::default(),
            },
            packs: Vec::new(),
        };
        compile(input, &LoadContext::from_config(&config))
            .unwrap_or_else(|errors| panic!("{errors:#?}"))
            .canonical_bytes()
    })
    .collect();
    assert_eq!(compiled[0], compiled[1]);
    assert_eq!(compiled[0], compiled[2]);
}

const APPROVAL: &str = "approval:\n  plan:\n    mode: judged\n    threshold: 80\n";

#[test]
fn settings_approval_knob_loads_into_the_load_context() {
    let project = one_repo();
    let settings = format!("{SETTINGS}{APPROVAL}");
    let reader = documents(&project, &[("a", REPOSITORY)], &settings);
    let config = load(&reader, &project).expect("an approval knob loads");
    let context = LoadContext::from_config(&config);
    assert_eq!(
        context.settings["approval"]["plan"],
        json!({ "mode": "judged", "threshold": 80 })
    );
    assert_eq!(
        context.settings["pipeline"]["landing"]["mode"],
        json!("human")
    );
}

#[test]
fn settings_memory_knob_reads_typed_from_the_settings_document() {
    let project = one_repo();
    let settings = format!("{SETTINGS}approval:\n  memory: {{ mode: shadow, threshold: 40 }}\n");
    let reader = documents(&project, &[("a", REPOSITORY)], &settings);
    let config = load(&reader, &project).expect("the memory knob loads");
    let view = config.view(&repo_key("a")).expect("the view");
    assert_eq!(
        view.config().memory_knob(),
        MemoryKnob {
            mode: MemoryMode::Shadow,
            threshold: 40,
        }
    );
}

#[test]
fn from_documents_over_the_loaded_documents_equals_from_config() {
    let project = one_repo();
    let settings = format!(
        "{SETTINGS}{APPROVAL}actions:\n  approve_plan: {{ people: issue_owner, apps: [] }}\n"
    );
    let mut reader = documents(&project, &[("a", REPOSITORY)], &settings);
    reader.put(
        project.settings(),
        SETTINGS_PIN,
        "repository-settings/a.yaml",
        "actions:\n  merge: { people: none, apps: [keeper] }\n",
    );
    let config = load(&reader, &project).expect("the documents load");
    let repository_settings: Vec<&Value> = config
        .repository_settings_documents()
        .iter()
        .filter_map(|(_, settings)| settings.document.as_ref().map(|document| document.value()))
        .collect();
    assert_eq!(repository_settings.len(), 1);
    let context = LoadContext::from_config(&config);
    let repositories: Vec<(RepoKey, &Value)> = config
        .repositories()
        .iter()
        .map(|(key, document)| (key.clone(), document.value()))
        .collect();
    assert_eq!(
        LoadContext::from_documents(
            config.settings().value(),
            &repository_settings,
            &repositories
        ),
        context
    );
    assert_eq!(
        context.tracker_actions,
        BTreeSet::from(["approve_plan".to_owned(), "merge".to_owned()])
    );
}

#[test]
fn definitions_holding_approval_names_settings() {
    let project = one_repo();
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "definitions.yaml",
        APPROVAL,
    );
    let error = load(&reader, &project).expect_err("a misplaced key is refused");
    let ProjectConfigError::Misplaced { key, home, .. } = &error else {
        panic!("not Misplaced: {error}");
    };
    assert_eq!(key, "approval");
    assert_eq!(*home, DocumentKind::Settings);
    let text = error.to_string();
    assert!(text.contains("settings.yaml"), "{text}");
}

#[test]
fn approval_knob_with_a_bad_mode_threshold_or_key_is_refused() {
    let project = one_repo();
    for (approval, at) in [
        (
            "approval:\n  plan: { mode: always, threshold: 80 }\n",
            "approval.plan.mode",
        ),
        (
            "approval:\n  plan: { mode: judged, threshold: 101 }\n",
            "approval.plan.threshold",
        ),
        (
            "approval:\n  plan: { mode: judged }\n",
            "approval.plan.threshold",
        ),
        (
            "approval:\n  plan: { mode: judged, threshold: 80, extra: 1 }\n",
            "approval.plan.extra",
        ),
        (
            "approval:\n  Plan: { mode: judged, threshold: 80 }\n",
            "approval.Plan",
        ),
        (
            "approval:\n  memory: { mode: human, threshold: 25 }\n",
            "approval.memory.mode",
        ),
        (
            "approval:\n  memory: { mode: dangerously-auto, threshold: 25 }\n",
            "approval.memory.mode",
        ),
    ] {
        let settings = format!("{SETTINGS}{approval}");
        let reader = documents(&project, &[("a", REPOSITORY)], &settings);
        let error = load(&reader, &project).expect_err(approval);
        let text = error.to_string();
        assert!(text.contains(at), "{approval}: {text}");
    }
}

#[test]
fn split_carries_required_checks_to_the_repository_settings() {
    let project = one_repo();
    let pairs = keeper_pairs();
    let a = repo_key("a");
    let mut file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    file.pointer_mut("/tracker/actions/merge")
        .and_then(Value::as_object_mut)
        .expect("config.yaml has a merge row")
        .insert("required_checks".to_owned(), json!(["mintswarm/cla"]));
    let text = serde_json::to_string_pretty(&file).expect("JSON");

    // Through the transitional path.
    let mut transitional = FakeReader::default();
    transitional.put(project.definitions(), DEFINITIONS_PIN, "config.yaml", &text);
    transitional.put(project.settings(), SETTINGS_PIN, "config.yaml", &text);
    let from_config = load_with(&transitional, &project, Some(&pairs)).expect("config.yaml loads");

    // Through the documents built from it.
    let from_documents =
        load(&split_documents(&project, &file, &pairs), &project).expect("the documents load");

    let required = |config: &ProjectConfig| {
        config
            .repository_actions(&a)
            .expect("the actions map their Apps")
            .expect("the repository has actions")
            .get(Action::Merge)
            .required_checks
            .clone()
    };
    assert_eq!(required(&from_config), ["mintswarm/cla"]);
    assert_eq!(required(&from_documents), ["mintswarm/cla"]);
    assert_eq!(
        from_config.repository_actions(&a),
        from_documents.repository_actions(&a)
    );
    let settings = from_documents
        .repository_settings(&a)
        .expect("the repository settings document");
    assert_eq!(
        settings.value().pointer("/actions/merge/required_checks"),
        Some(&json!(["mintswarm/cla"]))
    );
}

#[test]
fn the_fake_lists_the_files_under_a_directory() {
    let project = one_repo();
    let mut reader = FakeReader::default();
    let location = project.definitions();
    for name in [
        "ceiling.yaml",
        "pipelines/agents/plan.md",
        "pipelines/agents-old/plan.md",
    ] {
        reader.put(location, DEFINITIONS_PIN, name, "x");
    }
    reader.put(location, SETTINGS_PIN, "pipelines/agents/review.md", "x");
    let list = |commit: &str, dir: &str| {
        block_on(reader.list(
            location,
            &RevId(commit.to_owned()),
            &RepoPath(dir.as_bytes().to_vec()),
        ))
    };
    let files = |dir: &str| list(DEFINITIONS_PIN, dir).expect("the listing").files;
    assert_eq!(
        files(".mintswarm/pipelines/agents"),
        [RepoPath(b".mintswarm/pipelines/agents/plan.md".to_vec())]
    );
    assert_eq!(files("").len(), 3);
    assert_eq!(
        list(DEFINITIONS_PIN, ".mintswarm/absent"),
        Ok(Listing::default())
    );
    // A commit it holds nothing of.
    assert_eq!(
        list(PINNED_SETTINGS, ".mintswarm/absent"),
        Err(RepoReadError::Inaccessible)
    );
}

const CEILING: &str = "version: 1\ncapabilities: [read, shell]\ndeny:\n  shell: [\"rm\"]\n";

/// The documents of [`one_repo`] with `ceiling.yaml` holding `text`.
fn with_ceiling(project: &ProjectRecord, text: &str) -> FakeReader {
    let mut reader = documents(project, &[("a", REPOSITORY)], SETTINGS);
    reader.put(project.definitions(), DEFINITIONS_PIN, "ceiling.yaml", text);
    reader
}

#[test]
fn the_ceiling_is_loaded_with_its_source() {
    let project = one_repo();
    let mut reader = with_ceiling(&project, CEILING);
    // A file at the settings location is never read.
    reader.put(project.settings(), SETTINGS_PIN, "ceiling.yaml", "~\n");
    let config = load(&reader, &project).expect("the documents load");
    let ceiling = config.ceiling();
    assert_eq!(
        ceiling.capabilities,
        BTreeSet::from([Capability::Read, Capability::Shell])
    );
    assert_eq!(ceiling.deny[&Capability::Shell].len(), 1);

    let optional = config.ceiling_document();
    assert_eq!(optional.name, "ceiling.yaml");
    assert_eq!(optional.path, RepoPath(b".mintswarm/ceiling.yaml".to_vec()));
    let document = optional.document.as_ref().expect("the ceiling");
    assert_eq!(*document.typed(), ceiling);
    let source = document.source();
    assert_eq!(source.name, "ceiling.yaml");
    assert_eq!(source.kind, LocationKind::Definitions);
    assert_eq!(source.location, *project.definitions());
    assert_eq!(source.path, optional.path);
    assert_eq!(source.commit, RevId(DEFINITIONS_PIN.to_owned()));
    assert_eq!(source.sha256, sha256_hex(CEILING.as_bytes()));
    assert_eq!(reader.reads_of("ceiling.yaml"), 0);
}

#[test]
fn an_absent_ceiling_is_open_and_keeps_its_path() {
    let project = one_repo();
    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let config = load(&reader, &project).expect("the documents load");
    assert_eq!(config.ceiling(), Ceiling::open());
    let optional = config.ceiling_document();
    assert_eq!(optional.name, "ceiling.yaml");
    assert_eq!(optional.path, RepoPath(b".mintswarm/ceiling.yaml".to_vec()));
    assert!(optional.document.is_none());
    assert_eq!(reader.reads_of(".mintswarm/ceiling.yaml"), 0);
}

#[test]
fn a_ceiling_that_is_no_plain_file_is_refused() {
    const PATH: &str = ".mintswarm/ceiling.yaml";
    let project = one_repo();
    for kind in [EntryKind::Link, EntryKind::Submodule, EntryKind::Directory] {
        // Reading the path gives an open ceiling, as a link's target may, or nothing.
        for text in [Some("{}\n"), None] {
            let mut reader = with_ceiling(&project, "{}\n");
            if text.is_none() {
                let key = (
                    project.definitions().repository.clone(),
                    DEFINITIONS_PIN.to_owned(),
                    PATH.to_owned(),
                );
                reader.files.remove(&key);
            }
            reader.put_entry(project.definitions(), DEFINITIONS_PIN, PATH, kind);
            let error = load(&reader, &project).expect_err("no plain file");
            let ProjectConfigError::NotPlainFile { path, entry, .. } = &error else {
                panic!("{kind}: {error:?}");
            };
            assert_eq!((path.as_str(), entry.kind), (PATH, kind));
            assert_eq!(reader.reads_of(PATH), 0, "{kind}");
        }
    }
}

#[test]
fn a_link_on_the_way_to_the_ceiling_is_refused() {
    let project = one_repo();
    let mut reader = with_ceiling(&project, CEILING);
    reader.put_entry(
        project.definitions(),
        DEFINITIONS_PIN,
        ".mintswarm",
        EntryKind::Link,
    );
    let error = load(&reader, &project).expect_err("a link on the way");
    let ProjectConfigError::NotPlainFile { entry, .. } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(entry.to_string(), ".mintswarm is a symbolic link");
}

#[test]
fn a_ceiling_the_reader_cannot_list_is_never_open() {
    let project = one_repo();
    for error in [
        RepoReadError::OutOfRepository,
        RepoReadError::Inaccessible,
        RepoReadError::TooLarge,
    ] {
        let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
        reader.list_error = Some(error.clone());
        let failed = load(&reader, &project).expect_err("the listing fails");
        assert!(
            matches!(&failed, ProjectConfigError::Read { error: read, .. } if *read == error),
            "{failed:?}"
        );
    }
}

#[test]
fn a_listed_ceiling_that_reads_as_absent_is_never_open() {
    let project = one_repo();
    let mut reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    reader.put_entry(
        project.definitions(),
        DEFINITIONS_PIN,
        ".mintswarm/ceiling.yaml",
        EntryKind::File,
    );
    let error = load(&reader, &project).expect_err("the file is gone");
    assert!(
        matches!(
            &error,
            ProjectConfigError::Read {
                error: RepoReadError::Unexpected,
                ..
            }
        ),
        "{error:?}"
    );
}

#[test]
fn a_ceiling_beside_the_transitional_config_is_loaded() {
    let project = project(&["a"], ("o/a", ".mintswarm"), ("o/a", ".mintswarm"));
    let mut reader = config_only(&project);
    let config = load(&reader, &project).expect("the config loads");
    assert_eq!(config.ceiling(), Ceiling::open());

    reader.put(
        project.definitions(),
        DEFINITIONS_PIN,
        "ceiling.yaml",
        CEILING,
    );
    let config = load(&reader, &project).expect("the config and the ceiling load");
    assert_eq!(config.ceiling().deny[&Capability::Shell].len(), 1);
    let document = config.ceiling_document().document.as_ref();
    let source = document.expect("the ceiling").source();
    assert_eq!(source.path, RepoPath(b".mintswarm/ceiling.yaml".to_vec()));
    assert_eq!(source.sha256, sha256_hex(CEILING.as_bytes()));
}

#[test]
fn from_config_yields_the_ceiling_or_the_open_one() {
    let project = one_repo();
    let mut reader = with_ceiling(&project, CEILING);
    // A file at the settings location gives nothing.
    reader.put(project.settings(), SETTINGS_PIN, "ceiling.yaml", "{}\n");
    let config = load(&reader, &project).expect("the documents load");
    let ContextCeiling::Read(ceiling) = LoadContext::from_config(&config).ceiling else {
        panic!("the ceiling is read");
    };
    assert_eq!(
        ceiling.capabilities,
        BTreeSet::from([Capability::Read, Capability::Shell])
    );
    assert_eq!(ceiling, config.ceiling());

    let absent = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let config = load(&absent, &project).expect("the documents load");
    assert_eq!(
        LoadContext::from_config(&config).ceiling,
        ContextCeiling::Read(Ceiling::open())
    );
}

/// The error of a load refused in the document `name`.
fn refused_in(reader: &FakeReader, project: &ProjectRecord, name: &str, what: &str) -> String {
    let error = load(reader, project).expect_err(what);
    let ProjectConfigError::Document { document, .. } = &error else {
        panic!("{what}: not a document error: {error}");
    };
    assert_eq!(document, name, "{what}");
    error.to_string()
}

#[test]
fn a_ceiling_without_content_is_refused() {
    let project = one_repo();
    for text in ["", "# deny: { shell: [\"rm\"] }\n", "~\n"] {
        refused_in(
            &with_ceiling(&project, text),
            &project,
            "ceiling.yaml",
            text,
        );
    }
}

#[test]
fn a_malformed_ceiling_is_refused() {
    let project = one_repo();
    for text in [
        "deny: null\n",
        "deny: { shell: [\"rm\"] }\ndeny: {}\n",
        "bogus: 1\n",
        "deny: { shell: [\"\"] }\n",
    ] {
        refused_in(
            &with_ceiling(&project, text),
            &project,
            "ceiling.yaml",
            text,
        );
    }
}

#[test]
fn a_transitional_config_with_a_ceiling_or_permissions_block_is_refused() {
    let project = one_repo();
    for (block, home) in [
        ("ceiling: {}\n", "ceiling.yaml at the definitions location"),
        (
            "permissions: {}\n",
            "permissions/<agent>/<capability>/<name>.yaml at the settings location",
        ),
    ] {
        let mut reader = config_only(&project);
        reader.put(
            project.definitions(),
            DEFINITIONS_PIN,
            "config.yaml",
            &format!("{CONFIG_YAML}{block}"),
        );
        let text = refused_in(&reader, &project, "config.yaml", block);
        assert!(text.contains(home), "{text}");
    }
}

/// `one_repo`, its repository `a` at `o/a`, with `installations`, each `(account, role)` on
/// GitHub, built through `ProjectDraft::new`.
fn one_repo_installed(installations: &[(&str, AppRole)]) -> ProjectRecord {
    let base = one_repo();
    let parts = ProjectParts {
        id: base.id().clone(),
        name: base.name().to_owned(),
        owner: base.owner().cloned(),
        mode: base.mode(),
        weight: base.weight(),
        repositories: base.repositories().to_vec(),
        trackers: base.trackers().to_vec(),
        installations: installations
            .iter()
            .zip(1..)
            .map(|((account, role), id)| Installation {
                host: Host::Github,
                id: InstallationId(id),
                account: Login((*account).to_owned()),
                role: *role,
            })
            .collect(),
        definitions: base.definitions().clone(),
        settings: Some(base.settings().clone()),
        memories: base.memories().clone(),
        decision_tracker: base.decision_tracker().clone(),
    };
    ProjectDraft::new(parts)
        .expect("a valid draft")
        .into_record()
        .expect("a settings location")
}

/// The repository settings document of `a` trusting the keeper to merge.
const KEEPER_MERGE: &str = "actions:\n  merge: { people: none, apps: [keeper] }\n";

/// The App roles `record`'s split documents leave unresolved, `a`'s merge naming the keeper.
fn unresolved_for(record: &ProjectRecord) -> Vec<UnresolvedRole> {
    let reader = with_settings_files(record, &[("repository-settings/a.yaml", KEEPER_MERGE)]);
    let config = load(&reader, record).expect("the documents load");
    unresolved_roles(record, &config).expect("mapped actions")
}

#[test]
fn a_role_with_no_installation_of_it_on_the_account_is_unresolved() {
    let unresolved = vec![UnresolvedRole {
        action: Action::Merge,
        repo_key: repo_key("a"),
        role: AppRole::Keeper,
    }];
    for installations in [
        &[][..],
        &[("elsewhere", AppRole::Keeper)][..],
        &[("o", AppRole::Bee)][..],
    ] {
        let record = one_repo_installed(installations);
        assert_eq!(unresolved_for(&record), unresolved, "{installations:?}");
    }
}

#[test]
fn a_role_installed_on_the_account_resolves_in_any_case() {
    for account in ["o", "O"] {
        let record =
            one_repo_installed(&[("o-other", AppRole::Keeper), (account, AppRole::Keeper)]);
        assert_eq!(unresolved_for(&record), [], "{account}");
        let repository = &record.repositories()[0];
        assert_eq!(
            role_installation(&record, repository, AppRole::Keeper).map(|found| &found.account),
            Some(&Login(account.to_owned()))
        );
        assert_eq!(role_installation(&record, repository, AppRole::Bee), None);
    }
}

#[test]
fn unmapped_actions_are_an_error_not_no_roles() {
    let record = one_repo_installed(&[("o", AppRole::Keeper)]);
    let config = load(&config_only(&record), &record).expect("config.yaml loads");
    assert!(
        matches!(
            unresolved_roles(&record, &config),
            Err(ProjectConfigError::UnmappedApp { .. })
        ),
        "{:?}",
        unresolved_roles(&record, &config)
    );
}

#[test]
fn a_missing_repository_settings_document_names_its_repo_key() {
    let project = one_repo();
    let config = load(&with_settings_files(&project, &[]), &project).expect("the documents load");
    assert_eq!(missing_repository_settings(&config), [repo_key("a")]);

    let reader = with_settings_files(&project, &[("repository-settings/a.yaml", KEEPER_MERGE)]);
    let config = load(&reader, &project).expect("the documents load");
    assert_eq!(missing_repository_settings(&config), []);
}

/// A reader over `inner` that refuses every read and listing outside `allowed`, its repository
/// and the path under it, as [`RepoReadError::Inaccessible`], and records every path asked for,
/// with its repository.
struct OnlyAt {
    inner: FakeReader,
    allowed: Location,
    asked: Mutex<Vec<(String, String)>>,
}

impl OnlyAt {
    fn new(inner: FakeReader, allowed: &Location) -> Self {
        OnlyAt {
            inner,
            allowed: allowed.clone(),
            asked: Mutex::new(Vec::new()),
        }
    }

    /// Whether `path` of `location`'s repository lies at the allowed location.
    fn allows(&self, location: &Location, path: &str) -> bool {
        location.repository == self.allowed.repository
            && (self.allowed.path.is_empty()
                || path == self.allowed.path
                || path.starts_with(&format!("{}/", self.allowed.path)))
    }

    /// Records `path` of `location`, and whether it is allowed.
    fn ask(&self, location: &Location, path: &RepoPath) -> bool {
        let path = String::from_utf8(path.0.clone()).expect("a UTF-8 path");
        let allowed = self.allows(location, &path);
        self.asked
            .lock()
            .expect("the asked paths")
            .push((location.repository.clone(), path));
        allowed
    }

    /// Every path asked for, with its repository.
    fn asked(&self) -> Vec<(String, String)> {
        self.asked.lock().expect("the asked paths").clone()
    }

    /// Asserts that every path asked for lies at the allowed location, and that some were.
    fn assert_only_allowed(&self) {
        let asked = self.asked();
        assert!(!asked.is_empty(), "nothing was read");
        for (repository, path) in &asked {
            let location = Location {
                repository: repository.clone(),
                ..self.allowed.clone()
            };
            assert!(self.allows(&location, path), "{repository}: {path}");
        }
    }
}

impl LocationReader for OnlyAt {
    async fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !self.ask(location, path) {
            return Err(RepoReadError::Inaccessible);
        }
        self.inner.read(location, commit, path).await
    }

    async fn list(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Listing, RepoReadError> {
        if !self.ask(location, path) {
            return Err(RepoReadError::Inaccessible);
        }
        self.inner.list(location, commit, path).await
    }
}

fn read_settings_at<R: LocationReader>(
    reader: &R,
    project: &ProjectRecord,
    commit: &str,
    apps: Option<&[(String, AppRole)]>,
) -> Result<ProjectSettings, ProjectConfigError> {
    block_on(read_project_settings(
        reader,
        project,
        &RevId(commit.to_owned()),
        apps,
    ))
}

fn read_settings_with<R: LocationReader>(
    reader: &R,
    project: &ProjectRecord,
    apps: Option<&[(String, AppRole)]>,
) -> Result<ProjectSettings, ProjectConfigError> {
    read_settings_at(reader, project, SETTINGS_PIN, apps)
}

fn component_names<R: LocationReader>(
    reader: &R,
    project: &ProjectRecord,
) -> Result<Vec<String>, ProjectConfigError> {
    block_on(read_component_names(
        reader,
        project,
        &RevId(DEFINITIONS_PIN.to_owned()),
    ))
}

/// A `trust.yaml` that trusts the label `mintswarm` and the author `zmij`.
const TRUST: &str = "ingest:\n  trusted:\n    labels: [mintswarm]\n    authors: [zmij]\n";

#[test]
fn settings_read_touches_only_the_settings_location() {
    let project = one_repo();
    let pairs = keeper_pairs();
    let files = with_settings_files(
        &project,
        &[
            ("trust.yaml", TRUST),
            ("repository-settings/a.yaml", KEEPER_MERGE),
        ],
    );
    for (what, inner) in [("documents", files), ("config.yaml", config_only(&project))] {
        let reader = OnlyAt::new(inner, project.settings());
        read_settings_with(&reader, &project, Some(&pairs)).expect(what);
        reader.assert_only_allowed();

        // The reader does restrict: the full load fails at the definitions location.
        let error = block_on(load_project_config(
            &reader,
            &project,
            &pins(),
            Some(&pairs),
        ))
        .expect_err("the definitions are refused");
        let ProjectConfigError::Read { kind, error, .. } = &error else {
            panic!("not Read: {error}");
        };
        assert_eq!(*kind, LocationKind::Definitions, "{what}");
        assert_eq!(*error, RepoReadError::Inaccessible, "{what}");
    }
}

#[test]
fn settings_read_matches_the_full_load_from_config_yaml() {
    let project = one_repo();
    let reader = config_only(&project);
    let a = repo_key("a");
    let pairs = keeper_pairs();
    for apps in [Some(pairs.as_slice()), None] {
        let alone = read_settings_with(&reader, &project, apps).expect("the settings read");
        let full = load_with(&reader, &project, apps).expect("config.yaml loads");
        assert_eq!(alone.intake_trust(), full.intake_trust());
        assert_eq!(alone.actions(), full.actions());
        assert_eq!(alone.repository_actions(&a), full.repository_actions(&a));
        assert_eq!(alone.trust_document(), full.trust_document());
        assert_eq!(alone.settings(), full.settings());
        assert_eq!(alone.mappings(), full.mappings());
    }
    let alone = read_settings_with(&reader, &project, Some(&pairs)).expect("the settings read");
    assert_eq!(alone.intake_trust().labels, ["mintswarm"]);
}

#[test]
fn settings_read_maps_the_keeper_slug() {
    let project = one_repo();
    let reader = config_only(&project);
    let a = repo_key("a");

    let pairs = keeper_pairs();
    let alone = read_settings_with(&reader, &project, Some(&pairs)).expect("the settings read");
    let table = alone
        .repository_actions(&a)
        .expect("mapped actions")
        .expect("repository a");
    assert_eq!(table.get(Action::Merge).apps, [AppRole::Keeper]);

    // Without pairs the read succeeds, and its actions fail naming the slug.
    let alone = read_settings_with(&reader, &project, None).expect("the settings read");
    let full = load(&reader, &project).expect("config.yaml loads");
    let unmapped = ProjectConfigError::UnmappedApp {
        document: "config.yaml".to_owned(),
        slug: KEEPER_SLUG.to_owned(),
    };
    assert_eq!(alone.actions(), Err(unmapped.clone()));
    assert_eq!(alone.repository_actions(&a), Err(unmapped.clone()));
    assert_eq!(full.repository_actions(&a), Err(unmapped.clone()));
    assert!(unmapped.to_string().contains(KEEPER_SLUG));

    // Pairs that leave the slug out are refused, as by the full load.
    let other = other_pairs();
    let error = read_settings_with(&reader, &project, Some(&other)).expect_err("refused");
    let full = load_with(&reader, &project, Some(&other)).expect_err("refused");
    assert_eq!(error, full);
    assert!(error.to_string().contains(KEEPER_SLUG), "{error}");
}

#[test]
fn settings_read_takes_the_documents() {
    let project = one_repo();
    let reader = with_settings_files(
        &project,
        &[
            ("trust.yaml", TRUST),
            ("repository-settings/a.yaml", KEEPER_MERGE),
        ],
    );
    let a = repo_key("a");
    let alone = read_settings_with(&reader, &project, None).expect("the settings read");
    let full = load(&reader, &project).expect("the documents load");
    assert_eq!(alone.settings(), full.settings());
    assert_eq!(alone.trust_document(), full.trust_document());
    assert_eq!(alone.intake_trust(), full.intake_trust());
    assert_eq!(
        alone.repository_settings_documents(),
        full.repository_settings_documents()
    );
    assert_eq!(alone.repository_settings(&a), full.repository_settings(&a));
    assert_eq!(alone.actions(), full.actions());
    assert_eq!(alone.repository_actions(&a), full.repository_actions(&a));
    assert_eq!(
        alone.mapping_of(&tracker("issues")),
        full.mapping_of(&tracker("issues"))
    );
    assert_eq!(
        alone.mapping(&mapping_name("default")),
        full.mapping(&mapping_name("default"))
    );

    // Each from its own file.
    assert_eq!(
        alone.settings().source().path,
        RepoPath(b"settings.yaml".to_vec())
    );
    assert_eq!(
        alone.trust().map(|trust| trust.source().path.clone()),
        Some(RepoPath(b"trust.yaml".to_vec()))
    );
    assert_eq!(
        alone
            .repository_settings(&a)
            .map(|document| document.source().path.clone()),
        Some(RepoPath(b"repository-settings/a.yaml".to_vec()))
    );
    assert_eq!(
        alone
            .mapping_of(&tracker("issues"))
            .map(|mapping| mapping.source().path.clone()),
        Some(RepoPath(b"mappings/default.yaml".to_vec()))
    );
    assert_eq!(alone.intake_trust().labels, ["mintswarm"]);
}

#[test]
fn settings_read_refuses_a_malformed_trust_like_the_full_load() {
    let project = one_repo();
    for trust in [
        "ingest:\n  trusted:\n    permission: read\n",
        "actions:\n  merge: { people: none }\n",
    ] {
        let reader = with_settings_files(&project, &[("trust.yaml", trust)]);
        let error = read_settings_with(&reader, &project, None).expect_err("refused");
        let full = load(&reader, &project).expect_err("refused");
        assert_eq!(error, full, "{trust}");
    }
    let reader = with_settings_files(
        &project,
        &[("trust.yaml", "ingest:\n  trusted:\n    permission: read\n")],
    );
    let error = read_settings_with(&reader, &project, None).expect_err("refused");
    let (document, path, _) = document_error(&error);
    assert_eq!(
        (document, path),
        ("trust.yaml", "ingest.trusted.permission")
    );
    let reader = with_settings_files(
        &project,
        &[("trust.yaml", "actions:\n  merge: { people: none }\n")],
    );
    let error = read_settings_with(&reader, &project, None).expect_err("refused");
    assert!(
        matches!(
            &error,
            ProjectConfigError::Misplaced { document, home: DocumentKind::RepositorySettings, .. }
                if document == "trust.yaml"
        ),
        "{error}"
    );
}

#[test]
fn settings_read_gives_the_deadmission_grace() {
    let project = one_repo();
    let grace = |seconds: &str| format!("{SETTINGS}  deadmission_grace_seconds: {seconds}\n");

    let mut reader = documents(&project, &[("a", REPOSITORY)], &grace("45"));
    reader.put(
        project.settings(),
        PINNED_SETTINGS,
        "settings.yaml",
        &grace("30"),
    );
    reader.put(
        project.settings(),
        PINNED_SETTINGS,
        "mappings/default.yaml",
        MAPPING,
    );
    let at_pin = read_settings_with(&reader, &project, None).expect("the settings read");
    assert_eq!(at_pin.deadmission_grace(), Duration::from_secs(45));
    let older =
        read_settings_at(&reader, &project, PINNED_SETTINGS, None).expect("the settings read");
    assert_eq!(older.deadmission_grace(), Duration::from_secs(30));

    let reader = documents(&project, &[("a", REPOSITORY)], SETTINGS);
    let absent = read_settings_with(&reader, &project, None).expect("the settings read");
    assert_eq!(absent.deadmission_grace(), DEFAULT_DEADMISSION_GRACE);

    // The full load agrees on the grace it accepts.
    let reader = documents(&project, &[("a", REPOSITORY)], &grace("45"));
    let full = load(&reader, &project).expect("the documents load");
    let view = full.view(&repo_key("a")).expect("the view of a");
    assert_eq!(view.config().deadmission_grace(), Duration::from_secs(45));

    for bad in ["-1", "\"x\""] {
        let reader = documents(&project, &[("a", REPOSITORY)], &grace(bad));
        let error = read_settings_with(&reader, &project, None).expect_err("refused");
        let full = load(&reader, &project).expect_err("refused");
        assert_eq!(error, full, "{bad}");
        let (document, path, _) = document_error(&error);
        assert_eq!(
            (document, path),
            ("settings.yaml", "pipeline.deadmission_grace_seconds"),
            "{bad}"
        );
    }
}

#[test]
fn full_load_reads_each_settings_document_once() {
    let project = one_repo();
    let names = [
        "settings.yaml",
        "trust.yaml",
        "repository-settings/a.yaml",
        "mappings/default.yaml",
    ];
    let reader = with_settings_files(
        &project,
        &[
            ("trust.yaml", TRUST),
            ("repository-settings/a.yaml", KEEPER_MERGE),
        ],
    );
    load(&reader, &project).expect("the documents load");
    for name in names {
        assert_eq!(reader.reads_of(name), 1, "{name}");
    }

    let reader = with_settings_files(
        &project,
        &[
            ("trust.yaml", TRUST),
            ("repository-settings/a.yaml", KEEPER_MERGE),
        ],
    );
    read_settings_with(&reader, &project, None).expect("the settings read");
    for name in names {
        assert_eq!(reader.reads_of(name), 1, "{name}");
    }
}

/// The component names of the repository files `config` loaded, in ascending order.
fn loaded_names(config: &ProjectConfig) -> Vec<String> {
    let names: BTreeSet<String> = config
        .repositories()
        .iter()
        .filter_map(|(_, document)| document.value().get("components"))
        .filter_map(Value::as_object)
        .flat_map(|components| components.keys().cloned())
        .collect();
    names.into_iter().collect()
}

#[test]
fn component_names_touch_only_the_definitions_location() {
    let two = project(&["a", "b"], ("o/a", ".mintswarm"), ("o/s", ""));
    let web = "components:\n  web:\n    paths: [\"web/**\"]\n";
    let inner = documents(&two, &[("a", REPOSITORY), ("b", web)], SETTINGS);
    let reader = OnlyAt::new(inner, two.definitions());
    assert_eq!(
        component_names(&reader, &two).expect("the names"),
        ["api", "web"]
    );
    reader.assert_only_allowed();

    let project = one_repo();
    let reader = OnlyAt::new(config_only(&project), project.definitions());
    let names = component_names(&reader, &project).expect("the names");
    assert!(names.iter().any(|name| name == "domain"), "{names:?}");
    reader.assert_only_allowed();

    for (_, path) in reader.asked() {
        for settings_name in [
            "settings.yaml",
            "trust.yaml",
            "mappings/default.yaml",
            "repository-settings/a.yaml",
        ] {
            assert!(!path.ends_with(settings_name), "{path}");
        }
    }
}

#[test]
fn component_names_match_the_full_load() {
    let project = one_repo();
    let file = parse_yaml(CONFIG_YAML).expect("the config is YAML");
    let pairs = keeper_pairs();
    for (what, reader) in [
        ("documents", split_documents(&project, &file, &pairs)),
        ("config.yaml", config_only(&project)),
    ] {
        let names = component_names(&reader, &project).expect(what);
        let full = load_with(&reader, &project, Some(&pairs)).expect(what);
        assert_eq!(names, loaded_names(&full), "{what}");
        assert!(!names.is_empty(), "{what}");
    }

    // A name two repository files declare is refused by both alike.
    let two = project_with_trackers(
        &["a", "b"],
        &[("issues", "default")],
        ("o/a", ".mintswarm"),
        ("o/s", ""),
    );
    let reader = documents(&two, &[("a", REPOSITORY), ("b", REPOSITORY)], SETTINGS);
    let error = component_names(&reader, &two).expect_err("refused");
    assert!(
        matches!(&error, ProjectConfigError::DuplicateComponent { name, .. } if name == "api"),
        "{error}"
    );
    assert_eq!(error, load(&reader, &two).expect_err("refused"));
}
