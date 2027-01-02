//! Tests of the Claude Code launch: its environment holds only the allowlisted variables and the
//! fixed ones that keep native harness memory off, the
//! session reads nothing from standard input, the MCP file and the setting sources keep outside
//! configuration out, and the stage's tools are offered with `--tools` and nothing allowed.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mintswarm_config::{StageFrontmatter, Tier};
use mintswarm_domain::permissions::Capability;
use serde_json::Value;
use tempfile::TempDir;

use crate::harness::adapter::{HarnessAdapter, Launch, LaunchError, StageLaunch};
use crate::harness::claude::adapter::ClaudeAdapter;
use crate::harness::claude::launch::{ENVIRONMENT, FIXED_ENVIRONMENT, MCP_FILE};
use crate::harness::claude::pins::Pins;

/// The variables a hostile parent holds beside the allowlisted ones.
const SECRETS: [&str; 5] = [
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "SSH_AUTH_SOCK",
    "GIT_DIR",
    "MSW_X",
];

/// The variables the shell of a stand-in sets of its own.
const SHELL_OWN: [&str; 3] = ["PWD", "SHLVL", "_"];

/// The variable that turns [`stdin_helper`] on, naming the world's directory.
const STDIN_ENV: &str = "MINTSWARM_TEST_CLAUDE_STDIN";

/// A stage world: a stand-in directory, a tool directory, a harness directory and a worktree.
pub(super) struct World {
    _dir: Option<TempDir>,
    root: PathBuf,
}

impl World {
    pub(super) fn new() -> World {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        World::at(Some(dir), root)
    }

    fn at(dir: Option<TempDir>, root: PathBuf) -> World {
        for name in ["bin", "tools", "harness", "work"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        World { _dir: dir, root }
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Writes the stand-in `claude`, a shell script with `body`.
    pub(super) fn claude(&self, body: &str) {
        let path = self.path("bin/claude");
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A parent `PATH` of the stand-in directory, then the test process's own `PATH`.
    pub(super) fn parent_path(&self) -> OsString {
        let mut path = self.path("bin").into_os_string();
        if let Ok(own) = std::env::var("PATH") {
            path.push(":");
            path.push(own);
        }
        path
    }

    /// An adapter over a parent that holds [`SECRETS`], `HOME` and [`parent_path`](Self::parent_path).
    pub(super) fn adapter(&self) -> ClaudeAdapter {
        self.adapter_with(self.parent_path())
    }

    /// An adapter over a parent that holds [`SECRETS`], `HOME` and `path` as its `PATH`.
    pub(super) fn adapter_with(&self, path: OsString) -> ClaudeAdapter {
        let mut parent: BTreeMap<OsString, OsString> = SECRETS
            .iter()
            .map(|name| (OsString::from(name), OsString::from("secret")))
            .collect();
        parent.insert("HOME".into(), self.path("home").into());
        parent.insert("PATH".into(), path);
        ClaudeAdapter::new(parent)
    }

    /// A stage with `capabilities`.
    pub(super) fn stage(&self, capabilities: Vec<Capability>) -> StageLaunch {
        StageLaunch {
            frontmatter: StageFrontmatter {
                name: "plan".to_owned(),
                description: "Plans an issue.".to_owned(),
                capabilities,
                tier: Tier::Strong,
                includes: Vec::new(),
            },
            body: "# Plan\n\nThe stage body.\n".to_owned(),
            instructions: "The project instructions.".to_owned(),
            prompt: "Plan the issue.".to_owned(),
            model: None,
            effort: Some("high".to_owned()),
            max_turns: Some(40),
            worktree: self.path("work"),
            harness_dir: self.path("harness"),
            tool_dir: self.path("tools"),
        }
    }

    pub(super) fn launch(&self) -> Launch {
        self.adapter()
            .launch(&self.stage(vec![
                Capability::Read,
                Capability::Search,
                Capability::Shell,
            ]))
            .unwrap()
    }
}

/// The argument after the first `flag` of `launch`.
fn after<'a>(launch: &'a Launch, flag: &str) -> &'a OsStr {
    let at = launch
        .args
        .iter()
        .position(|arg| arg == flag)
        .unwrap_or_else(|| panic!("no {flag} in {:?}", launch.args));
    &launch.args[at + 1]
}

#[test]
fn the_environment_holds_only_the_allowlisted_variables() {
    let world = World::new();
    world.claude("exit 0\n");
    let launch = world.launch();
    let mut tool_first = world.path("tools").into_os_string();
    tool_first.push(":");
    tool_first.push(world.parent_path());
    let expected: BTreeMap<OsString, OsString> = [
        (
            OsString::from("CLAUDE_CODE_DISABLE_AUTO_MEMORY"),
            OsString::from("1"),
        ),
        (OsString::from("HOME"), world.path("home").into_os_string()),
        (OsString::from("PATH"), tool_first),
    ]
    .into_iter()
    .collect();
    assert_eq!(launch.env, expected);
    assert_eq!(launch.program, world.path("bin/claude"));
    assert_eq!(launch.cwd, world.path("work"));
}

#[tokio::test]
async fn the_session_sees_none_of_the_parent_secrets() {
    let world = World::new();
    world.claude("env\n");
    let output = world.launch().command().output().await.unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let keys: Vec<&str> = text
        .lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect();
    for secret in SECRETS {
        assert!(!keys.contains(&secret), "{secret} reached the session");
    }
    for key in &keys {
        assert!(
            *key == "PATH"
                || ENVIRONMENT.contains(key)
                || FIXED_ENVIRONMENT.iter().any(|(name, _)| name == key)
                || SHELL_OWN.contains(key),
            "{key} is not allowlisted"
        );
    }
    assert!(keys.contains(&"PATH") && keys.contains(&"HOME"));
    assert!(
        text.lines()
            .any(|line| line == "CLAUDE_CODE_DISABLE_AUTO_MEMORY=1"),
        "native harness memory is not off in {text:?}"
    );
}

#[test]
fn native_harness_memory_is_off_whatever_the_parent_holds() {
    let world = World::new();
    world.claude("exit 0\n");
    let mut parent: BTreeMap<OsString, OsString> = BTreeMap::new();
    parent.insert("HOME".into(), world.path("home").into());
    parent.insert("PATH".into(), world.parent_path());
    parent.insert("CLAUDE_CODE_DISABLE_AUTO_MEMORY".into(), "0".into());
    let adapter = ClaudeAdapter::new(parent);
    let first = adapter
        .launch(&world.stage(vec![Capability::Read]))
        .unwrap();
    let name = OsStr::new("CLAUDE_CODE_DISABLE_AUTO_MEMORY");
    assert_eq!(first.env.get(name), Some(&OsString::from("1")));
    let corrective = adapter.correct(&first, "s-first", "Give the result block.");
    assert_eq!(corrective.env.get(name), Some(&OsString::from("1")));
}

/// Not a test of its own: [`the_session_reads_nothing_from_standard_input`] runs it in a child
/// process whose standard input holds bytes. It launches a stand-in that counts the bytes it
/// reads from its own standard input. Without [`STDIN_ENV`] it does nothing.
#[tokio::test]
#[ignore = "a helper run by another test in a child process"]
async fn stdin_helper() {
    let Some(root) = std::env::var_os(STDIN_ENV) else {
        return;
    };
    let world = World::at(None, PathBuf::from(root));
    let status = world.launch().command().status().await.unwrap();
    assert!(status.success());
}

#[test]
fn the_session_reads_nothing_from_standard_input() {
    let world = World::new();
    let count = world.path("count");
    world.claude(&format!("wc -c > '{}'\n", count.display()));
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "harness::tests::claude_launch::stdin_helper",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(STDIN_ENV, world.path(""))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"bytes the session must not read\n")
        .unwrap();
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("the child process did not end");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "the child process failed: {status}");
    assert_eq!(std::fs::read_to_string(&count).unwrap().trim(), "0");
}

#[test]
fn the_mcp_file_is_empty_and_no_setting_source_loads() {
    let world = World::new();
    world.claude("exit 0\n");
    let launch = world.launch();
    let mcp = world.path("harness").join(MCP_FILE);
    let servers: Value = serde_json::from_slice(&std::fs::read(&mcp).unwrap()).unwrap();
    assert_eq!(servers, serde_json::json!({ "mcpServers": {} }));
    assert_eq!(after(&launch, "--mcp-config"), mcp.as_os_str());
    assert!(launch.args.iter().any(|arg| arg == "--strict-mcp-config"));
    assert_eq!(after(&launch, "--setting-sources"), "");
    for arg in &launch.args {
        let arg = arg.to_string_lossy();
        for source in ["project", "local", "user"] {
            assert!(
                !arg.split(',').any(|word| word == source),
                "{arg:?} names a setting source"
            );
        }
    }
}

#[test]
fn read_search_and_shell_offer_exactly_read_grep_glob_and_bash() {
    let world = World::new();
    world.claude("exit 0\n");
    let launch = world.launch();
    assert_eq!(after(&launch, "--tools"), "Read,Grep,Glob,Bash");
    let agents: Value = serde_json::from_str(after(&launch, "--agents").to_str().unwrap()).unwrap();
    assert_eq!(
        agents["msw-plan"]["tools"],
        serde_json::json!(["Read", "Grep", "Glob", "Bash"])
    );
    assert_eq!(agents["msw-plan"]["prompt"], "# Plan\n\nThe stage body.\n");
    assert_eq!(after(&launch, "--agent"), "msw-plan");
    for refused in [
        "--allowedTools",
        "--allowed-tools",
        "--dangerously-skip-permissions",
        "--settings",
        "--permission-prompt-tool",
    ] {
        assert!(
            !launch.args.iter().any(|arg| arg == refused),
            "{refused} is passed"
        );
    }
}

#[test]
fn every_pinned_flag_has_the_pin_spelling() {
    let world = World::new();
    world.claude("exit 0\n");
    let launch = world.launch();
    let pin = Pins::get().newest();
    let words = |words: &[String]| -> Vec<OsString> { words.iter().map(OsString::from).collect() };
    assert_eq!(
        launch.args[..pin.stream_json.len()],
        words(&pin.stream_json)[..]
    );
    for flag in [
        &pin.permission_mode,
        &pin.isolation_plugins,
        &pin.isolation_mcp,
        &pin.restrict_tools,
        &pin.append_system_prompt,
        &pin.model,
        &pin.max_turns,
        pin.effort.as_ref().unwrap(),
    ] {
        let flag = words(flag);
        assert!(
            launch.args.windows(flag.len()).any(|window| window == flag),
            "{flag:?} not in {:?}",
            launch.args
        );
    }
    assert_eq!(after(&launch, "--permission-mode"), "default");
    assert_eq!(after(&launch, "--model"), "opus");
    assert_eq!(after(&launch, "--effort"), "high");
    assert_eq!(after(&launch, "--max-turns"), "40");
    assert_eq!(
        after(&launch, "--append-system-prompt"),
        "The project instructions."
    );
    assert_eq!(launch.args.last().unwrap(), "Plan the issue.");
}

#[test]
fn a_launch_without_claude_on_the_path_is_missing() {
    let world = World::new();
    let error = world
        .adapter_with(world.path("bin").into_os_string())
        .launch(&world.stage(vec![Capability::Read]))
        .unwrap_err();
    assert!(matches!(error, LaunchError::Missing { .. }), "{error:?}");
    assert!(!Path::new(&world.path("harness").join(MCP_FILE)).exists());
}

#[test]
fn a_tool_directory_that_cannot_go_on_the_path_is_refused() {
    let world = World::new();
    world.claude("exit 0\n");
    let mut stage = world.stage(vec![Capability::Read]);
    stage.tool_dir = world.path("tools:more");
    let error = world.adapter().launch(&stage).unwrap_err();
    assert!(matches!(error, LaunchError::Path { .. }), "{error:?}");
}
