//! The launch of a Claude Code stage session: its environment, its program and its arguments.
//!
//! - **Environment.** Built from empty: [`ENVIRONMENT`], each variable only when the parent has
//!   it, and `PATH` as the attempt's tool directory followed by the parent's `PATH`. No token, SSH
//!   agent, git variable or variable of mintswarm's own reaches the session.
//! - **Program.** `claude`, resolved against that `PATH`; the worktree is the working directory.
//! - **Arguments.** Each pinned flag as the newest pin in `versions.toml` spells it ([`Pins`]),
//!   and `--setting-sources`, `--agents` and `--agent` as the Claude Code 2.1.348 recording in
//!   `recorded/claude.toml` spells them (`outside-settings`, `agents-flag`): headless
//!   stream-json, the pinned permission mode, no setting source, the plugin isolation flag, the
//!   attempt's `mcp.json` alone, the stage's tools offered with `--tools`, the stage as the
//!   inline agent and the session run as it, the project instructions appended to the system
//!   prompt, the model, the effort and the turn limit when given, and the prompt last, after
//!   `--`.
//!
//! No `--allowedTools`, `--dangerously-skip-permissions`, `--settings` or
//! `--permission-prompt-tool` is passed: tools are only offered, and the permission hook and the
//! prompt tool are planned (#1870).

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use mintswarm_config::StageFrontmatter;
use serde_json::json;

use super::pins::Pins;
use super::{AGENT_PREFIX, stage_tools};
use crate::harness::adapter::{Launch, LaunchError};
use crate::harness::render::tier_model;

/// The program a launch runs.
pub const PROGRAM: &str = "claude";

/// The harness's name, as the config and the tiers name it.
pub const HARNESS: &str = "claude";

/// The variables a session gets from the parent, each only when the parent has it, beside the
/// `PATH` the launch builds.
pub const ENVIRONMENT: [&str; 7] = [
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TERM",
    "TMPDIR",
    "CLAUDE_CONFIG_DIR",
];

/// The flag that limits the setting sources; the launch gives it an empty value, so that no
/// user, project or local settings load.
pub const SETTING_SOURCES: &str = "--setting-sources";

/// The flag that defines agents inline.
pub const AGENTS: &str = "--agents";

/// The flag that runs the session as a named agent.
pub const AGENT: &str = "--agent";

/// The name of the MCP file in the attempt's harness directory.
pub const MCP_FILE: &str = "mcp.json";

/// What a stage session is launched with.
#[derive(Clone, Debug)]
pub struct StageLaunch {
    /// The stage's frontmatter.
    pub frontmatter: StageFrontmatter,
    /// The stage's body, with its fragments spliced in.
    pub body: String,
    /// The project instructions, appended to the system prompt.
    pub instructions: String,
    /// The prompt of the first turn.
    pub prompt: String,
    /// The model, when it overrides the stage's tier.
    pub model: Option<String>,
    /// The effort, when one is set.
    pub effort: Option<String>,
    /// The turn limit, when one is set.
    pub max_turns: Option<u32>,
    /// The worktree the session runs in.
    pub worktree: PathBuf,
    /// The attempt's harness directory, which gets the attempt files.
    pub harness_dir: PathBuf,
    /// The attempt's tool directory, first on `PATH`.
    pub tool_dir: PathBuf,
}

/// The launch of `stage` from the `parent` environment, writing `<harness dir>/mcp.json`.
pub fn build(
    parent: &BTreeMap<OsString, OsString>,
    stage: &StageLaunch,
) -> Result<Launch, LaunchError> {
    let env = environment(parent, &stage.tool_dir)?;
    let program = find(PROGRAM, env.get(OsStr::new("PATH"))).ok_or(LaunchError::Missing {
        program: PROGRAM.to_owned(),
    })?;
    let mcp = stage.harness_dir.join(MCP_FILE);
    std::fs::write(&mcp, json!({ "mcpServers": {} }).to_string()).map_err(|source| {
        LaunchError::Io {
            path: mcp.clone(),
            source,
        }
    })?;
    Ok(Launch {
        program,
        args: arguments(stage, &mcp),
        env,
        cwd: stage.worktree.clone(),
    })
}

/// The session's environment: [`ENVIRONMENT`] from `parent`, and `PATH` starting at `tool_dir`.
fn environment(
    parent: &BTreeMap<OsString, OsString>,
    tool_dir: &Path,
) -> Result<BTreeMap<OsString, OsString>, LaunchError> {
    let mut env: BTreeMap<OsString, OsString> = ENVIRONMENT
        .iter()
        .filter_map(|name| {
            parent
                .get(OsStr::new(name))
                .map(|value| (OsString::from(name), value.clone()))
        })
        .collect();
    let rest = parent
        .get(OsStr::new("PATH"))
        .map(|path| std::env::split_paths(path).collect::<Vec<_>>())
        .unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(tool_dir.to_path_buf()).chain(rest)).map_err(
        |error| LaunchError::Io {
            path: tool_dir.to_path_buf(),
            source: io::Error::new(io::ErrorKind::InvalidInput, error),
        },
    )?;
    env.insert(OsString::from("PATH"), path);
    Ok(env)
}

/// The executable `program` in the first absolute directory of `path` that holds one.
fn find(program: &str, path: Option<&OsString>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|entry| entry.is_absolute())
        .map(|entry| entry.join(program))
        .find(|file| {
            file.metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// The arguments of `stage`'s first turn, with `mcp` as the MCP file.
fn arguments(stage: &StageLaunch, mcp: &Path) -> Vec<OsString> {
    let pin = Pins::get().newest();
    let frontmatter = &stage.frontmatter;
    let tools = stage_tools(frontmatter);
    let agent = format!("{AGENT_PREFIX}{}", frontmatter.name);
    let inline = json!({ &agent: {
        "description": frontmatter.description,
        "prompt": stage.body,
        "tools": tools,
    }});
    let model = stage
        .model
        .clone()
        .or_else(|| tier_model(HARNESS, frontmatter.tier).map(str::to_owned))
        .unwrap_or_default();

    let mut args: Vec<OsString> = Vec::new();
    let mut flag = |words: &[String], value: Option<&OsStr>| {
        args.extend(words.iter().map(OsString::from));
        if let Some(value) = value {
            args.push(value.to_owned());
        }
    };
    flag(&pin.stream_json, None);
    flag(
        &pin.permission_mode,
        Some(OsStr::new(&pin.permission_value)),
    );
    flag(&[SETTING_SOURCES.to_owned()], Some(OsStr::new("")));
    flag(&pin.isolation_plugins, None);
    flag(&pin.isolation_mcp, Some(mcp.as_os_str()));
    flag(&pin.restrict_tools, Some(OsStr::new(&tools.join(","))));
    flag(&[AGENTS.to_owned()], Some(OsStr::new(&inline.to_string())));
    flag(&[AGENT.to_owned()], Some(OsStr::new(&agent)));
    flag(
        &pin.append_system_prompt,
        Some(OsStr::new(&stage.instructions)),
    );
    flag(&pin.model, Some(OsStr::new(&model)));
    if let (Some(effort), Some(words)) = (&stage.effort, &pin.effort) {
        flag(words, Some(OsStr::new(effort)));
    }
    if let Some(turns) = stage.max_turns {
        flag(&pin.max_turns, Some(OsStr::new(&turns.to_string())));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(&stage.prompt));
    args
}
