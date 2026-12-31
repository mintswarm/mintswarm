//! What a project probe finds: a [`ProbeReport`] of failures, which fail its verdict, warnings,
//! which leave the verdict alone, the checks it could not run, and one [`ServesReport`] per
//! tracker. Each entry names its subject, and an entry a read caused carries that read error's
//! class, such as `read_rate_limited` or `read_transport`.
//!
//! A report also keeps the longest wait a rate-limited read of its run asked for, and says
//! whether every failure is transient ([`ProbeReport::all_transient`]), which a timed rerun waits
//! on. Each failure and warning gives a snake-case check name ([`ProbeFailure::check`]) and a
//! one-line subject ([`ProbeFailure::subject`]), which serve's report lines carry.

use std::time::Duration;

use mintswarm_config::{Action, LocationKind};
use mintswarm_domain::ids::{InstallationId, MappingName, RepoKey, TrackerKey};
use mintswarm_domain::project::{AppRole, TrackerRole};
use mintswarm_domain::vcs::BranchName;

/// The result of one probe run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeReport {
    /// One entry per failed check, in the order the probe ran them.
    pub failures: Vec<ProbeFailure>,
    /// What is reported and leaves the verdict alone.
    pub warnings: Vec<ProbeWarning>,
    /// The checks the probe could not run, each with why.
    pub not_run: Vec<NotRun>,
    /// One report per tracker, in the record's order.
    pub serves: Vec<ServesReport>,
    /// The longest wait any rate-limited read of the run asked for, `None` when none asked.
    pub retry_after: Option<Duration>,
}

impl ProbeReport {
    /// Whether the verdict passes: true exactly when there is no failure, whatever the warnings.
    pub fn passed(&self) -> bool {
        self.failures.is_empty()
    }

    /// Whether the run failed only on transient reads: there is at least one failure, and every
    /// failure is transient ([`ProbeFailure::is_transient`]).
    pub fn all_transient(&self) -> bool {
        !self.failures.is_empty() && self.failures.iter().all(ProbeFailure::is_transient)
    }

    /// Keeps `wait` when it is longer than the wait kept so far.
    pub(super) fn note_wait(&mut self, wait: Option<Duration>) {
        self.retry_after = self.retry_after.max(wait);
    }
}

/// Whether a read error's class is one a retry may cure: a rate limit or a transport failure.
fn transient_class(class: &str) -> bool {
    matches!(class, "read_rate_limited" | "read_transport")
}

/// The locations `kinds` name, such as `settings location` or `definitions and settings
/// locations`.
fn locations(kinds: &[LocationKind]) -> String {
    let names: Vec<&str> = kinds
        .iter()
        .map(|kind| match kind {
            LocationKind::Definitions => "definitions",
            LocationKind::Settings => "settings",
        })
        .collect();
    let noun = if names.len() > 1 {
        "locations"
    } else {
        "location"
    };
    format!("{} {noun}", names.join(" and "))
}

/// ` (read_<class>)` for a read error's class, or nothing.
fn class_suffix(class: Option<&str>) -> String {
    class.map_or_else(String::new, |class| format!(" ({class})"))
}

/// A failed check, which fails the probe's verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeFailure {
    /// A repository the record names is not covered by its installation: the installation read
    /// answered none, or another installation, or failed.
    NotCovered {
        /// The repository, `owner/name`.
        repository: String,
        /// The installation the record names for it, `None` when it names none.
        installation: Option<InstallationId>,
        /// The class of the read error that left it uncovered, when one did.
        class: Option<&'static str>,
    },
    /// No App key serve holds reads the installation under the record's id, so its coverage is
    /// not shown.
    NotShownCovered {
        /// The installation.
        installation: InstallationId,
        /// Every repository the record names it for, in the record's order.
        repositories: Vec<String>,
        /// The class of the last read error, when there was one.
        class: Option<&'static str>,
    },
    /// A location's repository could not be read.
    Unreachable {
        /// The locations on the repository and ref.
        kinds: Vec<LocationKind>,
        /// The repository, `owner/name`.
        repository: String,
        /// The read error's class.
        class: &'static str,
    },
    /// A location's ref does not exist on its repository.
    MissingRef {
        /// The locations on the repository and ref.
        kinds: Vec<LocationKind>,
        /// The repository, `owner/name`.
        repository: String,
        /// The ref.
        git_ref: BranchName,
        /// The offer to create the ref as an orphan branch.
        offer: OrphanBranchOffer,
    },
    /// A location's ref could not be read for another reason than its absence.
    HeadNotRead {
        /// The locations on the repository and ref.
        kinds: Vec<LocationKind>,
        /// The repository, `owner/name`.
        repository: String,
        /// The ref.
        git_ref: BranchName,
        /// The read error's class.
        class: &'static str,
    },
    /// A code repository has no `repositories/<repo-key>.yaml` at the definitions location.
    MissingRepositoryFile {
        /// The code repository's key.
        repo_key: RepoKey,
    },
    /// A code repository has no `repository-settings/<repo-key>.yaml` at the settings location.
    MissingRepositorySettings {
        /// The code repository's key.
        repo_key: RepoKey,
    },
    /// A tracker's mapping document is missing at the settings location.
    MissingMapping {
        /// The tracker.
        tracker: TrackerKey,
        /// The mapping it names.
        mapping: MappingName,
    },
    /// A document does not load at its location's head.
    DocumentNotLoaded {
        /// The kind of its location, when the error names one or the document's name gives it.
        location: Option<LocationKind>,
        /// The document, under its location's path.
        document: String,
        /// The loader error's class: `missing_document`, `invalid_config` or `read_<class>`.
        class: &'static str,
    },
    /// Two repository files declare the same component.
    DuplicateComponent {
        /// The component's name.
        component: String,
    },
    /// A tracker cannot serve the role its record gives it.
    TrackerRefused {
        /// The tracker.
        tracker: TrackerKey,
        /// Its record role.
        role: TrackerRole,
        /// The capabilities the role misses, but for an uncovered tracker and an unavailable
        /// mapping, which have their own entries.
        reasons: Vec<MissingCapability>,
    },
}

impl ProbeFailure {
    /// Whether a retry may cure it: its read class is `read_rate_limited` or `read_transport`,
    /// or it is a [`ProbeFailure::TrackerRefused`] whose every reason is a
    /// [`MissingCapability::ReadFailed`] of those classes. Every other failure, such as a
    /// missing ref or a missing document, is permanent.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::NotCovered { class, .. } | Self::NotShownCovered { class, .. } => {
                class.is_some_and(transient_class)
            }
            Self::Unreachable { class, .. }
            | Self::HeadNotRead { class, .. }
            | Self::DocumentNotLoaded { class, .. } => transient_class(class),
            Self::TrackerRefused { reasons, .. } => {
                !reasons.is_empty()
                    && reasons.iter().all(|reason| {
                        matches!(reason, MissingCapability::ReadFailed { class, .. } if transient_class(class))
                    })
            }
            Self::MissingRef { .. }
            | Self::MissingRepositoryFile { .. }
            | Self::MissingRepositorySettings { .. }
            | Self::MissingMapping { .. }
            | Self::DuplicateComponent { .. } => false,
        }
    }

    /// The class of each transient read of the failure, in order: its read class when that is
    /// `read_rate_limited` or `read_transport`, and, for a [`ProbeFailure::TrackerRefused`], the
    /// class of each [`MissingCapability::ReadFailed`] reason of those classes. Empty for every
    /// other failure.
    pub fn transient_reads(&self) -> Vec<&'static str> {
        match self {
            Self::NotCovered { class, .. } | Self::NotShownCovered { class, .. } => class
                .filter(|class| transient_class(class))
                .into_iter()
                .collect(),
            Self::Unreachable { class, .. }
            | Self::HeadNotRead { class, .. }
            | Self::DocumentNotLoaded { class, .. } => Some(*class)
                .filter(|class| transient_class(class))
                .into_iter()
                .collect(),
            Self::TrackerRefused { reasons, .. } => reasons
                .iter()
                .filter_map(|reason| match reason {
                    MissingCapability::ReadFailed { class, .. } if transient_class(class) => {
                        Some(*class)
                    }
                    _ => None,
                })
                .collect(),
            Self::MissingRef { .. }
            | Self::MissingRepositoryFile { .. }
            | Self::MissingRepositorySettings { .. }
            | Self::MissingMapping { .. }
            | Self::DuplicateComponent { .. } => Vec::new(),
        }
    }

    /// The check that failed, one snake-case name per variant, such as `missing_ref`.
    pub fn check(&self) -> &'static str {
        match self {
            Self::NotCovered { .. } => "not_covered",
            Self::NotShownCovered { .. } => "not_shown_covered",
            Self::Unreachable { .. } => "unreachable",
            Self::MissingRef { .. } => "missing_ref",
            Self::HeadNotRead { .. } => "head_not_read",
            Self::MissingRepositoryFile { .. } => "missing_repository_file",
            Self::MissingRepositorySettings { .. } => "missing_repository_settings",
            Self::MissingMapping { .. } => "missing_mapping",
            Self::DocumentNotLoaded { .. } => "document_not_loaded",
            Self::DuplicateComponent { .. } => "duplicate_component",
            Self::TrackerRefused { .. } => "tracker_refused",
        }
    }

    /// What the failure names, on one line, such as `settings location acme/widgets ref
    /// mintswarm-settings (can be created as an orphan branch)`.
    pub fn subject(&self) -> String {
        match self {
            Self::NotCovered {
                repository,
                installation,
                class,
            } => {
                let named = installation.as_ref().map_or_else(
                    || "no installation named".to_owned(),
                    |id| format!("installation {}", id.0),
                );
                format!("{repository}, {named}{}", class_suffix(*class))
            }
            Self::NotShownCovered {
                installation,
                repositories,
                class,
            } => format!(
                "installation {} for {}{}",
                installation.0,
                repositories.join(", "),
                class_suffix(*class)
            ),
            Self::Unreachable {
                kinds,
                repository,
                class,
            } => format!("{} {repository} ({class})", locations(kinds)),
            Self::MissingRef {
                kinds,
                repository,
                git_ref,
                ..
            } => format!(
                "{} {repository} ref {git_ref} (can be created as an orphan branch)",
                locations(kinds)
            ),
            Self::HeadNotRead {
                kinds,
                repository,
                git_ref,
                class,
            } => format!("{} {repository} ref {git_ref} ({class})", locations(kinds)),
            Self::MissingRepositoryFile { repo_key } => {
                format!("definitions location repositories/{repo_key}.yaml")
            }
            Self::MissingRepositorySettings { repo_key } => {
                format!("settings location repository-settings/{repo_key}.yaml")
            }
            Self::MissingMapping { tracker, mapping } => {
                format!("tracker {tracker} mapping {mapping}")
            }
            Self::DocumentNotLoaded {
                location,
                document,
                class,
            } => match location {
                Some(kind) => format!("{} {document} ({class})", locations(&[*kind])),
                None => format!("{document} ({class})"),
            },
            Self::DuplicateComponent { component } => format!("component {component}"),
            Self::TrackerRefused {
                tracker,
                role,
                reasons,
            } => {
                let reasons: Vec<String> = reasons.iter().map(MissingCapability::name).collect();
                format!("tracker {tracker} as {role}: {}", reasons.join(", "))
            }
        }
    }
}

/// The offer a missing location ref carries: the ref can be created as an orphan branch. The
/// probe only offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrphanBranchOffer {
    /// The repository, `owner/name`.
    pub repository: String,
    /// The branch to create.
    pub branch: BranchName,
}

/// What a probe reports that leaves its verdict alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeWarning {
    /// An App role an action names resolves to no installation for a code repository, so the
    /// action trusts no App there.
    UnresolvedRole {
        /// The action.
        action: Action,
        /// The code repository's key.
        repo_key: RepoKey,
        /// The code repository, `owner/name`.
        repository: String,
        /// The role.
        role: AppRole,
    },
    /// In labels mode, labels the mapping names are missing on the tracker, and its installation
    /// can create them.
    LabelsToCreate {
        /// The tracker.
        tracker: TrackerKey,
        /// The missing labels, in the mapping's order.
        labels: Vec<String>,
    },
}

impl ProbeWarning {
    /// The check that warned, one snake-case name per variant, such as `unresolved_role`.
    pub fn check(&self) -> &'static str {
        match self {
            Self::UnresolvedRole { .. } => "unresolved_role",
            Self::LabelsToCreate { .. } => "labels_to_create",
        }
    }

    /// What the warning names, on one line.
    pub fn subject(&self) -> String {
        match self {
            Self::UnresolvedRole {
                action,
                repo_key,
                repository,
                role,
            } => format!(
                "action {} on {repository} ({repo_key}) names role {role}",
                action.as_str()
            ),
            Self::LabelsToCreate { tracker, labels } => {
                format!("tracker {tracker} labels {}", labels.join(", "))
            }
        }
    }
}

/// A check the probe could not run, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotRun {
    /// The check.
    pub check: ProbeCheck,
    /// Why it did not run.
    pub reason: NotRunReason,
}

/// A check of the probe that needs something an earlier check did not give.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeCheck {
    /// The ref check of the locations on one repository and ref.
    LocationRef {
        /// The locations.
        kinds: Vec<LocationKind>,
    },
    /// The presence read of each code repository's repository file.
    RepositoryFiles,
    /// The presence read of each tracker's mapping.
    Mappings,
    /// The full load of the project's documents.
    DocumentLoad,
    /// The check that every code repository has its repository settings document.
    RepositorySettings,
    /// The App-role check of the project's actions.
    AppRoles,
    /// The labels-mode expansion of the components' labels.
    ComponentLabels,
}

/// Why a check did not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotRunReason {
    /// The location's repository is not covered, so nothing could be read with its credential.
    NotCovered,
    /// The head of a location was not found.
    NoHead {
        /// The location.
        location: LocationKind,
    },
    /// The documents did not load.
    DocumentsNotLoaded,
}

/// The roles one tracker can serve, and each capability it misses, with its role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServesReport {
    /// The tracker.
    pub tracker: TrackerKey,
    /// The roles with no missing capability, `tracking` before `source`.
    pub serves: Vec<TrackerRole>,
    /// Every missing capability, with the role it is missing for.
    pub missing: Vec<Missing>,
}

/// A capability a tracker misses for a role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    /// The role.
    pub role: TrackerRole,
    /// What it misses.
    pub capability: MissingCapability,
}

/// Why a tracker cannot serve a role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MissingCapability {
    /// The tracker is not covered, so none of its role reads were made.
    NotCovered,
    /// Its mapping is missing or does not load, so the mapping checks were not made.
    MappingUnavailable,
    /// Its issues cannot be listed.
    IssuesUnreadable {
        /// The HTTP status of the refusal.
        status: u16,
    },
    /// Its repository has issues disabled.
    IssuesDisabled,
    /// Its installation lacks `issues: write`.
    NoIssuesWrite,
    /// Its installation lacks `metadata: read`.
    NoMetadataRead,
    /// Its mapping has no `kinds`.
    NoKinds,
    /// Its mapping has no `state`.
    NoState,
    /// In `issue_types` mode, issue types the mapping names are missing on the account.
    IssueTypesMissing {
        /// The missing types, in the mapping's order.
        names: Vec<String>,
    },
    /// In `issue_types` mode, the tracker's record role is source, whose tokens ask for no more
    /// than `issues: read` and `metadata: read`, so the issue types were not read.
    IssueTypesUnchecked,
    /// In labels mode, labels the mapping names are missing, and its installation cannot create
    /// them.
    LabelsMissing {
        /// The missing labels, in the mapping's order.
        labels: Vec<String>,
    },
    /// A read the check needs failed.
    ReadFailed {
        /// The read.
        read: ProbeRead,
        /// The read error's class.
        class: &'static str,
    },
}

impl MissingCapability {
    /// The capability, on one line: a snake-case name per variant, followed by what it names,
    /// such as `issues_unreadable 403` or `read_failed labels (read_rate_limited)`.
    pub fn name(&self) -> String {
        match self {
            Self::NotCovered => "not_covered".to_owned(),
            Self::MappingUnavailable => "mapping_unavailable".to_owned(),
            Self::IssuesUnreadable { status } => format!("issues_unreadable {status}"),
            Self::IssuesDisabled => "issues_disabled".to_owned(),
            Self::NoIssuesWrite => "no_issues_write".to_owned(),
            Self::NoMetadataRead => "no_metadata_read".to_owned(),
            Self::NoKinds => "no_kinds".to_owned(),
            Self::NoState => "no_state".to_owned(),
            Self::IssueTypesMissing { names } => {
                format!("issue_types_missing {}", names.join(" "))
            }
            Self::IssueTypesUnchecked => "issue_types_unchecked".to_owned(),
            Self::LabelsMissing { labels } => format!("labels_missing {}", labels.join(" ")),
            Self::ReadFailed { read, class } => {
                format!("read_failed {} ({class})", read.as_str())
            }
        }
    }
}

/// A read of the project probe's host beyond the pin host's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProbeRead {
    /// An App's installation on a repository.
    Installation,
    /// A branch head, read with a credential.
    BranchHead,
    /// A repository's facts, such as whether its issues are enabled.
    RepositoryFacts,
    /// Whether a repository's issues can be listed.
    IssuesReadable,
    /// The issue types of a repository's owner.
    IssueTypes,
    /// A repository's labels.
    Labels,
}

impl ProbeRead {
    /// The read's snake-case name, such as `issue_types`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Installation => "installation",
            Self::BranchHead => "branch_head",
            Self::RepositoryFacts => "repository_facts",
            Self::IssuesReadable => "issues_readable",
            Self::IssueTypes => "issue_types",
            Self::Labels => "labels",
        }
    }
}
