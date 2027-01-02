//! `mintswarm-server setup app-report STEP STATE [facts]`: prints one creation step's report
//! from [`mintswarm_github::app_creation`], the model `setup apps` renders in-process, so a
//! tool that is not Rust, the dogfood `store-credentials.sh create`, prints the same reasons and
//! next actions from the same source.
//!
//! STEP is a [`Step`] id and STATE `done`, `waiting` or one of the step's outcome ids. The facts
//! are options, none of them secret: `--name` (required), `--owner`, `--web`, `--id`,
//! `--status`, `--field` (repeatable), `--page-file`, `--page-url`, `--rerun`, `--recover`,
//! `--cleanup`, `--detail` and the flag `--keyless`. It reads no stdin, environment or file. [`run`] prints the report
//! on stdout, exactly what [`render`] gives, and exits 0; it exits [`REFUSED`] for an unknown
//! step or state, a state the step does not have, or a missing fact the outcome needs, with one
//! line on stderr and nothing on stdout.
//!
//! `mintswarm-server setup app-fields` ([`fields`]) gives the same tool the fields the
//! `manifest invalid` and `permissions differ` reports list, from the Rust checks.

use std::io::Write;

use mintswarm_config::check_loopback_manifest;
use mintswarm_github::Grants;
use mintswarm_github::app_creation::{Facts, Report, State, Step, differences, render};
use serde_json::{Value, json};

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

/// `setup app-fields`'s exit code when the App's permissions and events cannot be compared.
pub const UNCOMPARED: u8 = 3;

/// Which fields `setup app-fields` computes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldsKind {
    /// The fields of a loopback manifest that the manifest step refuses,
    /// [`check_loopback_manifest`].
    Manifest,
    /// The permissions and events GitHub created that differ from the manifest's,
    /// [`differences`], from the `permissions` and `events` of the App record on stdin.
    Differences,
}

/// `mintswarm-server setup app-fields manifest|differences MANIFEST`: prints, one per line,
/// the fields the `manifest invalid` or `permissions differ` report lists, computed by the same
/// Rust checks `setup apps` runs, so a tool that is not Rust names the same fields. `manifest`
/// gives [`check_loopback_manifest`]'s refusals of the manifest `manifest_text`. `differences`
/// reads the App record's `permissions` and `events` from `record`, the only input read on
/// stdin and never a secret when the tool passes only those, and gives [`differences`] against
/// the manifest's `default_permissions` and `default_events`. It exits 0 with the fields, none
/// when it passes; [`UNCOMPARED`] with nothing on stdout when the record lists them in another
/// shape; and [`REFUSED`], with one line on stderr, when the manifest or the record is not JSON
/// of the expected shape.
pub fn fields(
    kind: FieldsKind,
    manifest_text: &str,
    record: &str,
    stdout: &mut (dyn Write + Send),
    stderr: &mut (dyn Write + Send),
) -> u8 {
    let refuse = |stderr: &mut (dyn Write + Send), line: &str| {
        let _ = writeln!(stderr, "mintswarm-server setup app-fields: {line}");
        REFUSED
    };
    let Ok(manifest @ Value::Object(_)) = serde_json::from_str::<Value>(manifest_text) else {
        return refuse(stderr, "the manifest is not a JSON object");
    };
    let listed = match kind {
        FieldsKind::Manifest => check_loopback_manifest(&manifest),
        FieldsKind::Differences => {
            let Some(wanted) = Grants::from_record(&json!({
                "permissions": manifest.get("default_permissions"),
                "events": manifest.get("default_events"),
            })) else {
                return refuse(
                    stderr,
                    "the manifest's default_permissions or default_events are not GitHub's shape",
                );
            };
            let Ok(record) = serde_json::from_str::<Value>(record) else {
                return refuse(stderr, "the App record on stdin is not JSON");
            };
            let Some(got) = Grants::from_record(&record) else {
                return UNCOMPARED;
            };
            let permissions: Vec<(&str, &str)> = wanted
                .permissions
                .iter()
                .map(|(name, access)| (name.as_str(), access.as_str()))
                .collect();
            let events: Vec<&str> = wanted.events.iter().map(String::as_str).collect();
            differences(&permissions, &events, &got.permissions, &got.events)
        }
    };
    for field in listed {
        let _ = writeln!(stdout, "{field}");
    }
    let _ = stdout.flush();
    0
}
