//! `pin_item` against the fake host: the bases and location commits it pins, the rows of the
//! documents it reads, absent optional documents and files, the blobs it stores, the compiled
//! program of the pipeline definitions, and how its failures are classed, retried or refused.
//! Only error classes and codes are checked.

#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{LoadContextFromConfig, LocationKind, STAGE_FILES, parse_yaml};
use mintswarm_core::blob::{BlobStore, MemoryBlobs};
use mintswarm_core::executor::pin::{failure, failure_body};
use mintswarm_core::pins::{ItemPins, pin_item};
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::pipeline::load::{DocumentSet, LoadContext, LoadInput, compile};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::vcs::{BranchName, RepoPath};
use serde_json::Value;

const BASE_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SETTINGS_HEAD: &str = "5555555555555555555555555555555555555555";
const FACTORY_HEAD: &str = "ffffffffffffffffffffffffffffffffffffffff";

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n      limits: { files: 10, lines: 500, new_files: 5 }\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";
const REPOSITORY_B: &str = "components:\n  web:\n    paths: [\"web/**\"]\n";
const MAPPING: &str = "kinds:\n  source: labels\n";
const PLAN_STAGE: &str = "# Plan\n";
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
/// branch heads, the settings ref's head, the documents and `stages/plan.md`.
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
    host.put_file("o/a", definitions, &defs("stages/plan.md"), PLAN_STAGE);
    host.put_file("o/a", SETTINGS_HEAD, "settings.yaml", SETTINGS);
    host.put_file("o/a", SETTINGS_HEAD, "mappings/default.yaml", MAPPING);
    host
}

async fn pinned(project: &ProjectRecord, host: &FakeHost) -> (ItemPins, MemoryBlobs) {
    let blobs = MemoryBlobs::new();
    let pins = pin_item(host, project, &blobs)
        .await
        .expect("the item pins");
    (pins, blobs)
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
    // Four documents, two absent optional settings documents, three single files and the
    // stage files.
    assert_eq!(pins.rows.len(), 4 + 2 + 3 + STAGE_FILES.len());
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
            "stages/plan.md",
            LocationKind::Definitions,
            ".mintswarm/stages/plan.md",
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
    for name in STAGE_FILES.iter().filter(|name| **name != "stages/plan.md") {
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
    let error = pin_item(&host, &project, &blobs)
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
    let error = pin_item(&host, &project, &blobs)
        .await
        .expect_err("a rate limit fails the pin");
    assert_eq!(error.class(), "read_rate_limited");
    assert!(error.is_transient());
    assert_eq!(failure(&error).retry_after, None);
}

#[tokio::test]
async fn a_missing_required_document_is_permanent() {
    let project = one_repo();
    let host = serve(&project, BASE_A);
    host.remove_file("o/a", SETTINGS_HEAD, "settings.yaml");
    let blobs = MemoryBlobs::new();
    let error = pin_item(&host, &project, &blobs)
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
    let error = pin_item(&host, &project, &blobs)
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
                ("stages/plan.md", PLAN_STAGE),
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
    // The pipeline document is read, not stored as a row.
    assert!(
        pins.rows
            .iter()
            .all(|row| row.document != "pipelines/p.yaml")
    );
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
        let error = pin_item(&host, &project, &blobs)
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
    let error = pin_item(&host, &project, &blobs)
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
async fn definitions_with_imports_are_refused() {
    let project = one_repo();
    let text = verdict_pipeline("imports:\n  - { pack: \"@acme/base\", version: v1 }\n");
    let host = serve_program(&project, "judged", &text);
    let blobs = MemoryBlobs::new();
    let error = pin_item(&host, &project, &blobs)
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
    let text = verdict_pipeline("").replace(
        "writer: { model: m1 }",
        "writer: { model: m1, fragments: [agents/w.md] }",
    );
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

    // A referenced file that cannot be read fails the pin.
    host.fail_file(
        "o/a",
        BASE_A,
        ".mintswarm/agents/w.md",
        RepoReadError::TooLarge,
    );
    let error = pin_item(&host, &project, &MemoryBlobs::new())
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
    let (plain, plain_blobs) = pinned(&project, &serve(&project, BASE_A)).await;
    assert_eq!(pins, plain);
    for row in pins.rows.iter().filter_map(|row| row.sha256.as_deref()) {
        assert!(plain_blobs.contains(row).await.expect("the store answers"));
        assert!(blobs.contains(row).await.expect("the store answers"));
    }

    // An unrelated failure has no pipeline errors.
    let host = serve(&project, BASE_A);
    host.remove_file("o/a", SETTINGS_HEAD, "settings.yaml");
    let error = pin_item(&host, &project, &MemoryBlobs::new())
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
    let error = pin_item(&host, &project, &MemoryBlobs::new())
        .await
        .expect_err("a rate limit fails the pin");
    assert!(error.is_transient());
}
