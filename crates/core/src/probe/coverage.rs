//! The coverage phase (design #892 §9): every repository the record names, its code
//! repositories, its trackers and both locations, is covered by its installation, and each
//! covered one gets the [`Credential`] its probe reads are made with.
//!
//! - **An installation with a role** is read with that role's App key only. A reply with the
//!   record's id covers the repository; none, another id or a failed read leaves it
//!   [`ProbeFailure::NotCovered`]. A role whose key serve does not hold is
//!   [`ProbeFailure::NotShownCovered`].
//! - **An installation with no role** is read with each held key in turn, on its repositories,
//!   until one answers the record's id; that key is then the installation's App, and each of its
//!   repositories is checked with it as above. When none does, the installation is
//!   [`ProbeFailure::NotShownCovered`], with the last read error's class.
//! - **An entry that names no installation** is covered by the first installation a held key
//!   reads on its repository, and is otherwise [`ProbeFailure::NotCovered`].
//! - **A source tracker that names no installation** is left out, and read with its target
//!   tracker's credential, minted for the target's repository. The credential is marked as
//!   borrowed: it serves the source read only, so the tracker is not covered for tracking.

use std::collections::HashMap;

use mintswarm_config::LocationKind;
use mintswarm_domain::ids::{InstallationId, RepoKey, TrackerKey};
use mintswarm_domain::project::{AppRole, ProjectRecord, TrackerRole};
use mintswarm_github::RepoInstallation;

use super::{Credential, ProbeFailure, ProjectProbeHost, Reads};
use crate::pins::{HostedRepo, read_class};

/// What the record names a repository for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Subject {
    /// A code repository.
    Repository(RepoKey),
    /// A tracker.
    Tracker(TrackerKey),
    /// A location.
    Location(LocationKind),
}

/// A covered repository's credential and the installation that covers it.
#[derive(Clone, Debug)]
pub(super) struct Covered {
    /// The credential its reads are made with.
    pub(super) credential: Credential,
    /// The installation, with its permissions.
    pub(super) installation: RepoInstallation,
    /// Whether the credential is borrowed from a source tracker's target: the source tracker
    /// has no installation of its own, so only its source read is made with the credential, and
    /// the installation's permissions say nothing about its repository.
    pub(super) borrowed: bool,
}

/// What the coverage phase found: the covered subjects.
#[derive(Debug, Default)]
pub(super) struct Coverage {
    covered: HashMap<Subject, Covered>,
}

impl Coverage {
    /// The credential and installation of `subject`, `None` when it is not covered.
    pub(super) fn get(&self, subject: &Subject) -> Option<&Covered> {
        self.covered.get(subject)
    }

    /// Covers every entry of `entries` on `repo` with `covered`.
    fn cover(&mut self, entries: &[&Entry], repo: &HostedRepo, covered: &Covered) {
        for entry in entries
            .iter()
            .filter(|entry| folded(&entry.repo) == folded(repo))
        {
            self.covered.insert(entry.subject.clone(), covered.clone());
        }
    }
}

/// One repository the record names, for one subject.
struct Entry {
    subject: Subject,
    repo: HostedRepo,
    installation: Option<InstallationId>,
}

/// The repository's locator, folded to ASCII lower case.
fn folded(repo: &HostedRepo) -> String {
    repo.repository.to_ascii_lowercase()
}

/// The entries of `record`, in its order: the code repositories, the trackers but a source
/// tracker naming no installation, then the definitions and the settings locations.
fn entries(record: &ProjectRecord) -> Vec<Entry> {
    let mut entries: Vec<Entry> = record
        .repositories()
        .iter()
        .map(|repository| Entry {
            subject: Subject::Repository(repository.repo_key.clone()),
            repo: HostedRepo::of_repository(repository),
            installation: repository.installation_id.clone(),
        })
        .collect();
    entries.extend(
        record
            .trackers()
            .iter()
            .filter(|tracker| !is_public_source(tracker))
            .map(|tracker| Entry {
                subject: Subject::Tracker(tracker.tracker_key.clone()),
                repo: HostedRepo {
                    host: tracker.kind,
                    repository: tracker.locator.clone(),
                },
                installation: tracker.installation_id.clone(),
            }),
    );
    for (kind, location) in [
        (LocationKind::Definitions, record.definitions()),
        (LocationKind::Settings, record.settings()),
    ] {
        entries.push(Entry {
            subject: Subject::Location(kind),
            repo: HostedRepo::of_location(location),
            installation: location.installation_id.clone(),
        });
    }
    entries
}

/// Whether `tracker` is a source tracker that names no installation, read with its target's
/// credential.
fn is_public_source(tracker: &mintswarm_domain::project::Tracker) -> bool {
    tracker.role == TrackerRole::Source && tracker.installation_id.is_none()
}

/// The distinct repositories of `entries`, compared folded, in their order.
fn distinct<'a>(entries: &[&'a Entry]) -> Vec<&'a HostedRepo> {
    let mut seen: Vec<&HostedRepo> = Vec::new();
    for entry in entries {
        if !seen.iter().any(|repo| folded(repo) == folded(&entry.repo)) {
            seen.push(&entry.repo);
        }
    }
    seen
}

/// Runs the coverage phase over `record`, adding a failure per uncovered repository or
/// installation to `failures`.
pub(super) async fn coverage<H: ProjectProbeHost>(
    record: &ProjectRecord,
    reads: &mut Reads<'_, H>,
    failures: &mut Vec<ProbeFailure>,
) -> Coverage {
    let held = reads.host.held_apps();
    let entries = entries(record);
    let mut coverage = Coverage::default();
    let mut ids: Vec<&InstallationId> = Vec::new();
    for id in entries
        .iter()
        .filter_map(|entry| entry.installation.as_ref())
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        let group: Vec<&Entry> = entries
            .iter()
            .filter(|entry| entry.installation.as_ref() == Some(id))
            .collect();
        let repos = distinct(&group);
        let role = record
            .installations()
            .iter()
            .find(|installation| installation.id == *id)
            .and_then(|installation| installation.role);
        let app = match role {
            Some(role) if held.contains(&role) => Ok(role),
            Some(_) => Err(None),
            None => app_reading(reads, &held, &repos, id).await,
        };
        let app = match app {
            Ok(app) => app,
            Err(class) => {
                failures.push(ProbeFailure::NotShownCovered {
                    installation: id.clone(),
                    repositories: repos.iter().map(|repo| repo.repository.clone()).collect(),
                    class,
                });
                continue;
            }
        };
        for repo in repos {
            let failure = |class| ProbeFailure::NotCovered {
                repository: repo.repository.clone(),
                installation: Some(id.clone()),
                class,
            };
            match reads.installation(app, repo).await {
                Ok(Some(installation)) if installation.id == *id => {
                    let covered = Covered {
                        credential: Credential {
                            app,
                            installation: id.clone(),
                            repository: repo.clone(),
                        },
                        installation,
                        borrowed: false,
                    };
                    coverage.cover(&group, repo, &covered);
                }
                Ok(_) => failures.push(failure(None)),
                Err(error) => failures.push(failure(Some(read_class(&error)))),
            }
        }
    }
    let unnamed: Vec<&Entry> = entries
        .iter()
        .filter(|entry| entry.installation.is_none())
        .collect();
    for repo in distinct(&unnamed) {
        match any_installation(reads, &held, repo).await {
            Ok(covered) => coverage.cover(&unnamed, repo, &covered),
            Err(class) => failures.push(ProbeFailure::NotCovered {
                repository: repo.repository.clone(),
                installation: None,
                class,
            }),
        }
    }
    for tracker in record
        .trackers()
        .iter()
        .filter(|tracker| is_public_source(tracker))
    {
        let Some(target) = &tracker.target else {
            continue;
        };
        if let Some(mut covered) = coverage.get(&Subject::Tracker(target.clone())).cloned() {
            covered.borrowed = true;
            coverage
                .covered
                .insert(Subject::Tracker(tracker.tracker_key.clone()), covered);
        }
    }
    coverage
}

/// The first held App, in `held`'s order, that reads installation `id` on one of `repos`, or
/// the class of the last read error when none does.
async fn app_reading<H: ProjectProbeHost>(
    reads: &mut Reads<'_, H>,
    held: &[AppRole],
    repos: &[&HostedRepo],
    id: &InstallationId,
) -> Result<AppRole, Option<&'static str>> {
    let mut last = None;
    for app in held {
        for repo in repos {
            match reads.installation(*app, repo).await {
                Ok(Some(installation)) if installation.id == *id => return Ok(*app),
                Ok(_) => {}
                Err(error) => last = Some(read_class(&error)),
            }
        }
    }
    Err(last)
}

/// The first installation a held App reads on `repo`, in `held`'s order, as its credential,
/// or the class of the last read error when none does.
async fn any_installation<H: ProjectProbeHost>(
    reads: &mut Reads<'_, H>,
    held: &[AppRole],
    repo: &HostedRepo,
) -> Result<Covered, Option<&'static str>> {
    let mut last = None;
    for app in held {
        match reads.installation(*app, repo).await {
            Ok(Some(installation)) => {
                return Ok(Covered {
                    credential: Credential {
                        app: *app,
                        installation: installation.id.clone(),
                        repository: repo.clone(),
                    },
                    installation,
                    borrowed: false,
                });
            }
            Ok(None) => {}
            Err(error) => last = Some(read_class(&error)),
        }
    }
    Err(last)
}
