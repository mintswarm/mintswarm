//! The project record refuses what breaks its invariants and derives `in_tree` (design #892 §4).

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, ProjectId, RepoKey, TrackerKey};
use mintswarm_domain::project::{
    CodeRepository, Installation, Location, MemoryBackend, MemoryStore, ProjectMode, ProjectParts,
    ProjectRecord, ProjectRecordError, Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;

const KEY: &str = "mintswarm--mintswarm";
const REPO: &str = "mintswarm/mintswarm";

fn branch(name: &str) -> BranchName {
    BranchName(name.into())
}

fn repository(key: &str, locator: &str) -> CodeRepository {
    CodeRepository {
        repo_key: RepoKey::new(key).expect("a repo key"),
        host: Host::Github,
        repository: locator.into(),
        installation_id: None,
        setup: ProjectSetup::new(branch("master")).expect("a setup"),
    }
}

fn tracker(key: &str, locator: &str) -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new(key).expect("a tracker key"),
        kind: Host::Github,
        locator: locator.into(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Tracking,
        mapping: "github-issues".into(),
    }
}

fn location(repository: &str, git_ref: &str, path: &str) -> Location {
    Location {
        host: Host::Github,
        repository: repository.into(),
        git_ref: branch(git_ref),
        path: path.into(),
        installation_id: None,
    }
}

/// The dogfood stand-in's shape (§5.7): one repository on `master`, one tracking tracker, both
/// locations at `.mintswarm` on `master`, memories on `mintswarm-memories`, no installation ids and
/// no owner.
fn stand_in() -> ProjectParts {
    ProjectParts {
        id: ProjectId("mintswarm".into()),
        name: "mintswarm".into(),
        owner: None,
        mode: ProjectMode::Owned,
        weight: 1,
        repositories: vec![repository(KEY, REPO)],
        trackers: vec![tracker(KEY, REPO)],
        installations: Vec::new(),
        definitions: location(REPO, "master", ".mintswarm"),
        settings: location(REPO, "master", ".mintswarm"),
        memories: MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: Host::Github,
            repository: REPO.into(),
            branch: branch("mintswarm-memories"),
            installation_id: None,
        },
        decision_tracker: TrackerKey::new(KEY).expect("a tracker key"),
    }
}

#[test]
fn two_repositories_sharing_a_repo_key_are_refused() {
    let mut parts = stand_in();
    parts.repositories.push(repository(KEY, "mintswarm/other"));
    let error = ProjectRecord::new(parts).expect_err("a duplicate repo key");
    assert_eq!(
        error,
        ProjectRecordError::DuplicateRepoKey(RepoKey::new(KEY).expect("a repo key"))
    );
    assert!(error.to_string().contains(KEY), "{error}");
}

#[test]
fn a_decision_tracker_that_is_not_a_tracker_is_refused() {
    let mut parts = stand_in();
    parts.decision_tracker = TrackerKey::new("elsewhere").expect("a tracker key");
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::UnknownDecisionTracker(_))
    ));
}

#[test]
fn a_location_on_a_work_branch_is_in_tree() {
    let record = ProjectRecord::new(stand_in()).expect("a record");
    assert!(record.in_tree(&location(REPO, "master", ".mintswarm")));
    assert!(record.in_tree(&location("Mintswarm/MintSwarm", "master", "")));
    assert!(!record.in_tree(&location(REPO, "mintswarm-settings", "")));
    assert!(record.in_tree(record.definitions()));
}

#[test]
fn a_location_in_another_repository_is_accepted() {
    let mut parts = stand_in();
    parts.settings = location("mintswarm/settings-home", "mintswarm-settings", "");
    let record = ProjectRecord::new(parts).expect("a record");
    assert!(!record.in_tree(record.settings()));
}

#[test]
fn a_record_without_installation_ids_is_accepted() {
    let record = ProjectRecord::new(stand_in()).expect("a record");
    assert!(record.installations().is_empty());
    assert!(record.owner().is_none());
    assert_eq!(
        record.work_branch(&RepoKey::new(KEY).expect("a repo key")),
        Some(&branch("master"))
    );
    assert_eq!(
        record.work_branch(&RepoKey::new("other").expect("a repo key")),
        None
    );
}

#[test]
fn a_record_with_no_tracker_is_refused() {
    let mut parts = stand_in();
    parts.trackers.clear();
    assert_eq!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::NoTracker)
    );
}

#[test]
fn a_record_with_no_tracking_tracker_is_refused() {
    let mut parts = stand_in();
    parts.trackers[0].role = TrackerRole::Source;
    assert_eq!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::NoTrackingTracker)
    );
}

#[test]
fn a_source_tracker_as_decision_tracker_is_refused() {
    let mut parts = stand_in();
    let mut source = tracker("upstream", "mintswarm/upstream");
    source.role = TrackerRole::Source;
    parts.trackers.push(source);
    parts.decision_tracker = TrackerKey::new("upstream").expect("a tracker key");
    let error = ProjectRecord::new(parts).expect_err("a source decision tracker");
    assert_eq!(
        error,
        ProjectRecordError::SourceDecisionTracker(
            TrackerKey::new("upstream").expect("a tracker key")
        )
    );
    assert!(error.to_string().contains("upstream"), "{error}");
}

#[test]
fn a_source_tracker_beside_a_tracking_one_is_accepted() {
    let mut parts = stand_in();
    let mut source = tracker("upstream", "mintswarm/upstream");
    source.role = TrackerRole::Source;
    parts.trackers.push(source);
    let record = ProjectRecord::new(parts).expect("a record");
    assert_eq!(record.trackers()[0].role, TrackerRole::Tracking);
    assert_eq!(record.trackers()[1].role, TrackerRole::Source);
}

#[test]
fn two_trackers_sharing_a_tracker_key_are_refused() {
    let mut parts = stand_in();
    parts.trackers.push(tracker(KEY, "mintswarm/other"));
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::DuplicateTrackerKey(key)) if key.as_str() == KEY
    ));
}

#[test]
fn a_repository_named_twice_in_another_case_is_refused() {
    let mut parts = stand_in();
    parts
        .repositories
        .push(repository("other", "MintSwarm/MintSwarm"));
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::DuplicateRepository { .. })
    ));
}

#[test]
fn a_tracker_named_twice_in_another_case_is_refused() {
    let mut parts = stand_in();
    parts.trackers.push(tracker("other", "MintSwarm/MintSwarm"));
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::DuplicateTracker { .. })
    ));
}

#[test]
fn an_unknown_installation_id_is_refused() {
    let mut parts = stand_in();
    parts.trackers[0].installation_id = Some(InstallationId(7));
    assert_eq!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::UnknownInstallation {
            host: Host::Github,
            id: InstallationId(7),
        })
    );
}

#[test]
fn a_known_installation_id_is_accepted() {
    let mut parts = stand_in();
    parts.installations.push(Installation {
        host: Host::Github,
        id: InstallationId(7),
        account: Login("mintswarm".into()),
    });
    parts.repositories[0].installation_id = Some(InstallationId(7));
    parts.memories.installation_id = Some(InstallationId(7));
    assert!(ProjectRecord::new(parts).is_ok());
}

#[test]
fn an_installation_listed_twice_is_refused() {
    let mut parts = stand_in();
    let installation = Installation {
        host: Host::Github,
        id: InstallationId(7),
        account: Login("mintswarm".into()),
    };
    parts.installations = vec![installation.clone(), installation];
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::DuplicateInstallation { .. })
    ));
}

#[test]
fn a_weight_that_is_not_positive_is_refused() {
    for weight in [0, -1] {
        let mut parts = stand_in();
        parts.weight = weight;
        assert_eq!(
            ProjectRecord::new(parts),
            Err(ProjectRecordError::NonPositiveWeight(weight))
        );
    }
}

#[test]
fn an_invalid_location_ref_is_refused() {
    let mut parts = stand_in();
    parts.definitions.git_ref = branch("a..b");
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::InvalidLocationRef(_))
    ));
}

#[test]
fn an_invalid_memory_branch_is_refused() {
    let mut parts = stand_in();
    parts.memories.branch = branch("HEAD");
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::InvalidMemoryBranch(_))
    ));
}

#[test]
fn a_location_path_must_be_relative() {
    for path in ["../x", "/x", "a//b", "a/./b", "x/"] {
        let mut parts = stand_in();
        parts.settings.path = path.into();
        assert!(
            matches!(
                ProjectRecord::new(parts),
                Err(ProjectRecordError::InvalidLocationPath(_))
            ),
            "{path}"
        );
    }
    for path in ["", ".mintswarm", "a/b"] {
        let mut parts = stand_in();
        parts.settings.path = path.into();
        assert!(ProjectRecord::new(parts).is_ok(), "{path}");
    }
}

#[test]
fn tracker_key_is_one_path_component() {
    let key = TrackerKey::new(KEY).expect("a key");
    assert_eq!(key.as_str(), KEY);
    assert_eq!(key.to_string(), KEY);
    assert_eq!(KEY.parse::<TrackerKey>(), Ok(key));
    for refused in ["", ".x", "a/b"] {
        let error = TrackerKey::new(refused).expect_err(refused);
        assert_eq!(error.key, refused);
    }
}
