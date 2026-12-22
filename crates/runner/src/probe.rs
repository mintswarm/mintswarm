//! The capability probe engine: what this machine can run, found by running the probe
//! definitions, and reported to the plane.
//!
//! - **Definitions.** Three sources, merged by id with [`merge`], a later one replacing an
//!   earlier: the built-ins embedded from `defaults/probes/` ([`builtin`]), the machine's in the
//!   runner directory's [`PROBES_DIR`] ([`machine`]), and the repository's in
//!   [`REPOSITORY_PROBES`], read from the trusted store at a commit the caller names, never from
//!   a worktree ([`repository`]). A file that does not read or parse is skipped with a warning,
//!   and so is a whole source that defines one id twice; nothing stops the runner.
//! - **Running.** [`run`] runs every merged definition at once on the current runtime, each with
//!   its own timeout and the four detection methods (`detect`), and stamps each result with its namespaced id
//!   `<kind>.<id>`, its source (`builtin`, `machine` or `repository`) and `observed_at`. A
//!   harness probe that finds its harness adds the login facts within what is left of its own
//!   timeout ([`harness`]), so no probe outlasts its timeout and the run lasts at most the
//!   longest one. A probe that fails or times out is `unknown`, never an error. [`probe`] adds
//!   the model probes and gives the [`Capabilities`] a `Hello` carries.
//! - **Change.** [`digest`] and the store's change flag compare the id, the source and the
//!   result, never `observed_at`, so a run that finds the same values changes nothing.
//! - **Schedule.** The daemon probes at its start, before the memory store's clone opens with the
//!   `tool.git` result, and then every [`PROBE_INTERVAL`] in a [`Timer`], which publishes the
//!   capabilities only when the store reports a change. `mintswarm-runner probe` probes on
//!   demand.
//!
//! A command or script runs as the usage poll's CLIs run ([`crate::harness::usage::run`]): with only the
//! setup's few variables, in `/`, in a process group of its own that is ended at the deadline.
//! A script prints the domain [`ProbeValue`] JSON form, which is also the form the store keeps.

mod detect;
pub mod harness;
mod json;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mintswarm_config::{
    ProbeDefinition, ProbeOrigin, load_probe_definition, merge_probe_definitions,
};
use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::probe::{Fact, ProbeKind, ProbeValue};
use mintswarm_domain::vcs::Vcs;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{self as wire, ProbeResult, probe_result};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::{self, JoinError, JoinHandle, JoinSet};

use crate::exec::store::{Store, StoreError};
use crate::harness::usage::Setup;
use crate::runner_dir::PROBES_DIR;

/// How long the daemon waits between two runs of its probes.
pub const PROBE_INTERVAL: Duration = Duration::from_secs(6 * 3600);

/// The repository's probe definitions, a directory of its tree.
pub const REPOSITORY_PROBES: &str = ".mintswarm/probes";

/// The built-in definitions, by file name.
const BUILTIN: [(&str, &str); 11] = [
    (
        "bash.yaml",
        include_str!("../../../defaults/probes/bash.yaml"),
    ),
    (
        "claude.yaml",
        include_str!("../../../defaults/probes/claude.yaml"),
    ),
    (
        "cxx.yaml",
        include_str!("../../../defaults/probes/cxx.yaml"),
    ),
    (
        "dart.yaml",
        include_str!("../../../defaults/probes/dart.yaml"),
    ),
    (
        "flutter.yaml",
        include_str!("../../../defaults/probes/flutter.yaml"),
    ),
    (
        "git.yaml",
        include_str!("../../../defaults/probes/git.yaml"),
    ),
    (
        "node.yaml",
        include_str!("../../../defaults/probes/node.yaml"),
    ),
    (
        "pnpm.yaml",
        include_str!("../../../defaults/probes/pnpm.yaml"),
    ),
    (
        "python.yaml",
        include_str!("../../../defaults/probes/python.yaml"),
    ),
    (
        "rust.yaml",
        include_str!("../../../defaults/probes/rust.yaml"),
    ),
    (
        "xcode.yaml",
        include_str!("../../../defaults/probes/xcode.yaml"),
    ),
];

/// One source's definitions, each with the name of its file.
pub type Definitions = Vec<(String, ProbeDefinition)>;

/// The merged definitions by id, each with the source it came from.
pub type Merged = BTreeMap<String, (ProbeOrigin, ProbeDefinition)>;

/// What the probes found: every result, sorted by id, and the harnesses found among them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capabilities {
    /// Every result, sorted by id.
    pub results: Vec<ProbeResult>,
    /// The harnesses `runner.yaml` enables whose probe found them.
    pub harnesses: Vec<wire::Harness>,
}

impl Capabilities {
    /// The result `id`, if there is one.
    pub fn result(&self, id: &str) -> Option<&ProbeResult> {
        self.results.iter().find(|result| result.id == id)
    }
}

/// Writes one warning line; a log that cannot be written leaves the probes running.
fn warn(log: &mut dyn Write, line: std::fmt::Arguments<'_>) {
    let _ = writeln!(log, "mintswarm-runner: probes: {line}");
    let _ = log.flush();
}

/// The built-in definitions. Each parses, which a test checks.
pub fn builtin() -> Definitions {
    BUILTIN
        .iter()
        .filter_map(|(name, text)| {
            load_probe_definition(text)
                .ok()
                .map(|definition| ((*name).to_owned(), definition))
        })
        .collect()
}

/// The machine's definitions: the `*.yaml` files of `runner_dir`'s [`PROBES_DIR`], by name. A
/// missing directory has none; a file that cannot be read or parsed is skipped with a warning.
pub fn machine(runner_dir: &Path, log: &mut dyn Write) -> Definitions {
    let dir = runner_dir.join(PROBES_DIR);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            warn(log, format_args!("cannot list {}: {err}", dir.display()));
            return Vec::new();
        }
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.ends_with(".yaml").then(|| (name, entry.path()))
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|(name, path)| {
            let parsed = std::fs::read_to_string(&path)
                .map_err(|err| err.to_string())
                .and_then(|text| load_probe_definition(&text).map_err(|err| err.to_string()));
            match parsed {
                Ok(definition) => Some((name, definition)),
                Err(err) => {
                    warn(log, format_args!("skipped {}: {err}", path.display()));
                    None
                }
            }
        })
        .collect()
}

/// The repository's definitions: the `*.yaml` files directly in [`REPOSITORY_PROBES`] of
/// `commit`'s tree in `vcs`, the trusted store. A file that cannot be read or parsed is skipped
/// with a warning, and a tree that cannot be listed gives none.
pub fn repository<V: Vcs>(vcs: &V, commit: &RevId, log: &mut dyn Write) -> Definitions {
    let entries = match vcs.list_tree(commit) {
        Ok(entries) => entries,
        Err(err) => {
            warn(
                log,
                format_args!("cannot list the tree of {}: {err}", commit.0),
            );
            return Vec::new();
        }
    };
    let prefix = format!("{REPOSITORY_PROBES}/");
    entries
        .into_iter()
        .filter_map(|entry| {
            let path = String::from_utf8(entry.path.0.clone()).ok()?;
            let name = path.strip_prefix(&prefix)?;
            (name.ends_with(".yaml") && !name.contains('/')).then(|| (name.to_owned(), entry.path))
        })
        .filter_map(|(name, path)| {
            let parsed = match vcs.read_blob(commit, &path) {
                Ok(Some(bytes)) => String::from_utf8(bytes)
                    .map_err(|_| "it is not UTF-8".to_owned())
                    .and_then(|text| load_probe_definition(&text).map_err(|err| err.to_string())),
                Ok(None) => Err("it is not a file".to_owned()),
                Err(err) => Err(err.to_string()),
            };
            match parsed {
                Ok(definition) => Some((name, definition)),
                Err(err) => {
                    warn(
                        log,
                        format_args!("skipped {REPOSITORY_PROBES}/{name}: {err}"),
                    );
                    None
                }
            }
        })
        .collect()
}

/// The three sources merged by id. A source that defines an id twice is dropped whole, with a
/// warning, and the others are merged without it.
pub fn merge(
    builtin: &[(String, ProbeDefinition)],
    machine: &[(String, ProbeDefinition)],
    repository: &[(String, ProbeDefinition)],
    log: &mut dyn Write,
) -> Merged {
    let builtin = usable(ProbeOrigin::Builtin, builtin, log);
    let machine = usable(ProbeOrigin::Machine, machine, log);
    let repository = usable(ProbeOrigin::Repository, repository, log);
    // Each source has distinct ids now, which is all the merge refuses.
    merge_probe_definitions(builtin, machine, repository).unwrap_or_default()
}

/// `source`, or none with a warning when it defines an id twice.
fn usable<'s>(
    origin: ProbeOrigin,
    source: &'s [(String, ProbeDefinition)],
    log: &mut dyn Write,
) -> &'s [(String, ProbeDefinition)] {
    match merge_probe_definitions(source, &[], &[]) {
        Ok(_) => source,
        Err(err) => {
            warn(log, format_args!("the {origin} probes are not used: {err}"));
            &[]
        }
    }
}

/// The built-in and machine definitions of `runner_dir`, merged: what the daemon and
/// `mintswarm-runner probe` run while no job loop names a repository commit.
pub fn local(runner_dir: &Path, log: &mut dyn Write) -> Merged {
    merge(&builtin(), &machine(runner_dir, log), &[], log)
}

/// Runs every definition of `merged` at once on the current runtime, with the CLIs and
/// variables of `setup`, and gives their results sorted by id. A probe whose task panics reports
/// `unknown`, with a warning to `log`.
pub async fn run(merged: &Merged, setup: &Setup, log: &mut (dyn Write + Send)) -> Vec<ProbeResult> {
    let mut running = JoinSet::new();
    let mut tasks = HashMap::new();
    for (origin, definition) in merged.values() {
        let (origin, definition, setup) = (*origin, definition.clone(), setup.clone());
        let id = format!("{}.{}", definition.kind(), definition.id());
        let source = origin.name().to_owned();
        let task = running.spawn({
            let (id, source) = (id.clone(), source.clone());
            async move {
                let deadline = detect::deadline(definition.timeout());
                let mut value = detect::detect(&definition, deadline, &setup).await;
                if definition.kind() == ProbeKind::Harness {
                    harness::add_login(definition.id(), &mut value, deadline, &setup).await;
                }
                stamped(id, source, value)
            }
        });
        tasks.insert(task.id(), (id, source));
    }
    let mut results = Vec::new();
    while let Some(done) = running.join_next_with_id().await {
        results.extend(settled(done, &tasks, log));
    }
    results.sort_by(|a, b| a.id.cmp(&b.id));
    results
}

/// The result `id` from `source` with `value`, observed now.
fn stamped(id: String, source: String, value: ProbeValue) -> ProbeResult {
    ProbeResult {
        id,
        source,
        observed_at: Some(Timestamp::from(SystemTime::now())),
        result: Some(result_of(value)),
    }
}

/// What a finished probe task gives. A task that panicked or was cancelled gives `unknown` for
/// its probe, which `tasks` names by task id, with a warning; one `tasks` does not name gives
/// nothing but the warning.
fn settled(
    done: Result<(task::Id, ProbeResult), JoinError>,
    tasks: &HashMap<task::Id, (String, String)>,
    log: &mut dyn Write,
) -> Option<ProbeResult> {
    let error = match done {
        Ok((_, result)) => return Some(result),
        Err(error) => error,
    };
    let how = if error.is_panic() {
        "panicked"
    } else {
        "was cancelled"
    };
    let Some((id, source)) = tasks.get(&error.id()) else {
        warn(
            log,
            format_args!("a probe task {how}, and its probe is not known"),
        );
        return None;
    };
    warn(
        log,
        format_args!("the probe {id} {how}; it reports unknown"),
    );
    Some(stamped(id.clone(), source.clone(), ProbeValue::Unknown))
}

/// Runs `merged` and adds the harnesses' facts and model probes; the harnesses listed are those
/// of `enabled` that were found.
pub async fn probe(
    merged: &Merged,
    enabled: &[Harness],
    setup: &Setup,
    log: &mut (dyn Write + Send),
) -> Capabilities {
    let mut results = run(merged, setup, log).await;
    let harnesses = harness::enrich(&mut results, enabled);
    Capabilities { results, harnesses }
}

/// The lowercase hex sha256 of `results`, sorted by id, each as its id, source and result
/// without `observed_at`; the sha256 of nothing for no results.
pub fn digest(results: &[ProbeResult]) -> String {
    let mut sorted: Vec<&ProbeResult> = results.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let mut hasher = Sha256::new();
    for result in sorted {
        for part in [&result.id, &result.source, &value_json(result)] {
            hasher.update(part.as_bytes());
            hasher.update([0]);
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The result of `result` as the domain [`ProbeValue`]; a result with none is `unknown`, and a
/// fact with no value is left out.
pub fn value_of(result: &ProbeResult) -> ProbeValue {
    let Some(probe_result::Result::Known(known)) = &result.result else {
        return ProbeValue::Unknown;
    };
    let facts = known
        .facts
        .iter()
        .filter_map(|(name, fact)| {
            let fact = match fact.value.as_ref()? {
                probe_result::fact::Value::Flag(flag) => Fact::Bool(*flag),
                probe_result::fact::Value::Integer(integer) => Fact::Integer(*integer),
                probe_result::fact::Value::Text(text) => Fact::Text(text.clone()),
            };
            Some((name.clone(), fact))
        })
        .collect();
    ProbeValue::Known {
        version: known.version.clone(),
        facts,
    }
}

/// The wire result of the domain `value`.
pub fn result_of(value: ProbeValue) -> probe_result::Result {
    match value {
        ProbeValue::Unknown => probe_result::Result::Unknown(probe_result::Unknown {}),
        ProbeValue::Known { version, facts } => probe_result::Result::Known(probe_result::Known {
            version,
            facts: facts
                .into_iter()
                .map(|(name, fact)| {
                    let value = match fact {
                        Fact::Bool(flag) => probe_result::fact::Value::Flag(flag),
                        Fact::Integer(integer) => probe_result::fact::Value::Integer(integer),
                        Fact::Text(text) => probe_result::fact::Value::Text(text),
                    };
                    (name, probe_result::Fact { value: Some(value) })
                })
                .collect(),
        }),
    }
}

/// The result of `result` in the domain [`ProbeValue`] JSON form.
pub fn value_json(result: &ProbeResult) -> String {
    // A ProbeValue always serialises: its keys are strings and its values plain.
    serde_json::to_string(&value_of(result)).unwrap_or_default()
}

/// One scheduled run: probes the built-in and machine definitions of `runner_dir`, records the
/// results in `store` from a blocking task, and publishes the capabilities only when the store
/// reports a change. Gives whether it published.
///
/// # Errors
///
/// The store's error when the results cannot be recorded; nothing is published then.
pub async fn cycle(
    runner_dir: &Path,
    enabled: &[Harness],
    setup: &Setup,
    store: &Arc<Mutex<Store>>,
    publish: &watch::Sender<Capabilities>,
    log: &mut (dyn Write + Send),
) -> Result<bool, StoreError> {
    let merged = local(runner_dir, log);
    let capabilities = probe(&merged, enabled, setup, log).await;
    let store = Arc::clone(store);
    let results = capabilities.results.clone();
    let changed = tokio::task::spawn_blocking(move || {
        store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_probes(&results)
    })
    .await
    .unwrap_or_else(|_| {
        // The results still stand; the next run records them.
        warn(
            log,
            format_args!("the task recording the results panicked; nothing recorded"),
        );
        Ok(false)
    })?;
    if changed {
        publish.send_replace(capabilities);
    }
    Ok(changed)
}

/// The daemon's probe timer: a task that probes every interval and publishes what changed.
/// Dropping it kills a probe under way at once.
#[derive(Debug)]
pub struct Timer {
    stop: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl Timer {
    /// Starts the task on the current tokio runtime. It probes `runner_dir`'s definitions
    /// `interval` from now and after each run, with the CLIs and variables of `environment`,
    /// records to `store`, publishes to `publish` and logs to `log`.
    pub fn spawn(
        runner_dir: PathBuf,
        enabled: Vec<Harness>,
        interval: Duration,
        environment: BTreeMap<OsString, OsString>,
        store: Arc<Mutex<Store>>,
        publish: watch::Sender<Capabilities>,
        mut log: impl Write + Send + 'static,
    ) -> Timer {
        let (stop, stopped) = watch::channel(false);
        let setup = Setup {
            stop: Some(stopped.clone()),
            ..Setup::new(environment)
        };
        let task = tokio::spawn(async move {
            let mut stopped = stopped;
            loop {
                tokio::select! {
                    _ = stopped.wait_for(|stopped| *stopped) => return,
                    () = tokio::time::sleep(interval) => {}
                }
                let ran = cycle(&runner_dir, &enabled, &setup, &store, &publish, &mut log).await;
                if let Err(err) = ran {
                    warn(&mut log, format_args!("cannot record the results: {err}"));
                }
            }
        });
        Timer {
            stop,
            task: Some(task),
        }
    }

    /// Sets the stop signal, which ends a probe under way gently, waits at most `grace` for the
    /// task and aborts it after that.
    pub async fn shutdown(&mut self, grace: Duration) {
        self.stop.send_replace(true);
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            task.abort();
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
