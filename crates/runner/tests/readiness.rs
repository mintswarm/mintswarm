//! `mintswarm-runner tool readiness`, run as the built binary on real git repositories built in a
//! temporary directory from an all-pass fixture: each static signal passes on the fixture and
//! fails on one mutation of it, the delegated signals follow `mintswarm_config`'s section checks
//! (the deliberate signal changes from `readiness/check.py` included), a malformed section fails
//! only its own signals, the verdict is stable, agents-drift uses the one renderer, and
//! `--run-gates` runs, times out, cleans up and stops on a signal as documented.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The 17 signals that read the config.
const CONFIG_SIGNALS: [&str; 17] = [
    "tracker-kinds",
    "trusted-ingest",
    "components-cover",
    "reviewers",
    "review-config",
    "gates-run",
    "gate-scripts-named",
    "gate-tools",
    "tests-gated",
    "report-formats",
    "plan-approval-config",
    "docs-component",
    "tests-declared",
    "require-human-plan",
    "assess-model",
    "landing-config",
    "require-human-landing",
];

/// The 7 signals that do not.
const PLAIN_SIGNALS: [&str; 7] = [
    "codeowners",
    "agents-md",
    "claude-md",
    "contributing",
    "architecture-docs",
    "agents-drift",
    "tests-exist",
];

/// A stage that includes the fragment `shared`.
const PLAN_STAGE: &str = "---\n\
                          name: plan\n\
                          description: The plan stage.\n\
                          capabilities: [shell, read, search]\n\
                          tier: strong\n\
                          includes: [shared]\n\
                          ---\n\
                          # Plan\n\
                          \n\
                          <!-- fragment: shared -->\n\
                          \n\
                          The end.\n";

/// A stage with no fragment.
const REVIEW_STAGE: &str = "---\n\
                            name: review\n\
                            description: The review stage.\n\
                            capabilities: [read, edit]\n\
                            tier: light\n\
                            ---\n\
                            # Review\n";

const PLAN_AGENT: &str = ".claude/agents/msw-plan.md";
const REVIEW_AGENT: &str = ".claude/agents/msw-review.md";

/// The paths every require_human rule of the fixture covers.
const PROTECTED: [&str; 6] = [
    ".mintswarm/**",
    ".claude/**",
    "AGENTS.md",
    "CLAUDE.md",
    "tests/**",
    "ci/**",
];

/// The all-pass config.
fn config() -> Value {
    json!({
        "tracker": {
            "kind": "github",
            "kinds": {
                "source": "issue_types",
                "design": {"issue_type": "Design"},
                "plan": {"issue_type": "Plan"},
                "implementation": {"issue_type": "Task"}
            },
            "components": {"source": "labels", "label": "component:{name}"},
            "ingest": {
                "trusted": {"labels": ["mintswarm"], "authors": ["owner"]},
                "match": "any"
            }
        },
        "components": {
            "code": {"paths": ["tests/**", "ci/**"], "reviewers": ["owner"]},
            "docs": {
                "paths": ["docs/**", "AGENTS.md", "CLAUDE.md", "CONTRIBUTING.md"],
                "reviewers": ["@owner"]
            },
            "agents": {"paths": [".mintswarm/**", ".claude/**"]}
        },
        "shared": ["CODEOWNERS"],
        "pipeline": {
            "agent": {"harness": "claude", "model": "opus"},
            "reviewers": ["owner"],
            "clear": "major",
            "assess": {"agent": {"model": "sonnet"}},
            "plan": {
                "approval": {
                    "mode": "judged",
                    "limits": {"files": 10, "lines": 500, "new_files": 5},
                    "require_human": {"paths": PROTECTED}
                }
            },
            "gates": {
                "tests": "required",
                "run": [{"name": "tests", "command": "bash tests/run.sh"}]
            },
            "plan-review": {"max_rounds": 3},
            "design-review": {"max_rounds": 3},
            "decomposition-review": {"max_rounds": 3},
            "review": {"max_rounds": 5},
            "landing": {
                "mode": "judged",
                "require_human": {"paths": PROTECTED},
                "footprint": {"lines_factor": 1.5}
            }
        }
    })
}

/// A file of the fixture.
#[derive(Clone)]
enum File {
    Text(String),
    Link(String),
}

/// A repository to build: its files, its config (absent when `None`) and whether the stage agents
/// are rendered into it before the edits in `after_render`.
struct Fixture {
    files: BTreeMap<String, File>,
    config: Option<Value>,
    after_render: Vec<(String, Option<File>)>,
    raw_paths: Vec<Vec<u8>>,
    git_config: Vec<(String, String)>,
}

impl Fixture {
    fn new() -> Fixture {
        let mut files = BTreeMap::new();
        let mut text = |path: &str, body: &str| {
            files.insert(path.to_owned(), File::Text(body.to_owned()));
        };
        text("AGENTS.md", "# Agents\n");
        text("CLAUDE.md", "@AGENTS.md\n");
        text("CONTRIBUTING.md", "# Contributing\n");
        text("CODEOWNERS", "# owners\n* @owner\n");
        text("docs/architecture/x.md", "# Architecture\n");
        text("tests/run.sh", "true\n");
        text(".mintswarm/dogfood/render-agents.py", "# the renderer\n");
        text(".mintswarm/stages/plan.md", PLAN_STAGE);
        text(".mintswarm/stages/review.md", REVIEW_STAGE);
        text(".mintswarm/stages/fragments/shared.md", "Shared text.\n\n");
        Fixture {
            files,
            config: Some(config()),
            after_render: Vec::new(),
            raw_paths: Vec::new(),
            git_config: Vec::new(),
        }
    }

    fn text(mut self, path: &str, body: &str) -> Fixture {
        self.files
            .insert(path.to_owned(), File::Text(body.to_owned()));
        self
    }

    fn link(mut self, path: &str, target: &str) -> Fixture {
        self.files
            .insert(path.to_owned(), File::Link(target.to_owned()));
        self
    }

    fn remove(mut self, path: &str) -> Fixture {
        self.files.remove(path);
        self
    }

    /// The config changed by `edit`.
    fn config(mut self, edit: impl FnOnce(&mut Value)) -> Fixture {
        edit(self.config.as_mut().expect("a config"));
        self
    }

    fn no_config(mut self) -> Fixture {
        self.config = None;
        self
    }

    /// An edit made after the agents are rendered: a file written, or removed with `None`.
    fn after_render(mut self, path: &str, file: Option<&str>) -> Fixture {
        self.after_render.push((
            path.to_owned(),
            file.map(|body| File::Text(body.to_owned())),
        ));
        self
    }

    /// A symbolic link made after the agents are rendered.
    fn link_after_render(mut self, path: &str, target: &str) -> Fixture {
        self.after_render
            .push((path.to_owned(), Some(File::Link(target.to_owned()))));
        self
    }

    /// A setting of the repository's own config, made right after `git init`.
    fn git_config(mut self, key: &str, value: &str) -> Fixture {
        self.git_config.push((key.to_owned(), value.to_owned()));
        self
    }

    /// A tracked path given as raw bytes, added to the index only.
    fn raw_path(mut self, path: &[u8]) -> Fixture {
        self.raw_paths.push(path.to_vec());
        self
    }

    fn build(self) -> Repo {
        let dir = TempDir::new().expect("a temporary directory");
        let repo = Repo { dir };
        for (path, file) in &self.files {
            repo.put(path, Some(file));
        }
        if let Some(config) = &self.config
            && !self.files.contains_key(".mintswarm/config.yaml")
        {
            let text = serde_json::to_string_pretty(config).expect("the config serialises");
            repo.put(".mintswarm/config.yaml", Some(&File::Text(text)));
        }
        let rendered = Command::new(BIN)
            .args(["tool", "render-agents", "--worktree", "."])
            .current_dir(repo.path())
            .output()
            .expect("render-agents runs");
        assert!(
            rendered.status.success(),
            "render-agents: {}",
            String::from_utf8_lossy(&rendered.stderr)
        );
        for (path, file) in &self.after_render {
            repo.put(path, file.as_ref());
        }
        repo.git(&["init", "-q", "-b", "main"]);
        for (key, value) in &self.git_config {
            repo.git(&["config", key, value]);
        }
        repo.git(&["add", "-A"]);
        for path in &self.raw_paths {
            let blob = repo.git(&["hash-object", "-w", "tests/run.sh"]);
            let mut info = b"100644,".to_vec();
            info.extend_from_slice(blob.as_bytes());
            info.push(b',');
            info.extend_from_slice(path);
            repo.git_os(&[
                OsStr::new("update-index"),
                OsStr::new("--add"),
                OsStr::new("--cacheinfo"),
                OsStr::from_bytes(&info),
            ]);
        }
        repo.git(&["commit", "-q", "-m", "fixture"]);
        repo
    }
}

/// A built repository.
struct Repo {
    dir: TempDir,
}

/// What a run gave.
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn of(output: Output) -> Ran {
        Ran {
            code: output.status.code(),
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        }
    }
}

impl Repo {
    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn put(&self, path: &str, file: Option<&File>) {
        let target = self.path().join(path);
        fs::create_dir_all(target.parent().expect("the fixture is as built"))
            .expect("the fixture is as built");
        let _ = fs::remove_file(&target);
        match file {
            None => {}
            Some(File::Text(body)) => fs::write(&target, body).expect("the fixture is as built"),
            Some(File::Link(to)) => {
                std::os::unix::fs::symlink(to, &target).expect("the fixture is as built")
            }
        }
    }

    fn git_os(&self, args: &[&OsStr]) -> String {
        let output = git_command(self.path())
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("the fixture is as built")
            .trim()
            .to_owned()
    }

    fn git(&self, args: &[&str]) -> String {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        self.git_os(&args)
    }

    /// The tool with `args` in the repository, with `env` added.
    fn command(&self, args: &[&str], env: &[(&str, &OsStr)]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(["tool", "readiness", "--worktree", "."])
            .args(args)
            .current_dir(self.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        for (key, value) in env {
            command.env(key, value);
        }
        command
    }

    fn run_with(&self, args: &[&str], env: &[(&str, &OsStr)]) -> Ran {
        Ran::of(
            self.command(args, env)
                .output()
                .expect("mintswarm-runner runs"),
        )
    }

    fn run(&self, args: &[&str]) -> Ran {
        self.run_with(args, &[])
    }

    /// The verdict of a run on `HEAD` with `extra` arguments and `env`, and the run.
    fn verdict_with(&self, extra: &[&str], env: &[(&str, &OsStr)]) -> (Value, Ran) {
        let out = TempDir::new().expect("the fixture is as built");
        let path = out.path().join("verdict.json");
        let path_text = path.to_str().expect("the fixture is as built").to_owned();
        let mut args = vec!["--ref", "HEAD", "--json", path_text.as_str()];
        args.extend_from_slice(extra);
        let ran = self.run_with(&args, env);
        assert!(
            matches!(ran.code, Some(0 | 1)),
            "exit {:?}: {}",
            ran.code,
            ran.stderr
        );
        let verdict = serde_json::from_slice(&fs::read(&path).expect("a verdict"))
            .expect("the fixture is as built");
        (verdict, ran)
    }

    fn verdict(&self) -> Value {
        self.verdict_with(&[], &[]).0
    }
}

fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
    command
}

/// The signal named `name` in a verdict.
fn signal<'v>(verdict: &'v Value, name: &str) -> &'v Value {
    verdict["signals"]
        .as_array()
        .expect("the fixture is as built")
        .iter()
        .find(|signal| signal["signal"] == name)
        .unwrap_or_else(|| panic!("no signal {name} in {verdict:#}"))
}

/// The names of the failing signals of a verdict.
fn failing(verdict: &Value) -> BTreeSet<String> {
    verdict["signals"]
        .as_array()
        .expect("the fixture is as built")
        .iter()
        .filter(|signal| signal["result"] == "fail")
        .map(|signal| {
            signal["signal"]
                .as_str()
                .expect("the fixture is as built")
                .to_owned()
        })
        .collect()
}

fn reasons(signal: &Value) -> Vec<String> {
    signal["reasons"]
        .as_array()
        .expect("the fixture is as built")
        .iter()
        .map(|reason| reason.as_str().expect("the fixture is as built").to_owned())
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// The value at the `/`-separated `pointer` of the config, created as an empty mapping.
fn at<'v>(config: &'v mut Value, pointer: &str) -> &'v mut Value {
    pointer.split('/').fold(config, |value, key| {
        if !value.is_object() {
            *value = json!({});
        }
        value
            .as_object_mut()
            .expect("the fixture is as built")
            .entry(key.to_owned())
            .or_insert(json!({}))
    })
}

/// The config with `pointer` set to `value`.
fn setting(pointer: &str, value: Value) -> impl FnOnce(&mut Value) {
    let pointer = pointer.to_owned();
    move |config| *at(config, &pointer) = value
}

/// The config without the key at `pointer`.
fn without(pointer: &str) -> impl FnOnce(&mut Value) {
    let pointer = pointer.to_owned();
    move |config| {
        let (parent, key) = pointer.rsplit_once('/').unwrap_or(("", &pointer));
        let parent = if parent.is_empty() {
            config
        } else {
            at(config, parent)
        };
        parent
            .as_object_mut()
            .expect("the fixture is as built")
            .remove(key);
    }
}

/// Asserts that the all-pass fixture passes `name` with its feature, and that `broken` fails it
/// alone.
fn passes_then_fails(feature: &str, name: &str, broken: Fixture) {
    let verdict = Fixture::new().build().verdict();
    let found = signal(&verdict, name);
    assert_eq!(found["feature"], feature);
    assert_eq!(found["result"], "pass", "{found:#}");
    let verdict = broken.build().verdict();
    let found = signal(&verdict, name);
    assert_eq!(found["feature"], feature);
    assert_eq!(found["result"], "fail", "{found:#}");
    assert!(!reasons(found).is_empty());
    assert_eq!(failing(&verdict), set(&[name]), "{verdict:#}");
}

#[test]
fn all_pass_exits_0_ready() {
    let repo = Fixture::new().build();
    let ran = repo.run(&["--ref", "HEAD"]);
    assert_eq!(ran.code, Some(0), "{}{}", ran.stdout, ran.stderr);
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(lines.len(), 25, "{}", ran.stdout);
    assert_eq!(lines[0], "pass    tracker tracker-kinds");
    assert_eq!(
        lines[10], "pass    agent-instructions agents-drift",
        "{}",
        ran.stdout
    );
    assert_eq!(lines[24], "readiness: ready");
    assert!(ran.stderr.is_empty());
}

#[test]
fn a_failing_signal_exits_1_gaps() {
    let repo = Fixture::new().remove("AGENTS.md").build();
    let ran = repo.run(&["--ref", "HEAD"]);
    assert_eq!(ran.code, Some(1));
    assert!(
        ran.stdout.contains(
            "\nfail    agent-instructions agents-md: AGENTS.md is not a regular file at the ref"
        ),
        "{}",
        ran.stdout
    );
    assert!(ran.stdout.ends_with("readiness: gaps\n"));
}

#[test]
fn unusable_input_exits_2() {
    let plain = Fixture::new().build();
    let symlinked = Fixture::new()
        .link(".mintswarm/config.yaml", "x.yaml")
        .build();
    let bad_yaml = Fixture::new()
        .text(".mintswarm/config.yaml", "a: [\n")
        .build();
    let list = Fixture::new()
        .text(".mintswarm/config.yaml", "- a\n")
        .build();
    let raw = Fixture::new().raw_path(b"tests/bad-\xff.sh").build();
    let outside = TempDir::new().unwrap();
    let rows: Vec<(&str, &Path, Vec<&str>)> = vec![
        (
            "unknown argument",
            plain.path(),
            vec!["--ref", "HEAD", "--bogus"],
        ),
        (
            "given twice",
            plain.path(),
            vec!["--ref", "HEAD", "--ref", "HEAD"],
        ),
        (
            "--json without a value",
            plain.path(),
            vec!["--ref", "HEAD", "--json", ""],
        ),
        ("--ref without a value", plain.path(), vec!["--ref"]),
        ("missing --ref", plain.path(), vec![]),
        ("--ref -x", plain.path(), vec!["--ref", "-x"]),
        ("unresolved ref", plain.path(), vec!["--ref", "nope"]),
        (
            "outside a repository",
            outside.path(),
            vec!["--ref", "HEAD"],
        ),
        ("config symlink", symlinked.path(), vec!["--ref", "HEAD"]),
        ("YAML rejected", bad_yaml.path(), vec!["--ref", "HEAD"]),
        ("top-level list", list.path(), vec!["--ref", "HEAD"]),
        ("non-UTF-8 path", raw.path(), vec!["--ref", "HEAD"]),
    ];
    for (what, dir, args) in rows {
        let out = TempDir::new().unwrap();
        let stale = out.path().join("verdict.json");
        fs::write(&stale, "stale").unwrap();
        let stale_text = stale.to_str().unwrap();
        let mut argv = vec!["--json", stale_text];
        argv.extend(args);
        let output = Command::new(BIN)
            .args(["tool", "readiness", "--worktree", "."])
            .args(&argv)
            .current_dir(dir)
            .env_remove("GIT_DIR")
            .output()
            .unwrap();
        let ran = Ran::of(output);
        assert_eq!(ran.code, Some(2), "{what}: {}{}", ran.stdout, ran.stderr);
        assert!(ran.stdout.is_empty(), "{what}: {}", ran.stdout);
        assert_eq!(ran.stderr.lines().count(), 1, "{what}: {}", ran.stderr);
        assert!(
            ran.stderr.starts_with("readiness: "),
            "{what}: {}",
            ran.stderr
        );
        assert!(!stale.exists(), "{what}: the stale verdict is left");
    }
}

#[test]
fn signal_tracker_kinds() {
    passes_then_fails(
        "tracker",
        "tracker-kinds",
        Fixture::new().config(without("tracker/kind")),
    );
}

#[test]
fn signal_trusted_ingest() {
    passes_then_fails(
        "ingest",
        "trusted-ingest",
        Fixture::new().config(setting(
            "tracker/ingest/trusted",
            json!({"labels": [], "authors": ["owner"]}),
        )),
    );
}

#[test]
fn signal_components_cover() {
    passes_then_fails(
        "components",
        "components-cover",
        Fixture::new().text("stray.txt", "x\n"),
    );
}

#[test]
fn signal_codeowners() {
    passes_then_fails(
        "review",
        "codeowners",
        Fixture::new().text("CODEOWNERS", "# nobody\n"),
    );
}

#[test]
fn signal_reviewers() {
    passes_then_fails(
        "review",
        "reviewers",
        Fixture::new().config(setting("pipeline/reviewers", json!(["bad login!"]))),
    );
}

#[test]
fn signal_review_config() {
    passes_then_fails(
        "review",
        "review-config",
        Fixture::new().config(setting("pipeline/clear", json!("huge"))),
    );
}

#[test]
fn signal_agents_md() {
    passes_then_fails(
        "agent-instructions",
        "agents-md",
        Fixture::new().remove("AGENTS.md"),
    );
}

#[test]
fn signal_claude_md() {
    passes_then_fails(
        "agent-instructions",
        "claude-md",
        Fixture::new().text("CLAUDE.md", "hello\n"),
    );
    let verdict = Fixture::new()
        .link("CLAUDE.md", "AGENTS.md")
        .build()
        .verdict();
    assert_eq!(signal(&verdict, "claude-md")["result"], "pass");
}

#[test]
fn signal_contributing() {
    passes_then_fails(
        "agent-instructions",
        "contributing",
        Fixture::new().remove("CONTRIBUTING.md"),
    );
}

#[test]
fn signal_architecture_docs() {
    passes_then_fails(
        "agent-instructions",
        "architecture-docs",
        Fixture::new()
            .remove("docs/architecture/x.md")
            .text("docs/x.md", "# x\n"),
    );
}

#[test]
fn signal_agents_drift() {
    passes_then_fails(
        "agent-instructions",
        "agents-drift",
        Fixture::new().after_render(PLAN_AGENT, Some("edited\n")),
    );
}

#[test]
fn signal_gates_run() {
    let gate = json!({"name": "tests", "command": "bash tests/run.sh"});
    passes_then_fails(
        "gates",
        "gates-run",
        Fixture::new().config(setting("pipeline/gates/run", json!([gate, gate]))),
    );
}

#[test]
fn signal_gate_scripts_named() {
    passes_then_fails(
        "gates",
        "gate-scripts-named",
        Fixture::new().config(setting(
            "pipeline/gates/run",
            json!([{"name": "tests", "command": "bash tests/run.sh\n./tests/missing.sh"}]),
        )),
    );
}

#[test]
fn signal_gate_tools() {
    passes_then_fails(
        "gates",
        "gate-tools",
        Fixture::new().config(setting(
            "pipeline/gates/run",
            json!([{"name": "tests", "command": "bash tests/run.sh\nmsw-no-such-tool-here"}]),
        )),
    );
}

/// A directory for PATH holding `bash`, `git` and `make` from this PATH, and an executable stub of
/// each of `stubs`.
fn tool_dir(stubs: &[&str]) -> TempDir {
    let dir = TempDir::new().expect("a temporary directory");
    for tool in ["bash", "git", "make"] {
        let found = std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
            .map(|path| path.join(tool))
            .find(|path| path.is_file())
            .unwrap_or_else(|| panic!("{tool} is on PATH"));
        std::os::unix::fs::symlink(found, dir.path().join(tool)).expect("the fixture is as built");
    }
    for stub in stubs {
        let path = dir.path().join(stub);
        fs::write(&path, "#!/bin/sh\nexit 0\n").expect("the fixture is as built");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
            .expect("the fixture is as built");
    }
    dir
}

#[test]
fn make_with_a_tracked_makefile_needs_its_tools_on_path() {
    let repo = Fixture::new()
        .text("Makefile", "x:\n\ttrue\n")
        .config(|config| {
            for pointer in [
                "/components/code/paths",
                "/pipeline/plan/approval/require_human/paths",
                "/pipeline/landing/require_human/paths",
            ] {
                config
                    .pointer_mut(pointer)
                    .and_then(Value::as_array_mut)
                    .expect("the fixture is as built")
                    .push(json!("Makefile"));
            }
            *config
                .pointer_mut("/pipeline/gates/run")
                .expect("the fixture is as built") = json!([{
                    "name": "tests",
                    "command": "bash tests/run.sh && make -f Makefile cargo-nextest -- -p x -f y -C tests -e"
                }]);
        })
        .build();
    let with = tool_dir(&["cargo", "cargo-nextest", "cargo-sweep"]);
    let (verdict, _) = repo.verdict_with(&[], &[("PATH", with.path().as_os_str())]);
    assert_eq!(
        signal(&verdict, "gate-scripts-named")["result"],
        "pass",
        "{verdict:#}"
    );
    assert_eq!(
        signal(&verdict, "gate-tools")["result"],
        "pass",
        "{verdict:#}"
    );
    let without = tool_dir(&["cargo", "cargo-nextest"]);
    let (verdict, _) = repo.verdict_with(&[], &[("PATH", without.path().as_os_str())]);
    let found = signal(&verdict, "gate-tools");
    assert_eq!(found["result"], "fail", "{verdict:#}");
    assert_eq!(
        reasons(found),
        ["cargo-sweep is not on PATH, so the gates that call it cannot run here"]
    );
}

#[test]
fn signal_tests_gated() {
    passes_then_fails(
        "gates",
        "tests-gated",
        Fixture::new().text("tests/other.sh", "true\n"),
    );
}

#[test]
fn signal_report_formats() {
    passes_then_fails(
        "gate-reports",
        "report-formats",
        Fixture::new().config(setting(
            "pipeline/gates/report",
            json!({"formats": ["nope"]}),
        )),
    );
}

#[test]
fn signal_plan_approval_config() {
    passes_then_fails(
        "plan-approval",
        "plan-approval-config",
        Fixture::new().config(setting("pipeline/plan/approval/mode", json!("x"))),
    );
}

#[test]
fn signal_docs_component() {
    passes_then_fails(
        "plan-approval",
        "docs-component",
        Fixture::new().config(|config| {
            let docs = config["components"]
                .as_object_mut()
                .unwrap()
                .remove("docs")
                .unwrap();
            config["components"]["documentation"] = docs;
        }),
    );
}

#[test]
fn signal_tests_exist() {
    passes_then_fails(
        "plan-approval",
        "tests-exist",
        Fixture::new()
            .remove("tests/run.sh")
            .text("ci/run.sh", "true\n")
            .config(setting(
                "pipeline/gates/run",
                json!([{"name": "tests", "command": "bash ci/run.sh"}]),
            )),
    );
}

#[test]
fn signal_tests_declared() {
    passes_then_fails(
        "plan-approval",
        "tests-declared",
        Fixture::new().config(setting("pipeline/gates/tests", json!("none"))),
    );
}

#[test]
fn signal_require_human_plan() {
    let paths: Vec<&str> = PROTECTED
        .iter()
        .copied()
        .filter(|p| *p != "AGENTS.md")
        .collect();
    passes_then_fails(
        "plan-approval",
        "require-human-plan",
        Fixture::new().config(setting(
            "pipeline/plan/approval/require_human/paths",
            json!(paths),
        )),
    );
}

#[test]
fn signal_assess_model() {
    passes_then_fails(
        "plan-approval",
        "assess-model",
        Fixture::new().config(setting("pipeline/assess/agent/model", json!("opus"))),
    );
}

#[test]
fn signal_landing_config() {
    passes_then_fails(
        "landing",
        "landing-config",
        Fixture::new().config(without("pipeline/landing/footprint")),
    );
}

#[test]
fn signal_require_human_landing() {
    let paths: Vec<&str> = PROTECTED
        .iter()
        .copied()
        .filter(|p| *p != "CLAUDE.md")
        .collect();
    passes_then_fails(
        "landing",
        "require-human-landing",
        Fixture::new().config(setting(
            "pipeline/landing/require_human/paths",
            json!(paths),
        )),
    );
}

/// A setup file with one repository on `main` and both locations at `factory`.
const FACTORY_SETUP: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: factory }
  settings: { repo: acme/widgets, ref: main, path: factory }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

#[test]
fn the_config_path_follows_the_setup_files_definitions_location() {
    let text = serde_json::to_string_pretty(&config()).expect("the config serialises");
    let repo = Fixture::new()
        .no_config()
        .text("factory/config.yaml", &text)
        .text(mintswarm_config::SETUP_FILE, FACTORY_SETUP)
        .build();
    assert_eq!(repo.verdict()["config"], "factory/config.yaml");

    // the setup file is read at the commit: the worktree's copy does not count
    let repo = Fixture::new().build();
    repo.put(
        mintswarm_config::SETUP_FILE,
        Some(&File::Text(format!("{FACTORY_SETUP}unknown_key: 1\n"))),
    );
    assert_eq!(repo.verdict()["config"], ".mintswarm/config.yaml");

    let repo = Fixture::new()
        .text(mintswarm_config::SETUP_FILE, FACTORY_SETUP)
        .build();
    let commit = repo.git(&["rev-parse", "HEAD"]);
    let verdict = repo.verdict();
    assert_eq!(verdict["config"], Value::Null);
    assert_eq!(
        reasons(signal(&verdict, "tracker-kinds")),
        vec![format!("no factory/config.yaml at {commit}")]
    );
}

#[test]
fn no_config_fails_every_config_signal() {
    let repo = Fixture::new().no_config().build();
    let commit = repo.git(&["rev-parse", "HEAD"]);
    let verdict = repo.verdict();
    assert_eq!(verdict["config"], Value::Null);
    for name in CONFIG_SIGNALS {
        let found = signal(&verdict, name);
        assert_eq!(found["result"], "fail", "{name}");
        assert_eq!(
            reasons(found),
            vec![format!("no .mintswarm/config.yaml at {commit}")]
        );
    }
    for name in PLAIN_SIGNALS {
        assert_eq!(signal(&verdict, name)["result"], "pass", "{name}");
    }
    assert_eq!(verdict["signals"].as_array().unwrap().len(), 24);
}

#[test]
fn delegated_signals_report_the_section_check_error() {
    type Check = fn(&Value) -> Option<String>;
    fn error<T>(result: Result<T, mintswarm_config::Error>) -> Option<String> {
        result.err().map(|error| error.to_string())
    }
    let rows: [(&str, &str, Value, Check); 5] = [
        (
            "trusted-ingest",
            "tracker/ingest/trusted/labels",
            json!("some"),
            |c| error(mintswarm_config::check_ingest(c)),
        ),
        (
            "plan-approval-config",
            "pipeline/plan/approval/mode",
            json!("x"),
            |c| error(mintswarm_config::check_plan_approval(c)),
        ),
        ("landing-config", "pipeline/landing/mode", json!("x"), |c| {
            error(mintswarm_config::check_landing(c))
        }),
        (
            "report-formats",
            "pipeline/gates/report/formats",
            json!([5]),
            |c| error(mintswarm_config::check_report(c)),
        ),
        ("review-config", "pipeline/clear", json!("huge"), |c| {
            error(mintswarm_config::check_review(c))
        }),
    ];
    for (name, pointer, value, check) in rows {
        let mut config = config();
        setting(pointer, value.clone())(&mut config);
        let expected = check(&config).unwrap_or_else(|| panic!("{name}: the check accepts it"));
        let key = pointer.replace('/', ".");
        assert!(expected.starts_with(&key), "{name}: {expected}");
        let verdict = Fixture::new()
            .config(setting(pointer, value))
            .build()
            .verdict();
        let found = signal(&verdict, name);
        assert_eq!(found["result"], "fail");
        let first = &reasons(found)[0];
        assert!(
            first.starts_with(&format!("{expected}, so ")),
            "{name}: {first}"
        );
    }
}

#[test]
fn one_malformed_section_fails_only_its_signals() {
    let rows: [(&str, Value, &[&str]); 7] = [
        ("tracker/ingest", json!(5), &["trusted-ingest"]),
        (
            "pipeline/landing",
            json!("x"),
            &["landing-config", "require-human-landing"],
        ),
        ("pipeline/gates/report", json!(5), &["report-formats"]),
        (
            "pipeline/plan/approval/limits",
            json!("x"),
            &["plan-approval-config"],
        ),
        ("pipeline/clear", json!("huge"), &["review-config"]),
        ("tracker/kinds", json!(5), &["tracker-kinds"]),
        ("pipeline/foo", json!(1), &[]),
    ];
    for (pointer, value, expected) in rows {
        let verdict = Fixture::new()
            .config(setting(pointer, value))
            .build()
            .verdict();
        assert_eq!(failing(&verdict), set(expected), "{pointer}");
    }
}

/// Asserts the signal `name` passes or fails on the fixture with `edit`.
fn outcome(name: &str, edit: impl FnOnce(&mut Value), result: &str) {
    let verdict = Fixture::new().config(edit).build().verdict();
    let found = signal(&verdict, name);
    assert_eq!(found["result"], result, "{found:#}");
}

#[test]
fn an_ingest_match_is_not_read() {
    outcome("trusted-ingest", without("tracker/ingest/match"), "pass");
    for value in [json!("any"), json!("all"), json!("some")] {
        outcome(
            "trusted-ingest",
            setting("tracker/ingest/match", value),
            "pass",
        );
    }
}

#[test]
fn a_trusted_label_is_enough_for_the_signal() {
    outcome(
        "trusted-ingest",
        setting("tracker/ingest/trusted/authors", json!([])),
        "pass",
    );
}

#[test]
fn deliberate_change_unknown_ingest_key_fails() {
    outcome(
        "trusted-ingest",
        setting("tracker/ingest/extra", json!(1)),
        "fail",
    );
}

#[test]
fn deliberate_change_unknown_trusted_key_fails() {
    outcome(
        "trusted-ingest",
        setting("tracker/ingest/trusted/extra", json!([])),
        "fail",
    );
}

#[test]
fn deliberate_change_bad_pipeline_reviewers_fails_review_config() {
    for value in [json!(null), json!([5]), json!("owner")] {
        outcome(
            "review-config",
            setting("pipeline/reviewers", value),
            "fail",
        );
    }
}

/// The stages that run review rounds, each with a required review cap.
const REVIEW_STAGES: [&str; 4] = [
    "plan-review",
    "design-review",
    "decomposition-review",
    "review",
];

/// Asserts `review-config` fails on the fixture with `edit`, naming the cap of `stage`.
fn cap_fails(stage: &str, edit: impl FnOnce(&mut Value)) {
    let verdict = Fixture::new().config(edit).build().verdict();
    let found = signal(&verdict, "review-config");
    assert_eq!(found["result"], "fail", "{stage}: {found:#}");
    let first = &reasons(found)[0];
    assert!(
        first.starts_with(&format!("pipeline.{stage}.max_rounds: ")),
        "{stage}: {first}"
    );
}

#[test]
fn deliberate_change_review_without_max_rounds_fails() {
    for stage in REVIEW_STAGES {
        for value in [json!({}), json!(null)] {
            cap_fails(stage, setting(&format!("pipeline/{stage}"), value));
        }
        cap_fails(stage, without(&format!("pipeline/{stage}")));
        cap_fails(stage, without(&format!("pipeline/{stage}/max_rounds")));
    }
}

#[test]
fn deliberate_change_bad_max_rounds_fails() {
    for stage in REVIEW_STAGES {
        for value in [json!(0), json!("3"), json!(1.5), json!(true)] {
            cap_fails(
                stage,
                setting(&format!("pipeline/{stage}/max_rounds"), value),
            );
        }
    }
}

#[test]
fn review_config_passes_on_the_repository_config() {
    let snapshot = mintswarm_config::parse_yaml(mintswarm_config::test_fixtures::REPO_CONFIG)
        .expect("the snapshot is YAML");
    outcome("review-config", |config| *config = snapshot, "pass");
}

#[test]
fn deliberate_change_non_mapping_review_fails() {
    outcome(
        "review-config",
        setting("pipeline/review", json!(5)),
        "fail",
    );
}

#[test]
fn deliberate_change_unknown_review_key_fails() {
    outcome(
        "review-config",
        setting("pipeline/review/extra", json!(1)),
        "fail",
    );
}

#[test]
fn deliberate_change_non_mapping_pipeline_fails_review_and_report() {
    let verdict = Fixture::new()
        .config(setting("pipeline", json!(5)))
        .build()
        .verdict();
    assert_eq!(signal(&verdict, "review-config")["result"], "fail");
    assert_eq!(signal(&verdict, "report-formats")["result"], "fail");
}

#[test]
fn deliberate_change_falsy_converters_fail() {
    for value in [json!([]), json!(false), json!(0), json!("")] {
        outcome(
            "report-formats",
            setting("pipeline/gates/report", json!({"converters": value})),
            "fail",
        );
    }
}

#[test]
fn deliberate_change_unknown_plan_key_fails() {
    outcome(
        "plan-approval-config",
        setting("pipeline/plan/extra", json!(1)),
        "fail",
    );
}

#[test]
fn deliberate_change_plan_approval_ignores_other_sections() {
    let rows: [(&str, Value); 12] = [
        ("components/bad", json!(5)),
        ("components/", json!({"paths": []})),
        ("components/odd", json!({"paths": 5})),
        ("shared", json!(5)),
        ("pipeline/non_production", json!(null)),
        ("pipeline/non_production", json!([5])),
        ("pipeline/gates", json!(5)),
        ("pipeline/gates/tests", json!(5)),
        ("pipeline/gates/run", json!(5)),
        ("pipeline/gates/run", json!([5])),
        ("pipeline/gates/run", json!([{"name": "x"}])),
        (
            "pipeline/gates/run",
            json!([{"name": "x", "command": "echo 'unterminated"}]),
        ),
    ];
    for (pointer, value) in rows {
        let edit = move |config: &mut Value| {
            if let Some(name) = pointer.strip_prefix("components/") {
                config["components"][name] = value;
            } else {
                setting(pointer, value)(config);
            }
        };
        outcome("plan-approval-config", edit, "pass");
    }
}

#[test]
fn landing_config_refuses_what_validate_landing_refuses() {
    outcome(
        "landing-config",
        setting("pipeline/landing/extra", json!(1)),
        "fail",
    );
}

#[test]
fn trusted_ingest_drops_empty_strings() {
    outcome(
        "trusted-ingest",
        setting(
            "tracker/ingest/trusted",
            json!({"labels": [""], "authors": ["owner"]}),
        ),
        "fail",
    );
}

#[test]
fn verdict_keys_order_and_bytes_are_stable() {
    let repo = Fixture::new().build();
    let out = TempDir::new().unwrap();
    let path = out.path().join("verdict.json");
    let path_text = path.to_str().unwrap();
    let mut texts = Vec::new();
    for _ in 0..2 {
        let ran = repo.run(&["--ref", "HEAD", "--json", path_text]);
        assert_eq!(ran.code, Some(0), "{}", ran.stderr);
        texts.push(fs::read(&path).unwrap());
        let names: Vec<_> = fs::read_dir(out.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("verdict.json")]);
    }
    assert_eq!(texts[0], texts[1]);
    let text = String::from_utf8(texts[0].clone()).unwrap();
    let keys = [
        "\"tool\"",
        "\"version\"",
        "\"ref\"",
        "\"config\"",
        "\"verdict\"",
        "\"signals\"",
    ];
    let positions: Vec<usize> = keys.iter().map(|key| text.find(key).unwrap()).collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{text}");
    let verdict: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(verdict["tool"], "mintswarm-readiness");
    assert_eq!(verdict["version"], 1);
    assert_eq!(verdict["ref"]["ref"], "HEAD");
    assert_eq!(verdict["ref"]["commit"], repo.git(&["rev-parse", "HEAD"]));
    assert_eq!(verdict["config"], ".mintswarm/config.yaml");
    assert_eq!(verdict["verdict"], "ready");
    assert!(text.ends_with("}\n"));
}

#[test]
fn agents_drift_matches_render_agents_check() {
    let repo = Fixture::new()
        .after_render(PLAN_AGENT, Some("edited\n"))
        .after_render(REVIEW_AGENT, None)
        .after_render(".claude/agents/msw-gone.md", Some("old\n"))
        .build();
    let check = Command::new(BIN)
        .args(["tool", "render-agents", "--worktree", ".", "--check"])
        .current_dir(repo.path())
        .output()
        .unwrap();
    let mut expected: Vec<String> = String::from_utf8(check.stdout)
        .unwrap()
        .lines()
        .filter(|line| {
            ["missing: ", "differs: ", "orphan: "]
                .iter()
                .any(|prefix| line.starts_with(prefix))
        })
        .map(str::to_owned)
        .collect();
    expected.sort();
    assert_eq!(expected.len(), 3);
    let verdict = repo.verdict();
    let found = signal(&verdict, "agents-drift");
    assert_eq!(found["result"], "fail");
    assert_eq!(reasons(found), expected);
}

#[test]
fn agents_drift_not_applicable_without_renderer() {
    let verdict = Fixture::new()
        .remove(".mintswarm/dogfood/render-agents.py")
        .after_render(PLAN_AGENT, Some("edited\n"))
        .build()
        .verdict();
    let found = signal(&verdict, "agents-drift");
    assert_eq!(found["result"], "pass");
    assert_eq!(
        reasons(found),
        vec!["not applicable: the ref has no .mintswarm/dogfood/render-agents.py"]
    );
}

#[test]
fn agents_drift_fails_with_the_differing_lines() {
    let verdict = Fixture::new()
        .after_render(PLAN_AGENT, Some("edited\n"))
        .after_render(REVIEW_AGENT, None)
        .build()
        .verdict();
    let found = signal(&verdict, "agents-drift");
    assert_eq!(found["result"], "fail");
    assert_eq!(
        reasons(found),
        vec![
            format!("differs: {PLAN_AGENT}"),
            format!("missing: {REVIEW_AGENT}")
        ]
    );
}

#[test]
fn agents_drift_fails_on_a_source_error() {
    let repo = Fixture::new()
        .after_render(".mintswarm/stages/fragments/orphan.md", Some("x\n"))
        .build();
    let (verdict, ran) = repo.verdict_with(&[], &[]);
    assert_eq!(ran.code, Some(1));
    let found = signal(&verdict, "agents-drift");
    assert_eq!(found["result"], "fail");
    let reasons = reasons(found);
    assert_eq!(reasons.len(), 1);
    assert!(
        reasons[0].ends_with(", so the stage agents cannot be rendered"),
        "{reasons:?}"
    );
    assert!(!reasons[0].contains("msw-readiness-"), "{reasons:?}");
}

#[test]
fn agents_drift_fails_on_a_symlink_or_directory_in_scope() {
    let verdict = Fixture::new()
        .after_render(".mintswarm/stages/dir.md/inner.txt", Some("x\n"))
        .build()
        .verdict();
    assert_eq!(
        reasons(signal(&verdict, "agents-drift")),
        vec![".mintswarm/stages/dir.md is a directory, so the renderer cannot read it"]
    );
    let verdict = Fixture::new()
        .link_after_render(".mintswarm/stages/link.md", "plan.md")
        .build()
        .verdict();
    let found = signal(&verdict, "agents-drift");
    assert_eq!(found["result"], "fail");
    assert_eq!(
        reasons(found),
        vec![
            ".mintswarm/stages/link.md is not a regular file (mode 120000), so the renderer \
             cannot read it"
        ]
    );
}

/// A fixture whose gates are `gates`, `(name, command, timeout)`.
fn gated(gates: &[(&str, &str, Option<u64>)]) -> Repo {
    let run: Vec<Value> = gates
        .iter()
        .map(|(name, command, timeout)| match timeout {
            Some(timeout) => json!({"name": name, "command": command, "timeout": timeout}),
            None => json!({"name": name, "command": command}),
        })
        .collect();
    Fixture::new()
        .config(setting("pipeline/gates/run", json!(run)))
        .build()
}

/// The gate signals of a verdict, as `(signal, result, reasons)`.
fn gate_signals(verdict: &Value) -> Vec<(String, String, Vec<String>)> {
    verdict["signals"]
        .as_array()
        .expect("the fixture is as built")[24..]
        .iter()
        .map(|signal| {
            (
                signal["signal"]
                    .as_str()
                    .expect("the fixture is as built")
                    .to_owned(),
                signal["result"]
                    .as_str()
                    .expect("the fixture is as built")
                    .to_owned(),
                reasons(signal),
            )
        })
        .collect()
}

/// Whether the directory at `path` is empty.
fn empty(path: &Path) -> bool {
    fs::read_dir(path)
        .expect("the fixture is as built")
        .next()
        .is_none()
}

/// Polls until the process whose pid is in `file` is gone, for at most 10 s.
fn gone(file: &Path) -> bool {
    let pid: i32 = fs::read_to_string(file)
        .expect("the pid file")
        .trim()
        .parse()
        .expect("a pid");
    let pid = rustix::process::Pid::from_raw(pid).expect("a positive pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if rustix::process::test_kill_process(pid).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The worktrees `git worktree list` shows.
fn worktrees(repo: &Repo) -> usize {
    repo.git(&["worktree", "list", "--porcelain"])
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}

#[test]
fn run_gates_pass_fail_and_timeout() {
    let repo = gated(&[
        ("ok", "true", None),
        ("broken", "exit 3", None),
        ("slow", "sleep 30", Some(1)),
    ]);
    let tmp = TempDir::new().unwrap();
    let (verdict, ran) = repo.verdict_with(&["--run-gates"], &[("TMPDIR", tmp.path().as_os_str())]);
    assert_eq!(ran.code, Some(1));
    assert_eq!(
        gate_signals(&verdict),
        vec![
            ("gate:ok".to_owned(), "pass".to_owned(), vec![]),
            (
                "gate:broken".to_owned(),
                "fail".to_owned(),
                vec!["exit code 3".to_owned()]
            ),
            (
                "gate:slow".to_owned(),
                "fail".to_owned(),
                vec!["timed out after 1 s".to_owned()]
            ),
        ]
    );
    assert!(
        ran.stdout
            .contains("\nfail    gates gate:broken: exit code 3\n")
    );
    assert!(empty(tmp.path()));
    assert_eq!(worktrees(&repo), 1);
}

#[test]
fn run_gates_leave_no_process_worktree_or_directory() {
    let repo = gated(&[(
        "bg",
        "sleep 300 & echo $! > \"$MSW_TEST_DIR/bg.pid\"; pwd > \"$MSW_TEST_DIR/wt\"; exit 0",
        None,
    )]);
    let tmp = TempDir::new().unwrap();
    let record = TempDir::new().unwrap();
    let (verdict, _) = repo.verdict_with(
        &["--run-gates"],
        &[
            ("TMPDIR", tmp.path().as_os_str()),
            ("MSW_TEST_DIR", record.path().as_os_str()),
        ],
    );
    assert_eq!(
        gate_signals(&verdict),
        vec![("gate:bg".to_owned(), "pass".to_owned(), vec![])]
    );
    assert!(
        gone(&record.path().join("bg.pid")),
        "the background process outlived the gate"
    );
    let worktree = fs::read_to_string(record.path().join("wt")).unwrap();
    assert!(!Path::new(worktree.trim()).exists(), "{worktree}");
    assert_eq!(worktrees(&repo), 1);
    assert!(empty(tmp.path()));
}

#[test]
fn run_gates_check_out_with_the_repository_filters() {
    let repo = Fixture::new()
        .text(".gitattributes", "f.txt filter=up\n")
        .text("f.txt", "abc\n")
        .git_config("filter.up.smudge", "tr a-z A-Z")
        .config(setting(
            "pipeline/gates/run",
            json!([{"name": "smudged", "command": "grep -q ABC f.txt"}]),
        ))
        .build();
    assert_eq!(repo.git(&["show", "HEAD:f.txt"]), "abc");
    let tmp = TempDir::new().unwrap();
    let (verdict, _) = repo.verdict_with(&["--run-gates"], &[("TMPDIR", tmp.path().as_os_str())]);
    assert_eq!(
        gate_signals(&verdict),
        vec![("gate:smudged".to_owned(), "pass".to_owned(), vec![])]
    );
    assert!(empty(tmp.path()));
    assert_eq!(worktrees(&repo), 1);
}

#[test]
fn run_gates_with_no_runnable_gate_fails_gate_run() {
    let repo = gated(&[("", "true", None)]);
    let (verdict, _) = repo.verdict_with(&["--run-gates"], &[]);
    assert_eq!(
        gate_signals(&verdict),
        vec![(
            "gate-run".to_owned(),
            "fail".to_owned(),
            vec!["pipeline.gates.run has no gate that can run".to_owned()]
        )]
    );
    let repo = Fixture::new().no_config().build();
    let commit = repo.git(&["rev-parse", "HEAD"]);
    let (verdict, _) = repo.verdict_with(&["--run-gates"], &[]);
    assert_eq!(
        gate_signals(&verdict),
        vec![(
            "gate-run".to_owned(),
            "fail".to_owned(),
            vec![format!("no .mintswarm/config.yaml at {commit}")]
        )]
    );
}

/// Polls until `path` exists, for at most 20 s.
fn appears(path: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// Starts `--run-gates` on a gate that records its pids and worktree and then waits, sends
/// `signal` once the record is there, and checks that everything is cleaned up and the run
/// exits 2.
fn signalled_during_gates(signal: rustix::process::Signal, name: &str) {
    let repo = gated(&[(
        "wait",
        "sleep 300 & echo $! > \"$MSW_TEST_DIR/bg.pid\"; echo $$ > \"$MSW_TEST_DIR/gate.pid\"; \
         pwd > \"$MSW_TEST_DIR/wt.tmp\"; mv \"$MSW_TEST_DIR/wt.tmp\" \"$MSW_TEST_DIR/wt\"; \
         sleep 300",
        None,
    )]);
    let tmp = TempDir::new().expect("the fixture is as built");
    let record = TempDir::new().expect("the fixture is as built");
    let out = TempDir::new().expect("the fixture is as built");
    let verdict = out.path().join("verdict.json");
    let mut child: Child = repo
        .command(
            &[
                "--ref",
                "HEAD",
                "--json",
                verdict.to_str().expect("the fixture is as built"),
                "--run-gates",
            ],
            &[
                ("TMPDIR", tmp.path().as_os_str()),
                ("MSW_TEST_DIR", record.path().as_os_str()),
            ],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the fixture is as built");
    let wt = record.path().join("wt");
    assert!(appears(&wt), "the gate never recorded its worktree");
    let pid = rustix::process::Pid::from_child(&child);
    rustix::process::kill_process(pid, signal).expect("the fixture is as built");
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().expect("the fixture is as built").is_none() {
        assert!(Instant::now() < deadline, "the tool did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ran = Ran::of(child.wait_with_output().expect("the fixture is as built"));
    assert_eq!(ran.code, Some(2), "{}", ran.stderr);
    assert_eq!(
        ran.stderr,
        format!("readiness: terminated by {name} while running the gates\n")
    );
    assert!(ran.stdout.is_empty());
    assert!(gone(&record.path().join("gate.pid")));
    assert!(gone(&record.path().join("bg.pid")));
    let worktree = fs::read_to_string(&wt).expect("the fixture is as built");
    assert!(!Path::new(worktree.trim()).exists(), "{worktree}");
    assert_eq!(worktrees(&repo), 1);
    assert!(empty(tmp.path()));
    assert!(!verdict.exists());
}

#[test]
fn sigterm_during_gates_kills_the_group_removes_the_worktree_and_exits_2() {
    signalled_during_gates(rustix::process::Signal::TERM, "SIGTERM");
}

#[test]
fn sigint_and_sighup_during_gates_clean_up_and_exit_2() {
    signalled_during_gates(rustix::process::Signal::INT, "SIGINT");
    signalled_during_gates(rustix::process::Signal::HUP, "SIGHUP");
}

#[test]
fn runs_no_dogfood_script_and_no_yq() {
    let mut fixture = Fixture::new();
    for helper in [
        "plan-approval/floor.py",
        "landing/floor.py",
        "report-gates.py",
        "plan-approval/decision.py",
        "run-gates.py",
        "readiness/check.py",
    ] {
        fixture = fixture.text(
            &format!(".mintswarm/dogfood/{helper}"),
            "raise SystemExit(9)\n",
        );
    }
    let repo = fixture.build();
    let bin = TempDir::new().unwrap();
    let marker = bin.path().join("marker");
    for name in ["python3", "python", "yq"] {
        let path = bin.path().join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\necho {name} >> '{}'\n", marker.display()),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut path = PathBuf::from(bin.path()).into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let (verdict, ran) = repo.verdict_with(&[], &[("PATH", path.as_os_str())]);
    assert_eq!(ran.code, Some(0), "{verdict:#}");
    assert!(!marker.exists(), "a Python helper or yq ran");
}
