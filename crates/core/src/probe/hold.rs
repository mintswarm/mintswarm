//! The probe hold: each project's latest probe verdict, which keeps a failing or unprobed project
//! out of `observed` and from admission and work, the signals that rerun the probe, and the loop
//! that runs it.
//!
//! - [`ProbeVerdicts`] keeps each project's latest [`ProbeVerdict`] on this instance. A project
//!   with no verdict yet has had no run. [`ProjectAdmission`](crate::watch::ProjectAdmission)
//!   holds the table and answers `NotLoaded` for a project whose verdict is not
//!   [`ProbeVerdict::Passed`], so every reader of the admission lookup waits on the hold.
//! - [`ProbeReruns`] keeps one signal per project. An installation event for one of a project's
//!   installations ([`ProbeReruns::installation`]), and a stored push to the repository and ref
//!   of its definitions or settings location ([`ProbeReruns::delivered`]), signal that project
//!   alone. A signal given while a run is in progress is kept as one permit.
//! - [`probe_loop`] runs [`probe_project`], records the verdict, reports the run as a
//!   [`ProbeRun`] and waits for the project's signal. When every failure of the run is transient
//!   ([`ProbeReport::all_transient`]) it also reruns after the trust loop's wait,
//!   [`transient_wait`] of the run's longest `retry_after`, whichever comes first; a run with a
//!   permanent failure waits for the signal alone. Each run counts as one poll of the project
//!   probe in the instance's totals: `failed` when every failure is transient, otherwise
//!   `changed` or `unchanged` as [`ProbeRun::changed`] says. A run that reruns on its timer also
//!   counts one `retry` per transient read under source `project_probe`, and the loop runs inside
//!   the item-less scope, so a rate-limited request it makes is counted too
//!   ([`crate::totals::OPERATIONAL`]).
//!
//! Nothing here is persisted: every instance probes its own projects.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::vcs::BranchName;
use tokio::sync::Notify;

use crate::totals::{OperationalClass, OperationalSource, PollResult, PollSource, Polls, itemless};

use super::{
    ProbeFailure, ProbeReport, ProbeWarning, ProjectProbeHost, ServesReport, probe_project,
};
use crate::watch::{Normalised, settings_push, transient_wait};

/// A project's latest probe verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeVerdict {
    /// The latest run found no failure.
    Passed,
    /// The latest run found a failure: the project is held.
    Held,
}

impl ProbeVerdict {
    /// The verdict of `report`.
    pub fn of(report: &ProbeReport) -> Self {
        if report.passed() {
            Self::Passed
        } else {
            Self::Held
        }
    }
}

/// Each project's latest probe verdict on this instance, keyed by project. A clone is a handle on
/// the same table.
#[derive(Clone, Debug, Default)]
pub struct ProbeVerdicts {
    verdicts: Arc<RwLock<HashMap<ProjectId, ProbeVerdict>>>,
}

impl ProbeVerdicts {
    /// Records `verdict` as `project`'s latest, replacing the earlier one.
    pub fn record(&self, project: &ProjectId, verdict: ProbeVerdict) {
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.verdicts
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), verdict);
    }

    /// `project`'s latest verdict, `None` before its first run ends.
    pub fn get(&self, project: &ProjectId) -> Option<ProbeVerdict> {
        self.verdicts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project)
            .copied()
    }
}

/// One project's rerun signal and what gives it.
#[derive(Debug)]
struct Rerun {
    project: ProjectId,
    /// The ids of the record's installations.
    installations: Vec<i64>,
    /// The repository, in ASCII lower case, and the ref of each GitHub location.
    locations: Vec<(String, BranchName)>,
    signal: Arc<Notify>,
}

/// Each project's probe rerun signal, given by an installation event for one of its
/// installations and by a stored push to one of its location refs. A clone is a handle on the
/// same signals.
#[derive(Clone, Debug, Default)]
pub struct ProbeReruns {
    projects: Arc<Vec<Rerun>>,
}

impl ProbeReruns {
    /// One signal for each of `records`.
    pub fn new(records: &[ProjectRecord]) -> Self {
        let projects = records
            .iter()
            .map(|record| Rerun {
                project: record.id().clone(),
                installations: record
                    .installations()
                    .iter()
                    .map(|installation| installation.id.0)
                    .collect(),
                locations: [record.definitions(), record.settings()]
                    .into_iter()
                    .filter(|location| location.host == Host::Github)
                    .map(|location| {
                        (
                            location.repository.to_ascii_lowercase(),
                            location.git_ref.clone(),
                        )
                    })
                    .collect(),
                signal: Arc::new(Notify::new()),
            })
            .collect();
        Self {
            projects: Arc::new(projects),
        }
    }

    /// The signal `project`'s probe loop waits on, `None` for a project it was not built with.
    pub fn signal(&self, project: &ProjectId) -> Option<Arc<Notify>> {
        self.projects
            .iter()
            .find(|rerun| rerun.project == *project)
            .map(|rerun| Arc::clone(&rerun.signal))
    }

    /// Signals each project one of whose installations has the id `installation`, for an
    /// `installation` or `installation_repositories` event.
    pub fn installation(&self, installation: u64) {
        let Ok(id) = i64::try_from(installation) else {
            return;
        };
        for rerun in self.projects.iter() {
            if rerun.installations.contains(&id) {
                rerun.signal.notify_one();
            }
        }
    }

    /// Signals `project` when `normalised` is a GitHub `push` to the repository, compared in
    /// ASCII lower case, and the ref of its definitions or settings location, a branch deletion
    /// included. A push to any other ref, such as the memory store's or a work branch no
    /// location names, signals nothing.
    pub fn delivered(&self, project: &ProjectId, normalised: &Normalised) {
        let Some((repository, branch)) = settings_push(normalised) else {
            return;
        };
        let repository = repository.to_ascii_lowercase();
        let Some(rerun) = self.projects.iter().find(|rerun| rerun.project == *project) else {
            return;
        };
        let named = rerun
            .locations
            .iter()
            .any(|(location, git_ref)| *location == repository && git_ref.0 == branch);
        if named {
            rerun.signal.notify_one();
        }
    }
}

/// One run of [`probe_loop`], as it is reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeRun {
    /// What the run found.
    pub report: ProbeReport,
    /// Whether its failures, warnings or serves reports differ from the previous run's; true on
    /// the first run.
    pub changed: bool,
    /// The wait before a timed rerun, when every failure is transient; `None` when the next run
    /// waits for a signal alone.
    pub rerun_in: Option<Duration>,
}

/// What a run found that a later run is compared with.
type Found = (Vec<ProbeFailure>, Vec<ProbeWarning>, Vec<ServesReport>);

/// Probes `record` through `host` with the slug-to-role pairs `apps`, for as long as it runs; it
/// never returns.
///
/// Each run records its verdict for the project in `verdicts` and is given to `report` as a
/// [`ProbeRun`]. The next run starts when `signal` is notified, or, when every failure of the run
/// is transient, after [`transient_wait`] of its `retry_after`, whichever comes first. Each run
/// is counted on `polls` before it is reported: `failed` when every failure is transient, else
/// `changed` or `unchanged`. A run that reruns on the timer also counts one `retry` per transient
/// read of its failures ([`ProbeFailure::transient_reads`]), under that read's class and source
/// `project_probe`. The loop runs inside the item-less scope of `project_probe`
/// ([`itemless`]), so a rate-limited request it makes is counted under its resource.
pub async fn probe_loop<H: ProjectProbeHost>(
    record: &ProjectRecord,
    host: &H,
    apps: &[(String, AppRole)],
    verdicts: &ProbeVerdicts,
    signal: &Notify,
    polls: &Polls,
    report: impl FnMut(ProbeRun),
) {
    itemless(
        OperationalSource::ProjectProbe,
        probe_runs(record, host, apps, verdicts, signal, polls, report),
    )
    .await;
}

/// The runs of [`probe_loop`], inside its item-less scope.
async fn probe_runs<H: ProjectProbeHost>(
    record: &ProjectRecord,
    host: &H,
    apps: &[(String, AppRole)],
    verdicts: &ProbeVerdicts,
    signal: &Notify,
    polls: &Polls,
    mut report: impl FnMut(ProbeRun),
) {
    let counts = polls.operational();
    let mut previous: Option<Found> = None;
    loop {
        let found = probe_project(record, host, apps).await;
        verdicts.record(record.id(), ProbeVerdict::of(&found));
        let kept = (
            found.failures.clone(),
            found.warnings.clone(),
            found.serves.clone(),
        );
        let changed = previous.as_ref() != Some(&kept);
        previous = Some(kept);
        let rerun_in = found
            .all_transient()
            .then(|| transient_wait(found.retry_after));
        let result = if found.all_transient() {
            PollResult::Failed
        } else if changed {
            PollResult::Changed
        } else {
            PollResult::Unchanged
        };
        polls.record(PollSource::ProjectProbe, result);
        if rerun_in.is_some() {
            for class in found
                .failures
                .iter()
                .flat_map(ProbeFailure::transient_reads)
            {
                counts.retry(
                    OperationalSource::ProjectProbe,
                    OperationalClass::of_read(class),
                );
            }
        }
        report(ProbeRun {
            report: found,
            changed,
            rerun_in,
        });
        match rerun_in {
            Some(wait) => {
                tokio::select! {
                    () = signal.notified() => {}
                    () = tokio::time::sleep(wait) => {}
                }
            }
            None => signal.notified().await,
        }
    }
}
