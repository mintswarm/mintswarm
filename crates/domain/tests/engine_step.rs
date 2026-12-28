//! Criterion 1 of `engine::step`, from its own crate: the step's signature takes everything it
//! reads as an argument, the run's pull request and the lost-home and cancel inputs among them,
//! and its sources name no clock, id source, random source or I/O.

#![cfg(test)]

use mintswarm_domain::engine::{
    EscalationAnswer, Finished, Planned, PreviousRun, RunState, StepError, Subject, step,
};
use mintswarm_domain::ids::JobId;
use mintswarm_domain::pipeline::load::CompiledProgram;

/// The step's signature: everything it reads is an argument.
type Step = fn(
    &CompiledProgram,
    &RunState,
    Option<&PreviousRun>,
    Option<&Subject>,
    &Finished,
) -> Result<Planned, StepError>;

#[test]
fn the_step_reads_no_clock_id_source_or_io() {
    let _: Step = step;
    // The lost-home input names only the job that waited for the home: nothing else it reads
    // comes from outside the step's arguments.
    let _ = Finished::HomeLost {
        job: JobId("j-1".to_owned()),
    };
    // So do the cancel inputs: the end of the cancel path's job, and a person's cancel at an
    // escalation.
    let _ = Finished::CancelPath {
        job: JobId("j-1".to_owned()),
    };
    let _ = Finished::Escalation {
        escalation: JobId("j-1".to_owned()),
        answer: EscalationAnswer::Cancel,
    };
    let sources = [
        include_str!("../src/engine/step.rs"),
        include_str!("../src/engine/walk.rs"),
        include_str!("../src/engine/control.rs"),
        include_str!("../src/engine/rewind.rs"),
        include_str!("../src/engine/timeout.rs"),
        include_str!("../src/engine/failover.rs"),
        include_str!("../src/engine/cancel.rs"),
        include_str!("../src/engine/run_end.rs"),
        include_str!("../src/engine/subject.rs"),
    ];
    let tokens = [
        "std::time",
        "SystemTime::",
        "Instant::",
        "std::fs",
        "std::io",
        "std::net",
        "std::env",
        "rand::",
        "uuid::",
        "tracing::",
    ];
    for source in sources {
        for line in source.lines() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for token in tokens {
                assert!(!line.contains(token), "{line}");
            }
        }
    }
}
