//! `msw-tracker`, the tracker read tool on a stage's `PATH`: a thin client of the per-attempt
//! server, through [`wire::client_main`]. A failure to reach the server is
//! `msw-tracker: unexpected failure`, exit code 5.

use std::process::ExitCode;

use mintswarm_runner::exec::tools::wire::{self, Tool};

fn main() -> ExitCode {
    wire::client_main(Tool::Tracker)
}
