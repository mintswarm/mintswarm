//! Valid project records for tests, built from what a test cares about: the project's id, its
//! code repositories with their work branches, and its tracker.

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{MappingName, ProjectId, RepoKey, TrackerKey};
use mintswarm_domain::project::{
    CodeRepository, Location, MemoryBackend, MemoryStore, ProjectMode, ProjectParts, ProjectRecord,
    Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::vcs::BranchName;

/// The key a repository `owner/name` gets: `owner--name`.
pub fn repo_key(repository: &str) -> String {
    repository.replace('/', "--")
}

/// The parts of a valid record `id`: one GitHub code repository per `(repository, work_branch)`
/// of `repositories`, keyed by [`repo_key`], and one tracking tracker on `tracker`, keyed the
/// same way, which is the decision tracker. Both locations and the memory store are on
/// `tracker`: definitions at `.mintswarm` on `main`, settings at the root of
/// `mintswarm-settings`, and memories on `mintswarm-memories`. The record is observed, weight 1,
/// with no owner and no installations. A test changes the parts it needs before building.
pub fn parts(id: &str, repositories: &[(&str, &str)], tracker: &str) -> ProjectParts {
    let location = |git_ref: &str, path: &str| Location {
        host: Host::Github,
        repository: tracker.to_owned(),
        git_ref: BranchName(git_ref.to_owned()),
        path: path.to_owned(),
        installation_id: None,
    };
    let tracker_key = TrackerKey::new(repo_key(tracker)).expect("a tracker key");
    ProjectParts {
        id: ProjectId(id.to_owned()),
        name: id.to_owned(),
        owner: None,
        mode: ProjectMode::Observed,
        weight: 1,
        repositories: repositories
            .iter()
            .map(|(repository, work_branch)| CodeRepository {
                repo_key: RepoKey::new(repo_key(repository)).expect("a repo key"),
                host: Host::Github,
                repository: (*repository).to_owned(),
                installation_id: None,
                setup: ProjectSetup::new(BranchName((*work_branch).to_owned()))
                    .expect("a valid work branch"),
            })
            .collect(),
        trackers: vec![Tracker {
            tracker_key: tracker_key.clone(),
            kind: Host::Github,
            locator: tracker.to_owned(),
            field_account: None,
            installation_id: None,
            role: TrackerRole::Tracking,
            mapping: MappingName::new("default").expect("a mapping name"),
            target: None,
        }],
        installations: Vec::new(),
        definitions: location("main", ".mintswarm"),
        settings: Some(location("mintswarm-settings", "")),
        memories: MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: Host::Github,
            repository: tracker.to_owned(),
            branch: BranchName("mintswarm-memories".to_owned()),
            installation_id: None,
        },
        decision_tracker: tracker_key,
    }
}

/// The record [`parts`] describes.
pub fn record(id: &str, repositories: &[(&str, &str)], tracker: &str) -> ProjectRecord {
    ProjectRecord::new(parts(id, repositories, tracker)).expect("a valid project record")
}
