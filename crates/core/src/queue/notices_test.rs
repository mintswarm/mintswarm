//! Notices on a real database: raising one under its key, raising the key again, acknowledging it,
//! clearing it, the listing, and a notice outliving every path of the work item it names. Every
//! test raises its own notices on a database of its own.

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{IdentityId, InteractionId, IssueNumber, JobId, PrNumber, ProjectId};
use mintswarm_domain::interaction::notice::{
    Acknowledger, Fact, Link, NoticeContent, NoticeHeader, NoticeKey, Recipient, Recipients,
};
use mintswarm_domain::interaction::outcome::subject_sha256;
use mintswarm_domain::interaction::{
    AnswerRefusal, Answerer, EndingRule, Extent, InteractionEnding,
};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::queue::Retries;
use mintswarm_domain::tracker::RepoRole;
use mintswarm_proto::job::interaction::{Answered, EndedInteraction, InteractionPull};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem, RetrySettings, Successors,
    TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

use super::notices::{Cleared, NewNotice, OpenNotice, Raised};
use super::transaction::Attempts;
use super::{InteractionRecord, JobRefusal, LockedTx, PgJobQueue, PgJobQueueError};
use crate::migrations;
use crate::testing::pg::{self, TestDatabase};

const PROJECT: &str = "p";
const REPOSITORY: &str = "o/r";
const LEASE: Duration = Duration::from_secs(60);
const REASON: &str = "the check passes again";

/// A migrated database holding [`PROJECT`], the queue on it and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, PgJobQueue::new(pool), admin)
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// Runs `body` in one locked transaction, as a caller does: its result goes to `finish`.
async fn run<T>(
    queue: &PgJobQueue,
    body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgJobQueueError>,
) -> Result<T, PgJobQueueError> {
    let tx = queue.begin_locked().await?;
    let result = body(&tx).await;
    tx.finish(result).await
}

fn key(text: &str) -> NoticeKey {
    NoticeKey::new(text).expect("the key is not blank")
}

fn content(title: &str) -> NoticeContent {
    NoticeContent::new(
        title,
        vec![
            Fact {
                label: "check".to_owned(),
                value: "rust-test".to_owned(),
            },
            Fact {
                label: "commit".to_owned(),
                value: "abc123".to_owned(),
            },
        ],
        vec![Link {
            label: "run".to_owned(),
            url: "https://example.test/run/1".to_owned(),
        }],
        true,
    )
    .expect("the title is not blank")
}

fn to(people: &[&str], teams: &[&str]) -> Recipients {
    Recipients::new(
        people
            .iter()
            .map(|login| Recipient::Person((*login).to_owned()))
            .chain(teams.iter().map(|team| Recipient::Team((*team).to_owned()))),
    )
    .expect("no recipient is blank")
}

/// The notice of `text` showing `title` to `recipients`, naming nothing.
fn notice(text: &str, title: &str, recipients: Recipients) -> NewNotice {
    NewNotice {
        header: NoticeHeader {
            key: key(text),
            recipients,
        },
        content: content(title),
        issue: None,
        pull: None,
    }
}

async fn raise(queue: &PgJobQueue, notice: NewNotice) -> Raised {
    run(queue, async |tx| {
        PgJobQueue::raise_notice_in(tx, &project(), notice).await
    })
    .await
    .expect("the raise commits")
}

/// Raises `notice`, which opens.
async fn open(queue: &PgJobQueue, notice: NewNotice) -> OpenNotice {
    match raise(queue, notice).await {
        Raised::Opened(open) => open,
        other => panic!("not opened: {other:?}"),
    }
}

fn person(login: &str, role: RepoRole) -> Acknowledger {
    Acknowledger {
        answerer: Answerer::Linked {
            identity: IdentityId(format!("identity-{login}")),
            login: login.to_owned(),
            client: PersonClient::Ui,
        },
        role,
        teams: Vec::new(),
    }
}

fn writer() -> Acknowledger {
    person("ann", RepoRole::Write)
}

async fn acknowledge(
    queue: &PgJobQueue,
    interaction: &InteractionId,
    digest: &str,
    by: Acknowledger,
) -> Answered<EndedInteraction> {
    run(queue, async |tx| {
        PgJobQueue::acknowledge_notice_in(tx, interaction, digest, by).await
    })
    .await
    .expect("the queue answers")
}

/// The digest of what the notice `interaction` shows now.
async fn digest(queue: &PgJobQueue, interaction: &InteractionId) -> String {
    subject_sha256(&record(queue, interaction).await.subject)
}

async fn record(queue: &PgJobQueue, interaction: &InteractionId) -> InteractionRecord {
    queue
        .interaction(interaction)
        .await
        .expect("the queue answers")
        .expect("the record is kept")
}

async fn clear(queue: &PgJobQueue, text: &str, reason: &str) -> Result<Cleared, PgJobQueueError> {
    run(queue, async |tx| {
        PgJobQueue::clear_notice_in(tx, &project(), &key(text), reason).await
    })
    .await
}

/// The kinds of the job-log rows of `job`, oldest first.
async fn log_rows(admin: &Client, job: &JobId) -> Vec<String> {
    let key: i64 = job.0.parse().expect("a decimal id");
    admin
        .query(
            "SELECT kind FROM mintswarm.job_log WHERE job_id = $1 ORDER BY item_seq",
            &[&key],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

async fn count(admin: &Client, query: &str) -> i64 {
    admin
        .query_one(query, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn notice_counts(admin: &Client) -> (i64, i64) {
    (
        count(
            admin,
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'INTERACTION_KIND_NOTICE'",
        )
        .await,
        count(
            admin,
            "SELECT count(*) FROM mintswarm.interactions WHERE kind = 'INTERACTION_KIND_NOTICE'",
        )
        .await,
    )
}

async fn job_exists(admin: &Client, job: &JobId) -> bool {
    let key: i64 = job.0.parse().expect("a decimal id");
    admin
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs WHERE id = $1)",
            &[&key],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn a_notice_naming_neither_issue_nor_pull_is_raised_with_its_whole_record() {
    let (_db, queue, admin) = setup().await;
    let recipients = to(&["Ann"], &["ops"]);
    let opened = open(
        &queue,
        notice("merge:1", "A merge passed", recipients.clone()),
    )
    .await;

    let record = run(&queue, async |tx| {
        PgJobQueue::interaction_of_job_in(tx, &opened.job).await
    })
    .await
    .expect("the queue answers")
    .expect("the notice has a record");
    assert_eq!(record.id, opened.interaction);
    assert_eq!(record.kind, InteractionKind::Notice);
    assert_eq!(
        (record.issue, record.pull, record.repository),
        (None, None, None)
    );
    assert_eq!(
        NoticeContent::from_subject(&record.subject),
        Ok(content("A merge passed"))
    );
    assert_eq!(
        record.notice,
        Some(NoticeHeader {
            key: key("merge:1"),
            recipients,
        })
    );
    assert!(record.assigned_logins.is_empty());
    assert_eq!(record.ended, None);
    assert_eq!(log_rows(&admin, &opened.job).await, ["interaction_opened"]);
    let blockers = count(&admin, "SELECT count(*) FROM mintswarm.job_blocks").await;
    assert_eq!(blockers, 0, "a notice blocks nothing");
    let items = count(&admin, "SELECT count(*) FROM mintswarm.work_items").await;
    assert_eq!(items, 0, "a notice has no work item");
}

#[tokio::test]
async fn a_notice_names_an_issue_or_a_pull_request_and_never_both() {
    let (_db, queue, _admin) = setup().await;
    let mut on_issue = notice("issue", "On an issue", Recipients::default());
    on_issue.issue = Some(IssueNumber(5));
    let on_issue = open(&queue, on_issue).await;
    let issued = record(&queue, &on_issue.interaction).await;
    assert_eq!((issued.issue, issued.pull), (Some(IssueNumber(5)), None));

    let mut on_pull = notice("pull", "On a pull request", Recipients::default());
    on_pull.pull = Some(InteractionPull {
        repository: REPOSITORY.to_owned(),
        number: PrNumber(6),
    });
    let on_pull = open(&queue, on_pull).await;
    let pulled = record(&queue, &on_pull.interaction).await;
    assert_eq!(
        (pulled.issue, pulled.repository.as_deref(), pulled.pull),
        (None, Some(REPOSITORY), Some(PrNumber(6)))
    );

    let mut both = notice("both", "On both", Recipients::default());
    both.issue = Some(IssueNumber(5));
    both.pull = Some(InteractionPull {
        repository: REPOSITORY.to_owned(),
        number: PrNumber(6),
    });
    let refused = run(&queue, async |tx| {
        PgJobQueue::raise_notice_in(tx, &project(), both).await
    })
    .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::KindScope(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn raising_an_open_key_again_replaces_its_content() {
    let (_db, queue, admin) = setup().await;
    let opened = open(&queue, notice("usage:1", "first", to(&["ann"], &[]))).await;

    let replaced = raise(&queue, notice("usage:1", "second", to(&["bob"], &["ops"]))).await;
    assert_eq!(replaced, Raised::Replaced(opened.clone()));
    assert_eq!(notice_counts(&admin).await, (1, 1));
    let shown = record(&queue, &opened.interaction).await;
    assert_eq!(
        NoticeContent::from_subject(&shown.subject),
        Ok(content("second"))
    );
    assert_eq!(
        shown.notice.map(|header| header.recipients),
        Some(to(&["bob"], &["ops"]))
    );
    assert_eq!(
        log_rows(&admin, &opened.job).await,
        ["interaction_opened", "interaction_changed"]
    );

    let unchanged = raise(&queue, notice("usage:1", "second", to(&["bob"], &["ops"]))).await;
    assert_eq!(unchanged, Raised::Unchanged(opened.clone()));
    assert_eq!(
        log_rows(&admin, &opened.job).await,
        ["interaction_opened", "interaction_changed"],
        "an unchanged raise writes no row"
    );
}

#[tokio::test]
async fn raising_an_open_key_with_another_target_is_refused() {
    let (_db, queue, admin) = setup().await;
    let on_pull = |number| {
        Some(InteractionPull {
            repository: REPOSITORY.to_owned(),
            number: PrNumber(number),
        })
    };
    let mut first = notice("merge:7", "first", Recipients::default());
    first.pull = on_pull(7);
    let opened = open(&queue, first).await;

    let mut same = notice("merge:7", "second", Recipients::default());
    same.pull = Some(InteractionPull {
        repository: REPOSITORY.to_uppercase(),
        number: PrNumber(7),
    });
    assert_eq!(raise(&queue, same).await, Raised::Replaced(opened.clone()));

    let mut other_pull = notice("merge:7", "third", Recipients::default());
    other_pull.pull = on_pull(8);
    let mut on_issue = notice("merge:7", "third", Recipients::default());
    on_issue.issue = Some(IssueNumber(7));
    let neither = notice("merge:7", "third", Recipients::default());
    for (what, raised) in [
        ("another pull request", other_pull),
        ("an issue instead", on_issue),
        ("neither", neither),
    ] {
        let refused = run(&queue, async |tx| {
            PgJobQueue::raise_notice_in(tx, &project(), raised).await
        })
        .await;
        assert!(
            matches!(refused, Err(PgJobQueueError::KindScope(_))),
            "{what}: {refused:?}"
        );
    }
    let kept = record(&queue, &opened.interaction).await;
    assert_eq!(kept.pull, Some(PrNumber(7)));
    assert_eq!(kept.issue, None);
    assert_eq!(
        NoticeContent::from_subject(&kept.subject),
        Ok(content("second"))
    );
    assert_eq!(
        log_rows(&admin, &opened.job).await,
        ["interaction_opened", "interaction_changed"]
    );

    let shown = digest(&queue, &opened.interaction).await;
    let answered = acknowledge(&queue, &opened.interaction, &shown, writer()).await;
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
    let mut after = notice("merge:7", "fourth", Recipients::default());
    after.issue = Some(IssueNumber(9));
    assert_eq!(
        raise(&queue, after).await,
        Raised::Ended(opened.interaction.clone()),
        "an ended key does nothing whatever it names"
    );
}

#[tokio::test]
async fn raising_an_ended_key_opens_none() {
    let (_db, queue, admin) = setup().await;
    let acknowledged = open(&queue, notice("a", "first", Recipients::default())).await;
    let shown = digest(&queue, &acknowledged.interaction).await;
    let answered = acknowledge(&queue, &acknowledged.interaction, &shown, writer()).await;
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
    let cleared = open(&queue, notice("c", "first", Recipients::default())).await;
    assert!(matches!(
        clear(&queue, "c", REASON).await,
        Ok(Cleared::Withdrawn(_))
    ));
    let counts = notice_counts(&admin).await;
    assert_eq!(counts, (0, 2));

    for (text, ended) in [("a", &acknowledged), ("c", &cleared)] {
        for title in ["first", "other"] {
            let raised = raise(&queue, notice(text, title, Recipients::default())).await;
            assert_eq!(raised, Raised::Ended(ended.interaction.clone()), "{text}");
        }
    }
    assert_eq!(notice_counts(&admin).await, counts);
}

#[tokio::test]
async fn acknowledging_ends_the_notice_for_everybody() {
    let (_db, queue, admin) = setup().await;
    let opened = open(&queue, notice("n", "shown", to(&["Ann"], &[]))).await;
    let shown = digest(&queue, &opened.interaction).await;

    let ann = person("ann", RepoRole::Read);
    let answered = acknowledge(&queue, &opened.interaction, &shown, ann.clone()).await;
    assert_eq!(
        answered,
        Answered::Accepted(EndedInteraction {
            interaction: opened.interaction.clone(),
            job: opened.job.clone(),
            kind: InteractionKind::Notice,
        })
    );
    let (_, outcome) = record(&queue, &opened.interaction)
        .await
        .ended
        .expect("the notice ended");
    assert_eq!(outcome.ending, InteractionEnding::Answered);
    assert_eq!(outcome.outcome.as_deref(), Some("acknowledged"));
    assert_eq!(outcome.answer, Value::Null);
    assert_eq!(
        outcome.identity,
        Some(IdentityId("identity-ann".to_owned()))
    );
    assert_eq!(outcome.login.as_deref(), Some("ann"));
    assert_eq!(outcome.client, Some(PersonClient::Ui));
    assert!(!job_exists(&admin, &opened.job).await);
    assert_eq!(
        log_rows(&admin, &opened.job).await,
        ["interaction_opened", "interaction_ended"]
    );

    let again = acknowledge(&queue, &opened.interaction, &shown, writer()).await;
    let Answered::Refused(refusal) = again else {
        panic!("a second acknowledgement is refused: {again:?}");
    };
    assert_eq!(refusal.name(), Some("ALREADY_RESOLVED"));
}

#[tokio::test]
async fn a_stale_digest_is_refused() {
    let (_db, queue, admin) = setup().await;
    let opened = open(&queue, notice("n", "before", Recipients::default())).await;
    let before = digest(&queue, &opened.interaction).await;
    let replaced = raise(&queue, notice("n", "after", Recipients::default())).await;
    assert_eq!(replaced, Raised::Replaced(opened.clone()));

    let answered = acknowledge(&queue, &opened.interaction, &before, writer()).await;
    assert_eq!(answered, Answered::Refused(AnswerRefusal::StaleSubject));
    assert_eq!(record(&queue, &opened.interaction).await.ended, None);
    assert!(job_exists(&admin, &opened.job).await);
}

#[tokio::test]
async fn an_unnamed_reader_cannot_acknowledge() {
    let (_db, queue, admin) = setup().await;
    let named = open(&queue, notice("named", "shown", to(&["ann"], &["ops"]))).await;
    let nobody = open(&queue, notice("everyone", "shown", Recipients::default())).await;
    for opened in [&named, &nobody] {
        let shown = digest(&queue, &opened.interaction).await;
        let carol = person("carol", RepoRole::Read);
        let answered = acknowledge(&queue, &opened.interaction, &shown, carol).await;
        assert_eq!(answered, Answered::Refused(AnswerRefusal::NotPermitted));
        assert_eq!(AnswerRefusal::NotPermitted.name(), Some("NOT_PERMITTED"));
        assert_eq!(record(&queue, &opened.interaction).await.ended, None);
        assert!(job_exists(&admin, &opened.job).await);
    }
    let shown = digest(&queue, &named.interaction).await;
    let member = Acknowledger {
        teams: vec!["OPS".to_owned()],
        ..person("carol", RepoRole::Read)
    };
    let answered = acknowledge(&queue, &named.interaction, &shown, member).await;
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
}

#[tokio::test]
async fn acknowledging_another_kind_is_refused() {
    let (_db, queue, _admin) = setup().await;
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: IssueNumber(1),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Interaction(InteractionKind::Answer),
        executor: Executor::Interactive,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let record = mintswarm_proto::job::interaction::NewInteraction {
        subject: json!({}),
        ..Default::default()
    };
    let job = run(&queue, async |tx| {
        let jobs = vec![
            mintswarm_proto::job::interaction::RecordedJob {
                job,
                record: Some(record),
            }
            .into(),
        ];
        PgJobQueue::insert_in(tx, jobs, Vec::new()).await
    })
    .await
    .expect("the job is inserted")
    .remove(0);
    let interaction = run(&queue, async |tx| {
        PgJobQueue::interaction_of_job_in(tx, &job).await
    })
    .await
    .expect("the queue answers")
    .expect("a record")
    .id;
    let refused = run(&queue, async |tx| {
        PgJobQueue::acknowledge_notice_in(tx, &interaction, "", writer()).await
    })
    .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::KindScope(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn clearing_withdraws_an_open_notice() {
    let (_db, queue, admin) = setup().await;
    let opened = open(&queue, notice("n", "shown", Recipients::default())).await;
    for blank in ["", "  "] {
        let refused = clear(&queue, "n", blank).await;
        assert!(
            matches!(refused, Err(PgJobQueueError::Refused(JobRefusal::NoReason))),
            "{refused:?}"
        );
    }
    assert_eq!(record(&queue, &opened.interaction).await.ended, None);

    let cleared = clear(&queue, "n", REASON).await.expect("the clear commits");
    assert_eq!(
        cleared,
        Cleared::Withdrawn(EndedInteraction {
            interaction: opened.interaction.clone(),
            job: opened.job.clone(),
            kind: InteractionKind::Notice,
        })
    );
    let (_, outcome) = record(&queue, &opened.interaction)
        .await
        .ended
        .expect("the notice ended");
    assert_eq!(outcome.ending, InteractionEnding::Withdrawn);
    assert_eq!(outcome.reason.as_deref(), Some(REASON));
    assert!(!job_exists(&admin, &opened.job).await);
    assert_eq!(
        clear(&queue, "unknown", REASON)
            .await
            .expect("the clear commits"),
        Cleared::NotOpen
    );
}

#[tokio::test]
async fn clearing_an_acknowledged_notice_does_nothing() {
    let (_db, queue, admin) = setup().await;
    let opened = open(&queue, notice("n", "shown", Recipients::default())).await;
    let shown = digest(&queue, &opened.interaction).await;
    let answered = acknowledge(&queue, &opened.interaction, &shown, writer()).await;
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
    let rows = log_rows(&admin, &opened.job).await;

    let cleared = clear(&queue, "n", REASON).await.expect("the clear commits");
    assert_eq!(cleared, Cleared::NotOpen);
    let (_, outcome) = record(&queue, &opened.interaction)
        .await
        .ended
        .expect("the notice ended");
    assert_eq!(outcome.ending, InteractionEnding::Answered);
    assert_eq!(outcome.outcome.as_deref(), Some("acknowledged"));
    assert_eq!(log_rows(&admin, &opened.job).await, rows);
}

#[tokio::test]
async fn the_listing_returns_open_notices() {
    let (_db, queue, _admin) = setup().await;
    let listed_one = open(&queue, notice("open", "shown", to(&["ann"], &[]))).await;
    let ended = open(&queue, notice("ended", "shown", Recipients::default())).await;
    let shown = digest(&queue, &ended.interaction).await;
    let answered = acknowledge(&queue, &ended.interaction, &shown, writer()).await;
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");

    for kind in [Some(InteractionKind::Notice), None] {
        let listed = queue
            .interaction_jobs(&project(), kind, None)
            .await
            .expect("the queue answers");
        assert!(listed.known);
        let jobs: Vec<&JobId> = listed.rows.iter().map(|row| &row.listed.job.id).collect();
        assert_eq!(jobs, [&listed_one.job], "{kind:?}");
        let row = &listed.rows[0];
        assert_eq!(row.listed.project, Some(project()));
        assert_eq!(row.listed.issue, None);
        let record = row.record.as_ref().expect("its record");
        assert_eq!(record.id, listed_one.interaction);
        assert_eq!(
            record.notice,
            Some(NoticeHeader {
                key: key("open"),
                recipients: to(&["ann"], &[]),
            })
        );
    }
}

/// How the work item of the test's issue ends or restarts.
#[derive(Clone, Copy, Debug)]
enum ItemPath {
    /// Its last job, leased, ends.
    Finished,
    /// It is deleted, as a close or a drop deletes it.
    Deleted,
    /// Its jobs inside a run are deleted.
    RunDeleted,
    /// Its job is re-opened.
    Restarted,
}

const ITEM: u64 = 5;

/// A plane job on the work item of [`ITEM`].
fn item_job() -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: IssueNumber(ITEM),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Effect),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// Runs `path` on the work item of [`ITEM`], whose one job is `job`.
async fn run_path(queue: &PgJobQueue, path: ItemPath, job: &JobId) {
    let rule = |extent| EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the item went".to_owned(),
        extent,
    };
    match path {
        ItemPath::Finished => {
            let retries = RetrySettings {
                default: Retries {
                    max_attempts: 3,
                    backoff_seconds: 0,
                },
                by_kind: Default::default(),
            };
            let filter = TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: None,
                limit: 10,
                retries,
            };
            let mut taken = queue
                .take(filter, Holder::Plane("i1".to_owned()), LEASE)
                .await
                .expect("the queue answers");
            assert_eq!(taken.len(), 1, "the item's job is taken");
            let fence = taken.remove(0).fence;
            run(queue, async |tx| {
                PgJobQueue::end_leased_in(
                    tx,
                    &fence,
                    LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                    &Value::Null,
                    Successors::default(),
                    None,
                )
                .await
                .map(|_| ())
            })
            .await
            .expect("the job ends");
        }
        ItemPath::Deleted | ItemPath::RunDeleted => {
            let extent = match path {
                ItemPath::Deleted => Extent::Item,
                _ => Extent::Run,
            };
            run(queue, async |tx| {
                PgJobQueue::delete_unleased_in(tx, std::slice::from_ref(job), &rule(extent)).await
            })
            .await
            .expect("the job goes");
        }
        ItemPath::Restarted => {
            run(queue, async |tx| {
                PgJobQueue::reopen_in(tx, job, Attempts::Reset).await
            })
            .await
            .expect("the job is re-opened");
        }
    }
}

#[tokio::test]
async fn a_notice_outlives_every_path_of_its_item() {
    let (_db, queue, admin) = setup().await;
    for path in [
        ItemPath::Finished,
        ItemPath::Deleted,
        ItemPath::RunDeleted,
        ItemPath::Restarted,
    ] {
        let job = run(&queue, async |tx| {
            PgJobQueue::insert_in(tx, vec![item_job().into()], Vec::new()).await
        })
        .await
        .expect("the item's job is inserted")
        .remove(0);
        let mut on_issue = notice(&format!("{path:?}/issue"), "shown", Recipients::default());
        on_issue.issue = Some(IssueNumber(ITEM));
        let mut on_pull = notice(&format!("{path:?}/pull"), "shown", Recipients::default());
        on_pull.pull = Some(InteractionPull {
            repository: REPOSITORY.to_owned(),
            number: PrNumber(ITEM),
        });
        let notices = [open(&queue, on_issue).await, open(&queue, on_pull).await];

        run_path(&queue, path, &job).await;

        let items = count(
            &admin,
            &format!("SELECT count(*) FROM mintswarm.work_items WHERE issue = {ITEM}"),
        )
        .await;
        let kept = matches!(path, ItemPath::Restarted);
        assert_eq!(items, i64::from(kept), "{path:?}");
        for opened in &notices {
            assert_eq!(
                record(&queue, &opened.interaction).await.ended,
                None,
                "{path:?}"
            );
            assert!(job_exists(&admin, &opened.job).await, "{path:?}");
            let shown = digest(&queue, &opened.interaction).await;
            let answered = acknowledge(&queue, &opened.interaction, &shown, writer()).await;
            assert!(
                matches!(answered, Answered::Accepted(_)),
                "{path:?}: {answered:?}"
            );
        }
        if kept {
            run(&queue, async |tx| {
                let rule = EndingRule {
                    ending: DeletionReason::Withdrawn,
                    reason: "the test cleans up".to_owned(),
                    extent: Extent::Item,
                };
                PgJobQueue::delete_unleased_in(tx, std::slice::from_ref(&job), &rule).await
            })
            .await
            .expect("the item goes");
        }
    }
}
