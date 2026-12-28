//! The Claude Code versions the adapter was validated against, and the flag spellings each
//! records, from `crates/runner/tests/harness/claude/versions.toml`, which `record.sh` writes.
//!
//! The file is compiled in. [`Pins::get`] parses it once; a key the adapter does not use is
//! ignored, so a new recording's additions never break the parse.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use rustix::process::Signal;
use serde::Deserialize;

/// The validated versions, as `record.sh` writes them.
const VERSIONS: &str = include_str!("../../../tests/harness/claude/versions.toml");

/// The parsed [`VERSIONS`].
static PINS: LazyLock<Pins> =
    LazyLock::new(|| Pins::parse(VERSIONS).expect("a test reads the committed file"));

/// The validated versions, each with its flag spellings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pins {
    entries: BTreeMap<String, Pin>,
}

/// What one validated version records of the flags the launch uses, each flag as its words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    /// Headless stream-json output, such as `-p --output-format stream-json --verbose`.
    pub stream_json: Vec<String>,
    /// The flag that appends to the system prompt.
    pub append_system_prompt: Vec<String>,
    /// The model flag.
    pub model: Vec<String>,
    /// The effort flag, `None` when the version does not support effort.
    pub effort: Option<Vec<String>>,
    /// The turn limit flag.
    pub max_turns: Vec<String>,
    /// The flag that resumes a session.
    pub resume: Vec<String>,
    /// The flag that names the tools offered.
    pub restrict_tools: Vec<String>,
    /// The permission mode flag.
    pub permission_mode: Vec<String>,
    /// The permission mode the launch passes.
    pub permission_value: String,
    /// The flag that keeps plugins apart, such as `--safe-mode`.
    pub isolation_plugins: Vec<String>,
    /// The flags that keep MCP servers apart, the last of them followed by the MCP file.
    pub isolation_mcp: Vec<String>,
    /// The signal that interrupts a session.
    pub interrupt: Signal,
}

impl Pins {
    /// The committed pins, parsed once.
    pub fn get() -> &'static Pins {
        &PINS
    }

    /// Whether `version` is a validated version.
    pub fn is_validated(&self, version: &str) -> bool {
        self.entries.contains_key(version)
    }

    /// The pin of `version`, if it is validated.
    pub fn pin(&self, version: &str) -> Option<&Pin> {
        self.entries.get(version)
    }

    /// The pin of the highest validated version, by numeric dotted order.
    pub fn newest(&self) -> &Pin {
        self.entries
            .iter()
            .max_by(|(a, _), (b, _)| dotted(a).cmp(&dotted(b)))
            .map(|(_, pin)| pin)
            .expect("parse refuses a file without versions")
    }

    /// Parses `text`, a `versions.toml`.
    pub fn parse(text: &str) -> Result<Pins, String> {
        let file: File = toml::from_str(text).map_err(|error| error.to_string())?;
        let mut entries = BTreeMap::new();
        for (version, entry) in file.claude {
            let pin = entry
                .into_pin()
                .map_err(|error| format!("{version}: {error}"))?;
            entries.insert(version, pin);
        }
        if entries.is_empty() {
            return Err("no validated version".to_owned());
        }
        Ok(Pins { entries })
    }
}

/// The numeric parts of a dotted version; a part that is not a number counts as 0.
fn dotted(version: &str) -> Vec<u64> {
    version
        .split('.')
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

/// The words of a flag.
fn words(flag: &str) -> Vec<String> {
    flag.split_whitespace().map(str::to_owned).collect()
}

/// The signal named `name`, such as `SIGINT`.
fn signal(name: &str) -> Result<Signal, String> {
    Ok(match name {
        "SIGINT" => Signal::INT,
        "SIGTERM" => Signal::TERM,
        "SIGHUP" => Signal::HUP,
        "SIGQUIT" => Signal::QUIT,
        "SIGKILL" => Signal::KILL,
        other => return Err(format!("unknown interrupt signal `{other}`")),
    })
}

/// The file: its `claude` table, by version.
#[derive(Deserialize)]
struct File {
    claude: BTreeMap<String, Entry>,
}

/// One version's entry, of the keys the adapter uses.
#[derive(Deserialize)]
struct Entry {
    stream_json: Requirement,
    append_system_prompt: Requirement,
    model: Requirement,
    effort: Effort,
    max_turns: Requirement,
    resume: Requirement,
    restrict_tools: Requirement,
    permission_mode: PermissionMode,
    isolation_plugins: Requirement,
    isolation_mcp: Requirement,
    interrupt: Interrupt,
}

impl Entry {
    fn into_pin(self) -> Result<Pin, String> {
        Ok(Pin {
            stream_json: words(&self.stream_json.flag),
            append_system_prompt: words(&self.append_system_prompt.flag),
            model: words(&self.model.flag),
            effort: match self.effort {
                Effort::Flag(requirement) => Some(words(&requirement.flag)),
                Effort::Unsupported(_) => None,
            },
            max_turns: words(&self.max_turns.flag),
            resume: words(&self.resume.flag),
            restrict_tools: words(&self.restrict_tools.flag),
            permission_mode: words(&self.permission_mode.flag),
            permission_value: self.permission_mode.value,
            isolation_plugins: words(&self.isolation_plugins.flag),
            isolation_mcp: words(&self.isolation_mcp.flag)
                .into_iter()
                .filter(|word| word.starts_with("--"))
                .collect(),
            interrupt: signal(&self.interrupt.signal)?,
        })
    }
}

/// A requirement, of its keys the flag.
#[derive(Deserialize)]
struct Requirement {
    flag: String,
}

/// The effort requirement, or the word that says the version has none.
#[derive(Deserialize)]
#[serde(untagged)]
enum Effort {
    Flag(Requirement),
    Unsupported(#[expect(dead_code, reason = "only which variant matched is read")] String),
}

/// The permission mode flag and the mode passed.
#[derive(Deserialize)]
struct PermissionMode {
    flag: String,
    value: String,
}

/// The interrupt, of its keys the signal.
#[derive(Deserialize)]
struct Interrupt {
    signal: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_committed_file_parses_and_validates_2_1_330() {
        let pins = Pins::parse(VERSIONS).unwrap();
        assert!(pins.is_validated("2.1.330"));
        assert!(!pins.is_validated("9.9.9"));
        let pin = pins.pin("2.1.330").unwrap();
        assert_eq!(
            pin.stream_json,
            ["-p", "--output-format", "stream-json", "--verbose"]
        );
        assert_eq!(pin.isolation_plugins, ["--safe-mode"]);
        assert_eq!(pin.isolation_mcp, ["--strict-mcp-config", "--mcp-config"]);
        assert_eq!(pin.permission_mode, ["--permission-mode"]);
        assert_eq!(pin.permission_value, "default");
        assert_eq!(pin.interrupt, Signal::INT);
        assert_eq!(Pins::get(), &pins);
    }

    #[test]
    fn newest_orders_versions_by_number() {
        let entry = |version: &str, resume: &str| {
            VERSIONS
                .split_once("[claude.\"2.1.330\"]")
                .map(|(_, rest)| format!("[claude.\"{version}\"]{rest}"))
                .unwrap()
                .replace("flag = \"--resume\"", &format!("flag = \"{resume}\""))
        };
        let text = format!(
            "{}\n{}",
            entry("2.1.99", "--old"),
            entry("2.1.100", "--new")
        );
        let pins = Pins::parse(&text).unwrap();
        assert_eq!(pins.newest().resume, ["--new"]);
    }

    #[test]
    fn an_unknown_signal_is_refused() {
        let text = VERSIONS.replace("signal = \"SIGINT\"", "signal = \"SIGFOO\"");
        assert!(Pins::parse(&text).is_err());
    }
}
