//! The wall clock and the stop ladder, and the start events of a launch that cannot start.

use std::time::{Duration, Instant};

use mintswarm_proto::runner::v1::{AttemptOutcomeKind, AttemptStartFailedReason, runner_event};

use crate::exec::attempt::SupervisorSettings;

use super::{KillOnDrop, World, issue_input, outcomes, spec, wait_gone};

/// The fast settings, with no stall before the wall clock.
fn fast() -> SupervisorSettings {
    SupervisorSettings {
        suspect_after: Duration::from_secs(60),
        ..super::fast()
    }
}

/// A script that starts a background `sleep 60`, writes both pids to `$FAKE_DIR/pids`, and
/// waits; `traps` come first.
fn sleeper(traps: &str) -> String {
    format!("{traps}\nsleep 60 &\nprintf '%s %s\\n' \"$$\" \"$!\" > \"$FAKE_DIR/pids\"\nwait\n")
}

#[tokio::test]
async fn a_harness_past_the_wall_clock_is_killed_with_its_group_and_timed_out() {
    let world = World::new();
    let script =
        sleeper("trap 'printf \"%s\\n\" \"{\\\"result\\\":\\\"cancelled\\\"}\"; exit 0' INT");
    let adapter = world.adapter(&script, "");
    let spec = spec("a-1", issue_input("issue\n"), Duration::from_secs(1));
    let started = Instant::now();
    let report = world.run(&adapter, &spec, &fast()).await;
    let pids = super::read_pids(&world.fake_dir, "pids");
    let _guard = KillOnDrop(vec![pids[0]]);

    assert!(started.elapsed() >= Duration::from_secs(1));
    for pid in &pids {
        assert!(
            wait_gone(*pid, Duration::from_secs(2)),
            "{pid} is still alive"
        );
    }
    assert_eq!(report.outcome, AttemptOutcomeKind::TimedOut, "{report:?}");
    let transcript = report.transcript.expect("the turn ran");
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Cancelled);
    assert!(report.reason.contains("cancelled"), "{}", report.reason);
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("timed_out"));
    let outcomes = outcomes(&world.events("a-1"));
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].0, AttemptOutcomeKind::TimedOut);
}

#[tokio::test]
async fn a_harness_ignoring_interrupt_and_term_is_killed() {
    let world = World::new();
    let adapter = world.adapter(&sleeper("trap '' INT TERM"), "");
    let spec = spec("a-1", issue_input("issue\n"), Duration::from_secs(1));
    let settings = fast();
    let started = Instant::now();
    let report = world.run(&adapter, &spec, &settings).await;
    let took = started.elapsed();
    let pids = super::read_pids(&world.fake_dir, "pids");
    let _guard = KillOnDrop(vec![pids[0]]);

    let ladder = settings.interrupt_wait + settings.term_wait;
    assert!(took >= Duration::from_secs(1) + ladder, "{took:?}");
    assert!(
        took < Duration::from_secs(1) + ladder + Duration::from_secs(3),
        "{took:?}"
    );
    for pid in &pids {
        assert!(
            wait_gone(*pid, Duration::from_secs(2)),
            "{pid} is still alive"
        );
    }
    assert_eq!(report.outcome, AttemptOutcomeKind::TimedOut, "{report:?}");
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("timed_out"));
}

#[tokio::test]
async fn a_launch_that_fails_sends_only_start_failed() {
    let world = World::new();
    let mut adapter = world.adapter("", "");
    adapter.missing = true;
    let spec = spec("a-1", issue_input("issue\n"), Duration::from_secs(5));
    let report = world.run(&adapter, &spec, &fast()).await;

    assert_eq!(report.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(report.turns, 0);
    let events = world.events("a-1");
    assert_eq!(events.len(), 1, "{events:?}");
    let runner_event::Body::StartFailed(failed) = &events[0] else {
        panic!("not a start failure: {events:?}");
    };
    assert_eq!(failed.reason(), AttemptStartFailedReason::Unsupported);
    assert!(failed.detail.contains("fake-harness"), "{}", failed.detail);
    let row = world.row("a-1");
    assert_eq!(row.outcome.as_deref(), Some("failed"));
    assert!(row.ended_at.is_some());
}
