//! The closed container the harnesses run in: its image, its arguments, the check of what Docker
//! made of them, and the clean-up. The container has no network, no mount from the host and no
//! privilege, and results leave it on standard output only. Only Codex's container gets another
//! system-call filter than Docker's own, which lets Codex's sandbox make its name spaces.

use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use signal_hook::consts::{SIGINT, SIGTERM};
use tempfile::TempDir;

use crate::Outcome;

/// What every image and container of this command is labelled and named with.
const NAME: &str = "mintswarm-harness-experiments";

const DOCKERFILE: &str = "crates/runner/tests/harness/experiments/container/Dockerfile";

/// Where OrbStack and Docker Desktop keep the `buildx` plug-in.
const PLUGINS: [&str; 2] = [
    "/Applications/OrbStack.app/Contents/MacOS/xbin",
    "/Applications/Docker.app/Contents/Resources/cli-plugins",
];

/// How long a container may live, in seconds: its first process is killed then, and every other
/// process with it.
const DEADLINE: u32 = 1200;

/// The command's path in the image.
pub const COMMAND: &str = "/usr/local/bin/harness-experiments";

/// An image target of the `Dockerfile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Image {
    /// Both harnesses.
    Plain,
    /// The same with machine-wide managed Claude Code settings.
    Managed,
}

impl Image {
    const ALL: [Image; 2] = [Image::Plain, Image::Managed];

    fn target(self) -> &'static str {
        match self {
            Image::Plain => "experiments",
            Image::Managed => "experiments-managed",
        }
    }

    fn tag(self) -> String {
        format!("{NAME}:{}", self.target())
    }
}

/// The system-call filter a container gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// Docker's built-in default.
    Default,
    /// Docker's default with [`NAMESPACE_CALLS`] allowed, for Codex, whose sandbox makes a user
    /// name space of its own.
    Namespaces,
}

/// What Codex's bubblewrap sandbox calls and Docker's default filter refuses to a process
/// without privileges. Without any one of them the sandbox does not start.
const NAMESPACE_CALLS: [&str; 5] = ["clone", "unshare", "mount", "umount2", "pivot_root"];

/// The SHA-256 of Docker's default filter as the image target `filter` gives it. That copy may be
/// older than the daemon's own, and then refuses the system calls that are newer than it.
const DEFAULT_FILTER: &str = "9c1025c88ccaa517b648da571961838744ea2137f176bfe6a48b21294cae9c76";

/// Docker's default filter `text` with one more rule, which allows [`NAMESPACE_CALLS`].
pub fn with_namespaces(text: &str) -> Outcome<Value> {
    let hash = Sha256::digest(text.as_bytes());
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    if hash != DEFAULT_FILTER {
        return Err(format!("Docker's default filter is another one than recorded: {hash}").into());
    }
    let mut filter: Value = serde_json::from_str(text)?;
    let rules = filter["syscalls"]
        .as_array_mut()
        .ok_or("a filter without rules")?;
    rules.push(json!({ "names": NAMESPACE_CALLS, "action": "SCMP_ACT_ALLOW" }));
    Ok(filter)
}

/// Docker, with a client configuration of its own, so that no registry login and no Keychain
/// helper is in reach.
pub struct Docker {
    config: TempDir,
    stopped: Arc<AtomicBool>,
}

impl Docker {
    pub fn new() -> Outcome<Docker> {
        let config = tempfile::Builder::new().prefix(NAME).tempdir()?;
        let plugins = json!({ "cliPluginsExtraDirs": PLUGINS });
        fs::write(config.path().join("config.json"), plugins.to_string())?;
        let stopped = Arc::new(AtomicBool::new(false));
        for signal in [SIGINT, SIGTERM] {
            signal_hook::flag::register(signal, stopped.clone())?;
        }
        Ok(Docker { config, stopped })
    }

    fn command(&self, args: &[String]) -> Command {
        let mut command = Command::new("docker");
        command
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.config.path())
            .env("DOCKER_CONFIG", self.config.path())
            .stdin(Stdio::null());
        command
    }

    /// Runs `docker` with `args` and gives its standard output.
    fn output(&self, args: &[&str]) -> Outcome<String> {
        let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
        let output = self.command(&args).stderr(Stdio::inherit()).output()?;
        if !output.status.success() {
            return Err(format!("docker {} failed: {}", args[0], output.status).into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    /// Builds `image`, from Docker's cache where nothing changed.
    pub fn build(&self, image: Image) -> Outcome<()> {
        let (target, tag) = (image.target(), image.tag());
        let label = format!("{NAME}=1");
        self.output(&[
            "build", "--quiet", "--target", target, "--tag", &tag, "--label", &label, "--file",
            DOCKERFILE, ".",
        ])?;
        Ok(())
    }

    /// The options that give a container `filter`, and the whole filter when it is not built in.
    fn filter(&self, filter: Filter) -> Outcome<Option<(String, Value)>> {
        if filter == Filter::Default {
            return Ok(None);
        }
        let directory = self.config.path().join("filter");
        let output = format!("type=local,dest={}", directory.display());
        self.output(&[
            "build", "--quiet", "--target", "filter", "--output", &output, "--file", DOCKERFILE,
            ".",
        ])?;
        let filter = with_namespaces(&fs::read_to_string(directory.join("default.json"))?)?;
        let path = directory.join("namespaces.json");
        fs::write(&path, filter.to_string())?;
        Ok(Some((format!("seccomp={}", path.display()), filter)))
    }

    /// Runs the command with `args` in a fresh container of `image`, and gives what it wrote.
    pub fn run(&self, image: Image, filter: Filter, args: &[&str]) -> Outcome<String> {
        let name = format!("{NAME}-{}", std::process::id());
        let _guard = Guard {
            docker: self,
            name: &name,
        };
        self.start(&name, image, filter, args)
    }

    fn start(&self, name: &str, image: Image, filter: Filter, args: &[&str]) -> Outcome<String> {
        let filter = self.filter(filter)?;
        let (option, filter) = filter.unzip();
        let create = create_args(name, &image.tag(), option.as_deref(), args);
        let create: Vec<&str> = create.iter().map(String::as_str).collect();
        self.output(&create)?;
        let inspected: Value =
            serde_json::from_str(&self.output(&["container", "inspect", name])?)?;
        let problems = inspect_problems(&inspected[0], filter.as_ref());
        if !problems.is_empty() {
            return Err(format!("the container is not closed: {problems:?}").into());
        }
        let start = ["start", "--attach", name].map(str::to_owned);
        let child = self
            .command(&start)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let text = self.wait(child)?;
        Ok(text)
    }

    /// Waits for `child`, or for a signal to this command.
    fn wait(&self, mut child: Child) -> Outcome<String> {
        let text = Arc::new(Mutex::new(Vec::new()));
        let mut stdout = child.stdout.take().ok_or("no standard output")?;
        let mut stderr = child.stderr.take().ok_or("no standard error")?;
        let sink = text.clone();
        let out = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            *sink.lock().unwrap_or_else(PoisonError::into_inner) = bytes;
        });
        let progress = std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(read @ 1..) = stderr.read(&mut buffer) {
                let _ = std::io::stderr().write_all(&buffer[..read]);
            }
        });
        let status = loop {
            if self.stopped.load(Ordering::Relaxed) {
                child.kill()?;
                child.wait()?;
                return Err("stopped by a signal".into());
            }
            match child.try_wait()? {
                Some(status) => break status,
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        let _ = (out.join(), progress.join());
        if !status.success() {
            return Err(format!("the container's command failed: {status}").into());
        }
        let bytes = std::mem::take(&mut *text.lock().unwrap_or_else(PoisonError::into_inner));
        Ok(String::from_utf8(bytes)?)
    }

    /// The containers with this command's label, running or not.
    pub fn left(&self) -> Outcome<Vec<String>> {
        let filter = format!("label={NAME}");
        let left = self.output(&["ps", "--all", "--quiet", "--filter", &filter])?;
        Ok(left.lines().map(str::to_owned).collect())
    }

    /// Removes this command's containers and images, and says what stays.
    pub fn clean(&self) -> Outcome<()> {
        for id in self.left()? {
            self.output(&["rm", "--force", &id])?;
            println!("removed container {id}");
        }
        for image in Image::ALL {
            let tag = image.tag();
            if !self.output(&["images", "--quiet", &tag])?.is_empty() {
                self.output(&["rmi", "--force", &tag])?;
                println!("removed image {tag}");
            }
        }
        println!(
            "left in Docker's shared build cache, which other projects use too: the two base \
             images, this build's layers and its cache mounts {NAME}-build and {NAME}-cargo"
        );
        Ok(())
    }
}

/// Removes the container by its name when the run ends, however it ends.
struct Guard<'a> {
    docker: &'a Docker,
    name: &'a str,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        let remove = ["rm", "--force", self.name].map(str::to_owned);
        // The container removes itself when it ends, so there may be nothing left to remove.
        let _ = self
            .docker
            .command(&remove)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// The arguments that create the container `name` of `image`, which runs the command with `args`.
/// `filter` is the security option for a system-call filter other than Docker's own.
pub fn create_args(name: &str, image: &str, filter: Option<&str>, args: &[&str]) -> Vec<String> {
    let label = format!("{NAME}=1");
    let deadline = DEADLINE.to_string();
    let run = "/run:rw,nosuid,nodev,exec,size=1g,mode=0755,uid=1000,gid=1000";
    let tmp = "/tmp:rw,nosuid,nodev,exec,size=512m,mode=1777";
    let fixed = [
        "create",
        "--rm",
        "--name",
        name,
        "--label",
        &label,
        "--network",
        "none",
        "--read-only",
        "--tmpfs",
        run,
        "--tmpfs",
        tmp,
        "--user",
        "1000:1000",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--memory",
        "4g",
        "--pids-limit",
        "512",
        "--ipc",
        "private",
        "--env",
        "HOME=/run",
        "--env",
        "LANG=C.UTF-8",
        "--workdir",
        "/run",
        "--entrypoint",
        "/usr/bin/timeout",
    ];
    let filter = filter.map(|filter| ["--security-opt", filter]);
    let run = [image, "--signal", "KILL", &deadline, COMMAND];
    let filter = filter.iter().flatten();
    let all = fixed.iter().chain(filter).chain(&run).chain(args);
    all.map(|&arg| arg.to_owned()).collect()
}

/// What in Docker's description of a container is not as [`create_args`] asks. A host path in
/// reach, a shared name space, a looser privilege or another system-call filter than `filter`
/// (Docker's own when there is none) is a problem.
pub fn inspect_problems(container: &Value, filter: Option<&Value>) -> Vec<String> {
    let host = &container["HostConfig"];
    let empty = |value: &Value| match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    };
    let mut problems = Vec::new();
    let mut require = |holds: bool, what: &str, value: &Value| {
        if !holds {
            problems.push(format!("{what}: {value}"));
        }
    };
    require(
        host["NetworkMode"] == "none",
        "network",
        &host["NetworkMode"],
    );
    require(
        container["Mounts"].as_array().is_some_and(Vec::is_empty),
        "mounts",
        &container["Mounts"],
    );
    for name in [
        "Binds",
        "VolumesFrom",
        "Devices",
        "DeviceRequests",
        "CapAdd",
    ] {
        require(empty(&host[name]), name, &host[name]);
    }
    // Empty means a name space of the container's own.
    for name in ["PidMode", "UTSMode", "UsernsMode"] {
        require(host[name] == "", name, &host[name]);
    }
    require(host["IpcMode"] == "private", "IpcMode", &host["IpcMode"]);
    require(
        host["Privileged"] == false,
        "privileged",
        &host["Privileged"],
    );
    require(
        host["ReadonlyRootfs"] == true,
        "read-only root",
        &host["ReadonlyRootfs"],
    );
    let drops = host["CapDrop"] == json!(["ALL"]);
    require(drops, "dropped capabilities", &host["CapDrop"]);
    let options: Vec<&str> = host["SecurityOpt"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let as_asked = match (&options[..], filter) {
        (["no-new-privileges"], None) => true,
        (["no-new-privileges", option], Some(filter)) => option
            .strip_prefix("seccomp=")
            .and_then(|text| serde_json::from_str::<Value>(text).ok())
            .is_some_and(|given| given == *filter),
        _ => false,
    };
    require(as_asked, "security options", &host["SecurityOpt"]);
    for name in ["Memory", "PidsLimit"] {
        let limited = host[name].as_i64().is_some_and(|limit| limit > 0);
        require(limited, name, &host[name]);
    }
    let user = &container["Config"]["User"];
    require(user == "1000:1000", "user", user);
    problems
}

/// The top of the work tree, which the command must run from.
pub fn work_tree() -> Outcome<PathBuf> {
    match fs::exists(DOCKERFILE)? {
        true => Ok(std::env::current_dir()?),
        false => Err("run it from the top of the mintswarm work tree".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Docker says of a container made as asked.
    fn closed(options: Value) -> Value {
        json!({
            "Config": { "User": "1000:1000" },
            "Mounts": [],
            "HostConfig": {
                "NetworkMode": "none", "Binds": null, "VolumesFrom": null, "Devices": [],
                "DeviceRequests": null, "CapAdd": null, "CapDrop": ["ALL"], "PidMode": "",
                "UTSMode": "", "UsernsMode": "", "IpcMode": "private", "Privileged": false,
                "ReadonlyRootfs": true, "SecurityOpt": options, "Memory": 1, "PidsLimit": 1,
            },
        })
    }

    #[test]
    fn the_container_is_created_closed() {
        let args = create_args("name", "image", None, &["inside", "route"]);
        for pair in [
            ["--network", "none"],
            ["--user", "1000:1000"],
            ["--cap-drop", "ALL"],
            ["--security-opt", "no-new-privileges"],
            ["--name", "name"],
        ] {
            assert!(args.windows(2).any(|given| given == pair), "{pair:?}");
        }
        assert!(args.iter().any(|arg| arg == "--read-only"));
        for open in [
            "--volume",
            "-v",
            "--mount",
            "--privileged",
            "--device",
            "--publish",
        ] {
            assert!(!args.iter().any(|arg| arg == open), "{open}");
        }
        let deadline = DEADLINE.to_string();
        let run = [
            "image", "--signal", "KILL", &deadline, COMMAND, "inside", "route",
        ];
        assert!(args.ends_with(&run.map(str::to_owned)));
        assert_eq!(
            args.iter().filter(|arg| *arg == "--security-opt").count(),
            1
        );
    }

    #[test]
    fn only_the_container_of_codex_gets_another_filter() {
        let args = create_args("name", "image", Some("seccomp=/f.json"), &[]);
        let filter = ["--security-opt", "seccomp=/f.json"];
        assert!(args.windows(2).any(|given| given == filter));
    }

    #[test]
    fn a_container_as_asked_has_no_problem() {
        let plain = closed(json!(["no-new-privileges"]));
        assert_eq!(inspect_problems(&plain, None), Vec::<String>::new());
        let filter = json!({ "syscalls": [] });
        let option = format!("seccomp={filter}");
        let filtered = closed(json!(["no-new-privileges", option]));
        assert_eq!(
            inspect_problems(&filtered, Some(&filter)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn each_loosened_setting_is_a_problem() {
        for (pointer, value) in [
            ("/HostConfig/NetworkMode", json!("bridge")),
            ("/Mounts", json!([{ "Source": "/Users" }])),
            ("/HostConfig/Binds", json!(["/Users:/Users"])),
            ("/HostConfig/VolumesFrom", json!(["other"])),
            ("/HostConfig/Devices", json!([{}])),
            ("/HostConfig/DeviceRequests", json!([{}])),
            ("/HostConfig/CapAdd", json!(["SYS_ADMIN"])),
            ("/HostConfig/CapDrop", json!([])),
            ("/HostConfig/PidMode", json!("host")),
            ("/HostConfig/UTSMode", json!("host")),
            ("/HostConfig/UsernsMode", json!("host")),
            ("/HostConfig/IpcMode", json!("host")),
            ("/HostConfig/Privileged", json!(true)),
            ("/HostConfig/ReadonlyRootfs", json!(false)),
            ("/HostConfig/Memory", json!(0)),
            ("/HostConfig/PidsLimit", Value::Null),
            ("/Config/User", json!("")),
        ] {
            let mut container = closed(json!(["no-new-privileges"]));
            *container.pointer_mut(pointer).unwrap() = value;
            assert_eq!(inspect_problems(&container, None).len(), 1, "{pointer}");
        }
    }

    #[test]
    fn any_other_security_option_is_a_problem() {
        let filter = json!({ "syscalls": [] });
        let asked = format!("seccomp={filter}");
        for (options, filter) in [
            (json!([]), None),
            (json!(["no-new-privileges", "seccomp=unconfined"]), None),
            (json!(["no-new-privileges", asked]), None),
            (json!(["no-new-privileges"]), Some(&filter)),
            (
                json!(["no-new-privileges", "seccomp=unconfined"]),
                Some(&filter),
            ),
            (json!(["no-new-privileges", "seccomp={}"]), Some(&filter)),
            (
                json!(["no-new-privileges", asked, "apparmor=unconfined"]),
                Some(&filter),
            ),
        ] {
            let problems = inspect_problems(&closed(options.clone()), filter);
            assert_eq!(problems.len(), 1, "{options}");
        }
    }

    #[test]
    fn a_changed_default_filter_is_refused() {
        let error = with_namespaces(r#"{"syscalls":[]}"#).unwrap_err();
        assert!(error.to_string().contains("another one than recorded"));
    }
}
