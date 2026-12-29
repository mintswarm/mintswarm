//! Priority reads against Postgres (#323): each job's own level read at its read points through
//! the field maps, re-resolved when the mapping changes, raised by the jobs it blocks, and
//! recorded with one `priority_changed` event per change, without touching running work.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::PgBlobs;
use mintswarm_core::executor::PlaneJobHandler;
use mintswarm_core::executor::priority_read::{
    CONFIG_SHA256, PRIORITY_READ_INTERVAL, PriorityProject, PriorityReadHandler, PriorityReads,
    plan_priority_read,
};
use mintswarm_core::field_maps::{
    DriftWarning, FIELD_MAP_DRIFT, FieldReading, OperatorWarnings, PgFieldMaps,
};
use mintswarm_core::job_log::PgJobLog;
use mintswarm_core::migrations;
use mintswarm_core::pins::PgPins;
use mintswarm_core::priority::{
    ItemReading, PRIORITY_CHANGED, Pass, PgPriority, Previous, PriorityChanged, Reading,
};
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::Served;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_core::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use mintswarm_domain::field::{
    FieldError, FieldMap, FieldMapSpec, FieldSource, OptionSpec, SourceSpec,
};
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::priority::{Priority, PrioritySource};
use mintswarm_domain::tracker::{Issue, IssueType, Login};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{
    CheckRunWrites, Clock, CommentClient, ContentLimiter, FieldClient, GitHubReads, IssueWrites,
    Kinds, MergeClient, Permissions, PullWrites, RetryPolicy, ReviewWrites, StatusClient, Token,
    TokenError,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem, RetrySettings, ServiceScope,
    TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const REPO: &str = "o/a";
const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEAD_1: &str = "1111111111111111111111111111111111111111";
const HEAD_2: &str = "2222222222222222222222222222222222222222";

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";

/// The `priority` entry on the field `Priority`, default `medium`, with `options` as
/// `(name, range)`.
fn mapping(options: &[(&str, &str)]) -> String {
    let options: String = options
        .iter()
        .map(|(name, range)| format!("      \"{name}\": {{ range: {range}, write: false }}\n"))
        .collect();
    format!(
        "fields:\n  priority:\n    source: field\n    field: Priority\n    default: medium\n    options:\n{options}"
    )
}

/// The standard options: P0 urgent, P1 high, P2 medium, P3 low.
const STANDARD: &[(&str, &str)] = &[
    ("P0", "urgent"),
    ("P1", "high"),
    ("P2", "medium"),
    ("P3", "low"),
];

fn priority_field() -> FieldSource {
    FieldSource::Field {
        name: "Priority".into(),
    }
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

fn n(number: u64) -> IssueNumber {
    IssueNumber(number)
}

/// One job's priority columns as stored.
#[derive(Clone, Debug, PartialEq)]
struct Columns {
    own: Option<String>,
    source: Option<String>,
    value: Option<Value>,
    from: Option<i64>,
    read_at: Option<SystemTime>,
    priority: i32,
}

struct Env {
    _db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    log: PgJobLog,
    store: PgPriority,
    host: Arc<FakeHost>,
    warnings: Arc<Recording>,
    reads: PriorityReads<FakeHost, PgBlobs, Recording>,
    tracker: Arc<FakeTracker>,
    project: PriorityProject<FakeTracker>,
}

impl Env {
    async fn new() -> Self {
        Self::serving(&mapping(STANDARD)).await
    }

    /// An environment whose settings head serves `mapping`.
    async fn serving(mapping: &str) -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let admin = connect(&db).await;
        for project in [PROJECT, "q"] {
            admin
                .execute(
                    "INSERT INTO mintswarm.projects \
                     (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                    &[&project],
                )
                .await
                .expect("the test database answers");
        }
        let pool = pool_on(&db);
        let queue = PgJobQueue::new(pool.clone());
        let log = PgJobLog::new(pool.clone());
        let store = PgPriority::new(queue.clone(), log.clone());
        let host = Arc::new(FakeHost::new());
        let warnings = Arc::new(Recording::default());
        let reads = PriorityReads::new(
            store.clone(),
            PgFieldMaps::new(pool.clone()),
            PgPins::new(queue.clone()),
            Arc::clone(&host),
            Arc::new(PgBlobs::new(pool)),
            Arc::clone(&warnings),
        );
        let tracker = Arc::new(FakeTracker::new(Login("bot".into())));
        for number in 1..=30 {
            tracker.add_issue(issue(number));
        }
        let env = Self {
            _db: db,
            admin,
            queue,
            log,
            store,
            host,
            warnings,
            reads,
            project: project_on(PROJECT, REPO, &tracker),
            tracker,
        };
        env.serve(REPO, HEAD_1, mapping);
        env
    }

    /// Serves the definitions at the base and `mapping` at the settings head `head` of
    /// `repository`.
    fn serve(&self, repository: &str, head: &str, mapping: &str) {
        let host = &self.host;
        let file = format!(
            ".mintswarm/repositories/{}.yaml",
            repository.replace('/', "--")
        );
        host.set_head(repository, "main", BASE);
        host.set_head(repository, "mintswarm-settings", head);
        host.put_file(repository, BASE, ".mintswarm/definitions.yaml", "{}\n");
        host.put_file(repository, BASE, &file, REPOSITORY);
        host.put_file(repository, head, "settings.yaml", SETTINGS);
        host.put_file(repository, head, "mappings/default.yaml", mapping);
    }

    /// Enters issue `number` of `project` as a work item with one implement job, at `priority`.
    async fn enter_in(&self, project: &str, number: u64) -> i64 {
        let id = self
            .queue
            .insert(
                vec![NewJob {
                    scope: NewJobScope::Item(NewWorkItem {
                        project: ProjectId(project.into()),
                        issue: n(number),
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
        id.0.parse().expect("a decimal job id")
    }

    async fn enter(&self, number: u64) -> i64 {
        self.enter_in(PROJECT, number).await
    }

    /// Stores a DAG row for each number of `numbers` in `repository` of `project`.
    async fn nodes(&self, project: &str, repository: &str, numbers: &[u64]) {
        for number in numbers {
            let number = i64::try_from(*number).expect("a small number");
            self.admin
                .execute(
                    "INSERT INTO mintswarm.item_dag_nodes \
                     (project_id, repository, issue, depth, state, row_version) \
                     VALUES ($1, $2, $3, 'full', 'open', 1) ON CONFLICT DO NOTHING",
                    &[&project, &repository, &number],
                )
                .await
                .expect("the node stores");
        }
    }

    /// Stores the edge `kind` from `src` to `dst` of project `project`, each `(repository,
    /// number)`, with their rows.
    async fn edge(&self, project: &str, kind: &str, src: (&str, u64), dst: (&str, u64)) {
        self.nodes(project, src.0, &[src.1]).await;
        self.nodes(project, dst.0, &[dst.1]).await;
        let (src_issue, dst_issue) = (
            i64::try_from(src.1).expect("a small number"),
            i64::try_from(dst.1).expect("a small number"),
        );
        self.admin
            .execute(
                "INSERT INTO mintswarm.item_dag_edges \
                 (project_id, kind, src_repository, src_issue, dst_repository, dst_issue) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
                &[&project, &kind, &src.0, &src_issue, &dst.0, &dst_issue],
            )
            .await
            .expect("the edge stores");
    }

    async fn parent(&self, child: u64, parent: u64) {
        self.edge(PROJECT, "parent", (REPO, child), (REPO, parent))
            .await;
    }

    async fn blocked_by(&self, blocked: u64, blocker: u64) {
        self.edge(PROJECT, "blocked_by", (REPO, blocked), (REPO, blocker))
            .await;
    }

    fn put(&self, number: u64, option: &str) {
        self.tracker.put_field(&n(number), priority_field(), option);
    }

    async fn columns(&self, job: i64) -> Columns {
        let row = self
            .admin
            .query_one(
                "SELECT priority_own, priority_source, priority_value::text, priority_from, \
                 priority_read_at, priority FROM mintswarm.jobs WHERE id = $1",
                &[&job],
            )
            .await
            .expect("the job is there");
        Columns {
            own: row.get(0),
            source: row.get(1),
            value: row
                .get::<_, Option<String>>(2)
                .map(|text| serde_json::from_str(&text).expect("a JSON value")),
            from: row.get(3),
            read_at: row.get(4),
            priority: row.get(5),
        }
    }

    /// The job's own level, source, rank and `priority_from`.
    /// The `xmin` of each job of `jobs`, which changes with every write of its row.
    async fn xmins(&self, jobs: &[i64]) -> Vec<String> {
        let mut xmins = Vec::new();
        for job in jobs {
            let row = self
                .admin
                .query_one(
                    "SELECT xmin::text FROM mintswarm.jobs WHERE id = $1",
                    &[job],
                )
                .await
                .expect("the job is there");
            xmins.push(row.get(0));
        }
        xmins
    }

    async fn level(&self, job: i64) -> (String, String, i32, Option<i64>) {
        let columns = self.columns(job).await;
        (
            columns.own.expect("an own level"),
            columns.source.expect("a source"),
            columns.priority,
            columns.from,
        )
    }

    async fn events(&self, job: i64) -> Vec<PriorityChanged> {
        self.log
            .events(job, PRIORITY_CHANGED)
            .await
            .expect("the log answers")
            .iter()
            .map(|event| PriorityChanged::parse(&event.body).expect("a priority_changed body"))
            .collect()
    }

    async fn drift_events(&self) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.job_log WHERE kind = $1",
                &[&FIELD_MAP_DRIFT],
            )
            .await
            .expect("the log answers")
            .get(0)
    }

    /// Moves every job's last read `seconds` into the past.
    async fn backdate(&self, seconds: f64) {
        self.admin
            .execute(
                "UPDATE mintswarm.jobs SET priority_read_at = \
                 statement_timestamp() - make_interval(secs => $1) \
                 WHERE priority_read_at IS NOT NULL",
                &[&seconds],
            )
            .await
            .expect("the jobs update");
    }

    async fn read_item(&self, number: u64) {
        self.reads
            .read_item(&self.project, &n(number))
            .await
            .expect("the read applies");
    }

    /// One pass over the project with `previous` and no marks; gives the sha256 to carry.
    async fn pass(&self, previous: &Previous) -> Option<String> {
        self.reads
            .pass(&self.project, previous, &BTreeSet::new(), None)
            .await
            .expect("the pass applies")
            .sha256
    }
}

/// The project `id` on `repository` with its tracker's field reads through `fields`.
fn project_on<F>(id: &str, repository: &str, fields: &Arc<F>) -> PriorityProject<F> {
    let record = record(id, &[(repository, "main")], repository);
    let tracker = record.trackers()[0].tracker_key.clone();
    PriorityProject {
        record,
        tracker,
        repository: repository.to_owned(),
        fields: Arc::clone(fields),
    }
}

#[tokio::test]
async fn an_admission_read_that_fails_is_unreadable_medium_and_a_later_failure_keeps_the_last_level()
 {
    let env = Env::new().await;
    let job = env.enter(1).await;
    let failing = Arc::new(FakeTracker::new(Login("bot".into())));
    failing.add_issue(issue(1));
    failing.fail_fields(&n(1), FieldError::Transport("connection reset".into()));
    let failing = project_on(PROJECT, REPO, &failing);

    env.reads
        .read_item(&failing, &n(1))
        .await
        .expect("the read applies");
    assert_eq!(
        env.level(job).await,
        ("medium".into(), "unreadable".into(), 1, None)
    );
    assert_eq!(
        env.events(job).await,
        [PriorityChanged {
            job,
            from: None,
            to: Priority::Medium,
            source: PrioritySource::Unreadable,
        }]
    );

    env.put(1, "P1");
    env.read_item(1).await;
    let read = env.columns(job).await;
    assert_eq!((read.own.as_deref(), read.priority), (Some("high"), 2));

    env.reads
        .read_item(&failing, &n(1))
        .await
        .expect("the read applies");
    assert_eq!(
        env.columns(job).await,
        read,
        "the last level and its read time stay"
    );
    assert_eq!(env.events(job).await.len(), 2);
}

#[tokio::test]
async fn a_drifted_option_takes_the_default() {
    let env = Env::new().await;
    let parent = env.enter(1).await;
    let child = env.enter(2).await;
    env.parent(2, 1).await;
    env.put(1, "P1");
    env.put(2, "P0");
    env.read_item(1).await;
    env.read_item(2).await;
    assert_eq!(
        env.level(child).await,
        ("urgent".into(), "tracker".into(), 3, None)
    );

    env.put(2, "P9");
    env.read_item(2).await;
    let columns = env.columns(child).await;
    assert_eq!(
        (
            columns.own.as_deref(),
            columns.source.as_deref(),
            columns.value,
            columns.from,
            columns.priority
        ),
        (Some("medium"), Some("default"), None, None, 1)
    );
    assert_eq!(env.level(parent).await.0, "high");
}

#[tokio::test]
async fn a_changed_mapping_at_the_head_reresolves_from_stored_values() {
    let env = Env::new().await;
    let high = env.enter(1).await;
    let urgent = env.enter(2).await;
    env.put(1, "P1");
    env.put(2, "P0");
    let sha256 = env.pass(&Previous::Carried(None)).await;
    assert!(sha256.is_some());
    assert_eq!(env.level(high).await.0, "high");
    let read_at = env.columns(high).await.read_at;
    let reads = env.tracker.field_reads();

    env.serve(
        REPO,
        HEAD_2,
        &mapping(&[
            ("P0", "urgent"),
            ("P1", "urgent"),
            ("P2", "medium"),
            ("P3", "low"),
        ]),
    );
    let changed = env.pass(&Previous::Carried(sha256.clone())).await;
    assert_ne!(changed, sha256);
    assert_eq!(env.tracker.field_reads(), reads, "no tracker request");
    assert_eq!(
        env.level(high).await,
        ("urgent".into(), "tracker".into(), 3, None)
    );
    assert_eq!(env.columns(high).await.read_at, read_at);
    assert_eq!(env.level(urgent).await.0, "urgent");
}

#[tokio::test]
async fn a_mapping_change_maps_a_formerly_unmapped_option() {
    let env = Env::new().await;
    let job = env.enter(3).await;
    env.put(3, "P5");
    let sha256 = env.pass(&Previous::Carried(None)).await;
    assert_eq!(
        env.level(job).await,
        ("medium".into(), "default".into(), 1, None)
    );
    let reads = env.tracker.field_reads();

    let mut options = STANDARD.to_vec();
    options.push(("P5", "high"));
    env.serve(REPO, HEAD_2, &mapping(&options));
    env.pass(&Previous::Carried(sha256)).await;
    assert_eq!(
        env.tracker.field_reads(),
        reads + 1,
        "the null-valued row is read again"
    );
    assert_eq!(
        env.level(job).await,
        ("high".into(), "tracker".into(), 2, None)
    );
}

#[tokio::test]
async fn a_blocker_takes_the_level_it_blocks() {
    let env = Env::new().await;
    let low = env.enter(1).await;
    let urgent = env.enter(2).await;
    env.blocked_by(2, 1).await;
    env.put(1, "P3");
    env.put(2, "P0");
    env.pass(&Previous::Carried(None)).await;
    assert_eq!(
        env.level(low).await,
        ("low".into(), "tracker".into(), 3, Some(2))
    );
    assert_eq!(
        env.level(urgent).await,
        ("urgent".into(), "tracker".into(), 3, None)
    );
}

#[tokio::test]
async fn a_cycle_takes_its_highest_level() {
    let env = Env::new().await;
    let four = env.enter(4).await;
    let five = env.enter(5).await;
    let six = env.enter(6).await;
    env.blocked_by(4, 5).await;
    env.blocked_by(5, 6).await;
    env.blocked_by(6, 4).await;
    env.put(4, "P3");
    env.put(5, "P2");
    env.put(6, "P1");
    env.pass(&Previous::Carried(None)).await;
    assert_eq!(
        env.level(four).await,
        ("low".into(), "tracker".into(), 2, Some(6))
    );
    assert_eq!(
        env.level(five).await,
        ("medium".into(), "tracker".into(), 2, Some(6))
    );
    assert_eq!(
        env.level(six).await,
        ("high".into(), "tracker".into(), 2, None)
    );
}

#[tokio::test]
async fn a_blocker_in_another_project_is_not_raised() {
    let env = Env::new().await;
    let urgent = env.enter(2).await;
    let other = env.enter_in("q", 7).await;
    // Project p's issue 2 is blocked by a stub of o/b#7; project q tracks o/b, where 7 has a job.
    env.edge(PROJECT, "blocked_by", (REPO, 2), ("o/b", 7)).await;
    env.put(2, "P0");
    env.serve("o/b", HEAD_1, &mapping(STANDARD));
    let other_tracker = Arc::new(FakeTracker::new(Login("bot".into())));
    other_tracker.add_issue(issue(7));
    other_tracker.put_field(&n(7), priority_field(), "P3");
    let q = project_on("q", "o/b", &other_tracker);

    env.pass(&Previous::Carried(None)).await;
    env.reads
        .pass(&q, &Previous::Carried(None), &BTreeSet::new(), None)
        .await
        .expect("the pass applies");
    assert_eq!(env.level(urgent).await.2, 3);
    assert_eq!(
        env.level(other).await,
        ("low".into(), "tracker".into(), 0, None)
    );
}

#[tokio::test]
async fn an_unset_sub_issue_inherits_its_parents_level() {
    let env = Env::new().await;
    // A parent with an open job, its level stored.
    let parent = env.enter(1).await;
    let child = env.enter(2).await;
    env.parent(2, 1).await;
    env.put(1, "P1");
    // A parent with no open job, read for the rule.
    let orphan = env.enter(4).await;
    env.parent(4, 3).await;
    env.put(3, "P1");
    env.pass(&Previous::Carried(None)).await;
    assert_eq!(env.level(parent).await.0, "high");
    assert_eq!(
        env.level(child).await,
        ("high".into(), "parent".into(), 2, Some(1))
    );
    assert_eq!(
        env.level(orphan).await,
        ("high".into(), "parent".into(), 2, Some(3))
    );
}

/// Takes the one ready `priority_read` job.
async fn take_read(queue: &PgJobQueue) -> Taken {
    let mut taken = queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: Some(vec![Kind::Job(JobKind::PriorityRead)]),
                limit: 1,
                retries: RetrySettings::default(),
            },
            Holder::Plane("test".to_owned()),
            Duration::from_secs(60),
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1, "one ready priority_read job");
    taken.remove(0)
}

#[tokio::test]
async fn the_read_job_reads_every_due_job_and_repeats() {
    let env = Env::new().await;
    let job = env.enter(1).await;
    env.put(1, "P1");
    let served = Served::default();
    served.set(
        &ProjectId(PROJECT.into()),
        project_on(PROJECT, REPO, &env.tracker),
    );
    let handler = PriorityReadHandler::shared(env.reads.clone(), served);
    plan_priority_read(&env.queue, &ProjectId(PROJECT.into()))
        .await
        .expect("the job plans");

    let taken = take_read(&env.queue).await;
    let done = handler.run(taken.job).await.expect("the run succeeds");
    assert_eq!(done.successors.repeat_after, Some(PRIORITY_READ_INTERVAL));
    let carry = done.successors.carry.clone().expect("a carry");
    let sha256 = carry.base[CONFIG_SHA256].as_str().map(str::to_owned);
    assert!(sha256.is_some());
    assert_eq!(env.tracker.field_reads(), 1);
    assert_eq!(env.level(job).await.0, "high");
    env.queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            done.usage,
            done.successors,
            None,
        )
        .await
        .expect("the run completes");
    let payload: String = env
        .admin
        .query_one(
            "SELECT payload::text FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRIORITY_READ'",
            &[],
        )
        .await
        .expect("the job repeats")
        .get(0);
    assert_eq!(
        serde_json::from_str::<Value>(&payload).expect("a JSON payload"),
        json!({ CONFIG_SHA256: sha256.clone() })
    );

    // Read 1 min 59 s ago: not due.
    env.backdate(119.0).await;
    env.pass(&Previous::Carried(sha256.clone())).await;
    assert_eq!(env.tracker.field_reads(), 1);
    // Read over 2 minutes ago: due.
    env.backdate(121.0).await;
    env.pass(&Previous::Carried(sha256)).await;
    assert_eq!(env.tracker.field_reads(), 2);
}

#[tokio::test]
async fn a_marked_issue_is_read_whatever_its_last_read() {
    let env = Env::new().await;
    env.enter(1).await;
    env.put(1, "P1");
    let sha256 = env.pass(&Previous::Carried(None)).await;
    assert_eq!(env.tracker.field_reads(), 1);
    env.reads
        .pass(
            &env.project,
            &Previous::Carried(sha256),
            &BTreeSet::from([n(1), n(9)]),
            None,
        )
        .await
        .expect("the pass applies");
    assert_eq!(
        env.tracker.field_reads(),
        2,
        "the mark of 9, with no job, reads nothing"
    );
}

#[tokio::test]
async fn a_level_change_writes_one_event_and_leaves_running_work_alone() {
    let env = Env::new().await;
    let job = env.enter(1).await;
    env.put(1, "P3");
    env.read_item(1).await;
    let mut taken = env
        .queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: Some(vec![Kind::Job(JobKind::Implement)]),
                limit: 1,
                retries: RetrySettings::default(),
            },
            Holder::Plane("test".to_owned()),
            Duration::from_secs(600),
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1);
    let _lease = taken.remove(0);
    let running = "SELECT status, lease_epoch, lease_expires_at::text, lease_attempt, attempts::bigint, \
                   (SELECT count(*) FROM mintswarm.job_attempts a WHERE a.job_id = j.id) \
                   FROM mintswarm.jobs j WHERE id = $1";
    let state = |row: tokio_postgres::Row| -> (String, i64, String, Option<String>, i64, i64) {
        (
            row.get(0),
            row.get(1),
            row.get(2),
            row.get(3),
            row.get(4),
            row.get(5),
        )
    };
    let before = state(
        env.admin
            .query_one(running, &[&job])
            .await
            .expect("the test setup holds"),
    );

    env.put(1, "P0");
    env.read_item(1).await;
    let after = state(
        env.admin
            .query_one(running, &[&job])
            .await
            .expect("the test setup holds"),
    );
    assert_eq!(after, before);
    assert_eq!(env.level(job).await.2, 3);
    let events = env.events(job).await;
    assert_eq!(events.len(), 2, "the first read's and the change's");
    assert_eq!(
        events[1],
        PriorityChanged {
            job,
            from: Some(Priority::Low),
            to: Priority::Urgent,
            source: PrioritySource::Tracker,
        }
    );
    let timed: Vec<Option<SystemTime>> = env
        .log
        .events(job, PRIORITY_CHANGED)
        .await
        .expect("the log answers")
        .iter()
        .map(|event| event.at)
        .collect();
    assert!(timed.iter().all(Option::is_some), "timed by the database");

    // The same level again writes no event.
    env.read_item(1).await;
    assert_eq!(env.events(job).await.len(), 2);
}

#[tokio::test]
async fn the_first_read_writes_an_event() {
    let env = Env::new().await;
    let job = env.enter(1).await;
    env.put(1, "P2");
    env.read_item(1).await;
    assert_eq!(
        env.events(job).await,
        [PriorityChanged {
            job,
            from: None,
            to: Priority::Medium,
            source: PrioritySource::Tracker,
        }]
    );
}

/// Inserts a service job of project [`PROJECT`] at `priority`, outside the work-item scale.
async fn service_job(env: &Env, priority: i32) -> i64 {
    let id = env
        .queue
        .insert(
            vec![NewJob {
                scope: NewJobScope::Service(ServiceScope {
                    project: ProjectId(PROJECT.into()),
                    issue: Some(n(1)),
                }),
                kind: Kind::Job(JobKind::Reconcile),
                executor: Executor::Plane,
                requirements: json!({}),
                payload: json!({}),
                priority,
                delay: Duration::ZERO,
                coalesce_key: None,
            }],
            vec![],
        )
        .await
        .expect("the job inserts")
        .remove(0);
    id.0.parse().expect("a decimal job id")
}

#[tokio::test]
async fn no_role_or_off_is_medium_off_and_silent() {
    for mapping in [
        "fields:\n  size:\n    source: off\n".to_owned(),
        "fields:\n  priority:\n    source: off\n".to_owned(),
    ] {
        let env = Env::serving(&mapping).await;
        let one = env.enter(1).await;
        let two = env.enter(2).await;
        let service = service_job(&env, -1).await;
        env.put(1, "P0");
        let sha256 = env.pass(&Previous::Carried(None)).await;
        assert_eq!(sha256, None, "{mapping}");
        for job in [one, two] {
            assert_eq!(
                env.level(job).await,
                ("medium".into(), "off".into(), 1, None),
                "{mapping}"
            );
        }
        assert_eq!(env.tracker.field_reads(), 0, "{mapping}");
        assert_eq!(env.drift_events().await, 0, "{mapping}");
        assert_eq!(env.warnings.count(), 0, "{mapping}");
        let columns = env.columns(service).await;
        assert_eq!((columns.own, columns.priority), (None, -1), "{mapping}");
        let before = env.xmins(&[one, two]).await;
        env.pass(&Previous::Carried(None)).await;
        assert_eq!(
            env.xmins(&[one, two]).await,
            before,
            "a second off pass writes no row: {mapping}"
        );
    }
}

#[tokio::test]
async fn a_service_jobs_priority_is_left_alone() {
    let env = Env::new().await;
    env.enter(1).await;
    let service = service_job(&env, -1).await;
    env.put(1, "P0");
    env.pass(&Previous::Carried(None)).await;
    env.read_item(1).await;
    let columns = env.columns(service).await;
    assert_eq!(
        (
            columns.own,
            columns.source,
            columns.read_at,
            columns.priority
        ),
        (None, None, None, -1)
    );
}

/// The urgent and low readings of issue 1 under the standard map.
fn mapped(name: &str) -> ItemReading {
    let map = FieldMap::<Priority>::new(FieldMapSpec {
        source: SourceSpec::Field {
            name: "Priority".into(),
        },
        default: "medium".into(),
        options: STANDARD
            .iter()
            .map(|(name, range)| OptionSpec {
                name: (*name).into(),
                range: (*range).into(),
                write: false,
                reads_as: None,
            })
            .collect(),
    })
    .expect("the map is valid");
    ItemReading::Field {
        reading: FieldReading::Mapped(map.option(name).expect("mapped").clone()),
        read: None,
    }
}

#[tokio::test]
async fn an_older_reading_never_overwrites_a_newer_one() {
    for newer_first in [true, false] {
        let env = Env::new().await;
        let job = env.enter(1).await;
        let older = env.store.clock().await.expect("a clock");
        let newer = env.store.clock().await.expect("a clock");
        assert!(newer > older);
        let parents = BTreeMap::new();
        let apply = |at: SystemTime, name: &'static str| {
            let readings = BTreeMap::from([(
                n(1),
                Reading {
                    at,
                    reading: mapped(name),
                },
            )]);
            let store = env.store.clone();
            let parents = parents.clone();
            async move {
                let pass = Pass {
                    map: None,
                    reresolve: false,
                    readings: &readings,
                    parents: &parents,
                };
                store
                    .apply(&ProjectId(PROJECT.into()), REPO, &pass)
                    .await
                    .expect("the recompute applies");
            }
        };
        if newer_first {
            apply(newer, "P0").await;
            apply(older, "P3").await;
        } else {
            apply(older, "P3").await;
            apply(newer, "P0").await;
        }
        let columns = env.columns(job).await;
        assert_eq!(columns.own.as_deref(), Some("urgent"), "{newer_first}");
        assert_eq!(columns.read_at, Some(newer), "{newer_first}");
    }
}

/// Tokens that always answer.
struct FixedTokens;

impl InstallationTokens for FixedTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Ok(Token::new("ghs_pr10r1tyT0ken".to_owned(), u64::MAX))
    }
}

/// A GitHub tracker over `responder` for `acme/widgets`, each client making one attempt.
fn github(responder: &Responder) -> GitHubTracker<FixedTokens> {
    let base = responder.base.as_str();
    let once = RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    };
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    let bot = Login("mintswarm-dev-keeper[bot]".into());
    let clients = GitHubClients {
        reads: GitHubReads::new(
            base,
            "acme",
            "widgets",
            Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]),
            vec![Login("maintainer".into())],
            bot.clone(),
        )
        .expect("the test setup holds")
        .with_retry(once),
        fields: FieldClient::new(base, "acme", "widgets")
            .expect("the test setup holds")
            .with_retry(once),
        statuses: StatusClient::new(base, "acme", "widgets")
            .expect("the test setup holds")
            .with_retry(once),
        comments: CommentClient::new(base, "acme", "widgets", bot, Arc::clone(&limiter), clock)
            .expect("the test setup holds")
            .with_retry(once),
        writes: IssueWrites::new(base, "acme", "widgets", Arc::clone(&limiter))
            .expect("the test setup holds")
            .with_retry(once),
        merges: MergeClient::new(base, "acme", "widgets")
            .expect("the test setup holds")
            .with_retry(once),
        pulls: PullWrites::new(base, "acme", "widgets", Arc::clone(&limiter))
            .expect("the test setup holds")
            .with_retry(once),
        reviews: ReviewWrites::new(base, "acme", "widgets", Arc::clone(&limiter))
            .expect("the test setup holds")
            .with_retry(once),
        checks: CheckRunWrites::new(base, "acme", "widgets", 7, limiter)
            .expect("the test setup holds")
            .with_retry(once),
    };
    mintswarm_core::tracker::handles::github_tracker(
        "acme",
        "widgets",
        FixedTokens,
        clients,
        &mintswarm_core::tracker::sources::ResolvedSources::fixture(
            mintswarm_domain::source_ref::SourceRefs::empty(),
        ),
    )
    .expect("a tracker")
}

/// Issue 7's field values: Priority `P1` under field id 202.
const VALUES: &str = r#"[
  {"issue_field_id":202,"issue_field_name":"Priority","data_type":"single_select","value":"P1",
   "single_select_option":{"id":2002,"name":"P1","color":"orange"}}
]"#;

#[tokio::test]
async fn unchanged_values_revalidate_with_a_304() {
    let env = Env::new().await;
    let repository = "acme/widgets";
    env.serve(repository, HEAD_1, &mapping(STANDARD));
    let job = env.enter(7).await;
    let responder = Responder::start().await;
    responder.reply_with(200, &[("etag", "\"values-v1\"")], VALUES.to_owned());
    responder.reply(304, "");
    let project = project_on(PROJECT, repository, &Arc::new(github(&responder)));

    let sha256 = env
        .reads
        .pass(&project, &Previous::Carried(None), &BTreeSet::new(), None)
        .await
        .expect("the pass applies")
        .sha256;
    let first = env.columns(job).await;
    assert_eq!(first.own.as_deref(), Some("high"));

    env.backdate(300.0).await;
    let backdated = env.columns(job).await;
    env.reads
        .pass(&project, &Previous::Carried(sha256), &BTreeSet::new(), None)
        .await
        .expect("the pass applies");
    let second = env.columns(job).await;
    assert_eq!(
        (&second.own, &second.source, &second.value, second.priority),
        (&first.own, &first.source, &first.value, first.priority)
    );
    assert!(second.read_at > backdated.read_at, "the read is stamped");
    let requests = responder.requests();
    let reads: Vec<_> = requests
        .iter()
        .filter(|request| request.path.ends_with("/issue-field-values"))
        .collect();
    assert_eq!(
        reads.len(),
        2,
        "{:?}",
        requests.iter().map(|r| &r.path).collect::<Vec<_>>()
    );
    assert_eq!(reads[1].header("if-none-match"), Some("\"values-v1\""));
}
