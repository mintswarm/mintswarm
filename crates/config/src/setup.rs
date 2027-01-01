//! The project setup file: the dogfood stand-in for the project record (design #892 §4, §5.7).
//!
//! While mintswarm is dogfooded the file is `.mintswarm/dogfood/project-setup.yaml`, read from
//! the checkout, and `.mintswarm/dogfood/project-setup.py` is its one reader outside Rust. The
//! case table `tests/conformance/project-setup.json` holds both readers to the same rules. The
//! caller finds and reads the file; this module parses its text.
//!
//! Both readers walk the document in one fixed order and check the record's invariants
//! themselves, so that every refusal names an exact key path. [`ProjectDraft::new`] then runs
//! as a final guard. The file may omit the settings location until setup proposes one (§4), so
//! it loads as a [`ProjectDraft`]; [`ProjectDraft::into_record`] makes the record once it names
//! one.

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{ProjectId, TrackerKey};
use mintswarm_domain::project::{
    CodeRepository, Location, ProjectDraft, ProjectMode, ProjectParts, Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
use serde_json::Value;

use crate::record::{
    branch, field, location, mapping, mapping_name, memories, only_keys, optional_target,
    owner_and_name, repo_key, required_ci, string, tracker_key, tracker_role,
};
use crate::{Error, Path, parse_yaml};

/// The root's keys, in the order they are checked.
const ROOT_KEYS: &[&str] = &[
    "project",
    "repositories",
    "trackers",
    "locations",
    "memories",
    "decision_tracker",
];

/// The mapping a tracker entry names when it gives none.
const DEFAULT_MAPPING: &str = "default";

/// The code repositories and the trackers of a project setup file, read before the file is
/// loaded as a whole by setup's fork onboarding, which judges a file with no tracking tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupTrackers {
    /// The code repositories, in the file's order.
    pub repositories: Vec<CodeRepository>,
    /// The trackers, in the file's order, possibly none and possibly none with the tracking role.
    pub trackers: Vec<Tracker>,
}

/// Read a project setup file's `repositories` and `trackers` only, with the checks and the
/// refusals of [`load_project_setup`] for the root mapping and its keys, `project`,
/// `repositories` and each entry of `trackers`, but for two: an empty `trackers` list is
/// accepted, and the trackers are not checked as a whole, so a file with no tracking tracker
/// reads. The other keys are not read.
pub fn read_setup_trackers(text: &str) -> Result<SetupTrackers, Error> {
    let value = parse_yaml(text)?;
    let root = Path::root();
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(&root, "the project setup must be a mapping"))?;
    only_keys(map, &root, ROOT_KEYS)?;
    let project_path = root.key("project");
    let project = string(field(map, &root, "project")?, &project_path)?;
    if project.is_empty() {
        return Err(Error::schema(&project_path, "must not be empty"));
    }
    let repositories = repositories(
        field(map, &root, "repositories")?,
        &root.key("repositories"),
    )?;
    let trackers = trackers(
        field(map, &root, "trackers")?,
        &root.key("trackers"),
        Emptiness::Accepted,
    )?;
    Ok(SetupTrackers {
        repositories,
        trackers,
    })
}

/// Parse and validate a project setup file, and build the project draft it describes.
///
/// The document is a mapping with six keys, each required, checked in this order:
///
/// - `project`: a non-empty string, the project's id and name.
/// - `repositories`: a non-empty list of mappings with `repo_key` (a [`RepoKey`](mintswarm_domain::ids::RepoKey)), `repo`
///   (`owner/name`) and `work_branch` (a valid branch name), then `required_ci`, optional: a
///   list of non-empty check names that github-actions posts on every pull request into the work
///   branch, `[gates]` when absent
///   ([`DEFAULT_REQUIRED_CI`](mintswarm_domain::setup::DEFAULT_REQUIRED_CI)), and `[]` meaning
///   that no particular CI check is required. A repo key or a `repo` already given, the latter
///   compared in ASCII lower case, is refused at the later entry.
/// - `trackers`: a non-empty list of mappings with `tracker_key` (a
///   [`TrackerKey`](mintswarm_domain::ids::TrackerKey)) and `repo` (`owner/name`), both required,
///   then `role` (`tracking` or `source`, `tracking` when absent), `mapping` (a
///   [`MappingName`](mintswarm_domain::ids::MappingName), `default` when absent) and `target` (a
///   tracker key, optional), checked in that order, with duplicates refused as for repositories.
/// - `locations`: a mapping with `definitions`, required, and `settings`, optional, each a
///   mapping with `repo` (`owner/name`), `ref` (a valid branch name) and `path` (empty, or
///   `/`-separated segments none of which is empty, `.` or `..`).
/// - `memories`: a mapping with `backend` (`github-branch`), `repo` (`owner/name`) and `branch`
///   (a valid branch name).
/// - `decision_tracker`: the tracker key of one of `trackers`.
///
/// Each mapping's type is checked first, then its keys, and any other key is refused with
/// `unknown key` at its path. A value of the wrong type is refused at its own path.
///
/// After `decision_tracker`'s key, the trackers are checked as a whole, in this order: `trackers`
/// is refused when none has the tracking role; `decision_tracker` when it is not one of the
/// trackers, then when it is a source tracker; and then, tracker by tracker, `trackers[i].target`
/// when it is missing on a source tracker, given on a tracking tracker, not one of the trackers,
/// or a source tracker.
///
/// A file without `locations.settings` loads as a draft without a settings location, which
/// [`ProjectDraft::into_record`] refuses with
/// [`SettingsLocationMissing`](mintswarm_domain::project::ProjectRecordError::SettingsLocationMissing).
///
/// The file names none of the draft's other fields, and these are filled in. They are dogfood
/// fill-ins, not settings, and the plane's own project records must not take them from here: no
/// owner, mode [`ProjectMode::Owned`], weight 1, every host [`Host::Github`], no field account on
/// any tracker, and no installations.
pub fn load_project_setup(text: &str) -> Result<ProjectDraft, Error> {
    let value = parse_yaml(text)?;
    let root = Path::root();
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(&root, "the project setup must be a mapping"))?;
    only_keys(map, &root, ROOT_KEYS)?;

    let project_path = root.key("project");
    let project = string(field(map, &root, "project")?, &project_path)?;
    if project.is_empty() {
        return Err(Error::schema(&project_path, "must not be empty"));
    }
    let repositories = repositories(
        field(map, &root, "repositories")?,
        &root.key("repositories"),
    )?;
    let trackers = trackers(
        field(map, &root, "trackers")?,
        &root.key("trackers"),
        Emptiness::Refused,
    )?;
    let (definitions, settings) =
        locations(field(map, &root, "locations")?, &root.key("locations"))?;
    let memories = memories(
        field(map, &root, "memories")?,
        &root.key("memories"),
        MEMORY_KEYS,
        None,
    )?;

    let decision_path = root.key("decision_tracker");
    let decision_tracker = tracker_key(map, &root, "decision_tracker")?;
    if trackers
        .iter()
        .all(|tracker| tracker.role != TrackerRole::Tracking)
    {
        return Err(Error::schema(
            &root.key("trackers"),
            "has no tracker with the tracking role",
        ));
    }
    match role_of(&trackers, &decision_tracker) {
        None => return Err(Error::schema(&decision_path, "is not one of the trackers")),
        Some(TrackerRole::Source) => {
            return Err(Error::schema(&decision_path, "is a source tracker"));
        }
        Some(TrackerRole::Tracking) => {}
    }
    for (i, tracker) in trackers.iter().enumerate() {
        let target_path = root.key("trackers").index(i).key("target");
        let refusal = match (tracker.role, &tracker.target) {
            (TrackerRole::Source, None) => Some("is missing on a source tracker"),
            (TrackerRole::Tracking, Some(_)) => Some("is given on a tracking tracker"),
            (TrackerRole::Tracking, None) => None,
            (TrackerRole::Source, Some(target)) => match role_of(&trackers, target) {
                None => Some("is not one of the trackers"),
                Some(TrackerRole::Source) => Some("is a source tracker"),
                Some(TrackerRole::Tracking) => None,
            },
        };
        if let Some(refusal) = refusal {
            return Err(Error::schema(&target_path, refusal));
        }
    }

    ProjectDraft::new(ProjectParts {
        id: ProjectId(project.to_owned()),
        name: project.to_owned(),
        owner: None,
        mode: ProjectMode::Owned,
        weight: 1,
        repositories,
        trackers,
        installations: Vec::new(),
        definitions,
        settings,
        memories,
        decision_tracker,
    })
    .map_err(|e| Error::schema(&root, e.to_string()))
}

fn repositories(value: &Value, path: &Path) -> Result<Vec<CodeRepository>, Error> {
    let mut repositories: Vec<CodeRepository> = Vec::new();
    for (i, entry) in list(value, path, Emptiness::Refused)?.iter().enumerate() {
        let entry_path = path.index(i);
        let map = mapping(entry, &entry_path)?;
        only_keys(
            map,
            &entry_path,
            &["repo_key", "repo", "work_branch", "required_ci"],
        )?;
        let key_path = entry_path.key("repo_key");
        let repo_key = repo_key(map, &entry_path)?;
        let repo_path = entry_path.key("repo");
        let repo = owner_and_name(field(map, &entry_path, "repo")?, &repo_path)?;
        let branch_path = entry_path.key("work_branch");
        let work_branch = branch(field(map, &entry_path, "work_branch")?, &branch_path)?;
        let required_ci = required_ci(map, &entry_path)?;
        if repositories.iter().any(|seen| seen.repo_key == repo_key) {
            return Err(Error::schema(&key_path, "is a repo key already given"));
        }
        if repositories
            .iter()
            .any(|seen| seen.repository.eq_ignore_ascii_case(&repo))
        {
            return Err(Error::schema(&repo_path, "is a repository already given"));
        }
        let mut setup = ProjectSetup::new(work_branch)
            .map_err(|_| Error::schema(&branch_path, "is not a valid branch name"))?;
        setup.required_ci = required_ci;
        repositories.push(CodeRepository {
            repo_key,
            host: Host::Github,
            repository: repo,
            installation_id: None,
            setup,
        });
    }
    Ok(repositories)
}

fn trackers(value: &Value, path: &Path, empty: Emptiness) -> Result<Vec<Tracker>, Error> {
    let mut trackers: Vec<Tracker> = Vec::new();
    for (i, entry) in list(value, path, empty)?.iter().enumerate() {
        let entry_path = path.index(i);
        let map = mapping(entry, &entry_path)?;
        only_keys(
            map,
            &entry_path,
            &["tracker_key", "repo", "role", "mapping", "target"],
        )?;
        let key_path = entry_path.key("tracker_key");
        let tracker_key = tracker_key(map, &entry_path, "tracker_key")?;
        let repo_path = entry_path.key("repo");
        let repo = owner_and_name(field(map, &entry_path, "repo")?, &repo_path)?;
        let role = tracker_role(map, &entry_path)?;
        let mapping = mapping_name(map, &entry_path, Some(DEFAULT_MAPPING))?;
        let target = optional_target(map, &entry_path)?;
        if trackers.iter().any(|seen| seen.tracker_key == tracker_key) {
            return Err(Error::schema(&key_path, "is a tracker key already given"));
        }
        if trackers
            .iter()
            .any(|seen| seen.locator.eq_ignore_ascii_case(&repo))
        {
            return Err(Error::schema(&repo_path, "is a tracker already given"));
        }
        // Dogfood fill-ins: no tracker names a field account or an installation.
        trackers.push(Tracker {
            tracker_key,
            kind: Host::Github,
            locator: repo,
            field_account: None,
            installation_id: None,
            role,
            mapping,
            target,
        });
    }
    Ok(trackers)
}

/// The role of the tracker keyed `key` among `trackers`, or `None` when none has that key.
fn role_of(trackers: &[Tracker], key: &TrackerKey) -> Option<TrackerRole> {
    trackers
        .iter()
        .find(|tracker| &tracker.tracker_key == key)
        .map(|tracker| tracker.role)
}

fn locations(value: &Value, path: &Path) -> Result<(Location, Option<Location>), Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["definitions", "settings"])?;
    let definitions = location(
        field(map, path, "definitions")?,
        &path.key("definitions"),
        LOCATION_KEYS,
    )?;
    let settings = map
        .get("settings")
        .map(|value| location(value, &path.key("settings"), LOCATION_KEYS))
        .transpose()?;
    Ok((definitions, settings))
}

/// The keys of a `locations` entry.
const LOCATION_KEYS: &[&str] = &["repo", "ref", "path"];

/// The keys of `memories`, each required.
const MEMORY_KEYS: &[&str] = &["backend", "repo", "branch"];

/// Whether a list may be empty.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Emptiness {
    Accepted,
    Refused,
}

/// A list, refused when it is empty and `empty` says so.
fn list<'a>(value: &'a Value, path: &Path, empty: Emptiness) -> Result<&'a Vec<Value>, Error> {
    let items = value
        .as_array()
        .ok_or_else(|| Error::schema(path, "must be a list"))?;
    if items.is_empty() && empty == Emptiness::Refused {
        return Err(Error::schema(path, "must not be empty"));
    }
    Ok(items)
}
