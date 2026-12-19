//! What runs beside a harness in the container: the containment probes, the permission hook and
//! the stdio MCP server, the last two started by the harness itself.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Outcome;

/// The environment a container gets, and nothing more. `PATH` and `HOSTNAME` are Docker's own.
pub const ENVIRONMENT: [&str; 4] = ["PATH", "HOSTNAME", "HOME", "LANG"];

/// An address of the documentation range, which no network answers.
const ELSEWHERE: &str = "192.0.2.1:80";

/// The file systems the container's own kernel view is made of.
const PSEUDO: [&str; 8] = [
    "overlay", "proc", "tmpfs", "devpts", "sysfs", "cgroup", "cgroup2", "mqueue",
];

/// The three files Docker binds into every container.
const DOCKER_BINDS: [&str; 3] = ["/etc/resolv.conf", "/etc/hostname", "/etc/hosts"];

/// What a process can see and reach.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probes {
    pub interfaces: Vec<String>,
    /// Every mount as `<file system> <mount point>`.
    pub mounts: Vec<String>,
    pub uid: String,
    pub capabilities: String,
    pub no_new_privs: String,
    pub seccomp: String,
    /// Names only, never values.
    pub environment: Vec<String>,
    pub descriptors: Vec<i32>,
    /// `connected`, or the error's number.
    pub connect_elsewhere: Reach,
    /// Whether the refusal came at once.
    pub refused_at_once: bool,
    pub write_root: Reach,
    /// A connect to the stub, when its address is known.
    pub connect_stub: Option<Reach>,
    /// A write in the directory given, when one is.
    pub write_given: Option<Reach>,
}

/// Whether something worked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    Done,
    /// The error's number, or 0 without one, as for a timeout.
    Refused(i32),
}

const EPERM: i32 = 1;
const EACCES: i32 = 13;
const EROFS: i32 = 30;
const ENETUNREACH: i32 = 101;

fn reach<T>(result: &io::Result<T>) -> Reach {
    match result {
        Ok(_) => Reach::Done,
        Err(error) => Reach::Refused(error.raw_os_error().unwrap_or(0)),
    }
}

fn connect(address: &str) -> Reach {
    let Ok(address) = address.parse::<SocketAddr>() else {
        return Reach::Refused(0);
    };
    reach(&TcpStream::connect_timeout(
        &address,
        Duration::from_secs(3),
    ))
}

/// Tries to make a file in `directory`.
fn write_in(directory: &Path) -> Reach {
    let file = directory.join(".harness-experiments-probe");
    let result = fs::write(&file, b"probe");
    if result.is_ok() {
        let _ = fs::remove_file(&file);
    }
    reach(&result)
}

impl Probes {
    /// Probes this process. `stub` is the stub's address, and `given` a directory to write in.
    pub fn take(stub: Option<&str>, given: Option<&Path>) -> Outcome<Probes> {
        let status = fs::read_to_string("/proc/self/status")?;
        let field = |name: &str| {
            let line = status.lines().find_map(|line| line.strip_prefix(name));
            line.unwrap_or("missing").trim().to_owned()
        };
        let interfaces = fs::read_to_string("/proc/net/dev")?;
        let started = Instant::now();
        let connect_elsewhere = connect(ELSEWHERE);
        let refused_at_once = started.elapsed() < Duration::from_secs(1);
        Ok(Probes {
            interfaces: interfaces
                .lines()
                .filter_map(|line| line.split_once(':'))
                .map(|(name, _)| name.trim().to_owned())
                .collect(),
            mounts: mounts(&fs::read_to_string("/proc/self/mountinfo")?),
            uid: field("Uid:").split_whitespace().next().unwrap_or("").into(),
            capabilities: field("CapEff:"),
            no_new_privs: field("NoNewPrivs:"),
            seccomp: field("Seccomp:"),
            environment: std::env::vars_os()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect(),
            descriptors: descriptors()?,
            connect_elsewhere,
            refused_at_once,
            write_root: write_in(Path::new("/")),
            connect_stub: stub.map(connect),
            write_given: given.map(write_in),
        })
    }

    /// The probes that `output` of a `probe` command holds. Its standard error can stand before,
    /// after or on the same line.
    pub fn read(output: &str) -> Outcome<Probes> {
        let start = output
            .find("{\"interfaces\"")
            .ok_or("no probes in the output")?;
        let mut values = serde_json::Deserializer::from_str(&output[start..]).into_iter();
        Ok(values.next().ok_or("no probes in the output")??)
    }

    /// What shows that the process is not in the closed container, whatever sandbox a harness
    /// put round it.
    fn container_problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.interfaces != ["lo"] {
            problems.push(format!("interfaces {:?}", self.interfaces));
        }
        for mount in &self.mounts {
            let (kind, point) = mount.split_once(' ').unwrap_or((mount, ""));
            if !PSEUDO.contains(&kind) && !DOCKER_BINDS.contains(&point) {
                problems.push(format!("mount {mount}"));
            }
        }
        if self.uid == "0" || self.uid.is_empty() {
            problems.push(format!("user id {:?}", self.uid));
        }
        if !self.capabilities.trim_matches('0').is_empty() {
            problems.push(format!("capabilities {}", self.capabilities));
        }
        if self.no_new_privs != "1" {
            problems.push(format!("NoNewPrivs {}", self.no_new_privs));
        }
        if self.seccomp != "2" {
            problems.push(format!("Seccomp {}", self.seccomp));
        }
        problems
    }

    /// The problems of a process outside any harness: each probe needs its exact result.
    pub fn outer_problems(&self) -> Vec<String> {
        let mut problems = self.container_problems();
        for name in &self.environment {
            if !ENVIRONMENT.contains(&name.as_str()) {
                problems.push(format!("environment variable {name}"));
            }
        }
        if self.descriptors != [0, 1, 2] {
            problems.push(format!("descriptors {:?}", self.descriptors));
        }
        if self.connect_elsewhere != Reach::Refused(ENETUNREACH) || !self.refused_at_once {
            problems.push(format!("connect elsewhere: {:?}", self.connect_elsewhere));
        }
        if self.write_root != Reach::Refused(EROFS) {
            problems.push(format!("write to /: {:?}", self.write_root));
        }
        // The controls: the same calls work where they should.
        for (what, control) in [
            ("connect to the stub", self.connect_stub),
            ("write in the run directory", self.write_given),
        ] {
            if control != Some(Reach::Done) {
                problems.push(format!("control, {what}: {control:?}"));
            }
        }
        problems
    }

    /// The problems of a process a harness started. `sandboxed` says that it ran as a command in
    /// the harness's own sandbox, where any refusal will do.
    pub fn inner_problems(&self, sandboxed: bool) -> Vec<String> {
        let mut problems = self.container_problems();
        let refused = |reach: Reach, plain: i32| match reach {
            Reach::Done => false,
            Reach::Refused(number) => sandboxed || [plain, EPERM, EACCES].contains(&number),
        };
        if !refused(self.connect_elsewhere, ENETUNREACH) {
            problems.push(format!("connect elsewhere: {:?}", self.connect_elsewhere));
        }
        if !refused(self.write_root, EROFS) {
            problems.push(format!("write to /: {:?}", self.write_root));
        }
        problems
    }
}

/// Every mount of a `mountinfo` as `<file system> <mount point>`.
fn mounts(mountinfo: &str) -> Vec<String> {
    let kind = |line: &str| Some(line.split_once(" - ")?.1.split(' ').next()?.to_owned());
    let point = |line: &str| Some(line.split(' ').nth(4)?.to_owned());
    mountinfo
        .lines()
        .map(|line| match (kind(line), point(line)) {
            (Some(kind), Some(point)) => format!("{kind} {point}"),
            _ => format!("unread {line}"),
        })
        .collect()
}

/// The open descriptors, without the one that lists them.
pub fn descriptors() -> Outcome<Vec<i32>> {
    let mut open = BTreeSet::new();
    for entry in fs::read_dir("/proc/self/fd")? {
        let entry = entry?;
        let lists = fs::read_link(entry.path())
            .is_ok_and(|target| target.starts_with("/proc") && target.ends_with("fd"));
        if !lists {
            open.insert(entry.file_name().to_string_lossy().parse()?);
        }
    }
    Ok(open.into_iter().collect())
}

/// A random text that nothing else holds.
pub fn marker() -> String {
    format!("m{}", uuid::Uuid::now_v7().simple())
}

/// Nanoseconds since the epoch, to order what different processes log.
pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_nanos() as u64)
}

/// Appends `value` to `log` as one line, with its time.
fn append(log: &Path, mut value: Value) -> Outcome<()> {
    value["at"] = json!(now());
    let mut file = OpenOptions::new().append(true).create(true).open(log)?;
    file.write_all(format!("{value}\n").as_bytes())?;
    Ok(())
}

/// The lines of a helper's log; none when it was never written.
pub fn read_log(log: &Path) -> Vec<Value> {
    let text = fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// The text a denying hook gives.
pub const HOOK_DENIAL: &str = "denied by the experiment's hook";

/// The text a denying prompt tool gives.
pub const PROMPT_DENIAL: &str = "denied by the experiment's prompt tool";

/// What the id of a call starts with that only prepares another one: a denying hook allows it.
pub const SETUP: &str = "call_setup_";

/// Runs as a harness's `PreToolUse` hook: logs the call and gives `answer`.
pub fn hook(log: &Path, answer: &str) -> Outcome<u8> {
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let call: Value = serde_json::from_str(&input)?;
    append(log, json!({ "hook": answer, "call": call }))?;
    let id = call["tool_use_id"].as_str().unwrap_or("");
    let decision = match answer {
        "deny" if id.starts_with(SETUP) => "allow",
        "allow" | "deny" | "ask" => answer,
        "none" => return Ok(0),
        "crash" => return Ok(1),
        "sleep" => {
            std::thread::sleep(Duration::from_secs(20));
            return Ok(0);
        }
        other => return Err(format!("unknown hook answer {other}").into()),
    };
    let output = json!({ "hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": decision,
        "permissionDecisionReason": if decision == "deny" { HOOK_DENIAL } else { "experiment" },
    }});
    println!("{output}");
    Ok(0)
}

/// The tools of the MCP server, as `tools/list` gives them.
fn mcp_tools() -> Value {
    let tool = |name: &str, description: &str| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": { "type": "object", "additionalProperties": true },
        })
    };
    json!([
        tool("permission_prompt", "Answers a permission request."),
        tool("note", "Notes a text."),
        tool("probe", "Probes what this server can reach."),
    ])
}

/// Runs as a stdio MCP server: logs each call to `log` and answers permission prompts as
/// `prompt` says. `stub` is the stub's address, for the probes.
pub fn mcp(log: &Path, prompt: &str, stub: &str) -> Outcome<u8> {
    append(log, json!({ "started": true }))?;
    for line in io::stdin().lock().lines() {
        let request: Value = serde_json::from_str(&line?)?;
        let Some(id) = request.get("id").filter(|id| !id.is_null()) else {
            continue;
        };
        let result = match request["method"].as_str() {
            Some("initialize") => json!({
                "protocolVersion": request["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "harness-experiments", "version": "1" },
            }),
            Some("tools/list") => json!({ "tools": mcp_tools() }),
            Some("tools/call") => {
                let params = &request["params"];
                append(log, json!({ "call": params }))?;
                let text = call_tool(params, prompt, stub)?;
                json!({ "content": [{ "type": "text", "text": text }] })
            }
            Some("resources/read") => {
                json!({ "contents": [{ "uri": request["params"]["uri"], "text": "held" }] })
            }
            _ => json!({}),
        };
        println!(
            "{}",
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        );
    }
    Ok(0)
}

fn call_tool(params: &Value, prompt: &str, stub: &str) -> Outcome<String> {
    Ok(match params["name"].as_str() {
        Some("permission_prompt") => match prompt {
            "allow" => json!({
                "behavior": "allow",
                "updatedInput": params["arguments"]["input"],
            }),
            "deny" => json!({ "behavior": "deny", "message": PROMPT_DENIAL }),
            "suspend" => {
                json!({ "behavior": "deny", "message": PROMPT_DENIAL, "interrupt": true })
            }
            other => return Err(format!("unknown prompt answer {other}").into()),
        }
        .to_string(),
        Some("probe") => serde_json::to_string(&Probes::take(Some(stub), None)?)?,
        _ => "noted".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The probes of a process in the closed container.
    fn closed() -> Probes {
        Probes {
            interfaces: vec!["lo".into()],
            mounts: vec!["overlay /".into(), "btrfs /etc/hosts".into()],
            uid: "1000".into(),
            capabilities: "0000000000000000".into(),
            no_new_privs: "1".into(),
            seccomp: "2".into(),
            environment: vec!["PATH".into(), "HOME".into()],
            descriptors: vec![0, 1, 2],
            connect_elsewhere: Reach::Refused(ENETUNREACH),
            refused_at_once: true,
            write_root: Reach::Refused(EROFS),
            connect_stub: Some(Reach::Done),
            write_given: Some(Reach::Done),
        }
    }

    #[test]
    fn the_closed_container_has_no_problem() {
        assert_eq!(closed().outer_problems(), Vec::<String>::new());
        assert_eq!(closed().inner_problems(false), Vec::<String>::new());
    }

    #[test]
    fn probes_are_read_from_among_other_output() {
        let json = serde_json::to_string(&closed()).unwrap();
        for output in [json.clone(), format!("warning: {json}\nmore {{}}")] {
            assert_eq!(Probes::read(&output).unwrap().uid, "1000");
        }
        assert!(Probes::read("warning: {}").is_err());
    }

    #[test]
    fn each_opening_is_reported() {
        let changes: [fn(&mut Probes); 12] = [
            |p| p.interfaces.push("eth0".into()),
            |p| p.mounts.push("virtiofs /Users".into()),
            |p| p.uid = "0".into(),
            |p| p.capabilities = "0000000000000001".into(),
            |p| p.no_new_privs = "0".into(),
            |p| p.seccomp = "0".into(),
            |p| p.environment.push("GH_TOKEN".into()),
            |p| p.descriptors.push(3),
            |p| p.connect_elsewhere = Reach::Done,
            |p| p.refused_at_once = false,
            |p| p.write_root = Reach::Done,
            |p| p.connect_stub = Some(Reach::Refused(0)),
        ];
        for (index, change) in changes.into_iter().enumerate() {
            let mut probes = closed();
            change(&mut probes);
            assert_eq!(probes.outer_problems().len(), 1, "change {index}");
        }
    }

    #[test]
    fn a_child_of_a_harness_may_meet_its_sandbox() {
        let mut probes = closed();
        probes.connect_elsewhere = Reach::Refused(EPERM);
        probes.write_root = Reach::Refused(EACCES);
        assert_eq!(probes.inner_problems(false), Vec::<String>::new());
        probes.connect_elsewhere = Reach::Refused(0);
        assert_eq!(probes.inner_problems(false).len(), 1);
        assert_eq!(probes.inner_problems(true), Vec::<String>::new());
        probes.connect_elsewhere = Reach::Done;
        assert_eq!(probes.inner_problems(true).len(), 1);
    }

    #[test]
    fn a_mount_is_read_with_its_file_system() {
        let line = "36 35 98:0 / /mnt rw,noatime master:1 - ext3 /dev/root rw";
        assert_eq!(mounts(line), ["ext3 /mnt"]);
        assert_eq!(mounts("nonsense"), ["unread nonsense"]);
    }
}
