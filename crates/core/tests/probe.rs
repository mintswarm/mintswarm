//! `probe_project` against the fake host: coverage by role, role-less and public source
//! trackers, location refs and the orphan branch offer, the presence reads and the full load with
//! one entry per document, the repository settings and App-role checks, each tracker's checks
//! for both roles with its serves report and refusal, the labels-mode expansion, several failures
//! in one run, and a passing project with or without warnings. Only variants, subjects, classes
//! and counts are checked.
//!
//! The report's longest wait, its transient test and its entries' check names and subjects. The
//! hold: the rerun signals of location pushes and installation events, and the probe loop under
//! paused time, recording each verdict the admission lookup waits on, rerunning after a run
//! that failed only on transient reads, counting each run as a poll by its result, and counting
//! a rerun's transient reads as retries and its rate-limited requests by resource, item-less.

#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::{Action, LocationKind, Trust, TrustPermission};
use mintswarm_core::pins::{HostedRepo, PinHost};
use mintswarm_core::probe::{
    Credential, Missing, MissingCapability, NotRun, NotRunReason, ProbeCheck, ProbeFailure,
    ProbeRead, ProbeReport, ProbeReruns, ProbeRun, ProbeVerdict, ProbeWarning, ProjectProbeHost,
    RepositoryFacts, probe_loop, probe_project,
};
use mintswarm_core::testing::host::{FakeHost, ProbeCall};
use mintswarm_core::testing::project::parts;
use mintswarm_core::totals::{
    OPERATIONAL, POLLS, PollResult, PollSource, Polls, SeriesValue, Totals, TotalsObserver,
};
use mintswarm_core::watch::{
    AdmissionLookup, AdmissionSettings, ComponentNames, Normalised, ProjectActions,
    ProjectAdmission, Senders, SettingsAdmission, TRANSIENT_RETRY_MIN, normalise,
};
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::{InstallationId, MappingName, RepoKey, RevId, TrackerKey};
use mintswarm_domain::project::{
    AppRole, CodeRepository, Installation, ProjectParts, ProjectRecord, Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::{Kinds, Login};
use mintswarm_domain::vcs::{BranchName, Listing, RepoPath};
use mintswarm_github::observe::{Observed, Operation, Outcome, RateResource, RequestObserver};
use mintswarm_github::{IssuesReadable, RepoInstallation};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;

/// The code repository, tracker and location repository of the record [`base_parts`] builds.
const REPO: &str = "acme/widgets";
/// A second repository on the same account.
const GADGETS: &str = "acme/gadgets";
/// The definitions location's head.
const DEFINITIONS_HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The settings location's head.
const SETTINGS_HEAD: &str = "5555555555555555555555555555555555555555";
/// The installation every entry of [`base_parts`] names.
const INSTALLATION: i64 = 7;
/// Every permission a passing tracker needs.
const FULL: &[(&str, &str)] = &[
    ("contents", "read"),
    ("issues", "write"),
    ("metadata", "read"),
];

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
/// The state section of every mapping, in field mode.
const STATE: &str = "state:
  source: field
  field: msw-state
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
";
/// The kinds of every mapping, in `issue_types` mode.
const KINDS: &str = "kinds:
  design: { issue_type: Design }
  plan: { issue_type: Plan }
  implementation: { issue_type: Task }
";
/// The issue types of every account.
const ISSUE_TYPES: &[&str] = &["Design", "Plan", "Task"];
/// The component each code repository declares, by its place in the record.
const COMPONENTS: [&str; 3] = ["api", "web", "cli"];
/// A repository settings document that trusts no App.
const REPOSITORY_SETTINGS: &str = "actions:\n  merge: { people: none, apps: [] }\n";

/// The mapping of a passing tracker.
fn mapping() -> String {
    format!("{KINDS}{STATE}")
}

fn repo_key(text: &str) -> RepoKey {
    RepoKey::new(text).expect("a repo key")
}

fn tracker_key(text: &str) -> TrackerKey {
    TrackerKey::new(text).expect("a tracker key")
}

/// The key of the tracker [`base_parts`] builds.
fn tracking_key() -> TrackerKey {
    tracker_key("acme--widgets")
}

/// An installation `id` on `acme` with `role`.
fn installation(id: i64, role: Option<AppRole>) -> Installation {
    Installation {
        host: Host::Github,
        id: InstallationId(id),
        account: Login("acme".to_owned()),
        role,
    }
}

/// Names installation `id` on every repository, tracker and location of `parts`.
fn name_installation(parts: &mut ProjectParts, id: i64) {
    let id = Some(InstallationId(id));
    for repository in &mut parts.repositories {
        repository.installation_id = id.clone();
    }
    for tracker in &mut parts.trackers {
        tracker.installation_id = id.clone();
    }
    parts.definitions.installation_id = id.clone();
    if let Some(settings) = &mut parts.settings {
        settings.installation_id = id.clone();
    }
    parts.memories.installation_id = id;
}

/// The parts of a record whose code repositories are `repositories`, each on `main`, tracked on
/// [`REPO`] with both locations there, every entry naming the keeper's installation
/// [`INSTALLATION`].
fn base_parts(repositories: &[&str]) -> ProjectParts {
    let repositories: Vec<(&str, &str)> = repositories.iter().map(|repo| (*repo, "main")).collect();
    let mut parts = parts("p", &repositories, REPO);
    parts.installations = vec![installation(INSTALLATION, Some(AppRole::Keeper))];
    name_installation(&mut parts, INSTALLATION);
    parts
}

fn build(parts: ProjectParts) -> ProjectRecord {
    ProjectRecord::new(parts).expect("a valid project record")
}

/// The record of one code repository [`REPO`], [`base_parts`] as it is.
fn one_repo() -> ProjectRecord {
    build(base_parts(&[REPO]))
}

/// `name` under the location path `path`.
fn under(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

/// The settings location's commit in a host [`serve_passing`] serves: the definitions head when
/// both locations are on one repository and ref.
fn settings_commit(record: &ProjectRecord) -> &'static str {
    let definitions = record.definitions();
    let settings = record.settings();
    if definitions.repository == settings.repository && definitions.git_ref == settings.git_ref {
        DEFINITIONS_HEAD
    } else {
        SETTINGS_HEAD
    }
}

/// Every repository the record names, with the installation it names: the code repositories,
/// the trackers and both locations.
fn named(record: &ProjectRecord) -> Vec<(String, Option<InstallationId>)> {
    let mut named: Vec<(String, Option<InstallationId>)> = record
        .repositories()
        .iter()
        .map(|repository| {
            (
                repository.repository.clone(),
                repository.installation_id.clone(),
            )
        })
        .collect();
    named.extend(
        record
            .trackers()
            .iter()
            .map(|tracker| (tracker.locator.clone(), tracker.installation_id.clone())),
    );
    for location in [record.definitions(), record.settings()] {
        named.push((
            location.repository.clone(),
            location.installation_id.clone(),
        ));
    }
    named
}

/// A host that serves everything a passing `record` needs: the keys of the bee and the keeper,
/// each role installation on every repository that names it with [`FULL`], issues enabled and
/// readable and no labels on every tracker and location repository, [`ISSUE_TYPES`] on every
/// account, both location heads, and every document. A role-less installation is left to the
/// test.
fn serve_passing(record: &ProjectRecord) -> FakeHost {
    let host = FakeHost::new();
    serve_passing_on(&host, record);
    host
}

/// [`serve_passing`] on `host`, which may already serve another record.
fn serve_passing_on(host: &FakeHost, record: &ProjectRecord) {
    host.set_held_apps(&[AppRole::Bee, AppRole::Keeper]);
    for (repository, id) in named(record) {
        let role = id.as_ref().and_then(|id| {
            record
                .installations()
                .iter()
                .find(|installation| installation.id == *id)
                .and_then(|installation| installation.role)
        });
        if let (Some(id), Some(role)) = (id, role) {
            host.set_installation(role, &repository, id.0, FULL);
        }
        host.set_has_issues(&repository, true);
        host.set_issues_readable(&repository, IssuesReadable::Readable);
        host.set_labels(&repository, &[]);
        let owner = repository.split_once('/').map_or("", |(owner, _)| owner);
        host.set_issue_types(owner, ISSUE_TYPES);
    }
    let definitions = record.definitions();
    host.set_head(
        &definitions.repository,
        &definitions.git_ref.0,
        DEFINITIONS_HEAD,
    );
    let settings = record.settings();
    let settings_at = settings_commit(record);
    host.set_head(&settings.repository, &settings.git_ref.0, settings_at);
    let defs = |name: &str| under(&definitions.path, name);
    host.put_file(
        &definitions.repository,
        DEFINITIONS_HEAD,
        &defs("definitions.yaml"),
        "{}\n",
    );
    for (repository, component) in record.repositories().iter().zip(COMPONENTS) {
        host.put_file(
            &definitions.repository,
            DEFINITIONS_HEAD,
            &defs(&format!("repositories/{}.yaml", repository.repo_key)),
            &format!("components:\n  {component}:\n    paths: [\"{component}/**\"]\n"),
        );
    }
    let set = |name: &str, text: &str| {
        host.put_file(
            &settings.repository,
            settings_at,
            &under(&settings.path, name),
            text,
        );
    };
    set("settings.yaml", SETTINGS);
    for tracker in record.trackers() {
        set(&format!("mappings/{}.yaml", tracker.mapping), &mapping());
    }
    for repository in record.repositories() {
        set(
            &format!("repository-settings/{}.yaml", repository.repo_key),
            REPOSITORY_SETTINGS,
        );
    }
}

/// Puts `text` at `name` under the settings location of `record`, as [`serve_passing`] serves it.
fn put_setting(host: &FakeHost, record: &ProjectRecord, name: &str, text: &str) {
    let settings = record.settings();
    host.put_file(
        &settings.repository,
        settings_commit(record),
        &under(&settings.path, name),
        text,
    );
}

/// Removes `name` under the settings location of `record`.
fn remove_setting(host: &FakeHost, record: &ProjectRecord, name: &str) {
    let settings = record.settings();
    host.remove_file(
        &settings.repository,
        settings_commit(record),
        &under(&settings.path, name),
    );
}

/// Puts `text` at `name` under the definitions location of `record`.
fn put_definition(host: &FakeHost, record: &ProjectRecord, name: &str, text: &str) {
    let definitions = record.definitions();
    host.put_file(
        &definitions.repository,
        DEFINITIONS_HEAD,
        &under(&definitions.path, name),
        text,
    );
}

async fn probe(record: &ProjectRecord, host: &FakeHost) -> ProbeReport {
    probe_project(record, host, &[]).await
}

/// The failures that are about coverage.
fn coverage_failures(report: &ProbeReport) -> Vec<&ProbeFailure> {
    report
        .failures
        .iter()
        .filter(|failure| {
            matches!(
                failure,
                ProbeFailure::NotCovered { .. } | ProbeFailure::NotShownCovered { .. }
            )
        })
        .collect()
}

/// The not-run entries of the checks a failed load leaves, each for `reason`.
fn after_load(reason: &NotRunReason) -> Vec<NotRun> {
    [
        ProbeCheck::RepositorySettings,
        ProbeCheck::AppRoles,
        ProbeCheck::ComponentLabels,
    ]
    .into_iter()
    .map(|check| NotRun {
        check,
        reason: reason.clone(),
    })
    .collect()
}

/// The keeper's credential for installation [`INSTALLATION`], minted for `repository`.
fn keeper_credential(repository: &str) -> Credential {
    Credential {
        app: AppRole::Keeper,
        installation: InstallationId(INSTALLATION),
        repository: HostedRepo {
            host: Host::Github,
            repository: repository.to_owned(),
        },
    }
}

/// The serves report of `tracker`.
fn serves_of<'a>(
    report: &'a ProbeReport,
    tracker: &TrackerKey,
) -> &'a mintswarm_core::probe::ServesReport {
    report
        .serves
        .iter()
        .find(|serves| serves.tracker == *tracker)
        .expect("the tracker has a serves report")
}

fn code_repository(repository: &str) -> CodeRepository {
    CodeRepository {
        repo_key: repo_key(&repository.replace('/', "--")),
        host: Host::Github,
        repository: repository.to_owned(),
        installation_id: Some(InstallationId(INSTALLATION)),
        setup: ProjectSetup::new(BranchName("main".to_owned())).expect("a work branch"),
    }
}

#[tokio::test]
async fn passing_project_passes_with_or_without_warnings() {
    let record = one_repo();
    let host = serve_passing(&record);
    let report = probe(&record, &host).await;
    assert_eq!(report.failures, []);
    assert_eq!(report.warnings, []);
    assert_eq!(report.not_run, []);
    assert!(report.passed());
    assert_eq!(report.serves.len(), 1);
    assert_eq!(
        report.serves[0].serves,
        [TrackerRole::Tracking, TrackerRole::Source]
    );

    let labelled = format!(
        "{}components:\n  source: labels\n  label: \"component:{{name}}\"\n",
        mapping()
    );
    put_setting(&host, &record, "mappings/default.yaml", &labelled);
    let report = probe(&record, &host).await;
    assert_eq!(report.failures, []);
    assert_eq!(report.warnings.len(), 1);
    assert!(report.passed());
}

#[tokio::test]
async fn missing_settings_ref_fails_with_the_orphan_branch_offer() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.remove_head(REPO, "mintswarm-settings");
    let report = probe(&record, &host).await;
    assert!(!report.passed());
    assert_eq!(report.failures.len(), 1, "{:?}", report.failures);
    let ProbeFailure::MissingRef {
        kinds,
        repository,
        git_ref,
        offer,
    } = &report.failures[0]
    else {
        panic!("a missing ref: {:?}", report.failures[0]);
    };
    assert_eq!(kinds, &[LocationKind::Settings]);
    assert_eq!(repository, REPO);
    assert_eq!(git_ref.0, "mintswarm-settings");
    assert_eq!(offer.repository, REPO);
    assert_eq!(offer.branch.0, "mintswarm-settings");
    let heads: Vec<ProbeCall> = host
        .probe_calls()
        .into_iter()
        .filter(|call| call.read == ProbeRead::BranchHead)
        .collect();
    assert_eq!(heads.len(), 2);
    for call in heads {
        assert_eq!(call.credential, Some(keeper_credential(REPO)));
    }
}

#[tokio::test]
async fn unreadable_location_repository_is_unreachable() {
    let mut parts = base_parts(&[REPO]);
    parts.settings.as_mut().expect("settings").repository = "acme/settings".to_owned();
    let record = build(parts);
    let host = serve_passing(&record);
    host.fail_probe_read(
        ProbeRead::RepositoryFacts,
        "acme/settings",
        RepoReadError::Inaccessible,
    );
    let report = probe(&record, &host).await;
    let unreachable: Vec<&ProbeFailure> = report
        .failures
        .iter()
        .filter(|failure| matches!(failure, ProbeFailure::Unreachable { .. }))
        .collect();
    assert_eq!(
        unreachable,
        [&ProbeFailure::Unreachable {
            kinds: vec![LocationKind::Settings],
            repository: "acme/settings".to_owned(),
            class: "read_inaccessible",
        }]
    );
    assert!(
        !report
            .failures
            .iter()
            .any(|failure| matches!(failure, ProbeFailure::MissingRef { .. }))
    );
}

#[tokio::test]
async fn missing_repository_file_fails_naming_the_repo_key() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.remove_file(
        REPO,
        DEFINITIONS_HEAD,
        ".mintswarm/repositories/acme--widgets.yaml",
    );
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::MissingRepositoryFile {
            repo_key: repo_key("acme--widgets"),
        }]
    );
}

#[tokio::test]
async fn uncovered_tracker_fails_naming_the_repository() {
    let mut parts = base_parts(&[REPO]);
    parts.trackers[0].locator = "acme/tracker".to_owned();
    let record = build(parts);
    let host = serve_passing(&record);
    host.remove_installation(AppRole::Keeper, "acme/tracker");
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::NotCovered {
            repository: "acme/tracker".to_owned(),
            installation: Some(InstallationId(INSTALLATION)),
            class: None,
        }]
    );
    let serves = serves_of(&report, &tracking_key());
    assert_eq!(serves.serves, []);
    assert_eq!(
        serves.missing,
        [
            Missing {
                role: TrackerRole::Tracking,
                capability: MissingCapability::NotCovered,
            },
            Missing {
                role: TrackerRole::Source,
                capability: MissingCapability::NotCovered,
            },
        ]
    );
}

#[tokio::test]
async fn uncovered_code_and_location_repositories_fail_naming_them() {
    let mut parts = base_parts(&[REPO]);
    parts.repositories.push(code_repository(GADGETS));
    parts.settings.as_mut().expect("settings").repository = "acme/settings".to_owned();
    let record = build(parts);
    let host = serve_passing(&record);
    for repository in [GADGETS, "acme/settings"] {
        host.set_installation(AppRole::Keeper, repository, 8, FULL);
    }
    let report = probe(&record, &host).await;
    assert_eq!(
        coverage_failures(&report),
        [
            &ProbeFailure::NotCovered {
                repository: GADGETS.to_owned(),
                installation: Some(InstallationId(INSTALLATION)),
                class: None,
            },
            &ProbeFailure::NotCovered {
                repository: "acme/settings".to_owned(),
                installation: Some(InstallationId(INSTALLATION)),
                class: None,
            },
        ]
    );
    assert!(report.not_run.contains(&NotRun {
        check: ProbeCheck::LocationRef {
            kinds: vec![LocationKind::Settings],
        },
        reason: NotRunReason::NotCovered,
    }));
}

#[tokio::test]
async fn missing_repository_settings_fails_naming_the_repo_key() {
    let record = one_repo();
    let host = serve_passing(&record);
    remove_setting(&host, &record, "repository-settings/acme--widgets.yaml");
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::MissingRepositorySettings {
            repo_key: repo_key("acme--widgets"),
        }]
    );
}

#[tokio::test]
async fn public_source_passes_coverage_with_its_targets_token() {
    let mut parts = base_parts(&[REPO]);
    parts.trackers.push(Tracker {
        tracker_key: tracker_key("public"),
        kind: Host::Github,
        locator: "other/public".to_owned(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Source,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: Some(tracking_key()),
    });
    let record = build(parts);
    let host = serve_passing(&record);
    let report = probe(&record, &host).await;
    assert_eq!(coverage_failures(&report), Vec::<&ProbeFailure>::new());
    assert!(report.passed(), "{:?}", report.failures);
    let readable: Vec<ProbeCall> = host
        .probe_calls()
        .into_iter()
        .filter(|call| call.read == ProbeRead::IssuesReadable && call.repository == "other/public")
        .collect();
    assert_eq!(readable.len(), 1);
    assert_eq!(readable[0].credential, Some(keeper_credential(REPO)));
    let public = serves_of(&report, &tracker_key("public"));
    assert_eq!(public.serves, [TrackerRole::Source]);
    assert_eq!(
        public.missing,
        [Missing {
            role: TrackerRole::Tracking,
            capability: MissingCapability::NotCovered,
        }]
    );
    // Only the source read is made on the public tracker's repository.
    let reads: Vec<ProbeRead> = host
        .probe_calls()
        .into_iter()
        .filter(|call| call.repository == "other/public")
        .map(|call| call.read)
        .collect();
    assert_eq!(reads, [ProbeRead::IssuesReadable]);
}

#[tokio::test]
async fn roleless_installation_read_by_a_held_key_covers() {
    let mut parts = base_parts(&[REPO]);
    parts.installations = vec![installation(INSTALLATION, None)];
    let record = build(parts);
    let host = serve_passing(&record);
    host.set_installation(AppRole::Keeper, REPO, INSTALLATION, FULL);
    let report = probe(&record, &host).await;
    assert_eq!(report.failures, []);
    assert!(report.passed());
    let calls = host.probe_calls();
    assert!(calls.contains(&ProbeCall {
        read: ProbeRead::Installation,
        repository: REPO.to_owned(),
        app: AppRole::Bee,
        credential: None,
    }));
    let credentialed: Vec<&ProbeCall> = calls
        .iter()
        .filter(|call| call.credential.is_some())
        .collect();
    assert!(!credentialed.is_empty());
    for call in credentialed {
        assert_eq!(call.credential, Some(keeper_credential(REPO)), "{call:?}");
    }
}

#[tokio::test]
async fn roleless_installation_no_key_reads_is_not_shown_covered() {
    let mut parts = base_parts(&[REPO]);
    parts.repositories.push(code_repository(GADGETS));
    parts.installations = vec![installation(INSTALLATION, None)];
    let record = build(parts);
    let host = serve_passing(&record);
    let report = probe(&record, &host).await;
    assert!(!report.passed());
    assert_eq!(
        coverage_failures(&report),
        [&ProbeFailure::NotShownCovered {
            installation: InstallationId(INSTALLATION),
            repositories: vec![REPO.to_owned(), GADGETS.to_owned()],
            class: None,
        }]
    );
}

#[tokio::test]
async fn tracking_tracker_refused_with_each_reason() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.set_has_issues(REPO, false);
    host.set_installation(
        AppRole::Keeper,
        REPO,
        INSTALLATION,
        &[("contents", "read"), ("issues", "read")],
    );
    put_setting(&host, &record, "mappings/default.yaml", "{}\n");
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::TrackerRefused {
            tracker: tracking_key(),
            role: TrackerRole::Tracking,
            reasons: vec![
                MissingCapability::IssuesDisabled,
                MissingCapability::NoIssuesWrite,
                MissingCapability::NoMetadataRead,
                MissingCapability::NoKinds,
                MissingCapability::NoState,
            ],
        }]
    );

    let host = serve_passing(&record);
    host.set_issue_types("acme", &["Design", "Plan"]);
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::TrackerRefused {
            tracker: tracking_key(),
            role: TrackerRole::Tracking,
            reasons: vec![MissingCapability::IssueTypesMissing {
                names: vec!["Task".to_owned()],
            }],
        }]
    );
}

#[tokio::test]
async fn unresolved_role_is_a_warning_only() {
    let mut parts = base_parts(&[REPO]);
    parts.installations = vec![installation(INSTALLATION, None)];
    let record = build(parts);
    let host = serve_passing(&record);
    host.set_installation(AppRole::Keeper, REPO, INSTALLATION, FULL);
    put_setting(
        &host,
        &record,
        "repository-settings/acme--widgets.yaml",
        "actions:\n  merge: { people: none, apps: [keeper] }\n",
    );
    let report = probe(&record, &host).await;
    assert_eq!(
        report.warnings,
        [ProbeWarning::UnresolvedRole {
            action: Action::Merge,
            repo_key: repo_key("acme--widgets"),
            repository: REPO.to_owned(),
            role: AppRole::Keeper,
        }]
    );
    assert!(report.passed(), "{:?}", report.failures);
}

/// A mapping whose components are in labels mode as `component:{name}`.
fn component_labels_mapping() -> String {
    format!(
        "{}components:\n  source: labels\n  label: \"component:{{name}}\"\n",
        mapping()
    )
}

#[tokio::test]
async fn labels_mode_missing_label_warns_or_refuses() {
    let record = one_repo();
    let host = serve_passing(&record);
    put_setting(
        &host,
        &record,
        "mappings/default.yaml",
        &component_labels_mapping(),
    );
    let report = probe(&record, &host).await;
    assert_eq!(
        report.warnings,
        [ProbeWarning::LabelsToCreate {
            tracker: tracking_key(),
            labels: vec!["component:api".to_owned()],
        }]
    );
    assert!(report.passed());

    host.set_labels(REPO, &["Component:API"]);
    let report = probe(&record, &host).await;
    assert_eq!(report.warnings, []);

    host.set_labels(REPO, &[]);
    host.set_installation(
        AppRole::Keeper,
        REPO,
        INSTALLATION,
        &[("issues", "read"), ("metadata", "read")],
    );
    let report = probe(&record, &host).await;
    assert_eq!(report.warnings, []);
    let [
        ProbeFailure::TrackerRefused {
            tracker, reasons, ..
        },
    ] = report.failures.as_slice()
    else {
        panic!("one refusal: {:?}", report.failures);
    };
    assert_eq!(*tracker, tracking_key());
    assert!(reasons.contains(&MissingCapability::LabelsMissing {
        labels: vec!["component:api".to_owned()],
    }));
}

#[tokio::test]
async fn labels_mode_names_each_components_per_name_label() {
    let record = one_repo();
    let host = serve_passing(&record);
    let text = format!(
        "{}components:\n  source: labels\n  label: \"{{name}}\"\n  labels:\n    api: \"svc:api\"\n",
        mapping()
    );
    put_setting(&host, &record, "mappings/default.yaml", &text);
    let report = probe(&record, &host).await;
    assert_eq!(
        report.warnings,
        [ProbeWarning::LabelsToCreate {
            tracker: tracking_key(),
            labels: vec!["svc:api".to_owned()],
        }]
    );
    host.set_labels(REPO, &["SVC:api"]);
    assert_eq!(probe(&record, &host).await.warnings, []);
}

#[tokio::test]
async fn labels_mode_expands_verdicts_and_fields() {
    let record = one_repo();
    let host = serve_passing(&record);
    let text = format!(
        "{}plan_verdict:\n  source: labels\n  label: \"msw-plan:{{option}}\"\n\
         short_title:\n  source: labels\n  label: \"t:{{option}}\"\n\
         fields:\n  size:\n    source: labels\n    label: \"effort:{{option}}\"\n    default: M\n    options:\n\
         \x20     XS:  {{ range: XS }}\n      S:   {{ range: S }}\n      M:   {{ range: M }}\n\
         \x20     L:   {{ range: L }}\n      XL:  {{ range: XL }}\n      2XL: {{ range: 2XL }}\n\
         \x20     3XL: {{ range: 3XL }}\n      4XL: {{ range: 4XL }}\n",
        mapping()
    );
    put_setting(&host, &record, "mappings/default.yaml", &text);
    let report = probe(&record, &host).await;
    assert_eq!(report.failures, []);
    let [ProbeWarning::LabelsToCreate { labels, .. }] = report.warnings.as_slice() else {
        panic!("one label warning: {:?}", report.warnings);
    };
    assert!(labels.contains(&"msw-plan:safe".to_owned()), "{labels:?}");
    assert!(labels.contains(&"effort:XL".to_owned()), "{labels:?}");
    assert!(
        !labels.iter().any(|label| label.starts_with("t:")),
        "{labels:?}"
    );
    assert_eq!(labels.len(), 5 + 8, "{labels:?}");
}

#[tokio::test]
async fn source_with_unreadable_issues_fails_naming_it() {
    let mut parts = base_parts(&[REPO]);
    parts.trackers.push(Tracker {
        tracker_key: tracker_key("source"),
        kind: Host::Github,
        locator: "acme/source".to_owned(),
        field_account: None,
        installation_id: Some(InstallationId(INSTALLATION)),
        role: TrackerRole::Source,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: Some(tracking_key()),
    });
    let record = build(parts);
    let host = serve_passing(&record);
    host.set_issues_readable("acme/source", IssuesReadable::Refused { status: 403 });
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::TrackerRefused {
            tracker: tracker_key("source"),
            role: TrackerRole::Source,
            reasons: vec![MissingCapability::IssuesUnreadable { status: 403 }],
        }]
    );
}

#[tokio::test]
async fn missing_mapping_fails_naming_tracker_and_mapping() {
    let record = one_repo();
    let host = serve_passing(&record);
    remove_setting(&host, &record, "mappings/default.yaml");
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::MissingMapping {
            tracker: tracking_key(),
            mapping: MappingName::new("default").expect("a mapping name"),
        }]
    );
    assert!(
        serves_of(&report, &tracking_key())
            .missing
            .contains(&Missing {
                role: TrackerRole::Tracking,
                capability: MissingCapability::MappingUnavailable,
            })
    );
}

#[tokio::test]
async fn document_not_loading_names_location_and_document() {
    let record = one_repo();
    let host = serve_passing(&record);
    put_setting(&host, &record, "settings.yaml", "pipeline: [\n");
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::DocumentNotLoaded {
            location: Some(LocationKind::Settings),
            document: "settings.yaml".to_owned(),
            class: "invalid_config",
        }]
    );
    assert_eq!(
        report.not_run,
        after_load(&NotRunReason::DocumentsNotLoaded)
    );
}

#[tokio::test]
async fn a_broken_mapping_the_load_does_not_reach_is_never_silent() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.remove_file(
        REPO,
        DEFINITIONS_HEAD,
        ".mintswarm/repositories/acme--widgets.yaml",
    );
    put_setting(&host, &record, "mappings/default.yaml", "kinds: [\n");
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [
            ProbeFailure::MissingRepositoryFile {
                repo_key: repo_key("acme--widgets"),
            },
            ProbeFailure::DocumentNotLoaded {
                location: Some(LocationKind::Settings),
                document: "mappings/default.yaml".to_owned(),
                class: "invalid_config",
            },
        ]
    );
}

#[tokio::test]
async fn duplicate_component_fails_naming_it() {
    let record = build(base_parts(&[REPO, GADGETS]));
    let host = serve_passing(&record);
    put_definition(
        &host,
        &record,
        "repositories/acme--gadgets.yaml",
        "components:\n  api:\n    paths: [\"gadgets/**\"]\n",
    );
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [ProbeFailure::DuplicateComponent {
            component: "api".to_owned(),
        }]
    );
}

#[tokio::test]
async fn several_failures_one_entry_each() {
    let mut parts = base_parts(&[REPO, GADGETS]);
    parts.trackers.push(Tracker {
        tracker_key: tracker_key("source"),
        kind: Host::Github,
        locator: "acme/source".to_owned(),
        field_account: None,
        installation_id: Some(InstallationId(INSTALLATION)),
        role: TrackerRole::Source,
        mapping: MappingName::new("source").expect("a mapping name"),
        target: Some(tracking_key()),
    });
    let record = build(parts);
    let host = serve_passing(&record);
    host.remove_file(
        REPO,
        DEFINITIONS_HEAD,
        ".mintswarm/repositories/acme--widgets.yaml",
    );
    remove_setting(&host, &record, "mappings/default.yaml");
    host.set_installation(AppRole::Keeper, GADGETS, 8, FULL);
    host.set_issues_readable("acme/source", IssuesReadable::Refused { status: 403 });
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [
            ProbeFailure::NotCovered {
                repository: GADGETS.to_owned(),
                installation: Some(InstallationId(INSTALLATION)),
                class: None,
            },
            ProbeFailure::MissingRepositoryFile {
                repo_key: repo_key("acme--widgets"),
            },
            ProbeFailure::MissingMapping {
                tracker: tracking_key(),
                mapping: MappingName::new("default").expect("a mapping name"),
            },
            ProbeFailure::TrackerRefused {
                tracker: tracker_key("source"),
                role: TrackerRole::Source,
                reasons: vec![MissingCapability::IssuesUnreadable { status: 403 }],
            },
        ]
    );
    assert_eq!(
        report.not_run,
        after_load(&NotRunReason::DocumentsNotLoaded)
    );
}

#[tokio::test]
async fn serves_report_lists_both_roles() {
    let mut parts = base_parts(&[REPO]);
    parts.trackers.push(Tracker {
        tracker_key: tracker_key("source"),
        kind: Host::Github,
        locator: "acme/source".to_owned(),
        field_account: None,
        installation_id: Some(InstallationId(INSTALLATION)),
        role: TrackerRole::Source,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: Some(tracking_key()),
    });
    let record = build(parts);
    let host = serve_passing(&record);
    host.set_installation(
        AppRole::Keeper,
        "acme/source",
        INSTALLATION,
        &[("issues", "read"), ("metadata", "read")],
    );
    let report = probe(&record, &host).await;
    assert_eq!(report.failures, []);
    assert!(report.passed());
    let tracking = serves_of(&report, &tracking_key());
    assert_eq!(
        tracking.serves,
        [TrackerRole::Tracking, TrackerRole::Source]
    );
    assert_eq!(tracking.missing, []);
    let source = serves_of(&report, &tracker_key("source"));
    assert_eq!(source.serves, [TrackerRole::Source]);
    assert_eq!(
        source.missing,
        [Missing {
            role: TrackerRole::Tracking,
            capability: MissingCapability::NoIssuesWrite,
        }]
    );
}

#[tokio::test]
async fn settings_on_work_branch_is_accepted() {
    let mut parts = base_parts(&[REPO]);
    let settings = parts.settings.as_mut().expect("settings");
    settings.git_ref = BranchName("main".to_owned());
    settings.path = ".mintswarm".to_owned();
    let record = build(parts);
    let host = serve_passing(&record);
    let report = probe(&record, &host).await;
    assert_eq!(report.failures, []);
    assert_eq!(report.warnings, []);
    assert!(report.passed());
}

#[tokio::test]
async fn two_broken_repository_files_get_one_entry_each() {
    let record = build(base_parts(&[REPO, GADGETS]));
    let host = serve_passing(&record);
    for repository in record.repositories() {
        put_definition(
            &host,
            &record,
            &format!("repositories/{}.yaml", repository.repo_key),
            "components: [\n",
        );
    }
    let report = probe(&record, &host).await;
    assert_eq!(
        report.failures,
        [
            ProbeFailure::DocumentNotLoaded {
                location: Some(LocationKind::Definitions),
                document: "repositories/acme--widgets.yaml".to_owned(),
                class: "invalid_config",
            },
            ProbeFailure::DocumentNotLoaded {
                location: Some(LocationKind::Definitions),
                document: "repositories/acme--gadgets.yaml".to_owned(),
                class: "invalid_config",
            },
        ]
    );
}

#[tokio::test]
async fn a_rate_limited_run_is_all_transient_with_its_wait() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.rate_limit(Some(Duration::from_secs(45)));
    let report = probe(&record, &host).await;
    assert!(!report.passed());
    assert!(report.all_transient(), "{:?}", report.failures);
    assert_eq!(report.retry_after, Some(Duration::from_secs(45)));
}

#[tokio::test]
async fn a_missing_settings_ref_is_permanent_and_names_its_location() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.remove_head(REPO, "mintswarm-settings");
    let report = probe(&record, &host).await;
    assert!(!report.all_transient());
    assert_eq!(report.retry_after, None);
    let failure = &report.failures[0];
    assert!(!failure.is_transient());
    assert_eq!(failure.check(), "missing_ref");
    let subject = failure.subject();
    for named in ["settings", REPO, "mintswarm-settings", "orphan branch"] {
        assert!(subject.contains(named), "{subject} names {named}");
    }
}

#[tokio::test]
async fn a_rate_limited_read_beside_a_missing_file_is_not_all_transient() {
    let record = one_repo();
    let host = serve_passing(&record);
    host.fail_file(
        REPO,
        settings_commit(&record),
        "mappings/default.yaml",
        RepoReadError::RateLimited {
            retry_after: Some(Duration::from_secs(40)),
        },
    );
    host.remove_file(
        REPO,
        DEFINITIONS_HEAD,
        ".mintswarm/repositories/acme--widgets.yaml",
    );
    let report = probe(&record, &host).await;
    assert!(
        report.failures.iter().any(ProbeFailure::is_transient),
        "{:?}",
        report.failures
    );
    assert!(
        report
            .failures
            .iter()
            .any(|failure| matches!(failure, ProbeFailure::MissingRepositoryFile { .. }))
    );
    assert!(!report.all_transient());
    assert_eq!(report.retry_after, Some(Duration::from_secs(40)));
}

#[test]
fn a_passing_report_is_not_all_transient() {
    assert!(!ProbeReport::default().all_transient());
}

#[test]
fn every_entry_names_its_check() {
    let failures = [
        (
            ProbeFailure::NotCovered {
                repository: REPO.to_owned(),
                installation: None,
                class: Some("read_transport"),
            },
            "not_covered",
            true,
        ),
        (
            ProbeFailure::TrackerRefused {
                tracker: tracking_key(),
                role: TrackerRole::Tracking,
                reasons: vec![MissingCapability::ReadFailed {
                    read: ProbeRead::Labels,
                    class: "read_rate_limited",
                }],
            },
            "tracker_refused",
            true,
        ),
        (
            ProbeFailure::TrackerRefused {
                tracker: tracking_key(),
                role: TrackerRole::Tracking,
                reasons: vec![
                    MissingCapability::ReadFailed {
                        read: ProbeRead::Labels,
                        class: "read_rate_limited",
                    },
                    MissingCapability::NoKinds,
                ],
            },
            "tracker_refused",
            false,
        ),
        (
            ProbeFailure::MissingRepositorySettings {
                repo_key: repo_key("acme--widgets"),
            },
            "missing_repository_settings",
            false,
        ),
    ];
    for (failure, check, transient) in failures {
        assert_eq!(failure.check(), check);
        assert_eq!(failure.is_transient(), transient, "{failure:?}");
        assert!(!failure.subject().is_empty());
    }
    let warning = ProbeWarning::LabelsToCreate {
        tracker: tracking_key(),
        labels: vec!["component:api".to_owned()],
    };
    assert_eq!(warning.check(), "labels_to_create");
    assert!(warning.subject().contains("acme--widgets"));
}

/// Project B's code repository, tracker and locations, on another account.
const OTHER: &str = "other/gadgets";
/// The installation project B names.
const OTHER_INSTALLATION: i64 = 9;

/// Project B: [`base_parts`] on [`OTHER`], naming [`OTHER_INSTALLATION`] on `other`.
fn other_repo() -> ProjectRecord {
    let mut parts = parts("b", &[(OTHER, "main")], OTHER);
    parts.installations = vec![Installation {
        host: Host::Github,
        id: InstallationId(OTHER_INSTALLATION),
        account: Login("other".to_owned()),
        role: Some(AppRole::Keeper),
    }];
    name_installation(&mut parts, OTHER_INSTALLATION);
    build(parts)
}

/// A `push` delivery moving `branch` of `repository`, normalised.
fn pushed(repository: &str, branch: &str) -> Normalised {
    let body = serde_json::to_vec(&serde_json::json!({
        "ref": format!("refs/heads/{branch}"),
        "before": DEFINITIONS_HEAD,
        "after": SETTINGS_HEAD,
        "sender": { "login": "alice", "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises");
    normalise("d-1", "push", body, &Senders::default()).expect("it normalises")
}

/// Whether `signal` holds a permit, taking it.
async fn notified(signal: &Notify) -> bool {
    tokio::time::timeout(Duration::from_millis(1), signal.notified())
        .await
        .is_ok()
}

#[tokio::test(start_paused = true)]
async fn location_pushes_and_installation_events_signal_their_project_only() {
    let (a, b) = (one_repo(), other_repo());
    let reruns = ProbeReruns::new(&[a.clone(), b.clone()]);
    let signal_a = reruns.signal(a.id()).expect("A's signal");
    let signal_b = reruns.signal(b.id()).expect("B's signal");
    let pushes = [
        (REPO, "mintswarm-settings", true),
        ("ACME/Widgets", "mintswarm-settings", true),
        // Where `parts` puts the definitions, which is also the work branch.
        (REPO, "main", true),
        (REPO, "feat/x", false),
        (REPO, "mintswarm-memories", false),
    ];
    for (repository, branch, signals) in pushes {
        reruns.delivered(a.id(), &pushed(repository, branch));
        assert_eq!(notified(&signal_a).await, signals, "{repository} {branch}");
        assert!(!notified(&signal_b).await, "{repository} {branch}");
    }
    reruns.installation(u64::try_from(INSTALLATION).expect("positive"));
    assert!(notified(&signal_a).await);
    assert!(!notified(&signal_b).await);
    reruns.installation(1234);
    assert!(!notified(&signal_a).await);
    assert!(!notified(&signal_b).await);
}

/// One project's probe loop, running in a task over a shared host.
struct Looping {
    runs: mpsc::UnboundedReceiver<ProbeRun>,
    signal: Arc<Notify>,
    /// The totals the loop counts its runs in.
    totals: Arc<Totals>,
    _task: AbortOnDrop,
}

/// Aborts its task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Looping {
    /// Starts `record`'s loop over `host`, recording its verdicts in `admission`, waiting on
    /// `signal`.
    fn start(
        record: &ProjectRecord,
        host: &Arc<FakeHost>,
        admission: &ProjectAdmission,
        signal: Arc<Notify>,
    ) -> Self {
        Self::start_on(
            record,
            Arc::clone(host),
            admission,
            signal,
            Arc::new(Totals::new()),
        )
    }

    /// [`Looping::start`] over any `host`, counting into `totals`.
    fn start_on<H: ProjectProbeHost + 'static>(
        record: &ProjectRecord,
        host: Arc<H>,
        admission: &ProjectAdmission,
        signal: Arc<Notify>,
        totals: Arc<Totals>,
    ) -> Self {
        let (sent, runs) = mpsc::unbounded_channel();
        let record = record.clone();
        let verdicts = admission.verdicts();
        let waiting = Arc::clone(&signal);
        let polls = Polls::new(Arc::clone(&totals));
        let task = tokio::spawn(async move {
            probe_loop(
                &record,
                host.as_ref(),
                &[],
                &verdicts,
                &waiting,
                &polls,
                |run| {
                    let _ = sent.send(run);
                },
            )
            .await;
        });
        Self {
            runs,
            signal,
            totals,
            _task: AbortOnDrop(task),
        }
    }

    /// The runs counted so far, as changed, unchanged and failed.
    fn polls(&self) -> (u64, u64, u64) {
        let count = |result: PollResult| {
            self.totals
                .points()
                .into_iter()
                .filter(|point| {
                    point.name == POLLS.name
                        && point.labels.iter().eq([
                            ("result", result.as_str()),
                            ("source", PollSource::ProjectProbe.as_str()),
                        ])
                })
                .map(|point| match point.value {
                    SeriesValue::Counter(value) => value,
                    other => panic!("not a counter: {other:?}"),
                })
                .sum::<u64>()
        };
        (
            count(PollResult::Changed),
            count(PollResult::Unchanged),
            count(PollResult::Failed),
        )
    }

    /// The loop's item-less counts, as `(kind, class, value)`, sorted.
    fn operational(&self) -> Vec<(String, String, u64)> {
        let mut series: Vec<_> = self
            .totals
            .points()
            .into_iter()
            .filter(|point| point.name == OPERATIONAL.name)
            .map(|point| {
                let labels = point.labels.to_owned_map();
                assert_eq!(labels["source"], "project_probe", "{labels:?}");
                let SeriesValue::Counter(value) = point.value else {
                    panic!("not a counter");
                };
                (
                    labels["kind"].clone(),
                    labels.get("class").cloned().unwrap_or_default(),
                    value,
                )
            })
            .collect();
        series.sort();
        series
    }

    /// The next run.
    async fn next(&mut self) -> ProbeRun {
        self.runs.recv().await.expect("the loop runs")
    }

    /// Whether no run came within `wait`.
    async fn quiet_for(&mut self, wait: Duration) -> bool {
        tokio::time::timeout(wait, self.runs.recv()).await.is_err()
    }
}

/// Settings that have loaded for `project`, so its lookup waits on its probe verdict alone.
fn loaded(admission: &ProjectAdmission, project: &ProjectRecord) {
    admission.set(
        project.id(),
        AdmissionSettings::of(
            SettingsAdmission {
                trust: Trust::default(),
                permission: TrustPermission::Off,
                kinds: Kinds::issue_types([]),
                item_kinds: Default::default(),
                grace: Duration::from_secs(600),
                state: None,
                short_title: None,
                actions: ProjectActions::default(),
                components: None,
                commit: RevId(SETTINGS_HEAD.to_owned()),
            },
            ComponentNames {
                names: BTreeSet::new(),
                commit: RevId(DEFINITIONS_HEAD.to_owned()),
            },
        ),
    );
}

fn is_loaded(admission: &ProjectAdmission, project: &ProjectRecord) -> bool {
    matches!(admission.get(project.id()), AdmissionLookup::Loaded(_))
}

#[tokio::test(start_paused = true)]
async fn a_missing_settings_ref_holds_the_project() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    host.remove_head(REPO, "mintswarm-settings");
    let admission = ProjectAdmission::default();
    loaded(&admission, &record);
    assert!(!is_loaded(&admission, &record), "no verdict yet");
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    let run = looping.next().await;
    assert!(run.changed);
    assert_eq!(run.rerun_in, None);
    assert_eq!(
        admission.verdicts().get(record.id()),
        Some(ProbeVerdict::Held)
    );
    assert!(!is_loaded(&admission, &record));
    assert!(
        run.report
            .failures
            .iter()
            .any(|failure| failure.check() == "missing_ref"
                && failure.subject().contains("settings location"))
    );
    // No timed rerun for a permanent failure.
    assert!(looping.quiet_for(Duration::from_secs(3600)).await);
}

#[tokio::test(start_paused = true)]
async fn one_failing_project_does_not_hold_back_another() {
    let (a, b) = (one_repo(), other_repo());
    let host = FakeHost::new();
    serve_passing_on(&host, &a);
    serve_passing_on(&host, &b);
    host.remove_head(OTHER, "mintswarm-settings");
    let host = Arc::new(host);
    let admission = ProjectAdmission::default();
    loaded(&admission, &a);
    loaded(&admission, &b);
    let mut loop_a = Looping::start(&a, &host, &admission, Arc::new(Notify::new()));
    let mut loop_b = Looping::start(&b, &host, &admission, Arc::new(Notify::new()));
    assert!(loop_a.next().await.report.passed());
    assert!(!loop_b.next().await.report.passed());
    assert_eq!(admission.verdicts().get(a.id()), Some(ProbeVerdict::Passed));
    assert_eq!(admission.verdicts().get(b.id()), Some(ProbeVerdict::Held));
    assert!(is_loaded(&admission, &a));
    assert!(!is_loaded(&admission, &b));
}

#[tokio::test(start_paused = true)]
async fn a_held_project_is_admitted_only_once_a_rerun_passes() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    host.remove_head(REPO, "mintswarm-settings");
    let admission = ProjectAdmission::default();
    loaded(&admission, &record);
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    looping.next().await;
    assert!(!is_loaded(&admission, &record));

    host.set_head(REPO, "mintswarm-settings", SETTINGS_HEAD);
    assert!(
        looping.quiet_for(Duration::from_secs(60)).await,
        "no signal yet"
    );
    assert!(!is_loaded(&admission, &record));
    looping.signal.notify_one();
    let run = looping.next().await;
    assert!(run.report.passed());
    assert!(run.changed);
    assert!(is_loaded(&admission, &record));

    host.remove_head(REPO, "mintswarm-settings");
    looping.signal.notify_one();
    assert!(!looping.next().await.report.passed());
    assert!(!is_loaded(&admission, &record), "held again");

    looping.signal.notify_one();
    assert!(!looping.next().await.changed, "the same failures again");
}

#[tokio::test(start_paused = true)]
async fn signals_rerun_their_project_only() {
    let (a, b) = (one_repo(), other_repo());
    let host = FakeHost::new();
    serve_passing_on(&host, &a);
    serve_passing_on(&host, &b);
    let host = Arc::new(host);
    let admission = ProjectAdmission::default();
    let reruns = ProbeReruns::new(&[a.clone(), b.clone()]);
    let mut loop_a = Looping::start(&a, &host, &admission, reruns.signal(a.id()).expect("A"));
    let mut loop_b = Looping::start(&b, &host, &admission, reruns.signal(b.id()).expect("B"));
    loop_a.next().await;
    loop_b.next().await;

    reruns.delivered(a.id(), &pushed(REPO, "mintswarm-settings"));
    loop_a.next().await;
    assert!(loop_a.quiet_for(Duration::from_secs(60)).await, "one rerun");
    assert!(loop_b.quiet_for(Duration::from_secs(60)).await);

    reruns.installation(u64::try_from(INSTALLATION).expect("positive"));
    loop_a.next().await;
    assert!(loop_a.quiet_for(Duration::from_secs(60)).await, "one rerun");
    assert!(loop_b.quiet_for(Duration::from_secs(60)).await);
}

#[tokio::test(start_paused = true)]
async fn an_all_transient_run_is_rerun_after_the_trust_loops_wait() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    host.rate_limit(Some(Duration::from_secs(45)));
    let admission = ProjectAdmission::default();
    loaded(&admission, &record);
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    let started = tokio::time::Instant::now();
    let run = looping.next().await;
    assert!(run.report.all_transient());
    assert_eq!(run.rerun_in, Some(Duration::from_secs(45)));
    assert!(!is_loaded(&admission, &record));
    host.clear_failure();

    assert!(
        looping.quiet_for(Duration::from_secs(31)).await,
        "no rerun at 31 s"
    );
    let run = looping.next().await;
    assert_eq!(started.elapsed(), Duration::from_secs(45));
    assert!(run.report.passed());
    assert_eq!(run.rerun_in, None);
    assert!(is_loaded(&admission, &record), "passed with no signal");
}

#[tokio::test(start_paused = true)]
async fn a_short_retry_after_waits_the_least_transient_wait() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    host.fail_with(RepoReadError::Transport("reset".to_owned()));
    let admission = ProjectAdmission::default();
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    let run = looping.next().await;
    assert!(run.report.all_transient());
    assert_eq!(run.rerun_in, Some(TRANSIENT_RETRY_MIN));
}

#[tokio::test(start_paused = true)]
async fn each_run_counts_one_poll_under_its_result() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    let admission = ProjectAdmission::default();
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    assert!(looping.next().await.changed);
    assert_eq!(looping.polls(), (1, 0, 0), "the first run is a change");

    looping.signal.notify_one();
    assert!(!looping.next().await.changed);
    assert_eq!(looping.polls(), (1, 1, 0), "the same findings again");

    host.fail_with(RepoReadError::Transport("reset".to_owned()));
    looping.signal.notify_one();
    assert!(looping.next().await.report.all_transient());
    assert_eq!(looping.polls(), (1, 1, 1), "only transient failures");

    host.clear_failure();
    host.remove_head(REPO, "mintswarm-settings");
    looping.signal.notify_one();
    let run = looping.next().await;
    assert!(!run.report.passed() && !run.report.all_transient());
    assert!(run.changed);
    assert_eq!(
        looping.polls(),
        (2, 1, 1),
        "a run that newly holds the project"
    );
}

#[tokio::test(start_paused = true)]
async fn a_run_of_transient_failures_counts_one_retry_per_transient_read() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    host.fail_file(
        REPO,
        settings_commit(&record),
        "mappings/default.yaml",
        RepoReadError::RateLimited { retry_after: None },
    );
    host.fail_file(
        REPO,
        DEFINITIONS_HEAD,
        ".mintswarm/repositories/acme--widgets.yaml",
        RepoReadError::Transport("reset".to_owned()),
    );
    let admission = ProjectAdmission::default();
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    let run = looping.next().await;
    assert!(run.rerun_in.is_some(), "{:?}", run.report.failures);
    let mut reads: Vec<_> = run
        .report
        .failures
        .iter()
        .flat_map(ProbeFailure::transient_reads)
        .collect();
    reads.sort_unstable();
    assert_eq!(reads, ["read_rate_limited", "read_transport"]);
    assert_eq!(
        looping.operational(),
        [
            ("retry".to_owned(), "read_rate_limited".to_owned(), 1),
            ("retry".to_owned(), "read_transport".to_owned(), 1),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_run_with_a_permanent_failure_counts_no_retry() {
    let record = one_repo();
    let host = Arc::new(serve_passing(&record));
    host.fail_file(
        REPO,
        settings_commit(&record),
        "mappings/default.yaml",
        RepoReadError::RateLimited { retry_after: None },
    );
    host.remove_file(
        REPO,
        DEFINITIONS_HEAD,
        ".mintswarm/repositories/acme--widgets.yaml",
    );
    let admission = ProjectAdmission::default();
    let mut looping = Looping::start(&record, &host, &admission, Arc::new(Notify::new()));
    let run = looping.next().await;
    assert_eq!(run.rerun_in, None);
    assert_eq!(looping.operational(), []);
}

/// A [`FakeHost`] whose every branch-head read first reports a rate-limited request on the
/// `core` resource to its observer, as the GitHub client's retry layer would.
struct Limited {
    host: Arc<FakeHost>,
    observer: TotalsObserver,
}

impl Limited {
    fn limit(&self) {
        self.observer.observe(&Observed {
            operation: Operation::Rest,
            outcome: Outcome::RateLimited,
            elapsed: Duration::from_millis(5),
            resource: Some(RateResource::Core),
        });
    }
}

impl PinHost for Limited {
    async fn branch_head(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
    ) -> Result<RevId, RepoReadError> {
        self.limit();
        self.host.branch_head(repo, branch).await
    }

    async fn read_file(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        self.host.read_file(repo, rev, path).await
    }

    async fn list_files(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        dir: &str,
    ) -> Result<Listing, RepoReadError> {
        self.host.list_files(repo, rev, dir).await
    }
}

impl ProjectProbeHost for Limited {
    fn held_apps(&self) -> Vec<AppRole> {
        self.host.held_apps()
    }

    async fn installation(
        &self,
        app: AppRole,
        repo: &HostedRepo,
    ) -> Result<Option<RepoInstallation>, RepoReadError> {
        self.host.installation(app, repo).await
    }

    async fn branch_head_with(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
        credential: &Credential,
    ) -> Result<RevId, RepoReadError> {
        self.limit();
        self.host.branch_head_with(repo, branch, credential).await
    }

    async fn repository_facts(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<RepositoryFacts, RepoReadError> {
        self.host.repository_facts(repo, credential).await
    }

    async fn issues_readable(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<IssuesReadable, RepoReadError> {
        self.host.issues_readable(repo, credential).await
    }

    async fn issue_types(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        self.host.issue_types(repo, credential).await
    }

    async fn labels(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        self.host.labels(repo, credential).await
    }
}

#[tokio::test(start_paused = true)]
async fn a_rate_limited_request_of_the_probe_counts_under_its_resource() {
    let record = one_repo();
    let totals = Arc::new(Totals::new());
    let host = Arc::new(Limited {
        host: Arc::new(serve_passing(&record)),
        observer: TotalsObserver::new(Arc::clone(&totals)),
    });
    let admission = ProjectAdmission::default();
    let mut looping = Looping::start_on(&record, host, &admission, Arc::new(Notify::new()), totals);
    looping.next().await;
    let series = looping.operational();
    assert_eq!(series.len(), 1, "{series:?}");
    let (kind, class, value) = &series[0];
    assert_eq!((kind.as_str(), class.as_str()), ("rate_limited", "core"));
    assert!(*value >= 1);
}
