//! `ListWarnings` against a real database, through `ObserveService`: stored field drift with
//! each finding, its issues and its times, open and unreachable GitHub outages, both filters and
//! paging across the two sources, what closes a warning, two projects that share a tracker key,
//! and a stored drift entry that cannot be read back.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::field_maps::{
    FieldMapsContext, ObservingJob, PgFieldMaps, TracingWarnings, read_role,
};
use mintswarm_core::github_status::PgGithubStatus;
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::migrations;
use mintswarm_core::observe::ObserveService;
use mintswarm_core::pins::PgPins;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::field::{FieldError, FieldFinding};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, ProjectId, WorkItemId};
use mintswarm_domain::project::ProjectRecord;
use mintswarm_domain::role::PriorityRole;
use mintswarm_domain::tracker::{Issue, IssueType, Login};
use mintswarm_github::status_page::{ComponentReading, WatchedComponent};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::prost_types::Timestamp;
use pb::FieldDriftFinding as Finding;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

const PROJECT: &str = "p";
const OTHER: &str = "q";
/// The key of a tracker of each project.
const TRACKER: &str = "issues";
const HEAD_1: &str = "1111111111111111111111111111111111111111";
const HEAD_2: &str = "2222222222222222222222222222222222222222";
const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n      limits: { files: 10, lines: 500, new_files: 5 }\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
/// A `priority` role on the field `Priority`, and one that is off.
const MAPPED: &str = "fields:\n  priority:\n    source: field\n    field: Priority\n    default: medium\n    options:\n      P0: { range: urgent, write: false }\n      P1: { range: high, write: false }\n      P2: { range: medium, write: false }\n      P3: { range: low, write: false }\n";
const OFF: &str = "fields:\n  priority:\n    source: off\n";

type Service = ObserveService<PgItemDag, PgJobQueue>;

struct Env {
    _db: TestDatabase,
    admin: Client,
    pool: Pool,
    queue: PgJobQueue,
    service: Service,
}

impl Env {
    /// A migrated database holding [`PROJECT`] and [`OTHER`], each with a tracker [`TRACKER`]
    /// under a locator of its own.
    async fn new() -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
            .max_size(4)
            .wait_timeout(Some(Duration::from_secs(5)))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        let queue = PgJobQueue::new(pool.clone());
        let service = ObserveService::new(
            PgItemDag::new(pool.clone()),
            queue.clone(),
            RetrySettings::default(),
            ProjectAdmission::default(),
            GitHost::default(),
        );
        let env = Self {
            _db: db,
            admin,
            pool,
            queue,
            service,
        };
        for project in [PROJECT, OTHER] {
            env.execute(
                "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
                 VALUES ($1, $1, 1, 1)",
                project,
            )
            .await;
            env.add_tracker(project, TRACKER).await;
        }
        env
    }

    /// Runs `sql` with `project` as `$1`.
    async fn execute(&self, sql: &str, project: &str) {
        self.admin
            .execute(sql, &[&project])
            .await
            .expect("the test database answers");
    }

    /// A plane job of issue 7 of [`PROJECT`], the subject of the drift its reads find.
    async fn job(&self) -> ObservingJob {
        let project = ProjectId(PROJECT.into());
        let id = self
            .queue
            .insert(
                vec![NewJob {
                    scope: NewJobScope::Item(NewWorkItem {
                        project: project.clone(),
                        issue: IssueNumber(7),
                        kind: WorkItemKind::Implementation,
                        parent: None,
                    }),
                    kind: Kind::Job(JobKind::Implement),
                    executor: Executor::Plane,
                    requirements: json!({}),
                    payload: json!({}),
                    priority: 0,
                    delay: Duration::ZERO,
                    coalesce_key: None,
                }],
                vec![],
            )
            .await
            .expect("the job inserts")
            .remove(0);
        ObservingJob {
            id,
            project,
            issue: IssueNumber(7),
        }
    }

    async fn add_tracker(&self, project: &str, key: &str) {
        self.admin
            .execute(
                "INSERT INTO mintswarm.project_trackers \
                 (project_id, tracker_key, kind, locator, role, mapping) \
                 VALUES ($1, $2, 'github', $1 || '/' || $2, 'tracking', 'default')",
                &[&project, &key],
            )
            .await
            .expect("the test database answers");
    }

    /// Stores a field map row of `role` on [`TRACKER`] of `project` with `drift`, checked at
    /// `checked_at`.
    async fn store(
        &self,
        project: &str,
        role: &str,
        drift: &Value,
        checked_at: Option<SystemTime>,
    ) {
        self.admin
            .execute(
                "INSERT INTO mintswarm.field_maps (project_id, tracker_key, role, \
                 config_sha256, config_source, config_commit, config_at, drift, checked_at) \
                 VALUES ($1, $2, $3, $4, 'o/a::mappings/default', $5, now(), $6::text::jsonb, $7)",
                &[
                    &project,
                    &TRACKER,
                    &role,
                    &"a".repeat(64),
                    &HEAD_1,
                    &drift.to_string(),
                    &checked_at,
                ],
            )
            .await
            .expect("the test database answers");
    }

    /// Records one poll of the status page that read `Actions` as `status`, every other
    /// component operational.
    async fn poll(&self, status: &str) {
        let readings: Vec<ComponentReading> = WatchedComponent::ALL
            .iter()
            .map(|component| ComponentReading {
                component: *component,
                status: Some(
                    if *component == WatchedComponent::Actions {
                        status
                    } else {
                        "operational"
                    }
                    .to_owned(),
                ),
            })
            .collect();
        PgGithubStatus::new(self.pool.clone())
            .record(&readings)
            .await
            .expect("the poll is recorded");
    }

    async fn request(
        &self,
        request: pb::ListWarningsRequest,
    ) -> Result<pb::ListWarningsResponse, Status> {
        self.service
            .list_warnings(Request::new(request))
            .await
            .map(tonic::Response::into_inner)
    }

    /// Every warning open for `project`.
    async fn warnings(&self, project: &str) -> Vec<pb::Warning> {
        let response = self
            .request(of(project))
            .await
            .expect("the warnings are listed");
        assert!(response.next_page_token.is_empty());
        response.warnings
    }
}

/// A request for the warnings of `project`.
fn of(project: &str) -> pb::ListWarningsRequest {
    pb::ListWarningsRequest {
        project: project.to_owned(),
        ..Default::default()
    }
}

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// A stored active drift entry of `finding`, opened at `seconds`.
fn entry(finding: &str, seconds: u64) -> Value {
    json!({
        "finding": finding, "option": null, "issue": null, "issues": [],
        "since_revision": 1, "reported_at": 1_000_000, "opened_at": seconds * 1_000_000,
        "cleared_at": null,
    })
}

/// `entry` with the field `key` set to `value`.
fn with(mut entry: Value, key: &str, value: Value) -> Value {
    entry[key] = value;
    entry
}

fn drift(warning: &pb::Warning) -> &pb::FieldDriftWarning {
    match &warning.details {
        Some(pb::warning::Details::FieldDrift(drift)) => drift,
        other => panic!("not a field drift warning: {other:?}"),
    }
}

fn outage(warning: &pb::Warning) -> &pb::GithubOutageWarning {
    match &warning.details {
        Some(pb::warning::Details::GithubOutage(outage)) => outage,
        other => panic!("not an outage warning: {other:?}"),
    }
}

#[tokio::test]
async fn each_stored_finding_is_listed_with_its_fields() {
    let env = Env::new().await;
    let marks = json!([
        { "issue": 12, "since_revision": 2 },
        { "issue": 7, "since_revision": 1 },
    ]);
    let stored = json!([
        entry("field_missing", 90),
        entry("field_recreated", 80),
        with(entry("option_missing", 70), "option", json!("XL")),
        with(entry("option_renamed", 60), "option", json!("L")),
        with(entry("option_unmapped", 50), "issues", marks),
        with(entry("labels_conflict", 40), "issue", json!(9)),
        with(entry("write_rejected", 30), "option", json!("S")),
        with(entry("field_missing", 99), "cleared_at", json!(99_000_000)),
    ]);
    env.store(PROJECT, "size", &stored, Some(at(500))).await;
    let warnings = env.warnings(PROJECT).await;
    let seen: Vec<_> = warnings
        .iter()
        .map(|warning| {
            let drift = drift(warning);
            let option = drift.option.as_ref().map(|option| option.text.as_str());
            (drift.finding(), option, drift.issues.clone())
        })
        .collect();
    assert_eq!(
        seen,
        [
            (Finding::FieldMissing, None, vec![]),
            (Finding::FieldRecreated, None, vec![]),
            (Finding::OptionMissing, Some("XL"), vec![]),
            (Finding::OptionRenamed, Some("L"), vec![]),
            (Finding::OptionUnmapped, None, vec![7, 12]),
            (Finding::LabelsConflict, None, vec![9]),
            (Finding::WriteRejected, Some("S"), vec![]),
        ],
        "the cleared entry is not listed"
    );
    for (warning, opened) in warnings.iter().zip([90, 80, 70, 60, 50, 40, 30]) {
        assert_eq!(warning.kind(), pb::WarningKind::FieldDrift);
        assert_eq!(warning.project, PROJECT);
        assert_eq!(warning.opened_at, Some(Timestamp::from(at(opened))));
        let hex = warning.id.strip_prefix("field_drift:").expect("the prefix");
        assert_eq!(hex.len(), 64, "{hex}");
        let drift = drift(warning);
        assert_eq!(
            (drift.tracker.as_str(), drift.role.as_str()),
            (TRACKER, "size")
        );
        assert_eq!(drift.last_checked_at, Some(Timestamp::from(at(500))));
    }
    assert_eq!(
        warnings[2].summary,
        "Field drift on tracker issues, role size: option_missing"
    );
}

#[tokio::test]
async fn an_entry_stored_without_opened_at_opened_when_reported() {
    let env = Env::new().await;
    let mut old = entry("field_missing", 0);
    old.as_object_mut().expect("an object").remove("opened_at");
    env.store(PROJECT, "size", &json!([old]), None).await;
    let warnings = env.warnings(PROJECT).await;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].opened_at, Some(Timestamp::from(at(1))));
    assert_eq!(drift(&warnings[0]).last_checked_at, None);
}

#[tokio::test]
async fn an_outage_is_listed_until_the_component_is_operational() {
    let env = Env::new().await;
    env.poll("operational").await;
    assert!(env.warnings(PROJECT).await.is_empty());
    env.poll("major_outage").await;
    let open = env.warnings(PROJECT).await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].kind(), pb::WarningKind::GithubOutage);
    assert_eq!(open[0].project, "", "an outage is plane-wide");
    assert!(open[0].id.starts_with("github_outage:"), "{}", open[0].id);
    let component = WatchedComponent::Actions.name();
    assert_eq!(
        open[0].summary,
        format!("GitHub {component} is not operational")
    );
    let reachable = outage(&open[0]);
    assert_eq!(reachable.component, component);
    assert_eq!(reachable.status, "major_outage");
    assert_eq!(reachable.status_since, open[0].opened_at);
    assert!(reachable.last_polled_at.is_some());
    assert_eq!(reachable.unreachable_since, None);
    // Another bad status keeps the outage, with the status's own start.
    env.poll("partial_outage").await;
    let worse = env.warnings(PROJECT).await;
    assert_eq!(worse[0].id, open[0].id);
    assert_eq!(worse[0].opened_at, open[0].opened_at);
    assert_eq!(outage(&worse[0]).status, "partial_outage");
    assert_ne!(outage(&worse[0]).status_since, open[0].opened_at);
    // While the page cannot be read, it stays open under its last known status.
    PgGithubStatus::new(env.pool.clone())
        .mark_unreachable()
        .await
        .expect("the failed poll is recorded");
    let unreachable = env.warnings(PROJECT).await;
    assert_eq!(unreachable[0].id, open[0].id);
    assert_eq!(outage(&unreachable[0]).status, "partial_outage");
    assert!(outage(&unreachable[0]).unreachable_since.is_some());
    env.poll("operational").await;
    assert!(env.warnings(PROJECT).await.is_empty());
}

#[tokio::test]
async fn the_filters_and_the_pages_span_both_sources() {
    let env = Env::new().await;
    // One entry older than the outage and one after it.
    let later = 4_000_000_000;
    let stored = json!([entry("field_missing", 10), entry("field_recreated", later)]);
    env.store(PROJECT, "size", &stored, None).await;
    env.poll("major_outage").await;
    use pb::WarningKind::{FieldDrift, GithubOutage};
    let kinds = |warnings: &[pb::Warning]| -> Vec<pb::WarningKind> {
        warnings.iter().map(pb::Warning::kind).collect()
    };
    let all = env.warnings(PROJECT).await;
    assert_eq!(kinds(&all), [FieldDrift, GithubOutage, FieldDrift]);
    for (filter, expected) in [
        (
            pb::ListWarningsRequest {
                kinds: vec![FieldDrift as i32],
                ..of(PROJECT)
            },
            vec![FieldDrift, FieldDrift],
        ),
        (
            pb::ListWarningsRequest {
                plane_wide: Some(true),
                ..of(PROJECT)
            },
            vec![GithubOutage],
        ),
        (
            pb::ListWarningsRequest {
                plane_wide: Some(false),
                ..of(PROJECT)
            },
            vec![FieldDrift, FieldDrift],
        ),
    ] {
        let response = env.request(filter).await.expect("the warnings are listed");
        assert_eq!(kinds(&response.warnings), expected);
    }
    let mut paged = Vec::new();
    let mut page_token = String::new();
    loop {
        let response = env
            .request(pb::ListWarningsRequest {
                page_size: 1,
                page_token,
                ..of(PROJECT)
            })
            .await
            .expect("a page");
        paged.extend(response.warnings);
        page_token = response.next_page_token;
        if page_token.is_empty() {
            break;
        }
    }
    assert_eq!(paged, all);
}

#[tokio::test]
async fn projects_that_share_a_tracker_key_list_their_own_drift() {
    let env = Env::new().await;
    let stored = json!([entry("field_missing", 10)]);
    env.store(PROJECT, "size", &stored, None).await;
    env.store(OTHER, "size", &stored, None).await;
    env.poll("major_outage").await;
    let projects = |warnings: &[pb::Warning]| -> Vec<String> {
        warnings
            .iter()
            .map(|warning| warning.project.clone())
            .collect()
    };
    let (one, two) = (env.warnings(PROJECT).await, env.warnings(OTHER).await);
    assert_eq!(projects(&one), ["", PROJECT]);
    assert_eq!(projects(&two), ["", OTHER]);
    assert_ne!(one[1].id, two[1].id, "the project is part of the id");
    // One project drops the tracker: its drift goes, and the other's stays.
    env.execute(
        "DELETE FROM mintswarm.project_trackers WHERE project_id = $1",
        PROJECT,
    )
    .await;
    assert_eq!(projects(&env.warnings(PROJECT).await), [""]);
    assert_eq!(env.warnings(OTHER).await, two);
}

#[tokio::test]
async fn an_unreadable_drift_entry_fails_the_call() {
    let env = Env::new().await;
    // A cleared entry and an active one: either fails the whole call, whatever the filters.
    let malformed = with(entry("field_missing", 10), "opened_at", json!("soon"));
    let cleared = with(malformed.clone(), "cleared_at", json!(20_000_000));
    env.poll("major_outage").await;
    for (role, stored) in [("size", malformed), ("priority", cleared)] {
        env.store(PROJECT, role, &json!([stored]), None).await;
        for plane_wide in [None, Some(true)] {
            let status = env
                .request(pb::ListWarningsRequest {
                    plane_wide,
                    ..of(PROJECT)
                })
                .await
                .expect_err("the call fails");
            assert_eq!(status.code(), Code::Internal);
            let details = status.get_error_details();
            let info = details.error_info().expect("an ErrorInfo");
            assert_eq!(info.reason, "DATABASE_FAILED");
            assert!(!status.message().contains("soon"), "{status:?}");
        }
        env.execute(
            "DELETE FROM mintswarm.field_maps WHERE project_id = $1",
            PROJECT,
        )
        .await;
    }
    // Another project's entry fails nothing here.
    let malformed = with(entry("field_missing", 10), "finding", json!("nope"));
    env.store(OTHER, "size", &json!([malformed]), None).await;
    assert_eq!(env.warnings(PROJECT).await.len(), 1);
}

#[tokio::test]
async fn an_unknown_project_is_not_found() {
    let env = Env::new().await;
    env.poll("major_outage").await;
    let status = env.request(of("nope")).await.expect_err("no such project");
    assert_eq!(status.code(), Code::NotFound);
    let details = status.get_error_details();
    let info = details.error_info().expect("an ErrorInfo");
    assert_eq!(info.reason, "PROJECT_NOT_FOUND");
}

/// Issue 7, for the reads of the `priority` role.
fn issue() -> Issue {
    Issue {
        number: IssueNumber(7),
        title: "Issue 7".into(),
        body: String::new(),
        state: "open".into(),
        labels: Vec::new(),
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login("maintainer".into()),
        author_is_bot: false,
        url: String::new(),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// Reads the `priority` role of issue 7 for `job` as the plane does, with the settings `host` serves now,
/// the field missing or unset; whether the role is mapped.
async fn read_priority(
    env: &Env,
    job: &ObservingJob,
    host: &FakeHost,
    record: &ProjectRecord,
    missing: bool,
) -> bool {
    let tracker = FakeTracker::new(Login("bot".into()));
    tracker.add_issue(issue());
    if missing {
        tracker.fail_fields(
            &IssueNumber(7),
            FieldError::Field(FieldFinding::FieldMissing),
        );
    }
    let context = FieldMapsContext {
        maps: &PgFieldMaps::new(env.pool.clone()),
        pins: &PgPins::new(env.queue.clone()),
        host,
        blobs: &MemoryBlobs::new(),
        warnings: &TracingWarnings,
        record,
        tracker: &record.trackers()[0].tracker_key,
    };
    read_role::<PriorityRole, _, _, _, _>(
        &context,
        &tracker,
        job,
        &WorkItemId("1".into()),
        IssueNumber(7),
        None,
    )
    .await
    .is_some()
}

#[tokio::test]
async fn a_warning_closes_with_its_drift_and_a_revived_one_is_new() {
    let env = Env::new().await;
    let record = record(PROJECT, &[("o/a", "main")], "o/a");
    env.add_tracker(PROJECT, record.trackers()[0].tracker_key.as_str())
        .await;
    let job = env.job().await;
    let host = FakeHost::new();
    for (head, mapping) in [(HEAD_2, OFF), (HEAD_1, MAPPED)] {
        host.set_head("o/a", "mintswarm-settings", head);
        host.put_file("o/a", head, "settings.yaml", SETTINGS);
        host.put_file("o/a", head, "mappings/default.yaml", mapping);
    }
    assert!(read_priority(&env, &job, &host, &record, true).await);
    let opened = env.warnings(PROJECT).await;
    assert_eq!(opened.len(), 1);
    assert_eq!(drift(&opened[0]).role, "priority");
    assert!(drift(&opened[0]).last_checked_at.is_some());
    // A clean read clears the entry and closes the warning.
    read_priority(&env, &job, &host, &record, false).await;
    assert!(env.warnings(PROJECT).await.is_empty());
    // The finding comes back: another opening, under a new id.
    read_priority(&env, &job, &host, &record, true).await;
    let revived = env.warnings(PROJECT).await;
    assert_eq!(revived.len(), 1);
    assert_ne!(revived[0].id, opened[0].id);
    let time = |warning: &pb::Warning| {
        let at = warning.opened_at.expect("opened_at is set");
        (at.seconds, at.nanos)
    };
    assert!(time(&revived[0]) > time(&opened[0]));
    // Read again, it is the same warning.
    read_priority(&env, &job, &host, &record, true).await;
    assert_eq!(env.warnings(PROJECT).await[0].id, revived[0].id);
    // The role is turned off: its next read closes the warning.
    host.set_head("o/a", "mintswarm-settings", HEAD_2);
    assert!(!read_priority(&env, &job, &host, &record, true).await);
    assert!(env.warnings(PROJECT).await.is_empty());
}
