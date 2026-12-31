//! Each project's admission settings, read through the keeper App (design 5.3, 6.2, #892 §5).
//! The settings are its trust, with the trusted authors its events' senders are classed by, its
//! [`Kinds`], its de-admission grace, its state, short-title and action settings, which
//! state-sync is built from, the label template and per-name labels of its components
//! ([`ComponentLabels`]), the names of its components, and the two commits they were read at.
//!
//! [`read_admission_settings`] reads all but the names at one commit of the project's settings
//! location, through the settings-only read ([`read_project_settings`]), reading no path outside
//! that location: the labels, authors and trust permission of `trust.yaml` `ingest`, the grace of `settings.yaml`,
//! the kinds, state, short title and component label template and per-name labels of the
//! admission tracker's mapping, the kinds of each tracking tracker's mapping
//! ([`ItemKinds::ByTracker`]), which reconcile classifies an item by, and the actions as
//! [`ProjectActions`], one table per code repository, in which each App role counts only when
//! that repository's account has an installation of the role ([`role_installation`]) and is
//! given as the App slugs the plane's slug-to-role pairs pair it with.
//! [`read_admission_components`] reads the names apart, at one commit of the definitions
//! location, through the definitions-only read ([`read_component_names`]). Both fail with a
//! [`ReadTrustError`], which [`read_error`] classes.
//!
//! [`LocationTrustSource`] does so over any [`PinHost`], on GitHub the keeper's
//! [`GitHubPinHost`](crate::pins::github::GitHubPinHost), which mints a token that reads
//! contents and metadata only for each location's own repository. It reads a location's head
//! as the head of its ref, and adds the logins of the keeper and the bees to the trust it reads
//! ([`Trust::with_own`]).
//!
//! [`trust_loop`] runs for as long as the plane does. It caches the settings by commit: it reads
//! the settings location's head on every check, and reads the settings only when the head is a
//! commit it has not read, so an unchanged head reads no settings file. A check runs at the
//! start, every [`SETTINGS_CHECK`], and whenever the project's [`SettingsMarks`] entry is
//! marked, which a stored push to the settings location's repository and ref does on the
//! instance that received it ([`settings_push`]). On each new settings commit it sets the
//! project's entry in a [`ProjectSenders`] and replaces its entry in a [`ProjectAdmission`]. It
//! reads the component names until they load once, and sets the admission entry once both
//! halves are there. A failed read keeps whatever loaded before. After one it waits
//! [`TRANSIENT_RETRY_MIN`] or the host's longer `retry_after` after a transient error and
//! [`PERMANENT_RETRY`] after any other. Until the trust loads the project's events are classed
//! with the base senders, so one project's failure holds back no other, and until both halves
//! load its admission lookup is [`AdmissionLookup::NotLoaded`]: a project is never judged before
//! its settings load. The lookup also waits on the probe hold: it is
//! [`AdmissionLookup::NotLoaded`] until the project's latest probe verdict, which
//! [`ProjectAdmission`] keeps beside the settings, has passed.
//!
//! [`load_admission`] is the repository-config read the board uses: it reads
//! `.mintswarm/config.yaml` once, at a branch's head, through any [`RepoReads`], and fills every
//! [`AdmissionSettings`] field from that one read, its actions one table for every repository
//! and its one tracker's kinds classifying every item ([`ItemKinds::Shared`]).
//!
//! [`keeper_config`] finds the keeper App's configuration, through [`KEEPER_CONFIG_VAR`] or
//! [`AppConfig::keeper_path`], and refuses the bee's. A location's ref is never assumed to be its
//! repository's default branch, and nothing here is persisted: every instance loads its own.

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use mintswarm_config::{
    Action, ActionTable, ActionTrust, CONFIG_FILE, DEFINITIONS_DIR, Document, DocumentKind,
    LocationReader, MappingDocument, ProjectConfigError, ProjectSettings, RoleActionTable,
    RoleActionTrust, StateSettings, TrackerMapping, Trust, TrustPermission, load_repo_config,
    read_component_names, read_project_settings, role_installation,
};
pub use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::hosting::{Host, RepoReadError, RepoReads};
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::project::{
    AppRole, CodeRepository, Location, ProjectRecord, Tracker, TrackerRole,
};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{AppConfig, ConfigError, Kinds, TokenError, valid_slug};
use mintswarm_proto::watch::v1;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{Normalised, ProjectSenders, chain};
use crate::pins::{HostedLocations, HostedRepo, PinHost};
use crate::probe::{ProbeVerdict, ProbeVerdicts};
use crate::totals::{
    Operational, OperationalClass, OperationalSource, PollResult, PollSource, Polls, itemless,
};
use crate::trust_permissions::{TrackerRoles, TrustRule};

/// The least wait after a transient error: 30 s, or the host's `retry_after` when longer.
pub const TRANSIENT_RETRY_MIN: Duration = Duration::from_secs(30);

/// The wait after a permanent error: 10 minutes.
pub const PERMANENT_RETRY: Duration = Duration::from_secs(600);

/// How often [`trust_loop`] reads the settings location's head when nothing marks it: every
/// 5 minutes, which catches a push delivery this instance missed.
pub const SETTINGS_CHECK: Duration = Duration::from_secs(300);

/// The variable naming the keeper App's configuration file.
pub const KEEPER_CONFIG_VAR: &str = "MSW_KEEPER_CONFIG";

/// The variable naming the bee's (the runner App's) configuration file.
pub const BEE_CONFIG_VAR: &str = "MSW_APP_CONFIG";

/// A project's admission settings: all but the component names read at one settings commit,
/// and the names read at one definitions commit.
#[derive(Debug, Clone, PartialEq)]
pub struct AdmissionSettings {
    /// The labels and authors of the intake trust, with the logins of the Apps mintswarm works
    /// as when a [`LocationTrustSource`] read it.
    pub trust: Trust,
    /// The intake trust's trust permission, which trusts a setter by their permission on the
    /// tracker when the author list is empty.
    pub permission: TrustPermission,
    /// The admission tracker's issue kinds, which classify every item under
    /// [`ItemKinds::Shared`].
    pub kinds: Kinds,
    /// Which kinds classify an item: [`kinds`](Self::kinds) for every item, or those of the
    /// mapping of the item's own tracking tracker.
    pub item_kinds: ItemKinds,
    /// The de-admission grace.
    pub grace: Duration,
    /// The admission tracker's state settings, `None` when its mapping has none.
    pub state: Option<StateSettings>,
    /// Where the short title lives on the tracker, `None` when the mapping has none.
    pub short_title: Option<FieldSource>,
    /// Who is trusted with each decision action on each repository, App roles given as App
    /// slugs.
    pub actions: ProjectActions,
    /// The component labels of the admission tracker's `components` block, its label template
    /// and per-name labels, in either mode; the field-mode default when the block is absent, and
    /// `None` only when the block does not resolve ([`ComponentLabels::from_block`]).
    pub components: Option<ComponentLabels>,
    /// The names of the project's components.
    pub component_names: BTreeSet<String>,
    /// The settings commit every field but the component names was read at, which admission
    /// records in `judged_with`: [`read_admission_settings`]'s.
    pub settings_commit: RevId,
    /// The definitions commit the component names were read at:
    /// [`read_admission_components`]'s.
    pub definitions_commit: RevId,
}

impl AdmissionSettings {
    /// The settings `settings` and `names` give together, each half keeping its commit.
    pub fn of(settings: SettingsAdmission, names: ComponentNames) -> Self {
        Self {
            trust: settings.trust,
            permission: settings.permission,
            kinds: settings.kinds,
            item_kinds: settings.item_kinds,
            grace: settings.grace,
            state: settings.state,
            short_title: settings.short_title,
            actions: settings.actions,
            components: settings.components,
            component_names: names.names,
            settings_commit: settings.commit,
            definitions_commit: names.commit,
        }
    }

    /// The declared components `labels` name, in label order and each once, when the components
    /// are read from labels; none in field mode and when the block does not resolve.
    pub fn components_of(&self, labels: &[String]) -> Vec<String> {
        label_components(self.components.as_ref(), &self.component_names, labels)
    }

    /// The trust rule of these settings, reading setters' permissions through `roles`, if any.
    pub fn rule(&self, roles: Option<TrackerRoles>) -> TrustRule {
        TrustRule::new(self.trust.clone(), self.permission, roles)
    }

    /// The kinds an item of `repository`, `owner/name`, is classified by: [`kinds`](Self::kinds)
    /// under [`ItemKinds::Shared`], and under [`ItemKinds::ByTracker`] those of the GitHub
    /// tracking tracker whose locator is `repository`, compared ignoring ASCII case, or `None`
    /// when no tracking tracker is.
    pub fn kinds_of(&self, repository: &str) -> Option<&Kinds> {
        match &self.item_kinds {
            ItemKinds::Shared => Some(&self.kinds),
            ItemKinds::ByTracker(trackers) => trackers
                .iter()
                .find(|tracker| {
                    tracker.host == Host::Github && tracker.locator.eq_ignore_ascii_case(repository)
                })
                .map(|tracker| &tracker.kinds),
        }
    }
}

/// The components among `names` that `labels` name under `components`, in label order and each
/// once, when the components are read from labels; none in field mode and with no `components`.
/// Admission ([`AdmissionSettings::components_of`]) and the plane's facts share this rule.
pub fn label_components(
    components: Option<&ComponentLabels>,
    names: &BTreeSet<String>,
    labels: &[String],
) -> Vec<String> {
    match components {
        Some(components) if components.reads_labels() => components.names_of(labels, names),
        _ => Vec::new(),
    }
}

/// Which kinds classify a project's items.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum ItemKinds {
    /// [`AdmissionSettings::kinds`] classifies every item: a repository config, which has one
    /// tracker.
    #[default]
    Shared,
    /// Each tracking tracker's mapping classifies the items of that tracker, and an item of no
    /// tracking tracker has no kind: the plane's read of the project's settings.
    ByTracker(Vec<TrackerKinds>),
}

/// The kinds of one tracking tracker's mapping.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackerKinds {
    /// The tracker's host.
    pub host: Host,
    /// The tracker's locator, `owner/name` on GitHub.
    pub locator: String,
    /// The kinds of the tracker's mapping, none mapped when it has none.
    pub kinds: Kinds,
}

/// The admission settings read at one settings commit: every field of [`AdmissionSettings`] but
/// the component names.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsAdmission {
    /// As [`AdmissionSettings::trust`].
    pub trust: Trust,
    /// As [`AdmissionSettings::permission`].
    pub permission: TrustPermission,
    /// As [`AdmissionSettings::kinds`].
    pub kinds: Kinds,
    /// As [`AdmissionSettings::item_kinds`].
    pub item_kinds: ItemKinds,
    /// As [`AdmissionSettings::grace`].
    pub grace: Duration,
    /// As [`AdmissionSettings::state`].
    pub state: Option<StateSettings>,
    /// As [`AdmissionSettings::short_title`].
    pub short_title: Option<FieldSource>,
    /// As [`AdmissionSettings::actions`].
    pub actions: ProjectActions,
    /// As [`AdmissionSettings::components`].
    pub components: Option<ComponentLabels>,
    /// The settings commit read.
    pub commit: RevId,
}

/// A project's decision actions, one [`ActionTable`] of App slugs per repository: who is
/// trusted with each action on the repository a consumer acts on.
///
/// The trust read gives each code repository its own table and every other repository the
/// fallback table; the board's repository-config read gives every repository one table
/// ([`ProjectActions::uniform`]). The default trusts no one with any action on any repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectActions {
    /// The table of a repository no entry of `repositories` names.
    fallback: ActionTable,
    /// Each repository's `owner/name` with its own table, in the order they were given.
    repositories: Vec<(String, ActionTable)>,
}

impl ProjectActions {
    /// The actions that give every repository `table`.
    pub fn uniform(table: ActionTable) -> Self {
        Self {
            fallback: table,
            repositories: Vec::new(),
        }
    }

    /// These actions with `repository`, its `owner/name`, given `table` of its own, in place of
    /// any table it had.
    #[must_use]
    pub fn with_repository(mut self, repository: &str, table: ActionTable) -> Self {
        match self
            .repositories
            .iter_mut()
            .find(|(known, _)| known.eq_ignore_ascii_case(repository))
        {
            Some((_, known)) => *known = table,
            None => self.repositories.push((repository.to_owned(), table)),
        }
        self
    }

    /// The table of `repository`, its `owner/name` in any ASCII case: its own table when it has
    /// one, else the fallback table.
    pub fn for_repository(&self, repository: &str) -> &ActionTable {
        self.repositories
            .iter()
            .find(|(known, _)| known.eq_ignore_ascii_case(repository))
            .map_or(&self.fallback, |(_, table)| table)
    }
}

/// The component names read at one definitions commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentNames {
    /// The names.
    pub names: BTreeSet<String>,
    /// The definitions commit read.
    pub commit: RevId,
}

/// A components block, `tracker.components` of a repository config or `components` of a
/// mapping, as [`ComponentLabels`]; `None` when it does not resolve. The config crate checks the
/// block only for its shape, so the labels are resolved here.
fn labels_of(block: Option<&serde_json::Value>) -> Option<ComponentLabels> {
    ComponentLabels::from_block(block).ok()
}

/// Why [`load_admission`] could not load the admission settings.
#[derive(Debug, thiserror::Error)]
pub enum LoadTrustError {
    /// The work branch's head or the config could not be read.
    #[error(transparent)]
    Read(RepoReadError),
    /// There is no config at the work branch's head.
    #[error("{} is missing at the work branch's head", config_path())]
    Missing,
    /// The config is not UTF-8 text.
    #[error("{} is not UTF-8 text", config_path())]
    NotText,
    /// The config does not parse or is not valid.
    #[error("{path} is not valid: {error}", path = config_path(), error = .0)]
    Config(mintswarm_config::Error),
}

/// The repository config's path, `config.yaml` under the in-tree definitions directory.
fn config_path() -> String {
    format!("{DEFINITIONS_DIR}/{CONFIG_FILE}")
}

/// The repository-config read the board uses: the admission settings `.mintswarm/config.yaml`
/// gives at the head of `work_branch`, read only through [`RepoReads::branch_head`] and one
/// [`RepoReads::read_file`] at that commit, which they record as both their settings and their
/// definitions commit. The repository config has no trust permission, so it is off, and no
/// project record to resolve App roles through, so its `tracker.actions`, which name App slugs,
/// judge every repository ([`ProjectActions::uniform`]).
pub async fn load_admission(
    reads: &impl RepoReads,
    work_branch: &BranchName,
) -> Result<AdmissionSettings, LoadTrustError> {
    let head = reads
        .branch_head(work_branch)
        .await
        .map_err(LoadTrustError::Read)?;
    let path = RepoPath(config_path().into_bytes());
    let bytes = reads
        .read_file(&head, &path)
        .await
        .map_err(LoadTrustError::Read)?
        .ok_or(LoadTrustError::Missing)?;
    let text = String::from_utf8(bytes).map_err(|_| LoadTrustError::NotText)?;
    let config = load_repo_config(&text).map_err(LoadTrustError::Config)?;
    Ok(AdmissionSettings {
        trust: config.trust().clone(),
        permission: TrustPermission::Off,
        kinds: config.kinds().clone(),
        item_kinds: ItemKinds::Shared,
        grace: config.deadmission_grace(),
        state: config.state().cloned(),
        short_title: config.short_title().cloned(),
        actions: ProjectActions::uniform(config.actions().clone()),
        components: labels_of(config.value().pointer("/tracker/components")),
        component_names: config.components().keys().cloned().collect(),
        settings_commit: head.clone(),
        definitions_commit: head,
    })
}

/// Why a read of the settings location or of the definitions location failed.
#[derive(Debug, thiserror::Error)]
pub enum ReadTrustError {
    /// A location's head could not be read.
    #[error("the head of the location could not be read")]
    Head(#[source] RepoReadError),
    /// The settings documents at the settings commit do not read or are refused.
    #[error("the settings at the settings location do not load")]
    Settings(#[source] ProjectConfigError),
    /// The settings commit holds no mapping for the admission tracker.
    #[error("the settings at the settings location hold no mapping for the admission tracker")]
    NoMapping,
    /// The component names at the definitions commit do not read or are refused.
    #[error("the component names at the definitions location do not load")]
    Definitions(#[source] ProjectConfigError),
}

/// The tracker whose mapping admission reads: that of the project's first code repository, by
/// the rule the project config's views follow, a tracker of the repository's host whose locator
/// is the repository, else the decision tracker; the decision tracker for a project with no code
/// repository.
fn admission_tracker(project: &ProjectRecord) -> Option<&Tracker> {
    let decision = || {
        project
            .trackers()
            .iter()
            .find(|tracker| tracker.tracker_key == *project.decision_tracker())
    };
    let Some(repository) = project.repositories().first() else {
        return decision();
    };
    project
        .trackers()
        .iter()
        .find(|tracker| {
            tracker.kind == repository.host
                && tracker.locator.eq_ignore_ascii_case(&repository.repository)
        })
        .or_else(decision)
}

/// `row` with its App roles given as App slugs, for `repository` of `project` when it is a code
/// repository: a role counts only when [`role_installation`] finds an installation of it on
/// `repository`'s account, and is given as every slug `apps` pairs with it, in `apps` order. A
/// role that resolves to nothing, or that no pair names, trusts no App, and with no `repository`
/// no role counts.
fn slug_row(
    row: &RoleActionTrust,
    project: &ProjectRecord,
    repository: Option<&CodeRepository>,
    apps: &[(String, AppRole)],
) -> ActionTrust {
    let resolved = |role: AppRole| {
        repository.is_some_and(|repository| role_installation(project, repository, role).is_some())
    };
    ActionTrust {
        people: row.people,
        apps: apps
            .iter()
            .filter(|(_, role)| row.apps.contains(role) && resolved(*role))
            .map(|(slug, _)| slug.clone())
            .collect(),
        required_checks: row.required_checks.clone(),
    }
}

/// The table of `repository`, or of a repository that is not a code repository when `None`:
/// each action's row from the document it is homed in ([`Action::home`]), `project_rows` for
/// the project's approvals and `repository_rows` for the rest, App roles resolved by
/// [`slug_row`].
fn slug_table(
    project_rows: &RoleActionTable,
    repository_rows: &RoleActionTable,
    project: &ProjectRecord,
    repository: Option<&CodeRepository>,
    apps: &[(String, AppRole)],
) -> ActionTable {
    Action::ALL
        .into_iter()
        .fold(ActionTable::default(), |table, action| {
            let rows = if action.home() == DocumentKind::Settings {
                project_rows
            } else {
                repository_rows
            };
            table.with(
                action,
                slug_row(rows.get(action), project, repository, apps),
            )
        })
}

/// The actions of `settings` as [`ProjectActions`] of App slugs: for each code repository of
/// `project`, a table of the `settings.yaml` rows for the project's approvals and of that
/// repository's settings document for `approve_pr` and `merge`, an absent document trusting no
/// one, with each App role resolved through that repository's installations ([`slug_row`]).
/// Any other repository gets the `settings.yaml` rows, no App, and `approve_pr` and `merge`
/// trusting no one.
fn slug_actions(
    settings: &ProjectSettings,
    project: &ProjectRecord,
    apps: &[(String, AppRole)],
) -> Result<ProjectActions, ProjectConfigError> {
    let project_rows = settings.actions()?;
    let default = RoleActionTable::default();
    let fallback = slug_table(project_rows, &default, project, None, apps);
    project.repositories().iter().try_fold(
        ProjectActions::uniform(fallback),
        |actions, repository| {
            let repository_rows = settings
                .repository_actions(&repository.repo_key)?
                .unwrap_or(&default);
            let table = slug_table(
                project_rows,
                repository_rows,
                project,
                Some(repository),
                apps,
            );
            Ok(actions.with_repository(&repository.repository, table))
        },
    )
}

/// The admission settings but the component names, read at the settings commit `commit` of
/// `project`'s settings location through `reads`, reading no path outside that location, as
/// [`read_project_settings`] reads with the plane's slug-to-role pairs `apps`. They record
/// `commit`.
///
/// The trust is the labels and authors of the intake trust, and the permission its trust
/// permission; the grace is `settings.yaml`'s; the
/// kinds (mapping none, read from issue types, when absent), the state, the short title and the
/// component label template and per-name labels are those of the admission tracker's mapping;
/// the item kinds are [`ItemKinds::ByTracker`], with the kinds of each tracking tracker's mapping, a tracking tracker
/// without a mapping failing as [`ReadTrustError::NoMapping`]; and the actions are one table per
/// code repository, each App role counting only when that repository's account has an
/// installation of it ([`role_installation`]) and given as the App slugs `apps` pairs it with; a
/// role that resolves to nothing trusts no App.
pub async fn read_admission_settings(
    reads: &impl LocationReader,
    project: &ProjectRecord,
    commit: &RevId,
    apps: &[(String, AppRole)],
) -> Result<SettingsAdmission, ReadTrustError> {
    let settings = read_project_settings(reads, project, commit, Some(apps))
        .await
        .map_err(ReadTrustError::Settings)?;
    let mapping = admission_tracker(project)
        .and_then(|tracker| settings.mapping_of(&tracker.tracker_key))
        .ok_or(ReadTrustError::NoMapping)?;
    let typed = typed_mapping(mapping)?;
    let trackers = project
        .trackers()
        .iter()
        .filter(|tracker| tracker.role == TrackerRole::Tracking)
        .map(|tracker| {
            let mapping = settings
                .mapping_of(&tracker.tracker_key)
                .ok_or(ReadTrustError::NoMapping)?;
            Ok(TrackerKinds {
                host: tracker.kind,
                locator: tracker.locator.clone(),
                kinds: mapping_kinds(&typed_mapping(mapping)?),
            })
        })
        .collect::<Result<Vec<_>, ReadTrustError>>()?;
    let intake = settings.intake_trust();
    let trust = Trust {
        labels: intake.labels.clone(),
        authors: intake.authors.clone(),
        own: Vec::new(),
    };
    let actions = slug_actions(&settings, project, apps).map_err(ReadTrustError::Settings)?;
    Ok(SettingsAdmission {
        trust,
        permission: intake.permission,
        kinds: mapping_kinds(&typed),
        item_kinds: ItemKinds::ByTracker(trackers),
        grace: settings.deadmission_grace(),
        state: typed.state().cloned(),
        short_title: typed.short_title().cloned(),
        actions,
        components: labels_of(mapping.typed().components.as_ref()),
        commit: commit.clone(),
    })
}

/// `mapping` typed, or the settings error naming its document.
fn typed_mapping(mapping: &Document<MappingDocument>) -> Result<TrackerMapping, ReadTrustError> {
    TrackerMapping::from_document(mapping.typed()).map_err(|error| {
        ReadTrustError::Settings(ProjectConfigError::Document {
            document: mapping.source().name.clone(),
            error,
        })
    })
}

/// The kinds of `mapping`, none mapped when it has none.
fn mapping_kinds(mapping: &TrackerMapping) -> Kinds {
    mapping
        .kinds()
        .cloned()
        .unwrap_or_else(|| Kinds::issue_types([]))
}

/// The component names at the definitions commit `commit` of `project`'s definitions location,
/// read through `reads` by the definitions-only read [`read_component_names`], reading no path
/// outside that location. They record `commit`.
pub async fn read_admission_components(
    reads: &impl LocationReader,
    project: &ProjectRecord,
    commit: &RevId,
) -> Result<ComponentNames, ReadTrustError> {
    let names = read_component_names(reads, project, commit)
        .await
        .map_err(ReadTrustError::Definitions)?;
    Ok(ComponentNames {
        names: names.into_iter().collect(),
        commit: commit.clone(),
    })
}

/// A failed trust load, classed: a transient one is retried after the larger of its
/// `retry_after` and [`TRANSIENT_RETRY_MIN`], any other after [`PERMANENT_RETRY`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustError {
    /// A rate limit, a transport failure, a token request whose retries ran out, or a 5xx
    /// answer to the token request.
    Transient {
        /// The error's class, one label per variant.
        class: &'static str,
        /// The wait the host asked for, if any.
        retry_after: Option<Duration>,
        /// The error, in our words and its sources'.
        detail: String,
    },
    /// Any other error.
    Permanent {
        /// The error's class, one label per variant.
        class: &'static str,
        /// The error, in our words and its sources'.
        detail: String,
    },
}

impl TrustError {
    /// The error's class: a change of class is reported, a repeat is not.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Transient { class, .. } | Self::Permanent { class, .. } => class,
        }
    }

    /// How long to wait before the next try.
    pub fn wait(&self) -> Duration {
        match self {
            Self::Transient { retry_after, .. } => transient_wait(*retry_after),
            Self::Permanent { .. } => PERMANENT_RETRY,
        }
    }
}

/// The wait after a transient failure: [`TRANSIENT_RETRY_MIN`], or `retry_after` when the host
/// asked for longer. The trust loop and the probe loop both wait it.
pub fn transient_wait(retry_after: Option<Duration>) -> Duration {
    retry_after.map_or(TRANSIENT_RETRY_MIN, |wait| wait.max(TRANSIENT_RETRY_MIN))
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transient { detail, .. } | Self::Permanent { detail, .. } => f.write_str(detail),
        }
    }
}

impl Error for TrustError {}

fn transient(class: &'static str, retry_after: Option<Duration>, error: &dyn Error) -> TrustError {
    TrustError::Transient {
        class,
        retry_after,
        detail: chain(error),
    }
}

fn permanent(class: &'static str, error: &dyn Error) -> TrustError {
    TrustError::Permanent {
        class,
        detail: chain(error),
    }
}

/// A token request's error, classed: [`TokenError::Exhausted`] and a [`TokenError::Status`]
/// that is a server error are transient, every other is permanent.
pub fn token_error(error: &TokenError) -> TrustError {
    match error {
        TokenError::Exhausted(_) => transient("token_exhausted", None, error),
        TokenError::Status { status, .. } if status.is_server_error() => {
            transient("token_server_error", None, error)
        }
        TokenError::Status { .. } => permanent("token_status", error),
        TokenError::NoPermissions => permanent("token_no_permissions", error),
        TokenError::InvalidName { .. } => permanent("token_invalid_name", error),
        TokenError::OutsideLimit { .. } => permanent("token_outside_limit", error),
        TokenError::SourceRead { .. } => permanent("token_source_read", error),
        TokenError::ReadOnly { .. } => permanent("token_read_only", error),
        TokenError::Config(_) => permanent("token_config", error),
        TokenError::KeyStore(_) => permanent("token_key_store", error),
        TokenError::Jwt(_) => permanent("token_jwt", error),
        TokenError::Client => permanent("token_client", error),
        TokenError::Response { .. } => permanent("token_response", error),
    }
}

/// A token error as a read error: [`RepoReadError::Transport`] when [`token_error`] classes it
/// as transient, so it is retried, and [`RepoReadError::Inaccessible`] otherwise.
pub fn token_read_error(error: &TokenError) -> RepoReadError {
    match token_error(error) {
        TrustError::Transient { class, .. } => RepoReadError::Transport(class.to_owned()),
        TrustError::Permanent { .. } => RepoReadError::Inaccessible,
    }
}

/// `read`, the read error under `error`, classed: [`RepoReadError::RateLimited`], with its
/// `retry_after`, and [`RepoReadError::Transport`] are transient, every other is permanent.
fn read_class(read: &RepoReadError, error: &dyn Error) -> TrustError {
    match read {
        RepoReadError::RateLimited { retry_after } => {
            transient("read_rate_limited", *retry_after, error)
        }
        RepoReadError::Transport(_) => transient("read_transport", None, error),
        RepoReadError::Inaccessible => permanent("read_inaccessible", error),
        RepoReadError::InvalidBranch => permanent("read_invalid_branch", error),
        RepoReadError::InvalidPath => permanent("read_invalid_path", error),
        RepoReadError::InvalidRev => permanent("read_invalid_rev", error),
        RepoReadError::TooLarge => permanent("read_too_large", error),
        RepoReadError::NotText => permanent("read_not_text", error),
        RepoReadError::Unexpected => permanent("read_unexpected", error),
        RepoReadError::OutOfRepository => permanent("read_out_of_repository", error),
    }
}

/// A [`load_admission`] error, classed: a read error as [`read_error`] classes one, and every
/// other error permanent.
pub fn load_error(error: &LoadTrustError) -> TrustError {
    match error {
        LoadTrustError::Read(read) => read_class(read, error),
        LoadTrustError::Missing => permanent("config_missing", error),
        LoadTrustError::NotText => permanent("config_not_text", error),
        LoadTrustError::Config(_) => permanent("config_invalid", error),
    }
}

/// A [`ReadTrustError`], classed. A head that could not be read, and a document read that
/// failed, take the class of the read error: [`RepoReadError::RateLimited`], with its
/// `retry_after`, and [`RepoReadError::Transport`] are transient, every other is permanent. A
/// missing document or mapping is `settings_missing` at the settings location and
/// `components_missing` at the definitions location, and any other refusal `settings_invalid`
/// or `components_invalid`; all of them are permanent.
pub fn read_error(error: &ReadTrustError) -> TrustError {
    let refused = |config: &ProjectConfigError, missing: &'static str, invalid| match config {
        ProjectConfigError::Read { error: read, .. } => read_class(read, error),
        ProjectConfigError::Missing { .. } | ProjectConfigError::MissingMapping { .. } => {
            permanent(missing, error)
        }
        _ => permanent(invalid, error),
    };
    match error {
        ReadTrustError::Head(read) => read_class(read, error),
        ReadTrustError::Settings(config) => refused(config, "settings_missing", "settings_invalid"),
        ReadTrustError::NoMapping => permanent("settings_missing", error),
        ReadTrustError::Definitions(config) => {
            refused(config, "components_missing", "components_invalid")
        }
    }
}

/// Where one project's admission settings come from. Each read gives its error classed.
pub trait TrustSource: Send + Sync {
    /// The commit at the head of the settings location.
    fn settings_head(&self) -> impl Future<Output = Result<RevId, TrustError>> + Send;

    /// The admission settings but the component names, read at the settings commit `commit`.
    fn read_settings(
        &self,
        commit: &RevId,
    ) -> impl Future<Output = Result<SettingsAdmission, TrustError>> + Send;

    /// The component names, read at the head of the definitions location, which it resolves
    /// itself.
    fn read_components(&self) -> impl Future<Output = Result<ComponentNames, TrustError>> + Send;
}

/// One project's admission settings, read at its locations over the host `H`.
#[derive(Debug)]
pub struct LocationTrustSource<H> {
    host: Arc<H>,
    project: ProjectRecord,
    apps: Vec<(String, AppRole)>,
    /// The bot logins of the Apps mintswarm works as, the keeper's first: no settings list them.
    own: Vec<Login>,
}

impl<H: PinHost> LocationTrustSource<H> {
    /// The admission settings of `project`, read over `host` with the plane's slug-to-role pairs
    /// `apps`. The trust it reads holds `bot`, the keeper's bot login, and `bees`, the bee's bot
    /// logins, as mintswarm's own.
    pub fn new(
        host: Arc<H>,
        project: ProjectRecord,
        apps: Vec<(String, AppRole)>,
        bot: Login,
        bees: &[Login],
    ) -> Self {
        Self {
            host,
            project,
            apps,
            own: std::iter::once(bot).chain(bees.iter().cloned()).collect(),
        }
    }

    /// The head of `location`'s ref.
    async fn head(&self, location: &Location) -> Result<RevId, TrustError> {
        self.host
            .branch_head(&HostedRepo::of_location(location), &location.git_ref)
            .await
            .map_err(|error| read_error(&ReadTrustError::Head(error)))
    }
}

impl<H: PinHost> TrustSource for LocationTrustSource<H> {
    async fn settings_head(&self) -> Result<RevId, TrustError> {
        self.head(self.project.settings()).await
    }

    async fn read_settings(&self, commit: &RevId) -> Result<SettingsAdmission, TrustError> {
        let reads = HostedLocations::new(&*self.host);
        let mut settings = read_admission_settings(&reads, &self.project, commit, &self.apps)
            .await
            .map_err(|error| read_error(&error))?;
        settings.trust = settings.trust.with_own(self.own.clone());
        Ok(settings)
    }

    async fn read_components(&self) -> Result<ComponentNames, TrustError> {
        let commit = self.head(self.project.definitions()).await?;
        let reads = HostedLocations::new(&*self.host);
        read_admission_components(&reads, &self.project, &commit)
            .await
            .map_err(|error| read_error(&error))
    }
}

/// A project's admission settings as a [`ProjectAdmission`] lookup finds them.
#[derive(Debug, Clone, PartialEq)]
pub enum AdmissionLookup {
    /// The project's settings have not loaded on this instance, its probe has not passed there,
    /// or it is no known project: it is not judged.
    NotLoaded,
    /// The settings the project's trust loop loaded.
    Loaded(Arc<AdmissionSettings>),
}

/// Each project's loaded admission settings, keyed by project, and each project's latest probe
/// verdict ([`ProbeVerdicts`]); shared by the trust loops and the probe loops that set them and
/// whatever judges admission. A clone is a handle on the same tables.
///
/// Unlike [`ProjectSenders`], it has no fallback: a project is [`AdmissionLookup::Loaded`] only
/// when its settings are set and its latest probe verdict is [`ProbeVerdict::Passed`]. A project
/// with no entry, with no verdict yet, or held by a failing probe run is
/// [`AdmissionLookup::NotLoaded`], so every reader of the lookup waits on the probe hold as on
/// settings that have not loaded.
#[derive(Debug, Clone, Default)]
pub struct ProjectAdmission {
    projects: Arc<RwLock<HashMap<ProjectId, Arc<AdmissionSettings>>>>,
    verdicts: ProbeVerdicts,
}

impl ProjectAdmission {
    /// Sets the settings of `project`, replacing any earlier entry.
    pub fn set(&self, project: &ProjectId, settings: AdmissionSettings) {
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.projects
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), Arc::new(settings));
    }

    /// Records `verdict` as the latest probe verdict of `project`.
    pub fn record_verdict(&self, project: &ProjectId, verdict: ProbeVerdict) {
        self.verdicts.record(project, verdict);
    }

    /// A handle on the probe verdicts the lookup reads.
    pub fn verdicts(&self) -> ProbeVerdicts {
        self.verdicts.clone()
    }

    /// The settings of `project`, when they are set and its latest probe verdict passed.
    pub fn get(&self, project: &ProjectId) -> AdmissionLookup {
        if self.verdicts.get(project) != Some(ProbeVerdict::Passed) {
            return AdmissionLookup::NotLoaded;
        }
        self.projects
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project)
            .map_or(AdmissionLookup::NotLoaded, |settings| {
                AdmissionLookup::Loaded(Arc::clone(settings))
            })
    }
}

/// Where one project's settings location is, and what wakes its trust loop.
#[derive(Debug)]
struct SettingsMark {
    host: Host,
    /// The location's repository, in ASCII lower case.
    repository: String,
    git_ref: BranchName,
    wake: Arc<Notify>,
}

/// Each project's settings location and the wake of its trust loop, keyed by project. A clone is
/// a handle on the same table.
#[derive(Debug, Clone, Default)]
pub struct SettingsMarks {
    projects: Arc<RwLock<HashMap<ProjectId, SettingsMark>>>,
}

impl SettingsMarks {
    /// Registers `project`'s settings location, replacing any earlier entry, and gives the wake
    /// its trust loop waits on.
    pub fn register(&self, project: &ProjectRecord) -> Arc<Notify> {
        let location = project.settings();
        let wake = Arc::new(Notify::new());
        let mark = SettingsMark {
            host: location.host,
            repository: location.repository.to_ascii_lowercase(),
            git_ref: location.git_ref.clone(),
            wake: Arc::clone(&wake),
        };
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.projects
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.id().clone(), mark);
        wake
    }

    /// Marks `project` for a re-read when `repository`, a GitHub `owner/name` compared ASCII
    /// case-insensitively, and `branch` are its settings location's repository and ref, and
    /// says whether they were. A mark made while the loop reads is kept for its next wait.
    pub fn pushed(&self, project: &ProjectId, repository: &str, branch: &str) -> bool {
        let projects = self.projects.read().unwrap_or_else(PoisonError::into_inner);
        let Some(mark) = projects.get(project) else {
            return false;
        };
        let matches = mark.host == Host::Github
            && mark.repository == repository.to_ascii_lowercase()
            && mark.git_ref.0 == branch;
        if matches {
            mark.wake.notify_one();
        }
        matches
    }
}

/// The repository and the branch a stored `push` delivery, normalised as `normalised`, moved:
/// its subject's repository and its `ref` detail, the branch name without `refs/heads/`. `None`
/// for any other event, and for a push of a tag or with no repository.
pub fn settings_push(normalised: &Normalised) -> Option<(String, String)> {
    let Some(v1::watch_event::Body::GithubWebhook(webhook)) = &normalised.event.body else {
        return None;
    };
    if webhook.event != "push" {
        return None;
    }
    let repository = normalised.event.subject.as_ref()?.repository.clone();
    if repository.is_empty() {
        return None;
    }
    let branch = webhook.detail.get("ref")?.text.clone();
    Some((repository, branch))
}

/// What [`trust_loop`] reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustReport {
    /// A read failed with a class other than the previous try of the same read's.
    Failing {
        /// The error's class.
        class: &'static str,
        /// The error.
        error: String,
    },
    /// The trust of a new settings commit loaded, naming this many trusted authors.
    Loaded {
        /// How many trusted authors it names.
        authors: usize,
    },
    /// The admission entry was set for the first time: both halves have loaded.
    Ready,
}

/// One read's failures, deduplicated: the class of its last failure, `None` once it succeeds.
#[derive(Debug, Default)]
struct Failures(Option<&'static str>);

impl Failures {
    /// Reports `error` when its class differs from the last failure's.
    fn failed(&mut self, error: &TrustError, report: &mut impl FnMut(TrustReport)) {
        let class = error.class();
        if self.0 != Some(class) {
            report(TrustReport::Failing {
                class,
                error: error.to_string(),
            });
            self.0 = Some(class);
        }
    }
}

/// The settings at the settings location's head, `None` when the head is `held`, the commit
/// read last, so that an unchanged head reads no settings file.
async fn check_settings(
    source: &impl TrustSource,
    held: Option<&RevId>,
) -> Result<Option<SettingsAdmission>, TrustError> {
    let head = source.settings_head().await?;
    if held == Some(&head) {
        return Ok(None);
    }
    source.read_settings(&head).await.map(Some)
}

/// Sleeps until `at`, or forever when it is `None`.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Keeps `project`'s trust and admission settings at the head of its settings location, from
/// `source`, for as long as it runs; it never returns.
///
/// It checks the settings location's head at once, then every [`SETTINGS_CHECK`] and whenever
/// `wake` is notified. A head it has read is served from its cache with no settings read. A new
/// head is read: `project`'s entry in `senders` is set from the new trust, and
/// [`TrustReport::Loaded`] is reported. The component names are read until they load once, on a
/// wait of their own. Once both halves are there `project`'s entry in `admission` is set, and it
/// is replaced on every new settings commit, keeping the names and their commit;
/// [`TrustReport::Ready`] is reported the first time.
///
/// A failed read keeps the senders and the admission entry it found. It reports
/// [`TrustReport::Failing`] only when the error's class differs from that of the same read's
/// previous failure, and that read is tried again after [`TrustError::wait`], or at once when
/// `wake` is notified.
///
/// Each check of the head counts as one poll of the trust loop on `polls`: `changed` when it read
/// a new settings commit, `unchanged` when the head was the one it holds, and `failed` when the
/// check failed, on every try. Each transient failure of the head check or of the component
/// names' read also counts one `retry` under its class and source `trust_loop`, through
/// [`Polls::operational`]; a permanent failure counts none. The loop runs inside the item-less
/// scope of `trust_loop` ([`itemless`]), so a rate-limited request it makes is counted under its
/// resource.
pub async fn trust_loop(
    source: impl TrustSource,
    project: &ProjectId,
    senders: &ProjectSenders,
    admission: &ProjectAdmission,
    wake: &Notify,
    polls: &Polls,
    report: impl FnMut(TrustReport),
) {
    itemless(
        OperationalSource::TrustLoop,
        trust_checks(source, project, senders, admission, wake, polls, report),
    )
    .await;
}

/// Counts one `retry` of the trust loop for `error` when it is transient.
fn count_retry(counts: &Operational, error: &TrustError) {
    if let TrustError::Transient { class, .. } = error {
        counts.retry(
            OperationalSource::TrustLoop,
            OperationalClass::of_read(class),
        );
    }
}

/// The checks of [`trust_loop`], inside its item-less scope.
async fn trust_checks(
    source: impl TrustSource,
    project: &ProjectId,
    senders: &ProjectSenders,
    admission: &ProjectAdmission,
    wake: &Notify,
    polls: &Polls,
    mut report: impl FnMut(TrustReport),
) {
    let counts = polls.operational();
    let mut settings: Option<SettingsAdmission> = None;
    let mut names: Option<ComponentNames> = None;
    let mut settings_failures = Failures::default();
    let mut names_failures = Failures::default();
    let mut check_at = Instant::now();
    let mut names_at = Instant::now();
    let mut ready = false;
    loop {
        let mut changed = false;
        if check_at <= Instant::now() {
            let held = settings.as_ref().map(|settings| &settings.commit);
            let checked = check_settings(&source, held).await;
            polls.record(
                PollSource::TrustLoop,
                match &checked {
                    Ok(Some(_)) => PollResult::Changed,
                    Ok(None) => PollResult::Unchanged,
                    Err(_) => PollResult::Failed,
                },
            );
            match checked {
                Ok(read) => {
                    settings_failures = Failures::default();
                    check_at = Instant::now() + SETTINGS_CHECK;
                    if let Some(read) = read {
                        senders.set(project, &read.trust, read.permission);
                        report(TrustReport::Loaded {
                            authors: read.trust.authors.len(),
                        });
                        settings = Some(read);
                        changed = true;
                    }
                }
                Err(error) => {
                    count_retry(&counts, &error);
                    settings_failures.failed(&error, &mut report);
                    check_at = Instant::now() + error.wait();
                }
            }
        }
        if names.is_none() && names_at <= Instant::now() {
            match source.read_components().await {
                Ok(read) => {
                    names_failures = Failures::default();
                    names = Some(read);
                    changed = true;
                }
                Err(error) => {
                    count_retry(&counts, &error);
                    names_failures.failed(&error, &mut report);
                    names_at = Instant::now() + error.wait();
                }
            }
        }
        if changed && let (Some(settings), Some(names)) = (&settings, &names) {
            admission.set(
                project,
                AdmissionSettings::of(settings.clone(), names.clone()),
            );
            if !ready {
                ready = true;
                report(TrustReport::Ready);
            }
        }
        let names_wait = names.is_none().then_some(names_at);
        tokio::select! {
            () = wake.notified() => check_at = Instant::now(),
            () = tokio::time::sleep_until(check_at) => {}
            () = sleep_until(names_wait) => {}
        }
    }
}

/// Why the keeper App's configuration cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum KeeperConfigError {
    /// The keeper's path is the bee's.
    #[error(
        "the keeper App config {} is the bee's config; set {KEEPER_CONFIG_VAR} to the keeper's",
        path.display()
    )]
    BeePath {
        /// The keeper's path.
        path: PathBuf,
    },
    /// The keeper's config has the bee's slug.
    #[error("the keeper App config {} has the bee's slug {slug}", path.display())]
    BeeSlug {
        /// The keeper's path.
        path: PathBuf,
        /// The slug both have.
        slug: String,
    },
    /// The keeper's config does not load.
    #[error("cannot use the keeper App config {}", path.display())]
    Load {
        /// The keeper's path.
        path: PathBuf,
        /// Why.
        #[source]
        source: ConfigError,
    },
    /// The keeper's slug is empty or holds a character other than an ASCII letter, a digit or
    /// `-`, so its bot login cannot be derived.
    #[error("the keeper App config {} has no usable slug '{slug}'", path.display())]
    Slug {
        /// The keeper's path.
        path: PathBuf,
        /// The slug.
        slug: String,
    },
    /// The keeper's config has the bee's App id or client id.
    #[error("the keeper App config {} has the bee's {what}", path.display())]
    BeeApp {
        /// The keeper's path.
        path: PathBuf,
        /// Which identifier both have: `app id` or `client id`.
        what: &'static str,
    },
}

/// The keeper App's configuration file and its contents.
///
/// The path is [`KEEPER_CONFIG_VAR`]'s value, as `lookup` gives it, when set and not empty, and
/// [`AppConfig::keeper_path`] below `home` otherwise. The checks run in this order, and the
/// first refusal wins:
///
/// 1. [`KeeperConfigError::BeePath`]: the path is the bee's, the same file as
///    [`BEE_CONFIG_VAR`]'s or as [`AppConfig::default_path`] below `home`, compared canonically,
///    or lexically for a path that does not resolve.
/// 2. [`KeeperConfigError::Load`]: the config does not load, a missing file included.
/// 3. [`KeeperConfigError::Slug`]: its slug fails [`valid_slug`].
/// 4. [`KeeperConfigError::BeeSlug`]: a bee config that loads from either bee path has the same
///    slug, compared ASCII case-insensitively.
/// 5. [`KeeperConfigError::BeeApp`]: such a bee config has the same `app_id`, checked first, or
///    the same `client_id`, checked second.
pub fn keeper_config(
    lookup: impl Fn(&str) -> Option<OsString>,
    home: &Path,
) -> Result<(PathBuf, AppConfig), KeeperConfigError> {
    let path = lookup(KEEPER_CONFIG_VAR)
        .filter(|value| !value.is_empty())
        .map_or_else(|| AppConfig::keeper_path(home), PathBuf::from);
    let bee_paths = bee_paths(&lookup, home);
    if bee_paths.iter().any(|bee| same_path(bee, &path)) {
        return Err(KeeperConfigError::BeePath { path });
    }
    let config = match AppConfig::load(&path) {
        Ok(config) => config,
        Err(source) => return Err(KeeperConfigError::Load { path, source }),
    };
    if !valid_slug(&config.slug) {
        let slug = config.slug;
        return Err(KeeperConfigError::Slug { path, slug });
    }
    let bees = load_bees(&bee_paths);
    if bees
        .iter()
        .any(|bee| bee.slug.eq_ignore_ascii_case(&config.slug))
    {
        let slug = config.slug;
        return Err(KeeperConfigError::BeeSlug { path, slug });
    }
    if bees.iter().any(|bee| bee.app_id == config.app_id) {
        let what = "app id";
        return Err(KeeperConfigError::BeeApp { path, what });
    }
    if bees.iter().any(|bee| bee.client_id == config.client_id) {
        let what = "client id";
        return Err(KeeperConfigError::BeeApp { path, what });
    }
    Ok((path, config))
}

/// The paths the bee's (the runner App's) config may be at, in order: [`BEE_CONFIG_VAR`]'s
/// value, as `lookup` gives it, when set and not empty, then [`AppConfig::default_path`] below
/// `home`.
pub fn bee_paths(lookup: impl Fn(&str) -> Option<OsString>, home: &Path) -> Vec<PathBuf> {
    lookup(BEE_CONFIG_VAR)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain([AppConfig::default_path(home)])
        .collect()
}

/// The bee configs that load from [`bee_paths`], in its order; a path whose config does not
/// load, a missing file included, gives none.
pub fn bee_configs(lookup: impl Fn(&str) -> Option<OsString>, home: &Path) -> Vec<AppConfig> {
    load_bees(&bee_paths(lookup, home))
}

/// The configs that load from `paths`, in order.
fn load_bees(paths: &[PathBuf]) -> Vec<AppConfig> {
    paths
        .iter()
        .filter_map(|bee| AppConfig::load(bee).ok())
        .collect()
}

/// Whether `a` and `b` name one file: their canonical paths, or for one that does not resolve,
/// its [`lexical`] path, are equal.
fn same_path(a: &Path, b: &Path) -> bool {
    let canonical = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| lexical(path));
    canonical(a) == canonical(b)
}

/// `path` made absolute against the working directory, with `.` segments dropped and each `..`
/// removing the segment before it, without reading the file system.
fn lexical(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::retry::{Exhausted, Failure};
    use mintswarm_github::{AppConfig, ConfigError, JwtError, KeyStoreError, TokenError};

    use mintswarm_config::{LocationKind, ProjectConfigError};
    use mintswarm_domain::ids::{MappingName, TrackerKey};

    use super::{
        BEE_CONFIG_VAR, KeeperConfigError, LoadTrustError, PERMANENT_RETRY, ReadTrustError,
        TRANSIENT_RETRY_MIN, TrustError, bee_configs, bee_paths, keeper_config, lexical,
        load_error, read_error, same_path, token_error, token_read_error,
    };

    #[test]
    fn a_transient_token_error_is_a_transport_error() {
        let exhausted = TokenError::Exhausted(Exhausted {
            endpoint: "POST /app/installations/1/access_tokens".to_owned(),
            attempts: 3,
            last: Failure::Timeout,
        });
        assert!(matches!(
            token_read_error(&exhausted),
            RepoReadError::Transport(_)
        ));
    }

    #[test]
    fn a_permanent_token_error_is_inaccessible() {
        for error in [
            TokenError::NoPermissions,
            TokenError::Client,
            TokenError::InvalidName {
                what: "owner",
                value: "a b".to_owned(),
            },
        ] {
            assert_eq!(
                token_read_error(&error),
                RepoReadError::Inaccessible,
                "{error:?}"
            );
        }
    }

    fn is_transient(error: &TrustError) -> bool {
        matches!(error, TrustError::Transient { .. })
    }

    #[test]
    fn every_read_error_is_classed() {
        let cases = [
            (
                RepoReadError::RateLimited {
                    retry_after: Some(Duration::from_secs(45)),
                },
                true,
            ),
            (RepoReadError::RateLimited { retry_after: None }, true),
            (RepoReadError::Transport("reset".to_owned()), true),
            (RepoReadError::Inaccessible, false),
            (RepoReadError::InvalidBranch, false),
            (RepoReadError::InvalidPath, false),
            (RepoReadError::InvalidRev, false),
            (RepoReadError::TooLarge, false),
            (RepoReadError::NotText, false),
            (RepoReadError::Unexpected, false),
            (RepoReadError::OutOfRepository, false),
        ];
        let mut classes = Vec::new();
        for (read, transient) in cases {
            let error = load_error(&LoadTrustError::Read(read.clone()));
            assert_eq!(is_transient(&error), transient, "{read:?}");
            classes.push(error.class());
        }
        // Both rate limits share a class; every other variant has its own.
        classes.dedup();
        assert_eq!(classes.len(), 10, "{classes:?}");
    }

    #[test]
    fn a_rate_limit_waits_the_larger_of_its_delay_and_the_floor() {
        let wait = |retry_after| {
            load_error(&LoadTrustError::Read(RepoReadError::RateLimited {
                retry_after,
            }))
            .wait()
        };
        assert_eq!(wait(Some(Duration::from_secs(45))), Duration::from_secs(45));
        assert_eq!(wait(Some(Duration::from_secs(10))), TRANSIENT_RETRY_MIN);
        assert_eq!(wait(None), TRANSIENT_RETRY_MIN);
    }

    #[test]
    fn every_config_error_is_permanent() {
        let invalid = mintswarm_config::load_repo_config("[not a mapping]")
            .expect_err("a sequence is not a config");
        for error in [
            LoadTrustError::Missing,
            LoadTrustError::NotText,
            LoadTrustError::Config(invalid),
        ] {
            let classed = load_error(&error);
            assert!(!is_transient(&classed), "{error:?}");
            assert_eq!(classed.wait(), PERMANENT_RETRY, "{error:?}");
        }
    }

    #[test]
    fn every_settings_read_error_is_classed() {
        let rate_limited = RepoReadError::RateLimited {
            retry_after: Some(Duration::from_secs(45)),
        };
        let read = |kind| ProjectConfigError::Read {
            document: "settings.yaml".to_owned(),
            kind,
            path: "settings.yaml".to_owned(),
            error: rate_limited.clone(),
        };
        let missing = |kind| ProjectConfigError::Missing {
            document: "settings.yaml".to_owned(),
            kind,
            path: "settings.yaml".to_owned(),
        };
        let mapping = ProjectConfigError::MissingMapping {
            tracker: TrackerKey::new("acme--widgets".to_owned()).expect("a tracker key"),
            mapping: MappingName::new("default").expect("a mapping name"),
            path: "mappings/default.yaml".to_owned(),
        };
        let invalid = || ProjectConfigError::UnmappedApp {
            document: "config.yaml".to_owned(),
            slug: "acme-keeper".to_owned(),
        };
        let cases = [
            (
                ReadTrustError::Head(RepoReadError::Transport("reset".to_owned())),
                "read_transport",
                TRANSIENT_RETRY_MIN,
            ),
            (
                ReadTrustError::Head(RepoReadError::Inaccessible),
                "read_inaccessible",
                PERMANENT_RETRY,
            ),
            (
                ReadTrustError::Settings(read(LocationKind::Settings)),
                "read_rate_limited",
                Duration::from_secs(45),
            ),
            (
                ReadTrustError::Settings(missing(LocationKind::Settings)),
                "settings_missing",
                PERMANENT_RETRY,
            ),
            (
                ReadTrustError::Settings(mapping),
                "settings_missing",
                PERMANENT_RETRY,
            ),
            (
                ReadTrustError::NoMapping,
                "settings_missing",
                PERMANENT_RETRY,
            ),
            (
                ReadTrustError::Settings(invalid()),
                "settings_invalid",
                PERMANENT_RETRY,
            ),
            (
                ReadTrustError::Definitions(read(LocationKind::Definitions)),
                "read_rate_limited",
                Duration::from_secs(45),
            ),
            (
                ReadTrustError::Definitions(missing(LocationKind::Definitions)),
                "components_missing",
                PERMANENT_RETRY,
            ),
            (
                ReadTrustError::Definitions(invalid()),
                "components_invalid",
                PERMANENT_RETRY,
            ),
        ];
        for (error, class, wait) in cases {
            let classed = read_error(&error);
            assert_eq!(classed.class(), class, "{error:?}");
            assert_eq!(classed.wait(), wait, "{error:?}");
        }
    }

    #[test]
    fn every_token_error_is_classed() {
        let status = |code: u16| TokenError::Status {
            endpoint: "POST /app/installations/1/access_tokens".to_owned(),
            status: code.try_into().expect("a status code"),
        };
        let cases = [
            (
                TokenError::Exhausted(Exhausted {
                    endpoint: "GET /repos/o/n/installation".to_owned(),
                    attempts: 3,
                    last: Failure::Reset,
                }),
                true,
            ),
            (status(503), true),
            (status(500), true),
            (status(404), false),
            (status(401), false),
            (TokenError::NoPermissions, false),
            (
                TokenError::InvalidName {
                    what: "owner",
                    value: "-o".to_owned(),
                },
                false,
            ),
            (
                TokenError::OutsideLimit {
                    name: "administration".to_owned(),
                },
                false,
            ),
            (
                TokenError::SourceRead {
                    repository: "up/widgets".to_owned(),
                    name: "issues".to_owned(),
                },
                false,
            ),
            (
                TokenError::ReadOnly {
                    name: "issues".to_owned(),
                    reason: "no records",
                },
                false,
            ),
            (TokenError::Config(ConfigError::NoKeyStore), false),
            (TokenError::KeyStore(KeyStoreError::NoHome), false),
            (TokenError::Jwt(JwtError::Key), false),
            (TokenError::Client, false),
            (
                TokenError::Response {
                    endpoint: "GET /repos/o/n/installation".to_owned(),
                    what: "no id",
                },
                false,
            ),
        ];
        for (error, transient) in cases {
            let classed = token_error(&error);
            assert_eq!(is_transient(&classed), transient, "{error:?}");
            let wait = if transient {
                TRANSIENT_RETRY_MIN
            } else {
                PERMANENT_RETRY
            };
            assert_eq!(classed.wait(), wait, "{error:?}");
        }
    }

    #[test]
    fn paths_that_do_not_exist_compare_lexically() {
        let a = Path::new("/nonexistent/mintswarm/./x/../bee-app.json");
        let b = Path::new("/nonexistent/mintswarm/bee-app.json");
        assert_eq!(lexical(a), b);
        assert!(same_path(a, b));
        assert!(!same_path(
            a,
            Path::new("/nonexistent/mintswarm/other.json")
        ));
    }

    #[test]
    fn without_the_variable_the_keeper_path_is_below_home() {
        let home = PathBuf::from("/nonexistent/home");
        let result = keeper_config(|_: &str| None::<OsString>, &home);
        match result {
            Err(KeeperConfigError::Load { path, .. }) => {
                assert_eq!(path, AppConfig::keeper_path(&home));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_empty_variable_counts_as_unset() {
        let home = PathBuf::from("/nonexistent/home");
        let result = keeper_config(|_: &str| Some(OsString::new()), &home);
        assert!(
            matches!(&result, Err(KeeperConfigError::Load { path, .. }) if *path == AppConfig::keeper_path(&home)),
            "{result:?}"
        );
    }

    /// A fresh directory below the system's temporary directory, named for `test`.
    fn scratch(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mintswarm-core-trust-{}-{test}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("cannot create a scratch directory");
        dir
    }

    /// Writes an App config for `slug` at `path`.
    fn put_config(path: &Path, slug: &str) {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("cannot create its dir");
        let config = format!(
            r#"{{"app_id": 1, "slug": "{slug}", "client_id": "Iv23liBee", "keychain_service": "{slug}"}}"#
        );
        std::fs::write(path, config).expect("cannot write the App config");
    }

    #[test]
    fn bee_paths_ignore_an_empty_variable() {
        let home = PathBuf::from("/nonexistent/home");
        assert_eq!(
            bee_paths(|_: &str| Some(OsString::new()), &home),
            vec![AppConfig::default_path(&home)]
        );
        let set =
            |name: &str| (name == BEE_CONFIG_VAR).then(|| OsString::from("/elsewhere/bee.json"));
        assert_eq!(
            bee_paths(set, &home),
            vec![
                PathBuf::from("/elsewhere/bee.json"),
                AppConfig::default_path(&home)
            ]
        );
    }

    #[test]
    fn bee_configs_load_from_either_path() {
        let home = scratch("either");
        put_config(&AppConfig::default_path(&home), "acme-bee");
        let found = bee_configs(|_: &str| None::<OsString>, &home);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].slug, "acme-bee");

        let other = scratch("either-variable");
        let path = other.join("bee.json");
        put_config(&path, "acme-runner");
        let set = |name: &str| (name == BEE_CONFIG_VAR).then(|| path.clone().into_os_string());
        let found = bee_configs(set, &other);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].slug, "acme-runner");
        std::fs::remove_dir_all(&home).expect("cannot remove the scratch directory");
        std::fs::remove_dir_all(&other).expect("cannot remove the scratch directory");
    }

    #[test]
    fn bee_configs_are_empty_when_neither_loads() {
        let home = scratch("neither");
        let set =
            |name: &str| (name == BEE_CONFIG_VAR).then(|| OsString::from("/nonexistent/bee.json"));
        assert!(bee_configs(set, &home).is_empty());
        std::fs::remove_dir_all(&home).expect("cannot remove the scratch directory");
    }
}
