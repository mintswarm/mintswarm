//! The project record and its draft refuse what breaks their invariants, and the record derives
//! `in_tree` and `code_repository_of` (design #892 §4, design #900 §5).

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, MappingName, ProjectId, RepoKey, TrackerKey};
use mintswarm_domain::project::{
    AppRole, CodeRepository, Installation, Location, MemoryBackend, MemoryStore, ProjectDraft,
    ProjectMode, ProjectParts, ProjectRecord, ProjectRecordError, Tracker, TrackerRole,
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
        mapping: MappingName::new("github-issues").expect("a mapping name"),
        target: None,
    }
}

/// A source tracker keyed `key` whose target is `target`.
fn source(key: &str, locator: &str, target: Option<&str>) -> Tracker {
    Tracker {
        role: TrackerRole::Source,
        target: target.map(|target| TrackerKey::new(target).expect("a tracker key")),
        ..tracker(key, locator)
    }
}

fn installation(id: i64, account: &str, role: AppRole) -> Installation {
    Installation {
        host: Host::Github,
        id: InstallationId(id),
        account: Login(account.into()),
        role,
    }
}

fn key(key: &str) -> TrackerKey {
    TrackerKey::new(key).expect("a tracker key")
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
        settings: Some(location(REPO, "master", ".mintswarm")),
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
    parts.settings = Some(location(
        "mintswarm/settings-home",
        "mintswarm-settings",
        "",
    ));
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
    parts
        .trackers
        .push(source("upstream", "mintswarm/upstream", Some(KEY)));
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
    parts
        .trackers
        .push(source("upstream", "mintswarm/upstream", Some(KEY)));
    let record = ProjectRecord::new(parts).expect("a record");
    assert_eq!(record.trackers()[0].role, TrackerRole::Tracking);
    assert_eq!(record.trackers()[1].role, TrackerRole::Source);
    assert_eq!(record.trackers()[1].target, Some(key(KEY)));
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
    parts
        .installations
        .push(installation(7, "mintswarm", AppRole::Bee));
    parts.repositories[0].installation_id = Some(InstallationId(7));
    parts.memories.installation_id = Some(InstallationId(7));
    assert!(ProjectRecord::new(parts).is_ok());
}

#[test]
fn an_installation_listed_twice_is_refused() {
    let mut parts = stand_in();
    let listed = installation(7, "mintswarm", AppRole::Bee);
    parts.installations = vec![listed.clone(), listed];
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
        parts.settings.as_mut().expect("a settings location").path = path.into();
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
        parts.settings.as_mut().expect("a settings location").path = path.into();
        assert!(ProjectRecord::new(parts).is_ok(), "{path}");
    }
}

#[test]
fn location_paths_follow_the_record_rule() {
    for path in ["", ".mintswarm", "a/b"] {
        assert!(Location::is_valid_path(path), "{path}");
    }
    for path in ["/a", "a/./b", "a/../b", ".", "..", "a//b", "a/"] {
        assert!(!Location::is_valid_path(path), "{path}");
    }
}

#[test]
fn a_location_names_its_code_repository_whatever_its_case() {
    let record = ProjectRecord::new(stand_in()).expect("a record");
    for locator in [REPO, "Mintswarm/MintSwarm"] {
        for git_ref in ["master", "mintswarm-settings"] {
            let found = record
                .code_repository_of(&location(locator, git_ref, ""))
                .expect("a code repository");
            assert_eq!(found.repository, REPO, "{locator} on {git_ref}");
        }
    }
    assert!(
        record
            .code_repository_of(&location("mintswarm/settings-home", "master", ""))
            .is_none()
    );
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

#[test]
fn a_source_tracker_without_a_target_is_refused() {
    let mut parts = stand_in();
    parts
        .trackers
        .push(source("upstream", "mintswarm/upstream", None));
    let error = ProjectRecord::new(parts).expect_err("a source without a target");
    assert_eq!(
        error,
        ProjectRecordError::SourceWithoutTarget(key("upstream"))
    );
    assert!(error.to_string().contains("upstream"), "{error}");
}

#[test]
fn a_tracking_tracker_with_a_target_is_refused() {
    let mut parts = stand_in();
    parts.trackers.push(tracker("other", "mintswarm/other"));
    parts.trackers[0].target = Some(key("other"));
    let error = ProjectRecord::new(parts).expect_err("a target on a tracking tracker");
    assert_eq!(
        error,
        ProjectRecordError::TargetOnTracking {
            tracker: key(KEY),
            target: key("other"),
        }
    );
    let text = error.to_string();
    assert!(text.contains(KEY) && text.contains("other"), "{text}");
}

#[test]
fn a_target_that_is_not_a_tracker_is_refused() {
    let mut parts = stand_in();
    parts
        .trackers
        .push(source("upstream", "mintswarm/upstream", Some("elsewhere")));
    let error = ProjectRecord::new(parts).expect_err("an unknown target");
    assert_eq!(
        error,
        ProjectRecordError::UnknownTarget {
            tracker: key("upstream"),
            target: key("elsewhere"),
        }
    );
    let text = error.to_string();
    assert!(
        text.contains("upstream") && text.contains("elsewhere"),
        "{text}"
    );
}

#[test]
fn a_target_that_is_a_source_tracker_is_refused() {
    let mut parts = stand_in();
    parts
        .trackers
        .push(source("upstream", "mintswarm/upstream", Some("fork")));
    parts
        .trackers
        .push(source("fork", "mintswarm/fork", Some(KEY)));
    let error = ProjectRecord::new(parts).expect_err("a source target");
    assert_eq!(
        error,
        ProjectRecordError::TargetIsSource {
            tracker: key("upstream"),
            target: key("fork"),
        }
    );
    let text = error.to_string();
    assert!(text.contains("upstream") && text.contains("fork"), "{text}");
}

#[test]
fn two_installations_holding_one_role_on_an_account_are_refused() {
    for account in ["mintswarm", "MintSwarm"] {
        let mut parts = stand_in();
        parts.installations = vec![
            installation(7, "mintswarm", AppRole::Keeper),
            installation(8, account, AppRole::Keeper),
        ];
        let error = ProjectRecord::new(parts).expect_err("a role held twice");
        assert_eq!(
            error,
            ProjectRecordError::DuplicateRoleInstallation {
                host: Host::Github,
                account: Login(account.into()),
                role: AppRole::Keeper,
            }
        );
        let text = error.to_string();
        assert!(
            text.contains("github") && text.contains(account) && text.contains("keeper"),
            "{text}"
        );
    }
}

#[test]
fn installations_with_different_roles_share_an_account() {
    let mut parts = stand_in();
    parts.installations = vec![
        installation(7, "mintswarm", AppRole::Bee),
        installation(8, "mintswarm", AppRole::Keeper),
    ];
    let record = ProjectRecord::new(parts).expect("a record");
    assert_eq!(record.installations()[0].role, AppRole::Bee);
    let mut parts = stand_in();
    parts.installations = vec![
        installation(7, "mintswarm", AppRole::Bee),
        installation(8, "mintswarm", AppRole::SignIn),
    ];
    let record = ProjectRecord::new(parts).expect("a record");
    assert_eq!(record.installations()[1].role, AppRole::SignIn);
}

#[test]
fn an_installation_always_names_its_role() {
    let role: AppRole = installation(7, "mintswarm", AppRole::Bee).role;
    assert_eq!(role, AppRole::Bee);
}

#[test]
fn app_roles_have_their_design_names() {
    let names: Vec<&str> = AppRole::ALL.iter().map(|role| role.as_str()).collect();
    assert_eq!(names, ["bee", "keeper", "sign-in"]);
}

#[test]
fn mapping_name_follows_the_tracker_key_rule() {
    for refused in ["", ".x", "a/b", "a\0b"] {
        let mapping = MappingName::new(refused).expect_err(refused);
        let tracker = TrackerKey::new(refused).expect_err(refused);
        assert_eq!(mapping.name, refused);
        assert_eq!(mapping.message, tracker.message, "{refused:?}");
        assert!(
            mapping.to_string().contains("is not a mapping name"),
            "{mapping}"
        );
        assert!(refused.parse::<MappingName>().is_err(), "{refused:?}");
    }
    let name = MappingName::new("default").expect("a mapping name");
    assert_eq!(name.as_str(), "default");
    assert_eq!(name.to_string(), "default");
    assert_eq!("default".parse::<MappingName>(), Ok(name.clone()));
    let json = serde_json::to_string(&name).expect("serialised");
    assert_eq!(json, "\"default\"");
    assert_eq!(
        serde_json::from_str::<MappingName>(&json).expect("deserialised"),
        name
    );
    assert!(serde_json::from_str::<MappingName>("\"a/b\"").is_err());
}

#[test]
fn a_draft_without_settings_is_accepted_and_makes_no_record() {
    let mut parts = stand_in();
    parts.settings = None;
    let draft = ProjectDraft::new(parts.clone()).expect("a draft");
    assert_eq!(draft.settings(), None);
    assert_eq!(draft.id(), &ProjectId("mintswarm".into()));
    let error = draft.into_record().expect_err("no settings location");
    assert_eq!(error, ProjectRecordError::SettingsLocationMissing);
    assert!(error.to_string().contains("locations.settings"), "{error}");
    assert_eq!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::SettingsLocationMissing)
    );
}

#[test]
fn a_draft_with_settings_makes_the_record_new_makes() {
    let draft = ProjectDraft::new(stand_in()).expect("a draft");
    assert_eq!(
        draft.settings(),
        Some(&location(REPO, "master", ".mintswarm"))
    );
    let record = draft.into_record().expect("a record");
    assert_eq!(record, ProjectRecord::new(stand_in()).expect("a record"));
    assert_eq!(record.settings(), &location(REPO, "master", ".mintswarm"));
}

#[test]
fn a_draft_refuses_an_invalid_settings_path() {
    let mut parts = stand_in();
    parts.settings.as_mut().expect("a settings location").path = "../x".into();
    assert!(matches!(
        ProjectDraft::new(parts),
        Err(ProjectRecordError::InvalidLocationPath(_))
    ));
}
