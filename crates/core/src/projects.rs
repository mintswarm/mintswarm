//! The plane's projects (design #892 §4.7): [`ProjectRoutes`], the one map from a repository to
//! the project that names it, and [`reconcile`], which writes the project records of
//! `mintswarm.yaml` into the `projects` table and its child tables, [`stored_trackers`], which
//! reads back the trackers `project_trackers` holds, each with its role, and
//! [`project_observed`], the one answer to whether a project is observed: its stored mode, which
//! a reconcile writes as `observed` and never changes, and its latest probe verdict, so a held
//! project is not observed whatever its stored mode.
//!
//! A project names repositories in several roles: its code repositories, its trackers' locators,
//! its factory definitions and settings locations, and its memory store. Every repository it
//! names in any role belongs to it alone, so an event from any of them routes to it. Two projects
//! naming one repository, in any roles, are refused with [`SharedRepository`]. The routes are
//! built from the records on every instance, so a standby routes as the leader does without
//! waiting for its reconcile.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::ProjectRecord;

mod observed;
mod reconcile;
mod trackers;

pub use observed::{ProjectObservedError, observed, project_observed};
pub use reconcile::{ReconcileError, Reconciled, reconcile};
pub use trackers::{StoredTracker, StoredTrackersError, stored_trackers};

/// Two projects name one repository, in any of their roles.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the {host} repository {repository:?} is named by two projects, {first:?} and {second:?}; a \
     repository belongs to one project",
    host = host.name(),
    first = first.0,
    second = second.0
)]
pub struct SharedRepository {
    /// The repository's host.
    pub host: Host,
    /// The repository, as the second project names it.
    pub repository: String,
    /// The project that named it first.
    pub first: ProjectId,
    /// The project that named it again.
    pub second: ProjectId,
}

/// Where an event's repository routes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route<'a> {
    /// The event names no repository, such as a `ping`.
    NoRepository,
    /// A project names the repository.
    Project(&'a ProjectId),
    /// No project names the repository.
    Unknown,
}

/// Every repository the plane's projects name, by host and ASCII-folded locator, mapped to its
/// project. A clone is a copy; build it once and share it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectRoutes {
    repositories: HashMap<(Host, String), ProjectId>,
}

impl ProjectRoutes {
    /// The routes of `records`: each code repository, tracker locator, definitions, settings and
    /// memory store repository of each record maps to its project. One project may name a
    /// repository in several roles; two projects naming one repository give
    /// [`SharedRepository`], for the first such repository in record order.
    pub fn new(records: &[ProjectRecord]) -> Result<Self, SharedRepository> {
        let mut repositories: HashMap<(Host, String), ProjectId> = HashMap::new();
        for record in records {
            for (host, repository) in named(record) {
                match repositories.entry((host, repository.to_ascii_lowercase())) {
                    Entry::Vacant(vacant) => {
                        vacant.insert(record.id().clone());
                    }
                    Entry::Occupied(occupied) if occupied.get() == record.id() => {}
                    Entry::Occupied(occupied) => {
                        return Err(SharedRepository {
                            host,
                            repository: repository.to_owned(),
                            first: occupied.get().clone(),
                            second: record.id().clone(),
                        });
                    }
                }
            }
        }
        Ok(Self { repositories })
    }

    /// The project that names `repository` (`owner/name` on GitHub) on `host`, compared in ASCII
    /// lower case.
    pub fn project_of(&self, host: Host, repository: &str) -> Option<&ProjectId> {
        self.repositories
            .get(&(host, repository.to_ascii_lowercase()))
    }

    /// Where an event of `repository` on `host` routes: [`Route::NoRepository`] for an empty
    /// one, otherwise as [`project_of`](Self::project_of) resolves it.
    pub fn route(&self, host: Host, repository: &str) -> Route<'_> {
        if repository.is_empty() {
            return Route::NoRepository;
        }
        self.project_of(host, repository)
            .map_or(Route::Unknown, Route::Project)
    }
}

/// Every repository `record` names, in every role, as `(host, locator)`.
fn named(record: &ProjectRecord) -> impl Iterator<Item = (Host, &str)> {
    let repositories = record
        .repositories()
        .iter()
        .map(|repository| (repository.host, repository.repository.as_str()));
    let trackers = record
        .trackers()
        .iter()
        .map(|tracker| (tracker.kind, tracker.locator.as_str()));
    let locations = [record.definitions(), record.settings()]
        .into_iter()
        .map(|location| (location.host, location.repository.as_str()));
    let memories = record.memories();
    repositories
        .chain(trackers)
        .chain(locations)
        .chain([(memories.host, memories.repository.as_str())])
}
