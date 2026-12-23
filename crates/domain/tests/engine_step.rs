//! Criterion 1 of `engine::step`, from its own crate: the step's signature takes everything it
//! reads as an argument, the lost-home input among them, and its sources name no clock, id source,
//! random source or I/O.

#![cfg(test)]

use mintswarm_domain::engine::{Finished, Planned, PreviousRun, RunState, step};
use mintswarm_domain::ids::JobId;
use mintswarm_domain::pipeline::load::CompiledProgram;

#[test]
fn the_step_reads_no_clock_id_source_or_io() {
    let _: fn(&CompiledProgram, &RunState, Option<&PreviousRun>, &Finished) -> Result<Planned, _> =
        step;
    // The lost-home input names only the job that waited for the home: nothing else it reads
    // comes from outside the step's arguments.
    let _ = Finished::HomeLost {
        job: JobId("j-1".to_owned()),
    };
    let sources = [
        include_str!("../src/engine/step.rs"),
        include_str!("../src/engine/walk.rs"),
        include_str!("../src/engine/control.rs"),
        include_str!("../src/engine/rewind.rs"),
        include_str!("../src/engine/timeout.rs"),
        include_str!("../src/engine/failover.rs"),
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
