//! The parsing of a project record's parts that both of its readers share: the `projects:`
//! entries of `mintswarm.yaml` ([`crate::plane`]) and the project setup file ([`crate::setup`]).
//!
//! Each function refuses a value at its own key path. The readers differ only in which keys they
//! allow and which they require, which the callers pass in: a key a reader does not allow is
//! refused by [`only_keys`] before any value is read, so an optional key such as `host` or
//! `installation_id` takes its default for a reader that does not allow it.

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, MappingName, RepoKey, TrackerKey};
use mintswarm_domain::project::{AppRole, Location, MemoryBackend, MemoryStore, TrackerRole};
use mintswarm_domain::vcs::BranchName;
use serde_json::{Map, Value};

use crate::{Error, Path};

/// The memory store's branch when `memories.branch` is absent and the reader has a default.
pub const DEFAULT_MEMORY_BRANCH: &str = "mintswarm-memories";

/// The value of `key` in `map`, refused at `path.key` when it is missing.
pub(crate) fn field<'a>(
    map: &'a Map<String, Value>,
    path: &Path,
    key: &str,
) -> Result<&'a Value, Error> {
    map.get(key)
        .ok_or_else(|| Error::schema(&path.key(key), "is missing"))
}

/// `value` as a mapping.
pub(crate) fn mapping<'a>(value: &'a Value, path: &Path) -> Result<&'a Map<String, Value>, Error> {
    value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))
}

/// `value` as a sequence, possibly empty.
pub(crate) fn sequence<'a>(value: &'a Value, path: &Path) -> Result<&'a Vec<Value>, Error> {
    value
        .as_array()
        .ok_or_else(|| Error::schema(path, "must be a sequence"))
}

/// `value` as a string.
pub(crate) fn string<'a>(value: &'a Value, path: &Path) -> Result<&'a str, Error> {
    value
        .as_str()
        .ok_or_else(|| Error::schema(path, "must be a string"))
}

/// Refuses the first key of `map` that is not one of `keys`, at its path.
pub(crate) fn only_keys(map: &Map<String, Value>, path: &Path, keys: &[&str]) -> Result<(), Error> {
    match map.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(key) => Err(Error::schema(&path.key(key), "unknown key")),
        None => Ok(()),
    }
}

/// `value` as a valid branch name.
pub(crate) fn branch(value: &Value, path: &Path) -> Result<BranchName, Error> {
    let name = string(value, path)?;
    if !BranchName::is_valid(name) {
        return Err(Error::schema(path, "is not a valid branch name"));
    }
    Ok(BranchName(name.to_owned()))
}

/// `required_ci` of the repository entry `map` at `path`, `None` when absent: a list, possibly
/// empty, of non-empty check names. A value that is not a list is refused at `required_ci`, then
/// each item in order at `required_ci[i]`, when it is not a string or is empty.
pub(crate) fn required_ci(
    map: &Map<String, Value>,
    path: &Path,
) -> Result<Option<Vec<String>>, Error> {
    let Some(value) = map.get("required_ci") else {
        return Ok(None);
    };
    let list_path = path.key("required_ci");
    let items = value
        .as_array()
        .ok_or_else(|| Error::schema(&list_path, "must be a list"))?;
    let mut names = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let item_path = list_path.index(i);
        let name = string(item, &item_path)?;
        if name.is_empty() {
            return Err(Error::schema(&item_path, "must not be empty"));
        }
        names.push(name.to_owned());
    }
    Ok(Some(names))
}

/// `value` as a repository locator, `owner/name`.
pub(crate) fn owner_and_name(value: &Value, path: &Path) -> Result<String, Error> {
    let repo = string(value, path)?;
    if !is_owner_and_name(repo) {
        return Err(Error::schema(path, "must be owner/name"));
    }
    Ok(repo.to_owned())
}

/// Whether `repo` is `owner/name`: two non-empty parts without whitespace, split by one `/`.
pub(crate) fn is_owner_and_name(repo: &str) -> bool {
    match repo.split_once('/') {
        Some((owner, name)) => [owner, name]
            .iter()
            .all(|part| !part.is_empty() && !part.contains(['/', ' ', '\t', '\n', '\r'])),
        None => false,
    }
}

/// Whether `path` names a directory of a repository, as the project record reads it: empty for
/// its root, or `/`-separated segments none of which is empty, `.` or `..`.
pub(crate) fn is_location_path(path: &str) -> bool {
    path.is_empty()
        || path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

/// The host under `key` of `map`, `github` when absent.
pub(crate) fn host(map: &Map<String, Value>, path: &Path, key: &str) -> Result<Host, Error> {
    match map.get(key) {
        None => Ok(Host::Github),
        Some(Value::String(host)) if host == Host::Github.name() => Ok(Host::Github),
        Some(_) => Err(Error::schema(&path.key(key), "must be github")),
    }
}

/// `installation_id` of `map`, when given: a positive integer.
pub(crate) fn optional_installation(
    map: &Map<String, Value>,
    path: &Path,
) -> Result<Option<InstallationId>, Error> {
    map.get("installation_id")
        .map(|value| positive(value, &path.key("installation_id")).map(InstallationId))
        .transpose()
}

/// `value` as a positive integer within `i64`.
pub(crate) fn positive(value: &Value, path: &Path) -> Result<i64, Error> {
    value
        .as_i64()
        .filter(|&number| number > 0)
        .ok_or_else(|| Error::schema(path, "must be a positive integer"))
}

/// The repo key under `repo_key` of `map`.
pub(crate) fn repo_key(map: &Map<String, Value>, path: &Path) -> Result<RepoKey, Error> {
    let key_path = path.key("repo_key");
    RepoKey::new(string(field(map, path, "repo_key")?, &key_path)?)
        .map_err(|error| Error::schema(&key_path, format!("is not a repo key: {}", error.message)))
}

/// The tracker key under `key` of `map`.
pub(crate) fn tracker_key(
    map: &Map<String, Value>,
    path: &Path,
    key: &str,
) -> Result<TrackerKey, Error> {
    let key_path = path.key(key);
    TrackerKey::new(string(field(map, path, key)?, &key_path)?).map_err(|error| {
        Error::schema(
            &key_path,
            format!("is not a tracker key: {}", error.message),
        )
    })
}

/// `role` of the tracker entry `map` at `path`: `tracking` or `source`, `tracking` when absent.
pub(crate) fn tracker_role(map: &Map<String, Value>, path: &Path) -> Result<TrackerRole, Error> {
    let Some(value) = map.get("role") else {
        return Ok(TrackerRole::Tracking);
    };
    let role_path = path.key("role");
    let role = string(value, &role_path)?;
    TrackerRole::ALL
        .iter()
        .copied()
        .find(|known| known.as_str() == role)
        .ok_or_else(|| Error::schema(&role_path, "must be tracking or source"))
}

/// `mapping` of the tracker entry `map` at `path`, a [`MappingName`]: `default` names it when
/// absent, and without a default it is required.
pub(crate) fn mapping_name(
    map: &Map<String, Value>,
    path: &Path,
    default: Option<&str>,
) -> Result<MappingName, Error> {
    let mapping_path = path.key("mapping");
    let name = match (map.get("mapping"), default) {
        (Some(value), _) => string(value, &mapping_path)?,
        (None, Some(default)) => default,
        (None, None) => return Err(Error::schema(&mapping_path, "is missing")),
    };
    MappingName::new(name).map_err(|error| {
        Error::schema(
            &mapping_path,
            format!("is not a mapping name: {}", error.message),
        )
    })
}

/// `target` of the tracker entry `map` at `path`, when given: a [`TrackerKey`]. Whether it suits
/// the tracker's role is checked against the whole record, not here.
pub(crate) fn optional_target(
    map: &Map<String, Value>,
    path: &Path,
) -> Result<Option<TrackerKey>, Error> {
    if !map.contains_key("target") {
        return Ok(None);
    }
    tracker_key(map, path, "target").map(Some)
}

/// `role` of the installation entry `map` at `path`, when given: `bee`, `keeper` or `sign-in`.
pub(crate) fn optional_app_role(
    map: &Map<String, Value>,
    path: &Path,
) -> Result<Option<AppRole>, Error> {
    let Some(value) = map.get("role") else {
        return Ok(None);
    };
    let role_path = path.key("role");
    let role = string(value, &role_path)?;
    AppRole::ALL
        .iter()
        .copied()
        .find(|known| known.as_str() == role)
        .map(Some)
        .ok_or_else(|| Error::schema(&role_path, "must be bee, keeper or sign-in"))
}

/// A location at `path`: a mapping of `repo` (`owner/name`), `ref` (a valid branch name) and
/// `path` (empty or a relative path), all required, and `host` (`github` when absent) and
/// `installation_id` (optional), each read only when `keys` allows it. Checked in that order.
pub(crate) fn location(value: &Value, path: &Path, keys: &[&str]) -> Result<Location, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, keys)?;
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
        host: host(map, path, "host")?,
        repository,
        git_ref,
        path: dir.to_owned(),
        installation_id: optional_installation(map, path)?,
    })
}

/// A memory store at `path`: a mapping of `backend` (`github-branch`), `repo` (`owner/name`),
/// `host` (`github`), `branch` (a valid branch name) and `installation_id` (optional), each read
/// only when `keys` allows it, checked in that order.
///
/// With `defaults`, an absent `backend` is `github-branch`, an absent `repo` and `host` are the
/// default location's, and an absent `branch` is [`DEFAULT_MEMORY_BRANCH`]. Without, `backend`,
/// `repo` and `branch` are required and `host` is `github` when absent.
pub(crate) fn memories(
    value: &Value,
    path: &Path,
    keys: &[&str],
    defaults: Option<&Location>,
) -> Result<MemoryStore, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, keys)?;
    let missing = |key: &str| Error::schema(&path.key(key), "is missing");
    let backend = match (map.get("backend"), defaults) {
        (Some(value), _) => {
            let backend_path = path.key("backend");
            let backend = string(value, &backend_path)?;
            MemoryBackend::ALL
                .iter()
                .copied()
                .find(|known| known.as_str() == backend)
                .ok_or_else(|| Error::schema(&backend_path, "must be github-branch"))?
        }
        (None, Some(_)) => MemoryBackend::GithubBranch,
        (None, None) => return Err(missing("backend")),
    };
    let repository = match (map.get("repo"), defaults) {
        (Some(value), _) => owner_and_name(value, &path.key("repo"))?,
        (None, Some(location)) => location.repository.clone(),
        (None, None) => return Err(missing("repo")),
    };
    let host = match (map.get("host"), defaults) {
        (None, Some(location)) => location.host,
        _ => host(map, path, "host")?,
    };
    let branch = match (map.get("branch"), defaults) {
        (Some(value), _) => branch(value, &path.key("branch"))?,
        (None, Some(_)) => BranchName(DEFAULT_MEMORY_BRANCH.to_owned()),
        (None, None) => return Err(missing("branch")),
    };
    Ok(MemoryStore {
        backend,
        host,
        repository,
        branch,
        installation_id: optional_installation(map, path)?,
    })
}
