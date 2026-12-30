//! The field maps against a real database, with the fake tracker, the fake host, the blob store
//! and a recording warnings sink: drift found by passive reads and writes, reported once per
//! sha256 with one `field_map_drift` event and one warning, fallback by scope, clearing, the
//! silent reset, a role turned off and on, the read points and their cache, the head resolve of
//! any role, the ordering and check rules, a failing operator check, the stale-sha guard, the lock
//! wait, and readings that never block.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::{BlobStore, PgBlobs, PutError};
use mintswarm_core::field_maps::{
    DriftWarning, FIELD_MAP_DRIFT, FieldMapKey, FieldMapRow, FieldMapsContext, FieldReading,
    MapState, Observation, ObservingJob, OperatorFinding, OperatorWarnings, PgFieldMaps, Recorded,
    ResolveError, Resolved, Standing, ValueSource, config_source, entry_sha256, observe_write,
    read_role, resolve, resolve_head as resolve_at_head,
};
use mintswarm_core::migrations;
use mintswarm_core::pins::{PgPins, pin_item};
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::{parts, record};
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldMap, FieldRead, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::ids::{
    IssueNumber, JobId, MappingName, ProjectId, RevId, TrackerKey, WorkItemId,
};
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::role::{Preset, ReadPoint, Role, SizeRole};
use mintswarm_domain::scale::Size;
use mintswarm_domain::tracker::{Fields, Issue, IssueType, Login};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::{Client, NoTls};

/// The plane's App slug-to-role pairs the pins load with: the keeper's.
fn pairs() -> Vec<(String, AppRole)> {
    vec![("mintswarm-dev-keeper".to_owned(), AppRole::Keeper)]
}

const PROJECT: &str = "p";
const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEAD_1: &str = "1111111111111111111111111111111111111111";
const HEAD_2: &str = "2222222222222222222222222222222222222222";
const HEAD_3: &str = "3333333333333333333333333333333333333333";
const HEAD_4: &str = "4444444444444444444444444444444444444444";
const SOURCE: &str = "o/a::mappings/default";
const OTHER_SHA: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const OTHER_SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 2 }\n";
/// A mapping with no `size` entry.
const ABSENT: &str = "fields: {}\n";
/// A mapping whose `size` entry is `off`.
const OFF: &str = "fields:\n  size:\n    source: off\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";

/// The size entry on the field `field`, with the canonical options.
fn mapping(field: &str, extra: &str) -> String {
    let options: String = ["XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL"]
        .iter()
        .map(|name| format!("      \"{name}\": {{ range: \"{name}\" }}\n"))
        .collect();
    format!(
        "{extra}fields:\n  size:\n    source: field\n    field: {field}\n    default: M\n    options:\n{options}"
    )
}

/// The `size` role read at the work head instead, for the head's read point.
struct HeadSize;

impl Role for HeadSize {
    type Scale = Size;
    const NAME: &'static str = "size";
    const READ_POINT: ReadPoint = ReadPoint::WorkHead;
    const PRESETS: &'static [Preset] = &[];
}

#[derive(Debug, Default)]
struct Recording(Mutex<Vec<DriftWarning>>);

impl OperatorWarnings for Recording {
    fn warn(&self, warning: &DriftWarning) {
        self.0
            .lock()
            .expect("the lock is not poisoned")
            .push(warning.clone());
    }
}

impl Recording {
    fn count(&self) -> usize {
        self.0.lock().expect("the lock is not poisoned").len()
    }
}

/// A tracker whose reads answer as scripted per issue, for shapes the fake tracker never gives.
#[derive(Debug, Default)]
struct Scripted(Mutex<std::collections::HashMap<u64, Result<FieldRead, FieldError>>>);

impl Scripted {
    fn answer(&self, issue: u64, result: Result<FieldRead, FieldError>) {
        self.0
            .lock()
            .expect("the lock is not poisoned")
            .insert(issue, result);
    }
}

impl Fields for Scripted {
    async fn read_field(
        &self,
        issue: IssueNumber,
        _field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        self.0
            .lock()
            .expect("the lock is not poisoned")
            .get(&issue.0)
            .cloned()
            .unwrap_or(Ok(FieldRead::Unset))
    }

    async fn set_field(
        &self,
        _issue: IssueNumber,
        _field: &FieldRef,
        _option: Option<&str>,
    ) -> Result<(), FieldError> {
        Ok(())
    }
}

fn effort() -> FieldSource {
    FieldSource::Field {
        name: "Effort".into(),
    }
}

fn issue(number: u64) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".into(),
        labels: vec!["mintswarm".into()],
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

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// One entered issue: its work item and its job.
struct Entered {
    item: WorkItemId,
    job: ObservingJob,
}

struct Env {
    db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    pins: PgPins,
    maps: PgFieldMaps,
    blobs: PgBlobs,
    host: FakeHost,
    record: ProjectRecord,
    tracker_key: TrackerKey,
    warnings: Recording,
    tracker: FakeTracker,
}

impl Env {
    async fn new() -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let admin = connect(&db).await;
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&PROJECT],
            )
            .await
            .expect("the test database answers");
        let pool = pool_on(&db);
        let queue = PgJobQueue::new(pool.clone());
        let record = record(PROJECT, &[("o/a", "main")], "o/a");
        let tracker_key = record.trackers()[0].tracker_key.clone();
        let env = Self {
            admin,
            pins: PgPins::new(queue.clone()),
            queue,
            maps: PgFieldMaps::new(pool.clone()),
            blobs: PgBlobs::new(pool),
            host: FakeHost::new(),
            record,
            tracker_key,
            warnings: Recording::default(),
            tracker: FakeTracker::new(Login("bot".into())),
            db,
        };
        env.serve(HEAD_1, SETTINGS, &mapping("Effort", ""));
        for number in 1..=20 {
            env.tracker.add_issue(issue(number));
        }
        env
    }

    /// Serves the definitions at the base and the settings at `head` with `settings` and
    /// `mapping`, the settings ref's head moved to `head`.
    fn serve(&self, head: &str, settings: &str, mapping: &str) {
        let host = &self.host;
        host.set_head("o/a", "main", BASE);
        host.set_head("o/a", "mintswarm-settings", head);
        host.put_file("o/a", BASE, ".mintswarm/definitions.yaml", "{}\n");
        host.put_file("o/a", BASE, ".mintswarm/repositories/o--a.yaml", REPOSITORY);
        host.put_file("o/a", head, "settings.yaml", settings);
        host.put_file("o/a", head, "mappings/default.yaml", mapping);
    }

    fn source(&self) -> String {
        config_source(&self.record, &self.tracker_key).expect("the record names the tracker")
    }

    fn key(&self) -> FieldMapKey {
        FieldMapKey::of::<SizeRole>(ProjectId(PROJECT.into()), self.tracker_key.clone())
    }

    fn context(&self) -> FieldMapsContext<'_, FakeHost, PgBlobs, Recording> {
        self.context_on(&self.maps)
    }

    fn context_on<'a>(
        &'a self,
        maps: &'a PgFieldMaps,
    ) -> FieldMapsContext<'a, FakeHost, PgBlobs, Recording> {
        FieldMapsContext {
            maps,
            pins: &self.pins,
            host: &self.host,
            blobs: &self.blobs,
            warnings: &self.warnings,
            record: &self.record,
            tracker: &self.tracker_key,
        }
    }

    /// Enters issue `number` as a work item with one plane job, and pins it at what the host
    /// serves now.
    async fn enter(&self, number: u64) -> Entered {
        let id = self
            .queue
            .insert(
                vec![NewJob {
                    scope: NewJobScope::Item(NewWorkItem {
                        project: ProjectId(PROJECT.into()),
                        issue: IssueNumber(number),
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
        let item = self.item_of(&id).await;
        let pins = pin_item(&self.host, &self.record, &pairs(), &self.blobs)
            .await
            .expect("the item pins")
            .pins;
        assert!(
            self.pins
                .insert(&item, &pins)
                .await
                .expect("the pins store")
        );
        Entered {
            item,
            job: ObservingJob {
                id,
                project: ProjectId(PROJECT.into()),
                issue: IssueNumber(number),
            },
        }
    }

    async fn item_of(&self, job: &JobId) -> WorkItemId {
        let id: i64 = job.0.parse().expect("a decimal job id");
        let row = self
            .admin
            .query_one(
                "SELECT work_item_id FROM mintswarm.jobs WHERE id = $1",
                &[&id],
            )
            .await
            .expect("the job is there");
        WorkItemId(row.get::<_, i64>(0).to_string())
    }

    /// Reads `size` on the entered issue through `fields`.
    async fn read_with<F: Fields>(&self, fields: &F, entered: &Entered) -> FieldReading<Size> {
        read_role::<SizeRole, _, _, _, _>(
            &self.context(),
            fields,
            &entered.job,
            &entered.item,
            entered.job.issue.clone(),
            None,
        )
        .await
        .expect("the size role is mapped")
    }

    async fn read(&self, entered: &Entered) -> FieldReading<Size> {
        self.read_with(&self.tracker, entered).await
    }

    async fn row(&self) -> FieldMapRow {
        self.maps
            .get(&self.key(), None)
            .await
            .expect("the row reads")
            .0
            .expect("the row is there")
    }

    async fn events(&self) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.job_log WHERE kind = $1",
                &[&FIELD_MAP_DRIFT],
            )
            .await
            .expect("the job log answers")
            .get(0)
    }

    /// The row's `ctid` and `xmax`, which any write changes.
    async fn tuple(&self) -> (String, String) {
        let row = self
            .admin
            .query_one(
                "SELECT ctid::text, xmax::text FROM mintswarm.field_maps",
                &[],
            )
            .await
            .expect("the row is there");
        (row.get(0), row.get(1))
    }

    /// The map of the canonical entry on `Effort`.
    fn map(&self) -> FieldMap<Size> {
        let preset = SizeRole::PRESETS[0];
        FieldMap::new(mintswarm_domain::field::FieldMapSpec {
            source: mintswarm_domain::field::SourceSpec::Field {
                name: "Effort".into(),
            },
            default: "M".into(),
            options: preset.option_specs(),
        })
        .expect("the canonical preset is a valid map")
    }
}

fn fallback(source: ValueSource, finding: FieldFinding) -> FieldReading<Size> {
    FieldReading::Fallback {
        value: Size::M,
        source,
        finding: Some(finding),
    }
}

fn active(row: &FieldMapRow) -> Vec<FieldFinding> {
    row.drift
        .iter()
        .filter(|entry| entry.is_active())
        .map(|entry| entry.finding)
        .collect()
}

#[tokio::test]
async fn field_missing_drifts_the_role_once_and_later_reads_fall_back() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    let first = env.read(&seven).await;
    assert_eq!(
        first,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    let row = env.row().await;
    assert_eq!(row.state, MapState::Drifted);
    assert_eq!(active(&row), [FieldFinding::FieldMissing]);
    assert_eq!(env.events().await, 1);
    assert_eq!(env.warnings.count(), 1);
    let job_id: i64 = seven.job.id.0.parse().unwrap();
    let subject: Option<i64> = env
        .admin
        .query_one(
            "SELECT job_id FROM mintswarm.job_log WHERE kind = $1",
            &[&FIELD_MAP_DRIFT],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(subject, Some(job_id));
    assert_eq!(
        env.read(&seven).await,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    assert_eq!(env.events().await, 1);
    assert_eq!(env.warnings.count(), 1);
}

#[tokio::test]
async fn a_successful_read_ends_a_role_fallback() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let eight = env.enter(8).await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    env.read(&seven).await;
    env.tracker.put_field(&IssueNumber(8), effort(), "L");
    let read = env.read(&eight).await;
    assert!(matches!(read, FieldReading::Mapped(option) if option.name == "L"));
    let row = env.row().await;
    assert_eq!(row.state, MapState::Unverified);
    assert!(active(&row).is_empty());
}

#[tokio::test]
async fn an_unmapped_option_falls_back_alone() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let eight = env.enter(8).await;
    // As the fake tracker returns it: an error naming no option.
    env.tracker.put_field(&IssueNumber(7), effort(), "Huge");
    env.tracker.put_field(&IssueNumber(8), effort(), "L");
    assert_eq!(
        env.read(&seven).await,
        fallback(ValueSource::Unreadable, FieldFinding::OptionUnmapped)
    );
    assert!(matches!(env.read(&eight).await, FieldReading::Mapped(o) if o.name == "L"));
    // As a value the map does not name.
    let scripted = Scripted::default();
    scripted.answer(
        7,
        Ok(FieldRead::Value(FieldValue {
            field_id: Some(1),
            option_id: None,
            name: "Huge".into(),
        })),
    );
    scripted.answer(
        8,
        Ok(FieldRead::Value(FieldValue {
            field_id: Some(1),
            option_id: None,
            name: "L".into(),
        })),
    );
    assert_eq!(
        env.read_with(&scripted, &seven).await,
        fallback(ValueSource::Unreadable, FieldFinding::OptionUnmapped)
    );
    assert!(
        matches!(env.read_with(&scripted, &eight).await, FieldReading::Mapped(o) if o.name == "L")
    );
    let row = env.row().await;
    assert_eq!(row.state, MapState::Drifted);
    assert_eq!(
        env.events().await,
        2,
        "the nameless entry and the one for Huge"
    );
}

#[tokio::test]
async fn a_labels_conflict_falls_back_for_that_issue() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let eight = env.enter(8).await;
    env.tracker
        .put_conflict(&IssueNumber(7), effort(), &["S", "L"]);
    env.tracker.put_field(&IssueNumber(8), effort(), "L");
    assert_eq!(
        env.read(&seven).await,
        fallback(ValueSource::Unreadable, FieldFinding::LabelsConflict)
    );
    let row = env.row().await;
    assert_eq!(row.state, MapState::Unverified);
    assert_eq!(active(&row), [FieldFinding::LabelsConflict]);
    assert!(matches!(env.read(&eight).await, FieldReading::Mapped(o) if o.name == "L"));
}

#[tokio::test]
async fn a_transport_error_is_no_drift() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let before = env.row().await;
    env.tracker
        .fail_fields(&IssueNumber(7), FieldError::Transport("GET /x: 502".into()));
    assert_eq!(
        env.read(&seven).await,
        FieldReading::Fallback {
            value: Size::M,
            source: ValueSource::Default,
            finding: None
        }
    );
    let with_last = read_role::<SizeRole, _, _, _, _>(
        &env.context(),
        &env.tracker,
        &seven.job,
        &seven.item,
        IssueNumber(7),
        Some(Size::Xl),
    )
    .await;
    assert_eq!(with_last, Some(FieldReading::LastGood { value: Size::Xl }));
    let after = env.row().await;
    assert_eq!(after.drift, before.drift);
    assert_eq!(after.state, before.state);
    assert_eq!(after.revision, before.revision);
    assert_eq!(env.events().await, 0);
    assert_eq!(env.warnings.count(), 0);
}

#[tokio::test]
async fn a_finding_is_reported_once_per_sha256() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let eight = env.enter(8).await;
    let nine = env.enter(9).await;
    env.tracker.put_field(&IssueNumber(7), effort(), "Huge");
    env.tracker.put_field(&IssueNumber(8), effort(), "Huge");
    // Twice concurrently, from two pools.
    let other = PgFieldMaps::new(pool_on(&env.db));
    let one = env.context();
    let two = env.context_on(&other);
    let (a, b) = tokio::join!(
        read_role::<SizeRole, _, _, _, _>(
            &one,
            &env.tracker,
            &seven.job,
            &seven.item,
            IssueNumber(7),
            None
        ),
        read_role::<SizeRole, _, _, _, _>(
            &two,
            &env.tracker,
            &seven.job,
            &seven.item,
            IssueNumber(7),
            None
        ),
    );
    assert_eq!(a, b);
    // Again in sequence, and on a second issue holding the same unmapped value.
    env.read(&seven).await;
    env.read(&eight).await;
    assert_eq!(env.events().await, 1);
    assert_eq!(env.warnings.count(), 1);
    assert_eq!(env.row().await.drift[0].issues.len(), 2);
    // Again after it cleared: it comes back silently.
    env.tracker.put_field(&IssueNumber(7), effort(), "M");
    env.tracker.put_field(&IssueNumber(8), effort(), "M");
    env.read(&seven).await;
    env.read(&eight).await;
    assert!(active(&env.row().await).is_empty());
    env.tracker.put_field(&IssueNumber(9), effort(), "Huge");
    env.read(&nine).await;
    assert_eq!(active(&env.row().await), [FieldFinding::OptionUnmapped]);
    assert_eq!(env.events().await, 1);
    assert_eq!(env.warnings.count(), 1);
    // An observation evaluated against a replaced sha256 records nothing.
    let row = env.row().await;
    let observed = env
        .maps
        .observe(
            &env.key(),
            OTHER_SHA,
            row.revision,
            &seven.job,
            &Observation::Read {
                issue: IssueNumber(7),
                result: Err(FieldError::Field(FieldFinding::FieldMissing)),
            },
            &env.map(),
            None,
        )
        .await;
    assert_eq!(observed.recorded, Recorded::Nothing);
    assert_eq!(env.events().await, 1);
}

#[tokio::test]
async fn a_later_successful_read_clears_the_option() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let nine = env.enter(9).await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::OptionMissing),
    );
    let written = observe_write::<SizeRole, _, _, _, _>(
        &env.context(),
        &env.tracker,
        &seven.job,
        &seven.item,
        IssueNumber(7),
        Some("XL"),
    )
    .await;
    assert_eq!(
        written,
        Some(fallback(ValueSource::Default, FieldFinding::OptionMissing))
    );
    assert_eq!(env.row().await.state, MapState::Drifted);
    assert_eq!(env.events().await, 1);
    env.tracker.put_field(&IssueNumber(9), effort(), "XL");
    assert!(matches!(env.read(&nine).await, FieldReading::Mapped(o) if o.name == "XL"));
    let row = env.row().await;
    assert_eq!(row.state, MapState::Unverified);
    assert!(row.drift[0].cleared_at.is_some());
}

#[tokio::test]
async fn a_changed_entry_at_the_base_resets_silently() {
    let env = Env::new().await;
    let old = env.enter(7).await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    env.read(&old).await;
    let drifted = env.row().await;
    assert_eq!(drifted.state, MapState::Drifted);
    // A change elsewhere in the mapping leaves the entry's sha256, and the row, alone.
    env.serve(
        HEAD_2,
        SETTINGS,
        &mapping("Effort", "kinds:\n  source: labels\n"),
    );
    let same = env.enter(8).await;
    env.tracker.put_field(&IssueNumber(8), effort(), "L");
    let sha_before = env.row().await.config_sha256;
    env.tracker.fail_fields(
        &IssueNumber(8),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    env.read(&same).await;
    assert_eq!(env.row().await.config_sha256, sha_before);
    assert_eq!(env.row().await.state, MapState::Drifted);
    // A change to the entry resets it, with no event and no warning.
    env.serve(HEAD_3, SETTINGS, &mapping("Size", ""));
    let new = env.enter(9).await;
    env.tracker
        .fail_fields(&IssueNumber(9), FieldError::Transport("GET /x: 502".into()));
    env.read(&new).await;
    let reset = env.row().await;
    assert_ne!(reset.config_sha256, sha_before);
    assert_eq!(reset.state, MapState::Unverified);
    assert!(reset.drift.is_empty());
    assert_eq!(env.events().await, 1);
    assert_eq!(env.warnings.count(), 1);
    // An item pinned under the old entry is stale: it records nothing and writes nothing.
    let tuple = env.tuple().await;
    assert_eq!(
        env.read(&old).await,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    assert_eq!(env.tuple().await, tuple);
    assert_eq!(env.events().await, 1);
}

#[tokio::test]
async fn an_older_item_under_the_same_mapping_still_counts() {
    let env = Env::new().await;
    let older = env.enter(7).await;
    env.serve(HEAD_2, OTHER_SETTINGS, &mapping("Effort", ""));
    let newer = env.enter(8).await;
    env.read(&newer).await;
    let tracked = env.row().await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    env.read(&older).await;
    let row = env.row().await;
    assert_eq!(
        row.config_at, tracked.config_at,
        "the older pin moves nothing"
    );
    assert_eq!(active(&row), [FieldFinding::FieldMissing]);
    // The fake keeps its field error, so a fresh tracker answers the clean read.
    let tracker = FakeTracker::new(Login("bot".into()));
    tracker.add_issue(issue(7));
    tracker.put_field(&IssueNumber(7), effort(), "L");
    env.read_with(&tracker, &older).await;
    assert!(active(&env.row().await).is_empty());
}

#[tokio::test]
async fn a_pinned_base_resolve_makes_no_host_call_and_no_write_when_the_sha_matches() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let calls = env.host.calls();
    let first = resolve::<SizeRole, _, _>(
        &env.maps,
        &env.pins,
        &env.host,
        &env.blobs,
        &env.record,
        &env.tracker_key,
        &seven.item,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first.standing, Standing::Tracked);
    let revision = env.row().await.revision;
    resolve::<SizeRole, _, _>(
        &env.maps,
        &env.pins,
        &env.host,
        &env.blobs,
        &env.record,
        &env.tracker_key,
        &seven.item,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(env.host.calls(), calls);
    assert_eq!(env.row().await.revision, revision);
}

async fn resolve_head(env: &Env, item: &WorkItemId) -> Option<FieldReading<Size>> {
    let entered = Entered {
        item: item.clone(),
        job: ObservingJob {
            id: JobId("1".into()),
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(7),
        },
    };
    read_role::<HeadSize, _, _, _, _>(
        &env.context(),
        &env.tracker,
        &entered.job,
        &entered.item,
        IssueNumber(7),
        None,
    )
    .await
}

#[tokio::test]
async fn a_work_head_role_is_cached_by_commit_and_sha256() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    resolve_head(&env, &seven.item).await;
    assert_eq!(env.row().await.config_commit, RevId(HEAD_1.into()));
    let calls = env.host.calls();
    assert_eq!(
        resolve_head(&env, &seven.item).await,
        Some(FieldReading::Unset)
    );
    assert_eq!(env.host.calls(), calls + 1, "the head only, no file read");
    // An unrelated settings commit: one miss moves the commit, then hits.
    env.serve(HEAD_2, OTHER_SETTINGS, &mapping("Effort", ""));
    let calls = env.host.calls();
    resolve_head(&env, &seven.item).await;
    assert!(env.host.calls() > calls + 1, "the miss reads the files");
    let moved = env.row().await;
    assert_eq!(moved.config_commit, RevId(HEAD_2.into()));
    let calls = env.host.calls();
    resolve_head(&env, &seven.item).await;
    assert_eq!(env.host.calls(), calls + 1);
    // A failing host gives an unresolved reading.
    env.host.inaccessible();
    assert_eq!(
        resolve_head(&env, &seven.item).await,
        Some(FieldReading::Unresolved { last_good: None })
    );
}

#[tokio::test]
async fn head_resolutions_committed_out_of_order_leave_the_newer_sha() {
    let env = Env::new().await;
    let key = env.key();
    let older = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let newer = older + Duration::from_secs(10);
    let new_sha = "b".repeat(64);
    let old_sha = "c".repeat(64);
    env.maps
        .track_config(&key, &new_sha, SOURCE, &RevId(HEAD_2.into()), newer)
        .await
        .unwrap();
    let skipped = env
        .maps
        .track_config(&key, &old_sha, SOURCE, &RevId(HEAD_1.into()), older)
        .await
        .unwrap();
    assert_eq!(skipped, None);
    let row = env.row().await;
    assert_eq!(row.config_sha256, new_sha);
    // An older reading under the same sha256 moves nothing but is still observed.
    assert_eq!(
        env.maps
            .track_config(&key, &new_sha, SOURCE, &RevId(HEAD_1.into()), older)
            .await
            .unwrap(),
        None
    );
    let seven = env.enter(7).await;
    let observed = env
        .maps
        .observe(
            &key,
            &new_sha,
            row.revision,
            &seven.job,
            &Observation::Read {
                issue: IssueNumber(7),
                result: Err(FieldError::Field(FieldFinding::FieldMissing)),
            },
            &env.map(),
            None,
        )
        .await;
    assert_eq!(observed.recorded, Recorded::Written);
    assert_eq!(env.row().await.config_commit, RevId(HEAD_2.into()));
}

#[tokio::test]
async fn a_reset_between_tracking_and_observing_records_nothing() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let row = env.row().await;
    let later = row.config_at + Duration::from_secs(60);
    env.maps
        .track_config(
            &env.key(),
            OTHER_SHA,
            &env.source(),
            &RevId(HEAD_2.into()),
            later,
        )
        .await
        .unwrap();
    let reset = env.row().await;
    let observed = env
        .maps
        .observe(
            &env.key(),
            &row.config_sha256,
            reset.revision,
            &seven.job,
            &Observation::Read {
                issue: IssueNumber(7),
                result: Err(FieldError::Field(FieldFinding::FieldMissing)),
            },
            &env.map(),
            None,
        )
        .await;
    assert_eq!(observed.recorded, Recorded::Nothing);
    assert!(observed.reported.is_empty());
    assert_eq!(env.row().await, reset);
    assert_eq!(env.events().await, 0);
}

/// Observes a read of the entered issue under `sha` with `revision_read`, directly.
async fn observe_read(
    env: &Env,
    entered: &Entered,
    sha: &str,
    revision_read: u64,
    result: Result<FieldRead, FieldError>,
) -> mintswarm_core::field_maps::Observed<Size> {
    env.maps
        .observe(
            &env.key(),
            sha,
            revision_read,
            &entered.job,
            &Observation::Read {
                issue: entered.job.issue.clone(),
                result,
            },
            &env.map(),
            None,
        )
        .await
}

#[tokio::test]
async fn a_success_clears_what_it_saw() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let sha = env.row().await.config_sha256;
    let observe = |revision_read, result| observe_read(&env, &seven, &sha, revision_read, result);
    let missing = || Err(FieldError::Field(FieldFinding::FieldMissing));
    // Clean path: a success read before the finding committed keeps it.
    let read_before = env.row().await.revision;
    observe(read_before, missing()).await;
    let kept = observe(read_before, Ok(FieldRead::Unset)).await;
    assert_eq!(kept.recorded, Recorded::Nothing);
    assert_eq!(active(&env.row().await), [FieldFinding::FieldMissing]);
    // One read after it clears it.
    let cleared = observe(env.row().await.revision, Ok(FieldRead::Unset)).await;
    assert_eq!(cleared.recorded, Recorded::Written);
    assert!(active(&env.row().await).is_empty());
    // Locked path: a success that records an option id keeps a newer finding.
    let read_before = env.row().await.revision;
    observe(read_before, missing()).await;
    let with_id = Ok(FieldRead::Value(FieldValue {
        field_id: Some(1),
        option_id: Some(5),
        name: "L".into(),
    }));
    let locked = observe(read_before, with_id.clone()).await;
    assert_eq!(locked.recorded, Recorded::Written);
    let row = env.row().await;
    assert_eq!(row.options.get("L"), Some(&5));
    assert_eq!(active(&row), [FieldFinding::FieldMissing]);
    let cleared = observe(row.revision, with_id).await;
    assert_eq!(cleared.recorded, Recorded::Written);
    assert!(active(&env.row().await).is_empty());
}

#[tokio::test]
async fn concurrent_clean_reads_take_the_fast_path() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    let eight = env.enter(8).await;
    env.read(&seven).await;
    let before = env.row().await;
    let (a, b) = tokio::join!(env.read(&seven), env.read(&eight));
    assert_eq!((a, b), (FieldReading::Unset, FieldReading::Unset));
    let after = env.row().await;
    assert_eq!(after.revision, before.revision);
    assert!(after.checked_at >= before.checked_at);
}

#[tokio::test]
async fn a_failure_in_flight_across_a_passing_check_records_nothing() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let row = env.row().await;
    // The operator check commits while the tracker call is in flight, and the call then fails.
    let during = CheckDuring {
        maps: env.maps.clone(),
        key: env.key(),
        sha256: row.config_sha256.clone(),
        passed: Mutex::new(false),
    };
    let reading = env.read_with(&during, &seven).await;
    assert!(*during.passed.lock().expect("the lock is not poisoned"));
    assert_eq!(
        reading,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    let checked = env.row().await;
    assert_eq!(checked.state, MapState::Ok);
    assert!(active(&checked).is_empty());
    assert_eq!(env.events().await, 0);
    assert_eq!(env.warnings.count(), 0);
}

/// A tracker whose read commits a passing operator check, then fails with `field_missing`.
#[derive(Debug)]
struct CheckDuring {
    maps: PgFieldMaps,
    key: FieldMapKey,
    sha256: String,
    passed: Mutex<bool>,
}

impl Fields for CheckDuring {
    async fn read_field(
        &self,
        _issue: IssueNumber,
        _field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        let passed = self
            .maps
            .check_passed(&self.key, &self.sha256, Default::default())
            .await
            .expect("the check is recorded");
        *self.passed.lock().expect("the lock is not poisoned") = passed;
        Err(FieldError::Field(FieldFinding::FieldMissing))
    }

    async fn set_field(
        &self,
        _issue: IssueNumber,
        _field: &FieldRef,
        _option: Option<&str>,
    ) -> Result<(), FieldError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_passing_check_clears_mapping_findings() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.tracker.put_field(&IssueNumber(7), effort(), "Huge");
    env.read(&seven).await;
    let row = env.row().await;
    assert_eq!(row.state, MapState::Drifted);
    env.maps
        .check_passed(&env.key(), &row.config_sha256, [("L".to_owned(), 5)].into())
        .await
        .unwrap();
    let checked = env.row().await;
    assert_eq!(checked.state, MapState::Ok);
    assert!(active(&checked).is_empty());
    assert_eq!(checked.checked_revision, Some(checked.revision));
    assert!(checked.full_checked_at.is_some());
    assert!(
        !env.maps
            .check_passed(&env.key(), OTHER_SHA, Default::default())
            .await
            .unwrap()
    );
}

/// The findings of a check that found the option `L` renamed to `Large`.
fn renamed() -> Vec<OperatorFinding> {
    let named = |finding, option: &str| OperatorFinding {
        finding,
        option: Some(option.to_owned()),
    };
    vec![
        named(FieldFinding::OptionMissing, "L"),
        named(FieldFinding::OptionRenamed, "L"),
        named(FieldFinding::OptionUnmapped, "Large"),
    ]
}

/// The active entries of `row`, with their options.
fn active_named(row: &FieldMapRow) -> Vec<(FieldFinding, Option<String>)> {
    let mut entries: Vec<_> = row
        .drift
        .iter()
        .filter(|entry| entry.is_active())
        .map(|entry| (entry.finding, entry.option.clone()))
        .collect();
    entries.sort_by(|one, other| (one.0.as_str(), &one.1).cmp(&(other.0.as_str(), &other.1)));
    entries
}

#[tokio::test]
async fn a_failing_check_records_its_findings_and_appends_no_event() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::OptionUnmapped),
    );
    env.read(&seven).await;
    let row = env.row().await;
    assert_eq!(env.events().await, 1);
    let listed: std::collections::BTreeMap<String, u64> =
        [("Large".to_owned(), 5), ("M".to_owned(), 6)].into();
    assert!(
        env.maps
            .check_failed(&env.key(), &row.config_sha256, listed.clone(), &renamed())
            .await
            .unwrap()
    );
    let failed = env.row().await;
    assert_eq!(failed.state, MapState::Drifted);
    assert_eq!(failed.revision, row.revision + 1);
    assert_eq!(failed.checked_revision, Some(failed.revision));
    assert_eq!(failed.full_checked_at, None);
    let expected: Vec<(FieldFinding, Option<String>)> = renamed()
        .into_iter()
        .map(|found| (found.finding, found.option))
        .collect();
    assert_eq!(active_named(&failed), expected);
    // The nameless entry the passive read left is cleared by the full listing.
    assert!(
        failed
            .drift
            .iter()
            .any(|entry| entry.is_nameless() && !entry.is_active())
    );
    assert_eq!(failed.options, listed);
    assert_eq!(env.events().await, 1, "the check appends no event");
    assert_eq!(env.warnings.count(), 1);

    // A second failing check with the same findings clears none of them.
    assert!(
        env.maps
            .check_failed(&env.key(), &row.config_sha256, listed, &renamed())
            .await
            .unwrap()
    );
    let again = env.row().await;
    assert_eq!(active_named(&again), expected);
    assert_eq!(again.drift, failed.drift);

    // Another sha256 writes nothing.
    assert!(
        !env.maps
            .check_failed(&env.key(), OTHER_SHA, Default::default(), &renamed())
            .await
            .unwrap()
    );

    // A passing check after it clears every mapping finding and sets ok.
    assert!(
        env.maps
            .check_passed(&env.key(), &row.config_sha256, Default::default())
            .await
            .unwrap()
    );
    let passed = env.row().await;
    assert_eq!(passed.state, MapState::Ok);
    assert!(active(&passed).is_empty());
    assert!(passed.full_checked_at.is_some());
}

#[tokio::test]
async fn an_observation_read_before_a_failing_check_records_nothing() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let row = env.row().await;
    // The failing check commits while the tracker call is in flight, and the call then fails.
    let during = FailDuring {
        maps: env.maps.clone(),
        key: env.key(),
        sha256: row.config_sha256.clone(),
        failed: Mutex::new(false),
    };
    env.read_with(&during, &seven).await;
    assert!(*during.failed.lock().expect("the lock is not poisoned"));
    let checked = env.row().await;
    assert_eq!(active(&checked), [FieldFinding::OptionMissing]);
    assert_eq!(env.events().await, 0);
    assert_eq!(env.warnings.count(), 0);
}

/// A tracker whose read commits a failing operator check of `L` missing, then fails with
/// `field_missing`.
#[derive(Debug)]
struct FailDuring {
    maps: PgFieldMaps,
    key: FieldMapKey,
    sha256: String,
    failed: Mutex<bool>,
}

impl Fields for FailDuring {
    async fn read_field(
        &self,
        _issue: IssueNumber,
        _field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        let missing = [OperatorFinding {
            finding: FieldFinding::OptionMissing,
            option: Some("L".to_owned()),
        }];
        let failed = self
            .maps
            .check_failed(&self.key, &self.sha256, Default::default(), &missing)
            .await
            .expect("the check is recorded");
        *self.failed.lock().expect("the lock is not poisoned") = failed;
        Err(FieldError::Field(FieldFinding::FieldMissing))
    }

    async fn set_field(
        &self,
        _issue: IssueNumber,
        _field: &FieldRef,
        _option: Option<&str>,
    ) -> Result<(), FieldError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_pinned_base_role_resolves_at_the_settings_head() {
    let env = Env::new().await;
    let resolved = resolve_at_head::<SizeRole, _, _>(
        &env.maps,
        &env.host,
        &env.blobs,
        &env.record,
        &env.tracker_key,
    )
    .await
    .expect("the head resolves")
    .expect("the size role is mapped");
    assert_eq!(resolved.commit, RevId(HEAD_1.to_owned()));
    assert_eq!(resolved.standing, Standing::Tracked);
    let row = env.row().await;
    assert_eq!(row.config_commit, RevId(HEAD_1.to_owned()));
    assert_eq!(row.config_sha256, resolved.sha256);
    // A head that moved to an off entry tracks it, and gives no reading.
    env.serve(HEAD_2, SETTINGS, OFF);
    let off = resolve_at_head::<SizeRole, _, _>(
        &env.maps,
        &env.host,
        &env.blobs,
        &env.record,
        &env.tracker_key,
    )
    .await
    .expect("the head resolves");
    assert!(off.is_none());
    assert_eq!(env.row().await.config_commit, RevId(HEAD_2.to_owned()));
}

#[tokio::test]
async fn a_held_row_lock_gives_a_reading_within_the_wait() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let holder = connect(&env.db).await;
    holder
        .batch_execute("BEGIN; SELECT 1 FROM mintswarm.field_maps FOR UPDATE;")
        .await
        .unwrap();
    let maps = env.maps.clone().with_lock_wait(Duration::from_millis(100));
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    let started = Instant::now();
    let reading = read_role::<SizeRole, _, _, _, _>(
        &env.context_on(&maps),
        &env.tracker,
        &seven.job,
        &seven.item,
        IssueNumber(7),
        None,
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(
        reading,
        Some(fallback(ValueSource::Default, FieldFinding::FieldMissing))
    );
    holder.batch_execute("ROLLBACK").await.unwrap();
    assert!(active(&env.row().await).is_empty());
    assert_eq!(env.events().await, 0);
    assert_eq!(env.warnings.count(), 0);
}

/// A context like the environment's, over `record` instead.
fn context_with<'a>(
    env: &'a Env,
    record: &'a ProjectRecord,
) -> FieldMapsContext<'a, FakeHost, PgBlobs, Recording> {
    FieldMapsContext {
        record,
        ..env.context()
    }
}

/// Reads the head-read role on the entered issue with the project record `record`.
async fn read_head_with(
    env: &Env,
    entered: &Entered,
    record: &ProjectRecord,
) -> Option<FieldReading<Size>> {
    read_role::<HeadSize, _, _, _, _>(
        &context_with(env, record),
        &env.tracker,
        &entered.job,
        &entered.item,
        entered.job.issue.clone(),
        None,
    )
    .await
}

#[tokio::test]
async fn a_repointed_or_removed_tracker_bypasses_the_head_cache() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    resolve_head(&env, &seven.item).await;
    let cached = env.row().await;
    assert_eq!(cached.config_source, env.source());
    // The record points the tracker at another mapping at the same head.
    env.host
        .put_file("o/a", HEAD_1, "mappings/other.yaml", &mapping("Size", ""));
    let mut repointed = parts(PROJECT, &[("o/a", "main")], "o/a");
    repointed.trackers[0].mapping = MappingName::new("other").expect("a mapping name");
    let repointed = ProjectRecord::new(repointed).expect("a valid record");
    let read = |record| read_head_with(&env, &seven, record);
    let calls = env.host.calls();
    assert_eq!(read(&repointed).await, Some(FieldReading::Unset));
    assert!(env.host.calls() > calls + 1, "the cache is bypassed");
    let moved = env.row().await;
    assert_eq!(moved.config_commit, cached.config_commit);
    assert_eq!(
        moved.config_source,
        config_source(&repointed, &env.tracker_key).expect("the record names the tracker")
    );
    assert_ne!(moved.config_sha256, cached.config_sha256);
    // The record no longer names the tracker at all: no cache, and the read is unresolved.
    let mut removed = parts(PROJECT, &[("o/a", "main")], "o/a");
    let other = TrackerKey::new("other").expect("a tracker key");
    removed.trackers[0].tracker_key = other.clone();
    removed.decision_tracker = other;
    let removed = ProjectRecord::new(removed).expect("a valid record");
    assert_eq!(
        read(&removed).await,
        Some(FieldReading::Unresolved { last_good: None })
    );
    assert_eq!(env.row().await, moved);
}

/// Resolves role `R` for `item` over `maps` and `blobs`, with the environment's record.
async fn resolve_over<R: Role, B: BlobStore>(
    env: &Env,
    maps: &PgFieldMaps,
    blobs: &B,
    item: &WorkItemId,
) -> Result<Option<Resolved<R::Scale>>, ResolveError> {
    resolve::<R, _, _>(
        maps,
        &env.pins,
        &env.host,
        blobs,
        &env.record,
        &env.tracker_key,
        item,
    )
    .await
}

/// Resolves the pinned `size` role for `entered`.
async fn resolve_pinned(env: &Env, entered: &Entered) -> Option<Resolved<Size>> {
    resolve_over::<SizeRole, _>(env, &env.maps, &env.blobs, &entered.item)
        .await
        .expect("the mapping resolves")
}

/// The sha256 a row tracks for a role that is off.
fn off_sha() -> String {
    entry_sha256(&json!("off"))
}

/// Pins issue `number` at `head` with the settings' mapping document `mapping`.
async fn pinned_at(env: &Env, number: u64, head: &str, mapping: &str) -> Entered {
    env.serve(head, SETTINGS, mapping);
    env.enter(number).await
}

/// Reads `entered` with `field_missing`, so a mapping that counts gets active drift.
async fn read_missing(env: &Env, entered: &Entered) -> FieldReading<Size> {
    env.tracker.fail_fields(
        &entered.job.issue,
        FieldError::Field(FieldFinding::FieldMissing),
    );
    env.read(entered).await
}

#[tokio::test]
async fn an_off_read_no_older_than_the_row_closes_its_drift() {
    // Every form of off is tracked under the one sha256.
    for off in [ABSENT, OFF, "{}\n"] {
        let env = Env::new().await;
        let seven = env.enter(7).await;
        read_missing(&env, &seven).await;
        let drifted = env.row().await;
        assert_eq!(active(&drifted), [FieldFinding::FieldMissing]);
        let eight = pinned_at(&env, 8, HEAD_2, off).await;
        assert_eq!(resolve_pinned(&env, &eight).await, None);
        let row = env.row().await;
        assert_eq!(row.config_sha256, off_sha(), "{off}");
        assert_eq!(row.config_commit, RevId(HEAD_2.into()));
        assert!(row.config_at > drifted.config_at);
        assert!(row.revision > drifted.revision);
        assert_eq!(row.state, MapState::Unverified);
        assert!(row.drift.is_empty() && row.options.is_empty());
        // Turning the role off reports nothing.
        assert_eq!((env.events().await, env.warnings.count()), (1, 1));
    }
}

#[tokio::test]
async fn an_off_read_older_than_a_mapped_row_writes_nothing() {
    let env = Env::new().await;
    let off = pinned_at(&env, 7, HEAD_1, OFF).await;
    let mapped = pinned_at(&env, 8, HEAD_2, &mapping("Effort", "")).await;
    read_missing(&env, &mapped).await;
    let tuple = env.tuple().await;
    assert_eq!(resolve_pinned(&env, &off).await, None);
    assert_eq!(env.tuple().await, tuple);
    assert_eq!(active(&env.row().await), [FieldFinding::FieldMissing]);
}

#[tokio::test]
async fn an_off_read_under_the_off_row_moves_it_forward_only() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let older = pinned_at(&env, 8, HEAD_2, OFF).await;
    let first = pinned_at(&env, 9, HEAD_3, OFF).await;
    let same = env.enter(10).await;
    let newer = pinned_at(&env, 11, HEAD_4, ABSENT).await;
    resolve_pinned(&env, &first).await;
    let tracked = env.row().await;
    assert_eq!(tracked.config_sha256, off_sha());
    // At the same commit and source, and at an older one, nothing is written.
    let tuple = env.tuple().await;
    resolve_pinned(&env, &same).await;
    resolve_pinned(&env, &older).await;
    assert_eq!(env.tuple().await, tuple);
    // A newer read at another commit moves the commit and the time.
    resolve_pinned(&env, &newer).await;
    let moved = env.row().await;
    assert_eq!(moved.config_sha256, off_sha());
    assert_eq!(moved.config_commit, RevId(HEAD_4.into()));
    assert!(moved.config_at > tracked.config_at);
    // So does one at the same commit from another source.
    let mut repointed = parts(PROJECT, &[("o/a", "main")], "o/a");
    repointed.trackers[0].mapping = MappingName::new("other").expect("a mapping name");
    let repointed = ProjectRecord::new(repointed).expect("a valid record");
    env.host
        .put_file("o/a", HEAD_4, "mappings/other.yaml", ABSENT);
    read_head_with(&env, &seven, &repointed).await;
    let sourced = env.row().await;
    assert_eq!(sourced.config_commit, moved.config_commit);
    assert_eq!(
        Some(sourced.config_source),
        config_source(&repointed, &env.tracker_key)
    );
}

#[tokio::test]
async fn an_off_read_with_no_row_writes_nothing() {
    let env = Env::new().await;
    let off = pinned_at(&env, 7, HEAD_1, OFF).await;
    assert_eq!(resolve_pinned(&env, &off).await, None);
    assert_eq!(resolve_head(&env, &off.item).await, None);
    let (row, _) = env.maps.get(&env.key(), None).await.unwrap();
    assert_eq!(row, None);
}

#[tokio::test]
async fn a_mapped_read_older_than_the_off_row_reopens_nothing() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    read_missing(&env, &seven).await;
    let off = pinned_at(&env, 8, HEAD_2, OFF).await;
    resolve_pinned(&env, &off).await;
    let tuple = env.tuple().await;
    // The item still falls back on its own mapping, and records nothing.
    assert_eq!(
        read_missing(&env, &seven).await,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    assert_eq!(env.tuple().await, tuple);
    assert!(env.row().await.drift.is_empty());
    assert_eq!((env.events().await, env.warnings.count()), (1, 1));
}

#[tokio::test]
async fn a_mapped_read_no_older_than_the_off_row_reports_drift_afresh() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    read_missing(&env, &seven).await;
    let before = env.row().await;
    let off = pinned_at(&env, 8, HEAD_2, OFF).await;
    resolve_pinned(&env, &off).await;
    let nine = pinned_at(&env, 9, HEAD_3, &mapping("Effort", "")).await;
    read_missing(&env, &nine).await;
    let row = env.row().await;
    assert_eq!(row.config_sha256, before.config_sha256);
    assert_eq!(row.config_commit, RevId(HEAD_3.into()));
    assert_eq!(active(&row), [FieldFinding::FieldMissing]);
    assert!(row.drift[0].opened_at > before.drift[0].opened_at);
    assert!(row.drift[0].since_revision > before.drift[0].since_revision);
    assert_eq!((env.events().await, env.warnings.count()), (2, 2));
}

#[tokio::test]
async fn a_newer_pin_under_the_same_sha256_moves_the_row_forward() {
    let env = Env::new().await;
    let older = env.enter(7).await;
    let newer = pinned_at(&env, 8, HEAD_2, &mapping("Effort", "")).await;
    read_missing(&env, &older).await;
    let before = env.row().await;
    let resolved = resolve_pinned(&env, &newer).await.expect("size is mapped");
    assert_eq!(resolved.standing, Standing::Tracked);
    let moved = env.row().await;
    assert_eq!(moved.config_sha256, before.config_sha256);
    assert_eq!(moved.config_commit, RevId(HEAD_2.into()));
    assert_eq!(moved.config_at, resolved.at);
    assert!(moved.config_at > before.config_at);
    assert_eq!(moved.drift, before.drift, "the drift stays open");
    assert_eq!(moved.state, before.state);
}

#[tokio::test]
async fn an_off_read_between_two_mapped_ones_closes_nothing() {
    let env = Env::new().await;
    let first = env.enter(7).await;
    let off = pinned_at(&env, 8, HEAD_2, OFF).await;
    let last = pinned_at(&env, 9, HEAD_3, &mapping("Effort", "")).await;
    read_missing(&env, &first).await;
    resolve_pinned(&env, &last).await;
    let tracked = env.row().await;
    assert_eq!(resolve_pinned(&env, &off).await, None);
    assert_eq!(env.row().await, tracked);
    assert_eq!(active(&tracked), [FieldFinding::FieldMissing]);
}

#[tokio::test]
async fn a_mapped_read_between_two_off_ones_opens_nothing() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.read(&seven).await;
    let first = pinned_at(&env, 8, HEAD_2, OFF).await;
    let between = pinned_at(&env, 9, HEAD_3, &mapping("Effort", "")).await;
    let last = pinned_at(&env, 10, HEAD_4, ABSENT).await;
    resolve_pinned(&env, &first).await;
    resolve_pinned(&env, &last).await;
    let tracked = env.row().await;
    read_missing(&env, &between).await;
    assert_eq!(env.row().await, tracked);
    assert!(tracked.drift.is_empty());
    assert_eq!((env.events().await, env.warnings.count()), (0, 0));
}

/// A blob store that fails every call, for reads that must not reach it.
#[derive(Debug)]
struct NoBlobs;

impl BlobStore for NoBlobs {
    type Error = std::io::Error;

    async fn put(&self, _sha256: &str, _bytes: &[u8]) -> Result<(), PutError<Self::Error>> {
        Err(PutError::Store(std::io::Error::other("no blob is put")))
    }

    async fn get(&self, _sha256: &str) -> Result<Option<Vec<u8>>, Self::Error> {
        Err(std::io::Error::other("no blob is read"))
    }

    async fn contains(&self, _sha256: &str) -> Result<bool, Self::Error> {
        Err(std::io::Error::other("no blob is looked up"))
    }
}

#[tokio::test]
async fn a_work_head_role_that_is_off_is_cached_without_a_read() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    env.tracker.fail_fields(
        &IssueNumber(7),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    resolve_head(&env, &seven.item).await;
    assert_eq!(active(&env.row().await), [FieldFinding::FieldMissing]);
    env.serve(HEAD_2, SETTINGS, OFF);
    assert_eq!(resolve_head(&env, &seven.item).await, None);
    assert_eq!(env.row().await.config_sha256, off_sha());
    assert!(env.row().await.drift.is_empty());
    // At the same head and source: the head only, no file and no blob, and no write.
    let (calls, tuple) = (env.host.calls(), env.tuple().await);
    let off = resolve_over::<HeadSize, _>(&env, &env.maps, &NoBlobs, &seven.item).await;
    assert!(matches!(off, Ok(None)), "{off:?}");
    assert_eq!(env.host.calls(), calls + 1);
    assert_eq!(env.tuple().await, tuple);
    // Mapped again at a later head, it is read again.
    env.serve(HEAD_3, SETTINGS, &mapping("Effort", ""));
    assert!(resolve_head(&env, &seven.item).await.is_some());
    assert_eq!(active(&env.row().await), [FieldFinding::FieldMissing]);
}

#[tokio::test]
async fn a_failed_off_write_fails_the_resolve() {
    let env = Env::new().await;
    let seven = env.enter(7).await;
    read_missing(&env, &seven).await;
    let drifted = env.row().await;
    let off = pinned_at(&env, 8, HEAD_2, OFF).await;
    let holder = connect(&env.db).await;
    holder
        .batch_execute("BEGIN; SELECT 1 FROM mintswarm.field_maps FOR UPDATE;")
        .await
        .unwrap();
    let maps = env.maps.clone().with_lock_wait(Duration::from_millis(100));
    let held = resolve_over::<SizeRole, _>(&env, &maps, &env.blobs, &off.item).await;
    assert!(matches!(held, Err(ResolveError::Store(_))), "{held:?}");
    assert_eq!(env.row().await, drifted);
    holder.batch_execute("ROLLBACK").await.unwrap();
    // Once the lock is released, the same read closes the drift.
    let freed = resolve_over::<SizeRole, _>(&env, &maps, &env.blobs, &off.item).await;
    assert!(matches!(freed, Ok(None)), "{freed:?}");
    assert!(env.row().await.drift.is_empty());
}
