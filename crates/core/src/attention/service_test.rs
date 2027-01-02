//! The attention reads on a real database: the rows, their order, groups and pages, the entries
//! without a work item in full with their digests, the default view with its team reads, the jobs
//! that wait for a runner, and an item's live runs and answered sets. Every test stores its own
//! rows on a database of its own.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_domain::digest::canonical_json;
use mintswarm_domain::engine::{Bound, TimeoutClock};
use mintswarm_domain::ids::{IssueNumber, JobId, PrNumber, ProjectId, RevId};
use mintswarm_domain::interaction::attention::{Joined, served_sha256};
use mintswarm_domain::interaction::notice::{
    Fact, Link, NoticeContent, NoticeHeader, NoticeKey, Recipient, Recipients,
};
use mintswarm_domain::interaction::{Answerer, InteractionEnding};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::pipeline::load::CallPlace;
use mintswarm_domain::pipeline::{Duration as Span, Name};
use mintswarm_domain::tracker::Kinds;
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::interaction::{
    Answer, Answered, InteractionPull, NewInteraction, RecordedJob,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    EdgeEnd, JobQueue, NewEdge, NewJob, NewJobScope, NewWorkItem, ServiceScope,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, InteractionKind, JobKind, WorkItemKind};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataMap;
use tonic::{Code, Request};
use tonic_types::StatusExt;

use super::{AttentionService, CallerLogin, LoginRead, MembersRead, TeamMembers};
use crate::migrations;
use crate::probe::ProbeVerdict;
use crate::queue::{InteractionRecord, NewNotice, PgJobQueue, Raised};
use crate::runs::{NewRun, OwnerKey, PgRuns, RunFence, RunId, SubjectKind, TriggerKind};
use crate::testing::pg::{self, TestDatabase};
use crate::watch::{AdmissionSettings, ProjectActions, ProjectAdmission};

const PROJECT: &str = "p";
const CODE: &str = "o/code";
const ME: &str = "Alice";

struct World {
    _db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
    admission: ProjectAdmission,
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// A migrated database holding [`PROJECT`], tracked in `O/R`, with issue 1 owned by `bob`,
/// issue 2 by Alice and issue 3 by nobody.
async fn world() -> World {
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
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default'); \
             INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, owner, row_version) VALUES \
             ('{PROJECT}', 'o/r', 1, 'full', 'open', 'bob', 1), \
             ('{PROJECT}', 'o/r', 2, 'full', 'open', 'alice', 1), \
             ('{PROJECT}', 'o/r', 3, 'full', 'open', NULL, 1);"
        ))
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let admission = ProjectAdmission::default();
    admission.set(&project(), settings());
    // The probe has passed, so the settings are served.
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    World {
        _db: db,
        queue: PgJobQueue::new(pool),
        admin,
        admission,
    }
}

fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust::default(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("c".repeat(40)),
        definitions_commit: RevId("c".repeat(40)),
        short_title: None,
    }
}

/// The caller the tests identify: always the same login, or nobody.
struct Fixed(Option<&'static str>);

impl CallerLogin for Fixed {
    fn login<'a>(&'a self, _: &'a MetadataMap) -> LoginRead<'a> {
        let login = self.0.map(str::to_owned);
        Box::pin(async move { login })
    }
}

/// Team reads that answer from a table, fail, or never answer.
enum Teams {
    /// The members of each `<repository>:<slug>`.
    Members(HashMap<String, Vec<String>>),
    /// Every read fails.
    Failing,
    /// Every read waits far past any timeout.
    Hanging,
}

impl TeamMembers for Teams {
    fn members<'a>(
        &'a self,
        repository: &'a str,
        _: &'a AdmissionSettings,
        slug: &'a str,
    ) -> MembersRead<'a> {
        Box::pin(async move {
            match self {
                Self::Members(members) => Ok(members
                    .get(&format!("{repository}:{slug}"))
                    .cloned()
                    .unwrap_or_default()),
                Self::Failing => Err("the host is down".to_owned()),
                Self::Hanging => {
                    tokio::time::sleep(Duration::from_secs(600)).await;
                    Ok(Vec::new())
                }
            }
        })
    }
}

/// Team reads through [`my_teams`] by lower-cased slug, counting every read.
struct Counted(Teams, Arc<AtomicUsize>);

impl TeamMembers for Counted {
    fn members<'a>(
        &'a self,
        repository: &'a str,
        settings: &'a AdmissionSettings,
        slug: &'a str,
    ) -> MembersRead<'a> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            self.0
                .members(repository, settings, &slug.to_lowercase())
                .await
        })
    }
}

/// Alice in the tracker owner's team `core` and the code owner's team `reviewers`.
fn my_teams() -> Teams {
    Teams::Members(HashMap::from([
        ("o/r:core".to_owned(), vec!["alice".to_owned()]),
        ("o/code:reviewers".to_owned(), vec!["ALICE".to_owned()]),
        ("o/code:others".to_owned(), vec!["bob".to_owned()]),
    ]))
}

impl World {
    /// The service with Alice as the caller and `teams` as the team reads.
    fn service(&self, teams: Teams) -> AttentionService {
        AttentionService::new(self.queue.clone(), self.admission.clone())
            .with_caller(Arc::new(Fixed(Some(ME))))
            .with_teams(Arc::new(teams))
            .with_team_timeout(Duration::from_millis(200))
    }

    async fn insert(&self, jobs: Vec<RecordedJob>) -> Vec<JobId> {
        self.queue
            .insert(jobs, Vec::new())
            .await
            .expect("the queue answers")
    }

    async fn raise(&self, notice: NewNotice) -> Raised {
        let tx = self.queue.begin_locked().await.expect("the lock is taken");
        let result = PgJobQueue::raise_notice_in(&tx, &project(), notice).await;
        tx.finish(result).await.expect("the raise commits")
    }

    /// Stores the pull row of [`CODE`] `number` at `head`.
    async fn pull_row(&self, number: i64, head: &str) {
        self.admin
            .execute(
                "INSERT INTO mintswarm.item_dag_pulls \
                 (project_id, repository, number, title, head_branch, head_sha, state, draft, \
                  phase, phase_since, reconciled_at, row_version) \
                 VALUES ($1, $2, $3, 't', 'b', $4, 'open', false, 'awaiting_approval', now(), \
                  now(), 1) \
                 ON CONFLICT (project_id, repository, number) DO UPDATE SET head_sha = $4",
                &[&PROJECT, &CODE, &number, &head],
            )
            .await
            .expect("the pull row is stored");
    }

    async fn record(&self, job: &JobId) -> InteractionRecord {
        let rows = self
            .queue
            .interaction_jobs(&project(), None, None)
            .await
            .expect("the queue answers")
            .rows;
        rows.into_iter()
            .find(|row| row.listed.job.id == *job)
            .and_then(|row| row.record)
            .expect("the job has a record")
    }
}

fn item_job(issue: u64, kind: Kind, executor: Executor) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind,
        executor,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// An interaction of `kind` on issue `issue` assigning `assigned`.
fn interaction(issue: u64, kind: InteractionKind, assigned: &[&str]) -> RecordedJob {
    RecordedJob {
        job: item_job(issue, Kind::Interaction(kind), Executor::Interactive),
        record: Some(NewInteraction {
            assigned_logins: assigned.iter().map(|login| (*login).to_owned()).collect(),
            subject: json!({ "kind": kind.as_str_name() }),
            ..NewInteraction::default()
        }),
    }
}

/// An interaction of `kind` on [`CODE`] pull request `number` with no work item.
fn on_pull(number: u64, kind: InteractionKind, subject: Value, assigned: &[&str]) -> RecordedJob {
    RecordedJob {
        job: NewJob {
            scope: NewJobScope::Service(ServiceScope {
                project: project(),
                issue: Some(IssueNumber(number)),
            }),
            ..item_job(1, Kind::Interaction(kind), Executor::Interactive)
        },
        record: Some(NewInteraction {
            pull: Some(InteractionPull {
                repository: CODE.to_owned(),
                number: PrNumber(number),
            }),
            subject,
            assigned_logins: assigned.iter().map(|login| (*login).to_owned()).collect(),
            ..NewInteraction::default()
        }),
    }
}

fn review_request(number: u64, reviewer: &str) -> RecordedJob {
    on_pull(
        number,
        InteractionKind::ReviewRequest,
        json!({ "reviewer": reviewer, "known_reviews": [] }),
        &[],
    )
}

fn escalation(number: u64, head: Option<&str>, assigned: &[&str]) -> RecordedJob {
    let subject = match head {
        Some(head) => json!({ "reason": "the retries ran out", "head": head }),
        None => json!({ "reason": "the retries ran out" }),
    };
    on_pull(number, InteractionKind::Escalation, subject, assigned)
}

fn content(title: &str) -> NoticeContent {
    NoticeContent::new(
        title,
        vec![Fact {
            label: "check".to_owned(),
            value: "rust-test".to_owned(),
        }],
        vec![Link {
            label: "run".to_owned(),
            url: "https://example.test/run/1".to_owned(),
        }],
        false,
    )
    .expect("the title is not blank")
}

/// The notice `key` showing `title` to `people` and `teams`, naming issue 1.
fn notice(key: &str, title: &str, people: &[&str], teams: &[&str]) -> NewNotice {
    NewNotice {
        header: NoticeHeader {
            key: NoticeKey::new(key).expect("the key is not blank"),
            recipients: Recipients::new(
                people
                    .iter()
                    .map(|login| Recipient::Person((*login).to_owned()))
                    .chain(teams.iter().map(|team| Recipient::Team((*team).to_owned()))),
            )
            .expect("no recipient is blank"),
        },
        content: content(title),
        issue: Some(IssueNumber(1)),
        pull: None,
    }
}

fn opened(raised: Raised) -> String {
    match raised {
        Raised::Opened(open) | Raised::Replaced(open) | Raised::Unchanged(open) => {
            open.interaction.0
        }
        Raised::Ended(id) => panic!("the notice {} has ended", id.0),
    }
}

fn list(
    view: pb::AttentionView,
    page_size: i32,
    page_token: &str,
) -> Request<pb::ListAttentionRequest> {
    Request::new(pb::ListAttentionRequest {
        project: PROJECT.to_owned(),
        view: view as i32,
        page_size,
        page_token: page_token.to_owned(),
    })
}

/// Every row of `view`, paged by `size`.
async fn every_row(
    service: &AttentionService,
    view: pb::AttentionView,
    size: i32,
) -> Vec<pb::AttentionRow> {
    let mut rows = Vec::new();
    let mut token = String::new();
    for _ in 0..100 {
        let page = service
            .list_attention(list(view, size, &token))
            .await
            .expect("the list is served")
            .into_inner();
        rows.extend(page.rows);
        if page.next_page_token.is_empty() {
            return rows;
        }
        token = page.next_page_token;
    }
    panic!("the pages never end");
}

async fn rows(service: &AttentionService, view: pb::AttentionView) -> Vec<pb::AttentionRow> {
    every_row(service, view, 0).await
}

fn entries(rows: &[pb::AttentionRow]) -> Vec<&pb::AttentionEntry> {
    rows.iter().flat_map(|row| &row.entries).collect()
}

fn by_interaction<'a>(rows: &'a [pb::AttentionRow], id: &str) -> &'a pb::AttentionEntry {
    entries(rows)
        .into_iter()
        .find(|entry| entry.interaction == id)
        .unwrap_or_else(|| panic!("{id} is served"))
}

fn sha(rows: &[pb::AttentionRow], id: &str) -> String {
    by_interaction(rows, id).subject_sha256.clone()
}

#[tokio::test]
async fn a_job_waiting_for_a_runner_is_counted_apart_and_never_an_entry() {
    let world = world().await;
    let mut runner = item_job(1, Kind::Job(JobKind::Implement), Executor::Runner);
    runner.requirements = json!({ "harness": "claude", "model": "opus", "probes": ["b", "a"] });
    let capacity = item_job(
        1,
        Kind::Interaction(InteractionKind::Capacity),
        Executor::Interactive,
    );
    let ids = world
        .queue
        .insert(
            vec![RecordedJob::from(runner), RecordedJob::from(capacity)],
            vec![NewEdge {
                blocked: EdgeEnd::New(0),
                blocker: EdgeEnd::New(1),
                reason: BlockReason::Capacity,
            }],
        )
        .await
        .expect("the queue answers");
    world
        .insert(vec![interaction(1, InteractionKind::Answer, &[])])
        .await;
    let created: std::time::SystemTime = world
        .admin
        .query_one(
            "SELECT created_at FROM mintswarm.jobs WHERE id = $1",
            &[&ids[0].0.parse::<i64>().expect("an id")],
        )
        .await
        .expect("the job is stored")
        .get(0);
    let service = world.service(my_teams());
    for view in [pb::AttentionView::Default, pb::AttentionView::Full] {
        for size in [0, 1] {
            let page = service
                .list_attention(list(view, size, ""))
                .await
                .expect("the list is served")
                .into_inner();
            let waiting = page.waiting_for_runner.expect("the waiting jobs");
            assert_eq!(waiting.jobs, 1);
            assert_eq!(waiting.oldest, Some(crate::observe::timestamp(created)));
            assert_eq!(
                waiting.requirements,
                [pb::RunnerRequirement {
                    harness: "claude".to_owned(),
                    model: "opus".to_owned(),
                    probes: vec!["a".to_owned(), "b".to_owned()],
                }]
            );
        }
        let all = every_row(&service, view, 1).await;
        let [row] = all.as_slice() else {
            panic!("one row: {all:?}");
        };
        assert_eq!(
            row.counts,
            [pb::AttentionCount {
                kind: InteractionKind::Answer as i32,
                count: 1,
            }]
        );
        assert!(row.entries.is_empty());
        assert!(
            row.counts
                .iter()
                .all(|count| count.kind != InteractionKind::Capacity as i32)
        );
    }
}

#[tokio::test]
async fn entries_without_a_work_item_are_served_whole_with_their_digests() {
    let world = world().await;
    world.pull_row(12, "aaa").await;
    let raised = opened(world.raise(notice("n1", "CI is red", &[], &[])).await);
    let jobs = world
        .insert(vec![
            review_request(12, "o/reviewers"),
            escalation(12, Some("aaa"), &["alice"]),
        ])
        .await;
    let review = world.record(&jobs[0]).await;
    let escalated = world.record(&jobs[1]).await;
    let service = world.service(my_teams());
    let full = rows(&service, pb::AttentionView::Full).await;

    let served = by_interaction(&full, &raised);
    let stored = content("CI is red").to_subject();
    assert_eq!(
        served.subject_sha256,
        served_sha256(&stored, Joined::Nothing)
    );
    assert_eq!(
        served
            .subject
            .as_ref()
            .map(|text| text.text.as_bytes().to_vec()),
        Some(canonical_json(&stored))
    );
    assert!(served.subject.as_ref().is_some_and(|text| !text.truncated));
    let Some(pb::attention_entry::Detail::Notice(detail)) = &served.detail else {
        panic!("a notice's detail: {served:?}");
    };
    assert_eq!(
        detail.title.as_ref().map(|title| title.text.as_str()),
        Some("CI is red")
    );
    assert_eq!(detail.links[0].url, "https://example.test/run/1");

    let served = by_interaction(&full, &review.id.0);
    let joined = Joined::PullHead {
        repository: CODE,
        number: 12,
        head: Some("aaa"),
    };
    assert_eq!(
        served.subject_sha256,
        served_sha256(&review.subject, joined)
    );
    assert_eq!(
        served.detail,
        Some(pb::attention_entry::Detail::ReviewRequest(
            pb::ReviewRequestDetail {
                reviewer: "o/reviewers".to_owned(),
                team: true,
            }
        ))
    );

    let served = by_interaction(&full, &escalated.id.0);
    let joined = Joined::Pull {
        repository: CODE,
        number: 12,
    };
    assert_eq!(
        served.subject_sha256,
        served_sha256(&escalated.subject, joined)
    );
    assert_eq!(served.job, jobs[1].0);
    assert_eq!(served.assigned_logins, ["alice"]);
    let Some(pb::attention_entry::Detail::PullEscalation(detail)) = &served.detail else {
        panic!("an escalation's detail: {served:?}");
    };
    assert_eq!(
        detail.reason.as_ref().map(|reason| reason.text.as_str()),
        Some("the retries ran out")
    );
    assert_eq!(detail.assignee, "alice");
    assert_eq!(detail.head_sha, "aaa");

    let pull = full
        .iter()
        .find(|row| row.row == "o/code#12")
        .expect("the pull request's row");
    assert_eq!(pull.entries.len(), 2);
    let Some(pb::attention_row::Subject::Pull(shown)) = &pull.subject else {
        panic!("a pull row: {pull:?}");
    };
    assert_eq!(shown.head_sha, "aaa");
    assert_eq!(shown.pull.as_ref().map(|pull| pull.number), Some(12));
}

#[tokio::test]
async fn digests_follow_the_content_and_the_head_but_not_an_escalation_s_head() {
    let world = world().await;
    world.pull_row(12, "aaa").await;
    let raised = opened(world.raise(notice("n1", "CI is red", &[], &[])).await);
    let jobs = world
        .insert(vec![
            review_request(12, "alice"),
            escalation(12, Some("aaa"), &[]),
        ])
        .await;
    let review = world.record(&jobs[0]).await.id.0;
    let escalated = world.record(&jobs[1]).await.id.0;
    let service = world.service(my_teams());
    let before = rows(&service, pb::AttentionView::Full).await;

    let again = opened(world.raise(notice("n1", "CI is green", &[], &[])).await);
    assert_eq!(again, raised, "the notice is replaced in place");
    world.pull_row(12, "bbb").await;
    let after = rows(&service, pb::AttentionView::Full).await;

    assert_ne!(sha(&before, &raised), sha(&after, &raised));
    assert_ne!(sha(&before, &review), sha(&after, &review));
    assert_eq!(sha(&before, &escalated), sha(&after, &escalated));
}

#[tokio::test]
async fn the_default_view_shows_what_is_addressed_to_the_caller() {
    let world = world().await;
    let to_me = opened(world.raise(notice("me", "to me", &["alice"], &[])).await);
    let to_team = opened(
        world
            .raise(notice("team", "to my team", &[], &["core"]))
            .await,
    );
    let to_all = opened(world.raise(notice("all", "to nobody", &[], &[])).await);
    let to_bob = opened(
        world
            .raise(notice("bob", "to bob", &["bob"], &["web"]))
            .await,
    );
    let jobs = world
        .insert(vec![
            escalation(20, None, &["alice"]),
            escalation(21, None, &[]),
            escalation(22, None, &["bob"]),
        ])
        .await;
    let mut mine = vec![to_me, to_team, to_all];
    for job in &jobs[..2] {
        mine.push(world.record(job).await.id.0);
    }
    let bobs = world.record(&jobs[2]).await.id.0;
    let service = world.service(my_teams());

    let shown = rows(&service, pb::AttentionView::Default).await;
    let mut served: Vec<String> = entries(&shown)
        .iter()
        .map(|entry| entry.interaction.clone())
        .collect();
    served.sort();
    mine.sort();
    assert_eq!(served, mine);

    let full = rows(&service, pb::AttentionView::Full).await;
    let mut every: Vec<String> = entries(&full)
        .iter()
        .map(|entry| entry.interaction.clone())
        .collect();
    every.sort();
    let mut all = mine.clone();
    all.extend([to_bob, bobs]);
    all.sort();
    assert_eq!(every, all);
}

#[tokio::test]
async fn an_item_shows_by_owner_question_set_or_assignment() {
    let world = world().await;
    world
        .insert(vec![
            // Bob's item, with an escalation for Bob alone: not shown.
            interaction(1, InteractionKind::Escalation, &["bob"]),
            // Alice's own item.
            interaction(2, InteractionKind::Permission, &["bob"]),
            // Nobody's item.
            interaction(3, InteractionKind::Cancelled, &["bob"]),
            // Bob's item with a question set: shown to anyone.
            interaction(4, InteractionKind::Answer, &[]),
            // Bob's item with a human call assigning Alice.
            interaction(5, InteractionKind::HumanCall, &["alice"]),
        ])
        .await;
    world
        .admin
        .batch_execute(
            "INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, owner, row_version) VALUES \
             ('p', 'o/r', 4, 'full', 'open', 'bob', 1), ('p', 'o/r', 5, 'full', 'open', 'bob', 1)",
        )
        .await
        .expect("the rows are stored");
    let service = world.service(my_teams());
    let shown: Vec<String> = rows(&service, pb::AttentionView::Default)
        .await
        .into_iter()
        .map(|row| row.row)
        .collect();
    let mut shown = shown;
    shown.sort();
    assert_eq!(shown, ["2", "3", "4", "5"]);
    assert_eq!(rows(&service, pb::AttentionView::Full).await.len(), 5);
}

#[tokio::test]
async fn notices_come_after_assumptions_and_a_pull_row_holds_each_review_request() {
    let world = world().await;
    opened(world.raise(notice("old", "older", &[], &[])).await);
    world
        .insert(vec![
            interaction(2, InteractionKind::Assumption, &[]),
            review_request(12, "alice"),
            review_request(12, "o/reviewers"),
        ])
        .await;
    let service = world.service(my_teams());
    let full = rows(&service, pb::AttentionView::Full).await;
    let groups: Vec<(String, i32)> = full
        .iter()
        .map(|row| (row.row.clone(), row.group))
        .collect();
    assert_eq!(groups[0].0, "o/code#12");
    assert_eq!(groups[0].1, pb::AttentionGroup::ReviewRequest as i32);
    assert_eq!(
        groups[1],
        ("2".to_owned(), pb::AttentionGroup::Assumption as i32)
    );
    assert_eq!(groups[2].1, pb::AttentionGroup::Notice as i32);
    let reviewers: Vec<pb::ReviewRequestDetail> = full[0]
        .entries
        .iter()
        .filter_map(|entry| match &entry.detail {
            Some(pb::attention_entry::Detail::ReviewRequest(detail)) => Some(detail.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        reviewers,
        [
            pb::ReviewRequestDetail {
                reviewer: "alice".to_owned(),
                team: false,
            },
            pb::ReviewRequestDetail {
                reviewer: "o/reviewers".to_owned(),
                team: true,
            },
        ]
    );
    // Alice is asked herself and through her team, so the default view keeps both.
    let shown = rows(&service, pb::AttentionView::Default).await;
    assert_eq!(shown[0].entries.len(), 2);
}

#[tokio::test]
async fn the_same_team_in_two_cases_is_read_once() {
    let world = world().await;
    opened(
        world
            .raise(notice("team", "to the reviewers", &[], &["Reviewers"]))
            .await,
    );
    world
        .insert(vec![
            review_request(12, "o/reviewers"),
            review_request(13, "O/Reviewers"),
        ])
        .await;
    let reads = Arc::new(AtomicUsize::new(0));
    let service = AttentionService::new(world.queue.clone(), world.admission.clone())
        .with_caller(Arc::new(Fixed(Some(ME))))
        .with_teams(Arc::new(Counted(my_teams(), reads.clone())))
        .with_team_timeout(Duration::from_millis(200));
    rows(&service, pb::AttentionView::Default).await;
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_pull_escalation_carries_its_reason_assignee_and_keyed_head_and_blocks() {
    let world = world().await;
    world.insert(vec![review_request(30, "alice")]).await;
    let jobs = world
        .insert(vec![
            escalation(31, Some("abc"), &["alice"]),
            escalation(32, None, &["alice"]),
        ])
        .await;
    world.pull_row(32, "def").await;
    let service = world.service(my_teams());
    let full = rows(&service, pb::AttentionView::Full).await;
    let order: Vec<&str> = full.iter().map(|row| row.row.as_str()).collect();
    assert_eq!(order, ["o/code#31", "o/code#32", "o/code#30"]);
    assert_eq!(full[0].group, pb::AttentionGroup::Blocking as i32);
    for (row, head) in [(&full[0], "abc"), (&full[1], "")] {
        let Some(pb::attention_entry::Detail::PullEscalation(detail)) = &row.entries[0].detail
        else {
            panic!("an escalation: {row:?}");
        };
        assert_eq!(detail.head_sha, head);
        assert_eq!(detail.assignee, "alice");
        assert_eq!(
            detail.reason.as_ref().map(|reason| reason.text.as_str()),
            Some("the retries ran out")
        );
    }
    assert_eq!(full[0].entries[0].job, jobs[0].0);
    // The row holds the pull row's current head, which the escalation's own head may differ
    // from; no pull row is stored for 31.
    let heads: Vec<&str> = full[..2]
        .iter()
        .map(|row| match &row.subject {
            Some(pb::attention_row::Subject::Pull(pull)) => pull.head_sha.as_str(),
            other => panic!("a pull row: {other:?}"),
        })
        .collect();
    assert_eq!(heads, ["", "def"]);
}

#[tokio::test]
async fn a_caller_the_plane_cannot_identify_sees_every_notice_and_pull_escalation() {
    let world = world().await;
    opened(
        world
            .raise(notice("bob", "to bob", &["bob"], &["web"]))
            .await,
    );
    world.insert(vec![escalation(22, None, &["bob"])]).await;
    let anonymous = AttentionService::new(world.queue.clone(), world.admission.clone());
    let unlinked = AttentionService::new(world.queue.clone(), world.admission.clone())
        .with_caller(Arc::new(Fixed(None)));
    let full = rows(&world.service(my_teams()), pb::AttentionView::Full).await;
    for service in [anonymous, unlinked] {
        let shown = rows(&service, pb::AttentionView::Default).await;
        assert_eq!(shown, full);
        assert_eq!(entries(&shown).len(), 2);
    }
}

#[tokio::test]
async fn a_failing_or_hanging_team_read_keeps_the_notice_and_the_list() {
    let world = world().await;
    let to_team = opened(
        world
            .raise(notice("team", "to a team", &[], &["core"]))
            .await,
    );
    let jobs = world.insert(vec![review_request(12, "o/reviewers")]).await;
    let review = world.record(&jobs[0]).await.id.0;
    for teams in [Teams::Failing, Teams::Hanging] {
        let service = world.service(teams);
        let started = std::time::Instant::now();
        let shown = rows(&service, pb::AttentionView::Default).await;
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the reads are bounded"
        );
        let served: Vec<&str> = entries(&shown)
            .iter()
            .map(|entry| entry.interaction.as_str())
            .collect();
        assert_eq!(
            served,
            [to_team.as_str()],
            "the review request is not the caller's"
        );
        let full = rows(&service, pb::AttentionView::Full).await;
        assert!(
            entries(&full)
                .iter()
                .any(|entry| entry.interaction == review)
        );
    }
}

#[tokio::test]
async fn pages_walk_every_row_once_and_a_token_is_bound_to_its_view() {
    let world = world().await;
    for key in ["a", "b", "c"] {
        opened(world.raise(notice(key, key, &[], &[])).await);
    }
    world
        .insert(vec![
            interaction(1, InteractionKind::Answer, &[]),
            interaction(2, InteractionKind::Assumption, &[]),
        ])
        .await;
    let service = world.service(my_teams());
    let whole = every_row(&service, pb::AttentionView::Full, 0).await;
    assert_eq!(whole.len(), 5);
    assert_eq!(every_row(&service, pb::AttentionView::Full, 2).await, whole);
    assert_eq!(every_row(&service, pb::AttentionView::Full, 1).await, whole);

    let first = service
        .list_attention(list(pb::AttentionView::Full, 1, ""))
        .await
        .expect("the list is served")
        .into_inner();
    let refused = service
        .list_attention(list(pb::AttentionView::Default, 1, &first.next_page_token))
        .await
        .expect_err("a token of another view");
    assert_eq!(refused.code(), Code::InvalidArgument);
    assert_eq!(
        refused
            .get_details_error_info()
            .map(|info| info.reason)
            .as_deref(),
        Some("PAGE_TOKEN_INVALID")
    );
}

#[tokio::test]
async fn unknown_projects_items_and_views_are_refused() {
    let world = world().await;
    let service = world.service(my_teams());
    let reason = |status: tonic::Status| {
        (
            status.code(),
            status.get_details_error_info().map(|info| info.reason),
        )
    };
    let mut request = list(pb::AttentionView::Full, 0, "");
    request.get_mut().project = "nope".to_owned();
    let refused = service
        .list_attention(request)
        .await
        .expect_err("no project");
    assert_eq!(
        reason(refused),
        (Code::NotFound, Some("PROJECT_NOT_FOUND".to_owned()))
    );
    let mut request = list(pb::AttentionView::Full, 0, "");
    request.get_mut().view = 99;
    let refused = service.list_attention(request).await.expect_err("no view");
    assert_eq!(
        reason(refused),
        (Code::InvalidArgument, Some("FILTER_INVALID".to_owned()))
    );
    for number in [9, u64::MAX] {
        let refused = service
            .get_item_attention(Request::new(pb::GetItemAttentionRequest {
                project: PROJECT.to_owned(),
                number,
            }))
            .await
            .expect_err("no item");
        assert_eq!(
            reason(refused),
            (Code::NotFound, Some("ITEM_NOT_FOUND".to_owned()))
        );
    }
}

/// The plane's runs on the world's queue.
fn runs(world: &World) -> PgRuns {
    PgRuns::new(world.queue.clone())
}

/// Admits a run of issue 1 under ownership group `group`.
async fn admit(world: &World, group: &str) -> (RunId, RunFence) {
    let run = NewRun {
        project: project(),
        issue: IssueNumber(1),
        pipeline: "p".to_owned(),
        definitions_digest: "d".repeat(64),
        program_sha256: "e".repeat(64),
        trigger_kind: TriggerKind::Issue,
        trigger_subject: json!({ "issue": 1 }),
        lineage: Vec::new(),
        origin: None,
        home_runner: None,
    };
    let owner = OwnerKey {
        project: project(),
        kind: SubjectKind::WorkItem,
        number: 1,
        group: group.to_owned(),
    };
    runs(world)
        .admit(&run, &owner, None)
        .await
        .expect("the runs answer")
        .expect("the key is free")
}

async fn item_attention(service: &AttentionService, number: u64) -> pb::GetItemAttentionResponse {
    service
        .get_item_attention(Request::new(pb::GetItemAttentionRequest {
            project: PROJECT.to_owned(),
            number,
        }))
        .await
        .expect("the item is served")
        .into_inner()
}

#[tokio::test]
async fn an_item_serves_its_live_runs_with_the_first_admitted_as_default() {
    let world = world().await;
    let jobs = world
        .insert(vec![
            interaction(1, InteractionKind::Answer, &[]),
            interaction(2, InteractionKind::Answer, &[]),
        ])
        .await;
    let (first, _) = admit(&world, "").await;
    let (second, _) = admit(&world, "b").await;
    let service = world.service(my_teams());

    let served = item_attention(&service, 1).await;
    let runs: Vec<(String, bool)> = served
        .runs
        .iter()
        .map(|run| (run.run.clone(), run.default_run))
        .collect();
    assert_eq!(
        runs,
        [(first.0.to_string(), true), (second.0.to_string(), false)]
    );
    let record = world.record(&jobs[0]).await;
    let [entry] = served.entries.as_slice() else {
        panic!("one entry: {served:?}");
    };
    assert_eq!(entry.interaction, record.id.0);
    assert_eq!(
        entry.subject_sha256,
        served_sha256(&record.subject, Joined::Nothing)
    );
    assert_eq!(served.item.as_ref().map(|item| item.number), Some(1));

    let none = item_attention(&service, 2).await;
    assert!(none.runs.is_empty());
    assert_eq!(none.entries.len(), 1);
}

#[tokio::test]
async fn an_answered_set_whose_run_yielded_resumes_after_the_holder() {
    let world = world().await;
    let asking = world
        .insert(vec![RecordedJob::from(item_job(
            1,
            Kind::Job(JobKind::Plan),
            Executor::Plane,
        ))])
        .await
        .remove(0);
    let mut set = interaction(1, InteractionKind::Answer, &[]);
    if let Some(record) = set.record.as_mut() {
        record.ask = Some(mintswarm_proto::job::interaction::NewAsk {
            kind: mintswarm_domain::interaction::AskKind::QuestionSet,
            job: asking.clone(),
            attempt: mintswarm_domain::ids::AttemptId("attempt-1".to_owned()),
            request_id: uuid::Uuid::now_v7().to_string(),
            agent: "planner".to_owned(),
            request: json!({ "questions": [] }),
        });
    }
    let set_job = world.insert(vec![set]).await.remove(0);
    let record = world.record(&set_job).await;
    let (yielded, _) = admit(&world, "a").await;
    let (holder, holder_fence) = admit(&world, "").await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET bound_run = $2 WHERE id = $1",
            &[&asking.0.parse::<i64>().expect("an id"), &yielded.0],
        )
        .await
        .expect("the asking job is bound");

    let tx = world.queue.begin_locked().await.expect("the lock is taken");
    let answer = Answer {
        outcome: Some("answered".to_owned()),
        answer: json!({ "questions": [] }),
        answerer: Answerer::Login {
            login: "alice".to_owned(),
            client: PersonClient::Cli,
        },
        source_url: None,
    };
    let result = PgJobQueue::answer_in(
        &tx,
        &record.id,
        answer,
        InteractionEnding::Answered,
        Vec::new(),
        Vec::new(),
    )
    .await;
    let answered = tx.finish(result).await.expect("the answer commits");
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");

    let service = world.service(my_teams());
    let served = item_attention(&service, 1).await;
    let [entry] = served.entries.as_slice() else {
        panic!("one entry: {served:?}");
    };
    assert_eq!(entry.interaction, record.id.0);
    assert!(entry.answered);
    assert_eq!(entry.resumes_after, holder.0.to_string());
    assert_eq!(entry.run, yielded.0.to_string());

    runs(&world)
        .release(&holder_fence)
        .await
        .expect("the ownership is released");
    let served = item_attention(&service, 1).await;
    assert!(served.entries.is_empty(), "{served:?}");
}

#[tokio::test]
async fn every_text_prepares() {
    let world = world().await;
    for text in super::sql::ALL {
        if let Err(error) = world.admin.prepare(text).await {
            panic!("{text} does not prepare: {error:?}");
        }
    }
}

/// A human call's full call payload with the timeout steps `steps`, each unfired, the call
/// neither late, timed out nor an assessment.
fn call_payload(steps: &[&str]) -> Value {
    let place = CallPlace {
        pass: 1,
        site: Name::parse("ask").expect("a name"),
        steps: Vec::new(),
    };
    let timeouts: Vec<TimeoutClock> = steps
        .iter()
        .map(|step| TimeoutClock {
            after: Span::parse(step).expect("a duration"),
            fired: false,
        })
        .collect();
    json!({
        "run": "0190f1d2-0000-7000-8000-00000000000a",
        "frame": "0190f1d2-0000-7000-8000-00000000000b",
        "place": serde_json::to_value(place).expect("a place"),
        "bindings": serde_json::to_value(Bound::default()).expect("bindings"),
        "executor": "interactive",
        "worktree": false,
        "assessment": false,
        "timeouts": serde_json::to_value(timeouts).expect("clocks"),
        "timeout": null,
        "late": false,
        "timed_out": false,
        "verdict": null,
        "head": null,
    })
}

impl World {
    /// The whole seconds of `job`'s stored `open_since`.
    async fn open_since(&self, job: &JobId) -> SystemTime {
        let seconds: i64 = self
            .admin
            .query_one(
                "SELECT floor(extract(epoch FROM open_since))::bigint FROM mintswarm.jobs \
                 WHERE id = $1::text::bigint",
                &[&job.0],
            )
            .await
            .expect("the job is stored")
            .get(0);
        UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).expect("after the epoch"))
    }

    /// Runs `update` on `job`'s payload, `$1` its id.
    async fn set_payload(&self, job: &JobId, update: &str) {
        self.admin
            .execute(
                &format!(
                    "UPDATE mintswarm.jobs SET payload = {update} WHERE id = $1::text::bigint"
                ),
                &[&job.0],
            )
            .await
            .expect("the payload is stored");
    }

    /// The database's `clock_timestamp()`.
    async fn clock(&self) -> SystemTime {
        let micros: i64 = self
            .admin
            .query_one(
                "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint",
                &[],
            )
            .await
            .expect("the test database answers")
            .get(0);
        UNIX_EPOCH + Duration::from_micros(u64::try_from(micros).expect("after the epoch"))
    }
}

/// `at` as the timestamp the reads serve.
fn served_at(at: SystemTime) -> Option<mintswarm_proto::prost_types::Timestamp> {
    let since = at.duration_since(UNIX_EPOCH).expect("after the epoch");
    Some(mintswarm_proto::prost_types::Timestamp {
        seconds: i64::try_from(since.as_secs()).expect("in range"),
        nanos: i32::try_from(since.subsec_nanos()).expect("in range"),
    })
}

/// The deadline of the sole entry of `interaction` in item `number`'s attention.
async fn deadline(
    service: &AttentionService,
    number: u64,
    interaction: &str,
) -> (
    Option<mintswarm_proto::prost_types::Timestamp>,
    pb::DeadlineEffect,
) {
    let served = item_attention(service, number).await;
    let entry = served
        .entries
        .iter()
        .find(|entry| entry.interaction == interaction)
        .unwrap_or_else(|| panic!("{interaction} is served: {served:?}"));
    (entry.deadline_at, entry.deadline_effect())
}

#[tokio::test]
async fn a_human_call_serves_its_next_timeout_step_as_its_deadline() {
    let world = world().await;
    let mut call = interaction(3, InteractionKind::HumanCall, &[]);
    call.job.payload = call_payload(&["2d", "5d"]);
    let jobs = world.insert(vec![call]).await;
    let job = &jobs[0];
    let id = world.record(job).await.id.0;
    let unblocked = world.open_since(job).await;
    let service = world.service(my_teams());
    let day = Duration::from_secs(24 * 60 * 60);

    assert_eq!(
        deadline(&service, 3, &id).await,
        (
            served_at(unblocked + 2 * day),
            pb::DeadlineEffect::PipelineTimeout
        )
    );

    world
        .set_payload(job, "jsonb_set(payload, '{timeouts,0,fired}', 'true')")
        .await;
    assert_eq!(
        deadline(&service, 3, &id).await,
        (
            served_at(unblocked + 5 * day),
            pb::DeadlineEffect::PipelineTimeout
        )
    );

    world
        .set_payload(job, "jsonb_set(payload, '{timeouts,1,fired}', 'true')")
        .await;
    assert_eq!(
        deadline(&service, 3, &id).await,
        (None, pb::DeadlineEffect::Unspecified)
    );

    world
        .set_payload(
            job,
            "jsonb_set(jsonb_set(payload, '{timeouts,1,fired}', 'false'), '{late}', 'true')",
        )
        .await;
    assert_eq!(
        deadline(&service, 3, &id).await,
        (None, pb::DeadlineEffect::Unspecified)
    );
}

#[tokio::test]
async fn entries_without_a_deadline_leave_both_fields_empty() {
    let world = world().await;
    let jobs = world
        .insert(vec![
            // A human call whose payload is no call payload.
            interaction(1, InteractionKind::HumanCall, &[]),
            interaction(1, InteractionKind::Answer, &[]),
            review_request(12, "alice"),
        ])
        .await;
    let service = world.service(my_teams());
    for job in &jobs[..2] {
        let id = world.record(job).await.id.0;
        assert_eq!(
            deadline(&service, 1, &id).await,
            (None, pb::DeadlineEffect::Unspecified)
        );
    }
    let listed = rows(&service, pb::AttentionView::Full).await;
    let pulled = entries(&listed);
    assert!(!pulled.is_empty(), "{listed:?}");
    for entry in pulled {
        assert_eq!(entry.deadline_at, None, "{entry:?}");
        assert_eq!(
            entry.deadline_effect(),
            pb::DeadlineEffect::Unspecified,
            "{entry:?}"
        );
    }
}

#[tokio::test]
async fn both_reads_serve_the_plane_time_of_their_snapshot() {
    let world = world().await;
    world
        .insert(vec![interaction(1, InteractionKind::Answer, &[])])
        .await;
    let service = world.service(my_teams());
    let within = |served: Option<mintswarm_proto::prost_types::Timestamp>,
                  before: SystemTime,
                  after: SystemTime| {
        let served = served.expect("the plane time is served");
        let at = UNIX_EPOCH
            + Duration::new(
                u64::try_from(served.seconds).expect("after the epoch"),
                u32::try_from(served.nanos).expect("in range"),
            );
        assert!(before <= at && at <= after, "{before:?} {at:?} {after:?}");
    };

    let before = world.clock().await;
    let page = service
        .list_attention(list(pb::AttentionView::Full, 0, ""))
        .await
        .expect("the list is served")
        .into_inner();
    let after = world.clock().await;
    within(page.plane_time, before, after);

    let before = world.clock().await;
    let item = item_attention(&service, 1).await;
    let after = world.clock().await;
    within(item.plane_time, before, after);
}
