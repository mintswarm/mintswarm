//! A pack's own description, `<pack directory>/pack.yaml`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::names::{Ident, Slug};
use super::tenet::{Applies, Line};

/// A parameter's or setting's value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Scalar {
    /// A boolean.
    Bool(bool),
    /// An integer.
    Integer(i64),
    /// A string.
    String(String),
}

/// A parameter's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ParameterType {
    /// A string.
    String,
    /// An integer.
    Integer,
    /// A boolean.
    Boolean,
}

/// A file format a parameter is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FileFormat {
    /// TOML.
    Toml,
    /// YAML.
    Yaml,
    /// JSON.
    Json,
    /// INI.
    Ini,
}

/// A place in the repository that records a parameter's value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeriveSource {
    /// The file, relative to the repository root.
    #[schemars(length(min = 1))]
    pub file: String,
    /// Its format.
    pub format: FileFormat,
    /// The dot-separated key path to the value.
    #[schemars(length(min = 1))]
    pub key: String,
}

/// A choice the repository makes that the pack depends on: formatting, layout, where output
/// goes. Its value comes from the repository's own files whenever they record it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    /// Its name, used as `{{ name }}` in statements, context lines and gate commands.
    pub name: Ident,
    /// Its type.
    #[serde(rename = "type")]
    pub kind: ParameterType,
    /// What it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The values it may take, if limited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub choices: Option<Vec<Scalar>>,
    /// Ordered sources in the repository; the first that exists and has the key gives the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub derive: Option<Vec<DeriveSource>>,
    /// The value when nothing is derived or set; for a tool setting, the tool's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Scalar>,
}

/// How a tool is installed and found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Package {
    /// An npm package.
    Npm(String),
    /// A cargo package.
    Cargo(String),
    /// A rustup toolchain component.
    Rustup(String),
    /// An executable on `PATH`.
    Binary(String),
}

/// One installable tool: its package, companions and the lowest version the pack relies on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Installable {
    /// How it is installed and found.
    pub package: Package,
    /// Companion packages installed alongside it (plugins, presets, report formatters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub with: Option<Vec<Package>>,
    /// The lowest version the pack's tenets rely on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<String>,
}

/// One tool, with its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SingleTool {
    /// Its id, named by gates' `uses`.
    pub id: Slug,
    /// How it is installed and found.
    pub package: Package,
    /// Companion packages installed alongside it (plugins, presets, report formatters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub with: Option<Vec<Package>>,
    /// The lowest version the pack's tenets rely on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<String>,
}

/// A role that interchangeable tools fill. The choice in use is the one whose package the
/// repository depends on or has installed; exactly one must be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleTool {
    /// Its id, named by gates' `uses`.
    pub id: Slug,
    /// The interchangeable tools, by name; at least two.
    #[schemars(length(min = 2))]
    pub choices: BTreeMap<Slug, Installable>,
}

/// A tool the pack's gates need: one tool, or a role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Tool {
    /// One tool.
    Single(SingleTool),
    /// A role.
    Role(RoleTool),
}

impl Tool {
    /// The tool's id.
    pub fn id(&self) -> &Slug {
        match self {
            Tool::Single(tool) => &tool.id,
            Tool::Role(role) => &role.id,
        }
    }
}

/// How a gate reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Output {
    /// SARIF, on stdout or in the gate's `report` file; tenets map to its rule ids.
    Sarif,
    /// Text, read as a whole: tenets map to the gate's result.
    Text,
}

/// A gate's command: one command, or one per choice of the role it uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Run {
    /// One command.
    Command(String),
    /// One command per choice of the role the gate uses.
    PerChoice(BTreeMap<Slug, String>),
}

/// A deterministic command whose output the pack's checks interpret. Exit 0 means clean, 1
/// means findings, anything else means the gate itself failed. Whether it runs is the
/// repository's gate configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    /// Its id, named by tenets' checks.
    pub id: Slug,
    /// The command. May use `{{ parameter }}`, which is replaced by the parameter's value
    /// quoted as one shell word: a repository's choices such as where its build writes output.
    pub run: Run,
    /// How it reports.
    pub output: Output,
    /// Where a sarif gate writes its report, when not to stdout; may use `${TMPDIR}` and
    /// `{{ parameter }}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
    /// The ids of the pack's tools the command runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub uses: Option<Vec<Slug>>,
}

/// A pack's own description, `<pack directory>/pack.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Pack")]
pub struct Pack {
    /// The pack's name, equal to its key in `.mintswarm/tenets.yaml`.
    pub id: Slug,
    /// Its display name.
    #[schemars(length(min = 1))]
    pub name: String,
    /// What it covers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Defaults for every tenet in the pack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies: Option<Applies>,
    /// The repository's choices the pack depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<Parameter>,
    /// Lines rendered once, ahead of the pack's tenets; may use `{{ parameter }}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<Line>,
    /// The tools the pack's gates and tenets need.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    /// The commands the pack's checks interpret.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<Gate>,
}
