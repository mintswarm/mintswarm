//! The GitHub host settings, the `github` mapping of `mintswarm.yaml` and of the runner config:
//! `api`, the REST base, `web`, the sign-in pages, `git`, the host git remotes are on, and
//! `ca_file`, a trusted root for that git host only. Each defaults to today's GitHub value, and
//! each file reads only the keys its process uses.

use std::path::PathBuf;

use mintswarm_domain::hosting::GitHost;
pub use mintswarm_domain::hosting::DEFAULT_GIT_HOST;
use serde_json::{Map, Value};

use crate::plane::is_http_url;
use crate::{Error, Path};

/// `github.api` when absent: GitHub's REST API.
pub const DEFAULT_GITHUB_API: &str = "https://api.github.com";
/// `github.web` when absent: GitHub's web pages.
pub const DEFAULT_GITHUB_WEB: &str = "https://github.com";

/// The key of the mapping in both files.
pub(crate) const GITHUB: &str = "github";

/// The plane's `github` mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubSettings {
    /// `api`: the REST base, an absolute `http` or `https` URL with any trailing `/` trimmed,
    /// [`DEFAULT_GITHUB_API`] when absent.
    pub api: String,
    /// `web`: the base of the sign-in pages, an absolute `http` or `https` URL with any trailing
    /// `/` trimmed, [`DEFAULT_GITHUB_WEB`] when absent.
    pub web: String,
    /// `git`: the host git remotes are on, [`DEFAULT_GIT_HOST`] when absent.
    pub git: GitHost,
}

impl Default for GithubSettings {
    fn default() -> Self {
        Self {
            api: DEFAULT_GITHUB_API.to_owned(),
            web: DEFAULT_GITHUB_WEB.to_owned(),
            git: GitHost::default(),
        }
    }
}

/// The `github` mapping at `path`, which may hold only `keys`; a null value holds no keys.
pub(crate) fn github_mapping<'a>(
    value: &'a Value,
    path: &Path,
    keys: &[&str],
) -> Result<Option<&'a Map<String, Value>>, Error> {
    let map = match value {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        _ => return Err(Error::schema(path, "must be a mapping")),
    };
    if let Some(key) = map.keys().find(|key| !keys.contains(&key.as_str())) {
        return Err(Error::schema(&path.key(key), "unknown key"));
    }
    Ok(Some(map))
}

/// The plane's `github` mapping at `path`, each missing key at its default.
pub(crate) fn plane_github(value: &Value, path: &Path) -> Result<GithubSettings, Error> {
    let mut settings = GithubSettings::default();
    let Some(map) = github_mapping(value, path, &["api", "web", "git"])? else {
        return Ok(settings);
    };
    if let Some(value) = map.get("api") {
        settings.api = base_url(value, &path.key("api"))?;
    }
    if let Some(value) = map.get("web") {
        settings.web = base_url(value, &path.key("web"))?;
    }
    if let Some(value) = map.get("git") {
        settings.git = git_host(value, &path.key("git"))?;
    }
    Ok(settings)
}

/// An `api` or `web` base: an absolute `http` or `https` URL, with any trailing `/` trimmed.
pub(crate) fn base_url(value: &Value, path: &Path) -> Result<String, Error> {
    match value {
        Value::String(url) if is_http_url(url) => Ok(url.trim_end_matches('/').to_owned()),
        _ => Err(Error::schema(path, "must be an absolute http or https URL")),
    }
}

/// A `git` host, checked against [`GitHost::parse`]'s grammar.
pub(crate) fn git_host(value: &Value, path: &Path) -> Result<GitHost, Error> {
    let text = value
        .as_str()
        .ok_or_else(|| Error::schema(path, "must be a string, hostname[:port]"))?;
    GitHost::parse(text).map_err(|error| Error::schema(path, error.to_string()))
}

/// A `ca_file`: a non-empty path with no newline and no NUL, kept as written.
pub(crate) fn ca_file(value: &Value, path: &Path) -> Result<PathBuf, Error> {
    value
        .as_str()
        .filter(|text| !text.is_empty() && !text.contains(['\n', '\r', '\0']))
        .map(PathBuf::from)
        .ok_or_else(|| {
            Error::schema(
                path,
                "must be a non-empty path with no newline and no NUL character",
            )
        })
}
