//! `pin_item` against the fake host: the bases and location commits it pins, the rows of the
//! documents it reads and of the files the program references, absent optional documents and files,
//! the blobs it stores, the compiled program of the pipeline definitions, refused beyond the ceiling
//! at the definitions commit, a tracker mapping read
//! back over the rows, the definitions digest and whether the rows cover the program, the permission policy, what it leaves out and what fails it, what the hosted and the pinned reader list, and how its failures are classed,
//! retried or refused. Only error classes and codes are checked.

#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{
    LoadContextFromConfig, LocationKind, LocationReader, ProjectConfigError, STAGE_FILES,
    load_tracker_mapping, parse_yaml,
};
use mintswarm_core::blob::{BlobStore, MemoryBlobs};
use mintswarm_core::executor::pin::{dropped_body, failure, failure_body};
use mintswarm_core::field_maps::PinnedLocations;
use mintswarm_core::pins::{
    ConfigRow, DroppedGrant, HostedLocations, ItemPins, PinError, definitions_digest, pin_item,
    rows_cover_program,
};
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{MappingName, RepoKey, RevId, TrackerKey};
use mintswarm_domain::permissions::{
    AgentPolicy, BuildError, BuildProblem, Capability, Effect, Matcher, Network, Policy,
    PolicyRule, RuleSource,
};
use mintswarm_domain::pipeline::load::{
    CompiledProgram, DocumentSet, LoadContext, LoadInput, compile,
};
use mintswarm_domain::project::{AppRole, Location, ProjectRecord};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};
use serde_json::{Value, json};

/// The plane's App slug-to-role pairs the pins load with: the keeper's.
fn pairs() -> Vec<(String, AppRole)> {
    vec![("mintswarm-dev-keeper".to_owned(), AppRole::Keeper)]
}

const BASE_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SETTINGS_HEAD: &str = "5555555555555555555555555555555555555555";
const FACTORY_HEAD: &str = "ffffffffffffffffffffffffffffffffffffffff";

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";
const REPOSITORY_B: &str = "components:\n  web:\n    paths: [\"web/**\"]\n";
const MAPPING: &str = "kinds:\n  source: labels\n";
const PLAN_STAGE: &str = "---\nname: plan\ndescription: Plans.\ncapabilities: [read, shell]\n\
                          tier: strong\n---\n# Plan\n";
const TRUST: &str = "ingest:\n  trusted:\n    labels: [mintswarm]\n";
const REPOSITORY_SETTINGS: &str = "actions:\n  merge: { people: none, apps: [] }\n";

/// Another settings head, for the program pinned against other settings.
const OTHER_SETTINGS_HEAD: &str = "6666666666666666666666666666666666666666";

/// [`SETTINGS`] with the `approval.plan` knob at `mode`.
fn settings_with_mode(mode: &str) -> String {
    format!("{SETTINGS}approval:\n  plan:\n    mode: {mode}\n    threshold: 80\n")
}

/// The path of the pipeline document the program tests put.
const PIPELINE: &str = ".mintswarm/pipelines/p.yaml";

/// A pipeline document with a `check_verdict` call site whose mode and threshold are read
/// through `$setting.approval.plan`, and `imports` as given (an empty line for none).
fn verdict_pipeline(imports: &str) -> String {
    format!(
        "version: 1\n{imports}\
         agents:\n  writer: {{ model: m1 }}\n  assessor: {{ model: m2 }}\n\
         artefacts:\n  plan: {{}}\n\
         actions:\n\
         \x20 write:\n    impl: {{ kind: agent, agent: writer }}\n    outputs: {{ plan: plan }}\n\
         \x20 assess:\n    impl: {{ kind: agent, agent: assessor }}\n    outputs: {{ verdict: verdict }}\n\
         pipelines:\n  p:\n    trigger: {{ issue: {{ type: Task }} }}\n    state: implementing\n\
         \x20   calls:\n      - call: write\n      - call: check_verdict\n        params:\n\
         \x20         assessment: assess\n          mode: $setting.approval.plan.mode\n\
         \x20         threshold: $setting.approval.plan.threshold\n"
    )
}

/// [`verdict_pipeline`] without imports, whose agent `writer` takes the file `file` as a fragment.
fn fragment_pipeline(file: &str) -> String {
    let text = verdict_pipeline("").replace(
        "writer: { model: m1 }",
        &format!("writer: {{ model: m1, fragments: [{file}] }}"),
    );
    assert!(text.contains(file));
    text
}

/// The rows of `pins` with the path `path`.
fn rows_at<'a>(pins: &'a ItemPins, path: &str) -> Vec<&'a ConfigRow> {
    pins.rows
        .iter()
        .filter(|row| row.path.0 == path.as_bytes())
        .collect()
}

/// Checks that the file `name` of the definitions at `.mintswarm`, with the bytes `text`, has
/// exactly one row, at the base [`BASE_A`], and that `blobs` holds its bytes.
async fn check_file(pins: &ItemPins, blobs: &MemoryBlobs, name: &str, text: &str) {
    let path = format!(".mintswarm/{name}");
    let sha256 = sha256_hex(text.as_bytes());
    let expected = ConfigRow {
        location: LocationKind::Definitions,
        document: name.to_owned(),
        path: RepoPath(path.as_bytes().to_vec()),
        commit: RevId(BASE_A.to_owned()),
        sha256: Some(sha256.clone()),
    };
    assert_eq!(rows_at(pins, &path), [&expected]);
    let bytes = blobs.get(&sha256).await.expect("the store answers");
    assert_eq!(bytes.as_deref(), Some(text.as_bytes()), "{name}");
}

/// A host serving `one_repo` with the approval knob at `mode` and the pipeline document `text`.
fn serve_program(project: &ProjectRecord, mode: &str, text: &str) -> FakeHost {
    let host = serve(project, BASE_A);
    host.put_file(
        "o/a",
        SETTINGS_HEAD,
        "settings.yaml",
        &settings_with_mode(mode),
    );
    host.put_file("o/a", BASE_A, PIPELINE, text);
    host
}

/// The `check_verdict` modes the program JSON `value` holds.
fn verdict_modes(value: &Value, modes: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                if key == "verdict"
                    && let Some(mode) = inner.pointer("/mode/value").and_then(Value::as_str)
                {
                    modes.push(mode.to_owned());
                }
                verdict_modes(inner, modes);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| verdict_modes(item, modes)),
        _ => {}
    }
}

/// The program `pins` records, read back from `blobs` and parsed, checked against its sha256.
async fn stored_program(pins: &ItemPins, blobs: &MemoryBlobs) -> (Vec<u8>, Value) {
    let sha256 = pins.program.as_deref().expect("a program is recorded");
    let bytes = blobs
        .get(sha256)
        .await
        .expect("the store answers")
        .expect("the program is stored");
    assert_eq!(sha256_hex(&bytes), sha256);
    let value = serde_json::from_slice(&bytes).expect("the program is JSON");
    (bytes, value)
}

/// One repository `o/a` on `main`, tracked on `o/a`: definitions in tree at `.mintswarm`,
/// settings out of tree on `mintswarm-settings`.
fn one_repo() -> ProjectRecord {
    record("p", &[("o/a", "main")], "o/a")
}

/// A host serving every document of `project` with its definitions at `definitions`: the work
/// branch heads, the settings ref's head, the documents and `pipelines/agents/plan.md`.
fn serve(project: &ProjectRecord, definitions: &str) -> FakeHost {
    let host = FakeHost::new();
    host.set_head("o/a", "main", BASE_A);
    host.set_head("o/b", "dev", BASE_B);
    host.set_head("o/a", "mintswarm-settings", SETTINGS_HEAD);
    host.set_head("o/a", "factory", FACTORY_HEAD);
    let defs = |name: &str| format!(".mintswarm/{name}");
    host.put_file("o/a", definitions, &defs("definitions.yaml"), "{}\n");
    for repository in project.repositories() {
        let text = if repository.repo_key.as_str() == "o--b" {
            REPOSITORY_B
        } else {
            REPOSITORY
        };
        host.put_file(
            "o/a",
            definitions,
            &defs(&format!("repositories/{}.yaml", repository.repo_key)),
            text,
        );
    }
    host.put_file(
        "o/a",
        definitions,
        &defs("pipelines/agents/plan.md"),
        PLAN_STAGE,
    );
    host.put_file("o/a", SETTINGS_HEAD, "settings.yaml", SETTINGS);
    host.put_file("o/a", SETTINGS_HEAD, "mappings/default.yaml", MAPPING);
    host
}

async fn pinned(project: &ProjectRecord, host: &FakeHost) -> (ItemPins, MemoryBlobs) {
    let blobs = MemoryBlobs::new();
    let pinned = pin_item(host, project, &pairs(), &blobs)
        .await
        .expect("the item pins");
    (pinned.pins, blobs)
}

fn key(text: &str) -> RepoKey {
    RepoKey::new(text).expect("a repo key")
}

#[tokio::test]
async fn pinning_records_each_work_branch_head_and_both_location_commits() {
    let project = record("p", &[("o/a", "main"), ("o/b", "dev")], "o/a");
    let host = serve(&project, BASE_A);
    let (pins, _) = pinned(&project, &host).await;
    assert_eq!(pins.bases.len(), 2);
    assert_eq!(pins.bases[&key("o--a")], RevId(BASE_A.to_owned()));
    assert_eq!(pins.bases[&key("o--b")], RevId(BASE_B.to_owned()));
    // The definitions are in tree, at `o/a`'s base; the settings take their ref's head.
    assert_eq!(pins.pins.definitions, RevId(BASE_A.to_owned()));
    assert_eq!(pins.pins.settings, RevId(SETTINGS_HEAD.to_owned()));
}

#[tokio::test]
async fn every_document_read_gets_a_row_with_location_path_commit_and_sha256() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let (pins, _) = pinned(&project, &host).await;
    // Four documents, three absent optional documents, three single files and the stage
    // files.
    assert_eq!(pins.rows.len(), 4 + 3 + 3 + STAGE_FILES.len());
    let row = |document: &str| {
        pins.rows
            .iter()
            .find(|row| row.document == document)
            .unwrap_or_else(|| panic!("a row for {document}"))
    };
    let expected = [
        (
            "definitions.yaml",
            LocationKind::Definitions,
            ".mintswarm/definitions.yaml",
            BASE_A,
            "{}\n",
        ),
        (
            "repositories/o--a.yaml",
            LocationKind::Definitions,
            ".mintswarm/repositories/o--a.yaml",
            BASE_A,
            REPOSITORY,
        ),
        (
            "settings.yaml",
            LocationKind::Settings,
            "settings.yaml",
            SETTINGS_HEAD,
            SETTINGS,
        ),
        (
            "mappings/default.yaml",
            LocationKind::Settings,
            "mappings/default.yaml",
            SETTINGS_HEAD,
            MAPPING,
        ),
        (
            "pipelines/agents/plan.md",
            LocationKind::Definitions,
            ".mintswarm/pipelines/agents/plan.md",
            BASE_A,
            PLAN_STAGE,
        ),
    ];
    for (document, location, path, commit, text) in expected {
        let row = row(document);
        assert_eq!(row.location, location, "{document}");
        assert_eq!(row.path, RepoPath(path.as_bytes().to_vec()), "{document}");
        assert_eq!(row.commit, RevId(commit.to_owned()), "{document}");
        assert_eq!(
            row.sha256.as_deref(),
            Some(sha256_hex(text.as_bytes()).as_str()),
            "{document}"
        );
    }
    // Ordered by location, then document.
    let mut sorted = pins.rows.clone();
    sorted.sort_by(|a, b| (a.location, &a.document).cmp(&(b.location, &b.document)));
    assert_eq!(sorted, pins.rows);
}

#[tokio::test]
async fn an_absent_stage_file_gets_a_row_with_a_null_sha256() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let (pins, _) = pinned(&project, &host).await;
    for name in STAGE_FILES
        .iter()
        .filter(|name| **name != "pipelines/agents/plan.md")
    {
        let row = pins
            .rows
            .iter()
            .find(|row| row.document == *name)
            .unwrap_or_else(|| panic!("a row for {name}"));
        assert_eq!(row.sha256, None, "{name}");
        assert_eq!(row.location, LocationKind::Definitions, "{name}");
        assert_eq!(row.commit, RevId(BASE_A.to_owned()), "{name}");
        assert_eq!(
            row.path,
            RepoPath(format!(".mintswarm/{name}").into_bytes()),
            "{name}"
        );
    }
    for name in ["stages.md", "tenets.yaml", "glossary.yaml"] {
        let row = pins
            .rows
            .iter()
            .find(|row| row.document == name)
            .unwrap_or_else(|| panic!("a row for {name}"));
        assert_eq!(row.sha256, None, "{name}");
    }
}

#[tokio::test]
async fn present_trust_and_repository_settings_get_rows_at_the_settings_commit() {
    let project = record("p", &[("o/a", "main"), ("o/b", "dev")], "o/a");
    let host = serve(&project, BASE_A);
    host.put_file("o/a", SETTINGS_HEAD, "trust.yaml", TRUST);
    host.put_file(
        "o/a",
        SETTINGS_HEAD,
        "repository-settings/o--b.yaml",
        REPOSITORY_SETTINGS,
    );
    let (pins, blobs) = pinned(&project, &host).await;
    for (document, text) in [
        ("trust.yaml", TRUST),
        ("repository-settings/o--b.yaml", REPOSITORY_SETTINGS),
    ] {
        let row = pins
            .rows
            .iter()
            .find(|row| row.document == document)
            .unwrap_or_else(|| panic!("a row for {document}"));
        assert_eq!(row.location, LocationKind::Settings, "{document}");
        assert_eq!(
            row.path,
            RepoPath(document.as_bytes().to_vec()),
            "{document}"
        );
        assert_eq!(row.commit, RevId(SETTINGS_HEAD.to_owned()), "{document}");
        let sha256 = sha256_hex(text.as_bytes());
        assert_eq!(row.sha256.as_deref(), Some(sha256.as_str()), "{document}");
        assert_eq!(
            blobs
                .get(&sha256)
                .await
                .expect("the store answers")
                .as_deref(),
            Some(text.as_bytes()),
            "{document}"
        );
    }
    // The repository without a settings document still gets its row.
    let absent = pins
        .rows
        .iter()
        .find(|row| row.document == "repository-settings/o--a.yaml")
        .expect("a row for repository-settings/o--a.yaml");
    assert_eq!(absent.sha256, None);
}

#[tokio::test]
async fn absent_trust_and_repository_settings_get_rows_with_a_null_sha256() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let (pins, _) = pinned(&project, &host).await;
    for document in ["trust.yaml", "repository-settings/o--a.yaml"] {
        let row = pins
            .rows
            .iter()
            .find(|row| row.document == document)
            .unwrap_or_else(|| panic!("a row for {document}"));
        assert_eq!(row.sha256, None, "{document}");
        assert_eq!(row.location, LocationKind::Settings, "{document}");
        assert_eq!(row.commit, RevId(SETTINGS_HEAD.to_owned()), "{document}");
        assert_eq!(
            row.path,
            RepoPath(document.as_bytes().to_vec()),
            "{document}"
        );
    }
}

#[tokio::test]
async fn the_ceiling_has_a_definitions_row_present_or_absent() {
    const CEILING: &str = "deny:\n  shell: [\"rm\"]\n";
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let (pins, _) = pinned(&project, &host).await;
    let expected = ConfigRow {
        location: LocationKind::Definitions,
        document: "ceiling.yaml".to_owned(),
        path: repo_path(".mintswarm/ceiling.yaml"),
        commit: RevId(BASE_A.to_owned()),
        sha256: None,
    };
    assert_eq!(rows_at(&pins, ".mintswarm/ceiling.yaml"), [&expected]);

    host.put_file("o/a", BASE_A, ".mintswarm/ceiling.yaml", CEILING);
    let (pins, blobs) = pinned(&project, &host).await;
    check_file(&pins, &blobs, "ceiling.yaml", CEILING).await;
}

#[tokio::test]
async fn a_ceiling_that_is_no_plain_file_fails_the_pin_before_the_compile() {
    const CEILING: &str = ".mintswarm/ceiling.yaml";
    let project = one_repo();
    for (path, kind) in [
        (CEILING, EntryKind::Link),
        (CEILING, EntryKind::Submodule),
        (CEILING, EntryKind::Directory),
        (".mintswarm", EntryKind::Link),
    ] {
        // Definitions that do not compile, which the compile would refuse.
        let host = serve_program(&project, "judged", "version: 1\nunknown_key: 1\n");
        // What a link to an open ceiling reads as.
        host.put_file("o/a", BASE_A, CEILING, "{}\n");
        host.put_entry("o/a", BASE_A, path, kind);
        // The store refuses every put, so a pin that stored a blob first would fail otherwise.
        let error = pin_item(&host, &project, &pairs(), &MemoryBlobs::with_limit(0))
            .await
            .expect_err("no plain file");
        assert_eq!(error.class(), "invalid_config", "{path} {kind}");
        assert!(!error.is_transient() && !error.is_refused());
        assert_eq!(error.location(), Some(LocationKind::Definitions));
        assert_eq!(error.document(), Some("ceiling.yaml"));
        assert_eq!(error.path(), Some(CEILING));
        assert_eq!(failure(&error).retry_after, Some(PENDING_RETRY));
    }
}

fn repo_path(text: &str) -> RepoPath {
    RepoPath(text.as_bytes().to_vec())
}

#[tokio::test]
async fn the_hosted_reader_lists_the_files_under_a_directory() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    for path in [
        "permissions/implement/shell/b.yaml",
        "permissions/a.yaml",
        "permissions-old/c.yaml",
    ] {
        host.put_file("o/a", SETTINGS_HEAD, path, "x");
    }
    let reads = HostedLocations::new(&host);
    let commit = RevId(SETTINGS_HEAD.to_owned());
    let entry = |text: &str, kind| Entry {
        path: repo_path(text),
        kind,
    };
    for (path, kind) in [
        ("permissions/link.yaml", EntryKind::Link),
        ("permissions/vendored", EntryKind::Submodule),
        ("linked", EntryKind::Link),
    ] {
        host.put_entry("o/a", SETTINGS_HEAD, path, kind);
    }
    let list = async |dir: RepoPath| reads.list(project.settings(), &commit, &dir).await;
    assert_eq!(
        list(repo_path("permissions")).await,
        Ok(Listing {
            found: Some(entry("permissions", EntryKind::Directory)),
            files: vec![
                repo_path("permissions/a.yaml"),
                repo_path("permissions/implement/shell/b.yaml")
            ],
            others: vec![
                entry("permissions/link.yaml", EntryKind::Link),
                entry("permissions/vendored", EntryKind::Submodule)
            ],
        })
    );
    let root = list(repo_path("")).await.expect("the root lists").files;
    assert!(root.contains(&repo_path("settings.yaml")), "{root:?}");
    assert!(root.contains(&repo_path("permissions/a.yaml")), "{root:?}");
    assert_eq!(list(repo_path("absent")).await, Ok(Listing::default()));
    for linked in ["linked", "linked/below"] {
        let listing = list(repo_path(linked)).await.expect("the link lists");
        assert_eq!(listing.refused(), [entry("linked", EntryKind::Link)]);
    }
    // A commit, and a repository, the host holds nothing of.
    let unknown = RevId(FACTORY_HEAD.replace('f', "e"));
    let absent = repo_path("absent");
    assert_eq!(
        reads.list(project.settings(), &unknown, &absent).await,
        Err(RepoReadError::Inaccessible)
    );
    let elsewhere = Location {
        repository: "o/unknown".to_owned(),
        ..project.settings().clone()
    };
    assert_eq!(
        reads.list(&elsewhere, &commit, &absent).await,
        Err(RepoReadError::Inaccessible)
    );
    assert_eq!(
        list(RepoPath(b"\xff".to_vec())).await,
        Err(RepoReadError::InvalidPath)
    );
    assert!(reads.into_read().is_empty());
}

#[tokio::test]
async fn the_pinned_reader_lists_only_the_paths_of_settings_rows() {
    let row =
        |location, document: &str, path: &str, commit: &str, sha256: Option<&str>| ConfigRow {
            location,
            document: document.to_owned(),
            path: repo_path(path),
            commit: RevId(commit.to_owned()),
            sha256: sha256.map(str::to_owned),
        };
    let settings = LocationKind::Settings;
    let rows = [
        // Two documents split from one file share its path.
        row(
            settings,
            "settings.yaml",
            "f/config.yaml",
            SETTINGS_HEAD,
            Some("1"),
        ),
        row(
            settings,
            "trust.yaml",
            "f/config.yaml",
            SETTINGS_HEAD,
            Some("1"),
        ),
        row(
            settings,
            "mappings/x.yaml",
            "f/mappings/x.yaml",
            SETTINGS_HEAD,
            Some("2"),
        ),
        row(
            settings,
            "mappings/old.yaml",
            "f/mappings/old.yaml",
            OTHER_SETTINGS_HEAD,
            Some("3"),
        ),
        row(
            settings,
            "repository-settings/a.yaml",
            "f/repository-settings/a.yaml",
            SETTINGS_HEAD,
            None,
        ),
        row(settings, "b.yaml", "f2/b.yaml", SETTINGS_HEAD, Some("4")),
        row(
            LocationKind::Definitions,
            "ceiling.yaml",
            "f/ceiling.yaml",
            SETTINGS_HEAD,
            Some("5"),
        ),
    ];
    let blobs = MemoryBlobs::new();
    let reads = PinnedLocations::new(&rows, &blobs);
    let project = one_repo();
    let commit = RevId(SETTINGS_HEAD.to_owned());
    let list = async |path: &str| {
        reads
            .list(project.settings(), &commit, &repo_path(path))
            .await
    };
    // A row with a sha256 is a file, and one without is known to be absent.
    for path in ["f/config.yaml", "f/mappings/x.yaml", "f2/b.yaml"] {
        let found = Entry {
            path: repo_path(path),
            kind: EntryKind::File,
        };
        let listing = Listing {
            found: Some(found),
            ..Listing::default()
        };
        assert_eq!(list(path).await, Ok(listing), "{path}");
    }
    assert_eq!(
        list("f/repository-settings/a.yaml").await,
        Ok(Listing::default())
    );
    // The rows cannot say what a directory holds, nor what a path without a settings row is: the
    // ceiling, whose present row is a definitions row, the permission tree, and a row at another
    // commit.
    for path in [
        "",
        "f",
        "f/mappings",
        "f/ceiling.yaml",
        "f/permissions",
        "absent",
        "f/mappings/old.yaml",
    ] {
        assert_eq!(
            list(path).await,
            Err(RepoReadError::OutOfRepository),
            "{path}"
        );
    }
    // Nor does a reader without any settings row take the permission tree as empty.
    let reads = PinnedLocations::new(&[], &blobs);
    assert_eq!(
        reads
            .list(project.settings(), &commit, &repo_path("permissions"))
            .await,
        Err(RepoReadError::OutOfRepository)
    );
}

#[tokio::test]
async fn an_out_of_tree_location_takes_its_ref_head() {
    let mut parts = parts("p", &[("o/a", "main")], "o/a");
    parts.definitions.git_ref = BranchName("factory".to_owned());
    let project = ProjectRecord::new(parts).expect("a valid record");
    assert!(!project.in_tree(project.definitions()));
    let host = serve(&project, FACTORY_HEAD);
    let (pins, _) = pinned(&project, &host).await;
    assert_eq!(pins.bases[&key("o--a")], RevId(BASE_A.to_owned()));
    assert_eq!(pins.pins.definitions, RevId(FACTORY_HEAD.to_owned()));
    let definitions = pins
        .rows
        .iter()
        .find(|row| row.document == "definitions.yaml")
        .expect("a definitions row");
    assert_eq!(definitions.commit, RevId(FACTORY_HEAD.to_owned()));
}

#[tokio::test]
async fn a_rate_limit_is_transient_with_the_hosts_wait() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let wait = Duration::from_secs(42);
    host.rate_limit(Some(wait));
    let blobs = MemoryBlobs::new();
    let error = pin_item(&host, &project, &pairs(), &blobs)
        .await
        .expect_err("a rate limit fails the pin");
    assert_eq!(error.class(), "read_rate_limited");
    assert!(error.is_transient());
    assert_eq!(error.retry_after(), Some(wait));
    let attempt = failure(&error);
    assert_eq!(attempt.retry_after, Some(wait));
    assert_eq!(attempt.class, RetryClass::Retryable);

    // A rate limit on a document read, after the heads, is classed the same.
    let host = serve(&project, BASE_A);
    host.fail_with(mintswarm_domain::hosting::RepoReadError::RateLimited { retry_after: None });
    let error = pin_item(&host, &project, &pairs(), &blobs)
        .await
        .expect_err("a rate limit fails the pin");
    assert_eq!(error.class(), "read_rate_limited");
    assert!(error.is_transient());
    assert_eq!(failure(&error).retry_after, None);
}

/// A `config.yaml` the settings location holds alone: the pipeline settings of [`SETTINGS`],
/// kinds in labels mode, and a row for every action, the keeper's slug trusted with `merge`.
fn settings_config_yaml() -> String {
    format!(
        "{SETTINGS}tracker:\n  kinds:\n    source: labels\n  actions:\n    \
         approve_plan: {{ people: issue_owner, apps: [] }}\n    \
         approve_design: {{ people: issue_owner, apps: [] }}\n    \
         approve_decomposition: {{ people: issue_owner, apps: [] }}\n    \
         approve_pr: {{ people: codeowners, apps: [] }}\n    \
         merge: {{ people: none, apps: [mintswarm-dev-keeper] }}\n"
    )
}

#[tokio::test]
async fn a_settings_config_yaml_naming_the_keepers_slug_pins_through_the_pairs() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    for name in ["settings.yaml", "mappings/default.yaml"] {
        host.remove_file("o/a", SETTINGS_HEAD, name);
    }
    host.put_file("o/a", SETTINGS_HEAD, "config.yaml", &settings_config_yaml());

    let (pins, _) = pinned(&project, &host).await;
    assert!(
        !rows_at(&pins, "config.yaml").is_empty(),
        "the split documents are pinned from config.yaml"
    );

    // Pairs that do not name the slug fail the pin, naming it.
    let others = vec![("another-keeper".to_owned(), AppRole::Keeper)];
    let error = pin_item(&host, &project, &others, &MemoryBlobs::new())
        .await
        .expect_err("the slug has no pair");
    assert_eq!(error.class(), "invalid_config");
    let PinError::Config(ProjectConfigError::UnmappedApp { slug, .. }) = &error else {
        panic!("not an unmapped App: {error}");
    };
    assert_eq!(slug, "mintswarm-dev-keeper");
}

#[tokio::test]
async fn a_missing_required_document_is_permanent() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    host.remove_file("o/a", SETTINGS_HEAD, "settings.yaml");
    let blobs = MemoryBlobs::new();
    let error = pin_item(&host, &project, &pairs(), &blobs)
        .await
        .expect_err("a missing settings.yaml fails the pin");
    assert_eq!(error.class(), "missing_document");
    assert!(!error.is_transient());
    assert_eq!(error.location(), Some(LocationKind::Settings));
    assert_eq!(error.document(), Some("settings.yaml"));
    assert_eq!(error.path(), Some("settings.yaml"));
    let attempt = failure(&error);
    assert_eq!(attempt.retry_after, Some(PENDING_RETRY));
    assert_eq!(attempt.class, RetryClass::Retryable);
    let body = failure_body(&error);
    assert_eq!(body["class"], "missing_document");
    assert_eq!(body["location"], "settings");
    assert_eq!(body["document"], "settings.yaml");
    assert_eq!(body["path"], "settings.yaml");

    // An inaccessible repository is permanent too.
    host.inaccessible();
    let error = pin_item(&host, &project, &pairs(), &blobs)
        .await
        .expect_err("an inaccessible repository fails the pin");
    assert_eq!(error.class(), "read_inaccessible");
    assert!(!error.is_transient());
}

#[tokio::test]
async fn every_read_blob_is_stored() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let (pins, blobs) = pinned(&project, &host).await;
    let present: Vec<&str> = pins
        .rows
        .iter()
        .filter_map(|row| row.sha256.as_deref())
        .collect();
    assert_eq!(present.len(), 5);
    for sha256 in &present {
        assert!(
            blobs.contains(sha256).await.expect("the store answers"),
            "{sha256}"
        );
    }
    for text in ["{}\n", REPOSITORY, PLAN_STAGE, MAPPING, SETTINGS] {
        let bytes = blobs
            .get(&sha256_hex(text.as_bytes()))
            .await
            .expect("the store answers");
        assert_eq!(bytes.as_deref(), Some(text.as_bytes()));
    }
}

#[tokio::test]
async fn a_kind_schema_is_read_before_the_first_compile_and_pinned_by_its_sha256() {
    let project = one_repo();
    let schema = r#"{ "type": "object" }"#;
    let text = verdict_pipeline("").replace(
        "  plan: {}\n",
        "  plan: { frontmatter: { schema: kinds/plan.json } }\n",
    );
    let host = serve_program(&project, "judged", &text);
    host.put_file("o/a", BASE_A, ".mintswarm/kinds/plan.json", schema);
    let (pins, blobs) = pinned(&project, &host).await;
    let (_, program) = stored_program(&pins, &blobs).await;
    assert_eq!(
        program.pointer("/manifest/kinds~1plan.json/sha256"),
        Some(&Value::String(sha256_hex(schema.as_bytes())))
    );
    assert_eq!(
        program.pointer("/outputs/write/plan/custom/frontmatter/schema"),
        Some(&Value::String(sha256_hex(schema.as_bytes())))
    );
    check_file(&pins, &blobs, "kinds/plan.json", schema).await;
    check_file(&pins, &blobs, "pipelines/p.yaml", &text).await;
}

#[tokio::test]
async fn valid_definitions_store_the_program_under_its_sha256() {
    let project = one_repo();
    let text = verdict_pipeline("");
    let host = serve_program(&project, "judged", &text);
    let (pins, blobs) = pinned(&project, &host).await;
    let (bytes, _) = stored_program(&pins, &blobs).await;

    // The same definitions compiled against the pinned settings give the same bytes.
    let settings = parse_yaml(&settings_with_mode("judged")).expect("the settings parse");
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![(
                "pipelines/p.yaml".to_owned(),
                parse_yaml(&text).expect("the document parses"),
            )],
            // Every listed file, with the sha256 of the bytes the host serves for it.
            listing: [
                ("definitions.yaml", "{}\n"),
                ("pipelines/p.yaml", text.as_str()),
                ("repositories/o--a.yaml", REPOSITORY),
                ("pipelines/agents/plan.md", PLAN_STAGE),
            ]
            .into_iter()
            .map(|(path, bytes)| (path.to_owned(), sha256_hex(bytes.as_bytes())))
            .collect(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    };
    let repository = parse_yaml(REPOSITORY).expect("the repository document parses");
    let context = LoadContext::from_documents(&settings, &[], &[(key("o--a"), &repository)]);
    let expected = compile(input, &context).expect("the definitions compile");
    assert_eq!(bytes, expected.canonical_bytes());
    assert_eq!(pins.program, Some(expected.sha256()));
    // The pipeline document has a row and a blob, beside the rows of the configuration.
    check_file(&pins, &blobs, "pipelines/p.yaml", &text).await;
    assert_eq!(pins.rows.len(), 4 + 3 + 3 + STAGE_FILES.len() + 1);
}

#[tokio::test]
async fn definitions_that_fail_to_compile_are_refused_with_their_errors() {
    let project = one_repo();
    let cases = [
        ("version: 1\nunknown_key: 1\n", "a schema error"),
        (
            "version: 1\nimports: { pack: base }\n",
            "an imports mapping",
        ),
    ];
    for (text, case) in cases {
        let host = serve_program(&project, "judged", text);
        let blobs = MemoryBlobs::new();
        let error = pin_item(&host, &project, &pairs(), &blobs)
            .await
            .expect_err("definitions that do not compile fail the pin");
        assert_eq!(error.class(), "pipeline_invalid", "{case}");
        assert!(error.is_refused(), "{case}");
        assert!(!error.is_transient(), "{case}");
        assert_eq!(error.location(), Some(LocationKind::Definitions), "{case}");
        assert_eq!(failure(&error).class, RetryClass::Never, "{case}");
        let body = failure_body(&error);
        assert_eq!(body["class"], "pipeline_invalid", "{case}");
        let errors = body["errors"].as_array().expect("an errors list");
        assert!(!errors.is_empty(), "{case}");
        for entry in errors {
            assert!(entry["code"].is_string(), "{case}: {entry}");
            assert_eq!(entry["file"], "pipelines/p.yaml", "{case}: {entry}");
            assert!(entry["message"].is_string(), "{case}: {entry}");
        }
        // Nothing is stored.
        let settings = sha256_hex(settings_with_mode("judged").as_bytes());
        assert!(!blobs.contains(&settings).await.expect("the store answers"));
    }

    // A document that is not YAML.
    let host = serve_program(&project, "judged", "a: [\n");
    let blobs = MemoryBlobs::new();
    let error = pin_item(&host, &project, &pairs(), &blobs)
        .await
        .expect_err("a document that is not YAML fails the pin");
    assert_eq!(error.class(), "pipeline_invalid");
    assert!(error.is_refused());
    assert_eq!(error.document(), Some("pipelines/p.yaml"));
    assert_eq!(failure(&error).class, RetryClass::Never);
    let body = failure_body(&error);
    assert_eq!(body["errors"][0]["code"], "not_yaml");
    assert_eq!(body["errors"][0]["file"], "pipelines/p.yaml");
}

#[tokio::test]
async fn definitions_compile_against_the_ceiling_at_the_definitions_commit() {
    const CEILING: &str = ".mintswarm/ceiling.yaml";
    let project = one_repo();
    let text = "version: 1
agents:
  g: { capabilities: [read, shell] }
actions:
  w: { impl: { kind: agent, agent: g } }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
      - { call: w, as: again }
";
    let host = serve_program(&project, "judged", text);
    host.put_file("o/a", BASE_A, CEILING, "capabilities: [read]\n");
    // A wide ceiling at the settings commit allows nothing.
    host.put_file("o/a", SETTINGS_HEAD, "ceiling.yaml", "{}\n");
    let error = pin_item(&host, &project, &pairs(), &MemoryBlobs::new())
        .await
        .expect_err("an agent beyond the ceiling fails the pin");
    assert_eq!(error.class(), "pipeline_invalid");
    assert!(error.is_refused());
    assert!(!error.is_transient());
    assert_eq!(failure(&error).class, RetryClass::Never);
    let body = failure_body(&error);
    let errors = body["errors"].as_array().expect("an errors list");
    assert_eq!(errors.len(), 1, "{body}");
    assert_eq!(errors[0]["code"], "capability_beyond_ceiling");
    assert_eq!(errors[0]["file"], "pipelines/p.yaml");
    assert_eq!(errors[0]["entry"], "agent g");
    assert_eq!(errors[0]["call_path"], "p/w");
    let message = errors[0]["message"].as_str().expect("a message");
    assert!(message.contains("`shell`"), "{message}");
    assert!(message.contains("p/w, p/again"), "{message}");

    // The same definitions pin once the ceiling at their commit allows the agent.
    host.put_file("o/a", BASE_A, CEILING, "capabilities: [read, shell]\n");
    let (pins, _) = pinned(&project, &host).await;
    assert!(pins.program.is_some());
}

#[tokio::test]
async fn definitions_with_imports_are_refused() {
    let project = one_repo();
    let text = verdict_pipeline("imports:\n  - { pack: \"@acme/base\", version: v1 }\n");
    let host = serve_program(&project, "judged", &text);
    let blobs = MemoryBlobs::new();
    let error = pin_item(&host, &project, &pairs(), &blobs)
        .await
        .expect_err("definitions with imports fail the pin");
    assert_eq!(error.class(), "pipeline_imports");
    assert!(error.is_refused());
    assert_eq!(failure(&error).class, RetryClass::Never);
    let body = failure_body(&error);
    assert_eq!(body["class"], "pipeline_imports");
    assert_eq!(body["errors"][0]["code"], "imports");
    assert_eq!(body["errors"][0]["file"], "pipelines/p.yaml");

    // An empty imports sequence compiles.
    let host = serve_program(&project, "judged", &verdict_pipeline("imports: []\n"));
    let (pins, _) = pinned(&project, &host).await;
    assert!(pins.program.is_some());
}

#[tokio::test]
async fn only_the_documents_and_the_referenced_files_are_read() {
    let project = one_repo();
    let text = fragment_pipeline("agents/w.md");
    let host = serve_program(&project, "judged", &text);
    let fragment = "You write plans.\n";
    host.put_file("o/a", BASE_A, ".mintswarm/agents/w.md", fragment);
    // A listed file no pipeline references, which the host cannot return inline.
    host.put_file("o/a", BASE_A, ".mintswarm/notes/big.bin", "");
    host.fail_file(
        "o/a",
        BASE_A,
        ".mintswarm/notes/big.bin",
        RepoReadError::TooLarge,
    );
    let (pins, blobs) = pinned(&project, &host).await;
    let (_, program) = stored_program(&pins, &blobs).await;
    // The referenced fragment is in the manifest with the sha256 of its bytes.
    assert_eq!(
        program.pointer("/manifest/agents~1w.md/sha256"),
        Some(&Value::String(sha256_hex(fragment.as_bytes())))
    );
    assert_eq!(
        program
            .get("manifest")
            .and_then(Value::as_object)
            .map(|manifest| manifest.len()),
        Some(1)
    );
    // The document and the fragment have a row and a blob each, the unreferenced file none.
    check_file(&pins, &blobs, "pipelines/p.yaml", &text).await;
    check_file(&pins, &blobs, "agents/w.md", fragment).await;
    assert!(rows_at(&pins, ".mintswarm/notes/big.bin").is_empty());
    assert_eq!(pins.rows.len(), 4 + 3 + 3 + STAGE_FILES.len() + 2);

    // A referenced file that cannot be read fails the pin.
    host.fail_file(
        "o/a",
        BASE_A,
        ".mintswarm/agents/w.md",
        RepoReadError::TooLarge,
    );
    let error = pin_item(&host, &project, &pairs(), &MemoryBlobs::new())
        .await
        .expect_err("the referenced file cannot be read");
    assert_eq!(error.class(), "read_too_large");
    assert!(!error.is_refused());
}

#[tokio::test]
async fn no_pipeline_definitions_pin_with_no_program() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    // A file under the location that is not a pipeline document changes nothing.
    host.put_file(
        "o/a",
        BASE_A,
        ".mintswarm/pipelines/README.md",
        "# Pipelines\n",
    );
    let (pins, blobs) = pinned(&project, &host).await;
    assert_eq!(pins.program, None);
    assert_eq!(pins.rows.len(), 4 + 3 + 3 + STAGE_FILES.len());
    let readme = sha256_hex(b"# Pipelines\n");
    assert!(!blobs.contains(&readme).await.expect("the store answers"));
    let (plain, plain_blobs) = pinned(&project, &serve(&project, BASE_A)).await;
    assert_eq!(pins, plain);
    for row in pins.rows.iter().filter_map(|row| row.sha256.as_deref()) {
        assert!(plain_blobs.contains(row).await.expect("the store answers"));
        assert!(blobs.contains(row).await.expect("the store answers"));
    }

    // An unrelated failure has no pipeline errors.
    let host = serve(&project, BASE_A);
    host.remove_file("o/a", SETTINGS_HEAD, "settings.yaml");
    let error = pin_item(&host, &project, &pairs(), &MemoryBlobs::new())
        .await
        .expect_err("a missing settings.yaml fails the pin");
    assert!(!error.is_refused());
    assert_eq!(failure_body(&error)["errors"], Value::Null);
}

#[tokio::test]
async fn a_setting_reference_resolves_at_the_pinned_settings_commit() {
    let project = one_repo();
    let text = verdict_pipeline("");
    let host = serve_program(&project, "judged", &text);
    let (judged, blobs) = pinned(&project, &host).await;
    let (_, program) = stored_program(&judged, &blobs).await;
    let mut modes = Vec::new();
    verdict_modes(&program, &mut modes);
    assert!(!modes.is_empty());
    assert!(modes.iter().all(|mode| mode == "judged"), "{modes:?}");

    // The same definitions with another settings head holding `human`.
    host.set_head("o/a", "mintswarm-settings", OTHER_SETTINGS_HEAD);
    host.put_file(
        "o/a",
        OTHER_SETTINGS_HEAD,
        "settings.yaml",
        &settings_with_mode("human"),
    );
    host.put_file("o/a", OTHER_SETTINGS_HEAD, "mappings/default.yaml", MAPPING);
    let (human, blobs) = pinned(&project, &host).await;
    assert_eq!(human.pins.definitions, judged.pins.definitions);
    assert_ne!(human.program, judged.program);
    let (_, program) = stored_program(&human, &blobs).await;
    let mut modes = Vec::new();
    verdict_modes(&program, &mut modes);
    assert!(!modes.is_empty());
    assert!(modes.iter().all(|mode| mode == "human"), "{modes:?}");
}

#[tokio::test]
async fn a_rate_limited_listing_is_transient_with_the_hosts_wait() {
    let project = one_repo();
    let host = serve_program(&project, "judged", &verdict_pipeline(""));
    let wait = Duration::from_secs(7);
    let error = mintswarm_core::pins::PinError::Definitions {
        path: ".mintswarm".to_owned(),
        error: RepoReadError::RateLimited {
            retry_after: Some(wait),
        },
    };
    assert_eq!(error.class(), "read_rate_limited");
    assert!(error.is_transient());
    assert!(!error.is_refused());
    assert_eq!(error.retry_after(), Some(wait));
    let attempt = failure(&error);
    assert_eq!(attempt.retry_after, Some(wait));
    assert_eq!(attempt.class, RetryClass::Retryable);
    assert_eq!(failure_body(&error)["location"], "definitions");
    assert_eq!(failure_body(&error)["path"], ".mintswarm");
    // A host rate limit fails the pin as transient too.
    host.rate_limit(Some(wait));
    let error = pin_item(&host, &project, &pairs(), &MemoryBlobs::new())
        .await
        .expect_err("a rate limit fails the pin");
    assert!(error.is_transient());
}

#[tokio::test]
async fn a_referenced_stage_file_keeps_its_one_row() {
    let project = one_repo();
    let host = serve_program(
        &project,
        "judged",
        &fragment_pipeline("pipelines/agents/plan.md"),
    );
    let (pins, blobs) = pinned(&project, &host).await;
    check_file(&pins, &blobs, "pipelines/agents/plan.md", PLAN_STAGE).await;
    // Only the pipeline document adds a row.
    assert_eq!(pins.rows.len(), 4 + 3 + 3 + STAGE_FILES.len() + 1);
}

#[tokio::test]
async fn a_referenced_file_gets_a_row_beside_a_settings_row_with_its_path() {
    let mut parts = parts("p", &[("o/a", "main")], "o/a");
    let settings = parts.settings.as_mut().expect("a settings location");
    settings.path = ".mintswarm".to_owned();
    let project = ProjectRecord::new(parts).expect("a valid record");
    let text = fragment_pipeline("mappings/default.yaml");
    let host = serve_program(&project, "judged", &text);
    host.put_file(
        "o/a",
        SETTINGS_HEAD,
        ".mintswarm/settings.yaml",
        &settings_with_mode("judged"),
    );
    let path = ".mintswarm/mappings/default.yaml";
    host.put_file("o/a", SETTINGS_HEAD, path, MAPPING);
    let fragment = "The mapping the writer is told about.\n";
    host.put_file("o/a", BASE_A, path, fragment);
    let (pins, blobs) = pinned(&project, &host).await;
    let row = |location, commit: &str, text: &str| ConfigRow {
        location,
        document: "mappings/default.yaml".to_owned(),
        path: RepoPath(path.as_bytes().to_vec()),
        commit: RevId(commit.to_owned()),
        sha256: Some(sha256_hex(text.as_bytes())),
    };
    assert_eq!(
        rows_at(&pins, path),
        [
            &row(LocationKind::Definitions, BASE_A, fragment),
            &row(LocationKind::Settings, SETTINGS_HEAD, MAPPING),
        ]
    );
    for text in [fragment, MAPPING] {
        let bytes = blobs.get(&sha256_hex(text.as_bytes())).await;
        assert_eq!(
            bytes.expect("the store answers").as_deref(),
            Some(text.as_bytes())
        );
    }
}

/// [`serve_program`] with the definitions split from a `config.yaml` that holds [`REPOSITORY`],
/// with no `definitions.yaml` and no repository file beside it.
fn serve_split(project: &ProjectRecord, text: &str) -> FakeHost {
    let host = serve_program(project, "judged", text);
    for name in ["definitions.yaml", "repositories/o--a.yaml"] {
        host.remove_file("o/a", BASE_A, &format!(".mintswarm/{name}"));
    }
    host.put_file("o/a", BASE_A, ".mintswarm/config.yaml", REPOSITORY);
    host
}

#[tokio::test]
async fn a_referenced_config_yaml_the_definitions_are_split_from_adds_no_row() {
    let project = one_repo();
    let (plain, _) = pinned(&project, &serve_split(&project, &verdict_pipeline(""))).await;
    let text = fragment_pipeline("config.yaml");
    let (pins, blobs) = pinned(&project, &serve_split(&project, &text)).await;
    let configuration = |pins: &ItemPins| -> Vec<ConfigRow> {
        pins.rows
            .iter()
            .filter(|row| row.document != "pipelines/p.yaml")
            .cloned()
            .collect()
    };
    assert_eq!(configuration(&pins), configuration(&plain));
    assert_eq!(pins.rows.len(), plain.rows.len());
    // Each document of the split carries the file's path and sha256, and its bytes are stored.
    let sha256 = sha256_hex(REPOSITORY.as_bytes());
    let split = rows_at(&pins, ".mintswarm/config.yaml");
    assert_eq!(split.len(), 2);
    assert!(
        split
            .iter()
            .all(|row| row.sha256.as_deref() == Some(sha256.as_str()))
    );
    assert!(blobs.contains(&sha256).await.expect("the store answers"));
}

#[tokio::test]
async fn a_referenced_file_with_the_name_of_a_split_document_fails_the_pin() {
    let project = one_repo();
    let name = "repositories/o--a.yaml";
    let path = ".mintswarm/repositories/o--a.yaml";
    let collide = || {
        let host = serve_split(&project, &fragment_pipeline(name));
        host.put_file("o/a", BASE_A, path, REPOSITORY_B);
        host
    };
    // The store refuses every put, so a pin that stored a blob first would fail as
    // `blob_refused`.
    let blobs = MemoryBlobs::with_limit(0);
    let error = pin_item(&collide(), &project, &pairs(), &blobs)
        .await
        .expect_err("the name is taken");
    assert_eq!(
        failure_body(&error),
        json!({
            "class": "document_name_taken",
            "location": "definitions",
            "document": name,
            "path": path,
            "errors": null,
        })
    );
    assert!(!error.is_transient());
    assert!(!error.is_refused());
    let attempt = failure(&error);
    assert_eq!(attempt.class, RetryClass::Retryable);
    assert_eq!(attempt.retry_after, Some(PENDING_RETRY));

    let refused = pin_item(&serve(&project, BASE_A), &project, &pairs(), &blobs)
        .await
        .expect_err("the store refuses every put");
    assert_eq!(refused.class(), "blob_refused");

    // Renaming the file and its reference frees the name.
    let host = collide();
    host.remove_file("o/a", BASE_A, path);
    host.put_file("o/a", BASE_A, ".mintswarm/agents/web.yaml", REPOSITORY_B);
    let text = fragment_pipeline("agents/web.yaml");
    host.put_file("o/a", BASE_A, PIPELINE, &text);
    let (pins, blobs) = pinned(&project, &host).await;
    check_file(&pins, &blobs, "agents/web.yaml", REPOSITORY_B).await;

    // So does finishing the move to `definitions.yaml`: the file is the repository document.
    let host = collide();
    host.put_file("o/a", BASE_A, ".mintswarm/definitions.yaml", "{}\n");
    let (pins, blobs) = pinned(&project, &host).await;
    check_file(&pins, &blobs, name, REPOSITORY_B).await;
}

#[tokio::test]
async fn a_mapping_only_a_pipeline_references_is_not_read_as_a_settings_document() {
    // Definitions and settings share the repository, the ref and the path, so the commit too.
    let shared = |mapping: &str| {
        let mut parts = parts("p", &[("o/a", "main")], "o/a");
        parts.settings = Some(parts.definitions.clone());
        parts.trackers[0].mapping = MappingName::new(mapping).expect("a mapping name");
        ProjectRecord::new(parts).expect("a valid record")
    };
    let project = shared("default");
    let host = serve_program(&project, "judged", &fragment_pipeline("mappings/x.yaml"));
    for (name, text) in [
        ("settings.yaml", settings_with_mode("judged").as_str()),
        ("mappings/default.yaml", MAPPING),
        ("mappings/x.yaml", MAPPING),
    ] {
        host.put_file("o/a", BASE_A, &format!(".mintswarm/{name}"), text);
    }
    let (pins, blobs) = pinned(&project, &host).await;
    check_file(&pins, &blobs, "mappings/x.yaml", MAPPING).await;
    let reads = PinnedLocations::new(&pins.rows, &blobs);
    let tracker = TrackerKey::new("o--a").expect("a tracker key");
    let mapping = load_tracker_mapping(&reads, &project, &tracker, &pins.pins.settings)
        .await
        .expect("the pinned mapping reads");
    assert_eq!(mapping.source().name, "mappings/default.yaml");

    // A tracker pointed at the mapping after the pin finds no settings row for it.
    let moved = shared("x");
    let error = load_tracker_mapping(&reads, &moved, &tracker, &pins.pins.settings)
        .await
        .expect_err("the mapping was not pinned");
    assert!(
        matches!(error, ProjectConfigError::MissingMapping { .. }),
        "{error:?}"
    );
    assert!(reads.failure().is_none());
}

/// The path and the text of a grant of `agent` for `shell`, under the name its matcher asks for.
fn grant(agent: &str, effect: &str, text: &str) -> (String, String) {
    let name = shell(text).file_name();
    let path = format!("permissions/{agent}/shell/{name}");
    (path, rule(effect, text))
}

/// The text of a rule file.
fn rule(effect: &str, text: &str) -> String {
    format!("version: 1\neffect: {effect}\nmatch: \"{text}\"\n")
}

fn shell(text: &str) -> Matcher {
    Matcher::parse(Capability::Shell, text, false).expect("a matcher")
}

/// The policy `pins` records, read back from `blobs` and checked against its sha256.
async fn stored_policy(pins: &ItemPins, blobs: &MemoryBlobs) -> Policy {
    let sha256 = pins.policy.as_deref().expect("a policy is recorded");
    let bytes = blobs.get(sha256).await.expect("the store answers");
    let bytes = bytes.expect("the policy is stored");
    assert_eq!(sha256_hex(&bytes), sha256);
    let policy: Policy = serde_json::from_slice(&bytes).expect("the policy reads");
    assert_eq!(policy.canonical_bytes(), bytes);
    policy
}

/// The error of pinning `project` on `host`, with a store that refuses every put: a pin that
/// stored a blob before it failed would fail as `blob_refused`.
async fn refused_pin(host: &FakeHost, project: &ProjectRecord) -> PinError {
    let error = pin_item(host, project, &pairs(), &MemoryBlobs::with_limit(0)).await;
    error.expect_err("the pin fails")
}

/// Checks that `error` is of `class`, permanent, and retried after [`PENDING_RETRY`] rather than
/// refused. Returns its body.
fn check_retried(error: &PinError, class: &str) -> Value {
    assert_eq!(error.class(), class, "{error}");
    assert!(!error.is_transient() && !error.is_refused(), "{error}");
    let attempt = failure(error);
    assert_eq!(attempt.retry_after, Some(PENDING_RETRY));
    assert_eq!(attempt.class, RetryClass::Retryable);
    failure_body(error)
}

#[tokio::test]
async fn the_policy_holds_the_capabilities_the_ceiling_and_the_grants_with_their_sources() {
    const CEILING: &str = "capabilities: [read, shell]\ndeny:\n  shell: [ssh]\n\
                           credentials: [registry]\nnetwork: { hosts: [index.crates.io] }\n";
    let project = one_repo();
    let host = serve(&project, BASE_A);
    host.put_file("o/a", BASE_A, ".mintswarm/ceiling.yaml", CEILING);
    // A stage file at the settings commit declares nothing.
    let other = PLAN_STAGE.replace("read, shell", "edit");
    for path in [
        "pipelines/agents/plan.md",
        ".mintswarm/pipelines/agents/plan.md",
    ] {
        host.put_file("o/a", SETTINGS_HEAD, path, &other);
    }
    let deny = grant("plan", "deny", "git push");
    let allow = grant("plan", "allow", "cargo test");
    for (path, text) in [&deny, &allow] {
        host.put_file("o/a", SETTINGS_HEAD, path, text);
    }
    let pinned = pin_item(&host, &project, &pairs(), &MemoryBlobs::new()).await;
    assert_eq!(pinned.expect("the item pins").dropped, []);
    let (pins, blobs) = self::pinned(&project, &host).await;
    let policy = stored_policy(&pins, &blobs).await;

    // The ceiling's deny cites the ceiling's row.
    let [row] = rows_at(&pins, ".mintswarm/ceiling.yaml")[..] else {
        panic!("one row for the ceiling");
    };
    let policy_rule = |text: &str, source| PolicyRule {
        capability: Capability::Shell,
        matcher: shell(text),
        source,
    };
    let source = |(path, text): &(String, String)| RuleSource::Grant {
        path: path.clone(),
        blob: sha256_hex(text.as_bytes()),
    };
    let ceiling = RuleSource::Ceiling {
        path: String::from_utf8(row.path.0.clone()).expect("a text path"),
        blob: row.sha256.clone().expect("the ceiling is present"),
    };
    let expected = AgentPolicy {
        capabilities: [Capability::Read, Capability::Shell].into(),
        deny: vec![
            policy_rule("ssh", ceiling),
            policy_rule("git push", source(&deny)),
        ],
        allow: vec![policy_rule("cargo test", source(&allow))],
        credentials: vec!["registry".to_owned()],
        network: Network {
            hosts: vec!["index.crates.io".to_owned()],
        },
    };
    let agents: Vec<_> = policy.agents().collect();
    assert_eq!(agents, [("plan", &expected)]);

    // A grant has no row and no blob of its own.
    for (path, text) in [&deny, &allow] {
        assert!(rows_at(&pins, path).is_empty());
        let sha256 = sha256_hex(text.as_bytes());
        assert!(!blobs.contains(&sha256).await.expect("the store answers"));
    }

    // The same inputs give the same sha256, and a changed grant another.
    assert_eq!(self::pinned(&project, &host).await.0.policy, pins.policy);
    let exact = format!("{}exact: true\n", allow.1);
    let name = Matcher::parse(Capability::Shell, "cargo test", true)
        .expect("a matcher")
        .file_name();
    host.remove_file("o/a", SETTINGS_HEAD, &allow.0);
    let path = format!("permissions/plan/shell/{name}");
    host.put_file("o/a", SETTINGS_HEAD, &path, &exact);
    let (changed, _) = self::pinned(&project, &host).await;
    assert_ne!(changed.policy, pins.policy);
    assert_eq!(changed.rows, pins.rows);
}

#[tokio::test]
async fn a_project_without_grants_or_a_ceiling_has_a_policy_of_its_capabilities() {
    let project = one_repo();
    let (pins, blobs) = pinned(&project, &serve(&project, BASE_A)).await;
    let policy = stored_policy(&pins, &blobs).await;
    let plan = policy.agent("plan").expect("the agent");
    assert_eq!(plan.capabilities.len(), 2);
    assert!(plan.deny.is_empty() && plan.allow.is_empty());
}

#[tokio::test]
async fn the_grants_of_a_settings_directory_are_read_by_their_paths_under_it() {
    let mut parts = parts("p", &[("o/a", "main")], "o/a");
    let settings = parts.settings.as_mut().expect("a settings location");
    settings.path = ".mintswarm".to_owned();
    let project = ProjectRecord::new(parts).expect("a valid record");
    let host = serve(&project, BASE_A);
    let (path, text) = grant("plan", "deny", "git push");
    for (name, text) in [
        ("settings.yaml", SETTINGS),
        ("mappings/default.yaml", MAPPING),
        (path.as_str(), text.as_str()),
    ] {
        let file = format!(".mintswarm/{name}");
        host.put_file("o/a", SETTINGS_HEAD, &file, text);
    }
    // One at the root of the repository is not in the settings location.
    let (outside, text) = grant("plan", "deny", "rm");
    host.put_file("o/a", SETTINGS_HEAD, &outside, &text);
    let (pins, blobs) = pinned(&project, &host).await;
    let policy = stored_policy(&pins, &blobs).await;
    let denies = &policy.agent("plan").expect("the agent").deny;
    let paths: Vec<_> = denies.iter().map(|rule| rule.source.path()).collect();
    assert_eq!(paths, [path]);

    // A link on the way to the permission tree.
    host.put_entry("o/a", SETTINGS_HEAD, ".mintswarm", EntryKind::Link);
    let body = check_retried(&refused_pin(&host, &project).await, "not_plain_file");
    assert_eq!(body["errors"][0]["file"], ".mintswarm");
}

#[tokio::test]
async fn an_agent_beyond_the_ceiling_and_a_deny_that_does_not_parse_fail_the_pin() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    host.put_file(
        "o/a",
        BASE_A,
        ".mintswarm/ceiling.yaml",
        "capabilities: [read]\n",
    );
    let body = check_retried(&refused_pin(&host, &project).await, "policy_invalid");
    let errors = body["errors"].as_array().expect("an errors list");
    assert_eq!(errors.len(), 1, "{body}");
    assert_eq!(errors[0]["code"], "CapabilityBeyondCeiling");
    assert_eq!(errors[0]["file"], ".mintswarm/pipelines/agents/plan.md");
    assert_eq!(errors[0]["agent"], "plan");
    assert!(
        errors[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("shell"))
    );

    let host = serve(&project, BASE_A);
    let path = "permissions/plan/shell/x.yaml";
    host.put_file("o/a", SETTINGS_HEAD, path, &rule("deny", "git *"));
    // A tolerated error beside it is not among the pin's.
    let stray = grant("nobody", "deny", "git push");
    host.put_file("o/a", SETTINGS_HEAD, &stray.0, &stray.1);
    let body = check_retried(&refused_pin(&host, &project).await, "policy_invalid");
    let errors = body["errors"].as_array().expect("an errors list");
    assert_eq!(errors.len(), 1, "{body}");
    assert_eq!(errors[0]["code"], "BadMatcher");
    assert_eq!(errors[0]["file"], path);
    assert_eq!(errors[0]["agent"], "plan");

    // So does a path the listing should not have given.
    let outside = PinError::Policy(vec![BuildError {
        file: "elsewhere/x.yaml".to_owned(),
        agent: None,
        effect: None,
        problem: BuildProblem::UnreadableRule("no path of the tree".to_owned()),
    }]);
    let body = check_retried(&outside, "policy_invalid");
    assert_eq!(body["errors"][0]["agent"], Value::Null);
}

#[tokio::test]
async fn a_tolerated_error_drops_its_grant_and_keeps_a_deny_that_still_guards() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    host.put_file(
        "o/a",
        BASE_A,
        ".mintswarm/ceiling.yaml",
        "deny:\n  shell: [ssh]\n",
    );
    let put = |path: &str, text: &str| host.put_file("o/a", SETTINGS_HEAD, path, text);
    let mut expected = Vec::new();
    let mut drops = |(path, text): (String, String), agent: Option<&str>, effect, code| {
        put(&path, &text);
        expected.push((path, agent.map(str::to_owned), effect, code));
    };
    let (allow, deny) = (Some(Effect::Allow), Some(Effect::Deny));
    let file = |path: &str, text: String| (path.to_owned(), text);
    let plan = Some("plan");
    let unknown = grant("nobody", "deny", "git push");
    drops(unknown, Some("nobody"), deny, "UnknownAgent");
    let bash = file("permissions/plan/bash/x.yaml", rule("deny", "rm"));
    drops(bash, plan, deny, "UnknownCapability");
    let bad = file("permissions/plan/shell/bad.yaml", rule("allow", "git *"));
    drops(bad, plan, allow, "BadMatcher");
    let misnamed = file("permissions/plan/shell/name.yaml", rule("allow", "make"));
    drops(misnamed, plan, allow, "MisnamedRule");
    let shadowed = grant("plan", "allow", "ssh host");
    drops(shadowed, plan, allow, "DenyShadowed");
    let unreadable = file("permissions/plan/shell/no.yaml", "effect: allow\n".into());
    drops(unreadable, plan, allow, "UnreadableRule");
    let stray = file("permissions/README.md", "Grants.\n".into());
    drops(stray, None, None, "UnreadableRule");
    // Kept: a deny under another name, and one the ceiling covers.
    put("permissions/plan/shell/kept.yaml", &rule("deny", "rm"));
    let redundant = grant("plan", "deny", "ssh other");
    put(&redundant.0, &redundant.1);

    let blobs = MemoryBlobs::new();
    let pinned = pin_item(&host, &project, &pairs(), &blobs).await;
    let pinned = pinned.expect("the item pins");
    let mut found: Vec<_> = pinned
        .dropped
        .iter()
        .map(|grant| {
            let code = grant.errors[0].code();
            (grant.path.clone(), grant.agent.clone(), grant.effect, code)
        })
        .collect();
    let sort = |list: &mut Vec<(String, _, _, _)>| list.sort_by(|a, b| a.0.cmp(&b.0));
    sort(&mut found);
    sort(&mut expected);
    assert_eq!(found, expected);

    let policy = stored_policy(&pinned.pins, &blobs).await;
    let plan = policy.agent("plan").expect("the agent");
    let denies: Vec<String> = plan.deny.iter().map(|r| r.matcher.to_string()).collect();
    assert_eq!(denies.len(), 3, "{denies:?}");
    for kept in ["ssh", "rm", "ssh other"] {
        assert!(denies.iter().any(|deny| deny == kept), "{denies:?}");
    }
    assert!(plan.allow.is_empty());

    let dropped: &DroppedGrant = pinned
        .dropped
        .iter()
        .find(|grant| grant.agent.as_deref() == Some("nobody"))
        .expect("the grant of no agent");
    let body = dropped_body(dropped);
    assert_eq!(body["path"], dropped.path.as_str());
    assert_eq!(body["agent"], "nobody");
    assert_eq!(body["effect"], "deny");
    assert_eq!(body["errors"][0]["code"], "UnknownAgent");
    assert!(body["errors"][0]["message"].is_string());
}

#[tokio::test]
async fn no_entry_that_may_be_a_limit_is_skipped() {
    const STAGE: &str = ".mintswarm/pipelines/agents/plan.md";
    let project = one_repo();
    let cases = [
        (BASE_A, STAGE, "definitions"),
        (BASE_A, ".mintswarm/pipelines/agents", "definitions"),
        (SETTINGS_HEAD, "permissions", "settings"),
        (SETTINGS_HEAD, "permissions/plan/shell/x.yaml", "settings"),
        (SETTINGS_HEAD, "permissions/plan", "settings"),
    ];
    for (commit, path, location) in cases {
        for kind in [EntryKind::Link, EntryKind::Submodule] {
            let host = serve(&project, BASE_A);
            host.put_entry("o/a", commit, path, kind);
            let error = refused_pin(&host, &project).await;
            let body = check_retried(&error, "not_plain_file");
            assert_eq!(body["location"], location, "{path}");
            let errors = body["errors"].as_array().expect("an errors list");
            assert_eq!(errors.len(), 1, "{body}");
            assert_eq!(errors[0]["code"], "not_plain_file");
            assert_eq!(errors[0]["file"], path);
        }
    }

    // A directory in a stage file's place, and a file in the tree's.
    let host = serve(&project, BASE_A);
    host.remove_file("o/a", BASE_A, STAGE);
    host.put_file("o/a", BASE_A, &format!("{STAGE}/x"), "x");
    let body = check_retried(&refused_pin(&host, &project).await, "not_plain_file");
    assert_eq!(body["errors"][0]["file"], STAGE);
    let host = serve(&project, BASE_A);
    host.put_file("o/a", SETTINGS_HEAD, "permissions", "x");
    check_retried(&refused_pin(&host, &project).await, "not_plain_file");
}

#[tokio::test]
async fn a_listed_file_that_reads_as_absent_fails_the_pin() {
    let project = one_repo();
    for name in [
        "pipelines/agents/plan.md",
        "tenets.yaml",
        "definitions.yaml",
    ] {
        let host = serve(&project, BASE_A);
        // The documents to split, which the loader takes when `definitions.yaml` reads as absent.
        host.put_file("o/a", BASE_A, ".mintswarm/config.yaml", REPOSITORY);
        // A deny that is lost with its agent.
        let (path, text) = grant("plan", "deny", "git push");
        host.put_file("o/a", SETTINGS_HEAD, &path, &text);
        let path = format!(".mintswarm/{name}");
        host.remove_file("o/a", BASE_A, &path);
        // Absent in the listing too, it is a file the project does not have.
        pinned(&project, &host).await;

        host.put_entry("o/a", BASE_A, &path, EntryKind::File);
        let error = refused_pin(&host, &project).await;
        let body = check_retried(&error, "read_unexpected");
        assert_eq!(body["location"], "definitions", "{name}");
        assert_eq!(body["path"], path.as_str());
    }
}

#[tokio::test]
async fn a_stage_file_that_does_not_parse_fails_the_pin() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    host.put_file(
        "o/a",
        BASE_A,
        ".mintswarm/pipelines/agents/plan.md",
        "# Plan\n",
    );
    let error = refused_pin(&host, &project).await;
    let body = check_retried(&error, "stage_invalid");
    assert_eq!(body["location"], "definitions");
    assert_eq!(body["path"], ".mintswarm/pipelines/agents/plan.md");
    assert_eq!(body["errors"][0]["code"], "stage_invalid");
    assert_eq!(
        body["errors"][0]["file"],
        ".mintswarm/pipelines/agents/plan.md"
    );
}

#[tokio::test]
async fn a_grant_that_cannot_be_read_fails_the_pin_and_keeps_the_hosts_wait() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    let (path, text) = grant("plan", "deny", "git push");
    host.put_file("o/a", SETTINGS_HEAD, &path, &text);
    let wait = Some(Duration::from_secs(42));
    let limited = RepoReadError::RateLimited { retry_after: wait };
    host.fail_file("o/a", SETTINGS_HEAD, &path, limited);
    let error = refused_pin(&host, &project).await;
    assert_eq!(error.class(), "read_rate_limited");
    assert!(error.is_transient() && !error.is_refused());
    assert_eq!(failure(&error).retry_after, wait);
    assert_eq!(error.location(), Some(LocationKind::Settings));
    assert_eq!(error.path(), Some(path.as_str()));

    host.fail_file("o/a", SETTINGS_HEAD, &path, RepoReadError::TooLarge);
    let error = refused_pin(&host, &project).await;
    let body = check_retried(&error, "read_too_large");
    assert_eq!(body["errors"], Value::Null);
}

/// The fragment the digest tests' pipeline references.
const FRAGMENT: &str = "agents/w.md";

/// A host serving [`one_repo`] with its definitions at `base`, its settings at `settings`, the
/// pipeline document `pipeline`, the fragment [`FRAGMENT`] as `fragment`, and `settings.yaml`
/// with the approval knob as given.
fn serve_digest(
    base: &str,
    settings_head: &str,
    pipeline: &str,
    fragment: &str,
    settings: &str,
) -> FakeHost {
    let project = one_repo();
    let host = FakeHost::new();
    host.set_head("o/a", "main", base);
    host.set_head("o/a", "mintswarm-settings", settings_head);
    let defs = |name: &str| format!(".mintswarm/{name}");
    host.put_file("o/a", base, &defs("definitions.yaml"), "{}\n");
    for repository in project.repositories() {
        host.put_file(
            "o/a",
            base,
            &defs(&format!("repositories/{}.yaml", repository.repo_key)),
            REPOSITORY,
        );
    }
    host.put_file("o/a", base, &defs("pipelines/agents/plan.md"), PLAN_STAGE);
    host.put_file("o/a", base, PIPELINE, pipeline);
    host.put_file("o/a", base, &defs(FRAGMENT), fragment);
    host.put_file("o/a", settings_head, "settings.yaml", settings);
    host.put_file("o/a", settings_head, "mappings/default.yaml", MAPPING);
    host
}

/// What the digest tests serve unless a test changes it.
struct Served {
    pipeline: String,
    fragment: String,
    settings: String,
}

impl Served {
    fn new() -> Self {
        Self {
            pipeline: fragment_pipeline(FRAGMENT),
            fragment: "You write plans.\n".to_owned(),
            settings: settings_with_mode("judged"),
        }
    }

    fn host(&self) -> FakeHost {
        self.host_at(BASE_A, SETTINGS_HEAD)
    }

    fn host_at(&self, base: &str, settings_head: &str) -> FakeHost {
        serve_digest(
            base,
            settings_head,
            &self.pipeline,
            &self.fragment,
            &self.settings,
        )
    }
}

/// The pins `host` gives [`one_repo`], with their program.
async fn pinned_program(host: &FakeHost) -> (ItemPins, Option<CompiledProgram>) {
    let (pins, blobs) = pinned(&one_repo(), host).await;
    let program = match &pins.program {
        Some(sha256) => {
            let bytes = blobs
                .get(sha256)
                .await
                .expect("the store answers")
                .expect("the program is stored");
            Some(CompiledProgram::from_canonical_bytes(&bytes).expect("the program reads"))
        }
        None => None,
    };
    (pins, program)
}

/// The definitions digest of the pins `host` gives [`one_repo`].
async fn digest_of(host: &FakeHost) -> String {
    definitions_digest(&pinned(&one_repo(), host).await.0.rows)
}

#[tokio::test]
async fn the_digest_is_64_hex_characters_and_moves_with_each_document_it_covers() {
    let served = Served::new();
    let base = digest_of(&served.host()).await;
    assert_eq!(base.len(), 64);
    assert!(
        base.bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    );

    let pipeline = Served {
        pipeline: format!("{}# changed\n", served.pipeline),
        ..Served::new()
    };
    assert_ne!(
        digest_of(&pipeline.host()).await,
        base,
        "a pipeline document"
    );
    let fragment = Served {
        fragment: "You write better plans.\n".to_owned(),
        ..Served::new()
    };
    assert_ne!(digest_of(&fragment.host()).await, base, "a referenced file");
    let settings = Served {
        settings: format!("{}# changed\n", served.settings),
        ..Served::new()
    };
    assert_ne!(digest_of(&settings.host()).await, base, "settings.yaml");

    let host = served.host();
    let path = "repository-settings/o--a.yaml";
    host.put_file("o/a", SETTINGS_HEAD, path, REPOSITORY_SETTINGS);
    let present = digest_of(&host).await;
    assert_ne!(present, base, "a repository settings document that appears");
    host.put_file(
        "o/a",
        SETTINGS_HEAD,
        path,
        "actions:\n  merge: { people: none, apps: [keeper] }\n",
    );
    let changed = digest_of(&host).await;
    assert_ne!(
        changed, present,
        "a repository settings document that changes"
    );
    host.remove_file("o/a", SETTINGS_HEAD, path);
    assert_eq!(
        digest_of(&host).await,
        base,
        "a repository settings document that goes"
    );
}

#[tokio::test]
async fn the_digest_moves_when_a_referenced_file_appears_or_goes() {
    let served = Served::new();
    let (pins, _) = pinned_program(&served.host()).await;
    let base = definitions_digest(&pins.rows);
    let without: Vec<ConfigRow> = pins
        .rows
        .iter()
        .filter(|row| row.document != FRAGMENT)
        .cloned()
        .collect();
    assert_eq!(without.len() + 1, pins.rows.len(), "the fragment has a row");
    assert_ne!(definitions_digest(&without), base, "the file goes");
    let mut absent = pins.rows.clone();
    for row in absent.iter_mut().filter(|row| row.document == FRAGMENT) {
        row.sha256 = None;
    }
    assert_ne!(definitions_digest(&absent), base, "the file is absent");
    assert_ne!(
        definitions_digest(&absent),
        definitions_digest(&without),
        "an absent row is not a missing one"
    );

    // Pinned: a pipeline that references a second file, which then has a row.
    let two = format!("{FRAGMENT}, agents/x.md");
    let host = Served {
        pipeline: fragment_pipeline(&two),
        ..Served::new()
    }
    .host();
    host.put_file("o/a", BASE_A, ".mintswarm/agents/x.md", "Also this.\n");
    let (more, _) = pinned_program(&host).await;
    assert!(more.rows.iter().any(|row| row.document == "agents/x.md"));
    let added: Vec<ConfigRow> = more
        .rows
        .iter()
        .filter(|row| row.document != "agents/x.md")
        .cloned()
        .collect();
    assert_ne!(
        definitions_digest(&more.rows),
        definitions_digest(&added),
        "the file appears"
    );
}

#[tokio::test]
async fn the_digest_leaves_out_trust_and_the_commits() {
    let served = Served::new();
    let base = digest_of(&served.host()).await;
    let host = served.host();
    host.put_file("o/a", SETTINGS_HEAD, "trust.yaml", TRUST);
    assert_eq!(digest_of(&host).await, base, "trust.yaml appears");
    host.put_file(
        "o/a",
        SETTINGS_HEAD,
        "trust.yaml",
        "ingest:\n  trusted:\n    labels: [other]\n",
    );
    assert_eq!(digest_of(&host).await, base, "trust.yaml changes");

    // The same content at other definitions and settings commits.
    let moved = served.host_at(BASE_B, OTHER_SETTINGS_HEAD);
    let (pins, _) = pinned(&one_repo(), &moved).await;
    assert_eq!(pins.pins.definitions, RevId(BASE_B.to_owned()));
    assert_eq!(pins.pins.settings, RevId(OTHER_SETTINGS_HEAD.to_owned()));
    assert_eq!(definitions_digest(&pins.rows), base);

    // Any order of the rows.
    let mut reversed = pins.rows.clone();
    reversed.reverse();
    assert_ne!(reversed, pins.rows);
    assert_eq!(definitions_digest(&reversed), base);
}

#[tokio::test]
async fn fresh_pins_cover_their_program_and_pins_without_its_files_do_not() {
    let (pins, program) = pinned_program(&Served::new().host()).await;
    let program = program.expect("the definitions compile");
    assert!(rows_cover_program(&pins.rows, Some(&program)));

    let without = |keep: &dyn Fn(&ConfigRow) -> bool| -> Vec<ConfigRow> {
        pins.rows.iter().filter(|row| keep(row)).cloned().collect()
    };
    let no_documents =
        without(&|row| !row.document.starts_with("pipelines/") || !row.document.ends_with(".yaml"));
    assert!(no_documents.len() < pins.rows.len());
    assert!(
        !rows_cover_program(&no_documents, Some(&program)),
        "pins taken before the pipeline documents had rows"
    );
    let no_fragment = without(&|row| row.document != FRAGMENT);
    assert!(
        !rows_cover_program(&no_fragment, Some(&program)),
        "a referenced file's row is missing"
    );
    let mut changed = pins.rows.clone();
    for row in changed.iter_mut().filter(|row| row.document == FRAGMENT) {
        row.sha256 = Some("0".repeat(64));
    }
    assert!(
        !rows_cover_program(&changed, Some(&program)),
        "a referenced file's sha256 differs"
    );
    assert!(
        !rows_cover_program(&pins.rows, None),
        "pipeline documents with no program"
    );
}

#[tokio::test]
async fn pins_with_no_program_and_no_pipeline_documents_cover_it() {
    let project = one_repo();
    let (pins, _) = pinned(&project, &serve(&project, BASE_A)).await;
    assert_eq!(pins.program, None);
    assert!(rows_cover_program(&pins.rows, None));
}
