//! The permanent records of interactions through the public queue: the migration's backfill and
//! its way back, the order of the ids, requests shared by several interactions, the listing with
//! an assigned login, a coalesce onto an open interaction, a review request's record, which
//! names its pull request and no work item, an escalation's on a pull request, which does too,
//! and a notice's, which may name neither an issue nor a pull request.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::{
    InteractionRecord, ListedInteractions, OpenReviewRequest, PgJobQueue, PgJobQueueError,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, PrNumber, ProjectId, RunId};
use mintswarm_domain::interaction::notice::{NoticeHeader, NoticeKey, Recipient, Recipients};
use mintswarm_domain::interaction::{AskKind, EndingRule, Extent, InteractionEnding};
use mintswarm_proto::job::interaction::{InteractionPull, NewAsk, NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::EscalationPayload;
use mintswarm_proto::job::queue::{
    Coalesced, JobQueue, JobScope, NewJob, NewJobScope, NewWorkItem, ServiceScope,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{EscalationCause, Executor, InteractionKind, JobKind, WorkItemKind};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::{Uuid, Variant};

const PROJECT: &str = "p";
const UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261219165617_interaction_records.up.sql");
const DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261219165617_interaction_records.down.sql");
const VERSION: &str = "20261219165617";
/// The file of the notice kind's up migration, the last the backfill test applies.
const NOTICE_KIND: &str = "20261226153037_notice_kind.up.sql";
const REVIEW_REQUEST_KIND_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261224211437_review_request_service_kind.up.sql"
);
const REVIEW_REQUEST_KIND_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261224211437_review_request_service_kind.down.sql"
);

const NOTICE_KIND_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261226153037_notice_kind.up.sql");
const NOTICE_KIND_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261226153037_notice_kind.down.sql");
const PULL_ESCALATIONS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229010411_pull_escalations.up.sql");
const PULL_ESCALATIONS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229010411_pull_escalations.down.sql");
const INTERACTION_DEADLINE_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20270102142449_interaction_deadline_kind.up.sql"
);
const INTERACTION_DEADLINE_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20270102142449_interaction_deadline_kind.down.sql"
);

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A plain connection to `db`, where the project is stored with its tracker `O/R`.
async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
        .batch_execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('p', 'p', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('p', 'issues', 'github', 'O/R', 'tracking', 'default')",
        )
        .await
        .expect("the project is stored");
    client
}

/// A migrated database with the project, its queue and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = admin(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    (db, queue, admin)
}

/// An interaction job of `kind` on issue `issue`, recorded with `record`.
fn interaction(issue: u64, kind: InteractionKind, record: NewInteraction) -> RecordedJob {
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Interaction(kind),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let record = job.kind.has_record().then_some(record);
    RecordedJob { job, record }
}

async fn insert(queue: &PgJobQueue, jobs: Vec<RecordedJob>) -> Vec<JobId> {
    queue
        .insert(jobs, Vec::new())
        .await
        .expect("the queue answers")
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

async fn listed(queue: &PgJobQueue, login: Option<&str>) -> ListedInteractions {
    let mut listed = queue
        .interaction_jobs(&ProjectId(PROJECT.into()), None, login)
        .await
        .expect("the queue answers");
    listed.rows.sort_by_key(|row| key(&row.listed.job.id));
    listed
}

/// The ids of all records, in order of job.
async fn record_ids(admin: &Client) -> Vec<Uuid> {
    admin
        .query(
            "SELECT interaction_id FROM mintswarm.interactions ORDER BY job_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// Checks that `ids` are UUIDv7 values in ascending order.
fn check_ids(ids: &[Uuid]) {
    for id in ids {
        assert_eq!(id.get_version_num(), 7, "{id}");
        assert_eq!(id.get_variant(), Variant::RFC4122, "{id}");
    }
    assert!(ids.is_sorted_by(|a, b| a < b), "{ids:?}");
}

/// Every job with its payload, in order.
async fn payloads(admin: &Client) -> Vec<(i64, String, Value)> {
    admin
        .query(
            "SELECT id, to_jsonb(j)::text, payload::text FROM mintswarm.jobs j ORDER BY id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            let payload: String = row.get(2);
            let payload = serde_json::from_str(&payload).expect("a stored payload is JSON");
            (row.get(0), row.get(1), payload)
        })
        .collect()
}

async fn run_migration(admin: &Client, sql: &str) {
    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {sql} COMMIT;"
        ))
        .await
        .expect("the migration applies");
}

/// One interaction job on the old tree: its issue, kind and payload. Issue 1 has an owner, issue
/// 2 has none, and issue 3 is not in the item DAG.
async fn old_job(admin: &Client, issue: i64, kind: InteractionKind, payload: &Value) -> i64 {
    admin
        .query_one(
            "WITH item AS ( \
                 INSERT INTO mintswarm.work_items (project_id, issue, kind) \
                 VALUES ('p', $1, 'WORK_ITEM_KIND_IMPLEMENTATION') \
                 ON CONFLICT (project_id, issue) DO UPDATE SET issue = excluded.issue \
                 RETURNING id) \
             INSERT INTO mintswarm.jobs (work_item_id, kind, executor, payload) \
             SELECT id, $2, 'EXECUTOR_INTERACTIVE', $3::text::jsonb FROM item RETURNING id",
            &[&issue, &kind.as_str_name(), &payload.to_string()],
        )
        .await
        .expect("the job is stored")
        .get(0)
}

#[tokio::test]
async fn the_migration_records_the_live_interactions() {
    let before: Vec<_> = migrations::embedded()
        .iter()
        .copied()
        .filter(|(path, _)| {
            let file = path.rsplit('/').next().unwrap_or(path);
            file < VERSION
        })
        .collect();
    assert!(before.len() < migrations::embedded().len());
    let (db, _) = pg::migrated_database(&before)
        .await
        .expect("the test database is migrated up to the records");
    let admin = admin(&db).await;
    admin
        .batch_execute(
            "INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, owner, row_version) VALUES \
             ('p', 'o/r', 1, 'full', 'open', 'Ann', 1), \
             ('p', 'o/r', 2, 'full', 'open', NULL, 1), \
             ('p', 'o/other', 2, 'full', 'open', 'bob', 1)",
        )
        .await
        .expect("the DAG rows are stored");

    let resume = JobKind::Implement.as_str_name();
    let cause = EscalationCause::GateCap.as_str_name();
    let full = json!({ "cause": cause, "resume": resume });
    let mut seeded = BTreeMap::new();
    // No notice job can predate its kind, whose migration comes after the records'.
    for kind in specified::<InteractionKind>().filter(|kind| *kind != InteractionKind::Notice) {
        let payload = match kind {
            InteractionKind::Escalation => full.clone(),
            _ => json!({ "n": 1 }),
        };
        let id = old_job(&admin, 1, kind, &payload).await;
        seeded.insert(id, (kind, 1, json!({})));
    }
    for (issue, payload, subject) in [
        (1, full.clone(), json!({ "cause": cause })),
        (2, full.clone(), json!({ "cause": cause })),
        (
            3,
            json!({ "cause": null, "resume": resume }),
            json!({ "cause": null }),
        ),
        (2, json!({ "resume": resume }), json!({})),
        (2, json!("text"), json!({})),
    ] {
        let id = old_job(&admin, issue, InteractionKind::Escalation, &payload).await;
        seeded.insert(id, (InteractionKind::Escalation, issue, subject));
    }
    let first_escalation = seeded
        .iter_mut()
        .find(|(_, (kind, ..))| *kind == InteractionKind::Escalation)
        .map(|(id, seeded)| {
            seeded.2 = json!({ "cause": cause });
            *id
        })
        .expect("an escalation");
    let old = payloads(&admin).await;

    // The records' up and the checks that read through the admin connection.
    run_migration(&admin, UP).await;
    for (_, _, payload) in payloads(&admin).await {
        assert_eq!(payload.get("cause"), None, "{payload}");
    }
    let migrated_ids = record_ids(&admin).await;
    assert_eq!(migrated_ids.len(), seeded.len() - 1);
    check_ids(&migrated_ids);

    // The records' round trip, before any later migration changes the shape of the jobs' rows.
    let migrated = payloads(&admin).await;
    run_migration(&admin, DOWN).await;
    assert_eq!(payloads(&admin).await, old);
    run_migration(&admin, UP).await;
    assert_eq!(payloads(&admin).await, migrated);
    check_ids(&record_ids(&admin).await);

    // Every later migration up to the notice kind, in order, so the queue reads and writes the
    // records' columns as they stand.
    for (path, sql) in migrations::embedded() {
        let file = path.rsplit('/').next().unwrap_or(path);
        if file.ends_with(".up.sql")
            && file.get(..VERSION.len()) > Some(VERSION)
            && file <= NOTICE_KIND
        {
            run_migration(
                &admin,
                std::str::from_utf8(sql).expect("a migration is UTF-8"),
            )
            .await;
        }
    }

    let queue = PgJobQueue::new(pool_on(&db));
    let rows = listed(&queue, None).await.rows;
    assert_eq!(rows.len(), seeded.len());
    for row in &rows {
        let job = &row.listed.job;
        let (kind, issue, subject) = &seeded[&key(&job.id)];
        assert_eq!(job.kind, Kind::Interaction(*kind));
        let Some(record) = &row.record else {
            assert_eq!(*kind, InteractionKind::Capacity);
            continue;
        };
        assert_ne!(*kind, InteractionKind::Capacity);
        assert_eq!((&record.kind, &record.subject), (kind, subject));
        assert_eq!(
            record.issue.as_ref().map(|issue| issue.0),
            u64::try_from(*issue).ok()
        );
        let owned = matches!(
            kind,
            InteractionKind::Answer
                | InteractionKind::Permission
                | InteractionKind::Escalation
                | InteractionKind::Cancelled
        );
        let owner: &[&str] = if owned && *issue == 1 { &["Ann"] } else { &[] };
        assert_eq!(record.assigned_logins, owner, "{kind:?} of issue {issue}");
        assert_eq!(record.ended, None);
        assert_eq!(record.notice, None);
    }
    let escalation = rows
        .iter()
        .find(|row| key(&row.listed.job.id) == first_escalation)
        .expect("the migrated escalation");
    let record = escalation.record.as_ref().expect("its record");
    assert_eq!(
        EscalationPayload::from_parts(&record.subject, &escalation.listed.job.payload),
        Some(EscalationPayload {
            cause: EscalationCause::GateCap,
            resume: Kind::Job(JobKind::Implement),
        })
    );

    // An interaction opened after the backfill gets an id after every backfilled one.
    let added = interaction(9, InteractionKind::Answer, NewInteraction::default());
    insert(&queue, vec![added]).await;
    check_ids(&record_ids(&admin).await);
}

/// A second instance whose clock is an hour behind the first one's opens interactions after it.
#[tokio::test]
async fn ids_ascend_whatever_the_clocks_say() {
    let (_db, queue, admin) = setup().await;
    let ask = || interaction(1, InteractionKind::Answer, NewInteraction::default());
    insert(&queue, vec![ask()]).await;
    let ahead = SystemTime::now() + Duration::from_secs(3600);
    let millis = ahead
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_millis();
    let ahead = Uuid::from_u128((millis << 80) | (7 << 76) | (2 << 62) | 5);
    admin
        .execute(
            "UPDATE mintswarm.interactions SET interaction_id = $1",
            &[&ahead],
        )
        .await
        .expect("the first instance is an hour ahead");

    insert(&queue, vec![ask(), ask()]).await;
    insert(&queue, vec![ask()]).await;

    let ids = record_ids(&admin).await;
    assert_eq!(ids.len(), 4);
    assert_eq!(ids[0], ahead);
    check_ids(&ids);
}

#[tokio::test]
async fn the_interactions_of_one_request_share_its_row() {
    let (_db, queue, admin) = setup().await;
    let request_id = Uuid::now_v7().to_string();
    let run = RunId(Uuid::now_v7().to_string());
    let ask = NewAsk {
        kind: AskKind::QuestionSet,
        job: JobId("4242".to_owned()),
        attempt: AttemptId("attempt-1".to_owned()),
        request_id: request_id.clone(),
        agent: "planner".to_owned(),
        request: json!({ "questions": ["q1", "q2", "q3"] }),
    };
    let of = |kind, question: Option<&str>| {
        let record = NewInteraction {
            run: Some(run.clone()),
            call_path: Some("plan/ask".to_owned()),
            ask: Some(ask.clone()),
            question: question.map(str::to_owned),
            subject: json!({ "question": question }),
            assigned_logins: vec!["Ann".to_owned()],
            deadline: Some(Duration::from_secs(90)),
            issue: None,
            pull: None,
            notice: None,
        };
        interaction(1, kind, record)
    };
    let together = vec![
        of(InteractionKind::Answer, None),
        of(InteractionKind::Assumption, Some("q2")),
        of(InteractionKind::Assumption, Some("q3")),
    ];
    insert(&queue, together).await;
    insert(&queue, vec![of(InteractionKind::Assumption, Some("q4"))]).await;

    let asks = admin
        .query(
            "SELECT ask_id, kind, job_id, attempt_id, request_id, agent, request::text, issue \
             FROM mintswarm.asks",
            &[],
        )
        .await
        .expect("the test database answers");
    let [stored] = asks.as_slice() else {
        panic!("one request: {asks:?}");
    };
    let ask_id: Uuid = stored.get(0);
    check_ids(&[ask_id]);
    assert_eq!(stored.get::<_, String>(1), AskKind::QuestionSet.as_str());
    assert_eq!(stored.get::<_, i64>(2), 4242);
    assert_eq!(stored.get::<_, String>(3), "attempt-1");
    assert_eq!(stored.get::<_, Uuid>(4).to_string(), request_id);
    assert_eq!(stored.get::<_, String>(5), "planner");
    let request: Value = serde_json::from_str(stored.get(6)).expect("JSON");
    assert_eq!(request, ask.request);
    assert_eq!(stored.get::<_, i64>(7), 1);

    let rows = listed(&queue, None).await.rows;
    let records: Vec<InteractionRecord> = rows.into_iter().filter_map(|row| row.record).collect();
    assert_eq!(records.len(), 4);
    for (record, question) in records
        .iter()
        .zip([None, Some("q2"), Some("q3"), Some("q4")])
    {
        let id = record.ask.as_ref().map(|ask| ask.0.clone());
        assert_eq!(id, Some(ask_id.to_string()));
        assert_eq!(record.question.as_deref(), question);
        assert_eq!(record.run.as_ref(), Some(&run));
        assert_eq!(record.call_path.as_deref(), Some("plan/ask"));
        assert_eq!(record.subject, json!({ "question": question }));
        let deadline = record.opened_at + Duration::from_secs(90);
        assert_eq!(record.deadline_at, Some(deadline));
        let read = queue.interaction(&record.id).await;
        assert_eq!(read.expect("the queue answers").as_ref(), Some(record));
    }
}

#[tokio::test]
async fn the_listing_filters_by_assigned_login() {
    let (_db, queue, _admin) = setup().await;
    let assigned = |issue, kind, logins: &[&str]| {
        let record = NewInteraction {
            subject: json!({ "issue": issue }),
            assigned_logins: logins.iter().map(|&login| login.to_owned()).collect(),
            ..NewInteraction::default()
        };
        interaction(issue, kind, record)
    };
    let jobs = insert(
        &queue,
        vec![
            assigned(1, InteractionKind::Answer, &["Ann", "bob"]),
            assigned(2, InteractionKind::ReviewPr, &["bob"]),
            assigned(3, InteractionKind::Escalation, &[]),
            assigned(4, InteractionKind::Capacity, &[]),
        ],
    )
    .await;
    let ids = |listed: &ListedInteractions| -> Vec<JobId> {
        listed
            .rows
            .iter()
            .map(|row| row.listed.job.id.clone())
            .collect()
    };

    let all = listed(&queue, None).await;
    assert_eq!(ids(&all), jobs);
    for (row, issue) in all.rows[..3].iter().zip(1..) {
        let record = row.record.as_ref().expect("a record");
        assert_eq!(record.job, row.listed.job.id);
        assert_eq!(record.subject, json!({ "issue": issue }));
        assert_eq!(record.issue, Some(IssueNumber(issue)));
    }
    assert_eq!(all.rows[3].record, None, "a capacity job has no record");

    assert_eq!(ids(&listed(&queue, Some("aNN")).await), jobs[..1]);
    assert_eq!(ids(&listed(&queue, Some("BOB")).await), jobs[..2]);
    let nobody = listed(&queue, Some("carol")).await;
    assert!(nobody.known);
    assert!(nobody.rows.is_empty());
}

#[tokio::test]
async fn a_coalesce_onto_an_open_interaction_keeps_its_record() {
    let (_db, queue, admin) = setup().await;
    let keyed = |subject: Value| {
        let record = NewInteraction {
            subject,
            ..NewInteraction::default()
        };
        let mut keyed = interaction(1, InteractionKind::ReviewRequest, record);
        keyed.job.coalesce_key = Some("review:1".to_owned());
        keyed
    };
    let first = queue.coalesce(keyed(json!({ "n": 1 }))).await;
    let Ok(Coalesced::Inserted(job)) = first else {
        panic!("the key is free: {first:?}");
    };
    let before = record_ids(&admin).await;

    let second = queue.coalesce(keyed(json!({ "n": 2 }))).await;

    let second = second.expect("the queue answers");
    assert_eq!(second, Coalesced::Merged(job.clone()));
    assert_eq!(record_ids(&admin).await, before);
    let rows = listed(&queue, None).await.rows;
    let [row] = rows.as_slice() else {
        panic!("one job: {rows:?}");
    };
    assert_eq!(row.listed.job.id, job);
    let record = row.record.as_ref().expect("a record");
    assert_eq!(record.subject, json!({ "n": 1 }));
}

/// The repository of the review requests in these tests, as a pull key holds it.
const REPOSITORY: &str = "o/code";

/// A review request job of pull request `number` with no work item, keyed `key`, whose record
/// names `pull`.
fn review_request(number: u64, pull: Option<InteractionPull>, key: &str) -> RecordedJob {
    let job = NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: Some(IssueNumber(number)),
        }),
        kind: Kind::Interaction(InteractionKind::ReviewRequest),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(key.to_owned()),
    };
    let record = NewInteraction {
        subject: json!({ "reviewer": "ada", "known_reviews": [] }),
        pull,
        ..NewInteraction::default()
    };
    RecordedJob {
        job,
        record: Some(record),
    }
}

fn pull(number: u64) -> Option<InteractionPull> {
    Some(InteractionPull {
        repository: REPOSITORY.to_owned(),
        number: PrNumber(number),
    })
}

#[tokio::test]
async fn a_review_request_s_record_names_its_pull_request_and_no_issue() {
    let (_db, queue, admin) = setup().await;
    let key = "review_request:o/code#12:ada";
    let first = queue.coalesce(review_request(12, pull(12), key)).await;
    let Ok(Coalesced::Inserted(job)) = first else {
        panic!("the key is free: {first:?}");
    };
    let row = admin
        .query_one(
            "SELECT i.issue, i.repository, i.pull, j.work_item_id, j.issue \
             FROM mintswarm.interactions i JOIN mintswarm.jobs j ON j.id = i.job_id",
            &[],
        )
        .await
        .expect("one record");
    assert_eq!(row.get::<_, Option<i64>>(0), None);
    assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some(REPOSITORY));
    assert_eq!(row.get::<_, Option<i64>>(2), Some(12));
    assert_eq!(row.get::<_, Option<i64>>(3), None);
    assert_eq!(row.get::<_, Option<i64>>(4), Some(12));

    let rows = listed(&queue, None).await.rows;
    let [listed] = rows.as_slice() else {
        panic!("one job: {rows:?}");
    };
    assert_eq!(listed.listed.job.id, job);
    assert_eq!(
        listed.listed.job.scope,
        JobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: Some(IssueNumber(12)),
        })
    );
    let record = listed.record.as_ref().expect("a record");
    assert_eq!(record.issue, None);
    assert_eq!(record.repository.as_deref(), Some(REPOSITORY));
    assert_eq!(record.pull, Some(PrNumber(12)));

    let project = ProjectId(PROJECT.into());
    let open = queue
        .review_requests_of_pull(&project, REPOSITORY, &PrNumber(12))
        .await
        .expect("the queue answers");
    assert_eq!(
        open,
        [OpenReviewRequest {
            job: job.clone(),
            interaction: record.id.clone(),
            subject: json!({ "reviewer": "ada", "known_reviews": [] }),
        }]
    );
    for (repository, number) in [(REPOSITORY, 13), ("o/other", 12)] {
        let none = queue
            .review_requests_of_pull(&project, repository, &PrNumber(number))
            .await
            .expect("the queue answers");
        assert!(none.is_empty(), "{repository}#{number}: {none:?}");
    }

    let rule = EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the review request was removed".to_owned(),
        extent: Extent::Item,
    };
    queue
        .delete(vec![job.clone()], rule)
        .await
        .expect("the job is deleted");
    let ended = queue
        .interaction(&record.id)
        .await
        .expect("the queue answers")
        .expect("the record stays");
    let (_, outcome) = ended.ended.expect("an outcome");
    assert_eq!(outcome.ending, InteractionEnding::Withdrawn);
    assert!(
        queue
            .review_requests_of_pull(&project, REPOSITORY, &PrNumber(12))
            .await
            .expect("the queue answers")
            .is_empty()
    );
    let again = queue.coalesce(review_request(12, pull(12), key)).await;
    assert!(
        matches!(&again, Ok(Coalesced::Inserted(new)) if *new != job),
        "the key is free again: {again:?}"
    );
}

#[tokio::test]
async fn a_record_with_no_work_item_needs_its_pull_request_and_asks_nothing() {
    let (_db, queue, admin) = setup().await;
    let ask = NewAsk {
        kind: AskKind::QuestionSet,
        job: JobId("4242".to_owned()),
        attempt: AttemptId("attempt-1".to_owned()),
        request_id: "0193d9a0-0000-7000-8000-000000000001".to_owned(),
        agent: "planner".to_owned(),
        request: json!({}),
    };
    let mut asking = review_request(12, pull(12), "k1");
    if let Some(record) = asking.record.as_mut() {
        record.ask = Some(ask);
    }
    let mut other_kind = review_request(12, pull(12), "k2");
    other_kind.job.kind = Kind::Interaction(InteractionKind::Answer);
    let mut item_with_pull =
        interaction(3, InteractionKind::ReviewRequest, NewInteraction::default());
    if let Some(record) = item_with_pull.record.as_mut() {
        record.pull = pull(3);
    }
    for (what, job) in [
        ("no pull request", review_request(12, None, "k3")),
        ("another number", review_request(12, pull(13), "k4")),
        ("an ask", asking),
        ("another kind", other_kind),
        ("a work item and a pull request", item_with_pull),
    ] {
        let refused = queue.insert(vec![job], Vec::new()).await;
        assert!(
            matches!(refused, Err(PgJobQueueError::KindScope(_))),
            "{what}: {refused:?}"
        );
    }
    assert!(record_ids(&admin).await.is_empty());
}

/// A record's pull, its ending and reason, and whether its job is still there.
type Ended = (Option<i64>, Option<String>, Option<String>, bool);

#[tokio::test]
async fn the_review_request_kind_s_down_migration_withdraws_and_deletes_the_pull_requests_jobs() {
    let (_db, queue, admin) = setup().await;
    insert(
        &queue,
        vec![
            review_request(12, pull(12), "k1"),
            interaction(3, InteractionKind::ReviewRequest, NewInteraction::default()),
        ],
    )
    .await;
    run_migration(&admin, INTERACTION_DEADLINE_DOWN).await;
    run_migration(&admin, PULL_ESCALATIONS_DOWN).await;
    run_migration(&admin, NOTICE_KIND_DOWN).await;
    run_migration(&admin, REVIEW_REQUEST_KIND_DOWN).await;
    let rows = admin
        .query(
            "SELECT i.pull, o.ending, o.reason, j.id IS NOT NULL \
             FROM mintswarm.interactions i \
             LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
             LEFT JOIN mintswarm.jobs j ON j.id = i.job_id ORDER BY i.job_id",
            &[],
        )
        .await
        .expect("the test database answers");
    let rows: Vec<Ended> = rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    assert_eq!(
        rows,
        [
            (
                Some(12),
                Some("withdrawn".to_owned()),
                Some("the review request service kind was reverted".to_owned()),
                false
            ),
            (None, None, None, true),
        ]
    );
    run_migration(&admin, REVIEW_REQUEST_KIND_UP).await;
    run_migration(&admin, NOTICE_KIND_UP).await;
    run_migration(&admin, PULL_ESCALATIONS_UP).await;
    run_migration(&admin, INTERACTION_DEADLINE_UP).await;
    queue.schema_ready().await.expect("the schema is ready");
}

/// An escalation job on pull request `number` with no work item, whose record names `pull`,
/// assigns `assignee` and holds `subject`.
fn pull_escalation(
    number: u64,
    pull: Option<InteractionPull>,
    subject: Value,
    assignee: &str,
) -> RecordedJob {
    let job = NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: Some(IssueNumber(number)),
        }),
        kind: Kind::Interaction(InteractionKind::Escalation),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let record = NewInteraction {
        subject,
        pull,
        assigned_logins: vec![assignee.to_owned()],
        ..NewInteraction::default()
    };
    RecordedJob {
        job,
        record: Some(record),
    }
}

#[tokio::test]
async fn an_escalation_on_a_pull_request_names_it_and_no_issue_and_needs_it() {
    let (_db, queue, admin) = setup().await;
    let subject = json!({ "reason": "the retries ran out", "head": "abc" });
    let job = insert(
        &queue,
        vec![pull_escalation(12, pull(12), subject.clone(), "ada")],
    )
    .await
    .remove(0);
    let rows = listed(&queue, None).await.rows;
    let [listed] = rows.as_slice() else {
        panic!("one job: {rows:?}");
    };
    assert_eq!(listed.listed.job.id, job);
    let record = listed.record.as_ref().expect("a record");
    assert_eq!(record.kind, InteractionKind::Escalation);
    assert_eq!(record.issue, None);
    assert_eq!(record.repository.as_deref(), Some(REPOSITORY));
    assert_eq!(record.pull, Some(PrNumber(12)));
    assert_eq!(record.subject, subject);
    assert_eq!(record.assigned_logins, ["ada"]);
    for (what, job) in [
        (
            "no pull request",
            pull_escalation(12, None, json!({ "reason": "r" }), "ada"),
        ),
        (
            "another number",
            pull_escalation(12, pull(13), json!({ "reason": "r" }), "ada"),
        ),
    ] {
        let refused = queue.insert(vec![job], Vec::new()).await;
        assert!(
            matches!(refused, Err(PgJobQueueError::KindScope(_))),
            "{what}: {refused:?}"
        );
    }
    assert_eq!(record_ids(&admin).await.len(), 1);
}

#[tokio::test]
async fn the_pull_escalations_down_migration_withdraws_and_deletes_their_jobs() {
    let (_db, queue, admin) = setup().await;
    insert(
        &queue,
        vec![
            pull_escalation(12, pull(12), json!({ "reason": "stuck" }), "ada"),
            interaction(3, InteractionKind::Escalation, NewInteraction::default()),
        ],
    )
    .await;
    run_migration(&admin, INTERACTION_DEADLINE_DOWN).await;
    run_migration(&admin, PULL_ESCALATIONS_DOWN).await;
    let rows = admin
        .query(
            "SELECT i.pull, o.ending, o.reason, j.id IS NOT NULL \
             FROM mintswarm.interactions i \
             LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
             LEFT JOIN mintswarm.jobs j ON j.id = i.job_id ORDER BY i.job_id",
            &[],
        )
        .await
        .expect("the test database answers");
    let rows: Vec<Ended> = rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    assert_eq!(
        rows,
        [
            (
                Some(12),
                Some("withdrawn".to_owned()),
                Some("the pull request escalation kind was reverted".to_owned()),
                false
            ),
            (None, None, None, true),
        ]
    );
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, PULL_ESCALATIONS_UP).await;
    run_migration(&admin, INTERACTION_DEADLINE_UP).await;
    queue.schema_ready().await.expect("the schema is ready");
}

/// A notice job of the project, naming `issue` and `pull`, under `key`.
fn notice(key: &str, issue: Option<u64>, pull: Option<InteractionPull>) -> RecordedJob {
    let job = NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: None,
        }),
        kind: Kind::Interaction(InteractionKind::Notice),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let recipients = Recipients::new([
        Recipient::Person("ann".to_owned()),
        Recipient::Team("ops".to_owned()),
    ])
    .expect("no recipient is blank");
    let record = NewInteraction {
        subject: json!({ "title": key, "facts": [], "links": [], "incident": false }),
        issue: issue.map(IssueNumber),
        pull,
        notice: Some(NoticeHeader {
            key: NoticeKey::new(key).expect("the key is not blank"),
            recipients,
        }),
        ..NewInteraction::default()
    };
    RecordedJob {
        job,
        record: Some(record),
    }
}

#[tokio::test]
async fn a_notice_may_name_neither_an_issue_nor_a_pull_request_and_no_other_kind_may() {
    let (_db, queue, admin) = setup().await;
    let job = insert(&queue, vec![notice("n1", None, None)])
        .await
        .remove(0);
    let row = admin
        .query_one(
            "SELECT issue, repository, pull, notice_key, recipient_logins, recipient_teams \
             FROM mintswarm.interactions WHERE job_id = $1",
            &[&key(&job)],
        )
        .await
        .expect("the notice has a record");
    let stored: (Option<i64>, Option<String>, Option<i64>, Option<String>) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    assert_eq!(stored, (None, None, None, Some("n1".to_owned())));
    let recipients: (Vec<String>, Vec<String>) = (row.get(4), row.get(5));
    assert_eq!(recipients, (vec!["ann".to_owned()], vec!["ops".to_owned()]));

    let raw = admin
        .execute(
            "INSERT INTO mintswarm.interactions \
             (interaction_id, project_id, kind, job_id, subject, opened_at) \
             VALUES (gen_random_uuid(), 'p', 'INTERACTION_KIND_ANSWER', 4242, '{}', now())",
            &[],
        )
        .await
        .expect_err("another kind names an issue or a pull request");
    assert_eq!(
        raw.as_db_error().map(|error| error.constraint()),
        Some(Some("interactions_issue_or_pull"))
    );

    let duplicate = queue
        .insert(vec![notice("n1", None, None)], Vec::new())
        .await;
    assert!(
        duplicate.is_err(),
        "a project raises a key once: {duplicate:?}"
    );

    let mut answer_with_header = notice("n2", None, None);
    answer_with_header.job.kind = Kind::Interaction(InteractionKind::Answer);
    let mut on_item = notice("n3", None, None);
    on_item.job.scope = NewJobScope::Item(NewWorkItem {
        project: ProjectId(PROJECT.into()),
        issue: IssueNumber(3),
        kind: WorkItemKind::Implementation,
        parent: None,
    });
    let mut no_header = notice("n4", None, None);
    if let Some(record) = no_header.record.as_mut() {
        record.notice = None;
    }
    let mut numbered = notice("n5", None, None);
    numbered.job.scope = NewJobScope::Service(ServiceScope {
        project: ProjectId(PROJECT.into()),
        issue: Some(IssueNumber(3)),
    });
    let mut issue_elsewhere = interaction(3, InteractionKind::Answer, NewInteraction::default());
    if let Some(record) = issue_elsewhere.record.as_mut() {
        record.issue = Some(IssueNumber(4));
    }
    for (what, job) in [
        ("another kind with a notice header", answer_with_header),
        ("a notice on a work item", on_item),
        ("a notice without its header", no_header),
        ("a notice with a number", numbered),
        (
            "both an issue and a pull request",
            notice("n6", Some(3), pull(3)),
        ),
        ("another kind naming an issue", issue_elsewhere),
    ] {
        let refused = queue.insert(vec![job], Vec::new()).await;
        assert!(
            matches!(refused, Err(PgJobQueueError::KindScope(_))),
            "{what}: {refused:?}"
        );
    }
}

/// A record's issue, pull, ending and reason, and whether its job is still there.
type NoticeEnded = (
    Option<i64>,
    Option<i64>,
    Option<String>,
    Option<String>,
    bool,
);

#[tokio::test]
async fn the_notice_kind_s_down_migration_withdraws_and_deletes_the_notices() {
    let (_db, queue, admin) = setup().await;
    let others = vec![
        interaction(3, InteractionKind::Answer, NewInteraction::default()),
        review_request(12, pull(12), "k1"),
    ];
    insert(&queue, others).await;
    insert(
        &queue,
        vec![
            notice("neither", None, None),
            notice("issue", Some(4), None),
            notice("pull", None, pull(13)),
        ],
    )
    .await;
    run_migration(&admin, INTERACTION_DEADLINE_DOWN).await;
    run_migration(&admin, PULL_ESCALATIONS_DOWN).await;
    run_migration(&admin, NOTICE_KIND_DOWN).await;
    let rows = admin
        .query(
            "SELECT i.issue, i.pull, o.ending, o.reason, j.id IS NOT NULL \
             FROM mintswarm.interactions i \
             LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
             LEFT JOIN mintswarm.jobs j ON j.id = i.job_id ORDER BY i.job_id",
            &[],
        )
        .await
        .expect("the test database answers");
    let rows: Vec<NoticeEnded> = rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
        .collect();
    let reverted = || {
        (
            Some("withdrawn".to_owned()),
            Some("the notice kind was reverted".to_owned()),
        )
    };
    assert_eq!(
        rows,
        [
            (Some(3), None, None, None, true),
            (None, Some(12), None, None, true),
            (Some(4), None, reverted().0, reverted().1, false),
            (None, Some(13), reverted().0, reverted().1, false),
        ]
    );
    run_migration(&admin, NOTICE_KIND_UP).await;
    run_migration(&admin, PULL_ESCALATIONS_UP).await;
    run_migration(&admin, INTERACTION_DEADLINE_UP).await;
    queue.schema_ready().await.expect("the schema is ready");
    let keys: Vec<Option<String>> = admin
        .query(
            "SELECT notice_key FROM mintswarm.interactions ORDER BY job_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(keys[..2], [None, None]);
    assert!(
        keys[2..].iter().all(|key| key
            .as_deref()
            .is_some_and(|key| key.starts_with("reverted:"))),
        "{keys:?}"
    );
}
