//! `mintswarm-server setup app-report STEP STATE [facts]`: prints one creation step's report
//! from [`mintswarm_github::app_creation`], the model `setup apps` renders in-process, so a
//! tool that is not Rust, the dogfood `store-credentials.sh create`, prints the same reasons and
//! next actions from the same source.
//!
//! STEP is a [`Step`] id and STATE `done`, `waiting` or one of the step's outcome ids. The facts
//! are options, none of them secret: `--name` (required), `--owner`, `--web`, `--id`,
//! `--status`, `--field` (repeatable), `--page-file`, `--page-url`, `--rerun`, `--recover`,
//! `--cleanup` and `--detail`. It reads no stdin, environment or file. [`run`] prints the report
//! on stdout, exactly what [`render`] gives, and exits 0; it exits [`REFUSED`] for an unknown
//! step or state, a state the step does not have, or a missing fact the outcome needs, with one
//! line on stderr and nothing on stdout.

use std::io::Write;

use mintswarm_github::app_creation::{Facts, Report, State, Step, render};

use super::REFUSED;

/// What `setup app-report` is asked for: the step's and state's ids as given, and the facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportRequest {
    /// The step's id.
    pub step: String,
    /// The state's id.
    pub state: String,
    /// The facts.
    pub facts: Facts,
}

/// Prints the report `request` names on `stdout` and gives 0, or a refusal on `stderr` and
/// [`REFUSED`].
pub fn run(
    request: &ReportRequest,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> u8 {
    let refuse = |stderr: &mut (dyn Write + Send), line: &str| {
        let _ = writeln!(stderr, "mintswarm-server setup app-report: {line}");
        REFUSED
    };
    let Some(step) = Step::parse(&request.step) else {
        return refuse(stderr, &format!("no step {:?}", request.step));
    };
    let Some(state) = State::parse(&request.state) else {
        return refuse(stderr, &format!("no state {:?}", request.state));
    };
    match Report::new(step, state, request.facts.clone()) {
        Ok(report) => {
            let _ = stdout.write_all(render(&report).as_bytes());
            let _ = stdout.flush();
            0
        }
        Err(error) => refuse(stderr, &error.to_string()),
    }
}
