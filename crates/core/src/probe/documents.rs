//! The locations and documents phases of the project probe.
//!
//! - **Location refs.** Each distinct repository and ref of the definitions and settings
//!   locations is checked once, with the location's coverage credential: its repository is read
//!   first, an error there being [`ProbeFailure::Unreachable`], then its head. An inaccessible head
//!   of a readable repository is [`ProbeFailure::MissingRef`], with the offer to create the orphan
//!   branch. A location with no credential gets no ref check. The settings location's branch is
//!   never judged.
//! - **Presence reads.** At the heads found, each code repository's repository file is read
//!   through [`load_formatters`] and each tracker's mapping through [`load_tracker_mapping`],
//!   through the pin host's reads as the plane's pins read them.
//! - **The full load.** One [`load_project_config`] follows. A missing document a presence read
//!   already reported adds nothing, a duplicate component is
//!   [`ProbeFailure::DuplicateComponent`], and every other error
//!   [`ProbeFailure::DocumentNotLoaded`]. A repository file or a mapping whose presence read
//!   failed, and whose document no entry names after the full load, gets its own
//!   [`ProbeFailure::DocumentNotLoaded`], so a broken one is never silent when the full load
//!   stops earlier.
//! - **On a load that passes**, each code repository without its repository settings document
//!   fails, and each App role an action names that resolves to nothing is a warning. On a failed
//!   load, those checks and the components' label expansion are listed as not run.
//!
//! Each loader error notes the wait its rate-limited read asked for in the report
//! ([`PinError::retry_after`]), as the probe's own reads do.

use mintswarm_config::{
    CONFIG_FILE, DocumentKind, LocationKind, MappingDocument, Pins, ProjectConfigError,
    TrackerMapping, load_formatters, load_project_config, load_tracker_mapping,
    missing_repository_settings, unresolved_roles,
};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{MappingName, RevId, TrackerKey};
use mintswarm_domain::project::{AppRole, ProjectRecord};

use super::coverage::{Coverage, Subject};
use super::{
    NotRun, NotRunReason, OrphanBranchOffer, ProbeCheck, ProbeFailure, ProbeReport, ProbeWarning,
    ProjectProbeHost, Reads,
};
use crate::pins::{HostedLocations, HostedRepo, PinError, read_class};

/// The heads the location refs were found at.
#[derive(Debug, Default)]
pub(super) struct Heads {
    /// The definitions location's head, when found.
    pub(super) definitions: Option<RevId>,
    /// The settings location's head, when found.
    pub(super) settings: Option<RevId>,
}

/// What became of a tracker's mapping.
#[derive(Debug)]
pub(super) enum MappingState {
    /// It loaded.
    Loaded {
        /// Its typed sections.
        mapping: Box<TrackerMapping>,
        /// The document, for the sections [`TrackerMapping`] does not type.
        document: Box<MappingDocument>,
    },
    /// It is missing.
    Missing,
    /// It did not load.
    NotLoaded(ProjectConfigError),
    /// It was not read, for want of the settings head.
    Unread,
}

/// What the documents phase gives the trackers phase.
#[derive(Debug, Default)]
pub(super) struct Documents {
    /// Each tracker's mapping, in the record's order.
    pub(super) mappings: Vec<(TrackerKey, MappingState)>,
    /// The components' names, when the full load passed.
    pub(super) components: Option<Vec<String>>,
}

impl Documents {
    /// The mapping of `tracker`.
    pub(super) fn mapping(&self, tracker: &TrackerKey) -> Option<&MappingState> {
        self.mappings
            .iter()
            .find(|(key, _)| key == tracker)
            .map(|(_, state)| state)
    }
}

/// Checks each distinct repository and ref of the two locations, and gives the heads found.
pub(super) async fn location_refs<H: ProjectProbeHost>(
    record: &ProjectRecord,
    reads: &mut Reads<'_, H>,
    coverage: &Coverage,
    report: &mut ProbeReport,
) -> Heads {
    let locations = [
        (LocationKind::Definitions, record.definitions()),
        (LocationKind::Settings, record.settings()),
    ];
    let mut heads = Heads::default();
    let mut checked: Vec<&mintswarm_domain::project::Location> = Vec::new();
    for (kind, location) in locations {
        let same = |other: &&mintswarm_domain::project::Location| {
            other.host == location.host
                && other.repository.eq_ignore_ascii_case(&location.repository)
                && other.git_ref == location.git_ref
        };
        if checked.iter().any(same) {
            continue;
        }
        checked.push(location);
        let kinds: Vec<LocationKind> = locations
            .iter()
            .filter(|(_, other)| same(other))
            .map(|(kind, _)| *kind)
            .collect();
        let Some(covered) = coverage.get(&Subject::Location(kind)) else {
            report.not_run.push(NotRun {
                check: ProbeCheck::LocationRef { kinds },
                reason: NotRunReason::NotCovered,
            });
            continue;
        };
        let repo = HostedRepo::of_location(location);
        if let Err(error) = reads.repository_facts(&repo, &covered.credential).await {
            report.failures.push(ProbeFailure::Unreachable {
                kinds,
                repository: location.repository.clone(),
                class: read_class(&error),
            });
            continue;
        }
        let head = reads
            .branch_head_with(&repo, &location.git_ref, &covered.credential)
            .await;
        match head {
            Ok(head) => {
                for kind in &kinds {
                    match kind {
                        LocationKind::Definitions => heads.definitions = Some(head.clone()),
                        LocationKind::Settings => heads.settings = Some(head.clone()),
                    }
                }
            }
            Err(RepoReadError::Inaccessible) => report.failures.push(ProbeFailure::MissingRef {
                kinds,
                repository: location.repository.clone(),
                git_ref: location.git_ref.clone(),
                offer: OrphanBranchOffer {
                    repository: location.repository.clone(),
                    branch: location.git_ref.clone(),
                },
            }),
            Err(error) => report.failures.push(ProbeFailure::HeadNotRead {
                kinds,
                repository: location.repository.clone(),
                git_ref: location.git_ref.clone(),
                class: read_class(&error),
            }),
        }
    }
    heads
}

/// The name of the mapping document of `mapping`, under the settings location's path.
fn mapping_document(mapping: &MappingName) -> String {
    format!("mappings/{mapping}.yaml")
}

/// The name of the repository file of `repo_key`, under the definitions location's path.
fn repository_document(repo_key: &mintswarm_domain::ids::RepoKey) -> String {
    format!("repositories/{repo_key}.yaml")
}

/// The not-run entries of the checks that need the full load, each for `reason`.
fn after_load(reason: &NotRunReason) -> [NotRun; 3] {
    [
        ProbeCheck::RepositorySettings,
        ProbeCheck::AppRoles,
        ProbeCheck::ComponentLabels,
    ]
    .map(|check| NotRun {
        check,
        reason: reason.clone(),
    })
}

/// Runs the presence reads and the full load at `heads`, through `host`'s pin reads, and the
/// checks of a load that passes.
pub(super) async fn documents<H: ProjectProbeHost>(
    record: &ProjectRecord,
    host: &H,
    heads: &Heads,
    apps: &[(String, AppRole)],
    report: &mut ProbeReport,
) -> Documents {
    let locations = HostedLocations::new(host);
    let mut reported: Vec<String> = Vec::new();
    let mut unloaded_files: Vec<ProjectConfigError> = Vec::new();
    match &heads.definitions {
        Some(head) => {
            for repository in record.repositories() {
                let read = load_formatters(&locations, record, head, &repository.repo_key).await;
                let document = repository_document(&repository.repo_key);
                match read {
                    Err(ProjectConfigError::Missing {
                        document: missing, ..
                    }) if missing == document => {
                        report.failures.push(ProbeFailure::MissingRepositoryFile {
                            repo_key: repository.repo_key.clone(),
                        });
                        reported.push(document);
                    }
                    Err(error) => {
                        report.note_wait(wait_of(&error));
                        unloaded_files.push(error);
                    }
                    Ok(_) => {}
                }
            }
        }
        None => report.not_run.push(NotRun {
            check: ProbeCheck::RepositoryFiles,
            reason: NotRunReason::NoHead {
                location: LocationKind::Definitions,
            },
        }),
    }
    let mut documents = Documents::default();
    let mut missing_mappings: Vec<MappingName> = Vec::new();
    for tracker in record.trackers() {
        let state = match &heads.settings {
            Some(head) => {
                match load_tracker_mapping(&locations, record, &tracker.tracker_key, head).await {
                    Ok(document) => match TrackerMapping::from_document(document.typed()) {
                        Ok(mapping) => MappingState::Loaded {
                            mapping: Box::new(mapping),
                            document: Box::new(document.typed().clone()),
                        },
                        Err(error) => MappingState::NotLoaded(ProjectConfigError::Document {
                            document: mapping_document(&tracker.mapping),
                            error,
                        }),
                    },
                    Err(ProjectConfigError::MissingMapping { mapping, .. }) => {
                        report.failures.push(ProbeFailure::MissingMapping {
                            tracker: tracker.tracker_key.clone(),
                            mapping: mapping.clone(),
                        });
                        missing_mappings.push(mapping);
                        MappingState::Missing
                    }
                    Err(error) => {
                        report.note_wait(wait_of(&error));
                        MappingState::NotLoaded(error)
                    }
                }
            }
            None => MappingState::Unread,
        };
        documents
            .mappings
            .push((tracker.tracker_key.clone(), state));
    }
    if heads.settings.is_none() {
        report.not_run.push(NotRun {
            check: ProbeCheck::Mappings,
            reason: NotRunReason::NoHead {
                location: LocationKind::Settings,
            },
        });
    }
    match (&heads.definitions, &heads.settings) {
        (Some(definitions), Some(settings)) => {
            let pins = Pins {
                definitions: definitions.clone(),
                settings: settings.clone(),
            };
            match load_project_config(&locations, record, &pins, Some(apps)).await {
                Ok(config) => {
                    for repo_key in missing_repository_settings(&config) {
                        report
                            .failures
                            .push(ProbeFailure::MissingRepositorySettings { repo_key });
                    }
                    match unresolved_roles(record, &config) {
                        Ok(unresolved) => {
                            report.warnings.extend(unresolved.into_iter().map(|entry| {
                                let repository = record
                                    .repositories()
                                    .iter()
                                    .find(|repository| repository.repo_key == entry.repo_key)
                                    .map(|repository| repository.repository.clone())
                                    .unwrap_or_default();
                                ProbeWarning::UnresolvedRole {
                                    action: entry.action,
                                    repo_key: entry.repo_key,
                                    repository,
                                    role: entry.role,
                                }
                            }));
                        }
                        Err(error) => report.failures.push(not_loaded(&error)),
                    }
                    let mut components: Vec<String> = Vec::new();
                    for repository in record.repositories() {
                        let Some(view) = config.view(&repository.repo_key) else {
                            continue;
                        };
                        for name in view.config().components().keys() {
                            if !components.contains(name) {
                                components.push(name.clone());
                            }
                        }
                    }
                    documents.components = Some(components);
                }
                Err(error) => {
                    report.note_wait(wait_of(&error));
                    match &error {
                        ProjectConfigError::DuplicateComponent { name, .. } => {
                            report.failures.push(ProbeFailure::DuplicateComponent {
                                component: name.clone(),
                            });
                        }
                        ProjectConfigError::Missing { document, .. }
                            if reported.contains(document) => {}
                        ProjectConfigError::MissingMapping { mapping, .. }
                            if missing_mappings.contains(mapping) => {}
                        _ => report.failures.push(not_loaded(&error)),
                    }
                    report
                        .not_run
                        .extend(after_load(&NotRunReason::DocumentsNotLoaded));
                }
            }
        }
        (definitions, _) => {
            let location = if definitions.is_none() {
                LocationKind::Definitions
            } else {
                LocationKind::Settings
            };
            let reason = NotRunReason::NoHead { location };
            report.not_run.push(NotRun {
                check: ProbeCheck::DocumentLoad,
                reason: reason.clone(),
            });
            report.not_run.extend(after_load(&reason));
        }
    }
    let unloaded_mappings = documents
        .mappings
        .iter()
        .filter_map(|(_, state)| match state {
            MappingState::NotLoaded(error) => Some(error),
            _ => None,
        });
    for error in unloaded_files.iter().chain(unloaded_mappings) {
        let failure = not_loaded(error);
        let ProbeFailure::DocumentNotLoaded { document, .. } = &failure else {
            continue;
        };
        let named = report.failures.iter().any(|reported| {
            matches!(reported, ProbeFailure::DocumentNotLoaded { document: named, .. } if named == document)
        });
        if !named {
            report.failures.push(failure);
        }
    }
    documents
}

/// The wait a loader error's read asked for, when it is a rate limit that asked for one.
fn wait_of(error: &ProjectConfigError) -> Option<std::time::Duration> {
    PinError::Config(error.clone()).retry_after()
}

/// The [`ProbeFailure::DocumentNotLoaded`] of a loader error: the document it names, the kind of
/// location its error or the document's name gives, and the class [`PinError::class`] gives it.
fn not_loaded(error: &ProjectConfigError) -> ProbeFailure {
    let document = match error {
        ProjectConfigError::Read { document, .. }
        | ProjectConfigError::Missing { document, .. }
        | ProjectConfigError::NotPlainFile { document, .. }
        | ProjectConfigError::Document { document, .. }
        | ProjectConfigError::Misplaced { document, .. }
        | ProjectConfigError::InRecord { document, .. }
        | ProjectConfigError::UnknownComponent { document, .. }
        | ProjectConfigError::UnmappedApp { document, .. } => document.clone(),
        ProjectConfigError::MissingMapping { mapping, .. } => mapping_document(mapping),
        ProjectConfigError::DuplicateComponent { second, .. } => second.clone(),
        ProjectConfigError::TransitionalShape { .. } => CONFIG_FILE.to_owned(),
        ProjectConfigError::UnknownTracker { .. } => String::new(),
    };
    let location = match error {
        ProjectConfigError::Read { kind, .. }
        | ProjectConfigError::Missing { kind, .. }
        | ProjectConfigError::NotPlainFile { kind, .. }
        | ProjectConfigError::TransitionalShape { kind, .. } => Some(*kind),
        ProjectConfigError::MissingMapping { .. } | ProjectConfigError::UnmappedApp { .. } => {
            Some(LocationKind::Settings)
        }
        _ => location_of(&document),
    };
    ProbeFailure::DocumentNotLoaded {
        location,
        document,
        class: PinError::Config(error.clone()).class(),
    }
}

/// The kind of location of the [`DocumentKind`] whose template matches `document`, such as the
/// settings for `mappings/default.yaml`.
fn location_of(document: &str) -> Option<LocationKind> {
    DocumentKind::ALL
        .into_iter()
        .find(|kind| matches_template(kind.template(), document))
        .map(DocumentKind::location_kind)
}

/// Whether `name` is a document `template` describes, the text between `<` and `>` standing for
/// a non-empty key or name.
fn matches_template(template: &str, name: &str) -> bool {
    match template.split_once('<') {
        Some((prefix, rest)) => {
            let suffix = rest.split_once('>').map_or("", |(_, suffix)| suffix);
            name.len() > prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        }
        None => template == name,
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_config::LocationKind;

    use super::location_of;

    #[test]
    fn a_document_name_gives_its_location() {
        assert_eq!(
            location_of("mappings/default.yaml"),
            Some(LocationKind::Settings)
        );
        assert_eq!(
            location_of("repositories/acme--widgets.yaml"),
            Some(LocationKind::Definitions)
        );
        assert_eq!(
            location_of("repository-settings/acme--widgets.yaml"),
            Some(LocationKind::Settings)
        );
        assert_eq!(
            location_of("definitions.yaml"),
            Some(LocationKind::Definitions)
        );
        assert_eq!(location_of("repositories/.yaml"), None);
        assert_eq!(location_of("other.yaml"), None);
    }
}
