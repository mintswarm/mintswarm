//! The control plane's settings, `mintswarm.yaml`: the address `mintswarm-server serve` listens
//! on, the database it keeps its state in, the projects it serves, and how it polls GitHub's
//! status page.
//!
//! A fixed set of environment variables overrides keys of the file, each also in a `_FILE` form
//! that names a file holding the value. The database URL and password are secrets: neither the
//! loaded settings nor any error shows them.
//!
//! The caller finds and reads the file; this module parses its text.

use std::ffi::OsString;
use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

pub use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{GitHubUserId, InstallationId, ProjectId, RepoKey, TrackerKey};
use mintswarm_domain::project::{
    CodeRepository, Installation, Location, MemoryBackend, MemoryStore, Owner, OwnerKind,
    ProjectMode, ProjectParts, ProjectRecord, Tracker, TrackerRole,
};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use serde_json::{Map, Value};

use crate::{Error, Path, parse_yaml};

/// The variable that overrides `listen`.
pub const LISTEN_ENV: &str = "MINTSWARM_LISTEN";
/// The variable that overrides `database.url`.
pub const DATABASE_URL_ENV: &str = "MINTSWARM_DATABASE_URL";
/// The variable that overrides `database.password`.
pub const DATABASE_PASSWORD_ENV: &str = "MINTSWARM_DATABASE_PASSWORD";
/// The suffix of the form of an override variable that names a file holding the value.
pub const FILE_SUFFIX: &str = "_FILE";
/// `github_status.interval` when absent: one poll a minute.
pub const DEFAULT_GITHUB_STATUS_INTERVAL: Duration = Duration::from_secs(60);
/// The longest `github_status.interval`: one day.
pub const MAX_GITHUB_STATUS_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// `github_status.endpoint` when absent: GitHub's status page components.
pub const DEFAULT_GITHUB_STATUS_ENDPOINT: &str =
    "https://www.githubstatus.com/api/v2/components.json";

/// A text that is never shown: its `Debug` gives `Secret(<redacted>)`, and it has no `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// A secret holding `text`.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The text, for the one place that uses it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The validated `mintswarm.yaml`, with the overrides applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaneConfig {
    /// `listen`: the address `serve` listens on.
    pub listen: SocketAddr,
    /// `database`: where the plane keeps its state.
    pub database: DatabaseSettings,
    /// `projects`: the projects the plane serves, each a checked record, in the file's order.
    pub projects: Vec<ProjectRecord>,
    /// `github_status`: how the plane polls GitHub's status page, the defaults when absent.
    pub github_status: GithubStatusSettings,
}

/// `github_status`: the poll of GitHub's status page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubStatusSettings {
    /// `interval`: the time between two polls, whole seconds from 1 to
    /// [`MAX_GITHUB_STATUS_INTERVAL`], [`DEFAULT_GITHUB_STATUS_INTERVAL`] when absent.
    pub interval: Duration,
    /// `endpoint`: the components URL, an absolute `http` or `https` URL,
    /// [`DEFAULT_GITHUB_STATUS_ENDPOINT`] when absent.
    pub endpoint: String,
}

impl Default for GithubStatusSettings {
    fn default() -> Self {
        Self {
            interval: DEFAULT_GITHUB_STATUS_INTERVAL,
            endpoint: DEFAULT_GITHUB_STATUS_ENDPOINT.to_owned(),
        }
    }
}

/// `database`: the Postgres connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseSettings {
    /// `database.url`: a Postgres connection string, URL or key-value form.
    pub url: Secret,
    /// `database.password`: replaces the URL's password when given.
    pub password: Option<Secret>,
}

/// An override's value and the variable it came from.
struct Override {
    value: String,
    source: String,
}

/// Parse and validate `mintswarm.yaml`, applying the environment overrides that `lookup` gives.
///
/// The keys are `listen` (an address and port, such as `127.0.0.1:8080`, required),
/// `database`, a mapping of `url` (a non-empty Postgres connection string, required) and
/// `password` (a non-empty string, optional), `projects`, a sequence of project entries, each
/// parsed into a checked [`ProjectRecord`] with a `project_id` unique in the
/// file, and `github_status`, a mapping of `interval` (whole seconds from 1 to
/// [`MAX_GITHUB_STATUS_INTERVAL`], default [`DEFAULT_GITHUB_STATUS_INTERVAL`]) and `endpoint` (an
/// absolute `http` or `https` URL, default [`DEFAULT_GITHUB_STATUS_ENDPOINT`]). Any other key is
/// rejected. An empty text holds no keys.
///
/// A project entry is a mapping of `project_id` (required), `name`, `owner`, `weight`,
/// `installations`, `repositories` (each with its `work_branch`), `trackers`, `locations`
/// (`definitions` and `settings`), `memories` and `decision_tracker`; it has no top-level `repo`
/// or `work_branch`, and its `mode` is not a key. A record that breaks one of
/// [`ProjectRecord::new`]'s invariants is refused at the entry's path.
///
/// [`LISTEN_ENV`], [`DATABASE_URL_ENV`] and [`DATABASE_PASSWORD_ENV`] override `listen`,
/// `database.url` and `database.password`. Each may instead be given with [`FILE_SUFFIX`], as
/// the path of a file that holds the value, with one trailing newline removed. Required keys
/// are checked after the overrides, so a value given only by an override is enough.
///
/// An override that cannot be used is [`Error::Schema`] with the variable's name as its path:
/// both forms of one variable set, an empty or non-UTF-8 value, a file that cannot be read or is
/// empty, and a [`LISTEN_ENV`] value that is not an address. No error quotes a value, only key
/// and variable names, so neither the database URL nor the password can appear in one. The
/// exceptions are under `projects`: an invalid `work_branch`, refused with [`SetupError`]'s own
/// text, and a record refused with [`ProjectRecordError`]'s, which quote branch names, keys and
/// repositories, none of them secret.
///
/// [`SetupError`]: mintswarm_domain::setup::SetupError
/// [`ProjectRecordError`]: mintswarm_domain::project::ProjectRecordError
pub fn load_plane_config(
    text: &str,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<PlaneConfig, Error> {
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        parse_yaml(text).map_err(redact_database)?
    };
    let root = Path::root();
    let empty = Map::new();
    let map = match &value {
        Value::Object(map) => map,
        // An empty file, or one whose document is null, holds no keys.
        Value::Null => &empty,
        _ => return Err(Error::schema(&root, "mintswarm.yaml must be a mapping")),
    };
    if let Some(key) = map
        .keys()
        .find(|key| !["listen", "database", "projects", "github_status"].contains(&key.as_str()))
    {
        return Err(Error::schema(&root.key(key), "unknown key"));
    }
    let database_path = root.key("database");
    let database = match map.get("database") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(database)) => database,
        Some(_) => return Err(Error::schema(&database_path, "must be a mapping")),
    };
    if let Some(key) = database
        .keys()
        .find(|key| !["url", "password"].contains(&key.as_str()))
    {
        return Err(Error::schema(&database_path.key(key), "unknown key"));
    }

    let listen_override = read_override(LISTEN_ENV, &lookup)?;
    let url_override = read_override(DATABASE_URL_ENV, &lookup)?;
    let password_override = read_override(DATABASE_PASSWORD_ENV, &lookup)?;

    let listen = match listen_override {
        Some(given) => given.value.parse().map_err(|_| Error::Schema {
            path: given.source,
            message: "must be an address and port, such as 127.0.0.1:8080".to_owned(),
        })?,
        None => listen(map.get("listen"), &root.key("listen"))?,
    };
    let url = match url_override {
        Some(given) => Secret(given.value),
        None => match database.get("url") {
            Some(Value::String(url)) if !url.is_empty() => Secret(url.clone()),
            Some(_) => {
                return Err(Error::schema(
                    &database_path.key("url"),
                    "must be a non-empty string",
                ));
            }
            None => return Err(Error::schema(&database_path.key("url"), "is missing")),
        },
    };
    let password = match password_override {
        Some(given) => Some(Secret(given.value)),
        None => match database.get("password") {
            None => None,
            Some(Value::String(password)) if !password.is_empty() => Some(Secret(password.clone())),
            Some(_) => {
                return Err(Error::schema(
                    &database_path.key("password"),
                    "must be a non-empty string",
                ));
            }
        },
    };
    let projects = match map.get("projects") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => projects(value, &root.key("projects"))?,
    };
    let github_status = match map.get("github_status") {
        None | Some(Value::Null) => GithubStatusSettings::default(),
        Some(value) => github_status(value, &root.key("github_status"))?,
    };
    Ok(PlaneConfig {
        listen,
        database: DatabaseSettings { url, password },
        projects,
        github_status,
    })
}

/// The `github_status` mapping at `path`.
fn github_status(value: &Value, path: &Path) -> Result<GithubStatusSettings, Error> {
    let map = value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))?;
    if let Some(key) = map
        .keys()
        .find(|key| !["interval", "endpoint"].contains(&key.as_str()))
    {
        return Err(Error::schema(&path.key(key), "unknown key"));
    }
    let mut settings = GithubStatusSettings::default();
    if let Some(value) = map.get("interval") {
        settings.interval = value
            .as_u64()
            .filter(|&seconds| (1..=MAX_GITHUB_STATUS_INTERVAL.as_secs()).contains(&seconds))
            .map(Duration::from_secs)
            .ok_or_else(|| {
                Error::schema(
                    &path.key("interval"),
                    format!(
                        "must be whole seconds from 1 to {}",
                        MAX_GITHUB_STATUS_INTERVAL.as_secs()
                    ),
                )
            })?;
    }
    if let Some(value) = map.get("endpoint") {
        settings.endpoint = match value {
            Value::String(url) if is_http_url(url) => url.clone(),
            _ => {
                return Err(Error::schema(
                    &path.key("endpoint"),
                    "must be an absolute http or https URL",
                ));
            }
        };
    }
    Ok(settings)
}

/// Whether `url` is an absolute `http://` or `https://` URL with a non-empty host and no
/// whitespace.
fn is_http_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    if url.contains(char::is_whitespace) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host_and_port = authority.rsplit('@').next().unwrap_or_default();
    let host = match host_and_port.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host_and_port.split(':').next().unwrap_or_default(),
    };
    !host.is_empty()
}

/// A YAML error under `database` with its message replaced, since a message may quote the
/// scalar it concerns.
fn redact_database(error: Error) -> Error {
    match error {
        Error::Yaml { path, .. } if path == "database" || path.starts_with("database.") => {
            Error::Yaml {
                path,
                message: "is not a value YAML converts; the value is not shown".to_owned(),
            }
        }
        error => error,
    }
}

/// The value of the variable `name`, or of the file `<name>_FILE` names, if either is set.
fn read_override(
    name: &str,
    lookup: &impl Fn(&str) -> Option<OsString>,
) -> Result<Option<Override>, Error> {
    let file_name = format!("{name}{FILE_SUFFIX}");
    let schema = |path: &str, message: &str| Error::Schema {
        path: path.to_owned(),
        message: message.to_owned(),
    };
    match (lookup(name), lookup(&file_name)) {
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err(schema(
            name,
            &format!("is set together with {file_name}; set only one of them"),
        )),
        (Some(value), None) => {
            let value = value
                .into_string()
                .map_err(|_| schema(name, "is not UTF-8"))?;
            if value.is_empty() {
                return Err(schema(name, "is empty"));
            }
            Ok(Some(Override {
                value,
                source: name.to_owned(),
            }))
        }
        (None, Some(path)) => {
            if path.is_empty() {
                return Err(schema(&file_name, "is empty"));
            }
            let bytes = std::fs::read(&path)
                .map_err(|_| schema(&file_name, "names a file that cannot be read"))?;
            let mut value = String::from_utf8(bytes)
                .map_err(|_| schema(&file_name, "names a file that is not UTF-8"))?;
            if value.ends_with('\n') {
                value.pop();
            }
            if value.is_empty() {
                return Err(schema(&file_name, "names an empty file"));
            }
            Ok(Some(Override {
                value,
                source: file_name,
            }))
        }
    }
}

/// `listen` from the file.
fn listen(value: Option<&Value>, path: &Path) -> Result<SocketAddr, Error> {
    match value {
        Some(Value::String(text)) => text.parse().map_err(|_| {
            Error::schema(path, "must be an address and port, such as 127.0.0.1:8080")
        }),
        Some(_) => Err(Error::schema(
            path,
            "must be an address and port, such as 127.0.0.1:8080",
        )),
        None => Err(Error::schema(path, "is missing")),
    }
}

/// The keys of a `projects` entry.
const PROJECT_KEYS: &[&str] = &[
    "project_id",
    "name",
    "owner",
    "weight",
    "installations",
    "repositories",
    "trackers",
    "locations",
    "memories",
    "decision_tracker",
];

/// The memory store's branch when `memories.branch` is absent.
pub const DEFAULT_MEMORY_BRANCH: &str = "mintswarm-memories";

/// The `projects` sequence at `path`.
fn projects(value: &Value, path: &Path) -> Result<Vec<ProjectRecord>, Error> {
    let items = value
        .as_array()
        .ok_or_else(|| Error::schema(path, "must be a sequence"))?;
    let mut records: Vec<ProjectRecord> = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let record = project_record(item, &path.index(index))?;
        if records.iter().any(|earlier| earlier.id() == record.id()) {
            return Err(Error::schema(
                &path.index(index).key("project_id"),
                "is already used by an earlier entry",
            ));
        }
        records.push(record);
    }
    Ok(records)
}

/// One project entry at `path`, as the record it describes.
///
/// The entry is a mapping of `project_id` (a non-empty string, required), `name` (a string, the
/// id when absent), `owner` (a mapping of `kind`, `person` or `organisation`, and `id`, a
/// positive integer; optional), `weight` (a positive integer within Postgres's `integer`, 1 when
/// absent), `installations` (a sequence of mappings of `host`, `github` when absent,
/// `installation_id`, a positive integer, and `account`, a non-empty string; none when absent),
/// `repositories` (a sequence of mappings of `repo_key`, `repo` as `owner/name`, `host`,
/// `installation_id`, optional, and `work_branch`, a valid branch name, required),
/// `trackers` (a non-empty sequence of mappings of `tracker_key`, `kind`, `github` when absent,
/// `repo` as `owner/name`, the tracker's locator, `field_account` and `installation_id`, both
/// optional, `role`, `tracking` or `source`, `tracking` when absent, and `mapping`, a non-empty
/// string, required), `locations` (a mapping of `definitions` and `settings`, both required, each
/// a mapping of `repo`, `host`, `ref`, a valid branch name, `path`, empty or a relative path, and
/// `installation_id`, optional), `memories` (a mapping of `backend`, `github-branch` when absent,
/// `repo`, `host`, `branch` and `installation_id`; when absent, or for each key it omits but
/// `installation_id`, the settings location's repository and host and the branch
/// [`DEFAULT_MEMORY_BRANCH`]; an absent mapping also takes the settings location's installation)
/// and `decision_tracker`, the tracker key of one of `trackers`.
///
/// Any other key is refused with `unknown key` at its path, at every level, so a top-level `repo`
/// or `work_branch` is refused. A value of the wrong type is refused at its own path, and a
/// record whose parts break one of [`ProjectRecord::new`]'s invariants is refused at the entry's
/// path, with [`ProjectRecordError`](mintswarm_domain::project::ProjectRecordError)'s text. The
/// mode is not a key: every record parsed is [`ProjectMode::Observed`], and the store keeps the
/// mode it holds.
pub(crate) fn project_record(value: &Value, path: &Path) -> Result<ProjectRecord, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, PROJECT_KEYS)?;
    let id_path = path.key("project_id");
    let id = match map.get("project_id") {
        Some(Value::String(id)) if !id.is_empty() => ProjectId(id.clone()),
        Some(_) => return Err(Error::schema(&id_path, "must be a non-empty string")),
        None => return Err(Error::schema(&id_path, "is missing")),
    };
    let name = match map.get("name") {
        None => id.0.clone(),
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(_) => {
            return Err(Error::schema(
                &path.key("name"),
                "must be a non-empty string",
            ));
        }
    };
    let owner = map
        .get("owner")
        .map(|value| owner(value, &path.key("owner")))
        .transpose()?;
    let weight = match map.get("weight") {
        None => 1,
        Some(value) => value
            .as_i64()
            .filter(|&weight| weight > 0)
            .and_then(|weight| i32::try_from(weight).ok())
            .ok_or_else(|| {
                Error::schema(
                    &path.key("weight"),
                    format!("must be an integer from 1 to {}", i32::MAX),
                )
            })?,
    };
    let installations = match map.get("installations") {
        None => Vec::new(),
        Some(value) => sequence(value, &path.key("installations"))?
            .iter()
            .enumerate()
            .map(|(index, item)| installation(item, &path.key("installations").index(index)))
            .collect::<Result<_, _>>()?,
    };
    let repositories = sequence(field(map, path, "repositories")?, &path.key("repositories"))?
        .iter()
        .enumerate()
        .map(|(index, item)| repository(item, &path.key("repositories").index(index)))
        .collect::<Result<_, _>>()?;
    let trackers_path = path.key("trackers");
    let tracker_items = sequence(field(map, path, "trackers")?, &trackers_path)?;
    if tracker_items.is_empty() {
        return Err(Error::schema(&trackers_path, "must not be empty"));
    }
    let trackers = tracker_items
        .iter()
        .enumerate()
        .map(|(index, item)| tracker(item, &trackers_path.index(index)))
        .collect::<Result<_, _>>()?;
    let locations_path = path.key("locations");
    let locations = mapping(field(map, path, "locations")?, &locations_path)?;
    only_keys(locations, &locations_path, &["definitions", "settings"])?;
    let definitions = location(
        field(locations, &locations_path, "definitions")?,
        &locations_path.key("definitions"),
    )?;
    let settings = location(
        field(locations, &locations_path, "settings")?,
        &locations_path.key("settings"),
    )?;
    let memories = match map.get("memories") {
        None => MemoryStore {
            backend: MemoryBackend::GithubBranch,
            host: settings.host,
            repository: settings.repository.clone(),
            branch: BranchName(DEFAULT_MEMORY_BRANCH.to_owned()),
            installation_id: settings.installation_id.clone(),
        },
        Some(value) => memories(value, &path.key("memories"), &settings)?,
    };
    let decision_path = path.key("decision_tracker");
    let decision_tracker = TrackerKey::new(string(
        field(map, path, "decision_tracker")?,
        &decision_path,
    )?)
    .map_err(|error| {
        Error::schema(
            &decision_path,
            format!("is not a tracker key: {}", error.message),
        )
    })?;
    ProjectRecord::new(ProjectParts {
        id,
        name,
        owner,
        mode: ProjectMode::Observed,
        weight,
        repositories,
        trackers,
        installations,
        definitions,
        settings,
        memories,
        decision_tracker,
    })
    .map_err(|error| Error::schema(path, error.to_string()))
}

/// `owner` at `path`.
fn owner(value: &Value, path: &Path) -> Result<Owner, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["kind", "id"])?;
    let kind_path = path.key("kind");
    let kind = string(field(map, path, "kind")?, &kind_path)?;
    let kind = OwnerKind::ALL
        .iter()
        .copied()
        .find(|known| known.as_str() == kind)
        .ok_or_else(|| Error::schema(&kind_path, "must be person or organisation"))?;
    let id = positive(field(map, path, "id")?, &path.key("id"))?;
    Ok(Owner {
        kind,
        id: GitHubUserId(id),
    })
}

/// One `installations` item at `path`.
fn installation(value: &Value, path: &Path) -> Result<Installation, Error> {
    let map = mapping(value, path)?;
    only_keys(map, path, &["host", "installation_id", "account"])?;
    let account_path = path.key("account");
    let account = string(field(map, path, "account")?, &account_path)?;
    if account.is_empty() {
        return Err(Error::schema(&account_path, "must not be empty"));
    }
    Ok(Installation {
        host: host(map, path, "host")?,
        id: InstallationId(positive(
            field(map, path, "installation_id")?,
            &path.key("installation_id"),
        )?),
        account: Login(account.to_owned()),
    })
}

/// One `repositories` item at `path`.
fn repository(value: &Value, path: &Path) -> Result<CodeRepository, Error> {
    let map = mapping(value, path)?;
    only_keys(
        map,
        path,
        &["repo_key", "repo", "host", "installation_id", "work_branch"],
    )?;
    let key_path = path.key("repo_key");
    let repo_key =
        RepoKey::new(string(field(map, path, "repo_key")?, &key_path)?).map_err(|error| {
            Error::schema(&key_path, format!("is not a repo key: {}", error.message))
        })?;
    let repository = owner_and_name(field(map, path, "repo")?, &path.key("repo"))?;
    let branch_path = path.key("work_branch");
    let setup = ProjectSetup::new(BranchName(
        string(field(map, path, "work_branch")?, &branch_path)?.to_owned(),
    ))
    .map_err(|error| Error::schema(&branch_path, error.to_string()))?;
    Ok(CodeRepository {
        repo_key,
        host: host(map, path, "host")?,
        repository,
        installation_id: optional_installation(map, path)?,
        setup,
    })
}

/// One `trackers` item at `path`.
fn tracker(value: &Value, path: &Path) -> Result<Tracker, Error> {
    let map = mapping(value, path)?;
    only_keys(
        map,
        path,
        &[
            "tracker_key",
            "kind",
            "repo",
            "field_account",
            "installation_id",
            "role",
            "mapping",
        ],
    )?;
    let key_path = path.key("tracker_key");
    let tracker_key = TrackerKey::new(string(field(map, path, "tracker_key")?, &key_path)?)
        .map_err(|error| {
            Error::schema(
                &key_path,
                format!("is not a tracker key: {}", error.message),
            )
        })?;
    let locator = owner_and_name(field(map, path, "repo")?, &path.key("repo"))?;
    let field_account = match map.get("field_account") {
        None => None,
        Some(Value::String(account)) if !account.is_empty() => Some(Login(account.clone())),
        Some(_) => {
            return Err(Error::schema(
                &path.key("field_account"),
                "must be a non-empty string",
            ));
        }
    };
    let role = match map.get("role") {
        None => TrackerRole::Tracking,
        Some(value) => {
            let role_path = path.key("role");
            let role = string(value, &role_path)?;
            TrackerRole::ALL
                .iter()
                .copied()
                .find(|known| known.as_str() == role)
                .ok_or_else(|| Error::schema(&role_path, "must be tracking or source"))?
        }
    };
    let mapping_path = path.key("mapping");
    let mapping_name = string(field(map, path, "mapping")?, &mapping_path)?;
    if mapping_name.is_empty() {
        return Err(Error::schema(&mapping_path, "must not be empty"));
    }
    Ok(Tracker {
        tracker_key,
        kind: host(map, path, "kind")?,
        locator,
        field_account,
        installation_id: optional_installation(map, path)?,
        role,
        mapping: mapping_name.to_owned(),
    })
}

/// A `locations` entry at `path`.
fn location(value: &Value, path: &Path) -> Result<Location, Error> {
    let map = mapping(value, path)?;
    only_keys(
        map,
        path,
        &["repo", "host", "ref", "path", "installation_id"],
    )?;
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

/// `memories` at `path`, each omitted key but `installation_id` taken from `settings` or the
/// default branch.
fn memories(value: &Value, path: &Path, settings: &Location) -> Result<MemoryStore, Error> {
    let map = mapping(value, path)?;
    only_keys(
        map,
        path,
        &["backend", "repo", "host", "branch", "installation_id"],
    )?;
    let backend = match map.get("backend") {
        None => MemoryBackend::GithubBranch,
        Some(value) => {
            let backend_path = path.key("backend");
            let backend = string(value, &backend_path)?;
            MemoryBackend::ALL
                .iter()
                .copied()
                .find(|known| known.as_str() == backend)
                .ok_or_else(|| Error::schema(&backend_path, "must be github-branch"))?
        }
    };
    let repository = match map.get("repo") {
        None => settings.repository.clone(),
        Some(value) => owner_and_name(value, &path.key("repo"))?,
    };
    let host = match map.get("host") {
        None => settings.host,
        Some(_) => host(map, path, "host")?,
    };
    let branch = match map.get("branch") {
        None => BranchName(DEFAULT_MEMORY_BRANCH.to_owned()),
        Some(value) => branch(value, &path.key("branch"))?,
    };
    Ok(MemoryStore {
        backend,
        host,
        repository,
        branch,
        installation_id: optional_installation(map, path)?,
    })
}

/// The host under `key` of `map`, `github` when absent.
fn host(map: &Map<String, Value>, path: &Path, key: &str) -> Result<Host, Error> {
    match map.get(key) {
        None => Ok(Host::Github),
        Some(Value::String(host)) if host == Host::Github.name() => Ok(Host::Github),
        Some(_) => Err(Error::schema(&path.key(key), "must be github")),
    }
}

/// `installation_id` of `map`, when given: a positive integer.
fn optional_installation(
    map: &Map<String, Value>,
    path: &Path,
) -> Result<Option<InstallationId>, Error> {
    map.get("installation_id")
        .map(|value| positive(value, &path.key("installation_id")).map(InstallationId))
        .transpose()
}

/// A positive integer within `i64`.
fn positive(value: &Value, path: &Path) -> Result<i64, Error> {
    value
        .as_i64()
        .filter(|&number| number > 0)
        .ok_or_else(|| Error::schema(path, "must be a positive integer"))
}

/// The value of `key` in `map`, refused at `path.key` when it is missing.
fn field<'a>(map: &'a Map<String, Value>, path: &Path, key: &str) -> Result<&'a Value, Error> {
    map.get(key)
        .ok_or_else(|| Error::schema(&path.key(key), "is missing"))
}

fn mapping<'a>(value: &'a Value, path: &Path) -> Result<&'a Map<String, Value>, Error> {
    value
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping"))
}

fn sequence<'a>(value: &'a Value, path: &Path) -> Result<&'a Vec<Value>, Error> {
    value
        .as_array()
        .ok_or_else(|| Error::schema(path, "must be a sequence"))
}

fn string<'a>(value: &'a Value, path: &Path) -> Result<&'a str, Error> {
    value
        .as_str()
        .ok_or_else(|| Error::schema(path, "must be a string"))
}

fn only_keys(map: &Map<String, Value>, path: &Path, keys: &[&str]) -> Result<(), Error> {
    match map.keys().find(|key| !keys.contains(&key.as_str())) {
        Some(key) => Err(Error::schema(&path.key(key), "unknown key")),
        None => Ok(()),
    }
}

fn branch(value: &Value, path: &Path) -> Result<BranchName, Error> {
    let name = string(value, path)?;
    if !BranchName::is_valid(name) {
        return Err(Error::schema(path, "is not a valid branch name"));
    }
    Ok(BranchName(name.to_owned()))
}

/// A repository locator: `owner/name`.
fn owner_and_name(value: &Value, path: &Path) -> Result<String, Error> {
    match value {
        Value::String(repo) if is_owner_and_name(repo) => Ok(repo.clone()),
        _ => Err(Error::schema(path, "must be a repository as owner/name")),
    }
}

/// Whether `path` names a directory of a repository: empty for its root, or `/`-separated
/// segments none of which is empty, `.` or `..`.
fn is_location_path(path: &str) -> bool {
    path.is_empty()
        || path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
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
