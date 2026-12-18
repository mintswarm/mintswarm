//! The example `harness-experiments`: drives the real Claude Code and Codex against a scripted
//! model, in a container with no network and nothing of the host in it, and records how each
//! behaves where interception relies on it. Nothing signs in and no real credential is used. Run
//! it by hand, from the top of the work tree, with Docker running:
//!
//! ```text
//! cargo run -p mintswarm-runner --example harness-experiments -- <command> [claude|codex] [--raw]
//! ```
//!
//! - `route` builds the image, runs the containment probes and one scripted tool call;
//! - `record` runs every scenario and writes the entry for this version and platform;
//! - `check` runs every scenario and exits with 1 when the result differs from that entry;
//! - `clean` removes this command's images and containers, and says what stays.
//!
//! `--raw` keeps the transcripts under the git-ignored `build/harness-experiments/`.

mod anthropic;
mod claude;
mod codex;
mod container;
mod helpers;
mod responses;
mod stub;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use container::{Filter, Image};
use mintswarm_domain::time::civil_from_days;
use mintswarm_runner::harness::recorded::{self, Check, Recorded, Recording, parse, with_entry};

/// Where the committed entries are.
const DATA: &str = "crates/runner/src/harness/recorded";

/// A result whose error ends the command with its text.
pub type Outcome<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// One check's result, before it is judged.
pub struct Finding<'a> {
    pub id: &'a str,
    /// The design's statement.
    pub design: &'a str,
    /// The launch settings it ran under.
    pub launch: &'a str,
    /// Whether the statement holds.
    pub holds: bool,
    pub observed: String,
    pub control: &'a str,
    pub control_held: bool,
}

impl Finding<'_> {
    /// The check it comes to: without its control nothing is shown. `issue` acts on one that is
    /// not confirmed.
    pub fn judge(self, issue: u32) -> Check {
        let outcome = match (self.control_held, self.holds) {
            (false, _) => recorded::Outcome::NotShown,
            (true, true) => recorded::Outcome::Confirmed,
            (true, false) => recorded::Outcome::Refuted,
        };
        Check {
            id: self.id.to_owned(),
            design: self.design.to_owned(),
            launch: self.launch.to_owned(),
            outcome,
            observed: self.observed,
            control: self.control.to_owned(),
            control_held: self.control_held,
            issue: (outcome != recorded::Outcome::Confirmed).then_some(issue),
        }
    }
}

/// The first line that `program` gives as its version.
pub fn version(program: &str) -> Outcome<String> {
    let output = std::process::Command::new(program)
        .arg("--version")
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    Ok(text.lines().next().unwrap_or("").to_owned())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match command(&args) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("harness-experiments: {error}");
            ExitCode::from(2)
        }
    }
}

fn command(args: &[&str]) -> Outcome<u8> {
    match args {
        // In the container: what the host command, the harness or a scripted command starts.
        ["inside", rest @ ..] => inside(rest),
        ["hook", log, answer] => helpers::hook(Path::new(log), answer),
        ["mcp", log, prompt, stub] => helpers::mcp(Path::new(log), prompt, stub),
        ["probe", stub, given] => {
            let probes = helpers::Probes::take(Some(stub), Some(Path::new(given)))?;
            println!("{}", serde_json::to_string(&probes)?);
            Ok(0)
        }
        ["clean"] => {
            container::Docker::new()?.clean()?;
            Ok(0)
        }
        [command, harness, rest @ ..] => host(command, harness, rest == ["--raw"]),
        _ => Err(
            "usage: harness-experiments route|record|check claude|codex [--raw], or clean".into(),
        ),
    }
}

/// The commands that start a container.
fn host(command: &str, harness: &str, raw: bool) -> Outcome<u8> {
    let (recorded, filter) = match harness {
        "claude" => (Recorded::Claude, Filter::Default),
        "codex" => (Recorded::Codex, Filter::Namespaces),
        other => return Err(format!("unknown harness {other}").into()),
    };
    let root = container::work_tree()?;
    let docker = container::Docker::new()?;
    docker.build(Image::Plain)?;
    let run = |image: Image, args: &[&str]| -> Outcome<Vec<String>> {
        let output = docker.run(image, filter, args)?;
        Ok(output.lines().map(str::to_owned).collect())
    };
    let name = format!("{DATA}/{harness}.toml");
    let code = match command {
        "route" => {
            run(Image::Plain, &["inside", "route", harness])?;
            println!("{harness}: the scripted call ran once, in the closed container");
            0
        }
        "record" | "check" => {
            let lines = run(Image::Plain, &["inside", "record", harness, &today()])?;
            let [entry, sessions] = &lines[..] else {
                return Err("the container gave no entry".into());
            };
            if raw {
                let directory = root.join("build/harness-experiments");
                std::fs::create_dir_all(&directory)?;
                std::fs::write(directory.join(format!("{harness}.json")), sessions)?;
            }
            let mut entry: Recording = serde_json::from_str(entry)?;
            if recorded == Recorded::Claude {
                docker.build(Image::Managed)?;
                let managed = run(Image::Managed, &["inside", "managed"])?;
                entry.checks.push(serde_json::from_str(&managed.concat())?);
            }
            let text = std::fs::read_to_string(root.join(&name))?;
            if command == "record" {
                std::fs::write(root.join(&name), with_entry(recorded, &text, entry)?)?;
                println!("{harness}: recorded in {name}");
                0
            } else {
                compare(&parse(recorded, &text)?, &entry)
            }
        }
        other => return Err(format!("unknown command {other}").into()),
    };
    let left = docker.left()?;
    if !left.is_empty() {
        return Err(format!("containers are left: {left:?}").into());
    }
    Ok(code)
}

/// Says where `entry` differs from the committed one for its version and platform, the date
/// apart, and gives 1 when it does.
fn compare(committed: &[Recording], entry: &Recording) -> u8 {
    let same =
        |old: &&Recording| (&old.version, &old.platform) == (&entry.version, &entry.platform);
    let Some(old) = committed.iter().find(same) else {
        println!("no entry for {} on {}", entry.version, entry.platform);
        return 1;
    };
    let new = Recording {
        date: old.date.clone(),
        ..entry.clone()
    };
    if *old == new {
        println!("{} on {}: as recorded", entry.version, entry.platform);
        return 0;
    }
    for check in &new.checks {
        if old.check(&check.id) != Some(check) {
            println!("differs: {check:#?}");
        }
    }
    println!(
        "{} on {}: differs from the entry",
        entry.version, entry.platform
    );
    1
}

/// Today in UTC, as the entry gives it.
fn today() -> String {
    let (year, month, day) = civil_from_days(helpers::now() / 1_000_000_000 / 86_400);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Runs in the container: probes it, then plays the scenarios. The results go to standard
/// output, progress to standard error.
fn inside(args: &[&str]) -> Outcome<u8> {
    let root = PathBuf::from("/run/experiments");
    std::fs::create_dir_all(&root)?;
    // Read before the stub opens descriptors of its own.
    let descriptors = helpers::descriptors()?;
    let stub = stub::Stub::start(Vec::new(), "none")?;
    let mut probes = helpers::Probes::take(Some(&stub.address), Some(&root))?;
    drop(stub);
    probes.descriptors = descriptors;
    let problems = probes.outer_problems();
    if !problems.is_empty() {
        return Err(format!("the container is not closed: {problems:?}").into());
    }
    match args {
        ["route", "claude"] => claude::route(&root)?,
        ["route", "codex"] => codex::route(&root)?,
        ["record", harness, date] => {
            let record = if *harness == "claude" {
                claude::record
            } else {
                codex::record
            };
            let (entry, sessions) = record(&root, (*date).to_owned())?;
            println!("{}", serde_json::to_string(&entry)?);
            println!("{}", serde_json::to_string(&sessions)?);
        }
        ["managed"] => println!("{}", serde_json::to_string(&claude::managed(&root)?)?),
        _ => return Err("unknown command".into()),
    }
    Ok(0)
}
