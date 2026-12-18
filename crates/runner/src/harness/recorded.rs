//! What the harness experiments recorded of each harness version, and the values
//! [`Policy::decide`](mintswarm_domain::permissions::Policy::decide) takes from it.
//!
//! [`recording`] gives the entry for a version and a platform, and nothing for one that was not
//! recorded. [`harness_inputs`] turns an entry into the
//! [`permissions::Harness`](mintswarm_domain::permissions::Harness) of one attempt. The data files
//! `recorded/claude.toml` and `recorded/codex.toml` are written by the example
//! `harness-experiments`, never by hand.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use mintswarm_domain::permissions::{self, Capability, ResolvedPath, Step};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The harnesses with a data file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recorded {
    /// Claude Code.
    Claude,
    /// Codex, with its default sandbox.
    Codex,
}

/// The committed entries of Claude Code.
static CLAUDE: LazyLock<Vec<Recording>> = LazyLock::new(|| {
    parse(Recorded::Claude, include_str!("recorded/claude.toml"))
        .expect("a test reads the committed file")
});

/// The committed entries of Codex.
static CODEX: LazyLock<Vec<Recording>> = LazyLock::new(|| {
    parse(Recorded::Codex, include_str!("recorded/codex.toml"))
        .expect("a test reads the committed file")
});

/// The entry of `harness` for exactly this `version` and `platform`, the latter as [`platform`]
/// names it.
pub fn recording(harness: Recorded, version: &str, platform: &str) -> Option<&'static Recording> {
    let entries = match harness {
        Recorded::Claude => &CLAUDE,
        Recorded::Codex => &CODEX,
    };
    entries
        .iter()
        .find(|entry| entry.version == version && entry.platform == platform)
}

/// The platform this program was built for, such as `linux-aarch64`.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The checks an entry of Claude Code holds, each once.
pub const CLAUDE_CHECKS: [&str; 27] = [
    "hook-every-tool",
    "hook-answers",
    "hook-failures",
    "ask-reaches-prompt",
    "prompt-tool-hidden",
    "permission-mode-default",
    "bypass-disabled",
    "agents-flag",
    "agent-tools",
    "suspend",
    "resume",
    "outside-settings",
    "outside-mcp-servers",
    "outside-instructions",
    "outside-agents",
    "outside-skills",
    "outside-plugins",
    "managed-settings",
    "agent-loads",
    "instructions-load",
    "output-long",
    "output-background",
    "output-background-default",
    "project-segment",
    "credential-file",
    "brace-glob-glob",
    "brace-glob-grep",
];

/// The checks an entry of Codex holds, each once.
pub const CODEX_CHECKS: [&str; 21] = [
    "approval-policy",
    "commands-ask",
    "known-safe",
    "file-changes-ask",
    "nested-calls-ask",
    "other-tools-ask",
    "accept-in-sandbox",
    "hook",
    "hook-trust",
    "hook-failures",
    "writable-roots",
    "protected-directories",
    "apply-patch-switch",
    "apply-patch-shell",
    "suspend",
    "resume",
    "outside-settings",
    "outside-instructions",
    "output-long",
    "job-tool-names",
    "credential-file",
];

impl Recorded {
    fn checks(self) -> &'static [&'static str] {
        match self {
            Recorded::Claude => &CLAUDE_CHECKS,
            Recorded::Codex => &CODEX_CHECKS,
        }
    }
}

/// What was recorded of one harness version on one platform.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recording {
    /// The harness's version.
    pub version: String,
    /// The operating system and processor, such as `linux-aarch64`.
    pub platform: String,
    /// The day of the recording.
    pub date: String,
    /// The model name the harness was launched with.
    pub model: String,
    /// The harness's output directories, as templates of [`Directories`].
    pub output_directories: Vec<String>,
    /// The harness's credential files, as templates.
    pub credential_files: Vec<String>,
    /// How Claude Code names a project's directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_segment: Option<ProjectSegment>,
    /// What holds for Codex only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<Codex>,
    /// The versions of the programs the scenarios used beside the harness.
    pub programs: BTreeMap<String, String>,
    /// The tools that need an agent capability.
    pub tools: Vec<Tool>,
    /// Every other tool name seen.
    pub other_tools: Vec<OtherTool>,
    /// The search globs tried, for Claude Code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search_globs: Vec<SearchGlob>,
    /// The checks, each once.
    pub checks: Vec<Check>,
}

/// How Codex asks, under `sandbox_mode = "workspace-write"` with its default sandbox.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Codex {
    /// The setting that takes the `apply_patch` tool from the model, when one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_patch_switch: Option<String>,
    /// The commands tried that run unasked under `untrusted`, the policy that asks for others.
    pub known_safe: Vec<String>,
    /// Where a command may write. `{root}` stands for each extra writable root.
    pub writable_roots: Vec<String>,
    /// What stays read-only inside a writable root.
    pub protected: Vec<String>,
    /// Each command tried, under each policy.
    pub commands: Vec<Settled>,
    /// Each form of a file change, under each policy.
    pub file_changes: Vec<Settled>,
}

/// How Codex settled one command or file change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settled {
    /// The approval policy.
    pub policy: ApprovalPolicy,
    /// The command, or the form of the file change.
    pub what: String,
    /// How it was settled.
    pub settled: Settlement,
    /// Its exit status, when it ran to its end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_status: Option<i32>,
    /// The reason that the request gave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// An approval policy of Codex, as `thread/start` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalPolicy {
    /// `untrusted`.
    Untrusted,
    /// `on-request`.
    OnRequest,
    /// `granular`, with every kind of request on.
    Granular,
}

/// How a command or file change was settled. Only the first value is asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    /// The request came before any attempt.
    AskedFirst,
    /// An attempt came first, or the request says that it retries one.
    AskedAfterAttempt,
    /// It ran, and no request came.
    RanUnasked,
    /// Codex turned it down itself, without a request or an attempt.
    Refused,
    /// The evidence is missing or contradicts itself.
    NotShown,
}

/// A tool that needs an agent capability.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// The name the hook gets.
    pub name: String,
    /// The capability it needs.
    pub capability: Capability,
    /// Whether its call reached the hook.
    pub hook: bool,
}

/// A tool name that needs no capability, or that the harness's table does not hold.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtherTool {
    /// The name.
    pub name: String,
    /// The step of `Policy::decide` that settles it for an agent with every capability.
    #[serde(serialize_with = "step_name", deserialize_with = "named_step")]
    pub step: Step,
    /// Whether the harness offers the model a tool of this name.
    pub offered: bool,
    /// Whether a call of this name reached the hook under this name; `None` when no scenario
    /// called it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hook: Option<bool>,
}

fn step_name<S: Serializer>(step: &Step, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(step.as_str())
}

fn named_step<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Step, D::Error> {
    let name = String::deserialize(deserializer)?;
    let step = Step::ALL.iter().find(|step| step.as_str() == name);
    step.copied()
        .ok_or_else(|| serde::de::Error::custom(format!("unknown step `{name}`")))
}

/// How the name of a project's directory follows from the working directory.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSegment {
    /// The rule.
    pub rule: SegmentRule,
    /// The longest working directory, in characters, that the rule is proven for, when the
    /// harness does not follow it for longer ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest: Option<usize>,
}

/// A rule for the name of a project's directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SegmentRule {
    /// Every character other than an ASCII letter or digit becomes `-`.
    DashOtherThanAlphanumeric,
}

impl SegmentRule {
    /// The directory name of the project in `working`.
    pub fn apply(self, working: &str) -> String {
        let SegmentRule::DashOtherThanAlphanumeric = self;
        working
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    }
}

/// A search glob tried, with whether it found a file outside the search root.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchGlob {
    /// The tool, `Glob` or `Grep`.
    pub tool: String,
    /// The glob. `/OUT` stands for a directory outside the search root.
    pub pattern: String,
    /// Whether it is a control, whose result is known beforehand.
    pub control: bool,
    /// Whether a planted file outside the search root came back.
    pub escaped: bool,
}

/// One check of a design statement.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    /// Its stable name.
    pub id: String,
    /// The design's statement.
    pub design: String,
    /// The launch settings it ran under.
    pub launch: String,
    /// Whether the statement holds.
    pub outcome: Outcome,
    /// What the harness did.
    pub observed: String,
    /// What the control did.
    pub control: String,
    /// Whether the control did what it must. Without it nothing is shown.
    pub control_held: bool,
    /// The issue that acts on a statement that is not confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue: Option<u32>,
}

/// Whether a statement holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It holds, and the control held too.
    Confirmed,
    /// The harness behaves otherwise.
    Refuted,
    /// The recording does not settle it.
    NotShown,
}

/// Why recorded values cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RecordedError {
    /// The file is no TOML of this form: an unknown key, step, rule or capability among others.
    #[error("the recorded values cannot be read: {0}")]
    Unreadable(String),
    /// The entries contradict themselves or each other.
    #[error("{entry}: {problem}")]
    Invalid {
        /// The entry's version and platform.
        entry: String,
        /// What is wrong.
        problem: String,
    },
    /// A template names a placeholder that does not exist.
    #[error("template `{0}`: unknown placeholder")]
    UnknownPlaceholder(String),
    /// A template needs a value the attempt does not give.
    #[error("template `{template}`: no value for `{placeholder}`")]
    MissingValue {
        /// The template.
        template: String,
        /// The placeholder's name.
        placeholder: &'static str,
    },
    /// The working directory is longer than the recorded rule is proven for.
    #[error("the working directory is longer than {0} characters, the longest recorded")]
    WorkingDirectoryTooLong(usize),
    /// A filled template is no absolute, normalised path.
    #[error("template `{0}`: the filled path is not absolute and normalised")]
    NotAPath(String),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    recording: Vec<Recording>,
}

/// Reads a data file of `harness` and checks every entry.
pub fn parse(harness: Recorded, text: &str) -> Result<Vec<Recording>, RecordedError> {
    let file: File =
        toml::from_str(text).map_err(|error| RecordedError::Unreadable(error.to_string()))?;
    let mut seen = BTreeSet::new();
    for entry in &file.recording {
        let key = (entry.version.as_str(), entry.platform.as_str());
        let problem = if seen.insert(key) {
            entry.problem(harness)?
        } else {
            Some("recorded twice".to_owned())
        };
        if let Some(problem) = problem {
            let entry = format!("{} on {}", entry.version, entry.platform);
            return Err(RecordedError::Invalid { entry, problem });
        }
    }
    Ok(file.recording)
}

/// The data file of `harness` in which `entry` takes the place of the one for its version and
/// platform, or follows the others.
pub fn with_entry(
    harness: Recorded,
    text: &str,
    entry: Recording,
) -> Result<String, RecordedError> {
    let mut recording = parse(harness, text)?;
    let same = |old: &Recording| (&old.version, &old.platform) == (&entry.version, &entry.platform);
    match recording.iter().position(same) {
        Some(index) => recording[index] = entry,
        None => recording.push(entry),
    }
    let written = toml::to_string_pretty(&File { recording })
        .map_err(|error| RecordedError::Unreadable(error.to_string()))?;
    let written = format!("{HEADER}\n{written}");
    parse(harness, &written)?;
    Ok(written)
}

/// The first lines of a data file.
const HEADER: &str = "\
# What the harness experiments recorded, one [[recording]] per harness version and platform.
# Written by `cargo run -p mintswarm-runner --example harness-experiments -- record <harness>`;
# never edit it by hand. `crates/runner/src/harness/recorded.rs` describes the keys.
";

impl Recording {
    /// The check `id`.
    pub fn check(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|check| check.id == id)
    }

    fn confirmed(&self, id: &str) -> bool {
        self.check(id)
            .is_some_and(|check| check.outcome == Outcome::Confirmed)
    }

    /// Whether `command` ran unasked and succeeded under the policy that asks for others.
    fn ran_unasked(&self, command: &str) -> bool {
        let mut tried = self.codex.iter().flat_map(|codex| &codex.commands);
        tried.any(|tried| {
            tried.what == command
                && tried.policy == ApprovalPolicy::Untrusted
                && tried.settled == Settlement::RanUnasked
                && tried.exit_status == Some(0)
        })
    }

    /// What the types do not rule out; an error for a template that cannot be read.
    fn problem(&self, harness: Recorded) -> Result<Option<String>, RecordedError> {
        if self.codex.is_some() != (harness == Recorded::Codex) {
            return Ok(Some(
                "the `codex` table belongs to Codex, and only there".to_owned(),
            ));
        }
        if self.project_segment.is_some() != (harness == Recorded::Claude) {
            return Ok(Some(
                "`project_segment` belongs to Claude Code, and only there".to_owned(),
            ));
        }
        for command in self.codex.iter().flat_map(|codex| &codex.known_safe) {
            if !self.ran_unasked(command) {
                return Ok(Some(format!("`{command}` is no known-safe command")));
            }
        }
        // Without one, `Policy::decide` would deny no credential file.
        if self.credential_files.is_empty() {
            return Ok(Some("no credential file is recorded".to_owned()));
        }
        for template in self.output_directories.iter().chain(&self.credential_files) {
            placeholders(template)?;
        }
        let names = self.tools.iter().map(|tool| &tool.name);
        let mut seen = BTreeSet::new();
        for name in names.chain(self.other_tools.iter().map(|tool| &tool.name)) {
            if !seen.insert(name) {
                return Ok(Some(format!("tool `{name}` is named twice")));
            }
        }
        let mut seen = BTreeSet::new();
        for check in &self.checks {
            let id = check.id.as_str();
            if !harness.checks().contains(&id) {
                return Ok(Some(format!("unknown check `{id}`")));
            }
            if !seen.insert(id) {
                return Ok(Some(format!("check `{id}` is there twice")));
            }
            let confirmed = check.outcome == Outcome::Confirmed;
            if confirmed && !check.control_held {
                return Ok(Some(format!(
                    "check `{id}` is confirmed without its control"
                )));
            }
            if !confirmed && check.issue.is_none() {
                return Ok(Some(format!("check `{id}` is open and names no issue")));
            }
        }
        let missing = harness.checks().iter().find(|id| !seen.contains(*id));
        Ok(missing.map(|id| format!("check `{id}` is missing")))
    }
}

/// The directories and the session of one attempt, which the templates are filled from. Each is
/// resolved as every path given to `Policy::decide` is.
#[derive(Clone, Debug)]
pub struct Directories {
    /// `{home}`: the harness's home directory.
    pub home: ResolvedPath,
    /// `{config_dir}`: its configuration directory.
    pub config: ResolvedPath,
    /// `{tmp_dir}`: its temporary directory.
    pub temporary: ResolvedPath,
    /// The working directory, from which `{project}` follows by the recorded rule.
    pub working: ResolvedPath,
    /// `{uid}`: the id of the user the harness runs as.
    pub uid: Option<u32>,
    /// `{session}`: the harness's session id.
    pub session: Option<String>,
}

/// The harness of one attempt, as `Policy::decide` takes it. A template that cannot be filled is
/// an error: a credential file left out would weaken a deny.
pub fn harness_inputs(
    recording: &Recording,
    directories: &Directories,
) -> Result<permissions::Harness, RecordedError> {
    let paths = |templates: &[String]| -> Result<Vec<ResolvedPath>, RecordedError> {
        templates
            .iter()
            .map(|template| {
                let filled = fill(recording, directories, template)?;
                ResolvedPath::parse(&filled)
                    .ok_or_else(|| RecordedError::NotAPath(template.clone()))
            })
            .collect()
    };
    Ok(permissions::Harness {
        tools: recording
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.capability))
            .collect(),
        output_directories: paths(&recording.output_directories)?,
        credential_files: paths(&recording.credential_files)?,
    })
}

/// A part of a template.
enum Part<'a> {
    Text(&'a str),
    Placeholder(&'static str),
}

/// The names a template may hold in braces.
const PLACEHOLDERS: [&str; 6] = ["home", "config_dir", "tmp_dir", "uid", "project", "session"];

/// The parts of `template`.
fn placeholders(template: &str) -> Result<Vec<Part<'_>>, RecordedError> {
    let unknown = || RecordedError::UnknownPlaceholder(template.to_owned());
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some((text, after)) = rest.split_once('{') {
        let (name, after) = after.split_once('}').ok_or_else(unknown)?;
        let known = PLACEHOLDERS.iter().find(|known| **known == name);
        parts.push(Part::Text(text));
        parts.push(Part::Placeholder(known.ok_or_else(unknown)?));
        rest = after;
    }
    parts.push(Part::Text(rest));
    Ok(parts)
}

/// `template` with the values of `directories` in place of its placeholders.
fn fill(
    recording: &Recording,
    directories: &Directories,
    template: &str,
) -> Result<String, RecordedError> {
    let mut filled = String::new();
    for part in placeholders(template)? {
        let placeholder = match part {
            Part::Text(text) => {
                filled.push_str(text);
                continue;
            }
            Part::Placeholder(placeholder) => placeholder,
        };
        let value = match placeholder {
            "home" => Some(directories.home.to_string()),
            "config_dir" => Some(directories.config.to_string()),
            "tmp_dir" => Some(directories.temporary.to_string()),
            "uid" => directories.uid.map(|uid| uid.to_string()),
            "session" => directories.session.clone(),
            _ => project(recording, directories)?,
        };
        filled.push_str(&value.ok_or_else(|| RecordedError::MissingValue {
            template: template.to_owned(),
            placeholder,
        })?);
    }
    Ok(filled)
}

/// The project's directory name; `None` when the recording does not confirm the rule.
fn project(
    recording: &Recording,
    directories: &Directories,
) -> Result<Option<String>, RecordedError> {
    let segment = recording.project_segment.as_ref();
    let Some(segment) = segment.filter(|_| recording.confirmed("project-segment")) else {
        return Ok(None);
    };
    let working = directories.working.to_string();
    let ProjectSegment { rule, longest } = *segment;
    match longest {
        Some(longest) if working.chars().count() > longest => {
            Err(RecordedError::WorkingDirectoryTooLong(longest))
        }
        _ => Ok(Some(rule.apply(&working))),
    }
}
