//! An answer by an outcome on Postgres, through the harness of `harness_test.rs`: what an answer
//! commits together, what every refusal leaves, a race of two answers, a human call behind its
//! `before` hooks, the text rules, the subject digest, a run that has ended or is closing, and a
//! review at an `approve_pr` call.

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::InteractionId;
use mintswarm_domain::interaction::outcome::subject_sha256;
use mintswarm_domain::interaction::{AnswerRefusal, Answerer, InteractionEnding};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::pipeline::Outcome;
use mintswarm_domain::{SteerData, SteerSource};
use mintswarm_proto::frontmatter::DataFrontmatter;
use mintswarm_proto::job::queue::Job;
use mintswarm_rules::frontmatter::{DataForm, read_data_document};
use serde_json::{Value, json};

use super::answer::GivenAnswer;
use super::harness_test::{Script, World};
use super::{WriterError, Written};
use crate::blob::BlobStore;

/// A call `a`; an `approve` call `h`, which takes text as its `steer` output; an `approve_pr`
/// call `r`, which takes none; and `last`.
const APPROVE: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, approves: [approve], prompt: "Approve?" }
    outputs: { steer: { kind: steer, optional: true } }
    outcomes: [approve, change, reject]
  r:
    impl: { kind: human, who: { action: approve }, approves: [approve], prompt: "Review?" }
    outcomes: [approve, change_request]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: h
      - call: r
      - call: a
        as: last
"#;

/// A human call with an assignment before it.
const HOOKED: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: h
      - call: a
        as: last
"#;

/// A gate whose `fail` restarts `w`, and a review whose `change_request` resets the gate's rounds
/// and restarts `w`, guarded by two rounds, past which a person decides at `cap`, a call like the
/// pack's `review_cap`, which takes no text.
const CAP: &str = r#"
actions:
  w:
    impl: { kind: agent, agent: coder }
  g:
    impl: { kind: agent, agent: coder }
    outcomes: [pass, fail]
  r:
    impl: { kind: agent, agent: coder }
    outcomes: [clean, change_request]
  cap:
    impl: { kind: human, who: { action: approve }, prompt: "Go on?" }
    outcomes: [continue, accept, stop]
    outcome: { continue: [do_step], accept: [skip], stop: [stop] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
        rounds:
          - { from: g, max: 3, exceeded: [stop] }
          - { from: r, max: 2, exceeded: [cap] }
      - call: g
        outcome: { fail: [{ restart: w }] }
      - call: r
        outcome:
          change_request:
            - reset: { call: w, rounds: g }
            - restart: w
      - call: w
        as: after
"#;

/// `c`, then an escalation that the run takes while it is active, `x` and a stop.
const ESCALATE: &str = r#"
actions:
  c:
    impl: { kind: agent, agent: coder }
  x:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: c
        outcome: { done: [escalate, x, stop] }
"#;

/// A human call with an assignment, then `[escalate, stop]`.
const HAND_OVER: &str = r#"
actions:
  a:
    impl: { kind: agent, agent: coder }
  h:
    impl: { kind: human, who: { action: approve }, prompt: "Well?" }
    outcomes: [approve]
    before: [{ call: assign, params: { reason: review } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
      - call: h
      - call: a
        as: last
        outcome: { done: [escalate, stop] }
"#;

/// The answer of `outcome` with `text` to `interaction`, by `ann` on the tracker.
fn given(interaction: &InteractionId, outcome: &str, text: Option<&str>) -> GivenAnswer {
    GivenAnswer {
        interaction: interaction.clone(),
        outcome: outcome.to_owned(),
        text: text.map(str::to_owned),
        review_url: None,
        subject_sha256: None,
        answerer: Answerer::Login {
            login: "ann".to_owned(),
            client: PersonClient::Tracker,
        },
        ending: InteractionEnding::Answered,
    }
}

/// Answers through the writer's own transaction, then checks the world after a commit.
async fn answer(world: &World, given: GivenAnswer) -> Written {
    let written = world
        .writer
        .answer(given)
        .await
        .unwrap_or_else(|error| panic!("the answer is written: {error:?}"));
    if matches!(written, Written::Committed { .. }) {
        world.check().await;
    }
    written
}

/// Answers `given` and checks that it is refused with `refusal`, named `name`, and changes
/// nothing.
async fn refused(world: &World, given: GivenAnswer, refusal: &AnswerRefusal, name: &str) {
    let before = world.dump().await;
    let written = answer(world, given).await;
    assert_eq!(written, Written::Refused(refusal.clone()));
    assert_eq!(refusal.name(), Some(name));
    assert_eq!(world.dump().await, before, "{name} changes nothing");
}

/// Answers `given` and checks that the writer gives `written` and changes nothing.
async fn unchanged(world: &World, given: GivenAnswer, written: Written) {
    let before = world.dump().await;
    assert_eq!(answer(world, given).await, written);
    assert_eq!(world.dump().await, before, "{written:?} changes nothing");
}

/// The world of [`APPROVE`] with `a` ended, and the human call `h`'s job and interaction.
async fn at_h() -> (World, Job, InteractionId) {
    let mut world = World::start(APPROVE).await;
    world.finish("a", "done").await;
    let job = world.ready_path("p/h").await.expect("h is ready");
    let interaction = world.interaction_of(&job.id).await;
    (world, job, interaction)
}

/// The world of [`APPROVE`] driven to the human call `r`, and its job and interaction.
async fn at_r() -> (World, Job, InteractionId) {
    let mut world = World::start(APPROVE).await;
    let job = world
        .drive(&Script::default(), Some("p/r"))
        .await
        .expect("r is ready");
    let interaction = world.interaction_of(&job.id).await;
    (world, job, interaction)
}

/// The world of [`ESCALATE`] driven to `x`, with its one escalation's interaction.
async fn at_escalation() -> (World, InteractionId) {
    let mut world = World::start(ESCALATE).await;
    world
        .drive(&Script::default(), Some("p/c/x"))
        .await
        .expect("x is ready");
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1, "escalate has opened one");
    let interaction = world.interaction_of(&escalations[0]).await;
    (world, interaction)
}

/// The count of outcome rows.
async fn outcome_rows(world: &World) -> i64 {
    world.count("interaction_outcomes", "true").await
}

/// The count of `interaction`'s outcome rows.
async fn outcome_rows_of(world: &World, interaction: &InteractionId) -> i64 {
    world
        .count(
            "interaction_outcomes",
            &format!("interaction_id::text = '{}'", interaction.0),
        )
        .await
}

/// The outcome row of `interaction`: its outcome, answer, login, client and source URL.
async fn outcome_row(
    world: &World,
    interaction: &InteractionId,
) -> (
    String,
    Value,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let row = world
        .admin
        .query_one(
            "SELECT outcome, answer::text, login, client, source_url \
             FROM mintswarm.interaction_outcomes WHERE interaction_id::text = $1",
            &[&interaction.0],
        )
        .await
        .expect("the interaction has an outcome row");
    let answer: String = row.get(1);
    (
        row.get(0),
        serde_json::from_str(&answer).expect("the answer is JSON"),
        row.get(2),
        row.get(3),
        row.get(4),
    )
}

/// The subject of `interaction`'s record.
async fn subject(world: &World, interaction: &InteractionId) -> Value {
    let row = world
        .admin
        .query_one(
            "SELECT subject::text FROM mintswarm.interactions WHERE interaction_id::text = $1",
            &[&interaction.0],
        )
        .await
        .expect("the interaction has a record");
    serde_json::from_str(&row.get::<_, String>(0)).expect("the subject is JSON")
}

#[tokio::test]
async fn a_declared_outcome_ends_the_call_with_one_outcome_row_and_the_plan() {
    let (world, job, interaction) = at_h().await;
    assert_eq!(outcome_rows(&world).await, 0);
    let written = answer(&world, given(&interaction, "approve", None)).await;
    let Written::Committed { jobs, .. } = written else {
        panic!("the answer commits: {written:?}");
    };
    assert!(world.job(&job.id).await.is_none(), "the call has ended");
    assert_eq!(outcome_rows(&world).await, 1, "one outcome row");
    let (outcome, answered, login, client, url) = outcome_row(&world, &interaction).await;
    assert_eq!(outcome, "approve");
    assert_eq!(answered, Value::Null, "an answer without text");
    assert_eq!(login.as_deref(), Some("ann"));
    assert_eq!(client.as_deref(), Some("tracker"));
    assert_eq!(url, None);
    let next = world.ready_path("p/r").await.expect("the plan inserts r");
    assert!(jobs.contains(&next.id), "the next call is in the commit");
    assert_eq!(
        world
            .count(
                "run_results",
                &format!(
                    "call_path = 'p/h' AND outcome = 'approve' AND job_id = {}",
                    job.id.0
                )
            )
            .await,
        1,
        "the call's result is in the commit"
    );
}

#[tokio::test]
async fn every_refusal_changes_nothing() {
    let (world, job, interaction) = at_h().await;
    let stale = GivenAnswer {
        subject_sha256: Some("0".repeat(64)),
        ..given(&interaction, "approve", None)
    };
    refused(&world, stale, &AnswerRefusal::StaleSubject, "STALE_SUBJECT").await;
    let offered = AnswerRefusal::NotOffered {
        offered: ["approve", "change", "reject"]
            .map(|name| Outcome::parse(name).expect("an outcome"))
            .to_vec(),
    };
    refused(
        &world,
        given(&interaction, "maybe", None),
        &offered,
        "OUTCOME_NOT_OFFERED",
    )
    .await;
    refused(
        &world,
        given(&interaction, "reject", None),
        &AnswerRefusal::TextRequired,
        "TEXT_REQUIRED",
    )
    .await;
    let unknown = InteractionId("0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d".to_owned());
    unchanged(
        &world,
        given(&unknown, "approve", None),
        Written::Refused(AnswerRefusal::NotFound),
    )
    .await;
    assert!(world.job(&job.id).await.is_some(), "the call is still open");
    assert!(matches!(
        answer(&world, given(&interaction, "approve", None)).await,
        Written::Committed { .. }
    ));
    let before = world.dump().await;
    let again = answer(&world, given(&interaction, "approve", None)).await;
    assert!(
        matches!(
            again,
            Written::Refused(AnswerRefusal::AlreadyAnswered { .. })
        ),
        "{again:?}"
    );
    assert_eq!(
        world.dump().await,
        before,
        "a second answer changes nothing"
    );
    let (world, interaction) = at_escalation().await;
    refused(
        &world,
        given(&interaction, "steer", None),
        &AnswerRefusal::TextNotTaken {
            without_text: false,
        },
        "TEXT_NOT_TAKEN",
    )
    .await;
}

#[tokio::test]
async fn of_two_racing_answers_one_wins_and_the_other_is_already_resolved() {
    let (world, _, interaction) = at_h().await;
    let by = |login: &str, client| GivenAnswer {
        answerer: Answerer::Login {
            login: login.to_owned(),
            client,
        },
        ..given(&interaction, "approve", None)
    };
    let (first, second) = tokio::join!(
        world.writer.answer(by("ann", PersonClient::Ui)),
        world.writer.answer(by("bob", PersonClient::Cli)),
    );
    let (first, second) = (
        first.expect("the first answer is written"),
        second.expect("the second answer is written"),
    );
    world.check().await;
    let (won, lost) = match (&first, &second) {
        (Written::Committed { .. }, lost) => (("ann", PersonClient::Ui), lost),
        (lost, Written::Committed { .. }) => (("bob", PersonClient::Cli), lost),
        _ => panic!("exactly one answer wins: {first:?} {second:?}"),
    };
    let Written::Refused(refusal) = lost else {
        panic!("the other answer is refused: {lost:?}");
    };
    let AnswerRefusal::AlreadyAnswered {
        at, login, client, ..
    } = refusal
    else {
        panic!("the other answer is told of the first: {refusal:?}");
    };
    assert_eq!(refusal.name(), Some("ALREADY_RESOLVED"));
    assert_eq!(login.as_deref(), Some(won.0));
    assert_eq!(*client, Some(won.1));
    let stored: std::time::SystemTime = world
        .admin
        .query_one(
            "SELECT at FROM mintswarm.interaction_outcomes WHERE interaction_id::text = $1",
            &[&interaction.0],
        )
        .await
        .expect("the outcome row is stored")
        .get(0);
    assert_eq!(*at, stored, "the refusal says when the first answered");
    assert_eq!(outcome_rows(&world).await, 1);
}

#[tokio::test]
async fn an_answer_before_the_before_hooks_finish_is_not_answerable_then_succeeds() {
    let mut world = World::start(HOOKED).await;
    world.finish("a", "done").await;
    let human = world
        .live_path("p/h")
        .await
        .expect("the human call is inserted");
    assert!(World::is_human(&human));
    let interaction = world.interaction_of(&human.id).await;
    refused(
        &world,
        given(&interaction, "approve", None),
        &AnswerRefusal::Blocked,
        "NOT_ANSWERABLE",
    )
    .await;
    world.finish("h", "done").await;
    assert!(matches!(
        answer(&world, given(&interaction, "approve", None)).await,
        Written::Committed { .. }
    ));
    assert!(world.job(&human.id).await.is_none(), "the call has ended");
    world.ready_one("last").await;
}

#[tokio::test]
async fn an_outcome_not_offered_is_refused_with_those_offered() {
    let (world, _, interaction) = at_h().await;
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| Outcome::parse(name).expect("an outcome"))
            .collect::<Vec<_>>()
    };
    refused(
        &world,
        given(&interaction, "maybe", None),
        &AnswerRefusal::NotOffered {
            offered: names(&["approve", "change", "reject"]),
        },
        "OUTCOME_NOT_OFFERED",
    )
    .await;
    let (world, interaction) = at_escalation().await;
    refused(
        &world,
        given(&interaction, "accept", None),
        &AnswerRefusal::NotOffered {
            offered: names(&["continue", "steer", "cancel"]),
        },
        "OUTCOME_NOT_OFFERED",
    )
    .await;
}

#[tokio::test]
async fn change_with_text_on_approve_becomes_the_steer_output() {
    let (world, job, interaction) = at_h().await;
    let text = "Split step 3.\n\nKeep the reader.";
    let written = answer(&world, given(&interaction, "change", Some(text))).await;
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert!(world.job(&job.id).await.is_none(), "the call has ended");
    let row = world
        .admin
        .query_one(
            "SELECT sha256, kind FROM mintswarm.run_revisions \
             WHERE call_path = 'p/h' AND output = 'steer'",
            &[],
        )
        .await
        .expect("the steer output is recorded");
    let (sha256, kind): (String, String) = (row.get(0), row.get(1));
    assert_eq!(kind, "steer");
    let bytes = world
        .writer
        .blobs()
        .get(&sha256)
        .await
        .expect("the blob store answers")
        .expect("the steer document is stored");
    let document = String::from_utf8(bytes).expect("UTF-8");
    let steer: SteerData = serde_json::from_str(&document).expect("a steer document");
    assert_eq!(steer.text, text);
    assert_eq!(steer.kind, SteerSource::Answer);
    assert_eq!(steer.author, "ann");
    assert_eq!(steer.url, None);
    match read_data_document(ArtefactKind::Steer, DataForm::Bare, &document) {
        Ok(DataFrontmatter::Steer(read)) => assert_eq!(read, steer),
        other => panic!("the steer document reads as a steer: {other:?}"),
    }
    let (outcome, answered, ..) = outcome_row(&world, &interaction).await;
    assert_eq!(outcome, "change");
    assert_eq!(
        answered,
        json!({ "text": text }),
        "the outcome row keeps the text"
    );
}

#[tokio::test]
async fn change_without_text_on_approve_is_refused() {
    let (world, job, interaction) = at_h().await;
    refused(
        &world,
        given(&interaction, "change", None),
        &AnswerRefusal::TextRequired,
        "TEXT_REQUIRED",
    )
    .await;
    assert!(world.job(&job.id).await.is_some(), "the call stays open");
}

/// The world of [`CAP`] driven to the human call `cap`, and its job.
async fn at_cap() -> (World, Job) {
    let script = Script::default()
        .outcome("p/g", "pass")
        .outcome_at("p/g", 3, "fail")
        .outcome("p/r", "change_request");
    let mut world = World::start(CAP).await;
    let cap = world
        .drive_to(&script, |job, _| World::is_human(job))
        .await
        .expect("the cap's human call is ready");
    (world, cap)
}

#[tokio::test]
async fn text_that_reaches_no_stage_is_refused_and_leaves_the_interaction_open() {
    let (world, cap) = at_cap().await;
    let interaction = world.interaction_of(&cap.id).await;
    let refusal = AnswerRefusal::TextNotTaken { without_text: true };
    refused(
        &world,
        given(&interaction, "continue", Some("One more round.")),
        &refusal,
        "TEXT_NOT_TAKEN",
    )
    .await;
    assert!(world.job(&cap.id).await.is_some(), "the call stays open");
    let (world, interaction) = at_escalation().await;
    let escalation = world.escalations().await;
    for text in [None, Some("Try the other reader.")] {
        refused(
            &world,
            given(&interaction, "steer", text),
            &AnswerRefusal::TextNotTaken {
                without_text: false,
            },
            "TEXT_NOT_TAKEN",
        )
        .await;
    }
    assert_eq!(
        world.escalations().await,
        escalation,
        "the escalation stays"
    );
}

/// The count of the root frame's rounds of `w` from `from`.
async fn rounds(world: &World, from: &str) -> i64 {
    world
        .admin
        .query_opt(
            "SELECT count::bigint FROM mintswarm.frame_counters \
             WHERE guarded_call = 'w' AND from_call = $1",
            &[&from],
        )
        .await
        .expect("the test database answers")
        .map_or(0, |row| row.get(0))
}

/// The root frame's held resets and pass.
async fn root_hold(world: &World) -> (Option<String>, i32) {
    let row = world
        .admin
        .query_one(
            "SELECT held_resets::text, pass FROM mintswarm.run_frames WHERE parent_frame IS NULL",
            &[],
        )
        .await
        .expect("the run has a root frame");
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn continue_without_text_at_the_review_cap_applies_the_held_reset() {
    let (world, cap) = at_cap().await;
    let (held, pass) = root_hold(&world).await;
    assert!(held.is_some(), "the engine holds the reset");
    assert_eq!(rounds(&world, "g").await, 1, "the reset is held");
    let interaction = world.interaction_of(&cap.id).await;
    let written = answer(&world, given(&interaction, "continue", None)).await;
    assert!(matches!(written, Written::Committed { .. }), "{written:?}");
    assert!(world.job(&cap.id).await.is_none(), "the call has ended");
    let (held, after) = root_hold(&world).await;
    assert_eq!(held, None, "continue drops the hold");
    assert_eq!(after, pass + 1, "do_step starts the next pass");
    assert_eq!(rounds(&world, "g").await, 0, "the held reset is applied");
    let w = world.ready_path("p/w").await.expect("w runs again");
    assert_eq!(w.payload["place"]["pass"], json!(after));
}

#[tokio::test]
async fn a_stale_subject_digest_is_refused_and_changes_nothing() {
    let (world, job, interaction) = at_h().await;
    let shown = subject_sha256(&subject(&world, &interaction).await);
    let with = |digest: &str| GivenAnswer {
        subject_sha256: Some(digest.to_owned()),
        ..given(&interaction, "approve", None)
    };
    refused(
        &world,
        with(&subject_sha256(&json!({ "prompt": "Something else." }))),
        &AnswerRefusal::StaleSubject,
        "STALE_SUBJECT",
    )
    .await;
    assert!(world.job(&job.id).await.is_some(), "the call stays open");
    assert!(matches!(
        answer(&world, with(&shown)).await,
        Written::Committed { .. }
    ));
}

#[tokio::test]
async fn no_active_run_or_a_closing_run_leaves_the_interaction_open() {
    // A stop after escalate ends the run, and its escalation outlives it.
    let mut world = World::start(HAND_OVER).await;
    let script = Script::default();
    let escalate = world
        .drive_to(&script, |_, path| {
            path.is_some_and(|path| path.ends_with("/escalate"))
        })
        .await
        .expect("escalate is ready");
    let path = world.paths().await.get(&escalate.id).cloned();
    world
        .end_scripted(&escalate, path.as_deref(), &script)
        .await;
    // The assignment's release, if still live, lets the closing run end.
    world.drive(&script, None).await;
    assert!(
        world.run_row().await.ended_at.is_some(),
        "the stop ends the run"
    );
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1);
    let interaction = world.interaction_of(&escalations[0]).await;
    unchanged(
        &world,
        given(&interaction, "continue", None),
        Written::NoActiveRun,
    )
    .await;
    assert_eq!(world.escalations().await, escalations, "the job stays");
    assert_eq!(
        outcome_rows_of(&world, &interaction).await,
        0,
        "no outcome row"
    );

    // A release keeps the run closing, and the closing run does not take the answer.
    let script = Script::default().makes("p/a", "ticket");
    let mut world = World::start(HAND_OVER).await;
    world
        .drive_to(&script, |job, _| {
            super::convert::place_of(&job.payload["place"])
                .is_ok_and(|place| super::convert::in_rewind(&place))
        })
        .await
        .expect("the assignment's release is ready");
    let last = world.ready_path("p/last").await.expect("last is ready");
    world.end_scripted(&last, Some("p/last"), &script).await;
    let escalate = world
        .drive_to(&script, |_, path| {
            path.is_some_and(|path| path.ends_with("/escalate"))
        })
        .await
        .expect("escalate is ready");
    let path = world.paths().await.get(&escalate.id).cloned();
    world
        .end_scripted(&escalate, path.as_deref(), &script)
        .await;
    let run = world.run_row().await;
    assert!(
        run.closing.is_some() && run.ended_at.is_none(),
        "the release keeps the run open"
    );
    let escalations = world.escalations().await;
    assert_eq!(escalations.len(), 1);
    let interaction = world.interaction_of(&escalations[0]).await;
    unchanged(
        &world,
        given(&interaction, "continue", None),
        Written::Closing,
    )
    .await;
    assert_eq!(world.escalations().await, escalations, "the job stays");
    assert_eq!(
        outcome_rows_of(&world, &interaction).await,
        0,
        "no outcome row"
    );
}

#[tokio::test]
async fn a_review_with_or_without_a_body_ends_approve_pr() {
    let url = "https://github.com/mintswarm/mintswarm/pull/1#pullrequestreview-1";
    for outcome in ["approve", "change_request"] {
        for body in [Some("Looks right, but rename the reader."), None] {
            let (world, job, interaction) = at_r().await;
            let review = GivenAnswer {
                review_url: Some(url.to_owned()),
                ..given(&interaction, outcome, body)
            };
            let written = answer(&world, review).await;
            assert!(
                matches!(written, Written::Committed { .. }),
                "{outcome} {body:?}: {written:?}"
            );
            assert!(world.job(&job.id).await.is_none(), "the call has ended");
            let (stored, answered, _, _, source) = outcome_row(&world, &interaction).await;
            assert_eq!(stored, outcome);
            assert_eq!(
                answered,
                body.map_or(Value::Null, |body| json!({ "text": body })),
                "the outcome row records the body"
            );
            assert_eq!(source.as_deref(), Some(url));
        }
    }
}

#[tokio::test]
async fn another_kind_of_interaction_takes_no_outcome() {
    let mut world = World::start(HOOKED).await;
    let a = world.ready_path("p/a").await.expect("a is ready");
    let request = world.suspend(&a.id, &json!({ "question": "Which?" })).await;
    let interaction = world.interaction_of(&request).await;
    let before = world.dump().await;
    let error = world
        .writer
        .answer(given(&interaction, "approve", None))
        .await
        .expect_err("an answer request takes no outcome");
    assert!(matches!(error, WriterError::NoOutcomes(_)), "{error:?}");
    assert_eq!(world.dump().await, before);
}
