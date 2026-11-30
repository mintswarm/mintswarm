//! The project setup file: the dogfood stand-in for the project record (design #892 §4, §5.7).
//!
//! While mintswarm is dogfooded the file is `.mintswarm/dogfood/project-setup.yaml`, read from
//! the checkout, and `.mintswarm/dogfood/project-setup.py` is its one reader outside Rust. The
//! case table `tests/conformance/project-setup.json` holds both readers to the same rules. The
//! caller finds and reads the file; this module parses its text.
//!
//! Both readers walk the document in one fixed order and check the record's invariants
//! themselves, so that every refusal names an exact key path. [`ProjectRecord::new`] then runs
//! as a final guard.

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{ProjectId, RepoKey, TrackerKey};
use mintswarm_domain::project::{
    CodeRepository, Location, MemoryBackend, MemoryStore, ProjectMode, ProjectParts, ProjectRecord,
    Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::vcs::BranchName;
use serde_json::{Map, Value};

use crate::plane::is_owner_and_name;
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

/// Parse and validate a project setup file, and build the project record it describes.
///
/// The document is a mapping with six keys, each required, checked in this order:
///
/// - `project`: a non-empty string, the project's id and name.
/// - `repositories`: a non-empty list of mappings with `repo_key` (a [`RepoKey`]), `repo`
///   (`owner/name`) and `work_branch` (a valid branch name). A repo key or a `repo` already
///   given, the latter compared in ASCII lower case, is refused at the later entry.
/// - `trackers`: a non-empty list of mappings with `tracker_key` (a [`TrackerKey`]) and `repo`
///   (`owner/name`), with duplicates refused as for repositories.
/// - `locations`: a mapping with `definitions` and `settings`, each a mapping with `repo`
///   (`owner/name`), `ref` (a valid branch name) and `path` (empty, or `/`-separated segments
///   none of which is empty, `.` or `..`).
/// - `memories`: a mapping with `backend` (`github-branch`), `repo` (`owner/name`) and `branch`
///   (a valid branch name).
/// - `decision_tracker`: the tracker key of one of `trackers`.
///
/// Each mapping's type is checked first, then its keys, and any other key is refused with
/// `unknown key` at its path. A value of the wrong type is refused at its own path.
///
/// The file names none of the record's other fields, and these are filled in. They are dogfood
/// fill-ins, not settings, and the plane's own project records must not take them from here: no
/// owner, mode [`ProjectMode::Owned`], weight 1, every host [`Host::Github`], every tracker
/// [`TrackerRole::Tracking`] with mapping `default` and no field account, and no installations.
pub fn load_project_setup(text: &str) -> Result<ProjectRecord, Error> {
    let value = parse_yaml(text)?;
    let root = Path::root();
    let map = mapping(&value, &root, "the project setup must be a mapping")?;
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
    let trackers = trackers(field(map, &root, "trackers")?, &root.key("trackers"))?;
    let (definitions, settings) =
        locations(field(map, &root, "locations")?, &root.key("locations"))?;
    let memories = memories(field(map, &root, "memories")?, &root.key("memories"))?;

    let decision_path = root.key("decision_tracker");
    let decision = string(field(map, &root, "decision_tracker")?, &decision_path)?;
    let decision_tracker = TrackerKey::new(decision).map_err(|e| {
        Error::schema(
            &decision_path,
            format!("is not a tracker key: {}", e.message),
        )
    })?;
    if !trackers
        .iter()
        .any(|tracker| tracker.tracker_key == decision_tracker)
    {
        return Err(Error::schema(&decision_path, "is not one of the trackers"));
    }

    ProjectRecord::new(ProjectParts {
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
    for (i, entry) in list(value, path)?.iter().enumerate() {
        let entry_path = path.index(i);
        let map = mapping(entry, &entry_path, "must be a mapping")?;
        only_keys(map, &entry_path, &["repo_key", "repo", "work_branch"])?;
        let key_path = entry_path.key("repo_key");
        let key = string(field(map, &entry_path, "repo_key")?, &key_path)?;
        let repo_key = RepoKey::new(key)
            .map_err(|e| Error::schema(&key_path, format!("is not a repo key: {}", e.message)))?;
        let repo_path = entry_path.key("repo");
        let repo = owner_and_name(field(map, &entry_path, "repo")?, &repo_path)?;
        let branch_path = entry_path.key("work_branch");
        let work_branch = branch(field(map, &entry_path, "work_branch")?, &branch_path)?;
        if repositories.iter().any(|seen| seen.repo_key == repo_key) {
            return Err(Error::schema(&key_path, "is a repo key already given"));
        }
        if repositories
            .iter()
            .any(|seen| seen.repository.eq_ignore_ascii_case(&repo))
        {
            return Err(Error::schema(&repo_path, "is a repository already given"));
        }
        let setup = ProjectSetup::new(work_branch)
            .map_err(|_| Error::schema(&branch_path, "is not a valid branch name"))?;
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

fn trackers(value: &Value, path: &Path) -> Result<Vec<Tracker>, Error> {
    let mut trackers: Vec<Tracker> = Vec::new();
    for (i, entry) in list(value, path)?.iter().enumerate() {
        let entry_path = path.index(i);
        let map = mapping(entry, &entry_path, "must be a mapping")?;
        only_keys(map, &entry_path, &["tracker_key", "repo"])?;
        let key_path = entry_path.key("tracker_key");
        let key = string(field(map, &entry_path, "tracker_key")?, &key_path)?;
        let tracker_key = TrackerKey::new(key).map_err(|e| {
            Error::schema(&key_path, format!("is not a tracker key: {}", e.message))
        })?;
        let repo_path = entry_path.key("repo");
        let repo = owner_and_name(field(map, &entry_path, "repo")?, &repo_path)?;
        if trackers.iter().any(|seen| seen.tracker_key == tracker_key) {
            return Err(Error::schema(&key_path, "is a tracker key already given"));
        }
        if trackers
            .iter()
            .any(|seen| seen.locator.eq_ignore_ascii_case(&repo))
        {
            return Err(Error::schema(&repo_path, "is a tracker already given"));
        }
        // Dogfood fill-ins: every tracker tracks work and uses the default mapping.
        trackers.push(Tracker {
            tracker_key,
            kind: Host::Github,
            locator: repo,
            field_account: None,
            installation_id: None,
            role: TrackerRole::Tracking,
            mapping: "default".to_owned(),
        });
    }
    Ok(trackers)
}

fn locations(value: &Value, path: &Path) -> Result<(Location, Location), Error> {
    let map = mapping(value, path, "must be a mapping")?;
    only_keys(map, path, &["definitions", "settings"])?;
    let definitions = location(field(map, path, "definitions")?, &path.key("definitions"))?;
    let settings = location(field(map, path, "settings")?, &path.key("settings"))?;
    Ok((definitions, settings))
}

fn location(value: &Value, path: &Path) -> Result<Location, Error> {
    let map = mapping(value, path, "must be a mapping")?;
    only_keys(map, path, &["repo", "ref", "path"])?;
    let repository = owner_and_name(field(map, path, "repo")?, &path.key("repo"))?;
    let git_ref = branch(field(map, path, "ref")?, &path.key("ref"))?;
    let dir_path = path.key("path");
    let dir = string(field(map, path, "path")?, &dir_path)?;
    if !is_location_path(dir) {
        return Err(Error::schema(
            &dir_path,
            "is not empty or a relative path without empty, `.` or `..` segments",
        ));
    }
    Ok(Location {
        host: Host::Github,
        repository,
        git_ref,
        path: dir.to_owned(),
        installation_id: None,
    })
}

fn memories(value: &Value, path: &Path) -> Result<MemoryStore, Error> {
    let map = mapping(value, path, "must be a mapping")?;
    only_keys(map, path, &["backend", "repo", "branch"])?;
    let backend_path = path.key("backend");
    let backend = string(field(map, path, "backend")?, &backend_path)?;
    let backend = match backend {
        "github-branch" => MemoryBackend::GithubBranch,
        _ => return Err(Error::schema(&backend_path, "must be github-branch")),
    };
    let repository = owner_and_name(field(map, path, "repo")?, &path.key("repo"))?;
    let branch = branch(field(map, path, "branch")?, &path.key("branch"))?;
    Ok(MemoryStore {
        backend,
        host: Host::Github,
        repository,
        branch,
        installation_id: None,
    })
}

/// The value of `key` in `map`, refused at `path.key` when it is missing.
fn field<'a>(map: &'a Map<String, Value>, path: &Path, key: &str) -> Result<&'a Value, Error> {
    map.get(key)
        .ok_or_else(|| Error::schema(&path.key(key), "is missing"))
}

fn string<'a>(value: &'a Value, path: &Path) -> Result<&'a str, Error> {
    value
        .as_str()
        .ok_or_else(|| Error::schema(path, "must be a string"))
}

/// A non-empty list.
fn list<'a>(value: &'a Value, path: &Path) -> Result<&'a Vec<Value>, Error> {
    let items = value
        .as_array()
        .ok_or_else(|| Error::schema(path, "must be a list"))?;
    if items.is_empty() {
        return Err(Error::schema(path, "must not be empty"));
    }
    Ok(items)
}

fn branch(value: &Value, path: &Path) -> Result<BranchName, Error> {
    let name = string(value, path)?;
    if !BranchName::is_valid(name) {
        return Err(Error::schema(path, "is not a valid branch name"));
    }
    Ok(BranchName(name.to_owned()))
}

/// A repository locator: `owner/name`, as the plane config reads it.
fn owner_and_name(value: &Value, path: &Path) -> Result<String, Error> {
    let repo = string(value, path)?;
    if !is_owner_and_name(repo) {
        return Err(Error::schema(path, "must be owner/name"));
    }
    Ok(repo.to_owned())
}

/// Whether `path` names a directory of a repository, as the project record reads it: empty for
/// its root, or `/`-separated segments none of which is empty, `.` or `..`.
fn is_location_path(path: &str) -> bool {
    path.is_empty()
        || path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn mapping<'a>(
    value: &'a Value,
    path: &Path,
    message: &str,
) -> Result<&'a Map<String, Value>, Error> {
    value
        .as_object()
        .ok_or_else(|| Error::schema(path, message))
}

fn only_keys(map: &Map<String, Value>, path: &Path, keys: &[&str]) -> Result<(), Error> {
    match map.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(key) => Err(Error::schema(&path.key(key), "unknown key")),
        None => Ok(()),
    }
}
