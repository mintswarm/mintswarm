//! Tests of the probe engine: the built-ins, the four methods against `sh` and stand-in CLIs on a
//! `PATH` of their own, the three sources and their merge, the digest, a timer cycle over a real
//! store, and the harness enrichment with the plane's `misfit` over it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mintswarm_config::{ProbeOrigin, load_probe_definition};
use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_domain::ids::{ProjectId, RevId, RunnerId};
use mintswarm_domain::plane::{HarnessInfo, RunnerMode, RunnerState};
use mintswarm_domain::probe::{Fact, ProbeValue};
use mintswarm_proto::job::assignment::{Requirements, RunnerPresence, misfit};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};
use tempfile::TempDir;
use tokio::sync::watch;

use super::*;
use crate::exec::git::GitStore;
use crate::exec::git::tests::{fixture_command, fixture_git, git_probe, run_fixture};
use crate::exec::store::{OutboxMode, Store, SystemClock};

/// What a signed-in Claude Code answers to `auth status --json`, as the recording shows it.
const SIGNED_IN: &str =
    r#"{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": "x"}"#;

/// Runs the new stand-in `file` once, outside any probe's timeout: a host may check a new
/// executable at its first run, which can take seconds on a loaded machine.
fn warm(file: &std::path::Path) {
    let _ = std::process::Command::new(file)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// A directory of stand-in CLIs, put before `/bin` and `/usr/bin` on the `PATH`, and a home.
struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> World {
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir(tmp.path().join("bin")).unwrap();
        std::fs::create_dir(tmp.path().join("home")).unwrap();
        World { tmp }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// Writes the stand-in `name`, a shell script running `body`.
    fn script(&self, name: &str, body: &str) {
        let file = self.tmp.path().join("bin").join(name);
        std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        warm(&file);
    }

    /// The stand-in `claude` of the recording: its version, and a signed-in subscription.
    fn claude(&self) {
        self.script(
            "claude",
            &format!(
                "case $1 in\n  --version) echo '2.1.330 (Claude Code)' ;;\n  auth) echo '{SIGNED_IN}' ;;\n  *) exit 1 ;;\nesac"
            ),
        );
    }

    fn setup(&self) -> Setup {
        let path = format!("{}:/bin:/usr/bin", self.tmp.path().join("bin").display());
        let environment = BTreeMap::from([
            (OsString::from("PATH"), OsString::from(path)),
            (
                OsString::from("HOME"),
                self.tmp.path().join("home").into_os_string(),
            ),
        ]);
        Setup::new(environment)
    }
}

/// The definitions `(origin, yaml)` merged by hand, each under its own id.
fn merged(definitions: &[(ProbeOrigin, &str)]) -> Merged {
    definitions
        .iter()
        .map(|(origin, text)| {
            let definition = load_probe_definition(text).unwrap();
            (definition.id().to_owned(), (*origin, definition))
        })
        .collect()
}

/// A `tool` definition `id` that runs `command` and reads a dotted version after `v`.
fn tool(id: &str, command: &str, timeout: f64) -> String {
    format!(
        "id: {id}\nkind: tool\ndetect:\n  - command: \"{command}\"\n    version_regex: 'v(\\d+(?:\\.\\d+)*)'\ntimeout: {timeout}\n"
    )
}

/// The result `id` of `results`.
fn find<'r>(results: &'r [ProbeResult], id: &str) -> &'r ProbeResult {
    results
        .iter()
        .find(|result| result.id == id)
        .unwrap_or_else(|| panic!("{id} in {results:?}"))
}

fn version(value: &ProbeValue) -> Option<&str> {
    match value {
        ProbeValue::Known { version, .. } => version.as_deref(),
        ProbeValue::Unknown => None,
    }
}

#[test]
fn every_builtin_parses_and_has_a_unique_id() {
    let builtin = builtin();
    assert_eq!(builtin.len(), BUILTIN.len());
    let ids: std::collections::BTreeSet<&str> = builtin
        .iter()
        .map(|(_, definition)| definition.id())
        .collect();
    assert_eq!(ids.len(), builtin.len());
    for (name, definition) in &builtin {
        assert_eq!(name, &format!("{}.yaml", definition.id()));
    }
    let merged = merge(&builtin, &[], &[], &mut Vec::new());
    assert_eq!(merged.len(), builtin.len());
    let namespaces: Vec<String> = merged
        .values()
        .map(|(_, definition)| format!("{}.{}", definition.kind(), definition.id()))
        .collect();
    for expected in ["tool.git", "harness.claude", "toolchain.xcode"] {
        assert!(namespaces.iter().any(|id| id == expected), "{namespaces:?}");
    }
}

#[test]
fn the_builtin_regexes_read_the_recorded_outputs() {
    let regex = |id: &str| {
        let (_, definition) = builtin()
            .into_iter()
            .find(|(_, definition)| definition.id() == id)
            .unwrap();
        let mintswarm_config::DetectMethod::Command { version_regex, .. } =
            definition.detect()[0].clone()
        else {
            panic!("{id} runs a command");
        };
        regex::Regex::new(&version_regex).unwrap()
    };
    let read = |id: &str, output: &str| {
        regex(id)
            .captures(output)
            .and_then(|captures| captures.get(1))
            .map(|found| found.as_str().to_owned())
    };
    for (id, output, expected) in [
        ("git", "git version 2.56.1\n", "2.56.1"),
        ("claude", "2.1.330 (Claude Code)\n", "2.1.330"),
        (
            "bash",
            "GNU bash, version 5.2.37(1)-release (x86_64-pc-linux-gnu)\n",
            "5.2.37",
        ),
        ("pnpm", "10.12.1\n", "10.12.1"),
        ("rust", "rustc 1.92.0 (ded5c06cf 2025-12-08)\n", "1.92.0"),
        ("node", "v25.2.0\n", "25.2.0"),
        ("python", "Python 3.11.6\n", "3.11.6"),
        (
            "cxx",
            "Apple clang version 17.0.0 (clang-1700.4.4.1)\nTarget: arm64\n",
            "17.0.0",
        ),
        ("cxx", "Ubuntu clang version 18.1.3 (1ubuntu1)\n", "18.1.3"),
        (
            "cxx",
            "c++ (Ubuntu 13.2.0-4ubuntu3) 13.2.0\nCopyright (C) 2023\n",
            "13.2.0",
        ),
        ("cxx", "c++ (GCC) 14.2.1 20240910\n", "14.2.1"),
        (
            "flutter",
            "Flutter 3.24.0 • channel stable • https://github.com/flutter/flutter.git\n",
            "3.24.0",
        ),
        (
            "dart",
            "Dart SDK version: 3.12.2 (stable) on \"macos_arm64\"\n",
            "3.12.2",
        ),
        ("xcode", "Xcode 26.1.1\nBuild version 17B100\n", "26.1.1"),
    ] {
        assert_eq!(
            read(id, output).as_deref(),
            Some(expected),
            "{id}: {output}"
        );
    }
}

#[tokio::test]
async fn a_command_exiting_non_zero_reports_unknown() {
    let world = World::new();
    let merged = merged(&[(
        ProbeOrigin::Builtin,
        &tool("failing", "echo v1.2; exit 3", 5.0),
    )]);
    let results = run(&merged, &world.setup(), &mut Vec::new()).await;
    assert_eq!(
        value_of(find(&results, "tool.failing")),
        ProbeValue::Unknown
    );
}

#[tokio::test]
async fn a_command_with_no_match_reports_unknown() {
    let world = World::new();
    let merged = merged(&[(
        ProbeOrigin::Builtin,
        &tool("quiet", "echo no version here", 5.0),
    )]);
    let results = run(&merged, &world.setup(), &mut Vec::new()).await;
    assert_eq!(value_of(find(&results, "tool.quiet")), ProbeValue::Unknown);
}

#[tokio::test]
async fn a_command_reads_its_version_from_stderr_too() {
    let world = World::new();
    let merged = merged(&[(ProbeOrigin::Builtin, &tool("noisy", "echo v4.5.6 >&2", 5.0))]);
    let results = run(&merged, &world.setup(), &mut Vec::new()).await;
    assert_eq!(
        version(&value_of(find(&results, "tool.noisy"))),
        Some("4.5.6")
    );
}

#[tokio::test]
async fn a_command_past_its_timeout_reports_unknown_while_the_others_report() {
    let world = World::new();
    let merged = merged(&[
        (ProbeOrigin::Builtin, &tool("hang", "sleep 30", 0.2)),
        (ProbeOrigin::Machine, &tool("quick", "echo v1.2.3", 5.0)),
    ]);
    let started = Instant::now();
    let results = run(&merged, &world.setup(), &mut Vec::new()).await;
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(value_of(find(&results, "tool.hang")), ProbeValue::Unknown);
    let quick = find(&results, "tool.quick");
    assert_eq!(version(&value_of(quick)), Some("1.2.3"));
    assert_eq!(quick.source, "machine");
    assert!(quick.observed_at.is_some());
}

#[tokio::test]
async fn a_timeout_too_long_for_a_deadline_still_reports() {
    let world = World::new();
    // As written in YAML: 1e19 seconds, which overflows an `Instant`.
    let huge =
        |id: &str, command: &str| tool(id, command, 1.0).replace("timeout: 1\n", "timeout: 1e19\n");
    let (failing, found) = (huge("failing", "exit 1"), huge("found", "echo v2.0"));
    assert!(failing.contains("timeout: 1e19"), "{failing}");
    let merged = merged(&[
        (ProbeOrigin::Builtin, &failing),
        (ProbeOrigin::Builtin, &found),
    ]);
    let results = run(&merged, &world.setup(), &mut Vec::new()).await;
    assert_eq!(
        value_of(find(&results, "tool.failing")),
        ProbeValue::Unknown
    );
    assert_eq!(
        version(&value_of(find(&results, "tool.found"))),
        Some("2.0")
    );
}

#[tokio::test]
async fn a_probe_task_that_panics_reports_unknown() {
    let mut running = JoinSet::new();
    let task = running.spawn(async {
        panic!("a probe task that panics");
        #[allow(unreachable_code)]
        stamped(String::new(), String::new(), ProbeValue::Unknown)
    });
    let tasks = HashMap::from([(task.id(), ("tool.broken".to_owned(), "machine".to_owned()))]);
    let done = running.join_next_with_id().await.unwrap();
    let mut log = Vec::new();
    let result = settled(done, &tasks, &mut log).expect("a result for the panicked probe");
    assert_eq!(result.id, "tool.broken");
    assert_eq!(result.source, "machine");
    assert!(result.observed_at.is_some());
    assert_eq!(value_of(&result), ProbeValue::Unknown);
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("tool.broken panicked"), "{log}");

    // A task the map does not name gives only the warning.
    let mut running = JoinSet::new();
    running.spawn(async {
        panic!("an unknown task that panics");
        #[allow(unreachable_code)]
        stamped(String::new(), String::new(), ProbeValue::Unknown)
    });
    let done = running.join_next_with_id().await.unwrap();
    let mut log = Vec::new();
    assert!(settled(done, &HashMap::new(), &mut log).is_none());
    assert!(!log.is_empty());
}

#[tokio::test]
async fn a_script_printing_the_known_form_reports_its_version_and_facts() {
    let world = World::new();
    let definition = r#"
id: engine
kind: engine
detect:
  - script: 'echo ''{"known": {"version": "5.4", "facts": {"gpu": true, "cores": 8, "api": "vulkan"}}}'''
"#;
    let results = run(
        &merged(&[(ProbeOrigin::Repository, definition)]),
        &world.setup(),
        &mut Vec::new(),
    )
    .await;
    let engine = find(&results, "engine.engine");
    assert_eq!(engine.source, "repository");
    assert_eq!(
        value_of(engine),
        ProbeValue::Known {
            version: Some("5.4".to_owned()),
            facts: BTreeMap::from([
                ("api".to_owned(), Fact::Text("vulkan".to_owned())),
                ("cores".to_owned(), Fact::Integer(8)),
                ("gpu".to_owned(), Fact::Bool(true)),
            ]),
        }
    );
}

#[tokio::test]
async fn a_script_printing_a_float_fact_reports_unknown() {
    let world = World::new();
    let definition = r#"
id: engine
kind: engine
detect:
  - script: 'echo ''{"known": {"facts": {"load": 1.5}}}'''
"#;
    let results = run(
        &merged(&[(ProbeOrigin::Builtin, definition)]),
        &world.setup(),
        &mut Vec::new(),
    )
    .await;
    assert_eq!(
        value_of(find(&results, "engine.engine")),
        ProbeValue::Unknown
    );
}

#[tokio::test]
async fn the_path_and_env_methods_report_known_without_a_version() {
    let world = World::new();
    std::fs::create_dir_all(world.root().join("home/sdk/7.1/bin")).unwrap();
    std::fs::write(world.root().join("home/sdk/7.1/bin/tool"), "").unwrap();
    let mut setup = world.setup();
    setup
        .environment
        .insert(OsString::from("SDK_ROOT"), OsString::from("/opt/sdk"));
    let merged = merged(&[
        (
            ProbeOrigin::Builtin,
            "id: literal\nkind: tool\ndetect:\n  - path: ~/sdk/7.1/bin/tool\n",
        ),
        (
            ProbeOrigin::Builtin,
            "id: glob\nkind: tool\ndetect:\n  - path: ~/sdk/*/bin/tool\n",
        ),
        (
            ProbeOrigin::Builtin,
            "id: deep\nkind: tool\ndetect:\n  - path: ~/**/tool\n",
        ),
        (
            ProbeOrigin::Builtin,
            "id: missing\nkind: tool\ndetect:\n  - path: ~/sdk/*/lib/tool\n",
        ),
        (
            ProbeOrigin::Builtin,
            "id: variable\nkind: service\ndetect:\n  - env: SDK_ROOT\n",
        ),
        (
            ProbeOrigin::Builtin,
            "id: unset\nkind: service\ndetect:\n  - env: NOT_SET\n  - path: ~/nowhere\n",
        ),
    ]);
    let results = run(&merged, &setup, &mut Vec::new()).await;
    let found = ProbeValue::Known {
        version: None,
        facts: BTreeMap::new(),
    };
    for id in ["tool.literal", "tool.glob", "tool.deep", "service.variable"] {
        assert_eq!(value_of(find(&results, id)), found, "{id}");
    }
    for id in ["tool.missing", "service.unset"] {
        assert_eq!(value_of(find(&results, id)), ProbeValue::Unknown, "{id}");
    }
}

/// A runner directory of mode 0700 holding `probes/git.yaml`, which reads `version` from `echo`, and a
/// `probes/broken.yaml` that does not parse.
fn runner_dir_with_machine_git(version: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("runner");
    let probes = dir.join(crate::runner_dir::PROBES_DIR);
    std::fs::create_dir_all(&probes).unwrap();
    std::fs::write(
        probes.join("git.yaml"),
        format!(
            "id: git\nkind: tool\ndetect:\n  - command: echo git version {version}\n    version_regex: 'git version (\\d+(?:\\.\\d+)*)'\n"
        ),
    )
    .unwrap();
    std::fs::write(probes.join("broken.yaml"), "id: broken\n").unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    (tmp, dir)
}

/// `merged` with only `id` left.
fn only(merged: Merged, id: &str) -> Merged {
    merged.into_iter().filter(|(key, _)| key == id).collect()
}

#[tokio::test]
async fn a_machine_probe_replaces_a_builtin() {
    let world = World::new();
    let (_tmp, dir) = runner_dir_with_machine_git("9.8.7");
    let mut log = Vec::new();
    let merged = local(&dir, &mut log);
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("broken.yaml"), "{log}");
    assert_eq!(merged.len(), BUILTIN.len());
    let results = run(&only(merged, "git"), &world.setup(), &mut Vec::new()).await;
    let git = find(&results, "tool.git");
    assert_eq!(git.source, "machine");
    assert_eq!(version(&value_of(git)), Some("9.8.7"));
}

#[test]
fn a_source_defining_an_id_twice_is_dropped_whole() {
    let definition = |file: &str| {
        (
            file.to_owned(),
            load_probe_definition("id: git\nkind: tool\ndetect:\n  - env: X\n").unwrap(),
        )
    };
    let machine = vec![definition("a.yaml"), definition("b.yaml")];
    let mut log = Vec::new();
    let merged = merge(&builtin(), &machine, &[], &mut log);
    assert_eq!(merged["git"].0, ProbeOrigin::Builtin);
    let log = String::from_utf8(log).unwrap();
    assert!(log.contains("machine probes are not used"), "{log}");
}

/// A trusted store holding one commit whose tree has `.mintswarm/probes/git.yaml`, which reads
/// version 3.0.0, beside a `README`, and the commit's id.
fn repository_store(root: &Path) -> (GitStore, RevId) {
    let source = root.join("source");
    let git = |args: &[&str]| {
        let mut command = fixture_command(None);
        command.current_dir(&source);
        run_fixture(command, args, b"")
    };
    std::fs::create_dir_all(source.join(REPOSITORY_PROBES)).unwrap();
    git(&["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(source.join("README"), "fixture\n").unwrap();
    std::fs::write(
        source.join(REPOSITORY_PROBES).join("git.yaml"),
        "id: git\nkind: tool\ndetect:\n  - command: echo git version 3.0.0\n    version_regex: 'git version (\\d+(?:\\.\\d+)*)'\n",
    )
    .unwrap();
    git(&["add", "README", ".mintswarm/probes/git.yaml"]);
    git(&["commit", "--quiet", "-m", "probes"]);
    let head = String::from_utf8(git(&["rev-parse", "HEAD"]))
        .unwrap()
        .trim()
        .to_owned();
    let store_path = root.join("store.git");
    let store = GitStore::create(&store_path, &git_probe(Some("2.47.1"))).unwrap();
    fixture_git(
        &store_path,
        &[
            "fetch",
            "--quiet",
            source.to_str().unwrap(),
            "main:refs/heads/main",
        ],
    );
    (store, RevId(head))
}

#[tokio::test]
async fn a_repository_probe_replaces_the_machine_one() {
    let world = World::new();
    let (_tmp, dir) = runner_dir_with_machine_git("9.8.7");
    let (store, commit) = repository_store(world.root());
    let mut log = Vec::new();
    let repository = repository(&store, &commit, &mut log);
    assert_eq!(repository.len(), 1, "{}", String::from_utf8_lossy(&log));
    let merged = merge(&builtin(), &machine(&dir, &mut log), &repository, &mut log);
    let results = run(&only(merged, "git"), &world.setup(), &mut Vec::new()).await;
    let git = find(&results, "tool.git");
    assert_eq!(git.source, "repository");
    assert_eq!(version(&value_of(git)), Some("3.0.0"));
}

#[tokio::test]
async fn a_probe_only_in_the_worktree_has_no_effect() {
    let world = World::new();
    let (store, commit) = repository_store(world.root());
    let worktree = world.root().join("worktree");
    fixture_git(
        store.path(),
        &[
            "worktree",
            "add",
            "--quiet",
            worktree.to_str().unwrap(),
            "main",
        ],
    );
    let probes = worktree.join(REPOSITORY_PROBES);
    std::fs::write(
        probes.join("git.yaml"),
        "id: git\nkind: tool\ndetect:\n  - command: echo git version 4.0.0\n    version_regex: 'git version (\\d+(?:\\.\\d+)*)'\n",
    )
    .unwrap();
    std::fs::write(
        probes.join("node.yaml"),
        "id: node\nkind: toolchain\ndetect:\n  - env: PATH\n",
    )
    .unwrap();
    let mut log = Vec::new();
    let repository = repository(&store, &commit, &mut log);
    let names: Vec<&str> = repository.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["git.yaml"]);
    let merged = merge(&builtin(), &[], &repository, &mut log);
    assert_eq!(merged["node"].0, ProbeOrigin::Builtin);
    let results = run(&only(merged, "git"), &world.setup(), &mut Vec::new()).await;
    let git = find(&results, "tool.git");
    assert_eq!(git.source, "repository");
    assert_eq!(version(&value_of(git)), Some("3.0.0"));
}

/// A known result `id` of `version` from `source`, observed at `seconds`.
fn result(id: &str, source: &str, version: &str, seconds: i64) -> ProbeResult {
    ProbeResult {
        id: id.to_owned(),
        source: source.to_owned(),
        observed_at: Some(Timestamp { seconds, nanos: 0 }),
        result: Some(probe_result::Result::Known(probe_result::Known {
            version: Some(version.to_owned()),
            facts: BTreeMap::new(),
        })),
    }
}

#[test]
fn the_digest_ignores_observed_at() {
    let first = [
        result("tool.git", "builtin", "2.47.1", 1),
        result("tool.bash", "builtin", "5.2", 1),
    ];
    let later = [
        result("tool.bash", "builtin", "5.2", 99),
        result("tool.git", "builtin", "2.47.1", 99),
    ];
    assert_eq!(digest(&first), digest(&later));
    let other = [
        result("tool.git", "machine", "2.47.1", 1),
        result("tool.bash", "builtin", "5.2", 1),
    ];
    assert_ne!(digest(&first), digest(&other));
    assert_eq!(
        digest(&[]),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}

#[tokio::test]
async fn a_second_cycle_with_the_same_values_publishes_nothing() {
    let world = World::new();
    let (_tmp, dir) = runner_dir_with_machine_git("9.8.7");
    let store = Arc::new(Mutex::new(
        Store::open(&dir, SystemClock, OutboxMode::Suppressed).unwrap(),
    ));
    // No `sh` on this PATH, so every command probe is unknown at once.
    let setup = Setup::new(BTreeMap::from([(
        OsString::from("PATH"),
        world.root().join("bin").into_os_string(),
    )]));
    let (publish, mut published) = watch::channel(Capabilities::default());
    let mut log = Vec::new();
    assert!(
        cycle(&dir, &[], &setup, &store, &publish, &mut log)
            .await
            .unwrap()
    );
    assert!(published.has_changed().unwrap());
    let first = published.borrow_and_update().clone();
    assert!(first.result("tool.git").is_some());
    assert!(
        !cycle(&dir, &[], &setup, &store, &publish, &mut log)
            .await
            .unwrap()
    );
    assert!(!published.has_changed().unwrap());
    let stored = store.lock().unwrap().probes().unwrap();
    assert_eq!(stored.len(), first.results.len());
}

#[tokio::test]
async fn claude_model_probe_reports_unknown_and_an_empty_model_list() {
    let world = World::new();
    world.claude();
    let merged = merge(&builtin(), &[], &[], &mut Vec::new());
    let capabilities = probe(
        &only(merged.clone(), "claude"),
        &[Harness::Claude],
        &world.setup(),
        &mut Vec::new(),
    )
    .await;
    let claude = find(&capabilities.results, "harness.claude");
    assert_eq!(
        value_of(claude),
        ProbeValue::Known {
            version: Some("2.1.330".to_owned()),
            facts: BTreeMap::from([
                (
                    harness::CREDENTIAL_MODE.to_owned(),
                    Fact::Text("subscription".to_owned())
                ),
                (harness::LOGGED_IN.to_owned(), Fact::Bool(true)),
            ]),
        }
    );
    let models = find(&capabilities.results, "harness.claude.models");
    assert_eq!(value_of(models), ProbeValue::Unknown);
    assert_eq!(models.source, "builtin");
    assert_eq!(
        capabilities.harnesses,
        [wire::Harness {
            id: "claude".to_owned(),
            version: "2.1.330".to_owned(),
            logged_in: true,
            credential_mode: "subscription".to_owned(),
            models: Vec::new(),
        }]
    );
    // A harness that runner.yaml does not enable is probed but not listed.
    let disabled = probe(
        &only(merged, "claude"),
        &[],
        &world.setup(),
        &mut Vec::new(),
    )
    .await;
    assert!(disabled.harnesses.is_empty());
    assert!(disabled.result("harness.claude.models").is_some());
}

#[tokio::test]
async fn a_hanging_login_ends_with_the_harness_probe_timeout() {
    let world = World::new();
    world.script(
        "claude",
        "case $1 in\n  --version) echo '2.1.330 (Claude Code)' ;;\n  auth) exec sleep 30 ;;\nesac",
    );
    let definition = "id: claude\nkind: harness\ndetect:\n  - command: claude --version\n    version_regex: '^\\s*(\\d+(?:\\.\\d+)*)'\ntimeout: 0.5\n";
    let merged = merged(&[(ProbeOrigin::Builtin, definition)]);
    let started = Instant::now();
    let capabilities = probe(&merged, &[Harness::Claude], &world.setup(), &mut Vec::new()).await;
    // The login is ended at what is left of the probe's 0.5 s, and its end takes a moment.
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    let claude = find(&capabilities.results, "harness.claude");
    assert_eq!(
        value_of(claude),
        ProbeValue::Known {
            version: Some("2.1.330".to_owned()),
            facts: BTreeMap::new(),
        }
    );
    assert!(!capabilities.harnesses[0].logged_in);
}

#[tokio::test]
async fn an_unknown_model_list_fits_a_model_requirement() {
    let world = World::new();
    world.claude();
    let merged = merge(&builtin(), &[], &[], &mut Vec::new());
    let capabilities = probe(
        &only(merged, "claude"),
        &[Harness::Claude],
        &world.setup(),
        &mut Vec::new(),
    )
    .await;
    let project = ProjectId("p".to_owned());
    let runner = RunnerPresence {
        runner: RunnerId("r".to_owned()),
        project: Some(project.clone()),
        mode: RunnerMode::Worker,
        state: RunnerState::Online,
        workers_free: 1,
        workers_total: 1,
        load: 0.0,
        suspended_kept: Vec::new(),
        harnesses: capabilities
            .harnesses
            .iter()
            .map(|harness| HarnessInfo {
                id: harness.id.clone(),
                version: harness.version.clone(),
                models: harness.models.clone(),
            })
            .collect(),
        probes: Vec::new(),
        step_kinds: Vec::new(),
        throttled: false,
        budget_exhausted: false,
    };
    assert_eq!(runner.harnesses.len(), 1);
    let requirements =
        Requirements::read(&serde_json::json!({"harness": "claude", "model": "opus"})).unwrap();
    assert_eq!(misfit(Some(&requirements), Some(&project), &runner), None);
}
