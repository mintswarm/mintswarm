//! `mintswarm-runner [--work-dir RUNNER_DIR] tool job-agent --worktree DIR --job JOB --stage
//! STAGE`, and `... --job JOB --remove`: binds a stage of a job on the runner daemon and writes
//! the per-job agent bound to it, or ends the job and deletes its agents.
//!
//! The dogfood session runs it from the main checkout before each stage. `DIR` is where
//! `.mintswarm/pipelines/agents/` names the stage and where `.claude/agents/` is written; it may be any
//! directory. The job tools socket is `RUNNER_DIR/run/tools.sock` ([`TOOLS_SOCKET`]).
//!
//! `JOB` and `STAGE` must each match `[a-z0-9]+(-[a-z0-9]+)*` in full, so the agent's name
//! `msw-job-JOB--STAGE` splits one way and stays a valid subagent name. `STAGE` must be a stage
//! of `DIR/.mintswarm/pipelines/agents/`, and the step bound is `STAGE`.
//!
//! - Binding renders the stage as [`render_agents`](super::render_agents) does and formats it with
//!   [`claude_job_agent`]: the stage's tools followed by the two [`JOB_TOOLS`](crate::harness::claude::JOB_TOOLS), and an
//!   `mcpServers` list holding one inline [`JOB_SERVER`] entry that runs `node
//!   DIR/build/mcp/job-mcp/index.mjs --job JOB --step STAGE --socket RUNNER_DIR/run/tools.sock`,
//!   with absolute paths. A rendering that would grant any `mcp__mintswarm-session` tool, or any
//!   `mcp__plugin_mintswarm-session_` tool of the session plugin, is refused. An identical
//!   `DIR/.claude/agents/msw-job-JOB--STAGE.md` is kept and a different one refused, both before
//!   the daemon is called. It then calls `BindStage`; when `DIR` is in a git work tree, it lists
//!   the file in the tree's exclude file ([`exclude`](crate::harness::exclude)), for a kept file too; it then writes the
//!   file atomically and prints `pin <pin>` and then `wrote <path>` or `kept <path>`, exit 0. A
//!   failed exclude update writes no agent, and a later bind repeats both.
//! - `--remove` calls `EndJob`, then deletes every `msw-job-JOB--<step>.md` in
//!   `DIR/.claude/agents/`, printing `removed <path>` for each, and stops at the first that
//!   cannot be deleted. The lines of the files it deleted are then dropped from the exclude file
//!   ([`harness::exclude`](crate::harness::exclude)), even when a deletion or `EndJob` failed. It reports the first of a failed
//!   deletion, a failed exclude update and a failed `EndJob`, exit 2.
//!
//! A refused argument, stage or rendering, a socket that is absent or answers with an
//! error, and a file that cannot be read, written, deleted or updated are one `job-agent: ` line on
//! stderr and exit 2; a refusal before the daemon is called makes no call and writes nothing.
//! Paths on stdout are relative to `DIR`.

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use hyper_util::rt::TokioIo;
use mintswarm_proto::runner::local::v1::job_tools_service_client::JobToolsServiceClient;
use mintswarm_proto::runner::local::v1::{BindStageRequest, EndJobRequest};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::io_phrase::{read_phrase, write_phrase};
use tonic::transport::{Channel, Endpoint, Uri};

use super::atomic_write;
use super::render_agents::{AGENTS_DIR, stages};
use crate::harness::claude::{
    JOB_AGENT_PREFIX, JOB_SERVER, JOB_STEP_SEPARATOR, McpServer, claude_job_agent, job_agent_name,
    job_agent_tools,
};
use crate::harness::exclude::{exclude, unexclude};
use crate::runner_dir::TOOLS_SOCKET;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool job-agent --worktree DIR --job JOB \
                         (--stage STAGE | --remove)";

/// The generator a per-job agent's header names.
pub const GENERATOR: &str = "mintswarm-runner tool job-agent";

/// The job MCP's bundle, relative to `DIR`.
pub const JOB_MCP_BUNDLE: &str = "build/mcp/job-mcp/index.mjs";

/// The program that runs the job MCP's bundle.
pub const NODE: &str = "node";

/// The prefixes of the session MCP's tools, which a per-job agent never grants: the server as a
/// project or user server, and any server of the session plugin.
pub const SESSION_TOOL_PREFIXES: [&str; 2] =
    ["mcp__mintswarm-session", "mcp__plugin_mintswarm-session_"];

/// What the tool is asked to do.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    /// Bind the stage and write its agent.
    Bind { job: String, step: String },
    /// End the job and delete its agents.
    Remove { job: String },
}

/// Runs the tool on `argv`, the arguments after `tool job-agent --worktree DIR` exactly as
/// given, in the directory `worktree`, with the runner directory `work_dir`. Failures to
/// write either stream are ignored.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    work_dir: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let Some(action) = parse_args(argv) else {
        let _ = writeln!(stderr, "{USAGE}");
        return Err(Unusable::new(USAGE));
    };
    let socket = work_dir.join(TOOLS_SOCKET);
    let outcome = match action {
        Action::Bind { job, step } => bind(worktree, &socket, &job, &step, stdout),
        Action::Remove { job } => remove(worktree, &socket, &job, stdout),
    };
    let _ = stdout.flush();
    if let Err(unusable) = &outcome {
        let _ = writeln!(stderr, "job-agent: {unusable}");
    }
    outcome
}

/// The action `argv` asks for: `--job JOB` and exactly one of `--stage STAGE` and `--remove`,
/// in any order, each once; `None` for anything else.
fn parse_args(argv: &[OsString]) -> Option<Action> {
    let mut job = None;
    let mut step = None;
    let mut remove = false;
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        let slot = match arg.to_str()? {
            "--job" => &mut job,
            "--stage" => &mut step,
            "--remove" if !remove => {
                remove = true;
                continue;
            }
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(args.next()?.to_str()?.to_owned());
    }
    match (job?, step, remove) {
        (job, Some(step), false) => Some(Action::Bind { job, step }),
        (job, None, true) => Some(Action::Remove { job }),
        _ => None,
    }
}

/// Whether `name` matches `[a-z0-9]+(-[a-z0-9]+)*` in full: a job id or step that keeps
/// `msw-job-JOB--STEP` split one way.
pub(crate) fn valid_name(name: &str) -> bool {
    name.split('-').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    })
}

/// Refuses a `value` of `flag` that is not a [`valid_name`].
fn check_name(flag: &str, value: &str) -> Result<(), Unusable> {
    if valid_name(value) {
        Ok(())
    } else {
        Err(Unusable::new(format!(
            "{flag} {value:?} does not match [a-z0-9]+(-[a-z0-9]+)*"
        )))
    }
}

/// The first of `tools` that is a session MCP tool, which a per-job agent never grants.
pub(crate) fn session_grant<'a>(tools: &[&'a str]) -> Option<&'a str> {
    tools.iter().copied().find(|tool| {
        SESSION_TOOL_PREFIXES
            .iter()
            .any(|prefix| tool.starts_with(prefix))
    })
}

/// The per-job agent's path relative to `DIR`.
fn agent_path(job: &str, step: &str) -> PathBuf {
    Path::new(AGENTS_DIR).join(format!("{}.md", job_agent_name(job, step)))
}

/// Binds `step` of `job` and writes its agent.
fn bind(
    worktree: &Path,
    socket: &Path,
    job: &str,
    step: &str,
    stdout: &mut impl Write,
) -> Result<Verdict, Unusable> {
    check_name("--job", job)?;
    check_name("--stage", step)?;
    let stage = stages(worktree)?
        .into_iter()
        .find(|stage| stage.frontmatter.name == step)
        .ok_or_else(|| {
            Unusable::new(format!(
                "no stage {step} in {}",
                Path::new(crate::harness::render::STAGES_DIR).display()
            ))
        })?;
    let tools = job_agent_tools(&stage.frontmatter);
    if let Some(tool) = session_grant(&tools) {
        return Err(Unusable::new(format!(
            "the agent of stage {step} would grant the session MCP tool {tool}"
        )));
    }
    let server = McpServer {
        name: JOB_SERVER.to_owned(),
        command: NODE.to_owned(),
        args: vec![
            worktree.join(JOB_MCP_BUNDLE).display().to_string(),
            "--job".to_owned(),
            job.to_owned(),
            "--step".to_owned(),
            step.to_owned(),
            "--socket".to_owned(),
            socket.display().to_string(),
        ],
    };
    let text = claude_job_agent(
        &stage.frontmatter,
        &stage.body,
        &stage.sources,
        GENERATOR,
        (job, step),
        &tools,
        &server,
    );
    let path = agent_path(job, step);
    let kept = match std::fs::read(worktree.join(&path)) {
        Ok(bytes) if bytes == text.as_bytes() => true,
        Ok(_) => {
            return Err(Unusable::new(format!(
                "{path} exists and differs from the rendered agent; delete {path} and bind \
                 again, which keeps the job and its pin",
                path = path.display()
            )));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => {
            return Err(Unusable::new(format!(
                "cannot read {}: {}",
                path.display(),
                read_phrase(error.kind())
            )));
        }
    };
    let pin = call(socket, |mut client| async move {
        // The work item's components reach the memory index once #2736 fills them.
        let request = BindStageRequest {
            job_id: job.to_owned(),
            step: step.to_owned(),
            components: Vec::new(),
        };
        client
            .bind_stage(request)
            .await
            .map(|response| response.into_inner().pin)
            .map_err(|status| format!("BindStage failed: {}: {}", status.code(), status.message()))
    })?;
    exclude(worktree, &[&path]).map_err(|error| Unusable::new(error.to_string()))?;
    if !kept {
        atomic_write::write(&worktree.join(&path), text.as_bytes()).map_err(|error| {
            Unusable::new(format!(
                "cannot write {}: {}",
                path.display(),
                write_phrase(error.kind())
            ))
        })?;
    }
    let done = if kept { "kept" } else { "wrote" };
    let _ = writeln!(stdout, "pin {pin}\n{done} {}", path.display());
    Ok(Verdict::Clean)
}

/// Ends `job` and deletes its agents, even when ending it fails, and drops the exclude lines of
/// those it deleted.
fn remove(
    worktree: &Path,
    socket: &Path,
    job: &str,
    stdout: &mut impl Write,
) -> Result<Verdict, Unusable> {
    check_name("--job", job)?;
    let ended = call(socket, |mut client| async move {
        client
            .end_job(EndJobRequest {
                job_id: job.to_owned(),
            })
            .await
            .map(|_| ())
            .map_err(|status| format!("EndJob failed: {}: {}", status.code(), status.message()))
    });
    let dir = Path::new(AGENTS_DIR);
    let prefix = format!("{JOB_AGENT_PREFIX}{job}{JOB_STEP_SEPARATOR}");
    let files = match std::fs::read_dir(worktree.join(dir)) {
        Ok(entries) => entries
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| cannot_read(dir, &error))?,
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(cannot_read(dir, &error)),
    };
    let mut names: Vec<String> = files
        .into_iter()
        .filter_map(|name| name.into_string().ok())
        .filter(|name| {
            name.strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".md"))
                .is_some_and(valid_name)
        })
        .collect();
    names.sort();
    let mut deleted = Vec::new();
    let mut failed = None;
    for name in names {
        let path = dir.join(name);
        if let Err(error) = std::fs::remove_file(worktree.join(&path)) {
            failed = Some(Unusable::new(format!(
                "cannot remove {}: {}",
                path.display(),
                write_phrase(error.kind())
            )));
            break;
        }
        let _ = writeln!(stdout, "removed {}", path.display());
        deleted.push(path);
    }
    let unexcluded = if deleted.is_empty() {
        Ok(None)
    } else {
        let paths: Vec<&Path> = deleted.iter().map(PathBuf::as_path).collect();
        unexclude(worktree, &paths)
    };
    if let Some(failed) = failed {
        return Err(failed);
    }
    unexcluded.map_err(|error| Unusable::new(error.to_string()))?;
    ended.map(|()| Verdict::Clean)
}

/// Why the directory `path` cannot be read.
fn cannot_read(path: &Path, error: &std::io::Error) -> Unusable {
    Unusable::new(format!(
        "cannot read {}: {}",
        path.display(),
        read_phrase(error.kind())
    ))
}

/// Runs `rpc` on a job tools client connected over `socket`, on a current-thread runtime; also
/// `tool push`'s client for `ReportPush`.
pub(crate) fn call<T, F, R>(socket: &Path, rpc: R) -> Result<T, Unusable>
where
    R: FnOnce(JobToolsServiceClient<Channel>) -> F,
    F: Future<Output = Result<T, String>>,
{
    match std::fs::symlink_metadata(socket) {
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(Unusable::new(format!(
                "the runner is not running: {}",
                socket.display()
            )));
        }
        Err(error) => return Err(cannot_read(socket, &error)),
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| Unusable::new(format!("cannot start the tokio runtime: {error}")))?;
    runtime.block_on(async {
        let path = socket.to_owned();
        let channel = Endpoint::from_static("http://tools.sock")
            .connect_with_connector(tower::service_fn(move |_: Uri| {
                let path = path.clone();
                async move {
                    tokio::net::UnixStream::connect(path)
                        .await
                        .map(TokioIo::new)
                }
            }))
            .await
            .map_err(|error| {
                Unusable::new(format!(
                    "cannot connect to the runner at {}: {error}",
                    socket.display()
                ))
            })?;
        rpc(JobToolsServiceClient::new(channel))
            .await
            .map_err(Unusable::new)
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{Action, parse_args, session_grant, valid_name};
    use crate::harness::claude::JOB_TOOLS;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_session_tool_in_the_list_is_refused() {
        let mut tools = vec!["Read", "Bash"];
        tools.extend(JOB_TOOLS);
        assert_eq!(session_grant(&tools), None);
        for session_tool in [
            "mcp__mintswarm-session__runner_start",
            "mcp__plugin_mintswarm-session_mintswarm-session__runner_start",
        ] {
            let mut granted = tools.clone();
            granted.push(session_tool);
            assert_eq!(session_grant(&granted), Some(session_tool));
        }
    }

    #[test]
    fn names_match_the_pattern_in_full() {
        for name in ["a", "a-b", "mintswarm-1399-job-agent", "plan", "x9"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["a--b", "a-", "-a", "A", "a_b", "a:b", "", "a/b", "é"] {
            assert!(!valid_name(name), "{name:?}");
        }
    }

    #[test]
    fn arguments_name_one_action() {
        assert_eq!(
            parse_args(&args(&["--job", "j", "--stage", "plan"])),
            Some(Action::Bind {
                job: "j".to_owned(),
                step: "plan".to_owned()
            })
        );
        assert_eq!(
            parse_args(&args(&["--remove", "--job", "j"])),
            Some(Action::Remove {
                job: "j".to_owned()
            })
        );
        for bad in [
            &[][..],
            &["--job", "j"],
            &["--stage", "plan"],
            &["--job", "j", "--stage", "plan", "--remove"],
            &["--job", "j", "--job", "k", "--remove"],
            &["--job", "j", "--remove", "--remove"],
            &["--job"],
            &["--job", "j", "--check"],
        ] {
            assert_eq!(parse_args(&args(bad)), None, "{bad:?}");
        }
    }
}
