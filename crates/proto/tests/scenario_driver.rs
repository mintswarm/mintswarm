#![cfg(test)]
//! Runs the scenario list fake against fake: every scenario that needs no
//! assignment message passes against the fake runner and the fake plane, and
//! the rest are reported pending by name.

use std::collections::BTreeSet;

use mintswarm_proto::fakes::driver::{self, Verdict};
use mintswarm_proto::fakes::scenarios::{SCENARIOS, Scenario};

/// The scenarios that need an assignment message (#217).
const PENDING: [&str; 4] = [
    "lease_lost_mid_step",
    "duplicate_assignment",
    "cancel_during_commit",
    "push_credential_expired",
];

fn scenario(name: &str) -> &'static Scenario {
    SCENARIOS
        .iter()
        .find(|scenario| scenario.name == name)
        .unwrap()
}

#[tokio::test]
async fn every_scenario_without_an_assignment_message_passes() {
    let report = driver::run_all(SCENARIOS).await;

    for pending in &report.pending {
        println!(
            "pending: {} at step {} ({:?})",
            pending.name, pending.step_index, pending.step
        );
    }
    let failures: Vec<String> = report.failed.iter().map(ToString::to_string).collect();
    assert!(
        failures.is_empty(),
        "failed scenarios:\n{}",
        failures.join("\n")
    );

    let pending: BTreeSet<&str> = report.pending.iter().map(|pending| pending.name).collect();
    assert_eq!(pending, BTreeSet::from(PENDING));
    let passed: BTreeSet<&str> = report.passed.iter().copied().collect();
    let others: BTreeSet<&str> = SCENARIOS
        .iter()
        .map(|scenario| scenario.name)
        .filter(|name| !PENDING.contains(name))
        .collect();
    assert_eq!(passed, others);
    assert_eq!(passed.len(), 11);
}

#[tokio::test]
async fn reconnect_and_replay_passes_alone() {
    assert_eq!(
        driver::run_scenario(scenario("reconnect_and_replay")).await,
        Verdict::Passed
    );
}

#[tokio::test]
async fn new_outbox_epoch_passes_alone() {
    assert_eq!(
        driver::run_scenario(scenario("new_outbox_epoch")).await,
        Verdict::Passed
    );
}

#[tokio::test]
async fn directive_latency_passes_alone() {
    assert_eq!(
        driver::run_scenario(scenario("directive_latency")).await,
        Verdict::Passed
    );
}

#[test]
fn the_pending_step_is_the_first_that_needs_an_assignment_message() {
    for name in PENDING {
        let (index, _) = driver::pending_step(scenario(name)).unwrap();
        assert_eq!(index, 3, "{name}");
    }
    assert_eq!(driver::pending_step(scenario("directive_latency")), None);
}
