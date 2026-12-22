#![cfg(test)]
//! Runs the scenario list fake against fake: every scenario passes against
//! the fake runner and the fake plane, and the driver's checks of a push
//! credential request and of an outcome's head fail a scenario that does not
//! meet them.

use mintswarm_proto::fakes::driver::{self, Verdict};
use mintswarm_proto::fakes::scenarios::{
    Action, Attempt, Expectation, Outcome, SCENARIOS, Scenario, Step, WorkStep,
};

const A: Attempt = Attempt::A;

fn scenario(name: &str) -> &'static Scenario {
    SCENARIOS
        .iter()
        .find(|scenario| scenario.name == name)
        .unwrap()
}

#[tokio::test]
async fn every_scenario_passes() {
    let report = driver::run_all(SCENARIOS).await;

    let failures: Vec<String> = report.failed.iter().map(ToString::to_string).collect();
    assert!(
        failures.is_empty(),
        "failed scenarios:\n{}",
        failures.join("\n")
    );
    let names: Vec<&str> = SCENARIOS.iter().map(|scenario| scenario.name).collect();
    assert_eq!(report.passed, names);
    assert_eq!(report.passed.len(), 15);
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

/// The step index and message of a failed verdict.
fn failed_at(verdict: Verdict) -> (Option<usize>, String) {
    match verdict {
        Verdict::Failed(failure) => (failure.step_index, failure.message),
        Verdict::Passed => panic!("the scenario passed"),
    }
}

#[tokio::test]
async fn a_credential_with_time_left_brings_no_second_request() {
    static EARLY: Scenario = Scenario {
        name: "early_push_renewal",
        summary: "30 s after a 360 s grant, the runner has no reason to ask again",
        steps: &[
            Step::Action(Action::RunnerConnects),
            Step::Action(Action::PlaneSendsAssignment {
                attempt: A,
                epoch: 1,
            }),
            Step::Expect(Expectation::AttemptStarted { attempt: A }),
            Step::Action(Action::RunnerStartsStep {
                attempt: A,
                step: WorkStep::Push,
            }),
            Step::Action(Action::PlaneGrantsPushCredential {
                attempt: A,
                expires_in_seconds: 360,
            }),
            Step::Action(Action::TimePasses { seconds: 30 }),
            Step::Expect(Expectation::RunnerRequestsPushCredential { attempt: A }),
        ],
    };

    let (step_index, message) = failed_at(driver::run_scenario(&EARLY).await);

    assert_eq!(step_index, Some(6), "{message}");
    assert!(!message.contains("timed out"), "{message}");
}

#[tokio::test]
async fn an_outcome_without_a_commit_carries_no_head_to_check() {
    static GATES: Scenario = Scenario {
        name: "cancel_during_gates",
        summary: "a cancel during the gates ends the attempt before any commit",
        steps: &[
            Step::Action(Action::RunnerConnects),
            Step::Action(Action::PlaneSendsAssignment {
                attempt: A,
                epoch: 1,
            }),
            Step::Expect(Expectation::AttemptStarted { attempt: A }),
            Step::Action(Action::RunnerStartsStep {
                attempt: A,
                step: WorkStep::Gates,
            }),
            Step::Action(Action::PlaneIssuesCancel { attempt: A }),
            Step::Expect(Expectation::Outcome {
                attempt: A,
                epoch: 1,
                outcome: Outcome::Cancelled,
            }),
            Step::Expect(Expectation::OutcomeCarriesHead { attempt: A }),
        ],
    };

    let (step_index, message) = failed_at(driver::run_scenario(&GATES).await);

    assert_eq!(step_index, Some(6), "{message}");
    assert!(!message.contains("timed out"), "{message}");
}
