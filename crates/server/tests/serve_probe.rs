//! Serve's probe: the report lines of a probe run, one per failure, warning and tracker and a
//! verdict line every run; the announcement of a project to state-sync once its trust has loaded
//! and a probe run has passed, and again after the loader released a project it found held; the
//! probe loops over an empty host holding every project; and the composed hooks that rerun a
//! project's probe on an installation event and a location push. Only line keys, classes and
//! counts are checked.

#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_config::{Action, LocationKind, Trust, TrustPermission};
use mintswarm_core::probe::{
    Missing, MissingCapability, OrphanBranchOffer, ProbeFailure, ProbeRead, ProbeReport,
    ProbeReruns, ProbeRun, ProbeVerdict, ProbeWarning, ServesReport,
};
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::project::record;
use mintswarm_core::totals::{Polls, Totals};
use mintswarm_core::watch::{
    AdmissionSettings, ComponentNames, InstallationChanges, ProjectActions, ProjectAdmission,
    Senders, SettingsAdmission, SettingsMarks, normalise,
};
use mintswarm_domain::ids::{InstallationId, MappingName, ProjectId, RepoKey, RevId, TrackerKey};
use mintswarm_domain::project::{AppRole, ProjectRecord, TrackerRole};
use mintswarm_domain::tracker::Kinds;
use mintswarm_domain::vcs::BranchName;
use mintswarm_server::serve::{
    Report, installation_reruns, location_pushes, probe_reports, spawn_probes,
};
use mintswarm_server::state_sync::LoadedOnce;
use serde_json::Value;
use tokio::sync::{Notify, mpsc};

/// The project's repository: its code repository, tracker and both locations.
const REPO: &str = "acme/widgets";

fn widgets() -> ProjectRecord {
    record("widgets", &[(REPO, "main")], REPO)
}

fn project() -> ProjectId {
    widgets().id().clone()
}

fn tracker(key: &str) -> TrackerKey {
    TrackerKey::new(key).expect("a tracker key")
}

fn repo_key() -> RepoKey {
    RepoKey::new("acme--widgets").expect("a repo key")
}

/// The failure of a settings location whose ref does not exist.
fn missing_settings_ref() -> ProbeFailure {
    ProbeFailure::MissingRef {
        kinds: vec![LocationKind::Settings],
        repository: REPO.to_owned(),
        git_ref: BranchName("mintswarm-settings".to_owned()),
        offer: OrphanBranchOffer {
            repository: REPO.to_owned(),
            branch: BranchName("mintswarm-settings".to_owned()),
        },
    }
}

/// A run of `report`, changed or not.
fn run(report: ProbeReport, changed: bool) -> ProbeRun {
    ProbeRun {
        report,
        changed,
        rerun_in: None,
    }
}

/// The JSON of `reports`' lines.
fn json_lines(reports: &[Report]) -> Vec<Value> {
    reports
        .iter()
        .map(|report| {
            let line = report.line();
            assert!(!line.contains('\n'), "one line: {line}");
            let value: Value = serde_json::from_str(&line).expect("a line is JSON");
            assert!(value["at"].is_string(), "{value}");
            value
        })
        .collect()
}

#[test]
fn a_missing_settings_ref_gives_a_failure_line_naming_the_location() {
    let report = ProbeReport {
        failures: vec![missing_settings_ref()],
        ..ProbeReport::default()
    };
    let lines = json_lines(&probe_reports(&project(), &run(report, true)));
    assert_eq!(lines.len(), 2, "{lines:?}");
    let failure = &lines[0];
    assert_eq!(failure["project"], "widgets");
    assert_eq!(failure["probe"], "failure");
    assert_eq!(failure["check"], "missing_ref");
    let subject = failure["subject"].as_str().expect("a subject");
    for named in ["settings", REPO, "mintswarm-settings"] {
        assert!(subject.contains(named), "{subject} names {named}");
    }
    assert_eq!(lines[1]["probe"], "held");
    assert_eq!(lines[1]["failures"], 1);
}

/// One failure of each variant.
fn every_failure() -> Vec<ProbeFailure> {
    vec![
        ProbeFailure::NotCovered {
            repository: REPO.to_owned(),
            installation: Some(InstallationId(7)),
            class: None,
        },
        ProbeFailure::NotShownCovered {
            installation: InstallationId(7),
            repositories: vec![REPO.to_owned()],
            class: Some("read_transport"),
        },
        ProbeFailure::Unreachable {
            kinds: vec![LocationKind::Definitions],
            repository: REPO.to_owned(),
            class: "read_inaccessible",
        },
        missing_settings_ref(),
        ProbeFailure::HeadNotRead {
            kinds: vec![LocationKind::Definitions, LocationKind::Settings],
            repository: REPO.to_owned(),
            git_ref: BranchName("main".to_owned()),
            class: "read_unexpected",
        },
        ProbeFailure::MissingRepositoryFile {
            repo_key: repo_key(),
        },
        ProbeFailure::MissingRepositorySettings {
            repo_key: repo_key(),
        },
        ProbeFailure::MissingMapping {
            tracker: tracker("acme--widgets"),
            mapping: MappingName::new("default").expect("a mapping name"),
        },
        ProbeFailure::DocumentNotLoaded {
            location: Some(LocationKind::Settings),
            document: "settings.yaml".to_owned(),
            class: "invalid_config",
        },
        ProbeFailure::DuplicateComponent {
            component: "api".to_owned(),
        },
        ProbeFailure::TrackerRefused {
            tracker: tracker("acme--widgets"),
            role: TrackerRole::Tracking,
            reasons: vec![
                MissingCapability::NoIssuesWrite,
                MissingCapability::ReadFailed {
                    read: ProbeRead::Labels,
                    class: "read_rate_limited",
                },
            ],
        },
    ]
}

#[test]
fn every_failure_warning_and_serves_report_gets_a_line() {
    let report = ProbeReport {
        failures: every_failure(),
        warnings: vec![
            ProbeWarning::UnresolvedRole {
                action: Action::Merge,
                repo_key: repo_key(),
                repository: REPO.to_owned(),
                role: AppRole::Bee,
            },
            ProbeWarning::LabelsToCreate {
                tracker: tracker("acme--widgets"),
                labels: vec!["component:api".to_owned()],
            },
        ],
        not_run: Vec::new(),
        serves: vec![
            ServesReport {
                tracker: tracker("acme--widgets"),
                serves: vec![TrackerRole::Tracking, TrackerRole::Source],
                missing: Vec::new(),
            },
            ServesReport {
                tracker: tracker("upstream"),
                serves: vec![TrackerRole::Source],
                missing: vec![Missing {
                    role: TrackerRole::Tracking,
                    capability: MissingCapability::NoIssuesWrite,
                }],
            },
        ],
        retry_after: None,
    };
    let lines = json_lines(&probe_reports(&project(), &run(report, true)));
    assert_eq!(lines.len(), 11 + 2 + 2 + 1, "{lines:?}");
    for line in &lines {
        assert_eq!(line["project"], "widgets", "{line}");
    }
    let checks: BTreeSet<&str> = lines[..11]
        .iter()
        .map(|line| {
            assert_eq!(line["probe"], "failure", "{line}");
            assert!(line["subject"].is_string(), "{line}");
            line["check"].as_str().expect("a check")
        })
        .collect();
    assert_eq!(checks.len(), 11, "one check name per variant: {checks:?}");
    for line in &lines[11..13] {
        assert_eq!(line["probe"], "warning", "{line}");
        assert!(line["check"].is_string(), "{line}");
        assert!(line["subject"].is_string(), "{line}");
    }
    assert_eq!(lines[13]["probe"], "serves");
    assert_eq!(lines[13]["tracker"], "acme--widgets");
    assert_eq!(
        lines[13]["serves"],
        serde_json::json!(["tracking", "source"])
    );
    assert_eq!(lines[14]["tracker"], "upstream");
    assert_eq!(lines[14]["serves"], serde_json::json!(["source"]));
    let missing = lines[14]["missing"][0]
        .as_str()
        .expect("a missing capability");
    assert!(missing.starts_with("tracking"), "{missing}");
    assert_eq!(lines[15]["probe"], "held");
    assert_eq!(lines[15]["failures"], 11);
    assert_eq!(lines[15]["warnings"], 2);
}

#[test]
fn an_unchanged_rerun_gives_the_verdict_line_alone() {
    let report = ProbeReport {
        failures: vec![missing_settings_ref()],
        ..ProbeReport::default()
    };
    let lines = json_lines(&probe_reports(&project(), &run(report, false)));
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["probe"], "held");

    let mut timed = run(
        ProbeReport {
            failures: vec![ProbeFailure::NotCovered {
                repository: REPO.to_owned(),
                installation: None,
                class: Some("read_rate_limited"),
            }],
            ..ProbeReport::default()
        },
        false,
    );
    timed.rerun_in = Some(Duration::from_secs(45));
    let lines = json_lines(&probe_reports(&project(), &timed));
    assert_eq!(lines[0]["rerun_in_s"], 45);

    let lines = json_lines(&probe_reports(
        &project(),
        &run(ProbeReport::default(), false),
    ));
    assert_eq!(lines[0]["probe"], "passed");
}

/// Settings that have loaded for `project`.
fn set_settings(admission: &ProjectAdmission, project: &ProjectId) {
    admission.set(
        project,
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
                commit: RevId("5".repeat(40)),
            },
            ComponentNames {
                names: BTreeSet::new(),
                commit: RevId("a".repeat(40)),
            },
        ),
    );
}

/// Every id sent so far.
fn sent(ids: &mut mpsc::UnboundedReceiver<ProjectId>) -> Vec<ProjectId> {
    let mut sent = Vec::new();
    while let Ok(id) = ids.try_recv() {
        sent.push(id);
    }
    sent
}

#[test]
fn a_project_is_announced_once_its_trust_and_its_probe_both_hold() {
    for trust_first in [true, false] {
        let admission = ProjectAdmission::default();
        let (sender, mut ids) = mpsc::unbounded_channel();
        let loaded = LoadedOnce::new(sender, admission.clone());
        if trust_first {
            set_settings(&admission, &project());
            loaded.offer(&project());
            assert_eq!(sent(&mut ids), [], "trust alone");
            admission.record_verdict(&project(), ProbeVerdict::Passed);
        } else {
            admission.record_verdict(&project(), ProbeVerdict::Passed);
            loaded.offer(&project());
            assert_eq!(sent(&mut ids), [], "a verdict alone");
            set_settings(&admission, &project());
        }
        loaded.offer(&project());
        assert_eq!(sent(&mut ids), [project()], "both");
        loaded.offer(&project());
        assert_eq!(sent(&mut ids), [], "the mark is kept");
    }
}

#[test]
fn a_released_project_is_announced_again_at_its_next_pass() {
    let admission = ProjectAdmission::default();
    let (sender, mut ids) = mpsc::unbounded_channel();
    let loaded = LoadedOnce::new(sender, admission.clone());
    set_settings(&admission, &project());
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    loaded.offer(&project());
    assert_eq!(sent(&mut ids), [project()]);

    // Held before the loader read it: the loader releases it, and nothing is sent.
    admission.record_verdict(&project(), ProbeVerdict::Held);
    loaded.release(&project());
    assert_eq!(sent(&mut ids), []);
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    loaded.offer(&project());
    assert_eq!(sent(&mut ids), [project()], "offered again");

    // A pass that landed while the mark was still set is sent at the release.
    admission.record_verdict(&project(), ProbeVerdict::Held);
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    loaded.offer(&project());
    assert_eq!(sent(&mut ids), [], "still marked");
    loaded.release(&project());
    assert_eq!(sent(&mut ids), [project()], "sent at the release");
}

/// Reports kept for a test.
#[derive(Clone, Default)]
struct Kept(Arc<Mutex<Vec<Report>>>);

impl Kept {
    fn report(&self) -> impl Fn(&Report) + Clone + Send + Sync + 'static {
        let kept = Arc::clone(&self.0);
        move |report: &Report| {
            kept.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(report.clone());
        }
    }

    fn verdicts(&self) -> Vec<(String, bool)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|report| match report {
                Report::ProbeVerdict {
                    project, passed, ..
                } => Some((project.clone(), *passed)),
                _ => None,
            })
            .collect()
    }
}

#[tokio::test(start_paused = true)]
async fn the_probes_over_an_empty_host_hold_every_project() {
    let projects = [
        widgets(),
        record("gadgets", &[("acme/gadgets", "main")], "acme/gadgets"),
    ];
    let admission = ProjectAdmission::default();
    for project in &projects {
        set_settings(&admission, project.id());
    }
    let (sender, mut ids) = mpsc::unbounded_channel();
    let loaded = LoadedOnce::new(sender, admission.clone());
    let kept = Kept::default();
    let mut loops = spawn_probes(
        &projects,
        &Arc::new(FakeHost::new()),
        &[],
        &admission,
        &ProbeReruns::new(&projects),
        &loaded,
        &Polls::new(Arc::new(Totals::new())),
        kept.report(),
    );
    assert_eq!(loops.len(), 2);
    while kept.verdicts().len() < 2 {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let verdicts: BTreeSet<(String, bool)> = kept.verdicts().into_iter().collect();
    assert_eq!(
        verdicts,
        BTreeSet::from([("gadgets".to_owned(), false), ("widgets".to_owned(), false)])
    );
    for project in &projects {
        assert_eq!(
            admission.verdicts().get(project.id()),
            Some(ProbeVerdict::Held)
        );
    }
    assert_eq!(sent(&mut ids), [], "a held project is not announced");
    loops.abort_all();
    while loops.join_next().await.is_some() {}
}

/// Whether `signal` holds a permit, taking it.
async fn notified(signal: &Notify) -> bool {
    tokio::time::timeout(Duration::from_millis(1), signal.notified())
        .await
        .is_ok()
}

#[tokio::test(start_paused = true)]
async fn the_installation_hook_runs_the_availability_hook_and_signals_the_project() {
    let mut parts = mintswarm_core::testing::project::parts("widgets", &[(REPO, "main")], REPO);
    parts.installations = vec![mintswarm_domain::project::Installation {
        host: mintswarm_domain::hosting::Host::Github,
        id: InstallationId(7),
        account: mintswarm_domain::tracker::Login("acme".to_owned()),
        role: Some(AppRole::Keeper),
    }];
    let widgets = ProjectRecord::new(parts).expect("a valid record");
    let reruns = ProbeReruns::new(std::slice::from_ref(&widgets));
    let signal = reruns.signal(widgets.id()).expect("a signal");
    let calls = Arc::new(AtomicUsize::new(0));
    let availability: InstallationChanges = {
        let calls = Arc::clone(&calls);
        Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err("the grants were not dropped".to_owned()) })
        })
    };
    let hook = installation_reruns(Some(availability), &reruns);
    assert!(
        hook(7).await.is_err(),
        "the availability hook's error is kept"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(notified(&signal).await);
    assert!(hook(8).await.is_err());
    assert!(!notified(&signal).await, "another installation");

    let alone = installation_reruns(None, &reruns);
    assert!(alone(7).await.is_ok());
    assert!(notified(&signal).await);
}

#[tokio::test(start_paused = true)]
async fn the_push_hook_marks_the_trust_loop_and_signals_the_probe() {
    let widgets = widgets();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets);
    let reruns = ProbeReruns::new(std::slice::from_ref(&widgets));
    let signal = reruns.signal(widgets.id()).expect("a signal");
    let hook = location_pushes(&marks, &reruns);
    let push = |branch: &str| {
        let body = serde_json::to_vec(&serde_json::json!({
            "ref": format!("refs/heads/{branch}"),
            "sender": { "login": "alice", "type": "User" },
            "repository": { "full_name": REPO },
        }))
        .expect("the body serialises");
        normalise("d-1", "push", body, &Senders::default()).expect("it normalises")
    };
    hook(widgets.id(), &push("mintswarm-settings"));
    assert!(notified(&wake).await, "the trust loop is marked");
    assert!(notified(&signal).await, "the probe is signalled");
    // The definitions location's ref moves the probe alone.
    hook(widgets.id(), &push("main"));
    assert!(!notified(&wake).await);
    assert!(notified(&signal).await);
    hook(widgets.id(), &push("feat/x"));
    assert!(!notified(&wake).await);
    assert!(!notified(&signal).await);
}
