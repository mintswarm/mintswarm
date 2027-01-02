//! Loaders for mintswarm's YAML configuration: the repository config `.mintswarm/config.yaml`,
//! the runner config, the control plane's `mintswarm.yaml` ([`load_plane_config`], with the
//! Apps by role through [`APP_ROLE_SUFFIXES`], the SecretStore settings, and the installation
//! settings, login providers and bootstrap operators, with each App role's webhook receiver path
//! in [`WEBHOOK_ROLES`]), the GitHub App manifests `setup apps` posts, built from one
//! [`AppSpec`] per role ([`manifest`], with the sign-in, keeper and bee specs in [`APP_SPECS`]),
//! the capability probe definitions, the activity rules, which share one schema between the
//! runner's defaults and `metrics.activity` in the repository config, the GitHub host settings
//! both the plane and the runner read ([`GithubSettings`]), and the project setup file
//! ([`load_project_setup`]), the dogfood stand-in for the project record, whose repositories and
//! trackers alone [`read_setup_trackers`] reads for setup's fork onboarding.
//!
//! The project's factory definitions and factory settings, split into the documents of design
//! #892 §5.1 and design #900 §7–§8 ([`DefinitionsDocument`], [`RepositoryDocument`],
//! [`SettingsDocument`], [`MappingDocument`], [`TrustDocument`], [`RepositorySettingsDocument`],
//! [`InstallationDocument`]) with one home per key ([`HOMES`]), are read from the project's two locations by
//! [`load_project_config`], over a [`LocationReader`], and one tracker's mapping alone by
//! [`load_tracker_mapping`]. [`read_project_settings`] is the settings-only read of the settings
//! documents of one settings commit, as a [`ProjectSettings`], and [`read_component_names`] the
//! definitions-only read of the component names at one definitions commit. [`load_formatters`] and [`document_formatters`] are the
//! formatter-only entry points: they read and check `pipeline.gates.format` of its one home
//! document alone. A loaded project config gives each code repository's checked
//! config as a [`RepoView`], and [`TrackerMapping`] types a mapping's sections.
//! [`role_installation`] resolves an App role for a code repository through the project's
//! installation of that role on the repository's account, [`unresolved_roles`] returns each App
//! role a loaded config's actions name that resolves to nothing as an [`UnresolvedRole`], and
//! [`missing_repository_settings`] the code repositories with no repository settings document.
//! [`read_installation`] reads `installation.yaml` only at the config repository's settings
//! location, which [`PlaneConfig::config_settings_location`] gives, with [`installation_path`] as
//! its path.
//!
//! [`read_definitions`] and [`read_packs`] read a definitions directory and a directory of
//! pipeline packs into the pipeline loader's input. [`LoadContextFromConfig`] and
//! [`read_load_context`] build the loader's context from a project config or a settings
//! directory, and [`read_ceiling`] reads the ceiling of a definitions directory for it.
//! [`list_disk`] lists a path on disk with every entry's kind, links and nested repositories
//! included.
//!
//! [`parse_stage_definition`] parses a stage definition, `pipelines/agents/<stage>.md`, into its
//! [`StageFrontmatter`] and its body, and [`stage_capabilities`] gives the agent capabilities
//! each stage declares.
//!
//! [`read_grants`] reads the permission tree of a settings location, and [`project_policy`] builds
//! the permission policy from it, the stage files and the ceiling.
//!
//! YAML is read natively, with the same result as `yq -p=yaml -o=json .` (yq v4.45.1) gives for
//! it, and the repository config is then checked as the dogfood floors check it.

mod activity;
mod app_manifest;
mod app_roles;
mod cla;
mod decision;
mod disk;
mod documents;
mod github;
mod homes;
mod installation;
mod mapping;
mod permission_sources;
mod pipelines;
mod plane;
mod probes;
mod project_config;
mod record;
mod runner;
mod schema;
mod setup;
mod shlex;
mod stage_definition;
mod state;
mod trust;
mod yaml;

use std::fmt;

pub use activity::{ActivityMatch, ActivityRule, load_activity_rules};
pub use app_manifest::{
    APP_SPECS, AppSpec, BEE_SPEC, KEEPER_EVENTS, KEEPER_SPEC, MAX_APP_NAME, MIN_LOOPBACK_PORT,
    SIGN_IN_EVENTS, SIGN_IN_SPEC, check_loopback_manifest, check_manifest, loopback_redirect_port,
    manifest,
};
pub use app_roles::{
    UnresolvedRole, missing_repository_settings, role_installation, unresolved_roles,
};
pub use cla::{Cla, ClaVersion, document_holds_line};
pub use decision::DecisionSettings;
pub use disk::{DiskError, list_disk};
pub use documents::{
    AgentBlock, ArtefactReviewSettings, DefinitionsDocument, DesignSettings, GatesSettings,
    InstallationDocument, LandingSettings, MappingDocument, PlanSettings, RepositoryComponent,
    RepositoryDocument, RepositoryGates, RepositoryPipeline, RepositorySettingsDocument,
    ReviewSettings, SettingsComponent, SettingsContributions, SettingsDocument, SettingsMetrics,
    SettingsPipeline, TrustDocument,
};
pub use github::{DEFAULT_GIT_HOST, DEFAULT_GITHUB_API, DEFAULT_GITHUB_WEB, GithubSettings};
pub use homes::{
    CONFIG_FILE, DEFINITIONS_DIR, DocumentKind, GLOSSARY_FILE, HOMES, Home, HomeError,
    INSTALLATION_FILE, LocationKind, Lookup, RECORD_HOMES, SETUP_FILE, SINGLE_FILES, STAGE_DIR,
    STAGE_FILES, STAGES_FILE, Scope, SplitActions, SplitDocuments, TENETS_FILE, TREE_HOMES,
    TreeHome, UnmappedApp, check_homes, has_home_under, home_of, installation_path, leaf_paths,
    normalise, split,
};
pub use installation::{
    BootstrapOperator, ClaimRule, FORWARDING_INSTRUCTIONS, GitHubAdmission, InstallationContent,
    InstallationSettings, OidcSettings, OwnershipSettings, PROXY_METADATA_PREFIX, ProviderKind,
    ProviderSettings, ProxySettings, SETTINGS_CLIENT_SECRET_PREFIX, StatedRules, TrustedProxy,
    WEBHOOK_PATH, WEBHOOK_ROLES, read_installation, settings_client_secret, webhook_path,
};
pub use mapping::TrackerMapping;
pub use permission_sources::{
    DiskGrantsError, GrantsError, PERMISSION_TREE, project_policy, read_disk_grants, read_grants,
    refused_stage_files,
};
pub use pipelines::{
    LoadContextFromConfig, PipelinesReadError, read_ceiling, read_definitions, read_load_context,
    read_packs,
};
pub use plane::{
    APP_ROLE_SUFFIXES, AppSettings, ApprovalsSettings, DATABASE_PASSWORD_ENV, DATABASE_URL_ENV,
    DEFAULT_ASSIGNMENT_TIMEOUT, DEFAULT_GITHUB_STATUS_ENDPOINT, DEFAULT_GITHUB_STATUS_INTERVAL,
    DEFAULT_PHASE2_GUARD, DEFAULT_PRIORITY_KNEE, DEFAULT_SOURCE_REPOSITORY, DatabaseSettings,
    DevelopmentRunner, FILE_SUFFIX, GithubStatusSettings, Host, KeyEntry, KeySource, LISTEN_ENV,
    MAX_ASSIGNMENT_TIMEOUT, MAX_GITHUB_STATUS_INTERVAL, MAX_PHASE2_GUARD, MAX_PRIORITY_KNEE,
    PlaneConfig, PlaneSourceRepository, PrioritySettings, QueueSettings, SECRET_STORE_KEY_ENV,
    SOURCE_TOKEN_ENV, Secret, SecretStoreSettings, app_name, load_plane_config,
};
pub use probes::{
    DEFAULT_PROBE_TIMEOUT, DetectMethod, ProbeDefinition, ProbeOrigin, load_probe_definition,
    merge_probe_definitions,
};
pub use project_config::{
    Document, DocumentSource, FileEntry, LocationReader, OptionalDocument, Pins, ProjectConfig,
    ProjectConfigError, ProjectSettings, RepoView, SingleFile, document_formatters,
    load_formatters, load_project_config, load_tracker_mapping, read_component_names,
    read_project_settings,
};
pub use record::DEFAULT_MEMORY_BRANCH;
pub use runner::{DEFAULT_WALL_CLOCK, RunnerConfig, Stage, load_runner_config};
pub use schema::{
    ApprovalKnob, Component, Crates, DEFAULT_AFFINITY_GRACE, DEFAULT_DEADMISSION_GRACE,
    DependencyReview, Formatter, GatesSummary, LIB_PACKAGES, Landing, MEMORY_KNOB, MIN_CONFIDENCE,
    MemoryKnob, MemoryMode, Mode, PACKAGES, PlanApproval, RepoConfig, ReviewCaps, ReviewClear,
    RunGate, check_ingest, check_landing, check_plan_approval, check_report, check_review,
    load_repo_config, load_repo_config_with_roles,
};
pub use setup::{SetupTrackers, load_project_setup, read_setup_trackers};
pub use shlex::{SplitError, is_shell_punctuation, shell_words, shlex_split};
pub use stage_definition::{
    StageDefinitionError, StageFileError, StageFrontmatter, Tier, opens_with_frontmatter,
    parse_stage_definition, stage_capabilities, valid_fragment_name,
};
pub use state::{
    AWAITING_APPROVAL, AWAITING_MERGE, BLOCKED, DONE, ESCALATED, IMPLEMENTING, IN_REVIEW, NONE,
    PLAN_APPROVED, PLANNING, QUEUED, REQUIRED_OPTIONS, StateEntry, StateOption, StateSection,
    StateSettings, StatusMode, TrackerField,
};
pub use trust::{
    Acceptance, Action, ActionTable, ActionTrust, Eligibility, IntakeTrust, People,
    RoleActionTable, RoleActionTrust, StartedAt, TextEdit, TextPart, TextStart, Trust,
    TrustPermission,
};
pub use yaml::parse_yaml;

/// Test fixtures this crate owns and exports to other crates' tests, behind the `test-fixtures`
/// feature, so no crate keeps a copy of its own.
#[cfg(feature = "test-fixtures")]
pub mod test_fixtures {
    /// The hand-refreshed snapshot of the repository config `.mintswarm/config.yaml` that
    /// `tests/conformance.rs` describes; it may lag the live config.
    pub const REPO_CONFIG: &str = include_str!("../tests/conformance/repo-config.yaml");
}

/// An error from loading a config, with the key path it concerns.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// The text is not YAML that converts to JSON as yq converts it.
    #[error("{}", Located { path, message })]
    Yaml {
        /// The key path, empty for the document as a whole.
        path: String,
        /// What is wrong.
        message: String,
    },
    /// The document does not follow the config's schema.
    #[error("{}", Located { path, message })]
    Schema {
        /// The key path, empty for the document root.
        path: String,
        /// What is wrong.
        message: String,
    },
}

impl Error {
    /// The key path the error concerns: keys joined by `.`, with `[i]` for sequence items, and
    /// empty for the document root.
    pub fn path(&self) -> &str {
        match self {
            Error::Yaml { path, .. } | Error::Schema { path, .. } => path,
        }
    }

    /// What is wrong, without the path.
    pub fn message(&self) -> &str {
        match self {
            Error::Yaml { message, .. } | Error::Schema { message, .. } => message,
        }
    }

    pub(crate) fn yaml(path: &Path, message: impl Into<String>) -> Self {
        Error::Yaml {
            path: path.to_string(),
            message: message.into(),
        }
    }

    pub(crate) fn schema(path: &Path, message: impl Into<String>) -> Self {
        Error::Schema {
            path: path.to_string(),
            message: message.into(),
        }
    }
}

/// `<path>: <message>`, or the message alone at the document root.
struct Located<'a> {
    path: &'a str,
    message: &'a str,
}

impl fmt::Display for Located<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// One step of a key path.
#[derive(Debug, Clone)]
pub(crate) enum Segment {
    Key(String),
    Index(usize),
}

/// A key path, built while walking a document.
#[derive(Debug, Clone, Default)]
pub(crate) struct Path(Vec<Segment>);

impl Path {
    pub(crate) fn root() -> Self {
        Path(Vec::new())
    }

    pub(crate) fn key(&self, key: &str) -> Self {
        let mut path = self.clone();
        path.0.push(Segment::Key(key.to_owned()));
        path
    }

    pub(crate) fn index(&self, index: usize) -> Self {
        let mut path = self.clone();
        path.0.push(Segment::Index(index));
        path
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (n, segment) in self.0.iter().enumerate() {
            match segment {
                Segment::Key(key) if n == 0 => f.write_str(key)?,
                Segment::Key(key) => write!(f, ".{key}")?,
                Segment::Index(index) => write!(f, "[{index}]")?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Path};

    #[test]
    fn path_joins_keys_and_indices() {
        let path = Path::root()
            .key("pipeline")
            .key("gates")
            .key("run")
            .index(3)
            .key("name");
        assert_eq!(path.to_string(), "pipeline.gates.run[3].name");
        assert_eq!(Path::root().index(0).to_string(), "[0]");
    }

    #[test]
    fn display_is_path_then_message() {
        let error = Error::schema(&Path::root().key("a").key("b"), "unknown key");
        assert_eq!(error.to_string(), "a.b: unknown key");
        assert_eq!(error.path(), "a.b");
        let error = Error::yaml(&Path::root(), "empty input");
        assert_eq!(error.to_string(), "empty input");
        assert_eq!(error.path(), "");
    }
}
