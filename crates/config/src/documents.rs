//! The typed documents of design #892 §5.1 and design #900 §7–§8, one per YAML document:
//! [`DefinitionsDocument`], [`RepositoryDocument`], [`SettingsDocument`], [`MappingDocument`],
//! [`TrustDocument`] and [`RepositorySettingsDocument`], and [`InstallationDocument`], which is
//! read only at the config repository's settings location.
//!
//! Each refuses unknown keys at every level down to the home leaves of [`HOMES`](crate::HOMES),
//! and derives its JSON Schema. A home leaf is a string, a string list, the tenet settings or a
//! JSON value whose inner keys the repository config's checks (`schema.rs`) keep checking, so no
//! leaf type is stricter than those checks. `tests/homes.rs` holds the fields to the home table.

use std::collections::BTreeMap;

use mintswarm_domain::tenets::Settings;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `definitions.yaml`: the project's factory definitions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DefinitionsDocument {
    /// The tenet settings: the repository's own conventions and the imported packs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenets: Option<Settings>,
}

/// `repositories/<repo-key>.yaml`: one code repository's factory definitions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryDocument {
    /// The components the repository declares, by name; a name is unique in the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<BTreeMap<String, RepositoryComponent>>,
    /// The paths any component may touch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<Vec<String>>,
    /// The repository's pipeline definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<RepositoryPipeline>,
}

/// A component as its repository file declares it; every key is optional, so an empty entry
/// declares the name alone.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryComponent {
    /// What the component holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The path globs of the component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
    /// The component's system profile, which tenets' `applies.system` matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Value>,
    /// The component's domain profile, which tenets' `applies.domain` matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<Value>,
}

/// `pipeline` in a repository file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryPipeline {
    /// The path globs whose lines are not production lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub non_production: Option<Vec<String>>,
    /// The folders that hold experimental code, which production code never depends on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental_folders: Option<Vec<String>>,
    /// The repository's gate definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gates: Option<RepositoryGates>,
}

/// `pipeline.gates` in a repository file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryGates {
    /// What tests the repository has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<String>,
    /// The gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<Value>,
    /// The path globs whose change runs every gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_all: Option<Vec<String>>,
    /// The build inputs Cargo cannot see, by crate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crate_inputs: Option<Value>,
    /// The probe commands whose output enters every gate key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain: Option<Vec<String>>,
    /// The formatters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Value>,
}

/// `settings.yaml`: the project's factory settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsDocument {
    /// The settings of components the repository files declare, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<BTreeMap<String, SettingsComponent>>,
    /// The pipeline settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipeline: Option<SettingsPipeline>,
    /// Who may take each project action: `approve_plan`, `approve_design` and
    /// `approve_decomposition`, with App roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Value>,
    /// The metrics settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<SettingsMetrics>,
    /// The settings for outside contributions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contributions: Option<SettingsContributions>,
    /// The approval knobs, each a mode and a threshold that `check_verdict` call sites name by
    /// `$setting.approval.<knob>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Value>,
}

/// A component's settings, keyed by the name its repository file declares.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsComponent {
    /// The reviewers of a PR that touches the component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
}

/// `pipeline` in `settings.yaml`: the shared settings and one optional block per stage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsPipeline {
    /// The default agent choice of every stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// The lowest severity of finding that must be cleared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear: Option<String>,
    /// The default reviewers of a PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewers: Option<Vec<String>>,
    /// The retry settings of jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<Value>,
    /// The de-admission grace, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadmission_grace_seconds: Option<Value>,
    /// How long a bound job waits for its run's home runner, a duration such as `15m`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affinity_grace: Option<Value>,
    /// The analyse stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analyse: Option<AgentBlock>,
    /// The design stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<DesignSettings>,
    /// The design review stage.
    #[serde(
        default,
        rename = "design-review",
        skip_serializing_if = "Option::is_none"
    )]
    pub design_review: Option<ArtefactReviewSettings>,
    /// The decompose stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decompose: Option<AgentBlock>,
    /// The decomposition review stage.
    #[serde(
        default,
        rename = "decomposition-review",
        skip_serializing_if = "Option::is_none"
    )]
    pub decomposition_review: Option<ArtefactReviewSettings>,
    /// The plan stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanSettings>,
    /// The plan review stage.
    #[serde(
        default,
        rename = "plan-review",
        skip_serializing_if = "Option::is_none"
    )]
    pub plan_review: Option<ArtefactReviewSettings>,
    /// The assess stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assess: Option<AgentBlock>,
    /// The implement stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implement: Option<AgentBlock>,
    /// The address stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<AgentBlock>,
    /// The gates stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gates: Option<GatesSettings>,
    /// The merge triage stage.
    #[serde(
        default,
        rename = "merge-triage",
        skip_serializing_if = "Option::is_none"
    )]
    pub merge_triage: Option<AgentBlock>,
    /// The review stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewSettings>,
    /// The landing stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landing: Option<LandingSettings>,
}

/// A stage block that holds only the stage's agent choice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentBlock {
    /// The stage's agent choice, falling back key by key to `pipeline.agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
}

/// `pipeline.design` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DesignSettings {
    /// The stage's agent choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// Where design documents live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
}

/// `pipeline.plan` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanSettings {
    /// The stage's agent choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// The plan approval mode and lowest confidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Value>,
}

/// `pipeline.gates` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GatesSettings {
    /// The stage's agent choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// Whether an agent summarises the gate results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    /// The gate report formats and converters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Value>,
}

/// `pipeline.design-review`, `pipeline.decomposition-review` and `pipeline.plan-review` in
/// `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ArtefactReviewSettings {
    /// The stage's agent choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// The review cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<Value>,
}

/// `pipeline.review` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewSettings {
    /// The stage's agent choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// The review cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<Value>,
    /// How new or upgraded packages are reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependencies: Option<Value>,
}

/// `pipeline.landing` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LandingSettings {
    /// The stage's agent choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Value>,
    /// The landing mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<Value>,
    /// The footprint check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footprint: Option<Value>,
    /// The lowest confidence a judged landing accepts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<Value>,
    /// The landing judgement's hard triggers the keeper's judged landing waives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waived_hard_triggers: Option<Value>,
    /// The globs over the files the judged approval paths run or trust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_paths: Option<Value>,
}

/// `metrics` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsMetrics {
    /// The activity rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<Value>,
}

/// `contributions` in `settings.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsContributions {
    /// The contributor licence agreement: its document, versions and exempt identities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cla: Option<Value>,
}

/// `mappings/<mapping-name>.yaml`: one tracker mapping, a factory setting each tracker names by
/// its mapping name, so the trackers that name one share it. Its sections sit at its root and are
/// all optional, so an empty document maps nothing. The tracker's kind is in the project record,
/// intake trust is in `trust.yaml`, and the actions are in `settings.yaml` and the repository
/// settings documents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MappingDocument {
    /// How an issue's kind is read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Value>,
    /// How an issue's components are read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub components: Option<Value>,
    /// Where an issue's lifecycle state is kept, and the option name and status of each state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<Value>,
    /// Where the plan assessment's band is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_verdict: Option<Value>,
    /// Where the decomposition assessment's band is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decomp_verdict: Option<Value>,
    /// Where an item's short title is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_title: Option<Value>,
    /// Where a Decision issue's state is kept, and the decision states.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Value>,
    /// The field mappings per role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Value>,
}

/// `installation.yaml`: the installation-wide settings, read only at the config repository's
/// settings location.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstallationDocument {
    /// Further login providers by id, each with its kind, admission rule and session limits, in
    /// the grammar of `providers` in `mintswarm.yaml`, except that an oidc entry's
    /// `client_secret` must name an entry under
    /// [`SETTINGS_CLIENT_SECRET_PREFIX`](crate::SETTINGS_CLIENT_SECRET_PREFIX) and a proxy entry
    /// is refused: only `mintswarm.yaml` defines a proxy provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<BTreeMap<String, Value>>,
}

/// `trust.yaml`: the project's intake trust, a factory setting that only the maintainers own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrustDocument {
    /// Which issues are trusted for intake: the trusted labels, and who may set them, by the
    /// permission rule or the author list that replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingest: Option<Value>,
}

/// `repository-settings/<repo-key>.yaml`: one code repository's factory settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositorySettingsDocument {
    /// Who may take each action on the repository: `approve_pr` and `merge`, with App roles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Value>,
}
