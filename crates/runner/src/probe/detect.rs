//! The four detection methods a definition's `detect` list may hold.
//!
//! - **`command`:** `sh -c <command>` through [`usage::run`], with its standard error kept. On
//!   exit 0 only, the first group of `version_regex` over the standard output, and then over the
//!   standard error, is the version.
//! - **`path`:** a leading `~/` is expanded from the setup's `HOME`. A literal path is known when
//!   something exists there; a glob is walked from its literal prefix, without following symbolic
//!   links, until an entry matches or the deadline passes. A match is known, with no version.
//! - **`env`:** known, with no version, when the setup's environment sets the variable to
//!   something.
//! - **`script`:** `sh -c <script>` through [`usage::run`]. On exit 0, its standard output is
//!   the domain [`ProbeValue`] in its JSON form: `"unknown"`, or `{"known": {"version": …,
//!   "facts": {…}}}` with facts that are booleans, integers or strings. Any other output is
//!   `unknown`.
//!
//! The methods are tried in their order within the definition's one timeout: the first that finds
//! the capability gives the value, and none gives `unknown`. A failure, a timeout or output that
//! does not read is `unknown`, never an error.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mintswarm_config::{DetectMethod, ProbeDefinition};
use mintswarm_domain::probe::ProbeValue;
use mintswarm_rules::glob::Glob;
use regex::Regex;

use crate::harness::usage::{self, Exit, Setup};

/// The characters that make a `path` a glob.
const GLOB_CHARS: [char; 2] = ['*', '?'];

/// How far off a deadline is when a definition's timeout does not fit after now: a year.
const FAR: Duration = Duration::from_secs(365 * 24 * 3600);

/// The deadline `timeout` from now; [`FAR`] from now when the sum overflows, as a timeout of
/// `1e19` seconds, which a definition may give, does.
pub(super) fn deadline(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout)
        .or_else(|| now.checked_add(FAR))
        .unwrap_or(now)
}

/// What `definition` finds with the setup's environment, before `deadline`.
pub(super) async fn detect(
    definition: &ProbeDefinition,
    deadline: Instant,
    setup: &Setup,
) -> ProbeValue {
    for method in definition.detect() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let setup = Setup {
            deadline: left,
            keep_stderr: true,
            ..setup.clone()
        };
        let value = match method {
            DetectMethod::Command {
                command,
                version_regex,
            } => run_command(command, version_regex, &setup).await,
            DetectMethod::Path { path } => {
                let pattern = path.clone();
                let environment = setup.environment.clone();
                tokio::task::spawn_blocking(move || find_path(&pattern, &environment, deadline))
                    .await
                    .unwrap_or(ProbeValue::Unknown)
            }
            DetectMethod::Env { env } => env_value(env, &setup.environment),
            DetectMethod::Script { script } => run_script(script, &setup).await,
        };
        if matches!(value, ProbeValue::Known { .. }) {
            return value;
        }
    }
    ProbeValue::Unknown
}

/// A known value with `version` and no facts.
fn known(version: Option<String>) -> ProbeValue {
    ProbeValue::Known {
        version,
        facts: BTreeMap::new(),
    }
}

/// The `command` method.
async fn run_command(command: &str, version_regex: &str, setup: &Setup) -> ProbeValue {
    // The definition was checked for shape only; a regex that does not compile finds nothing.
    let Ok(regex) = Regex::new(version_regex) else {
        return ProbeValue::Unknown;
    };
    let run = usage::run("sh", &["-c", command], setup).await;
    if run.exit != Exit::Status(Some(0)) {
        return ProbeValue::Unknown;
    }
    [&run.raw.stdout, &run.raw.stderr]
        .into_iter()
        .find_map(|stream| {
            let text = String::from_utf8_lossy(stream);
            let version = regex.captures(&text)?.get(1)?.as_str().to_owned();
            (!version.is_empty()).then(|| known(Some(version)))
        })
        .unwrap_or(ProbeValue::Unknown)
}

/// The `env` method.
fn env_value(name: &str, environment: &BTreeMap<OsString, OsString>) -> ProbeValue {
    match environment.get(&OsString::from(name)) {
        Some(value) if !value.is_empty() => known(None),
        _ => ProbeValue::Unknown,
    }
}

/// The `script` method.
async fn run_script(script: &str, setup: &Setup) -> ProbeValue {
    let run = usage::run("sh", &["-c", script], setup).await;
    if run.exit != Exit::Status(Some(0)) {
        return ProbeValue::Unknown;
    }
    let text = String::from_utf8_lossy(&run.raw.stdout);
    serde_json::from_str(text.trim()).unwrap_or(ProbeValue::Unknown)
}

/// The `path` method, walking no longer than `deadline`.
fn find_path(
    pattern: &str,
    environment: &BTreeMap<OsString, OsString>,
    deadline: Instant,
) -> ProbeValue {
    let Some(pattern) = expand_home(pattern, environment) else {
        return ProbeValue::Unknown;
    };
    if !pattern.starts_with('/') {
        // Probes run in `/`, so a relative path names nothing a definition can mean.
        return ProbeValue::Unknown;
    }
    let found = match pattern.find(GLOB_CHARS) {
        None => Path::new(&pattern).symlink_metadata().is_ok(),
        Some(first) => {
            // The literal prefix up to its last `/` is where the walk starts.
            let root = &pattern[..=pattern[..first].rfind('/').unwrap_or(0)];
            let depth = if pattern.contains("**") {
                usize::MAX
            } else {
                pattern[root.len()..].matches('/').count() + 1
            };
            walk(&PathBuf::from(root), &Glob::new(&pattern), depth, deadline)
        }
    };
    if found {
        known(None)
    } else {
        ProbeValue::Unknown
    }
}

/// `pattern` with a leading `~/` replaced by the environment's `HOME`; `None` when it has none.
fn expand_home(pattern: &str, environment: &BTreeMap<OsString, OsString>) -> Option<String> {
    let Some(rest) = pattern.strip_prefix("~/") else {
        return Some(pattern.to_owned());
    };
    let home = environment.get(&OsString::from("HOME"))?.to_str()?;
    if home.is_empty() {
        return None;
    }
    Some(format!("{}/{rest}", home.trim_end_matches('/')))
}

/// Whether an entry at most `depth` levels below `dir` matches `glob`, looking until `deadline`.
fn walk(dir: &Path, glob: &Glob, depth: usize, deadline: Instant) -> bool {
    if depth == 0 || Instant::now() >= deadline {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        if Instant::now() >= deadline {
            return false;
        }
        let path = entry.path();
        if path.to_str().is_some_and(|text| glob.matches(text)) {
            return true;
        }
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            subdirs.push(path);
        }
    }
    subdirs
        .iter()
        .any(|subdir| walk(subdir, glob, depth - 1, deadline))
}
