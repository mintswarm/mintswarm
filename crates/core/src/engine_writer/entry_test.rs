//! The entry write on Postgres, through the harness of `harness_test.rs`: a completed `pin` gives a
//! run of the pipeline its issue selects, with its root frame and first jobs, an escalation, or no
//! run, in the commit that ends the `pin`; a rematch's run takes the definitions and the program
//! of its own pins, the type read afresh, a raised ownership epoch and the rematched run in its
//! lineage, and its first call reads the rematched run's revision; an owned key writes nothing;
//! pins that do not cover their program re-pin the item; and the admitted run's `prepare` is bound
//! to it.

use mintswarm_config::{LocationKind, Trust};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::{Cause, IssueFacts};
use mintswarm_domain::ids::{JobId, RevId, RunnerId};
use mintswarm_domain::tracker::{Issue, IssueType, Issues, LabelSetter, Login, SetBy};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind};
use serde_json::{Value, json};

use super::WriterError;
use super::enter::{EntryWritten, PinEnd};
use super::harness_test::{ISSUE, Script, World, insert, issue, item_job, project};
use crate::pins::{ConfigRow, definitions_digest};
use crate::runs::{self, EndedBy, NewRun, OwnerKey, PgRuns, SubjectKind, TriggerKind};
use crate::testing::tracker::FakeTracker;
use crate::tracker::issue_facts;
use crate::trust_permissions::TrustRule;

/// Two nested issue triggers: `small` on `[mintswarm]` and `large` on `[mintswarm, x]`.
const NESTED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  b:
    impl: { kind: agent, agent: coder }
pipelines:
  small:
    trigger: { issue: { type: Task, labels: [mintswarm] } }
    state: implementing
    calls:
      - call: a
  large:
    trigger: { issue: { type: Task, labels: [mintswarm, x] } }
    state: implementing
    calls:
      - call: b
"#;

/// In `p`, `w` writes a plan and `a` can `rematch`; `q`, which the label `again` selects, first
/// reads `w`'s plan of the run the rematch ended; `r` takes issues of type `Plan`.
const REMATCH: &str = r#"
actions:
  w:
    impl: { kind: agent, agent: coder }
    outputs: { plan: plan }
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
    outcome: { again: [rematch] }
  b:
    impl: { kind: agent, agent: coder }
  need:
    impl: { kind: agent, agent: coder }
    inputs: { plan: plan }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
      - call: a
  q:
    trigger: { issue: { type: Task, labels: [again] } }
    state: implementing
    calls:
      - call: need
        with: { plan: { provided: previous_run, ref: "w:plan" } }
      - call: b
  r:
    trigger: { issue: { type: Plan } }
    state: implementing
    calls:
      - call: b
"#;

/// `a`'s `again` exits the run with the outcome `rematched`: an exit, not a rematch.
const EXIT: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        outcome: { again: [{ exit: rematched }] }
"#;

/// The facts of an issue of type `type_` with `labels`, trusted.
fn facts(type_: &str, labels: &[&str]) -> IssueFacts {
    IssueFacts {
        type_: type_.to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        trusted: true,
    }
}

/// Pin rows that cover the program `definitions` compiles to: its pipeline document, and
/// `settings.yaml`.
fn rows(definitions: &str) -> Vec<ConfigRow> {
    vec![
        ConfigRow {
            location: LocationKind::Definitions,
            document: "pipelines/p.yaml".to_owned(),
            path: RepoPath(b".mintswarm/pipelines/p.yaml".to_vec()),
            commit: RevId("a".repeat(40)),
            sha256: Some(sha256_hex(definitions.as_bytes())),
        },
        settings_row(),
    ]
}

/// The `settings.yaml` row.
fn settings_row() -> ConfigRow {
    ConfigRow {
        location: LocationKind::Settings,
        document: "settings.yaml".to_owned(),
        path: RepoPath(b"settings.yaml".to_vec()),
        commit: RevId("b".repeat(40)),
        sha256: Some(sha256_hex(b"pipeline: {}\n")),
    }
}

/// The ownership key of the work item.
fn item_key() -> OwnerKey {
    OwnerKey {
        project: project(),
        kind: SubjectKind::WorkItem,
        number: ISSUE,
        group: String::new(),
    }
}

/// The item's live `pin`.
async fn live_pin(world: &World) -> mintswarm_proto::job::queue::Job {
    let mut pins = world.live_of(Kind::Job(JobKind::Pin)).await;
    assert_eq!(pins.len(), 1, "one pin is live: {pins:#?}");
    pins.remove(0)
}

/// Leases the item's live `pin` and ends it through the entry write with `facts`; the world's run
/// becomes an admitted run.
async fn enter(world: &mut World, facts: IssueFacts) -> Result<EntryWritten, WriterError> {
    let pin = live_pin(world).await;
    let fence = world.lease(&pin.id).await;
    let written = world
        .writer
        .enter(
            &project(),
            &issue(),
            PinEnd {
                job: pin.id,
                fence,
                usage: json!({}),
            },
            facts,
        )
        .await;
    if let Ok(EntryWritten::Run { run, .. }) = &written {
        world.run = *run;
    }
    if written.is_ok() && world.run != runs::RunId(uuid::Uuid::nil()) {
        world.check().await;
    }
    written
}

/// A world of `definitions` whose item is pinned with covering rows.
async fn pinned(definitions: &str) -> World {
    let world = World::pinned(definitions).await;
    let program = world.program.clone();
    world.store_pins(rows(definitions), Some(&program)).await;
    world
}

/// A world of [`REMATCH`] whose first run, of `p` for `first`, was rematched as `script` drives
/// it, `a` ending `again`. Gives the world, the rematched run and its fence.
async fn rematched(script: Script, first: IssueFacts) -> (World, runs::RunId, runs::RunFence) {
    let mut world = pinned(REMATCH).await;
    let written = enter(&mut world, first)
        .await
        .expect("the entry is written");
    assert!(matches!(written, EntryWritten::Run { .. }), "{written:?}");
    assert_eq!(world.run_row().await.run.pipeline, "p");
    let fence = world.fence().await;
    let script = script.outcome("p/a", "again");
    assert_eq!(world.drive(&script, None).await, None);
    let old = world.run;
    let row = world.run_row().await;
    assert_eq!(row.outcome.as_deref(), Some("rematched"));
    (world, old, fence)
}

/// The stored run `run`.
async fn run_of(world: &World, run: runs::RunId) -> runs::RunRow {
    PgRuns::new(world.queue.clone())
        .run(run)
        .await
        .expect("the run's tables answer")
        .expect("the run is stored")
}

/// The run that job `job` is bound to.
async fn bound_run(world: &World, job: &JobId) -> Option<uuid::Uuid> {
    let key: i64 = job.0.parse().expect("a decimal id");
    world
        .admin
        .query_one(
            "SELECT bound_run FROM mintswarm.jobs WHERE id = $1",
            &[&key],
        )
        .await
        .expect("the job is stored")
        .get(0)
}

/// The run an interaction record names and the cause in its subject, for the job `job`.
async fn record_of(world: &World, job: &JobId) -> (Option<uuid::Uuid>, Option<Cause>) {
    let key: i64 = job.0.parse().expect("a decimal id");
    let row = world
        .admin
        .query_one(
            "SELECT run_id, subject::text FROM mintswarm.interactions WHERE job_id = $1",
            &[&key],
        )
        .await
        .expect("the job has a record");
    let subject: Value =
        serde_json::from_str(&row.get::<_, String>(1)).expect("the subject is JSON");
    let cause = super::convert::engine_cause(&subject).expect("the cause reads");
    (row.get(0), cause)
}

/// Checks that the escalation `job` blocks the item's `prepare` and `release` by `interaction`
/// edges, and that its record names no run and holds `cause`.
async fn check_escalation(world: &World, job: &JobId, cause: &Cause) {
    let item = world.item().await;
    for blocked in [&item.prepare, &item.release] {
        let blocked = blocked
            .as_ref()
            .expect("the item keeps its prepare and release");
        assert!(
            item.edges.iter().any(|edge| edge.blocked == *blocked
                && edge.blocker == *job
                && edge.reason == BlockReason::Interaction),
            "the escalation blocks {blocked:?}: {:#?}",
            item.edges
        );
    }
    let (run, stored) = record_of(world, job).await;
    assert_eq!(run, None, "the record names no run");
    assert_eq!(stored.as_ref(), Some(cause));
}

/// Stores a resource of the work item that the run `run` created, as one of its calls makes it.
async fn item_resource(world: &World, run: runs::RunId) {
    world
        .admin
        .execute(
            "INSERT INTO mintswarm.run_resources \
             (resource_id, project_id, issue, run_id, effect, resource, owner_kind, created_at) \
             VALUES ($1, $2, $3, $4, 'label', '{\"label\": \"l\"}', 'work_item', now())",
            &[
                &uuid::Uuid::now_v7(),
                &project().0,
                &i64::try_from(ISSUE).expect("an issue"),
                &run.0,
            ],
        )
        .await
        .expect("the resource is stored");
}

/// The owner of the item's one resource: its kind and its interaction job.
async fn resource_owner(world: &World) -> (String, Option<i64>) {
    let row = world
        .admin
        .query_one(
            "SELECT owner_kind, owner_interaction FROM mintswarm.run_resources",
            &[],
        )
        .await
        .expect("the item has one resource");
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn nested_triggers_admit_the_larger_label_set() {
    let mut world = pinned(NESTED).await;
    let pin = live_pin(&world).await.id;
    let written = enter(&mut world, facts("Task", &["mintswarm", "x"]))
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, frames, jobs } = written else {
        panic!("a run starts: {written:?}");
    };
    assert_eq!(world.count("pipeline_runs", "status = 'active'").await, 1);
    let row = run_of(&world, run).await;
    assert_eq!(row.run.pipeline, "large");
    assert_eq!(row.run.trigger_kind, TriggerKind::Issue);
    assert_eq!(
        row.run.trigger_subject,
        json!({ "type": "Task", "labels": ["mintswarm", "x"], "trusted": true })
    );
    assert_eq!(
        row.run.definitions_digest,
        definitions_digest(&rows(NESTED))
    );
    assert_eq!(row.run.program_sha256, world.program.sha256());
    assert_eq!(row.run.lineage, Vec::new());
    let stored = PgRuns::new(world.queue.clone())
        .frames(run)
        .await
        .expect("the frames read");
    assert_eq!(stored.len(), 1, "the root frame");
    assert_eq!(frames, vec![stored[0].id]);
    assert_eq!(stored[0].call_path, "large");
    assert_eq!(stored[0].parent, None);
    let first = world
        .live_path("large/b")
        .await
        .expect("the first call is stored");
    assert!(jobs.contains(&first.id), "{jobs:?}");
    assert!(world.live_path("small/a").await.is_none());
    assert!(world.job(&pin).await.is_none(), "the pin is gone");
    assert!(world.live_of(Kind::Job(JobKind::Pin)).await.is_empty());
}

#[tokio::test]
async fn the_admitted_runs_prepare_is_bound_to_it() {
    let mut world = pinned(NESTED).await;
    let prepare = world.item().await.prepare.expect("the item has a prepare");
    assert_eq!(bound_run(&world, &prepare).await, None);
    let written = enter(&mut world, facts("Task", &["mintswarm"]))
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, .. } = written else {
        panic!("a run starts: {written:?}");
    };
    assert_eq!(world.item().await.prepare, Some(prepare.clone()));
    assert_eq!(bound_run(&world, &prepare).await, Some(run.0));
}

#[tokio::test]
async fn no_match_leaves_no_run_job_or_item() {
    let mut world = pinned(NESTED).await;
    let written = enter(&mut world, facts("Plan", &["mintswarm"]))
        .await
        .expect("the entry is written");
    assert_eq!(written, EntryWritten::NoRun);
    assert_eq!(world.count("pipeline_runs", "true").await, 0);
    assert_eq!(world.count("jobs", "true").await, 0);
    assert_eq!(world.count("work_items", "true").await, 0);
}

#[tokio::test]
async fn an_owned_key_writes_nothing_and_keeps_the_pin() {
    let world = pinned(NESTED).await;
    PgRuns::new(world.queue.clone())
        .admit(
            &NewRun {
                project: project(),
                issue: issue(),
                pipeline: "other".to_owned(),
                definitions_digest: "0".repeat(64),
                program_sha256: "0".repeat(64),
                trigger_kind: TriggerKind::Issue,
                trigger_subject: json!({}),
                lineage: Vec::new(),
                origin: None,
                home_runner: Some(RunnerId("elsewhere".to_owned())),
            },
            &item_key(),
            None,
        )
        .await
        .expect("the run's tables answer")
        .expect("the other run owns the key");
    let pin = live_pin(&world).await;
    let fence = world.lease(&pin.id).await;
    let before = world.dump().await;
    let refused = world
        .writer
        .enter(
            &project(),
            &issue(),
            PinEnd {
                job: pin.id.clone(),
                fence,
                usage: json!({}),
            },
            facts("Task", &["mintswarm"]),
        )
        .await;
    assert!(matches!(refused, Err(WriterError::Owned)), "{refused:?}");
    assert_eq!(
        world.dump().await,
        before,
        "the pin, the pins and the runs stay"
    );
    assert!(world.job(&pin.id).await.is_some());
}

#[tokio::test]
async fn rematch_pins_the_newer_definitions() {
    let (mut world, old, _) = rematched(Script::default(), facts("Task", &[])).await;
    let older = run_of(&world, old).await;
    let newer = REMATCH.replace(
        "actions:\n",
        "actions:\n  c:\n    impl: { kind: agent, agent: coder }\n",
    );
    let program = super::resolve_test::program(&newer);
    assert_ne!(program.sha256(), older.run.program_sha256);
    world.store_pins(rows(&newer), Some(&program)).await;
    world.program = program.clone();
    let written = enter(&mut world, facts("Task", &["again"]))
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, .. } = written else {
        panic!("a run starts: {written:?}");
    };
    let row = run_of(&world, run).await;
    assert_eq!(row.run.pipeline, "q");
    assert_eq!(
        row.run.definitions_digest,
        definitions_digest(&rows(&newer))
    );
    assert_ne!(row.run.definitions_digest, older.run.definitions_digest);
    assert_eq!(row.run.program_sha256, program.sha256());
}

#[tokio::test]
async fn rematch_matches_the_type_read_afresh() {
    let tracker = FakeTracker::new(Login("bot[bot]".to_owned()));
    tracker.add_issue(Issue {
        number: issue(),
        title: "An issue".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        state_reason: None,
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: Some("Task".to_owned()),
        author: Login("ann".to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/o/a/issues/{ISSUE}"),
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    tracker.put_label_setter(
        &issue(),
        "mintswarm",
        SetBy::Known(LabelSetter {
            login: Login("zed".to_owned()),
            bot: false,
        }),
    );
    let trust: TrustRule = Trust {
        labels: vec!["mintswarm".to_owned()],
        authors: vec![Login("zed".to_owned())],
        own: Vec::new(),
    }
    .into();
    let first = issue_facts(&tracker, &trust, issue())
        .await
        .expect("the issue reads");
    assert_eq!(first.type_, "Task");
    assert!(first.trusted);
    let (mut world, _, _) = rematched(Script::default(), first).await;
    world
        .admin
        .execute(
            "INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, kind, issue_type, row_version) \
             VALUES ($1, 'o/a', $2, 'full', 'open', 'implementation', 'Task', 1)",
            &[&project().0, &i64::try_from(ISSUE).expect("an issue")],
        )
        .await
        .expect("the stored row is written");
    tracker
        .set_issue_type(issue(), IssueType::Plan)
        .await
        .expect("the issue is retyped");
    let program = world.program.clone();
    world.store_pins(rows(REMATCH), Some(&program)).await;
    let afresh = issue_facts(&tracker, &trust, issue())
        .await
        .expect("the issue reads");
    let written = enter(&mut world, afresh)
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, .. } = written else {
        panic!("a run starts: {written:?}");
    };
    assert_eq!(run_of(&world, run).await.run.pipeline, "r");
    let stored: String = world
        .admin
        .query_one(
            "SELECT issue_type FROM mintswarm.item_dag_nodes WHERE issue = $1",
            &[&i64::try_from(ISSUE).expect("an issue")],
        )
        .await
        .expect("the stored row is there")
        .get(0);
    assert_eq!(stored, "Task", "the stored row still holds the old type");
}

#[tokio::test]
async fn rematch_raises_the_epoch_and_extends_the_lineage() {
    let (mut world, old, old_fence) = rematched(Script::default(), facts("Task", &[])).await;
    assert_eq!(old_fence.epoch.0, 1);
    let program = world.program.clone();
    world.store_pins(rows(REMATCH), Some(&program)).await;
    let written = enter(&mut world, facts("Task", &["again"]))
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, .. } = written else {
        panic!("a run starts: {written:?}");
    };
    let fence = world.fence().await;
    assert_eq!(fence.run, run);
    assert_eq!(fence.epoch.0, 2);
    assert_eq!(run_of(&world, run).await.run.lineage, vec![old]);
    let older = run_of(&world, old).await;
    assert_eq!(older.outcome.as_deref(), Some("rematched"));
    assert_eq!(older.ended_by, Some(EndedBy::Engine));
}

#[tokio::test]
async fn lineage_match_escalates_without_a_run() {
    let (mut world, old, _) = rematched(Script::default(), facts("Task", &[])).await;
    item_resource(&world, old).await;
    assert_eq!(resource_owner(&world).await, ("work_item".to_owned(), None));
    let program = world.program.clone();
    world.store_pins(rows(REMATCH), Some(&program)).await;
    let written = enter(&mut world, facts("Task", &[]))
        .await
        .expect("the entry is written");
    let EntryWritten::Escalation { job } = written else {
        panic!("an escalation: {written:?}");
    };
    assert_eq!(world.count("pipeline_runs", "true").await, 1, "no new run");
    let cause = Cause::Lineage {
        pipeline: mintswarm_domain::pipeline::Name::parse("p").expect("a name"),
        run: super::convert::run_id(old),
    };
    check_escalation(&world, &job, &cause).await;
    let key: i64 = job.0.parse().expect("a decimal id");
    assert_eq!(
        resource_owner(&world).await,
        ("interaction".to_owned(), Some(key)),
        "the escalation receives the work item's resource"
    );
    assert!(world.live_of(Kind::Job(JobKind::Pin)).await.is_empty());
}

#[tokio::test]
async fn an_unmatched_escalation_receives_the_items_resource() {
    let (mut world, old, _) = rematched(Script::default(), facts("Task", &[])).await;
    item_resource(&world, old).await;
    let program = world.program.clone();
    world.store_pins(rows(REMATCH), Some(&program)).await;
    let written = enter(&mut world, facts("Design", &[]))
        .await
        .expect("the entry is written");
    let EntryWritten::Escalation { job } = written else {
        panic!("an escalation: {written:?}");
    };
    assert_eq!(world.count("pipeline_runs", "true").await, 1, "no new run");
    check_escalation(&world, &job, &Cause::Unmatched).await;
    let key: i64 = job.0.parse().expect("a decimal id");
    assert_eq!(
        resource_owner(&world).await,
        ("interaction".to_owned(), Some(key))
    );
}

#[tokio::test]
async fn first_call_reads_the_rematched_revision() {
    let (mut world, old, _) = rematched(Script::default(), facts("Task", &[])).await;
    let (revision, sha256, validity): (String, String, String) = {
        let row = world
            .admin
            .query_one(
                "SELECT revision_id::text, sha256, validity FROM mintswarm.run_revisions \
                 WHERE run_id = $1 AND call_path = 'p/w'",
                &[&old.0],
            )
            .await
            .expect("w's plan is stored");
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(
        validity, "invalidated",
        "the rematch invalidates the revision"
    );
    let program = world.program.clone();
    world.store_pins(rows(REMATCH), Some(&program)).await;
    let written = enter(&mut world, facts("Task", &["again"]))
        .await
        .expect("the entry is written");
    assert!(matches!(written, EntryWritten::Run { .. }), "{written:?}");
    let need = world
        .live_path("q/need")
        .await
        .expect("the first call is stored");
    let bound = need.payload["bindings"].to_string();
    assert!(
        bound.contains(&sha256),
        "need binds the rematched run's revision: {bound}"
    );
    // Ended, its result reads that revision.
    world.end_prepare().await;
    let path = Some("q/need");
    world.end_scripted(&need, path, &Script::default()).await;
    let read: String = world
        .admin
        .query_one(
            "SELECT read_revisions::text FROM mintswarm.run_results \
             WHERE run_id = $1 AND call_path = 'q/need'",
            &[&world.run.0],
        )
        .await
        .expect("need's result is stored")
        .get(0);
    assert_eq!(read, format!("{{{revision}}}"));
}

#[tokio::test]
async fn no_rematched_run_gives_an_empty_lineage() {
    let mut world = pinned(EXIT).await;
    let written = enter(&mut world, facts("Task", &[]))
        .await
        .expect("the entry is written");
    assert!(matches!(written, EntryWritten::Run { .. }), "{written:?}");
    let script = Script::default().outcome("p/a", "again");
    assert_eq!(world.drive(&script, None).await, None);
    let earlier = world.run_row().await;
    assert_eq!(earlier.outcome.as_deref(), Some("rematched"));
    assert_eq!(earlier.ended_by, Some(EndedBy::Exit));
    let owner = PgRuns::new(world.queue.clone())
        .owner(&item_key())
        .await
        .expect("the owner reads")
        .expect("the row is kept");
    assert_eq!(owner.run, None, "the earlier run released its key");
    // A new `pin` that names no run, with the item's `prepare` and `release`.
    let item = world.item().await;
    if item.prepare.is_none() {
        insert(
            &world.queue,
            item_job(Kind::Job(JobKind::Prepare), Executor::Plane, json!({})),
        )
        .await;
    }
    if item.release.is_none() {
        insert(
            &world.queue,
            item_job(Kind::Job(JobKind::Release), Executor::Plane, json!({})),
        )
        .await;
    }
    insert(
        &world.queue,
        item_job(Kind::Job(JobKind::Pin), Executor::Plane, json!({})),
    )
    .await;
    let program = world.program.clone();
    world.store_pins(rows(EXIT), Some(&program)).await;
    let written = enter(&mut world, facts("Task", &[]))
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, .. } = written else {
        panic!("a run starts: {written:?}");
    };
    assert_ne!(run, earlier.id);
    assert_eq!(run_of(&world, run).await.run.lineage, Vec::new());
}

#[tokio::test]
async fn pins_without_their_pipeline_files_repin_the_item() {
    let (mut world, old, _) = rematched(Script::default(), facts("Task", &[])).await;
    let program = world.program.clone();
    // Pins taken before every pipeline document had a row.
    world.store_pins(vec![settings_row()], Some(&program)).await;
    let before = live_pin(&world).await.id;
    let written = enter(&mut world, facts("Task", &["again"]))
        .await
        .expect("the entry is written");
    let EntryWritten::Repinned { pin } = written else {
        panic!("a re-pin: {written:?}");
    };
    assert_ne!(pin, before);
    assert!(world.job(&before).await.is_none(), "the old pin is gone");
    assert_eq!(
        world.count("work_item_pins", "true").await,
        0,
        "the pins are cleared"
    );
    assert_eq!(world.count("job_config", "true").await, 0);
    let stored = world.job(&pin).await.expect("the new pin is live");
    assert_eq!(
        stored.payload,
        json!({ "rematched": old.0.hyphenated().to_string() })
    );
    let item = world.item().await;
    for blocked in [&item.prepare, &item.release] {
        let blocked = blocked
            .as_ref()
            .expect("the item keeps its prepare and release");
        assert!(
            item.edges.iter().any(|edge| edge.blocked == *blocked
                && edge.blocker == pin
                && edge.reason == BlockReason::Pipeline),
            "the new pin blocks {blocked:?}"
        );
    }
    assert_eq!(world.count("pipeline_runs", "true").await, 1, "no new run");

    // Once complete pins are stored for it, the entry admits the run.
    world.store_pins(rows(REMATCH), Some(&program)).await;
    let written = enter(&mut world, facts("Task", &["again"]))
        .await
        .expect("the entry is written");
    let EntryWritten::Run { run, .. } = written else {
        panic!("a run starts: {written:?}");
    };
    assert_eq!(run_of(&world, run).await.run.lineage, vec![old]);
}

#[tokio::test]
async fn an_item_without_pins_is_refused() {
    let mut world = World::pinned(NESTED).await;
    let refused = enter(&mut world, facts("Task", &["mintswarm"])).await;
    assert!(matches!(refused, Err(WriterError::NoPins)), "{refused:?}");
    assert_eq!(world.count("pipeline_runs", "true").await, 0);
    assert_eq!(world.live_of(Kind::Job(JobKind::Pin)).await.len(), 1);
}

#[tokio::test]
async fn a_job_other_than_a_pin_is_not_the_entrys() {
    let world = pinned(NESTED).await;
    let prepare = world.item().await.prepare.expect("a prepare");
    let fence = world.lease(&prepare).await;
    let refused = world
        .writer
        .enter(
            &project(),
            &issue(),
            PinEnd {
                job: prepare,
                fence,
                usage: json!({}),
            },
            facts("Task", &["mintswarm"]),
        )
        .await;
    assert!(
        matches!(refused, Err(WriterError::NotAStepInput(_))),
        "{refused:?}"
    );
}
