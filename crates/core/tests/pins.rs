//! `pin_item` against the fake host: the bases and location commits it pins, the rows of the
//! documents it reads, absent optional documents and files, the blobs it stores, and how its
//! failures are classed and retried. Only error classes are checked.

#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{LocationKind, STAGE_FILES};
use mintswarm_core::blob::{BlobStore, MemoryBlobs};
use mintswarm_core::executor::pin::{failure, failure_body};
use mintswarm_core::pins::{ItemPins, pin_item};
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::vcs::{BranchName, RepoPath};

const BASE_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SETTINGS_HEAD: &str = "5555555555555555555555555555555555555555";
const FACTORY_HEAD: &str = "ffffffffffffffffffffffffffffffffffffffff";

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n      limits: { files: 10, lines: 500, new_files: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";
const REPOSITORY_B: &str = "components:\n  web:\n    paths: [\"web/**\"]\n";
const MAPPING: &str = "kinds:\n  source: labels\n";
const PLAN_STAGE: &str = "# Plan\n";
const TRUST: &str = "ingest:\n  trusted:\n    labels: [mintswarm]\n";
const REPOSITORY_SETTINGS: &str = "actions:\n  merge: { people: none, apps: [] }\n";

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
