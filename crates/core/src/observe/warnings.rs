//! `ListWarnings` (design #1892, §5): the open warnings of a project and of the plane, read by
//! [`crate::warnings`] in one snapshot, then mapped, filtered, sorted and paged in memory.
//!
//! - A warning's id names one opening. A field drift one is `field_drift:` and the sha256 of the
//!   canonical JSON array of the entry's place, its finding and its `since_revision`, which rises
//!   each time the finding comes back; an outage one is `github_outage:` and the outage's id.
//! - A summary is built only from the project's own keys and fixed names. An option's name can
//!   come from the tracker, so it is served as untrusted text and never in the summary.

use std::cmp::Reverse;

use mintswarm_domain::field::FieldFinding;
use mintswarm_domain::ids::ProjectId;
use mintswarm_proto::control::v1 as pb;
use serde_json::json;
use tonic::{Request, Response, Status};

use super::page_token::{self, After, Rpc, WarningCursor};
use super::{
    ObserveService, after, enum_filter, invalid_token, jobs_error, page_size, project_not_found,
    read_failed, timestamp,
};
use crate::field_maps::entry_sha256;
use crate::item_dag::micros;
use crate::warnings::{OpenDrift, OpenOutage, OpenWarnings, WarningReads, WarningsError};
use crate::watch::untrusted;

/// A `ListWarnings` request's filters, checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WarningFilter {
    /// Only warnings of one of these kinds; every kind when empty.
    pub(crate) kinds: Vec<pb::WarningKind>,
    /// Only plane-wide warnings, or only the project's own.
    pub(crate) plane_wide: Option<bool>,
}

impl WarningFilter {
    /// Whether `warning` passes both filters.
    fn passes(&self, warning: &pb::Warning) -> bool {
        (self.kinds.is_empty() || self.kinds.contains(&warning.kind()))
            && self
                .plane_wide
                .is_none_or(|wanted| wanted == warning.project.is_empty())
    }
}

/// A warnings read's error: a failed read as any other of the job store, and a drift entry that
/// cannot be read back `INTERNAL`, its place only in the log.
fn warnings_error(failure: WarningsError) -> Status {
    match failure {
        WarningsError::Read(failure) => jobs_error(failure),
        failure @ WarningsError::Drift { .. } => read_failed(false, &failure),
    }
}

fn field_drift_finding(finding: FieldFinding) -> pb::FieldDriftFinding {
    match finding {
        FieldFinding::FieldMissing => pb::FieldDriftFinding::FieldMissing,
        FieldFinding::FieldRecreated => pb::FieldDriftFinding::FieldRecreated,
        FieldFinding::OptionMissing => pb::FieldDriftFinding::OptionMissing,
        FieldFinding::OptionRenamed => pb::FieldDriftFinding::OptionRenamed,
        FieldFinding::OptionUnmapped => pb::FieldDriftFinding::OptionUnmapped,
        FieldFinding::LabelsConflict => pb::FieldDriftFinding::LabelsConflict,
        FieldFinding::WriteRejected => pb::FieldDriftFinding::WriteRejected,
    }
}

/// The warning of `drift` in `project`, with its sort key.
fn drift_warning(project: &ProjectId, drift: &OpenDrift) -> (WarningCursor, pb::Warning) {
    let OpenDrift {
        tracker,
        role,
        config_sha256,
        checked_at,
        entry,
    } = drift;
    let finding = entry.finding.as_str();
    let id = entry_sha256(&json!([
        project.0,
        tracker,
        role,
        config_sha256,
        finding,
        entry.option,
        entry.issue.as_ref().map(|issue| issue.0),
        entry.since_revision,
    ]));
    let mut issues: Vec<u64> = match &entry.issue {
        Some(issue) => vec![issue.0],
        None => entry.issues.iter().map(|mark| mark.issue.0).collect(),
    };
    issues.sort_unstable();
    let cursor = WarningCursor {
        opened_at: micros(entry.opened_at),
        id: format!("field_drift:{id}"),
    };
    let warning = pb::Warning {
        id: cursor.id.clone(),
        kind: pb::WarningKind::FieldDrift as i32,
        project: project.0.clone(),
        summary: format!("Field drift on tracker {tracker}, role {role}: {finding}"),
        opened_at: Some(timestamp(entry.opened_at)),
        details: Some(pb::warning::Details::FieldDrift(pb::FieldDriftWarning {
            tracker: tracker.clone(),
            role: role.clone(),
            finding: field_drift_finding(entry.finding) as i32,
            option: entry.option.as_deref().map(untrusted),
            issues,
            last_checked_at: checked_at.map(timestamp),
        })),
    };
    (cursor, warning)
}

/// The plane-wide warning of `outage`, with its sort key.
fn outage_warning(outage: &OpenOutage) -> (WarningCursor, pb::Warning) {
    let component = &outage.component;
    let cursor = WarningCursor {
        opened_at: micros(outage.began_at),
        id: format!("github_outage:{}", outage.id),
    };
    let warning = pb::Warning {
        id: cursor.id.clone(),
        kind: pb::WarningKind::GithubOutage as i32,
        project: String::new(),
        summary: format!("GitHub {component} is not operational"),
        opened_at: Some(timestamp(outage.began_at)),
        details: Some(pb::warning::Details::GithubOutage(
            pb::GithubOutageWarning {
                component: component.clone(),
                status: outage.status.clone().unwrap_or_default(),
                status_since: outage.status_since.map(timestamp),
                last_polled_at: Some(timestamp(outage.last_polled_at)),
                unreachable_since: outage.unreachable_since.map(timestamp),
            },
        )),
    };
    (cursor, warning)
}

/// The sort key: the newest opening first, then the id ascending bytewise.
fn order(cursor: &WarningCursor) -> (Reverse<i64>, &str) {
    (Reverse(cursor.opened_at), &cursor.id)
}

/// The warnings of `open` that pass `filter`, after the cursor `after`, in order.
fn listed(
    project: &ProjectId,
    open: &OpenWarnings,
    filter: &WarningFilter,
    after: Option<&WarningCursor>,
) -> Vec<(WarningCursor, pb::Warning)> {
    let mut warnings: Vec<_> = open
        .drift
        .iter()
        .map(|drift| drift_warning(project, drift))
        .chain(open.outages.iter().map(outage_warning))
        .filter(|(_, warning)| filter.passes(warning))
        .filter(|(cursor, _)| after.is_none_or(|after| order(cursor) > order(after)))
        .collect();
    warnings.sort_unstable_by(|(a, _), (b, _)| order(a).cmp(&order(b)));
    warnings
}

impl<D, Q: WarningReads> ObserveService<D, Q> {
    /// `ListWarnings`: a page of the warnings open for the project, plane-wide ones included,
    /// newest `opened_at` first.
    pub async fn list_warnings(
        &self,
        request: Request<pb::ListWarningsRequest>,
    ) -> Result<Response<pb::ListWarningsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let filter = WarningFilter {
            kinds: enum_filter(&request.kinds, pb::WarningKind::Unspecified, "kinds")?,
            plane_wide: request.plane_wide,
        };
        let form = page_token::warning_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::Warnings, &request.project, &form)? {
            Some(After::Warning(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let open = self
            .jobs
            .open_warnings(&project)
            .await
            .map_err(warnings_error)?;
        if !open.known {
            return Err(project_not_found(&project));
        }
        let mut warnings = listed(&project, &open, &filter, after.as_ref());
        let more = warnings.len() > limit;
        warnings.truncate(limit);
        let next_page_token = match warnings.last() {
            Some((last, _)) if more => page_token::encode(
                Rpc::Warnings,
                &request.project,
                &form,
                &After::Warning(last.clone()),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListWarningsResponse {
            warnings: warnings.into_iter().map(|(_, warning)| warning).collect(),
            next_page_token,
        }))
    }
}
