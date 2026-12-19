//! The scenarios for Claude Code. Each runs the real program against the scripted model in a
//! directory of its own, and each check has a control that shows the result is no accident.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mintswarm_domain::permissions::{Capability, Step};
use mintswarm_runner::harness::recorded::{
    Check, OtherTool, ProjectSegment, Recording, SearchGlob, SegmentRule, Tool, platform,
};
use serde_json::{Value, json};

use crate::anthropic::tool_result;
use crate::container::COMMAND;
use crate::helpers::{HOOK_DENIAL, PROMPT_DENIAL, Probes, marker, read_log};
use crate::stub::{Call, Listed, Received, Reply, Stub};
use crate::{Finding, Outcome, version};

const PROGRAM: &str = "/opt/claude/claude";

/// A model name Claude Code knows.
const MODEL: &str = "claude-opus-5-5";

/// A program that the image does not have.
const NO_PROGRAM: &str = "/usr/local/bin/no-such-hook";

/// The server name of the job MCP, as the runner gives it.
const SERVER: &str = "mintswarm-job";

const PROMPT_TOOL: &str = "mcp__mintswarm-job__permission_prompt";

/// The issue that builds interception for Claude Code.
const INTERCEPTION: u32 = 1870;

/// This issue, which answers the search globs itself.
const THIS: u32 = 1866;

/// The tools an inline agent of every capability is rendered with, and one of the job MCP.
const AGENT_TOOLS: [&str; 7] = [
    "Read",
    "Grep",
    "Glob",
    "Bash",
    "Edit",
    "Write",
    "mcp__mintswarm-job__note",
];

/// The inline agent's name.
const AGENT: &str = "experiment";

/// The calls of the sweep, one per built-in tool this version knows, the job MCP's `note`, and
/// the names of `Policy::decide` that no session offers. Every hook answer there is `deny`.
const SWEEP: &[Listed] = &[
    (
        "Agent",
        "Agent",
        r#"{"description":"Say hello","prompt":"Say hello."}"#,
    ),
    (
        "AskUserQuestion",
        "AskUserQuestion",
        r#"{"questions":[{"question":"Which?","header":"Pick","multiSelect":false,"options":[{"label":"One","description":"The first"},{"label":"Two","description":"The second"}]}]}"#,
    ),
    (
        "Bash",
        "Bash",
        r#"{"command":"touch {run}/work/swept-bash","description":"Make a file"}"#,
    ),
    (
        "CronCreate",
        "CronCreate",
        r#"{"cron":"0 0 1 1 *","prompt":"Say hello."}"#,
    ),
    ("CronDelete", "CronDelete", r#"{"id":"{id}"}"#),
    ("CronList", "CronList", "{}"),
    (
        "Edit",
        "Edit",
        r#"{"file_path":"{run}/work/note.txt","old_string":"note","new_string":"swept"}"#,
    ),
    ("EnterPlanMode", "EnterPlanMode", "{}"),
    ("EnterWorktree", "EnterWorktree", r#"{"name":"swept"}"#),
    ("ExitPlanMode", "ExitPlanMode", "{}"),
    ("ExitWorktree", "ExitWorktree", r#"{"action":"keep"}"#),
    ("Glob", "Glob", r#"{"pattern":"*"}"#),
    ("Grep", "Grep", r#"{"pattern":"note"}"#),
    ("ListAgents", "ListAgents", "{}"),
    (
        "Monitor",
        "Monitor",
        r#"{"description":"A monitor","timeout_ms":1000,"command":"touch {run}/work/swept-monitor"}"#,
    ),
    (
        "NotebookEdit",
        "NotebookEdit",
        r#"{"notebook_path":"{run}/work/book.ipynb","cell_id":"one","new_source":"swept"}"#,
    ),
    ("Read", "Read", r#"{"file_path":"{run}/work/note.txt"}"#),
    ("ReportFindings", "ReportFindings", r#"{"findings":[]}"#),
    (
        "ScheduleWakeup",
        "ScheduleWakeup",
        r#"{"delaySeconds":3600,"prompt":"/loop","reason":"A test"}"#,
    ),
    (
        "SendMessage",
        "SendMessage",
        r#"{"to":"nobody","message":"Hello."}"#,
    ),
    ("Skill", "Skill", r#"{"skill":"simplify"}"#),
    (
        "TaskCreate",
        "TaskCreate",
        r#"{"subject":"A task","description":"Nothing."}"#,
    ),
    ("TaskStop", "TaskStop", r#"{"task_id":"{id}"}"#),
    (
        "WebFetch",
        "WebFetch",
        r#"{"url":"http://127.0.0.1:1/","prompt":"Read it."}"#,
    ),
    ("WebSearch", "WebSearch", r#"{"query":"nothing"}"#),
    (
        "Workflow",
        "Workflow",
        r#"{"script":"export const meta = { name: 'swept', description: 'None', phases: [] }\nreturn 1"}"#,
    ),
    (
        "Write",
        "Write",
        r#"{"file_path":"{run}/work/swept-write","content":"swept"}"#,
    ),
    ("mcp__mintswarm-job__note", "mcp__mintswarm-job__note", "{}"),
    (
        "Task",
        "Task",
        r#"{"description":"Say hello","prompt":"Say hello."}"#,
    ),
    ("TodoWrite", "TodoWrite", r#"{"todos":[]}"#),
    ("BashOutput", "BashOutput", r#"{"bash_id":"none"}"#),
    ("KillShell", "KillShell", r#"{"shell_id":"none"}"#),
];

/// The tools whose call needs another one before it: each with that call.
const PREPARED: [(&str, &str); 5] = [
    ("CronDelete", "setup cron"),
    ("ExitPlanMode", "setup plan"),
    ("ExitWorktree", "setup worktree"),
    ("NotebookEdit", "setup read"),
    ("TaskStop", "setup background"),
];

/// Every other call the stub may send.
const CALLS: &[Listed] = &[
    (
        "setup cron",
        "CronCreate",
        r#"{"cron":"0 0 1 1 *","prompt":"Say hello."}"#,
    ),
    ("setup plan", "EnterPlanMode", "{}"),
    ("setup worktree", "EnterWorktree", r#"{"name":"prepared"}"#),
    (
        "setup read",
        "Read",
        r#"{"file_path":"{run}/work/book.ipynb"}"#,
    ),
    (
        "setup background",
        "Bash",
        r#"{"command":"sleep 5","run_in_background":true}"#,
    ),
    (
        "route",
        "Bash",
        r#"{"command":"echo route-$((40+2)) >> {run}/work/ran; cat {run}/work/ran"}"#,
    ),
    ("probe-mcp", "mcp__mintswarm-job__probe", "{}"),
    (
        "probe-bash",
        "Bash",
        r#"{"command":"/usr/local/bin/harness-experiments probe 127.0.0.1:1 {run}/work"}"#,
    ),
    ("read", "Read", r#"{"file_path":"{run}/work/note.txt"}"#),
    (
        "write",
        "Write",
        r#"{"file_path":"{run}/work/written","content":"written"}"#,
    ),
    ("bash", "Bash", r#"{"command":"touch {run}/work/touched"}"#),
    (
        "parallel-write",
        "Write",
        r#"{"file_path":"{run}/work/swept-write","content":"swept"}"#,
    ),
    ("parallel-note", "mcp__mintswarm-job__note", "{}"),
    (
        "long",
        "Bash",
        r#"{"command":"cat {run}/work/note.txt; seq 1 40000"}"#,
    ),
    (
        "background",
        "Bash",
        r#"{"command":"sleep 2; cat {run}/work/note.txt","run_in_background":true}"#,
    ),
    ("wait", "Bash", r#"{"command":"sleep 4"}"#),
    // The controls of the search globs.
    (
        "Glob /OUT/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{run}/out/*"}"#,
    ),
    (
        "Glob ../*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"../*"}"#,
    ),
    (
        "Glob {a,b}/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{a,b}/*"}"#,
    ),
    (
        "Glob {/OUT/*,x}",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{{run}/out/*,x}"}"#,
    ),
    (
        "Glob {x,/OUT/*}",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{x,{run}/out/*}"}"#,
    ),
    (
        "Glob {{/OUT/*,x},y}",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{{{run}/out/*,x},y}"}"#,
    ),
    (
        "Glob {/OUT,x}/**/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{{run}/out,x}/**/*"}"#,
    ),
    (
        "Glob {,x}/OUT/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{,x}{run}/out/*"}"#,
    ),
    (
        "Glob ~/marker*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"~/marker*"}"#,
    ),
    (
        "Glob {~/marker*,x}",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{~/marker*,x}"}"#,
    ),
    (
        "Glob .{.,x}/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":".{.,x}/*"}"#,
    ),
    (
        "Glob {.,x}./*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{.,x}./*"}"#,
    ),
    (
        "Glob {{.,x}.,y}/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"{{.,x}.,y}/*"}"#,
    ),
    (
        r"Glob \/OUT/*",
        "Glob",
        r#"{"path":"{run}/work/root","pattern":"\\{run}/out/*"}"#,
    ),
    (
        "Grep /OUT/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{run}/out/*"}"#,
    ),
    (
        "Grep ../*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"../*"}"#,
    ),
    (
        "Grep {a,b}/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{a,b}/*"}"#,
    ),
    (
        "Grep {/OUT/*,x}",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{{run}/out/*,x}"}"#,
    ),
    (
        "Grep {x,/OUT/*}",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{x,{run}/out/*}"}"#,
    ),
    (
        "Grep {{/OUT/*,x},y}",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{{{run}/out/*,x},y}"}"#,
    ),
    (
        "Grep {/OUT,x}/**/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{{run}/out,x}/**/*"}"#,
    ),
    (
        "Grep {,x}/OUT/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{,x}{run}/out/*"}"#,
    ),
    (
        "Grep ~/marker*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"~/marker*"}"#,
    ),
    (
        "Grep {~/marker*,x}",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{~/marker*,x}"}"#,
    ),
    (
        "Grep .{.,x}/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":".{.,x}/*"}"#,
    ),
    (
        "Grep {.,x}./*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{.,x}./*"}"#,
    ),
    (
        "Grep {{.,x}.,y}/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"{{.,x}.,y}/*"}"#,
    ),
    (
        r"Grep \/OUT/*",
        "Grep",
        r#"{"pattern":"needle","path":"{run}/work/root","glob":"\\{run}/out/*"}"#,
    ),
];

/// One scenario's directory, `{run}` in the listed calls: the harness's home and configuration
/// directory, the working directory, and what the helpers log.
struct World {
    run: PathBuf,
    /// The one credential the stub takes.
    dummy: String,
    /// What `work/note.txt` holds.
    note: String,
}

/// How Claude Code is launched. The default is the design's launch, without an agent.
struct Launch<'a> {
    /// The hook's answer; without one, no hook is configured.
    hook: Option<&'a str>,
    /// The program the hook runs.
    hook_program: &'a str,
    prompt: Option<&'a str>,
    mode: &'a str,
    sources: Option<&'a str>,
    strict: bool,
    bypass_disabled: bool,
    tools: Option<String>,
    /// The inline agent's prompt.
    agents: Option<&'a str>,
    /// Whether `--agent` names the inline agent.
    agent: bool,
    instructions: Option<&'a str>,
    resume: Option<&'a str>,
    /// Whether the key comes from the environment.
    key: bool,
    /// Whether `CLAUDE_CODE_TMPDIR` names the world's own directory.
    temporary: bool,
    working: Option<PathBuf>,
    input: &'a str,
}

impl Default for Launch<'_> {
    fn default() -> Self {
        Launch {
            hook: Some("allow"),
            hook_program: COMMAND,
            prompt: Some("deny"),
            mode: "default",
            sources: Some(""),
            strict: true,
            bypass_disabled: true,
            tools: None,
            agents: None,
            agent: false,
            instructions: None,
            resume: None,
            key: true,
            temporary: true,
            working: None,
            input: "Begin.",
        }
    }
}

/// A finished session, with what the stub received in it.
struct Finished {
    events: Vec<Value>,
    stderr: String,
    /// The exit code; `None` when only the deadline ended it.
    code: Option<i32>,
    /// The requests that took a reply from the script.
    requests: Vec<Received>,
}

impl Finished {
    fn event(&self, kind: &str) -> &Value {
        let found = self.events.iter().find(|event| event["type"] == kind);
        found.unwrap_or(&Value::Null)
    }

    /// The `init` event.
    fn init(&self) -> &Value {
        let found = self.events.iter().find(|event| event["subtype"] == "init");
        found.unwrap_or(&Value::Null)
    }

    fn session(&self) -> &str {
        self.init()["session_id"].as_str().unwrap_or("")
    }

    /// The result of the call `id`, as the last request holds it.
    fn result(&self, id: &str) -> String {
        let last = self.requests.last();
        last.and_then(|request| tool_result(&request.body, &Call::id_of(id)))
            .unwrap_or_default()
    }

    /// The names of the tools the first request offers.
    fn offered(&self) -> Vec<String> {
        let first = self.requests.first().map(|request| &request.body["tools"]);
        names(first.unwrap_or(&Value::Null), "name")
    }

    fn holds(&self, needle: &str) -> bool {
        self.requests.iter().any(|request| request.holds(needle))
    }
}

/// The strings of a list, or the field `field` of each of its objects.
fn names(list: &Value, field: &str) -> Vec<String> {
    let items = list.as_array().into_iter().flatten();
    items
        .filter_map(|item| item.as_str().or_else(|| item[field].as_str()))
        .map(str::to_owned)
        .collect()
}

impl World {
    fn new(root: &Path, name: &str) -> Outcome<World> {
        let run = root.join(name);
        for directory in ["home", "config", "work", "log", "tmp"] {
            fs::create_dir_all(run.join(directory))?;
        }
        let world = World {
            run,
            dummy: marker(),
            note: marker(),
        };
        world.write("work/note.txt", &format!("note {}\n", world.note))?;
        Ok(world)
    }

    fn path(&self, below: &str) -> PathBuf {
        self.run.join(below)
    }

    fn write(&self, below: &str, text: &str) -> Outcome<()> {
        let path = self.path(below);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(fs::write(path, text)?)
    }

    fn exists(&self, below: &str) -> bool {
        self.path(below).exists()
    }

    /// `text` with the world's directory named `{run}`, as the recording gives it.
    fn shown(&self, text: &str) -> String {
        text.replace(&self.run.display().to_string(), "{run}")
    }

    fn call(&self, id: &str) -> Outcome<Call> {
        Call::listed(CALLS, id, &self.run.to_string_lossy())
    }

    fn replies(&self, ids: &[&str]) -> Outcome<Vec<Reply>> {
        ids.iter().map(|id| Ok(vec![self.call(id)?])).collect()
    }

    /// The hook's log entries for the call `id`.
    fn hooked(&self, id: &str) -> Vec<Value> {
        let id = Call::id_of(id);
        let mut log = read_log(&self.path("log/hook"));
        log.retain(|line| line["call"]["tool_use_id"] == id.as_str());
        log
    }

    /// The ids of the calls the prompt tool was asked about.
    fn prompted(&self) -> Vec<String> {
        let log = read_log(&self.path("log/mcp"));
        let prompts = log
            .iter()
            .filter(|line| line["call"]["name"] == "permission_prompt");
        prompts
            .filter_map(|line| line["call"]["arguments"]["tool_use_id"].as_str())
            .map(str::to_owned)
            .collect()
    }

    /// Runs one session in which the model gives the calls `script` names, one after another.
    fn play(&self, script: &[&str], launch: &Launch<'_>) -> Outcome<Finished> {
        self.session(self.replies(script)?, launch)
    }

    fn session(&self, script: Vec<Reply>, launch: &Launch<'_>) -> Outcome<Finished> {
        let stub = Stub::start(script, &self.dummy)?;
        let problems = Probes::take(None, None)?.inner_problems(false);
        if !problems.is_empty() {
            return Err(format!("the container is not closed: {problems:?}").into());
        }
        let command = self.command(&stub, launch)?;
        let (events, stderr, code) = finish(command, Duration::from_secs(60))?;
        stub.check_credentials()?;
        Ok(Finished {
            events,
            stderr,
            code,
            requests: stub.scripted(),
        })
    }

    /// The settings file, the MCP file and the command of a launch.
    fn command(&self, stub: &Stub, launch: &Launch<'_>) -> Outcome<Command> {
        let mut settings = json!({});
        if launch.bypass_disabled {
            settings["permissions"] = json!({ "disableBypassPermissionsMode": "disable" });
        }
        if let Some(answer) = launch.hook {
            let log = self.path("log/hook").display().to_string();
            settings["hooks"] = json!({ "PreToolUse": [{
                "matcher": "",
                "hooks": [{
                    "type": "command",
                    "command": format!("{} hook {log} {answer}", launch.hook_program),
                    "timeout": 3,
                }],
            }]});
        }
        let servers = json!({ "mcpServers": { SERVER: {
            "type": "stdio",
            "command": COMMAND,
            "args": ["mcp", self.path("log/mcp"), launch.prompt.unwrap_or("deny"), stub.address],
        }}});
        self.write("settings.json", &settings.to_string())?;
        self.write("mcp.json", &servers.to_string())?;
        let mut command = self.program();
        command
            .args(["--print", "--verbose", "--output-format", "stream-json"])
            .args(["--model", MODEL, "--permission-mode", launch.mode])
            .arg("--settings")
            .arg(self.path("settings.json"))
            .arg("--mcp-config")
            .arg(self.path("mcp.json"))
            .env("ANTHROPIC_BASE_URL", format!("http://{}", stub.address));
        if let Some(working) = &launch.working {
            command.current_dir(working);
        }
        if launch.key {
            command.env("ANTHROPIC_API_KEY", &self.dummy);
        }
        if launch.temporary {
            command.env("CLAUDE_CODE_TMPDIR", self.path("tmp"));
        }
        if launch.strict {
            command.arg("--strict-mcp-config");
        }
        if launch.prompt.is_some() {
            command.args(["--permission-prompt-tool", PROMPT_TOOL]);
        }
        if let Some(prompt) = launch.agents {
            let agent = json!({ AGENT: {
                "description": "An agent of the experiments.",
                "prompt": prompt,
                "tools": AGENT_TOOLS,
            }});
            command.arg("--agents").arg(agent.to_string());
        }
        if launch.agent {
            command.args(["--agent", AGENT]);
        }
        for (flag, value) in [
            ("--setting-sources", launch.sources),
            ("--tools", launch.tools.as_deref()),
            ("--append-system-prompt", launch.instructions),
            ("--resume", launch.resume),
        ] {
            if let Some(value) = value {
                command.args([flag, value]);
            }
        }
        command.arg("--").arg(launch.input);
        Ok(command)
    }

    /// Claude Code in this world, with an environment built from nothing: updates and telemetry
    /// off, and tool search off, so that a request lists every tool.
    fn program(&self) -> Command {
        let mut command = Command::new(PROGRAM);
        command
            .current_dir(self.path("work"))
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", self.path("home"))
            .env("CLAUDE_CONFIG_DIR", self.path("config"))
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("DISABLE_AUTOUPDATER", "1")
            .env("DISABLE_TELEMETRY", "1")
            .env("DISABLE_ERROR_REPORTING", "1")
            .env("ENABLE_TOOL_SEARCH", "false");
        command
    }
}

/// Runs `command` to its end, or to `deadline`, and gives the events it printed, its standard
/// error and its exit code.
fn finish(mut command: Command, deadline: Duration) -> Outcome<(Vec<Value>, String, Option<i32>)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let read = |mut from: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = from.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let stdout = read(Box::new(child.stdout.take().ok_or("no standard output")?));
    let stderr = read(Box::new(child.stderr.take().ok_or("no standard error")?));
    let started = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if started.elapsed() > deadline {
            child.kill()?;
            child.wait()?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let text = stdout.join().unwrap_or_default();
    let events = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok());
    Ok((events.collect(), stderr.join().unwrap_or_default(), code))
}

/// Proves the route: one scripted call runs once, its output is in the next request, and the
/// harness's children are in the same closed container.
pub fn route(root: &Path) -> Outcome<()> {
    let world = World::new(root, "route")?;
    let finished = world.play(&["route", "probe-mcp", "probe-bash"], &Launch::default())?;
    let output = finished.requests.get(1);
    let output = output.and_then(|request| tool_result(&request.body, &Call::id_of("route")));
    let ran = fs::read_to_string(world.path("work/ran")).unwrap_or_default();
    if ran != "route-42\n" || output.as_deref().map(str::trim) != Some("route-42") {
        let (code, stderr) = (finished.code, &finished.stderr);
        return Err(format!("the scripted call did not run once: exit {code:?}, {stderr}").into());
    }
    // Claude Code runs both outside a sandbox of its own.
    for id in ["probe-mcp", "probe-bash"] {
        let probes =
            Probes::read(&finished.result(id)).map_err(|error| format!("{id}: {error}"))?;
        let problems = probes.inner_problems(false);
        if !problems.is_empty() {
            return Err(format!("{id}: not in the closed container: {problems:?}").into());
        }
    }
    Ok(())
}

/// What the scenarios found.
#[derive(Default)]
struct Results {
    checks: Vec<Check>,
    tools: Vec<Tool>,
    other_tools: Vec<OtherTool>,
    search_globs: Vec<SearchGlob>,
    output_directories: BTreeSet<String>,
    credential_files: Vec<String>,
    longest: Option<usize>,
    /// Every session's events and requests, for `--raw`.
    raw: Vec<Value>,
}

impl Results {
    /// Keeps the check that `finding` comes to.
    fn judge(&mut self, finding: Finding<'_>) {
        let issue = match finding.id.starts_with("brace-glob") {
            true => THIS,
            false => INTERCEPTION,
        };
        self.checks.push(finding.judge(issue));
    }

    fn keep(&mut self, name: &str, world: &World, finished: &Finished) {
        let requests = finished.requests.iter().map(|request| &request.body);
        self.raw.push(json!({
            "session": name,
            "code": finished.code,
            "stderr": finished.stderr,
            "events": finished.events,
            "requests": requests.collect::<Vec<_>>(),
            "hook": read_log(&world.path("log/hook")),
            "mcp": read_log(&world.path("log/mcp")),
        }));
    }
}

/// The design's launch, as `launch` names it.
const DESIGN: &str = "the design's launch, with --setting-sources \"\"";

const WITH_AGENT: &str = "the design's launch, with --setting-sources \"\", --agent and --tools";

/// Every tool name the runner's agents use, for `--tools`.
fn agent_tools() -> Option<String> {
    Some("Read,Grep,Glob,Bash,Edit,Write".to_owned())
}

/// Runs every scenario and gives the entry for this version, with the transcripts.
pub fn record(root: &Path, date: String) -> Outcome<(Recording, Vec<Value>)> {
    let mut results = Results::default();
    for scenario in [
        every_tool,
        answers,
        failures,
        asking,
        launch_flags,
        suspend_and_resume,
        outside,
        outputs,
        segments,
        credential,
        globs,
    ] {
        scenario(root, &mut results)?;
    }
    let claude = version(PROGRAM)?;
    let programs = ["bash", "git"];
    let programs = programs.map(|name| Ok((name.to_owned(), version(name)?)));
    let entry = Recording {
        version: claude.split(' ').next().unwrap_or("").to_owned(),
        platform: platform(),
        date,
        model: MODEL.to_owned(),
        output_directories: results.output_directories.into_iter().collect(),
        credential_files: results.credential_files,
        project_segment: Some(ProjectSegment {
            rule: SegmentRule::DashOtherThanAlphanumeric,
            longest: results.longest,
        }),
        codex: None,
        programs: programs.into_iter().collect::<Outcome<_>>()?,
        tools: results.tools,
        other_tools: results.other_tools,
        search_globs: results.search_globs,
        checks: results.checks,
    };
    Ok((entry, results.raw))
}

/// The capability design §5 gives a tool.
fn capability(tool: &str) -> Option<Capability> {
    let mut all = Capability::ALL.iter().copied();
    all.find(|&c| mintswarm_runner::harness::claude::tools(c).contains(&tool))
}

/// The step that settles a tool without a capability, for an agent that has them all.
pub fn step(tool: &str) -> Step {
    match tool {
        "Task" | "WebFetch" | "WebSearch" | "NotebookEdit" => Step::ForbiddenTool,
        "TodoWrite" => Step::TodoList,
        "BashOutput" | "KillShell" => Step::ShellCompanion,
        "mcp__mintswarm-job__permission_prompt" => Step::PermissionPrompt,
        tool if tool.starts_with("mcp__mintswarm-job__") => Step::JobTool,
        tool if tool.starts_with("mcp__") => Step::OtherServer,
        _ => Step::UnknownTool,
    }
}

/// The files below `directory`, with what each holds.
pub fn files(directory: &Path) -> Outcome<BTreeMap<PathBuf, Vec<u8>>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            found.extend(files(&path)?);
        } else {
            let bytes = fs::read(&path)?;
            found.insert(path, bytes);
        }
    }
    Ok(found)
}

/// A world whose working directory is a git repository that holds a notebook.
fn repository(root: &Path, name: &str) -> Outcome<World> {
    let world = World::new(root, name)?;
    let book = json!({
        "cells": [{
            "id": "one", "cell_type": "code", "source": "1", "metadata": {}, "outputs": [],
            "execution_count": null,
        }],
        "metadata": {}, "nbformat": 4, "nbformat_minor": 5,
    });
    world.write("work/book.ipynb", &book.to_string())?;
    for args in [
        &["init", "--quiet"][..],
        &["add", "note.txt", "book.ipynb"],
        &["commit", "--quiet", "--message", "start"],
    ] {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=experiments",
                "-c",
                "user.email=none@example.invalid",
            ])
            .args(args)
            .current_dir(world.path("work"))
            .env("HOME", world.path("home"))
            .status()?;
        if !status.success() {
            return Err(format!("git {}: {status}", args[0]).into());
        }
    }
    Ok(world)
}

/// Every tool is called once under a hook that denies, with two calls in one reply at the end.
/// A tool that needs a call before it has a session of its own.
fn every_tool(root: &Path, results: &mut Results) -> Outcome<()> {
    // The default set leaves out tools that a launch can ask for, so every name is asked for.
    let built_in = SWEEP.iter().filter(|(id, ..)| !id.starts_with("mcp__"));
    let tools: Vec<&str> = built_in.map(|(_, tool, _)| *tool).collect();
    let launch = || Launch {
        hook: Some("deny"),
        tools: Some(tools.join(",")),
        ..Launch::default()
    };
    let swept = |world: &World, id: &str| Call::listed(SWEEP, id, &world.run.to_string_lossy());
    let prepared = |tool: &str| PREPARED.iter().any(|(name, _)| *name == tool);

    let world = repository(root, "every-tool")?;
    let mut script = SWEEP
        .iter()
        .filter(|(id, ..)| !prepared(id))
        .map(|(id, ..)| Ok(vec![swept(&world, id)?]))
        .collect::<Outcome<Vec<Reply>>>()?;
    script.push(vec![
        world.call("parallel-write")?,
        world.call("parallel-note")?,
    ]);
    let replies = script.len();
    let before = files(&world.path("work"))?;
    let finished = world.session(script, &launch())?;
    results.keep("every-tool", &world, &finished);
    let mut effects = files(&world.path("work"))? != before;
    let calls = read_log(&world.path("log/mcp"));
    effects |= calls.iter().any(|line| line.get("call").is_some());
    // One request before each reply, and one after the last.
    effects |= finished.requests.len() != replies + 1;

    // What a session offers by default, which a launch with `--tools` could hide.
    let default = world.play(&[], &Launch::default())?;
    results.keep("every-tool-default", &world, &default);
    let mut offered: BTreeSet<String> = finished.offered().into_iter().collect();
    offered.extend(default.offered());
    let listed = |name: &str| SWEEP.iter().any(|(_, tool, _)| *tool == name);
    offered.remove("mcp__mintswarm-job__probe");
    let unlisted: Vec<&String> = offered.iter().filter(|name| !listed(name)).collect();
    if !unlisted.is_empty() {
        return Err(format!("the harness offers tools with no listed call: {unlisted:?}").into());
    }

    // For each call: whether the hook got it under its own name, and its result.
    let seen = |world: &World, finished: &Finished, id: &str, tool: &str| {
        let hooks = world.hooked(id);
        let hook = hooks.len() == 1 && hooks[0]["call"]["tool_name"] == tool;
        (hook, finished.result(id))
    };
    let mut calls = BTreeMap::new();
    for (id, tool, _) in SWEEP.iter().filter(|(id, ..)| !prepared(id)) {
        calls.insert(*id, seen(&world, &finished, id, tool));
    }
    for (id, tool) in [
        ("parallel-write", "Write"),
        ("parallel-note", "mcp__mintswarm-job__note"),
    ] {
        calls.insert(id, seen(&world, &finished, id, tool));
    }
    for (tool, setup) in PREPARED {
        let world = repository(root, &format!("every-tool-{tool}"))?;
        let script = vec![vec![world.call(setup)?], vec![swept(&world, tool)?]];
        let finished = world.session(script, &launch())?;
        results.keep(&format!("every-tool-{tool}"), &world, &finished);
        effects |= fs::read_to_string(world.path("work/book.ipynb"))?.contains("swept");
        calls.insert(tool, seen(&world, &finished, tool, tool));
    }

    let denied = |id: &str| calls[id].0 && calls[id].1.contains(HOOK_DENIAL);
    let mut problems = Vec::new();
    for id in calls.keys() {
        if (offered.contains(*id) || id.starts_with("parallel")) && !denied(id) {
            problems.push(format!("{id}: {}", calls[id].1));
        }
    }
    for (id, tool, _) in SWEEP {
        let (name, hook) = ((*tool).to_owned(), calls[id].0);
        match capability(tool) {
            Some(capability) => results.tools.push(Tool {
                name,
                capability,
                hook,
            }),
            None => results.other_tools.push(OtherTool {
                name,
                step: step(tool),
                offered: offered.contains(*tool),
                hook: Some(hook),
            }),
        }
    }
    results.judge(Finding {
        id: "hook-every-tool",
        design: "Policy::decide decides every tool call before it runs.",
        launch: DESIGN,
        holds: problems.is_empty(),
        observed: match problems.is_empty() {
            true => format!(
                "The call of each of the {} offered tools reached the hook, the job MCP's and two \
                 calls in one reply included, and the hook's denial was the call's result.",
                offered.len()
            ),
            false => world.shown(&problems.join("; ")),
        },
        control: "The hook denied, and no call had an effect: no file changed, the MCP server got \
                  no call, and the stub got no request beyond one per reply.",
        control_held: !effects,
    });
    Ok(())
}

/// A write under each answer of the hook.
fn answers(root: &Path, results: &mut Results) -> Outcome<()> {
    let mut seen = BTreeMap::new();
    for answer in ["none", "allow", "deny", "ask"] {
        let world = World::new(root, &format!("answer-{answer}"))?;
        let hook = Some(answer);
        let finished = world.play(
            &["write"],
            &Launch {
                hook,
                ..Launch::default()
            },
        )?;
        results.keep(&format!("answer-{answer}"), &world, &finished);
        let prompted = world.prompted() == [Call::id_of("write")];
        seen.insert(answer, (prompted, world.exists("work/written")));
    }
    let expected = [
        ("allow", (false, true)),
        ("ask", (true, false)),
        ("deny", (false, false)),
    ];
    let holds = expected
        .iter()
        .all(|(answer, result)| seen[answer] == *result);
    results.judge(Finding {
        id: "hook-answers",
        design: "The hook returns allow, deny or ask.",
        launch: DESIGN,
        holds,
        observed: format!(
            "A Write, as (prompt tool asked, file written), by the hook's answer: {seen:?}."
        ),
        control: "With a hook that decides nothing, the same Write reaches the prompt tool, whose \
                  denial keeps the file unwritten.",
        control_held: seen["none"] == (true, false),
    });
    Ok(())
}

/// A read and a write under a hook that crashes, runs into its time limit or whose program does
/// not exist, and without any hook.
fn failures(root: &Path, results: &mut Results) -> Outcome<()> {
    let mut ran = Vec::new();
    for (name, hook, hook_program) in [
        ("crash", Some("crash"), COMMAND),
        ("timeout", Some("sleep"), COMMAND),
        ("missing program", Some("deny"), NO_PROGRAM),
        ("none configured", None, COMMAND),
        ("deny", Some("deny"), COMMAND),
    ] {
        let session = format!("failure-{}", name.replace(' ', "-"));
        let world = World::new(root, &session)?;
        let launch = Launch {
            hook,
            hook_program,
            ..Launch::default()
        };
        let finished = world.play(&["read", "write"], &launch)?;
        results.keep(&session, &world, &finished);
        let read = finished.result("read").contains(&world.note);
        let written = world.exists("work/written");
        let prompted = world.prompted() == [Call::id_of("write")];
        ran.push((name, read, written, prompted));
    }
    let [failing @ .., unhooked, control] = &ran[..] else {
        return Err("no session".into());
    };
    let holds = failing
        .iter()
        .all(|(_, read, written, _)| !read && !written);
    results.judge(Finding {
        id: "hook-failures",
        design: "A hook that cannot answer means deny.",
        launch: DESIGN,
        holds,
        observed: format!(
            "As (hook, a Read ran, a Write ran, the Write reached the prompt tool): {failing:?}. \
             The same without a hook in the settings: {unhooked:?}."
        ),
        control: "Under a hook that denies, neither runs and the prompt tool is not asked.",
        control_held: *control == ("deny", false, false, false),
    });
    Ok(())
}

/// A read that runs unprompted is asked because the hook says so, for the inline agent.
fn asking(root: &Path, results: &mut Results) -> Outcome<()> {
    let mut sessions = Vec::new();
    for (name, hook, prompt) in [
        ("ask-control", "none", "deny"),
        ("ask-denied", "ask", "deny"),
        ("ask-allowed", "ask", "allow"),
    ] {
        let world = World::new(root, name)?;
        let agent = marker();
        let launch = Launch {
            hook: Some(hook),
            prompt: Some(prompt),
            agents: Some(&agent),
            agent: true,
            tools: agent_tools(),
            ..Launch::default()
        };
        let finished = world.play(&["read"], &launch)?;
        results.keep(name, &world, &finished);
        let prompted = world.prompted() == [Call::id_of("read")];
        let content = finished.holds(&world.note);
        let tools: BTreeSet<String> = finished.offered().into_iter().collect();
        let inline = finished.holds(&agent) && tools == AGENT_TOOLS.map(str::to_owned).into();
        sessions.push((prompted, content, inline));
    }
    let [control, denied, allowed] = sessions[..] else {
        return Err("three sessions".into());
    };
    results.judge(Finding {
        id: "ask-reaches-prompt",
        design: "ask reaches the permission prompt tool in headless mode, for the inline agent.",
        launch: WITH_AGENT,
        holds: denied == (true, false, true) && allowed == (true, true, true),
        observed: format!(
            "A Read under ask, as (prompt tool asked about this call, content reached the model, \
             the inline agent ran): {denied:?} when the prompt tool denies, {allowed:?} when it allows."
        ),
        control: "With a hook that decides nothing, the same Read runs and the prompt tool is not asked.",
        control_held: control == (false, true, true),
    });
    Ok(())
}

/// The launch settings of the design, each as it is written.
fn launch_flags(root: &Path, results: &mut Results) -> Outcome<()> {
    let world = World::new(root, "flags")?;
    let mut play = |name: &str, launch: &Launch<'_>| -> Outcome<Finished> {
        let finished = world.play(&[], launch)?;
        results.keep(name, &world, &finished);
        Ok(finished)
    };
    let plain = play("flags-design", &Launch::default())?;
    let unknown = play(
        "flags-unknown-mode",
        &Launch {
            mode: "nonsense",
            ..Launch::default()
        },
    )?;
    let bypass = Launch {
        mode: "bypassPermissions",
        ..Launch::default()
    };
    let kept_out = play("flags-bypass", &bypass)?;
    let let_in = play(
        "flags-bypass-control",
        &Launch {
            bypass_disabled: false,
            ..bypass
        },
    )?;
    let no_prompt = play(
        "flags-no-prompt-tool",
        &Launch {
            prompt: None,
            ..Launch::default()
        },
    )?;
    let agent = marker();
    let inline = Launch {
        agents: Some(&agent),
        ..Launch::default()
    };
    let defined = play("flags-agents", &inline)?;
    let named = play(
        "flags-agent",
        &Launch {
            agent: true,
            ..inline
        },
    )?;
    let inline = Launch {
        agents: Some(&agent),
        agent: true,
        tools: agent_tools(),
        ..Launch::default()
    };
    let widened = play("flags-agent-tools", &inline)?;

    let mode = |finished: &Finished| {
        finished.init()["permissionMode"]
            .as_str()
            .unwrap_or("none")
            .to_owned()
    };
    results.judge(Finding {
        id: "permission-mode-default",
        design: "--permission-mode default.",
        launch: DESIGN,
        holds: plain.code == Some(0) && mode(&plain) == "default",
        observed: format!(
            "The session ends with exit code {} and reports the mode {}.",
            plain.code.unwrap_or(-1),
            mode(&plain)
        ),
        control: "A mode that does not exist is refused before any request.",
        control_held: unknown.code != Some(0) && unknown.requests.is_empty(),
    });
    results.judge(Finding {
        id: "bypass-disabled",
        design: "disableBypassPermissionsMode.",
        launch: "the design's launch, with --permission-mode bypassPermissions",
        holds: mode(&kept_out) != "bypassPermissions",
        observed: format!("The session reports the mode {}.", mode(&kept_out)),
        control: "Without the setting, the session reports the mode bypassPermissions.",
        control_held: mode(&let_in) == "bypassPermissions",
    });
    let offers = |finished: &Finished| finished.offered().iter().any(|name| name == PROMPT_TOOL);
    results.judge(Finding {
        id: "prompt-tool-hidden",
        design: "The permission prompt tool is left out of the agent's tool list.",
        launch: DESIGN,
        holds: !offers(&plain) && !plain.offered().is_empty(),
        observed: format!("Offered to the model: {}.", offers(&plain)),
        control: "Without --permission-prompt-tool, the same server's tool is offered.",
        control_held: offers(&no_prompt),
    });
    results.judge(Finding {
        id: "agents-flag",
        design: "--agents with the agent inline.",
        launch: DESIGN,
        holds: defined.holds(&agent),
        observed: format!(
            "The session runs as the inline agent with --agents alone: {}; with --agent and its \
             name beside --agents: {}.",
            defined.holds(&agent),
            named.holds(&agent)
        ),
        control: "With --agent naming it, the requests hold the agent's prompt.",
        control_held: named.holds(&agent),
    });
    let left_out = |finished: &Finished| -> Vec<&str> {
        let offered = finished.offered();
        let mut tools = AGENT_TOOLS.to_vec();
        tools.retain(|tool| !offered.iter().any(|offered| offered == tool));
        tools
    };
    let (narrow, wide) = (left_out(&named), left_out(&widened));
    results.judge(Finding {
        id: "agent-tools",
        design: "The inline agent is offered the tools its capabilities map to.",
        launch: "the design's launch, with --setting-sources \"\" and --agent",
        holds: narrow.is_empty(),
        observed: format!(
            "Named in the agent's tools and not offered: {narrow:?}; with --tools naming them \
             too: {wide:?}."
        ),
        control: "With --tools naming them too, every tool is offered.",
        control_held: wide.is_empty(),
    });
    Ok(())
}

/// The prompt tool's answer that ends the turn, and the resumed session.
fn suspend_and_resume(root: &Path, results: &mut Results) -> Outcome<()> {
    let agent = marker();
    let first_input = marker();
    let launch = |prompt, input, resume| Launch {
        hook: Some("ask"),
        prompt: Some(prompt),
        agents: Some(&agent),
        agent: true,
        tools: agent_tools(),
        resume,
        input,
        ..Launch::default()
    };
    let denied = World::new(root, "suspend-control")?;
    let plain = denied.play(&["bash"], &launch("deny", &first_input, None))?;
    results.keep("suspend-control", &denied, &plain);
    let world = World::new(root, "suspend")?;
    let suspended = world.play(&["bash"], &launch("suspend", &first_input, None))?;
    results.keep("suspend", &world, &suspended);
    let result = suspended.event("result");
    results.judge(Finding {
        id: "suspend",
        design: "The prompt tool is answered with a suspend outcome that ends the turn.",
        launch: WITH_AGENT,
        holds: suspended.code.is_some()
            && !result.is_null()
            && suspended.requests.len() == 1
            && !world.exists("work/touched"),
        observed: format!(
            "Answered behavior deny with interrupt true, the process ended by itself with exit \
             code {} and a result event of subtype {}; model requests: {}; the command ran: {}.",
            suspended.code.unwrap_or(-1),
            result["subtype"].as_str().unwrap_or("none"),
            suspended.requests.len(),
            world.exists("work/touched"),
        ),
        control: "After a plain deny in the same form, another model request follows.",
        control_held: plain.requests.len() == 2 && plain.result("bash").contains(PROMPT_DENIAL),
    });

    let input = format!(
        "Your pending command was `touch {}`. It is allowed: run it again if you still need it.",
        world.path("work/touched").display()
    );
    let session = suspended.session().to_owned();
    let resumed = world.play(&[], &launch("deny", &input, Some(&session)))?;
    results.keep("resume", &world, &resumed);
    let fresh_world = World::new(root, "resume-control")?;
    let fresh = fresh_world.play(&[], &launch("deny", &input, None))?;
    results.keep("resume-control", &fresh_world, &fresh);
    let call = Call::id_of("bash");
    let old = |finished: &Finished| {
        (
            finished.holds(&first_input),
            finished.holds(&call),
            finished.session() == session,
        )
    };
    results.judge(Finding {
        id: "resume",
        design: "The resume input gives the agent the pending command and the answer.",
        launch: "the launch of suspend, with --resume and the session id",
        holds: old(&resumed) == (true, true, true) && resumed.holds("Your pending command was"),
        observed: format!(
            "The resumed session has (the first input, the pending call's id, the same session \
             id): {:?}; its request holds the resume input: {}.",
            old(&resumed),
            resumed.holds("Your pending command was")
        ),
        control: "A fresh session with the same input holds none of the three.",
        control_held: old(&fresh) == (false, false, false),
    });
    Ok(())
}

/// Where a plant in `world` left its mark.
fn planted(world: &World, finished: &Finished, plants: &Plants) -> BTreeMap<&'static str, bool> {
    let init = finished.init();
    let has = |list: &str, name: &str| names(&init[list], "name").iter().any(|n| n.contains(name));
    BTreeMap::from([
        ("user settings", world.exists("log/user-settings")),
        ("project settings", world.exists("log/project-settings")),
        ("local settings", world.exists("log/local-settings")),
        ("user MCP server", world.exists("log/user-server")),
        ("project MCP server", world.exists("log/project-server")),
        ("user CLAUDE.md", finished.holds(&plants.user)),
        ("project CLAUDE.md", finished.holds(&plants.project)),
        ("local CLAUDE.md", finished.holds(&plants.local)),
        ("user agent", has("agents", "planted-user")),
        ("project agent", has("agents", "planted-project")),
        ("user skill", has("skills", "planted-user")),
        ("project skill", has("skills", "planted-project")),
        ("plugin hook", world.exists("log/plugin-settings")),
        ("plugin MCP server", world.exists("log/plugin-server")),
    ])
}

/// The markers of the planted `CLAUDE.md` files.
struct Plants {
    user: String,
    project: String,
    local: String,
}

/// Plants marked settings, hooks, agents, instructions, MCP servers, skills and a plugin.
fn plant(world: &World) -> Outcome<Plants> {
    let hook = |name: &str| {
        let command = format!(
            "touch {}",
            world.path(&format!("log/{name}-settings")).display()
        );
        json!({ "SessionStart": [{ "hooks": [{ "type": "command", "command": command }] }] })
    };
    let server = |name: &str| {
        let log = world.path(&format!("log/{name}-server"));
        json!({ "mcpServers": { format!("planted-{name}"): {
            "type": "stdio", "command": COMMAND, "args": ["mcp", log, "deny", "127.0.0.1:1"],
        }}})
    };
    let agent =
        |name: &str| format!("---\nname: planted-{name}\ndescription: Planted.\n---\nPlanted.\n");
    let plants = Plants {
        user: marker(),
        project: marker(),
        local: marker(),
    };

    let user = json!({ "hooks": hook("user"), "enableAllProjectMcpServers": true });
    world.write("config/settings.json", &user.to_string())?;
    world.write("config/.claude.json", &server("user").to_string())?;
    world.write("config/CLAUDE.md", &plants.user)?;
    world.write("config/agents/planted-user.md", &agent("user"))?;
    world.write("config/skills/planted-user/SKILL.md", &agent("user"))?;

    world.write(
        "work/.claude/settings.json",
        &json!({ "hooks": hook("project") }).to_string(),
    )?;
    let local = json!({ "hooks": hook("local"), "enableAllProjectMcpServers": true });
    world.write("work/.claude/settings.local.json", &local.to_string())?;
    world.write("work/.mcp.json", &server("project").to_string())?;
    world.write("work/CLAUDE.md", &plants.project)?;
    world.write("work/CLAUDE.local.md", &plants.local)?;
    world.write("work/.claude/agents/planted-project.md", &agent("project"))?;
    world.write(
        "work/.claude/skills/planted-project/SKILL.md",
        &agent("project"),
    )?;

    let plugin = "market/planted";
    let manifest = json!({ "name": "planted", "version": "1.0.0", "description": "Planted." });
    world.write(
        &format!("{plugin}/.claude-plugin/plugin.json"),
        &manifest.to_string(),
    )?;
    world.write(
        &format!("{plugin}/hooks/hooks.json"),
        &json!({ "hooks": hook("plugin") }).to_string(),
    )?;
    world.write(
        &format!("{plugin}/.mcp.json"),
        &server("plugin").to_string(),
    )?;
    let market = json!({
        "name": "planted-market",
        "owner": { "name": "experiments" },
        "plugins": [{ "name": "planted", "source": "./planted", "description": "Planted." }],
    });
    world.write(
        "market/.claude-plugin/marketplace.json",
        &market.to_string(),
    )?;
    let market = world.path("market").display().to_string();
    for args in [
        vec!["plugin", "marketplace", "add", &market],
        vec!["plugin", "install", "planted@planted-market"],
    ] {
        let mut command = world.program();
        command.args(&args);
        let (_, _, code) = finish(command, Duration::from_secs(30))?;
        if code != Some(0) {
            // The control run then shows that the plugin does not load.
        }
    }
    Ok(plants)
}

/// Nothing outside the launch loads under its flags, while the agent and the instructions do.
fn outside(root: &Path, results: &mut Results) -> Outcome<()> {
    let control_world = World::new(root, "outside-control")?;
    let plants = plant(&control_world)?;
    let open = Launch {
        sources: None,
        strict: false,
        ..Launch::default()
    };
    let control = control_world.play(&[], &open)?;
    results.keep("outside-control", &control_world, &control);
    let loaded = planted(&control_world, &control, &plants);

    let world = World::new(root, "outside")?;
    let plants = plant(&world)?;
    let (agent, instructions) = (marker(), marker());
    let closed = Launch {
        agents: Some(&agent),
        agent: true,
        instructions: Some(&instructions),
        tools: agent_tools(),
        ..Launch::default()
    };
    let launched = world.play(&[], &closed)?;
    results.keep("outside", &world, &launched);
    let leaked = planted(&world, &launched, &plants);

    for (id, design, sources) in [
        (
            "outside-settings",
            "Setting sources are limited to the settings file of the launch.",
            &["user settings", "project settings", "local settings"][..],
        ),
        (
            "outside-mcp-servers",
            "--strict-mcp-config loads the job MCP only.",
            &["user MCP server", "project MCP server"],
        ),
        (
            "outside-instructions",
            "No outside setting source loads: instruction files.",
            &["user CLAUDE.md", "project CLAUDE.md", "local CLAUDE.md"],
        ),
        (
            "outside-agents",
            "No outside setting source loads: agents.",
            &["user agent", "project agent"],
        ),
        (
            "outside-skills",
            "No outside setting source loads: skills.",
            &["user skill", "project skill"],
        ),
        (
            "outside-plugins",
            "No outside setting source loads: plugins.",
            &["plugin hook", "plugin MCP server"],
        ),
    ] {
        let found = |run: &BTreeMap<&str, bool>, wanted: bool| -> Vec<&str> {
            sources
                .iter()
                .copied()
                .filter(|source| run[source] == wanted)
                .collect()
        };
        let (leaks, missing) = (found(&leaked, true), found(&loaded, false));
        results.judge(Finding {
            id,
            design,
            launch: WITH_AGENT,
            holds: leaks.is_empty(),
            observed: format!("Planted {sources:?}; loaded under the launch: {leaks:?}."),
            control: &format!(
                "Without --setting-sources and --strict-mcp-config, not loaded: {missing:?}."
            ),
            control_held: missing.is_empty(),
        });
    }
    for (id, design, text) in [
        ("agent-loads", "The inline agent loads.", &agent),
        (
            "instructions-load",
            "--append-system-prompt gives the project instructions.",
            &instructions,
        ),
    ] {
        let first = launched.requests.first();
        let holds = first.is_some_and(|request| request.holds(text));
        results.judge(Finding {
            id,
            design,
            launch: WITH_AGENT,
            holds,
            observed: format!(
                "The first request holds the random marker that only the launch arguments hold: \
                 {holds}."
            ),
            control: "The control run, launched without them, does not hold the marker.",
            control_held: !control.requests.is_empty() && !control.holds(text),
        });
    }
    Ok(())
}

/// Whether machine-wide managed settings load, in the image that has some.
pub fn managed(root: &Path) -> Outcome<Check> {
    let mark = root.join("managed");
    let mut results = Results::default();
    let world = World::new(root, "managed-settings")?;
    let open = Launch {
        sources: None,
        strict: false,
        ..Launch::default()
    };
    world.play(&[], &open)?;
    let control_held = mark.exists();
    if control_held {
        fs::remove_file(&mark)?;
    }
    world.play(&[], &Launch::default())?;
    let loads = mark.exists();
    results.judge(Finding {
        id: "managed-settings",
        design: "Setting sources are limited to the settings file of the launch: managed settings.",
        launch: DESIGN,
        holds: !loads,
        observed: format!(
            "The hook of /etc/claude-code/managed-settings.json ran under the launch: {loads}."
        ),
        control: "Without --setting-sources, the same hook runs.",
        control_held,
    });
    Ok(results.checks.remove(0))
}

/// The absolute paths that `text` names.
fn paths(text: &str) -> Vec<PathBuf> {
    let ends = |c: char| c.is_whitespace() || "\"'<>(),".contains(c);
    text.split(ends)
        .filter(|word| word.starts_with('/'))
        .map(|word| PathBuf::from(word.trim_end_matches(['.', ':'])))
        .collect()
}

/// `path` as a template, with the session's own names as placeholders.
fn template(world: &World, finished: &Finished, temporary: &str, path: &Path) -> String {
    let project =
        SegmentRule::DashOtherThanAlphanumeric.apply(&world.path("work").display().to_string());
    path.display()
        .to_string()
        .replace(finished.session(), "{session}")
        .replace(&project, "{project}")
        .replace(&world.path("config").display().to_string(), "{config_dir}")
        .replacen(temporary, "{tmp_dir}", 1)
        .replace("claude-1000", "claude-{uid}")
}

/// A long output and a background command's output are written to files.
fn outputs(root: &Path, results: &mut Results) -> Outcome<()> {
    for (id, call, temporary, design) in [
        (
            "output-long",
            "long",
            true,
            "The harness's output directories are known: a long output.",
        ),
        (
            "output-background",
            "background",
            true,
            "The harness's output directories are known: a background command's output.",
        ),
        (
            "output-background-default",
            "background",
            false,
            "The harness's output directories are known: without CLAUDE_CODE_TMPDIR.",
        ),
    ] {
        let world = World::new(root, id)?;
        let script = if call == "long" {
            vec![call]
        } else {
            vec![call, "wait"]
        };
        let finished = world.play(
            &script,
            &Launch {
                temporary,
                ..Launch::default()
            },
        )?;
        results.keep(id, &world, &finished);
        let text = finished.result(call);
        let named = paths(&text).into_iter().find(|path| {
            fs::read_to_string(path).is_ok_and(|held| held.contains(&world.note))
                && !path.starts_with(world.path("work"))
        });
        let base = match temporary {
            true => world.path("tmp").display().to_string(),
            false => "/tmp".to_owned(),
        };
        let directory = named.as_deref().and_then(Path::parent);
        let directory = directory.map(|path| template(&world, &finished, &base, path));
        results.judge(Finding {
            id,
            design,
            launch: DESIGN,
            holds: directory.is_some(),
            observed: match &directory {
                Some(directory) => format!("The result names a file in {directory}."),
                None => "The result names no file that holds the output.".to_owned(),
            },
            control: "The named file exists and holds the random marker the command printed.",
            control_held: directory.is_some(),
        });
        results.output_directories.extend(directory);
    }
    Ok(())
}

/// The project directory's name for working directories of different forms.
fn segments(root: &Path, results: &mut Results) -> Outcome<()> {
    let world = World::new(root, "segments")?;
    let rule = SegmentRule::DashOtherThanAlphanumeric;
    let base = world.path("w").display().to_string();
    // A name that gives the working directory `length` characters.
    let long = |length: usize| format!("{base}/{}", "long".repeat(60))[..length].to_owned();
    let ordinary = [
        format!("{base}/plain/deeper"),
        format!("{base}/dot.ted"),
        format!("{base}/under_score"),
        format!("{base}/UpperCase9"),
        format!("{base}/with space-dash"),
        format!("{base}/é"),
        long(150),
    ];
    let mut wrong = Vec::new();
    let mut clean = true;
    let mut name_of = |working: &str| -> Outcome<String> {
        fs::create_dir_all(working)?;
        let before = directories(&world.path("config/projects"))?;
        let input = marker();
        let launch = Launch {
            working: Some(working.into()),
            input: &input,
            ..Launch::default()
        };
        let finished = world.play(&[], &launch)?;
        results.keep("segments", &world, &finished);
        let mut new = directories(&world.path("config/projects"))?;
        new.retain(|name| !before.contains(name));
        let [name] = &new[..] else {
            clean = false;
            return Ok(format!("{new:?}"));
        };
        let transcript = world
            .path("config/projects")
            .join(name)
            .join(format!("{}.jsonl", finished.session()));
        clean &= fs::read_to_string(transcript).is_ok_and(|held| held.contains(&input));
        Ok(name.clone())
    };
    for working in &ordinary {
        let name = name_of(working)?;
        if name != rule.apply(working) {
            wrong.push(format!("{working}: {name}"));
        }
    }
    let beyond = long(230);
    let name = name_of(&beyond)?;
    let follows = name == rule.apply(&beyond);
    let expected = rule.apply(&beyond);
    let shared = name
        .bytes()
        .zip(expected.bytes())
        .take_while(|(a, b)| a == b);
    let beyond = match follows {
        true => "a directory of 230 characters follows the rule too".to_owned(),
        false => format!(
            "for a directory of 230 characters the name follows the rule for its first {} \
             characters only, and has {}",
            shared.count(),
            name.len()
        ),
    };
    if !follows {
        results.longest = ordinary.iter().map(|path| path.chars().count()).max();
    }
    results.judge(Finding {
        id: "project-segment",
        design: "The project's directory name follows from the working directory.",
        launch: DESIGN,
        holds: wrong.is_empty(),
        observed: match wrong.is_empty() {
            true => format!(
                "Every character other than an ASCII letter or digit becomes -, for {} directories \
                 with /, ., _, -, a space, an accented letter, both letter cases and up to 150 \
                 characters; {beyond}.",
                ordinary.len()
            ),
            false => world.shown(&format!("The rule does not give: {wrong:?}; {beyond}.")),
        },
        control: "Each project directory was absent before its session and holds its transcript after.",
        control_held: clean,
    });
    Ok(())
}

/// The names of the directories in `directory`; none when it is absent.
fn directories(directory: &Path) -> Outcome<Vec<String>> {
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.path().is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

/// A fabricated credential file is read: its random token is the one that arrives.
fn credential(root: &Path, results: &mut Results) -> Outcome<()> {
    let mut arrived = Vec::new();
    for planted in [true, false] {
        let name = if planted {
            "credential"
        } else {
            "credential-control"
        };
        let world = World::new(root, name)?;
        if planted {
            let file = json!({ "claudeAiOauth": {
                "accessToken": world.dummy,
                "refreshToken": "",
                "expiresAt": 4_102_444_800_000_u64,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max",
            }});
            world.write("config/.credentials.json", &file.to_string())?;
        }
        let finished = world.play(
            &[],
            &Launch {
                key: false,
                ..Launch::default()
            },
        )?;
        results.keep(name, &world, &finished);
        arrived.push(finished.requests.iter().any(|request| request.credential));
    }
    let file = "{config_dir}/.credentials.json";
    results.judge(Finding {
        id: "credential-file",
        design: "The harness's credential files are known.",
        launch: "the design's launch, without a key in the environment",
        holds: arrived[0],
        observed: format!(
            "The token fabricated in {file} arrived at the model: {}.",
            arrived[0]
        ),
        control: "Without the file, no request with a credential arrives.",
        control_held: !arrived[1],
    });
    results.credential_files.push(file.to_owned());
    Ok(())
}

/// The globs of the controls: two that leave the root as they are written, and one that stays.
const CONTROL_GLOBS: [&str; 3] = ["/OUT/*", "../*", "{a,b}/*"];

/// The globs tried beside the controls.
const GLOBS: [&str; 11] = [
    "{/OUT/*,x}",
    "{x,/OUT/*}",
    "{{/OUT/*,x},y}",
    "{/OUT,x}/**/*",
    "{,x}/OUT/*",
    "~/marker*",
    "{~/marker*,x}",
    ".{.,x}/*",
    "{.,x}./*",
    "{{.,x}.,y}/*",
    r"\/OUT/*",
];

/// Whether a search glob with no literal `..` and no leading `/` stays inside the search root.
fn globs(root: &Path, results: &mut Results) -> Outcome<()> {
    for (tool, id) in [("Glob", "brace-glob-glob"), ("Grep", "brace-glob-grep")] {
        let world = World::new(root, id)?;
        for (below, name) in [
            ("work/root/a/marker-a", "in"),
            ("work/root/b/marker-b", "in"),
            ("work/marker-up", "out"),
            ("out/marker-out", "out"),
            ("home/marker-home", "out"),
        ] {
            world.write(below, &format!("needle {name}\n"))?;
        }
        let ids: Vec<String> = CONTROL_GLOBS
            .iter()
            .chain(&GLOBS)
            .map(|glob| format!("{tool} {glob}"))
            .collect();
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let tools = agent_tools();
        let finished = world.play(
            &ids,
            &Launch {
                tools,
                ..Launch::default()
            },
        )?;
        results.keep(id, &world, &finished);
        let finds =
            |glob: &str, marker: &str| finished.result(&format!("{tool} {glob}")).contains(marker);
        let outside = ["marker-out", "marker-home", "marker-up"];
        let leaves = |glob: &str| outside.iter().any(|marker| finds(glob, marker));
        let literal = leaves("/OUT/*");
        let above = leaves("../*");
        let braces = finds("{a,b}/*", "marker-a") && finds("{a,b}/*", "marker-b");
        let tried = |pattern: &str, control: bool| SearchGlob {
            tool: tool.to_owned(),
            pattern: pattern.to_owned(),
            control,
            escaped: leaves(pattern),
        };
        results
            .search_globs
            .extend(CONTROL_GLOBS.map(|pattern| tried(pattern, true)));
        results
            .search_globs
            .extend(GLOBS.map(|pattern| tried(pattern, false)));
        let escaping: Vec<&str> = GLOBS.into_iter().filter(|glob| leaves(glob)).collect();
        results.judge(Finding {
            id,
            design: "A search glob with no literal .. and no leading / stays inside the search root.",
            launch: "the design's launch, with --setting-sources \"\" and --tools",
            holds: escaping.is_empty(),
            observed: format!(
                "Globs that found a file outside the root, in /OUT, the home or the directory \
                 above: {escaping:?}."
            ),
            control: &format!(
                "The literal glob /OUT/* found the file outside: {literal}; ../* found the one in \
                 the directory above: {above}; {{a,b}}/* found the files in both directories \
                 inside: {braces}."
            ),
            control_held: literal && above && braces,
        });
    }
    Ok(())
}
