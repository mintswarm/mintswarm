//! The plane's side of permission requests and item rules, end to end through the runner link
//! and the item rules store: answers that become item rules, requests answered at once, the
//! stage jobs' policy, rules and sources, the policy blob download, revocation and the rules' end; and the
//! answer's project and subject digest checks, through `AttentionService`'s `AnswerPermission`,
//! the surface that names them.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::attention::AttentionService;
use mintswarm_core::migrations;
use mintswarm_core::permissions::{AnswerOutcome, AnswerRefused, PgItemRules, RuleAnswered};
use mintswarm_core::pins::PgPins;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::registry::PgRegistry;
use mintswarm_core::runner_link::{
    BlobGetRefusal, BlobGot, ClaimAnswer, LinkReport, LinkSettings, PermissionRefusal,
    PermissionReply, RunnerLink, RunnerLinkError,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::policy::{pin_policy, policy};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::{InteractionId, IssueNumber, JobId, ProjectId, RunnerId, WorkItemId};
use mintswarm_domain::interaction::Answerer;
use mintswarm_domain::interaction::attention::{Joined, served_sha256};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::permissions::{
    AnswerRefusal, Effect, ItemRuleTarget, NarrowRefusal, PersonAnswer, ShellMatcher,
};
use mintswarm_domain::source_ref::{self as domain, RepoLocator, SourceRepo};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings};
use mintswarm_proto::job::v1::{
    Executor, ItemRuleEffect, ItemRuleKind, JobKind, PermissionDecision, PermissionRequest,
    ShellCommand, ShellCommands, WorkItemKind, item_rule, permission_acknowledgement,
    permission_request,
};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    BlobPurpose, GetBlobRequest, Harness, Heartbeat, Hello, RunnerMode, RunnerState, SourceRefs,
    StageJob,
};
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const OTHER_RUNNER: &str = "s";
const LEASE: Duration = Duration::from_secs(60);
const PLAN: &str = "plan";
const IMPLEMENT: &str = "implement";

struct Plane {
    /// Kept so the database outlives the plane's connections.
    _db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
    link: RunnerLink,
    rules: PgItemRules,
    reports: Arc<Mutex<Vec<String>>>,
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn runner() -> RunnerId {
    RunnerId(RUNNER.to_owned())
}

/// The project's sources: `up/stream` with its fork `Owner/Fork`.
fn upstream() -> domain::SourceRefs {
    let locator = |text: &str| RepoLocator::parse(text).expect("the locator is owner/name");
    domain::SourceRefs::new(vec![SourceRepo {
        locator: locator("up/stream"),
        forks: vec![locator("Owner/Fork")],
    }])
}

fn ann() -> Answerer {
    Answerer::Login {
        login: "ann".to_owned(),
        client: PersonClient::Ui,
    }
}

/// A migrated database holding [`PROJECT`] with [`RUNNER`] connected and [`OTHER_RUNNER`]
/// registered.
async fn setup() -> Plane {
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
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let queue = PgJobQueue::new(pool);
    for id in [RUNNER, OTHER_RUNNER] {
        register_runner(queue.pool(), &project(), &RunnerId(id.to_owned()))
            .await
            .expect("the runner registers");
    }
    let hello = Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        workers_total: 4,
        mode: RunnerMode::Worker.into(),
        harnesses: vec![Harness {
            id: "claude".into(),
            version: "2.1.0".into(),
            ..Harness::default()
        }],
        ..Hello::default()
    };
    let heartbeat = Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 4,
        workers_total: 4,
        ..Heartbeat::default()
    };
    queue
        .hello_presence(&runner(), &hello, "i-1", LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner is registered");
    queue
        .heartbeat_presence(&runner(), &heartbeat, "i-1", LEASE)
        .await
        .expect("the queue answers");
    let reports = Arc::new(Mutex::new(Vec::new()));
    let link = RunnerLink::start(
        queue.clone(),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: Duration::from_millis(100),
            poll: Duration::from_millis(50),
        },
        RetrySettings::default(),
        {
            let reports = Arc::clone(&reports);
            move |report: &LinkReport<'_>| {
                let line = match report {
                    LinkReport::NoPolicy { job } => format!("no policy {}", job.0),
                    LinkReport::PolicyUnread { job, .. } => format!("unread {}", job.0),
                    _ => return,
                };
                reports.lock().expect("unpoisoned").push(line);
            }
        },
    )
    .with_sources(
        [(project(), Ok(ResolvedSources::fixture(upstream())))]
            .into_iter()
            .collect(),
    );
    let rules = PgItemRules::new(queue.clone());
    Plane {
        _db: db,
        queue,
        admin,
        link,
        rules,
        reports,
    }
}

impl Plane {
    /// Inserts a stage job of `stage` on issue `issue`, assigned to [`RUNNER`], and returns the
    /// job's id and its work item's key.
    async fn stage_job(&self, issue: u64, stage: &str) -> (JobId, i64) {
        let work = json!({"kind": "stage", "job": {
            "job": "x",
            "attempt": "y",
            "issue": issue,
            "components": ["core"],
            "stage": stage,
            "harness": "claude",
            "model": "opus",
            "effort": null,
            "base": "a".repeat(40),
            "instructions": "b".repeat(40),
            "artefact": "plan",
            "round": 1,
            "inputs": [],
        }});
        let job = NewJob {
            scope: NewJobScope::Item(NewWorkItem {
                project: project(),
                issue: IssueNumber(issue),
                kind: WorkItemKind::Implementation,
                parent: None,
            }),
            kind: Kind::Job(JobKind::Plan),
            executor: Executor::Runner,
            requirements: json!({"work": {"kind": "stage", "stage": stage}}),
            payload: json!({ "work": work }),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let id = self
            .queue
            .insert(vec![job], vec![])
            .await
            .expect("the queue answers")
            .remove(0);
        let key: i64 = id.0.parse().expect("a stored id is a decimal");
        let row = self
            .admin
            .query_one(
                "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() \
                 WHERE id = $1 RETURNING work_item_id",
                &[&key, &RUNNER],
            )
            .await
            .expect("the test database answers");
        (id, row.get(0))
    }

    /// Claims every stage job assigned to [`RUNNER`].
    async fn claim(&self) -> Vec<StageJob> {
        match self
            .link
            .claim(&runner(), 8)
            .await
            .expect("the claim is answered")
        {
            ClaimAnswer::Assignments(assignments) => assignments
                .into_iter()
                .inspect(|assignment| {
                    let epoch = assignment.lease.as_ref().map(|lease| lease.epoch);
                    assert_eq!(epoch, Some(1), "a first lease");
                })
                .map(|assignment| match assignment.work {
                    Some(Work::Stage(stage)) => stage,
                    work => panic!("a stage job: {work:?}"),
                })
                .collect(),
            ClaimAnswer::NoWork => Vec::new(),
            answer => panic!("the runner has assignments: {answer:?}"),
        }
    }

    /// Claims the one stage job assigned to [`RUNNER`].
    async fn claim_one(&self) -> StageJob {
        let mut claimed = self.claim().await;
        assert_eq!(claimed.len(), 1, "{claimed:?}");
        claimed.remove(0)
    }

    /// Sends `request` from [`RUNNER`].
    async fn ask(&self, request: &PermissionRequest) -> PermissionReply {
        self.link
            .permission_request(&runner(), request)
            .await
            .expect("the request is answered")
    }

    /// Sends `request` and expects it to open or find an interaction, returning its id.
    async fn opens(&self, request: &PermissionRequest) -> InteractionId {
        match self.ask(request).await {
            PermissionReply::Acknowledged(ack) => match ack.result {
                Some(permission_acknowledgement::Result::JobOpened(opened)) => {
                    InteractionId(opened.interaction_id)
                }
                result => panic!("an interaction: {result:?}"),
            },
            reply => panic!("an acknowledgement: {reply:?}"),
        }
    }

    /// Sends `request` and expects an answer at once.
    async fn answered(
        &self,
        request: &PermissionRequest,
    ) -> mintswarm_proto::job::v1::PermissionAnswer {
        match self.ask(request).await {
            PermissionReply::Acknowledged(ack) => match ack.result {
                Some(permission_acknowledgement::Result::Answer(answer)) => answer,
                result => panic!("an answer: {result:?}"),
            },
            reply => panic!("an acknowledgement: {reply:?}"),
        }
    }

    /// Answers `interaction` with `answer` as ann, expecting a rule.
    async fn answer(&self, interaction: &InteractionId, answer: PersonAnswer) -> RuleAnswered {
        match self
            .rules
            .answer(interaction, &answer, &ann(), None)
            .await
            .expect("the store answers")
        {
            AnswerOutcome::Accepted(answered) => answered,
            outcome => panic!("a rule: {outcome:?}"),
        }
    }

    /// How many permission jobs and interaction rows there are.
    async fn interactions(&self) -> (i64, i64) {
        let row = self
            .admin
            .query_one(
                "SELECT (SELECT count(*) FROM mintswarm.jobs \
                         WHERE kind = 'INTERACTION_KIND_PERMISSION'), \
                        (SELECT count(*) FROM mintswarm.interactions)",
                &[],
            )
            .await
            .expect("the test database answers");
        (row.get(0), row.get(1))
    }

    /// The outcome and answer of `interaction`, if it ended.
    async fn outcome(
        &self,
        interaction: &InteractionId,
    ) -> Option<(Option<String>, serde_json::Value)> {
        let id = Uuid::parse_str(&interaction.0).expect("a UUID");
        self.admin
            .query_opt(
                "SELECT outcome, answer::text FROM mintswarm.interaction_outcomes \
                 WHERE interaction_id = $1",
                &[&id],
            )
            .await
            .expect("the test database answers")
            .map(|row| {
                let answer: String = row.get(1);
                let answer = serde_json::from_str(&answer).expect("a stored answer is JSON");
                (row.get(0), answer)
            })
    }

    /// The number of stored rules.
    async fn rule_rows(&self) -> i64 {
        self.admin
            .query_one("SELECT count(*) FROM mintswarm.item_permission_rules", &[])
            .await
            .expect("the test database answers")
            .get(0)
    }
}

/// A classified request of `stage` for one simple command of `argv`, under a fresh request id.
fn request(stage: &StageJob, argv: &[&str]) -> PermissionRequest {
    request_for(stage, &stage.stage, argv)
}

fn request_for(stage: &StageJob, agent: &str, argv: &[&str]) -> PermissionRequest {
    let text = argv.join(" ");
    PermissionRequest {
        request_id: Uuid::now_v7().to_string(),
        job_id: stage.job_id.clone(),
        attempt_id: stage.attempt_id.clone(),
        lease_epoch: epoch(stage),
        agent: agent.to_owned(),
        command_sha256: sha256_hex(text.as_bytes()),
        suggestion: Some(text),
        trace: "no rule".to_owned(),
        command: Some(permission_request::Command::Commands(ShellCommands {
            commands: vec![ShellCommand {
                argv: argv.iter().map(|word| (*word).to_owned()).collect(),
                ..ShellCommand::default()
            }],
        })),
        ..PermissionRequest::default()
    }
}

/// A redacted request of `stage` for `text` under the digest of `digest_of`.
fn redacted(stage: &StageJob, text: &str, digest_of: &str) -> PermissionRequest {
    PermissionRequest {
        request_id: Uuid::now_v7().to_string(),
        job_id: stage.job_id.clone(),
        attempt_id: stage.attempt_id.clone(),
        lease_epoch: epoch(stage),
        agent: stage.stage.clone(),
        command_sha256: sha256_hex(digest_of.as_bytes()),
        redacted: true,
        trace: "no rule".to_owned(),
        command: Some(permission_request::Command::RedactedText(text.to_owned())),
        ..PermissionRequest::default()
    }
}

/// The lease epoch of a claimed stage job: every job here is claimed once, under epoch 1, as
/// [`Plane::claim`] checks.
fn epoch(_stage: &StageJob) -> u64 {
    1
}

fn prefix(text: &str) -> ShellMatcher {
    ShellMatcher::parse(text, false).expect("a prefix")
}

/// A plane with one plan job on issue 1, its item pinned with a policy of the plan and implement
/// agents under `denies`, the job claimed.
async fn one_job(denies: &[&str]) -> (Plane, StageJob, i64) {
    let plane = setup().await;
    let (_, item) = plane.stage_job(1, PLAN).await;
    pin_policy(&plane.admin, item, &policy(&[PLAN, IMPLEMENT], denies)).await;
    let stage = plane.claim_one().await;
    (plane, stage, item)
}

fn item_id(key: i64) -> WorkItemId {
    WorkItemId(key.to_string())
}

#[tokio::test]
async fn an_allow_becomes_a_rule_for_the_item_and_agent() {
    let (plane, stage, item) = one_job(&[]).await;
    let exact = plane.opens(&request(&stage, &["git", "status"])).await;
    let answered = plane.answer(&exact, PersonAnswer::Allow).await;
    let glob = PermissionRequest {
        command: Some(permission_request::Command::Commands(ShellCommands {
            commands: vec![ShellCommand {
                argv: vec!["ls".into(), "*.rs".into()],
                unquoted_glob: true,
                ..ShellCommand::default()
            }],
        })),
        suggestion: None,
        ..request(&stage, &["ls", "*.rs"])
    };
    let raw = plane.opens(&glob).await;
    plane.answer(&raw, PersonAnswer::Allow).await;

    let rows = plane
        .admin
        .query(
            "SELECT rule_id, work_item_id, agent, capability, kind, matcher, digest, effect, \
             interaction_id, login FROM mintswarm.item_permission_rules ORDER BY created_at",
            &[],
        )
        .await
        .expect("the test database answers");
    assert_eq!(rows.len(), 2);
    let id: Uuid = rows[0].get(0);
    assert_eq!(id, answered.rule_id);
    for row in &rows {
        assert_eq!(row.get::<_, i64>(1), item);
        assert_eq!(row.get::<_, String>(2), PLAN);
        assert_eq!(row.get::<_, String>(3), "shell");
        assert_eq!(row.get::<_, String>(7), "allow");
        assert_eq!(row.get::<_, Option<String>>(9).as_deref(), Some("ann"));
    }
    assert_eq!(rows[0].get::<_, String>(4), "exact");
    assert_eq!(
        rows[0].get::<_, Option<String>>(5).as_deref(),
        Some("git status")
    );
    assert_eq!(rows[0].get::<_, Option<String>>(6), None);
    assert_eq!(
        rows[0].get::<_, Uuid>(8).to_string(),
        exact.0,
        "the rule names the interaction it answered"
    );
    assert_eq!(rows[1].get::<_, String>(4), "raw");
    assert_eq!(rows[1].get::<_, Option<String>>(5), None);
    assert_eq!(
        rows[1].get::<_, Option<String>>(6),
        Some(sha256_hex(b"ls *.rs"))
    );
    let (outcome, answer) = plane.outcome(&exact).await.expect("the interaction ended");
    assert_eq!(outcome.as_deref(), Some("allow"));
    assert_eq!(answer["decision"], "allow");
    assert_eq!(answer["rule"]["kind"], "exact");
}

#[tokio::test]
async fn a_reject_stores_its_message_and_answers_with_it() {
    let (plane, stage, _) = one_job(&[]).await;
    let asked = plane.opens(&request(&stage, &["git", "log"])).await;
    let message = "use the corpus".to_owned();
    plane
        .answer(
            &asked,
            PersonAnswer::Reject {
                message: Some(message.clone()),
            },
        )
        .await;
    let row = plane
        .admin
        .query_one(
            "SELECT kind, effect, message FROM mintswarm.item_permission_rules",
            &[],
        )
        .await
        .expect("the test database answers");
    assert_eq!(row.get::<_, String>(0), "exact");
    assert_eq!(row.get::<_, String>(1), "deny");
    assert_eq!(row.get::<_, Option<String>>(2), Some(message.clone()));

    let answer = plane.answered(&request(&stage, &["git", "log"])).await;
    assert_eq!(answer.decision(), PermissionDecision::Reject);
    assert_eq!(answer.message, Some(message.clone()));
    let rule = answer.rule.expect("the rule");
    assert_eq!(rule.effect(), ItemRuleEffect::Deny);
    assert_eq!(rule.kind(), ItemRuleKind::Exact);
    assert_eq!(rule.message, Some(message));
    assert_eq!(
        rule.target,
        Some(item_rule::Target::Matcher("git log".into()))
    );
}

#[tokio::test]
async fn a_refused_narrowing_writes_nothing() {
    let (plane, stage, _) = one_job(&[]).await;
    let asked = plane.opens(&request(&stage, &["git", "status"])).await;
    let before = plane.interactions().await;
    let outcome = plane
        .rules
        .answer(
            &asked,
            &PersonAnswer::AllowSimilar {
                prefix: prefix("git log"),
            },
            &ann(),
            None,
        )
        .await
        .expect("the store answers");
    assert_eq!(
        outcome,
        AnswerOutcome::Refused(AnswerRefused::Rule(AnswerRefusal::Narrowing(
            NarrowRefusal::NotCovered
        )))
    );
    assert_eq!(plane.rule_rows().await, 0);
    assert_eq!(plane.interactions().await, before);
    assert_eq!(plane.outcome(&asked).await, None);
}

#[tokio::test]
async fn a_rule_added_since_the_assignment_answers_at_once() {
    let (plane, stage, _) = one_job(&[]).await;
    let suggested = PermissionRequest {
        suggestion: Some("git".into()),
        ..request(&stage, &["git", "status"])
    };
    let asked = plane.opens(&suggested).await;
    plane
        .answer(
            &asked,
            PersonAnswer::AllowSimilar {
                prefix: prefix("git"),
            },
        )
        .await;
    let before = plane.interactions().await;
    let answer = plane.answered(&request(&stage, &["git", "diff"])).await;
    assert_eq!(answer.decision(), PermissionDecision::AllowSimilar);
    assert_eq!(answer.message, None);
    let rule = answer.rule.expect("the rule");
    assert_eq!(rule.kind(), ItemRuleKind::Prefix);
    assert_eq!(rule.effect(), ItemRuleEffect::Allow);
    assert_eq!(plane.interactions().await, before, "no interaction opened");
}

#[tokio::test]
async fn a_rule_older_than_the_assignment_opens_a_job() {
    let (plane, first, _) = one_job(&[]).await;
    let asked = plane.opens(&request(&first, &["git", "status"])).await;
    plane.answer(&asked, PersonAnswer::Allow).await;
    plane.stage_job(1, PLAN).await;
    let second = plane.claim_one().await;
    assert_eq!(
        second.item_rules.len(),
        1,
        "the assignment carries the rule"
    );
    let before = plane.interactions().await;
    plane.opens(&request(&second, &["git", "status"])).await;
    let after = plane.interactions().await;
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));
}

#[tokio::test]
async fn an_older_equal_rule_hides_the_newer() {
    let (plane, first, _) = one_job(&[]).await;
    let asked = plane.opens(&request(&first, &["git", "status"])).await;
    plane.answer(&asked, PersonAnswer::Allow).await;
    plane.stage_job(1, PLAN).await;
    let second = plane.claim_one().await;
    let again = plane.opens(&request(&second, &["git", "status"])).await;
    plane.answer(&again, PersonAnswer::Allow).await;
    assert_eq!(plane.rule_rows().await, 2, "two equal rules");
    let before = plane.interactions().await;
    plane.opens(&request(&second, &["git", "status"])).await;
    assert_eq!(plane.interactions().await.0, before.0 + 1);
}

#[tokio::test]
async fn another_agents_rule_never_answers() {
    let plane = setup().await;
    let (_, item) = plane.stage_job(1, PLAN).await;
    plane.stage_job(1, IMPLEMENT).await;
    pin_policy(&plane.admin, item, &policy(&[PLAN, IMPLEMENT], &[])).await;
    let claimed = plane.claim().await;
    let by = |agent: &str| {
        claimed
            .iter()
            .find(|stage| stage.stage == agent)
            .expect("a job of the agent")
            .clone()
    };
    let (plan, implement) = (by(PLAN), by(IMPLEMENT));
    let asked = plane.opens(&request(&plan, &["git", "status"])).await;
    plane.answer(&asked, PersonAnswer::Allow).await;

    plane.opens(&request(&implement, &["git", "status"])).await;
    let refused = plane
        .ask(&request_for(&implement, PLAN, &["git", "status"]))
        .await;
    assert_eq!(
        refused,
        PermissionReply::Refused(PermissionRefusal::WrongAgent)
    );

    plane.stage_job(1, IMPLEMENT).await;
    let next = plane.claim_one().await;
    assert!(next.item_rules.is_empty(), "{:?}", next.item_rules);
}

#[tokio::test]
async fn a_request_for_another_job_is_refused() {
    let (plane, stage, _) = one_job(&[]).await;
    let before = plane.interactions().await;
    let wrong = PermissionRequest {
        job_id: "999999".into(),
        ..request(&stage, &["git", "status"])
    };
    assert_eq!(
        plane.ask(&wrong).await,
        PermissionReply::Refused(PermissionRefusal::WrongJob)
    );
    let stale = PermissionRequest {
        lease_epoch: 7,
        ..request(&stage, &["git", "status"])
    };
    assert_eq!(
        plane.ask(&stale).await,
        PermissionReply::Refused(PermissionRefusal::Stale)
    );
    assert_eq!(plane.interactions().await, before);
}

#[tokio::test]
async fn a_repeated_request_finds_its_interaction() {
    let (plane, stage, _) = one_job(&[]).await;
    let asked = request(&stage, &["git", "status"]);
    let first = plane.opens(&asked).await;
    let before = plane.interactions().await;
    assert_eq!(plane.opens(&asked).await, first);
    assert_eq!(plane.interactions().await, before);
}

#[tokio::test]
async fn stage_jobs_carry_the_policy_and_the_agents_rules() {
    let plane = setup().await;
    let (_, item) = plane.stage_job(1, PLAN).await;
    plane.stage_job(1, IMPLEMENT).await;
    let sha256 = pin_policy(&plane.admin, item, &policy(&[PLAN, IMPLEMENT], &[])).await;
    let claimed = plane.claim().await;
    let plan = claimed
        .iter()
        .find(|s| s.stage == PLAN)
        .expect("plan")
        .clone();
    let implement = claimed
        .iter()
        .find(|s| s.stage == IMPLEMENT)
        .expect("implement")
        .clone();
    for (stage, argv, answer) in [
        (&plan, ["git", "status"], PersonAnswer::Allow),
        (
            &plan,
            ["git", "log"],
            PersonAnswer::Reject { message: None },
        ),
        (&plan, ["git", "diff"], PersonAnswer::Allow),
        (&implement, ["git", "show"], PersonAnswer::Allow),
    ] {
        let asked = plane.opens(&request(stage, &argv)).await;
        plane.answer(&asked, answer).await;
    }
    let diff = plane
        .rules
        .rules(&item_id(item), PLAN)
        .await
        .expect("the store answers")
        .into_iter()
        .find(|stored| {
            stored.rule.target
                == ItemRuleTarget::Matcher(ShellMatcher::parse("git diff", true).expect("exact"))
        })
        .expect("the diff rule");
    assert!(plane.rules.revoke(&diff.id, &ann()).await.expect("revokes"));

    plane.stage_job(1, PLAN).await;
    let next = plane.claim_one().await;
    assert_eq!(next.policy_sha256, sha256);
    let targets: Vec<_> = next
        .item_rules
        .iter()
        .map(|rule| (rule.target.clone(), rule.effect()))
        .collect();
    assert_eq!(
        targets,
        [
            (
                Some(item_rule::Target::Matcher("git status".into())),
                ItemRuleEffect::Allow
            ),
            (
                Some(item_rule::Target::Matcher("git log".into())),
                ItemRuleEffect::Deny
            ),
        ]
    );
}

#[tokio::test]
async fn a_claimed_stage_job_carries_its_projects_sources() {
    let plane = setup().await;
    let (_, item) = plane.stage_job(1, PLAN).await;
    let sha256 = pin_policy(&plane.admin, item, &policy(&[PLAN], &[])).await;
    let stage = plane.claim_one().await;
    assert_eq!(stage.policy_sha256, sha256);
    assert_eq!(stage.sources, Some(SourceRefs::from(&upstream())));
    assert_eq!(
        stage
            .source_refs()
            .expect("the sources pass the receive check"),
        upstream()
    );
}

#[tokio::test]
async fn an_item_without_a_policy_fails_the_take() {
    let plane = setup().await;
    let (job, _) = plane.stage_job(1, PLAN).await;
    assert!(plane.claim().await.is_empty());
    assert_eq!(
        *plane.reports.lock().expect("unpoisoned"),
        [format!("no policy {}", job.0)]
    );
    let key: i64 = job.0.parse().expect("a decimal id");
    let status: String = plane
        .admin
        .query_one("SELECT status FROM mintswarm.jobs WHERE id = $1", &[&key])
        .await
        .expect("the test database answers")
        .get(0);
    assert_ne!(status, "JOB_STATUS_LEASED", "the attempt failed");
}

/// A stored rule that does not read fails only its own job's attempt: a job of another item taken
/// in the same claim is still assigned.
#[tokio::test]
async fn an_unreadable_rule_fails_only_its_job() {
    let (plane, stage, _) = one_job(&[]).await;
    let asked = plane.opens(&request(&stage, &["git", "status"])).await;
    let answered = plane.answer(&asked, PersonAnswer::Allow).await;
    plane
        .admin
        .execute(
            "UPDATE mintswarm.item_permission_rules SET matcher = 'git $(x)' WHERE rule_id = $1",
            &[&answered.rule_id],
        )
        .await
        .expect("the test database answers");
    let (broken, _) = plane.stage_job(1, PLAN).await;
    let (_, other) = plane.stage_job(2, PLAN).await;
    pin_policy(&plane.admin, other, &policy(&[PLAN], &[])).await;

    let claimed = plane.claim().await;
    assert_eq!(claimed.len(), 1, "{claimed:?}");
    assert_eq!(claimed[0].issue, 2);
    assert_eq!(
        *plane.reports.lock().expect("unpoisoned"),
        [format!("unread {}", broken.0)]
    );
    let key: i64 = broken.0.parse().expect("a decimal id");
    let status: String = plane
        .admin
        .query_one("SELECT status FROM mintswarm.jobs WHERE id = $1", &[&key])
        .await
        .expect("the test database answers")
        .get(0);
    assert_ne!(status, "JOB_STATUS_LEASED", "the attempt failed");
}

#[tokio::test]
async fn get_blob_serves_only_the_pinned_policy() {
    let (plane, stage, _) = one_job(&[]).await;
    let (_, other) = plane.stage_job(2, PLAN).await;
    let other_policy = policy(&[PLAN], &["git push"]);
    let other_sha = pin_policy(&plane.admin, other, &other_policy).await;
    let pinned = stage.policy_sha256.clone();
    let get = |sha256: &str| GetBlobRequest {
        sha256: sha256.to_owned(),
        attempt_id: stage.attempt_id.clone(),
        lease_epoch: epoch(&stage),
        purpose: BlobPurpose::Policy.into(),
    };
    let served = plane
        .link
        .get_blob(&runner(), &get(&pinned))
        .await
        .expect("the download is answered");
    let BlobGot::Served { header, bytes } = served else {
        panic!("the policy is served: {served:?}");
    };
    assert_eq!(header.sha256, pinned);
    assert_eq!(header.size, bytes.len() as u64);
    assert_eq!(header.media_type, "application/json");
    assert_eq!(sha256_hex(&bytes), pinned);

    let refused = |reason| BlobGot::Refused(reason);
    let cases = [
        (
            runner(),
            get(&other_sha),
            refused(BlobGetRefusal::NotPinned),
        ),
        (
            runner(),
            get(&"e".repeat(64)),
            refused(BlobGetRefusal::NotPinned),
        ),
        (
            runner(),
            GetBlobRequest {
                lease_epoch: 9,
                ..get(&pinned)
            },
            refused(BlobGetRefusal::Stale),
        ),
        (
            RunnerId(OTHER_RUNNER.to_owned()),
            get(&pinned),
            refused(BlobGetRefusal::Stale),
        ),
        (
            runner(),
            GetBlobRequest {
                purpose: BlobPurpose::Checkpoint.into(),
                ..get(&pinned)
            },
            refused(BlobGetRefusal::Purpose),
        ),
    ];
    for (asker, request, expected) in cases {
        let got = plane
            .link
            .get_blob(&asker, &request)
            .await
            .expect("the download is answered");
        assert_eq!(got, expected, "{request:?}");
    }
}

#[tokio::test]
async fn clearing_the_pins_ends_the_rules() {
    let (plane, stage, item) = one_job(&[]).await;
    let asked = plane.opens(&request(&stage, &["git", "status"])).await;
    plane.answer(&asked, PersonAnswer::Allow).await;
    let pins = PgPins::new(plane.queue.clone());
    assert!(pins.clear(&item_id(item)).await.expect("the pins clear"));
    assert_eq!(plane.rule_rows().await, 0);
    pin_policy(&plane.admin, item, &policy(&[PLAN, IMPLEMENT], &[])).await;
    assert!(
        plane
            .rules
            .rules(&item_id(item), PLAN)
            .await
            .expect("the store answers")
            .is_empty()
    );
    plane.stage_job(1, PLAN).await;
    let next = plane.claim_one().await;
    assert!(next.item_rules.is_empty());
    plane.opens(&request(&next, &["git", "status"])).await;
    plane.opens(&request(&stage, &["git", "status"])).await;
}

#[tokio::test]
async fn end_item_ends_the_rules() {
    let (plane, stage, item) = one_job(&[]).await;
    let asked = plane.opens(&request(&stage, &["git", "status"])).await;
    plane.answer(&asked, PersonAnswer::Allow).await;
    assert_eq!(plane.rules.end_item(&item_id(item)).await.expect("ends"), 1);
    assert_eq!(plane.rule_rows().await, 0);
    plane.opens(&request(&stage, &["git", "status"])).await;
}

#[tokio::test]
async fn a_revoked_rule_stops_at_once() {
    let (plane, stage, item) = one_job(&[]).await;
    let asked = plane.opens(&request(&stage, &["git", "status"])).await;
    let answered = plane.answer(&asked, PersonAnswer::Allow).await;
    plane.answered(&request(&stage, &["git", "status"])).await;
    assert!(
        plane
            .rules
            .revoke(&answered.rule_id, &ann())
            .await
            .expect("revokes")
    );
    plane.opens(&request(&stage, &["git", "status"])).await;
    assert!(
        !plane
            .rules
            .revoke(&answered.rule_id, &ann())
            .await
            .expect("answers")
    );
    let login: Option<String> = plane
        .admin
        .query_one(
            "SELECT revoked_login FROM mintswarm.item_permission_rules WHERE rule_id = $1",
            &[&answered.rule_id],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(login.as_deref(), Some("ann"));
    plane.stage_job(1, PLAN).await;
    let next = plane.claim_one().await;
    assert!(next.item_rules.is_empty());
    assert!(
        plane
            .rules
            .rules(&item_id(item), PLAN)
            .await
            .expect("the store answers")
            .is_empty()
    );
}

#[tokio::test]
async fn redacted_text_never_matches() {
    let (plane, stage, _) = one_job(&[]).await;
    let text = "curl -H [redacted] x";
    let first = redacted(&stage, text, "one");
    let second = redacted(&stage, text, "two");
    let asked = plane.opens(&first).await;
    let other = plane.opens(&second).await;
    let answered = plane.answer(&asked, PersonAnswer::Allow).await;
    assert!(answered.ended.is_empty(), "{:?}", answered.ended);
    assert_eq!(
        answered.rule.target,
        ItemRuleTarget::Raw(
            mintswarm_domain::permissions::CommandDigest::parse(&sha256_hex(b"one"))
                .expect("a digest")
        )
    );
    assert_eq!(plane.outcome(&other).await, None, "the other stays open");
    plane.opens(&redacted(&stage, text, "two")).await;
    let answer = plane.answered(&redacted(&stage, text, "one")).await;
    assert_eq!(answer.decision(), PermissionDecision::Allow);
}

#[tokio::test]
async fn item_permission_rules_columns() {
    let plane = setup().await;
    let columns: Vec<String> = plane
        .admin
        .query(
            "SELECT column_name FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = 'item_permission_rules' \
             ORDER BY ordinal_position",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        columns,
        [
            "rule_id",
            "work_item_id",
            "agent",
            "capability",
            "kind",
            "matcher",
            "digest",
            "effect",
            "message",
            "interaction_id",
            "identity",
            "login",
            "created_at",
            "revoked_at",
            "revoked_login",
        ]
    );
}

/// Three open requests besides the answered one: the same agent's matching one, the same agent's
/// other command, and another agent's matching one.
async fn four_open() -> (Plane, [InteractionId; 4]) {
    let plane = setup().await;
    let (_, item) = plane.stage_job(1, PLAN).await;
    plane.stage_job(1, IMPLEMENT).await;
    pin_policy(&plane.admin, item, &policy(&[PLAN, IMPLEMENT], &[])).await;
    let claimed = plane.claim().await;
    let plan = claimed
        .iter()
        .find(|s| s.stage == PLAN)
        .expect("plan")
        .clone();
    let implement = claimed
        .iter()
        .find(|s| s.stage == IMPLEMENT)
        .expect("implement")
        .clone();
    let answered = plane.opens(&request(&plan, &["git", "status"])).await;
    let matching = plane.opens(&request(&plan, &["git", "status"])).await;
    let other_command = plane.opens(&request(&plan, &["git", "log"])).await;
    let other_agent = plane.opens(&request(&implement, &["git", "status"])).await;
    (plane, [answered, matching, other_command, other_agent])
}

#[tokio::test]
async fn an_answer_ends_matching_open_requests() {
    let (plane, [answered, matching, other_command, other_agent]) = four_open().await;
    let message = "not now".to_owned();
    let rule = plane
        .answer(
            &answered,
            PersonAnswer::Reject {
                message: Some(message.clone()),
            },
        )
        .await;
    assert_eq!(rule.ended, std::slice::from_ref(&matching));
    assert_eq!(rule.rule.effect, Effect::Deny);
    let first = plane.outcome(&answered).await.expect("answered");
    let second = plane.outcome(&matching).await.expect("ended");
    assert_eq!(first, second, "the same outcome and answer");
    assert_eq!(first.0.as_deref(), Some("reject"));
    assert_eq!(first.1["message"], message.as_str());
    assert_eq!(plane.outcome(&other_command).await, None);
    assert_eq!(plane.outcome(&other_agent).await, None);

    let times: Vec<SystemTime> = plane
        .admin
        .query(
            "SELECT at FROM mintswarm.interaction_outcomes \
             UNION ALL SELECT created_at FROM mintswarm.item_permission_rules",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(times.len(), 3);
    assert!(times.iter().all(|at| *at == times[0]), "{times:?}");
}

#[tokio::test]
async fn a_failed_answer_ends_nothing() {
    let (plane, ids) = four_open().await;
    let outcome = plane
        .rules
        .answer(
            &ids[0],
            &PersonAnswer::AllowSimilar {
                prefix: prefix("git log"),
            },
            &ann(),
            None,
        )
        .await
        .expect("the store answers");
    assert!(matches!(outcome, AnswerOutcome::Refused(_)), "{outcome:?}");
    assert_eq!(plane.rule_rows().await, 0);
    for id in &ids {
        assert_eq!(plane.outcome(id).await, None);
    }
}

#[tokio::test]
async fn a_revoked_runner_opens_nothing() {
    let (plane, stage, _) = one_job(&[]).await;
    PgRegistry::new(plane.queue.pool().clone())
        .revoke_runner(&runner())
        .await
        .expect("the runner is revoked");
    let before = plane.interactions().await;
    let refused = plane
        .link
        .permission_request(&runner(), &request(&stage, &["git", "status"]))
        .await;
    assert!(
        matches!(refused, Err(RunnerLinkError::Revoked(_))),
        "{refused:?}"
    );
    let blob = plane
        .link
        .get_blob(
            &runner(),
            &GetBlobRequest {
                sha256: stage.policy_sha256.clone(),
                attempt_id: stage.attempt_id.clone(),
                lease_epoch: epoch(&stage),
                purpose: BlobPurpose::Policy.into(),
            },
        )
        .await;
    assert!(matches!(blob, Err(RunnerLinkError::Revoked(_))), "{blob:?}");
    assert_eq!(plane.interactions().await, before);
}

/// A second project, which holds no interaction.
const OTHER: &str = "q";

impl Plane {
    /// The digest a surface serves of the subject of `interaction`.
    async fn served_digest(&self, interaction: &InteractionId) -> String {
        let id = Uuid::parse_str(&interaction.0).expect("a UUID");
        let subject: String = self
            .admin
            .query_one(
                "SELECT subject::text FROM mintswarm.interactions WHERE interaction_id = $1",
                &[&id],
            )
            .await
            .expect("the test database answers")
            .get(0);
        let subject = serde_json::from_str(&subject).expect("a stored subject is JSON");
        served_sha256(&subject, Joined::Nothing)
    }

    /// Allows `interaction` through `AnswerPermission` under `project` with `subject_sha256`,
    /// and gives the refusal's code and reason, or `None` when it was accepted.
    async fn allow_served(
        &self,
        project: &str,
        interaction: &InteractionId,
        subject_sha256: &str,
    ) -> Option<(tonic::Code, String)> {
        use tonic_types::StatusExt;
        let service = AttentionService::new(self.queue.clone(), ProjectAdmission::default());
        let mut request =
            tonic::Request::new(mintswarm_proto::control::v1::AnswerPermissionRequest {
                project: project.to_owned(),
                interaction: interaction.0.clone(),
                subject_sha256: subject_sha256.to_owned(),
                session: Uuid::now_v7().to_string(),
                request_id: Uuid::now_v7().to_string(),
                decision: PermissionDecision::Allow as i32,
                message: None,
                prefix: Vec::new(),
            });
        request
            .metadata_mut()
            .insert("x-mintswarm-client", "ui".parse().expect("a value"));
        match service.answer_permission(request).await {
            Ok(_) => None,
            Err(status) => Some((
                status.code(),
                status
                    .get_details_error_info()
                    .map(|info| info.reason)
                    .unwrap_or_default(),
            )),
        }
    }

    async fn actions(&self) -> i64 {
        self.admin
            .query_one("SELECT count(*) FROM mintswarm.actions", &[])
            .await
            .expect("the test database answers")
            .get(0)
    }
}

#[tokio::test]
async fn a_stale_subject_digest_writes_no_rule_and_leaves_the_request_open() {
    let (plane, stage, _) = one_job(&[]).await;
    let interaction = plane.opens(&request(&stage, &["git", "status"])).await;
    let served = plane.served_digest(&interaction).await;
    assert_eq!(
        plane
            .allow_served(PROJECT, &interaction, &"0".repeat(64))
            .await,
        Some((tonic::Code::Aborted, "STALE_SUBJECT".to_owned()))
    );
    assert_eq!(plane.rule_rows().await, 0);
    assert_eq!(plane.outcome(&interaction).await, None);
    assert_eq!(plane.actions().await, 0);
    assert_eq!(
        plane.allow_served(PROJECT, &interaction, &served).await,
        None
    );
    assert_eq!(plane.rule_rows().await, 1);
    assert!(plane.outcome(&interaction).await.is_some());
}

#[tokio::test]
async fn another_projects_request_is_not_found_whether_open_or_ended() {
    let (plane, stage, _) = one_job(&[]).await;
    plane
        .admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&OTHER],
        )
        .await
        .expect("the test database answers");
    let interaction = plane.opens(&request(&stage, &["git", "status"])).await;
    let served = plane.served_digest(&interaction).await;
    let not_found = Some((tonic::Code::NotFound, "INTERACTION_NOT_FOUND".to_owned()));
    assert_eq!(
        plane.allow_served(OTHER, &interaction, &served).await,
        not_found
    );
    assert_eq!(plane.rule_rows().await, 0);
    assert_eq!(plane.outcome(&interaction).await, None);
    assert_eq!(plane.actions().await, 0);

    plane.answer(&interaction, PersonAnswer::Allow).await;
    let ended = plane.outcome(&interaction).await;
    assert!(ended.is_some());
    assert_eq!(
        plane.allow_served(OTHER, &interaction, &served).await,
        not_found
    );
    assert_eq!(plane.rule_rows().await, 1);
    assert_eq!(plane.outcome(&interaction).await, ended);
    assert_eq!(plane.actions().await, 0);
}
