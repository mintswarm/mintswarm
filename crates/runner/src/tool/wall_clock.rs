//! `mintswarm-runner [--work-dir DIR] tool wall-clock`: prints every stage's wall-clock limit and
//! the default, in whole seconds, as one JSON object.
//!
//! It reads the work directory's `runner.yaml` through [`runner_dir::read_config`] and prints one
//! line on stdout: a JSON object with one key per [`Stage::ALL`] entry, by [`Stage::name`],
//! mapped to [`RunnerConfig::wall_clock`] of that stage, and the key `default` mapped to
//! [`DEFAULT_WALL_CLOCK`], the limit a step takes. Each value is a JSON integer of seconds,
//! rounded up when the configured value is fractional, so a positive limit never prints as 0.
//! The keys are the contract: they stay the same however `wall_clock` is configured. It exits 0.
//!
//! Any operand is one `wall-clock: ` usage line on stderr, exit 2. A missing `runner.yaml`, an
//! unreadable one or an invalid one is one `wall-clock: ` line on stderr carrying the error
//! chain, exit 2 and nothing on stdout. It writes nothing, takes no lock and opens no store.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use mintswarm_config::{DEFAULT_WALL_CLOCK, RunnerConfig, Stage};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::{Map, Value};

use crate::runner_dir;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool wall-clock";

/// Every stage's wall-clock limit in `config`, by stage name, and the default under `default`,
/// each in whole seconds, rounded up.
pub fn limits(config: &RunnerConfig) -> Map<String, Value> {
    let mut limits = Map::new();
    for stage in Stage::ALL {
        limits.insert(
            stage.name().to_owned(),
            Value::from(seconds(config.wall_clock(stage))),
        );
    }
    limits.insert(
        "default".to_owned(),
        Value::from(seconds(DEFAULT_WALL_CLOCK)),
    );
    limits
}

/// `limit` in whole seconds, rounded up.
fn seconds(limit: Duration) -> u64 {
    let whole = limit.as_secs();
    if limit.subsec_nanos() > 0 {
        whole.saturating_add(1)
    } else {
        whole
    }
}

/// Runs the tool on `argv`, the arguments after `tool wall-clock` exactly as given, with
/// `work_dir` the runner directory. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    work_dir: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match text(argv, work_dir) {
        Ok(text) => {
            let _ = writeln!(stdout, "{text}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "wall-clock: {unusable}");
            Err(unusable)
        }
    }
}

/// The JSON line the tool prints.
fn text(argv: &[OsString], work_dir: &Path) -> Result<String, Unusable> {
    if !argv.is_empty() {
        return Err(Unusable::new(USAGE));
    }
    let config = runner_dir::read_config(work_dir).map_err(|err| Unusable::new(chain(&err)))?;
    serde_json::to_string(&limits(&config))
        .map_err(|err| Unusable::new(format!("cannot encode the limits: {err}")))
}

/// `error` and its sources, each after a `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}
