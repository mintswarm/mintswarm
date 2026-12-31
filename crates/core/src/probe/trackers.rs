//! The trackers phase of the project probe, and its serves reports (design #900 §10).
//!
//! Each tracker is checked for both roles with its coverage credential:
//!
//! - **source:** its issues can be listed;
//! - **tracking, from the host:** its repository has issues enabled, and its installation holds
//!   `issues: write` and `metadata: read`;
//! - **tracking, from the mapping:** it has `kinds` and `state`; in `issue_types` mode every type
//!   the kinds name exists on the account, which is not read for a tracker whose record role is
//!   source, its tokens asking for no more than issues and metadata read
//!   ([`MissingCapability::IssueTypesUnchecked`]); in labels mode every label a section names
//!   exists, a missing one being a warning when the installation can create it, and a missing
//!   capability when it cannot. The sections are the kinds, the components over the project's
//!   components, the state over its options, the two verdicts over the five bands of
//!   [`BANDS`], and each field role over its options; `short_title` names no fixed label and is
//!   left out.
//!
//! An uncovered tracker gets [`MissingCapability::NotCovered`] for both roles, a source tracker
//! read with its target's credential gets it for tracking only, having no installation of its
//! own, and a tracker whose mapping is missing or does not load
//! [`MissingCapability::MappingUnavailable`] for tracking; each case but the source tracker's
//! already has its own failure entry, and that one is no failure of its record role. A tracker whose record role misses
//! any other capability is refused with those reasons.

use mintswarm_config::{MappingDocument, TrackerMapping};
use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::field::{FieldSource, LabelPattern};
use mintswarm_domain::project::{ProjectRecord, Tracker, TrackerRole};
use mintswarm_domain::role::{PriorityRole, Role, SizeRole};
use mintswarm_domain::tracker::{IssueType, KindSource};
use mintswarm_github::IssuesReadable;
use mintswarm_rules::plan_decision::envelope::BANDS;

use super::coverage::{Coverage, Covered, Subject};
use super::documents::{Documents, MappingState};
use super::{
    Missing, MissingCapability, ProbeFailure, ProbeRead, ProbeReport, ProbeWarning,
    ProjectProbeHost, Reads, ServesReport,
};
use crate::pins::{HostedRepo, read_class};

/// Checks every tracker of `record`, adding its serves report, and a refusal when its record
/// role misses a capability, to `report`.
pub(super) async fn trackers<H: ProjectProbeHost>(
    record: &ProjectRecord,
    reads: &mut Reads<'_, H>,
    coverage: &Coverage,
    documents: &Documents,
    report: &mut ProbeReport,
) {
    for tracker in record.trackers() {
        let missing =
            match coverage.get(&Subject::Tracker(tracker.tracker_key.clone())) {
                None => vec![
                    Missing {
                        role: TrackerRole::Tracking,
                        capability: MissingCapability::NotCovered,
                    },
                    Missing {
                        role: TrackerRole::Source,
                        capability: MissingCapability::NotCovered,
                    },
                ],
                Some(covered) => {
                    let tracking_missing = if covered.borrowed {
                        vec![MissingCapability::NotCovered]
                    } else {
                        tracking(tracker, reads, covered, documents, report).await
                    };
                    let mut missing: Vec<Missing> = tracking_missing
                        .into_iter()
                        .map(|capability| Missing {
                            role: TrackerRole::Tracking,
                            capability,
                        })
                        .collect();
                    missing.extend(source(tracker, reads, covered).await.map(|capability| {
                        Missing {
                            role: TrackerRole::Source,
                            capability,
                        }
                    }));
                    missing
                }
            };
        let reasons: Vec<MissingCapability> = missing
            .iter()
            .filter(|entry| entry.role == tracker.role)
            .filter(|entry| {
                !matches!(
                    entry.capability,
                    MissingCapability::NotCovered | MissingCapability::MappingUnavailable
                )
            })
            .map(|entry| entry.capability.clone())
            .collect();
        if !reasons.is_empty() {
            report.failures.push(ProbeFailure::TrackerRefused {
                tracker: tracker.tracker_key.clone(),
                role: tracker.role,
                reasons,
            });
        }
        let serves = [TrackerRole::Tracking, TrackerRole::Source]
            .into_iter()
            .filter(|role| missing.iter().all(|entry| entry.role != *role))
            .collect();
        report.serves.push(ServesReport {
            tracker: tracker.tracker_key.clone(),
            serves,
            missing,
        });
    }
}

/// The repository of `tracker`.
fn repo_of(tracker: &Tracker) -> HostedRepo {
    HostedRepo {
        host: tracker.kind,
        repository: tracker.locator.clone(),
    }
}

/// What `tracker` misses for the source role.
async fn source<H: ProjectProbeHost>(
    tracker: &Tracker,
    reads: &mut Reads<'_, H>,
    covered: &Covered,
) -> Option<MissingCapability> {
    let read = reads
        .issues_readable(&repo_of(tracker), &covered.credential)
        .await;
    match read {
        Ok(IssuesReadable::Readable) => None,
        Ok(IssuesReadable::Refused { status }) => {
            Some(MissingCapability::IssuesUnreadable { status })
        }
        Err(error) => Some(MissingCapability::ReadFailed {
            read: ProbeRead::IssuesReadable,
            class: read_class(&error),
        }),
    }
}

/// Whether the installation of `covered` holds `name` at `read` or above, or at `write` or
/// above when `write` is set.
fn holds(covered: &Covered, name: &str, write: bool) -> bool {
    match covered.installation.level(name) {
        Some("write" | "admin") => true,
        Some("read") => !write,
        _ => false,
    }
}

/// What `tracker` misses for the tracking role, in the order the checks run: the host's, then
/// the mapping's. A label warning goes to `report`.
async fn tracking<H: ProjectProbeHost>(
    tracker: &Tracker,
    reads: &mut Reads<'_, H>,
    covered: &Covered,
    documents: &Documents,
    report: &mut ProbeReport,
) -> Vec<MissingCapability> {
    let repo = repo_of(tracker);
    let mut missing = Vec::new();
    match reads.repository_facts(&repo, &covered.credential).await {
        Ok(facts) if !facts.has_issues => missing.push(MissingCapability::IssuesDisabled),
        Ok(_) => {}
        Err(error) => missing.push(MissingCapability::ReadFailed {
            read: ProbeRead::RepositoryFacts,
            class: read_class(&error),
        }),
    }
    let can_write_issues = holds(covered, "issues", true);
    if !can_write_issues {
        missing.push(MissingCapability::NoIssuesWrite);
    }
    if !holds(covered, "metadata", false) {
        missing.push(MissingCapability::NoMetadataRead);
    }
    let Some(MappingState::Loaded { mapping, document }) = documents.mapping(&tracker.tracker_key)
    else {
        missing.push(MissingCapability::MappingUnavailable);
        return missing;
    };
    if mapping.kinds().is_none() {
        missing.push(MissingCapability::NoKinds);
    }
    if mapping.state().is_none() {
        missing.push(MissingCapability::NoState);
    }
    if let Some(kinds) = mapping.kinds()
        && kinds.source() == KindSource::IssueTypes
    {
        let names = kind_names(mapping);
        if !names.is_empty() && tracker.role == TrackerRole::Source {
            // A source's tokens ask for no more than `issues: read` and `metadata: read`, so its
            // owner's issue types are not read.
            missing.push(MissingCapability::IssueTypesUnchecked);
        } else if !names.is_empty() {
            match reads.issue_types(&repo, &covered.credential).await {
                Ok(types) => {
                    let absent = absent_from(&names, &types);
                    if !absent.is_empty() {
                        missing.push(MissingCapability::IssueTypesMissing { names: absent });
                    }
                }
                Err(error) => missing.push(MissingCapability::ReadFailed {
                    read: ProbeRead::IssueTypes,
                    class: read_class(&error),
                }),
            }
        }
    }
    let expected = labels_named(mapping, document, documents.components.as_deref());
    if !expected.is_empty() {
        match reads.labels(&repo, &covered.credential).await {
            Ok(labels) => {
                let absent = absent_from(&expected, &labels);
                if !absent.is_empty() {
                    if !can_write_issues {
                        missing.push(MissingCapability::LabelsMissing { labels: absent });
                    } else if tracker.role == TrackerRole::Tracking {
                        report.warnings.push(ProbeWarning::LabelsToCreate {
                            tracker: tracker.tracker_key.clone(),
                            labels: absent,
                        });
                    }
                }
            }
            Err(error) => missing.push(MissingCapability::ReadFailed {
                read: ProbeRead::Labels,
                class: read_class(&error),
            }),
        }
    }
    missing
}

/// The names of `wanted` that `held` lacks, compared in ASCII lower case, in `wanted`'s order.
fn absent_from(wanted: &[String], held: &[String]) -> Vec<String> {
    wanted
        .iter()
        .filter(|name| !held.iter().any(|have| have.eq_ignore_ascii_case(name)))
        .cloned()
        .collect()
}

/// Adds `name` to `names` when it is not there yet.
fn push_new(names: &mut Vec<String>, name: String) {
    if !names.contains(&name) {
        names.push(name);
    }
}

/// The type or label names the kinds of `mapping` name: design, plan and implementation, then
/// the goal and the idea.
fn kind_names(mapping: &TrackerMapping) -> Vec<String> {
    let mut names = Vec::new();
    let Some(kinds) = mapping.kinds() else {
        return names;
    };
    for kind in [
        IssueType::Design,
        IssueType::Plan,
        IssueType::Implementation,
    ] {
        if let Some(name) = kinds.name_of(kind) {
            push_new(&mut names, name.to_owned());
        }
    }
    for name in [kinds.goal(), kinds.idea()].into_iter().flatten() {
        push_new(&mut names, name.to_owned());
    }
    names
}

/// Each name of `options` under the labels-mode pattern of `source`; none in field mode.
fn expand<'a>(
    names: &mut Vec<String>,
    source: Option<&FieldSource>,
    options: impl IntoIterator<Item = &'a str>,
) {
    let Some(FieldSource::Labels { label }) = source else {
        return;
    };
    let Some(pattern) = LabelPattern::new(label) else {
        return;
    };
    for option in options {
        push_new(names, pattern.label(option));
    }
}

/// The labels of the field role `R`'s map in labels mode, over its options.
fn field_labels<R: Role>(names: &mut Vec<String>, mapping: &TrackerMapping) {
    if let Some(map) = mapping.field_map::<R>() {
        expand(
            names,
            Some(map.source()),
            map.options().iter().map(|option| option.name.as_str()),
        );
    }
}

/// Every label a labels-mode section of the mapping names, in section order: the kinds, the
/// components over `components` when they are known, the state over its options, the plan and
/// decomposition verdicts over the five bands, and the size and priority fields over their
/// options.
fn labels_named(
    mapping: &TrackerMapping,
    document: &MappingDocument,
    components: Option<&[String]>,
) -> Vec<String> {
    let mut names = Vec::new();
    if mapping
        .kinds()
        .is_some_and(|kinds| kinds.source() == KindSource::Labels)
    {
        names = kind_names(mapping);
    }
    if let (Some(block), Some(components)) = (&document.components, components)
        && let Ok(labels) = ComponentLabels::from_block(Some(block))
        && labels.reads_labels()
    {
        for component in components {
            push_new(&mut names, labels.label(component));
        }
    }
    if let Some(state) = mapping.state() {
        expand(
            &mut names,
            Some(&state.source),
            state.options.iter().map(|option| option.name.as_str()),
        );
    }
    let bands = || BANDS.iter().map(|band| band.0);
    expand(&mut names, mapping.plan_verdict(), bands());
    expand(&mut names, mapping.decomp_verdict(), bands());
    field_labels::<SizeRole>(&mut names, mapping);
    field_labels::<PriorityRole>(&mut names, mapping);
    names
}
