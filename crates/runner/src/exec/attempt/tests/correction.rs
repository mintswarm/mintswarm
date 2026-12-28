//! The corrective turn: one turn quoting the broken rule, `invalid_output` after a second fault
//! or a fault with no session, and `failed` for a corrective turn that cannot spawn.

use std::path::PathBuf;
use std::time::Duration;

use mintswarm_proto::runner::v1::{AttemptOutcomeKind, runner_event};
use mintswarm_rules::output::{RULES, capture};

use super::{World, issue_input, line, outcomes, replies, rule_3_reply, spec, valid_reply};
use crate::exec::attempt::{CORRECTIVE_STDERR_LOG, STDERR_LOG, SupervisorSettings};

const WALL_CLOCK: Duration = Duration::from_secs(30);

/// The rule-3 fault `capture` gives for [`rule_3_reply`], as the corrective turn quotes it.
fn rule_3_fault() -> String {
    let fault = capture(&rule_3_reply(), 1, ".mintswarm/job/outputs/review.md").unwrap_err();
    assert_eq!(fault.rule, "rule 3");
    fault.explain()
}

#[tokio::test]
async fn a_rule_3_reply_gets_one_corrective_turn_quoting_the_rule() {
    let world = World::new();
    let adapter = world.adapter(
        &format!("printf 'first turn\\n' >&2\n{}", replies(&rule_3_reply())),
        &format!(
            "printf 'corrective turn\\n' >&2\n{}",
            replies(&valid_reply())
        ),
    );
    let spec = spec("a-1", issue_input("issue\n"), WALL_CLOCK);
    let report = world
        .run(&adapter, &spec, &SupervisorSettings::default())
        .await;

    let harness = &world.tree.harness_dir;
    assert_eq!(
        std::fs::read_to_string(harness.join(STDERR_LOG)).unwrap(),
        "first turn\n"
    );
    assert_eq!(
        std::fs::read_to_string(harness.join(CORRECTIVE_STDERR_LOG)).unwrap(),
        "corrective turn\n"
    );
    let prompts = adapter.prompts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert_eq!(prompts[0], "review it");
    assert_eq!(prompts[1], rule_3_fault());
    let quote = RULES
        .iter()
        .find(|(name, _)| *name == "rule 3")
        .map(|(_, text)| *text)
        .unwrap();
    assert!(prompts[1].contains("rule 3"), "{}", prompts[1]);
    assert!(prompts[1].contains(quote), "{}", prompts[1]);

    assert_eq!(report.outcome, AttemptOutcomeKind::Succeeded, "{report:?}");
    assert_eq!(report.turns, 2);
    let captured = report.capture.expect("the corrected reply is captured");
    assert!(captured.document.contains("Pass, no findings."));
    let row = world.row("a-1");
    assert_eq!(row.outcome.as_deref(), Some("succeeded"));
    assert_eq!(row.session_id.as_deref(), Some("s-1"));
    assert_eq!(
        row.output_sha256.as_deref(),
        Some(captured.outcome.outputs[0].sha256.as_str())
    );
    let events = world.events("a-1");
    assert_eq!(
        outcomes(&events),
        [(AttemptOutcomeKind::Succeeded, String::new())]
    );
    let usage = events
        .iter()
        .find_map(|body| match body {
            runner_event::Body::Usage(usage) => Some(usage.clone()),
            _ => None,
        })
        .expect("a usage event");
    assert!((usage.cost.unwrap().amount - 1.0).abs() < 1e-9);
}

#[tokio::test]
async fn a_second_fault_ends_the_attempt_as_invalid_output() {
    let world = World::new();
    let adapter = world.adapter(&replies(&rule_3_reply()), &replies(&rule_3_reply()));
    let spec = spec("a-1", issue_input("issue\n"), WALL_CLOCK);
    let report = world
        .run(&adapter, &spec, &SupervisorSettings::default())
        .await;

    assert_eq!(adapter.prompts().len(), 2, "no third run");
    assert_eq!(report.outcome, AttemptOutcomeKind::InvalidOutput);
    assert!(report.reason.contains("rule 3"), "{}", report.reason);
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("invalid_output"));
    let outcomes = outcomes(&world.events("a-1"));
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].0, AttemptOutcomeKind::InvalidOutput);
}

#[tokio::test]
async fn a_fault_without_a_session_ends_as_invalid_output() {
    let world = World::new();
    let first = [
        line(&serde_json::json!({"reply": rule_3_reply()})),
        line(&serde_json::json!({"result": "success"})),
    ]
    .concat();
    let adapter = world.adapter(&first, &replies(&valid_reply()));
    let spec = spec("a-1", issue_input("issue\n"), WALL_CLOCK);
    let report = world
        .run(&adapter, &spec, &SupervisorSettings::default())
        .await;

    assert_eq!(adapter.prompts().len(), 1);
    assert_eq!(report.outcome, AttemptOutcomeKind::InvalidOutput);
    assert!(report.reason.contains("rule 3"), "{}", report.reason);
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("invalid_output"));
}

#[tokio::test]
async fn a_corrective_turn_that_cannot_spawn_ends_failed() {
    let world = World::new();
    let mut adapter = world.adapter(&replies(&rule_3_reply()), &replies(&valid_reply()));
    adapter.correct_program = PathBuf::from("/nonexistent/mintswarm-fake-harness");
    let spec = spec("a-1", issue_input("issue\n"), WALL_CLOCK);
    let report = world
        .run(&adapter, &spec, &SupervisorSettings::default())
        .await;

    assert_eq!(report.outcome, AttemptOutcomeKind::Failed);
    assert!(
        report
            .reason
            .contains("/nonexistent/mintswarm-fake-harness"),
        "{}",
        report.reason
    );
    let events = world.events("a-1");
    let started = events
        .iter()
        .filter(|body| matches!(body, runner_event::Body::Started(_)))
        .count();
    let start_failed = events
        .iter()
        .filter(|body| matches!(body, runner_event::Body::StartFailed(_)))
        .count();
    assert_eq!((started, start_failed), (1, 0));
    let outcomes = outcomes(&events);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].0, AttemptOutcomeKind::Failed);
    assert!(
        outcomes[0].1.contains("could not start"),
        "{}",
        outcomes[0].1
    );
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("failed"));
}
