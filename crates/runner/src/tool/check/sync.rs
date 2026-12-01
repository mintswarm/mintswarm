//! `mintswarm-runner tool check sync --stages FILE --stage-dir DIR --agents DIR --runner-sources
//! DIR --cargo-toml FILE --toolchain FILE --dockerignore FILE`: checks that files which repeat
//! one another agree. It reads only the files and directories it is given and holds no project's
//! own values: a gate compares its resolved lines with the values the repository expects.
//!
//! - The stage conventions given as `--stages` quote every output rule verbatim.
//! - Each stage under `--stage-dir`, rendered with its fragments as a Claude agent, equals its
//!   `msw-<stage>.md` under `--agents`.
//! - No file under `--runner-sources` implements the tracker traits the runner never implements.
//! - The workspace manifest's `rust-version` equals the toolchain's `channel`, and the Docker
//!   allowlist denies everything first and lets in every workspace member.
//!
//! # Output
//!
//! The output is stable; gates diff it. On stdout come first the findings, one line each as
//! `<condition>: <text>`, in this order of conditions:
//!
//! - `rules:` the `--stages` file is not UTF-8, or one of [`RULES`] (named by its name),
//!   [`CONTENT_RULE`] (`content`) or [`EXPECTED_RULE`] (`expected`) is not verbatim in it;
//! - `stages:` the `--stage-dir` holds no stage (a `*.md` file directly in it, `README.md`
//!   aside); a stage fails [`parse`], its `name` included; a fragment it includes, read
//!   from `<stage-dir>/fragments/<name>.md`, cannot be read, fails [`fragment_text`] or
//!   cannot be spliced in; or a fragment under `<stage-dir>/fragments` is included by no stage;
//! - `agents:` a stage has no `msw-<stage>.md` under `--agents`, or an `msw-*.md` there has no
//!   stage; an agent's second line is not `# Generated from <sources> by <generator>; do not
//!   edit.`, where `<sources>` is `<stage-dir>/<stage>.md` and then each
//!   `<stage-dir>/fragments/<f>.md` joined with ` and `, and `<stage-dir>` is the argument as
//!   given (the working directory stripped when it lies under it); an agent differs from the
//!   rendering made with its generator, at the line the finding names; or the agents name
//!   different generators;
//! - `sources:` a file under `--runner-sources`, at any depth, holds the phrase that implements
//!   one of the tracker traits `Reactions`, `Collaborators` or `Merges` (design §13 P4); the
//!   finding gives the path relative to the directory and the trait. The directory holding no
//!   `.rs` file is a finding too;
//! - `manifest:` the `--cargo-toml` file does not parse as TOML or lacks `workspace.members` or
//!   `workspace.package.rust-version`; the `--toolchain` file does not parse or lacks
//!   `toolchain.channel`; or `rust-version` differs from `channel`;
//! - `dockerignore:` the first line of the `--dockerignore` file that is neither blank nor a `#`
//!   comment is not `*`, or a workspace member is let in by no `!` line, by its own path or a
//!   parent directory.
//!
//! Then come the resolved lines:
//!
//! - `agents generator <generator>`, once, when every agent names the same one;
//! - `dockerignore includes <path>`, one per `!` line in file order, its trailing `/` removed.
//!
//! It exits 1 with any finding and 0 with none. A missing, repeated or unknown argument, or a
//! file or directory it cannot read, is one `check sync: ` line on stderr, exit 2 and nothing on
//! stdout.
//!
//! The agent format is the dogfood renderer's Claude format: frontmatter with the header line,
//! `name`, the quoted `description`, the `tools` the capabilities give in a fixed order and the
//! tier's Claude `model`, then the body with its fragments spliced in.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::output::{CONTENT_RULE, EXPECTED_RULE, RULES};

use super::{file_flags, read};
use crate::harness::render::{
    Capability, Frontmatter, body_line, fragment_text, parse, splice, tier_model,
};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool check sync --stages FILE --stage-dir DIR \
                         --agents DIR --runner-sources DIR --cargo-toml FILE --toolchain FILE \
                         --dockerignore FILE";

/// The flags, in the order [`file_flags`] returns their values.
const FLAGS: [&str; 7] = [
    "--stages",
    "--stage-dir",
    "--agents",
    "--runner-sources",
    "--cargo-toml",
    "--toolchain",
    "--dockerignore",
];

/// The file in a stage directory that is not a stage.
const STAGE_README: &str = "README.md";

/// The subdirectory of a stage directory that holds the fragments.
const FRAGMENTS: &str = "fragments";

/// The prefix of an agent file's name, before the stage.
const AGENT_PREFIX: &str = "msw-";

/// The header line of an agent, around its sources and generator.
const HEADER_START: &str = "# Generated from ";
const HEADER_BY: &str = " by ";
const HEADER_END: &str = "; do not edit.";

/// Each tracker trait the runner never implements, and its implementation phrase, built from
/// two halves so that this file does not hold it.
const NEEDLES: [(&str, &str); 3] = [
    ("Reactions", concat!("Reactions", " for")),
    ("Collaborators", concat!("Collaborators", " for")),
    ("Merges", concat!("Merges", " for")),
];

/// The Claude tools in the order an agent lists them.
const TOOL_ORDER: [&str; 6] = ["Read", "Grep", "Glob", "Bash", "Edit", "Write"];

/// What the check found, by condition, and resolved.
#[derive(Debug, Default)]
struct Report {
    rules: Vec<String>,
    stages: Vec<String>,
    agents: Vec<String>,
    sources: Vec<String>,
    manifest: Vec<String>,
    allowlist: Vec<String>,
    resolved: Vec<String>,
}

impl Report {
    /// The findings in the output's order of conditions.
    fn findings(&self) -> impl Iterator<Item = &String> {
        self.rules
            .iter()
            .chain(&self.stages)
            .chain(&self.agents)
            .chain(&self.sources)
            .chain(&self.manifest)
            .chain(&self.allowlist)
    }
}

/// Runs the check on `argv`, the arguments after `tool check sync` exactly as given, in the
/// working directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match check(argv, cwd) {
        Ok(report) => {
            let mut clean = true;
            for line in report.findings() {
                clean = false;
                let _ = writeln!(stdout, "{line}");
            }
            for line in &report.resolved {
                let _ = writeln!(stdout, "{line}");
            }
            let _ = stdout.flush();
            Ok(if clean { Verdict::Clean } else { Verdict::Hit })
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "check sync: {unusable}");
            Err(unusable)
        }
    }
}

fn check(argv: &[OsString], cwd: &Path) -> Result<Report, Unusable> {
    let [
        stages_path,
        stage_dir,
        agents_dir,
        sources_dir,
        cargo_path,
        toolchain_path,
        dockerignore_path,
    ] = file_flags(argv, FLAGS, cwd, USAGE)?;
    let stages = read(&stages_path)?;
    let cargo = read(&cargo_path)?;
    let toolchain = read(&toolchain_path)?;
    let dockerignore = read(&dockerignore_path)?;

    let mut report = Report::default();
    quoted_rules(&stages, &stages_path, &mut report);
    let given = stage_dir.strip_prefix(cwd).unwrap_or(&stage_dir);
    rendering(&stage_dir, given, &agents_dir, &mut report)?;
    runner_sources(&sources_dir, &mut report)?;
    let members = manifests(
        &cargo,
        &cargo_path,
        &toolchain,
        &toolchain_path,
        &mut report,
    );
    docker_allowlist(&dockerignore, &members, &mut report);
    Ok(report)
}

/// The `rules:` findings of the conventions `bytes` read from `path`.
fn quoted_rules(bytes: &[u8], path: &Path, report: &mut Report) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        report
            .rules
            .push(format!("rules: {} is not UTF-8", path.display()));
        return;
    };
    let quoted = RULES
        .iter()
        .copied()
        .chain([("content", CONTENT_RULE), ("expected", EXPECTED_RULE)]);
    for (name, rule) in quoted {
        if !text.contains(rule) {
            report.rules.push(format!(
                "rules: {name} is not verbatim in {}",
                path.display()
            ));
        }
    }
}

/// The files directly in `dir` whose names end in `.md`, by name, sorted; an absent directory
/// holds none when `absent_is_empty`.
fn markdown_files(dir: &Path, absent_is_empty: bool) -> Result<Vec<String>, Unusable> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if absent_is_empty && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(cannot_read(dir, &error)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| cannot_read(dir, &error))?;
        if !entry.path().is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str().filter(|n| n.ends_with(".md")) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn cannot_read(path: &Path, error: &std::io::Error) -> Unusable {
    Unusable::new(format!("cannot read {}: {error}", path.display()))
}

/// The `stages:` and `agents:` findings of the stages in `stage_dir`, given as `given`, against
/// the agents in `agents_dir`, and the `agents generator` line.
fn rendering(
    stage_dir: &Path,
    given: &Path,
    agents_dir: &Path,
    report: &mut Report,
) -> Result<(), Unusable> {
    let stage_files: Vec<String> = markdown_files(stage_dir, false)?
        .into_iter()
        .filter(|file| file != STAGE_README)
        .collect();
    if stage_files.is_empty() {
        report
            .stages
            .push(format!("stages: {} holds no stage", stage_dir.display()));
    }
    let fragments_dir = stage_dir.join(FRAGMENTS);
    let mut included: BTreeSet<String> = BTreeSet::new();
    let mut rendered: Vec<(String, Option<(Frontmatter, String)>)> = Vec::new();
    for file in &stage_files {
        let stage = file.strip_suffix(".md").unwrap_or(file).to_owned();
        let path = stage_dir.join(file);
        let bytes = read(&path)?;
        let body = match parse(&stage, &bytes) {
            Ok((frontmatter, body)) => {
                included.extend(frontmatter.includes.iter().cloned());
                spliced(&fragments_dir, &bytes, frontmatter, &body)
                    .map_err(|error| format!("stages: {}: {error}", path.display()))
            }
            Err(error) => Err(format!("stages: {}: {error}", path.display())),
        };
        match body {
            Ok(body) => rendered.push((stage, Some(body))),
            Err(finding) => {
                report.stages.push(finding);
                rendered.push((stage, None));
            }
        }
    }
    for file in markdown_files(&fragments_dir, true)? {
        let name = file.strip_suffix(".md").unwrap_or(&file);
        if !included.contains(name) {
            report.stages.push(format!(
                "stages: {}: fragment `{name}` is included by no stage",
                fragments_dir.join(&file).display()
            ));
        }
    }

    let agent_files = markdown_files(agents_dir, false)?;
    let agent_stages: BTreeSet<&str> = agent_files
        .iter()
        .filter_map(|file| file.strip_prefix(AGENT_PREFIX)?.strip_suffix(".md"))
        .collect();
    let mut generators: BTreeSet<String> = BTreeSet::new();
    for (stage, body) in &rendered {
        if !agent_stages.contains(stage.as_str()) {
            report.agents.push(format!(
                "agents: stage {stage} has no {AGENT_PREFIX}{stage}.md in {}",
                agents_dir.display()
            ));
            continue;
        }
        let Some((frontmatter, body)) = body else {
            continue;
        };
        let path = agents_dir.join(format!("{AGENT_PREFIX}{stage}.md"));
        let committed = String::from_utf8_lossy(&read(&path)?).into_owned();
        let sources = sources(given, frontmatter);
        let header = committed.split('\n').nth(1).unwrap_or("");
        let lead = format!("{HEADER_START}{sources}{HEADER_BY}");
        let Some(generator) = header
            .strip_prefix(&lead)
            .and_then(|rest| rest.strip_suffix(HEADER_END))
            .filter(|generator| !generator.is_empty())
        else {
            let expected = format!("{lead}<generator>{HEADER_END}");
            report.agents.push(format!(
                "agents: {}: line 2 is not `{expected}`",
                path.display()
            ));
            continue;
        };
        generators.insert(generator.to_owned());
        let expected = claude_agent(frontmatter, body, &sources, generator);
        if let Some(line) = first_difference(&committed, &expected) {
            report.agents.push(format!(
                "agents: {}: line {line} differs from the rendered stage",
                path.display()
            ));
        }
    }
    let stage_names: BTreeSet<&str> = rendered.iter().map(|(stage, _)| stage.as_str()).collect();
    for stage in agent_stages.difference(&stage_names) {
        report.agents.push(format!(
            "agents: {}: no stage {stage} in {}",
            agents_dir
                .join(format!("{AGENT_PREFIX}{stage}.md"))
                .display(),
            stage_dir.display()
        ));
    }
    match generators.len() {
        0 => {}
        1 => report.resolved.extend(
            generators
                .iter()
                .map(|generator| format!("agents generator {generator}")),
        ),
        _ => report.agents.push(format!(
            "agents: the agents name different generators: {}",
            generators.into_iter().collect::<Vec<_>>().join(", ")
        )),
    }
    Ok(())
}

/// The stage's `body`, from its source `bytes`, with the fragments it includes spliced in, read
/// from `fragments_dir`.
fn spliced(
    fragments_dir: &Path,
    bytes: &[u8],
    frontmatter: Frontmatter,
    body: &str,
) -> Result<(Frontmatter, String), String> {
    let mut texts = Vec::new();
    for name in &frontmatter.includes {
        let path = fragments_dir.join(format!("{name}.md"));
        let shown = path.display().to_string();
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("fragment `{name}` cannot be read from {shown}: {error}"))?;
        texts.push(fragment_text(&shown, &bytes).map_err(|error| error.to_string())?);
    }
    // `parse` accepted the bytes as UTF-8 and `body` is a suffix of them.
    let source = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let body = splice(body, body_line(source, body), &frontmatter.includes, &texts)
        .map_err(|error| error.to_string())?;
    Ok((frontmatter, body))
}

/// The sources an agent's header names: the stage file in `given`, then its fragments.
fn sources(given: &Path, frontmatter: &Frontmatter) -> String {
    let dir = given.display().to_string();
    let dir = dir.trim_end_matches('/');
    std::iter::once(format!("{dir}/{}.md", frontmatter.name))
        .chain(
            frontmatter
                .includes
                .iter()
                .map(|name| format!("{dir}/{FRAGMENTS}/{name}.md")),
        )
        .collect::<Vec<_>>()
        .join(" and ")
}

/// The line, counted from 1, at which `committed` first differs from `expected`, or `None` when
/// they are equal.
fn first_difference(committed: &str, expected: &str) -> Option<usize> {
    if committed == expected {
        return None;
    }
    let mut left = committed.split('\n');
    let mut right = expected.split('\n');
    let mut line = 1;
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if a == b => line += 1,
            _ => return Some(line),
        }
    }
}

/// The Claude tools for a capability.
fn tools(capability: Capability) -> &'static [&'static str] {
    match capability {
        Capability::Read => &["Read"],
        Capability::Search => &["Grep", "Glob"],
        Capability::Shell => &["Bash"],
        Capability::Edit => &["Edit", "Write"],
    }
}

/// `value` as a double-quoted scalar.
fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The Claude agent of a parsed stage with the spliced `body`, its header naming `sources` and
/// `generator`.
fn claude_agent(frontmatter: &Frontmatter, body: &str, sources: &str, generator: &str) -> String {
    let wanted: Vec<&str> = frontmatter
        .capabilities
        .iter()
        .flat_map(|capability| tools(*capability).iter().copied())
        .collect();
    let ordered: Vec<&str> = TOOL_ORDER
        .into_iter()
        .filter(|tool| wanted.contains(tool))
        .collect();
    let model = tier_model("claude", frontmatter.tier).unwrap_or_default();
    format!(
        "---\n\
         {HEADER_START}{sources}{HEADER_BY}{generator}{HEADER_END}\n\
         name: {AGENT_PREFIX}{}\n\
         description: {}\n\
         tools: {}\n\
         model: {model}\n\
         ---\n\
         {body}",
        frontmatter.name,
        quote(&frontmatter.description),
        ordered.join(", "),
    )
}

/// Every file under `dir`, at any depth, appended to `out`.
fn files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Unusable> {
    let entries = std::fs::read_dir(dir).map_err(|error| cannot_read(dir, &error))?;
    for entry in entries {
        let path = entry.map_err(|error| cannot_read(dir, &error))?.path();
        if path.is_dir() {
            files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// The `sources:` findings of the files under `dir`.
fn runner_sources(dir: &Path, report: &mut Report) -> Result<(), Unusable> {
    let mut paths = Vec::new();
    files(dir, &mut paths)?;
    paths.sort();
    if !paths
        .iter()
        .any(|path| path.extension().is_some_and(|ext| ext == "rs"))
    {
        report
            .sources
            .push(format!("sources: {} holds no .rs file", dir.display()));
    }
    for path in &paths {
        let bytes = read(path)?;
        let shown = path.strip_prefix(dir).unwrap_or(path).display();
        for (name, needle) in NEEDLES {
            let needle = needle.as_bytes();
            if bytes.windows(needle.len()).any(|window| window == needle) {
                report
                    .sources
                    .push(format!("sources: {shown} implements {name}"));
            }
        }
    }
    Ok(())
}

/// The TOML table in `bytes`, when they are UTF-8 TOML.
fn toml_table(bytes: &[u8]) -> Option<toml::Table> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

/// The `manifest:` findings of the workspace manifest and the toolchain file, and the workspace
/// members when the manifest names them.
fn manifests(
    cargo: &[u8],
    cargo_path: &Path,
    toolchain: &[u8],
    toolchain_path: &Path,
    report: &mut Report,
) -> Option<Vec<String>> {
    let mut members = None;
    let mut rust_version = None;
    match toml_table(cargo) {
        None => report.manifest.push(format!(
            "manifest: {} does not parse as TOML",
            cargo_path.display()
        )),
        Some(table) => {
            let workspace = table.get("workspace");
            members = workspace
                .and_then(|workspace| workspace.get("members"))
                .and_then(toml::Value::as_array)
                .and_then(|members| {
                    members
                        .iter()
                        .map(|member| member.as_str().map(str::to_owned))
                        .collect::<Option<Vec<String>>>()
                });
            if members.is_none() {
                report.manifest.push(format!(
                    "manifest: {} lacks workspace.members",
                    cargo_path.display()
                ));
            }
            rust_version = workspace
                .and_then(|workspace| workspace.get("package"))
                .and_then(|package| package.get("rust-version"))
                .and_then(toml::Value::as_str)
                .map(str::to_owned);
            if rust_version.is_none() {
                report.manifest.push(format!(
                    "manifest: {} lacks workspace.package.rust-version",
                    cargo_path.display()
                ));
            }
        }
    }
    let channel = match toml_table(toolchain) {
        None => {
            report.manifest.push(format!(
                "manifest: {} does not parse as TOML",
                toolchain_path.display()
            ));
            None
        }
        Some(table) => {
            let channel = table
                .get("toolchain")
                .and_then(|toolchain| toolchain.get("channel"))
                .and_then(toml::Value::as_str)
                .map(str::to_owned);
            if channel.is_none() {
                report.manifest.push(format!(
                    "manifest: {} lacks toolchain.channel",
                    toolchain_path.display()
                ));
            }
            channel
        }
    };
    if let (Some(rust_version), Some(channel)) = (rust_version, channel)
        && rust_version != channel
    {
        report.manifest.push(format!(
            "manifest: rust-version {rust_version:?} differs from channel {channel:?}"
        ));
    }
    members
}

/// The `dockerignore:` findings of the allowlist `bytes` against the workspace `members`, and
/// its `dockerignore includes` lines.
fn docker_allowlist(bytes: &[u8], members: &Option<Vec<String>>, report: &mut Report) {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    match lines
        .iter()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
    {
        Some(&"*") => {}
        Some(first) => report.allowlist.push(format!(
            "dockerignore: the first rule is {first:?}, not \"*\""
        )),
        None => report
            .allowlist
            .push("dockerignore: the allowlist holds no rule, not even \"*\"".to_owned()),
    }
    let included: Vec<&str> = lines
        .iter()
        .filter_map(|line| line.strip_prefix('!'))
        .map(|path| path.trim_end_matches('/'))
        .collect();
    for member in members.iter().flatten() {
        let let_in = included.iter().any(|path| {
            member == path
                || member
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.starts_with('/'))
        });
        if !let_in {
            report.allowlist.push(format!(
                "dockerignore: workspace member {member} is let in by no ! line"
            ));
        }
    }
    report.resolved.extend(
        included
            .iter()
            .map(|path| format!("dockerignore includes {path}")),
    );
}
