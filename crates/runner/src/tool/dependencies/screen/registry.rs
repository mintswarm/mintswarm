//! The registry side of the plan mode: the crates.io API, owners and sparse-index fetches, the
//! npm packument and `/latest` fetches, the version `cargo add` or `pnpm add` would pick, and a
//! declared package's size, author and establishment.
//!
//! Every request goes through the [`Transport`] the tool is given. Every failure is a message,
//! the reason a package is unscreened, cut by the record, or why a walk is approximate; nothing
//! here panics.

use serde_json::{Map, Value, json};

use super::record::UNAVAILABLE;
use super::review::{count, mapping};
use crate::tool::dependencies::prefetch::{
    Packument, crate_name, first_max, npm_name, quote, scalar, sort_key, version_rule,
};
use crate::tool::dependencies::transport::{Method, Transport};

/// A MiB.
const MIB: usize = 1024 * 1024;
/// The most bytes a crates.io API response may have.
const CRATES_META_CAP: usize = 32 * MIB;
/// The most bytes a sparse-index file may have.
const INDEX_CAP: usize = 32 * MIB;
/// The most bytes an npm packument may have.
const NPM_META_CAP: usize = 64 * MIB;
/// The most bytes an npm version document may have.
const NPM_VERSION_CAP: usize = 4 * MIB;
/// The prefix of every npm document URL.
const NPM_REGISTRY: &str = "https://registry.npmjs.org/";
/// The longest npm name.
const NPM_NAME_CAP: usize = 214;
/// The most owners or maintainers an author record keeps.
const OWNERS: usize = 50;

/// What the registry says of a declared package at the version the plan would bring in.
#[derive(Debug)]
pub(super) struct Found {
    /// The version.
    pub(super) version: String,
    /// `download_bytes`, `unpacked_bytes` and `file_count`.
    pub(super) size: Value,
    /// The runtime dependencies of the version.
    pub(super) direct: Vec<String>,
    /// The publisher, owners, first release, previous publisher and whether it changed.
    pub(super) author: Value,
    /// The creation date, releases, downloads, repository and last release.
    pub(super) establishment: Map<String, Value>,
    /// Whether the version is yanked (crates.io), or null.
    pub(super) yanked: Value,
    /// The version's deprecation (npm), or null.
    pub(super) deprecated: Value,
}

/// The body of `url`, at most `cap` bytes.
fn fetch(transport: &dyn Transport, url: &str, cap: usize) -> Result<Vec<u8>, String> {
    transport
        .request(Method::Get, url, cap, None)
        .map_err(|error| format!("{url}: {error}"))
}

/// The JSON document at `url`, at most `cap` bytes.
fn get_json(transport: &dyn Transport, url: &str, cap: usize) -> Result<Value, String> {
    let body = fetch(transport, url, cap)?;
    serde_json::from_slice(&body).map_err(|_| format!("{url}: not JSON"))
}

/// `value` when it is not null, else `"unavailable"`.
fn known(value: Value) -> Value {
    if value.is_null() {
        Value::from(UNAVAILABLE)
    } else {
        value
    }
}

/// Whether `value` is true as Python's `bool` reads it.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// A semver component: `0`, or ASCII digits with no leading zero, within `u64`.
fn component(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

/// Whether `text` is a non-empty run of `[0-9A-Za-z.-]`.
fn identifiers(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

/// `(major, minor, patch, prerelease)` of `text` when it is a semver version: three components,
/// then an optional `-` prerelease and an optional `+` build, each a run of `[0-9A-Za-z.-]`.
fn semver(text: &str) -> Option<(u64, u64, u64, bool)> {
    let (release, build) = match text.split_once('+') {
        Some((release, build)) => (release, Some(build)),
        None => (text, None),
    };
    if build.is_some_and(|build| !identifiers(build)) {
        return None;
    }
    let (core, prerelease) = match release.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (release, None),
    };
    if prerelease.is_some_and(|prerelease| !identifiers(prerelease)) {
        return None;
    }
    let mut parts = core.split('.');
    let major = component(parts.next()?)?;
    let minor = component(parts.next()?)?;
    let patch = component(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, prerelease.is_some()))
}

/// The release `cargo add` would pick from `releases`: the newest non-yanked non-prerelease one,
/// or the newest non-prerelease one when all are yanked, the first of equal versions winning.
fn pick<'v>(
    releases: &'v [Value],
    number: &str,
    yanked: impl Fn(&Value) -> bool,
) -> Result<&'v Value, String> {
    let version = |release: &Value| release.get(number).and_then(Value::as_str).and_then(semver);
    let stable: Vec<&Value> = releases
        .iter()
        .filter(|release| version(release).is_some_and(|(_, _, _, pre)| !pre))
        .collect();
    if stable.is_empty() {
        return Err("there is no release version".to_owned());
    }
    let unyanked: Vec<&Value> = stable
        .iter()
        .copied()
        .filter(|release| !yanked(release))
        .collect();
    let candidates = if unyanked.is_empty() {
        stable
    } else {
        unyanked
    };
    first_max(candidates, |release| {
        version(release).map(|(major, minor, patch, _)| (major, minor, patch))
    })
    .ok_or_else(|| "there is no release version".to_owned())
}

/// The sparse-index URL of the crate `name`.
pub(super) fn index_url(name: &str) -> String {
    let lower = name.to_lowercase();
    let length = lower.chars().count();
    let prefix = match length {
        0..=2 => length.to_string(),
        3 => format!("3/{}", lower.chars().take(1).collect::<String>()),
        _ => {
            let first: String = lower.chars().take(2).collect();
            let second: String = lower.chars().skip(2).take(2).collect();
            format!("{first}/{second}")
        }
    };
    format!("https://index.crates.io/{prefix}/{lower}")
}

/// The releases of the crate `name` in the sparse index, one object per non-blank line.
fn index_releases(transport: &dyn Transport, name: &str) -> Result<Vec<Value>, String> {
    let url = index_url(name);
    let body = fetch(transport, &url, INDEX_CAP)?;
    let mut releases = Vec::new();
    for line in String::from_utf8_lossy(&body).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let release: Value =
            serde_json::from_str(line).map_err(|_| format!("{url}: a line is not JSON"))?;
        if release.is_object() {
            releases.push(release);
        }
    }
    Ok(releases)
}

/// The non-dev, non-optional dependency names of an index release, `package` before `name`, each
/// once, in order.
fn runtime_crates(release: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let Some(Value::Array(deps)) = release.get("deps") else {
        return names;
    };
    for dep in deps {
        if !dep.is_object()
            || dep.get("kind").and_then(Value::as_str) == Some("dev")
            || truthy(dep.get("optional"))
        {
            continue;
        }
        let name = if truthy(dep.get("package")) {
            dep.get("package")
        } else {
            dep.get("name")
        };
        if let Some(Value::String(name)) = name
            && !names.contains(name)
        {
            names.push(name.clone());
        }
    }
    names
}

/// The runtime dependencies of the crate `name` at `version`, or at the release `cargo add` would
/// pick when `version` is `None`.
pub(super) fn crate_dependencies(
    transport: &dyn Transport,
    name: &str,
    version: Option<&str>,
) -> Result<Vec<String>, String> {
    let releases = index_releases(transport, name)?;
    let release = match version {
        None => pick(&releases, "vers", |release| {
            release.get("yanked") == Some(&Value::Bool(true))
        })?,
        Some(version) => releases
            .iter()
            .find(|release| release.get("vers").and_then(Value::as_str) == Some(version))
            .ok_or_else(|| format!("the index has no {name} {version}"))?,
    };
    Ok(runtime_crates(release))
}

/// The author record: the publisher, at most [`OWNERS`] owners sorted, the date of the
/// publisher's first release, and the previous release's publisher with `publisher_changed`,
/// which is set only when there is a previous release and both publishers are known.
fn author(
    publisher: &Value,
    owners: &[Value],
    first: Option<&Value>,
    previous: Option<&Value>,
) -> Value {
    let changed = match previous {
        Some(previous) if !publisher.is_null() && !previous.is_null() => {
            Value::Bool(previous != publisher)
        }
        _ => Value::Null,
    };
    let mut names: Vec<String> = owners
        .iter()
        .take(OWNERS)
        .filter_map(|owner| owner.as_str().map(ToOwned::to_owned))
        .collect();
    names.sort();
    json!({
        "publisher": known(publisher.clone()),
        "owners": names,
        "publisher_first_release": known(scalar(first)),
        "previous_publisher": previous.map_or(Value::Null, |previous| known(previous.clone())),
        "publisher_changed": changed,
    })
}

/// The crate `name` at the version `cargo add` would pick.
pub(super) fn screen_crate(transport: &dyn Transport, name: &str) -> Result<Found, String> {
    if !crate_name(name) {
        return Err("the name breaks the crates.io name rule".to_owned());
    }
    let api = format!("https://crates.io/api/v1/crates/{}", quote(name));
    let meta = get_json(transport, &api, CRATES_META_CAP)?;
    let owners = get_json(transport, &format!("{api}/owners"), CRATES_META_CAP)?;
    let meta = mapping(Some(&meta));
    let info = mapping(meta.get("crate"));
    let versions: Vec<Value> = match meta.get("versions") {
        Some(Value::Array(versions)) if !versions.is_empty() => versions
            .iter()
            .filter(|v| v.is_object() && v.get("num").is_some_and(Value::is_string))
            .cloned()
            .collect(),
        _ => return Err("the crates.io response has no versions".to_owned()),
    };
    let chosen = pick(&versions, "num", |release| {
        release.get("yanked") == Some(&Value::Bool(true))
    })?;
    let version = chosen
        .get("num")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !version_rule(&version) {
        return Err("the version breaks the version rule".to_owned());
    }
    let by = |release: &Value| scalar(mapping(release.get("published_by")).get("login"));
    let created = |release: &Value| sort_key(release.get("created_at"));
    let mut by_date: Vec<&Value> = versions.iter().collect();
    by_date.sort_by_key(|release| created(release));
    let publisher = by(chosen);
    let chosen_at = created(chosen);
    let previous = by_date
        .iter()
        .rev()
        .find(|release| created(release) < chosen_at)
        .map(|release| by(release));
    let first = by_date
        .iter()
        .find(|release| !publisher.is_null() && by(release) == publisher)
        .map(|release| release.get("created_at").cloned().unwrap_or(Value::Null));
    let owners: Vec<Value> = match mapping(Some(&owners)).get("users") {
        Some(Value::Array(users)) => users
            .iter()
            .filter(|user| user.is_object())
            .map(|user| scalar(user.get("login")))
            .collect(),
        _ => Vec::new(),
    };
    let direct = crate_dependencies(transport, name, Some(&version))?;
    let mut establishment = Map::new();
    establishment.insert("created".to_owned(), known(scalar(info.get("created_at"))));
    establishment.insert("releases".to_owned(), Value::from(versions.len()));
    establishment.insert("downloads".to_owned(), count(info.get("downloads")));
    establishment.insert("repository".to_owned(), scalar(info.get("repository")));
    establishment.insert(
        "last_release".to_owned(),
        known(scalar(
            by_date.last().and_then(|last| last.get("created_at")),
        )),
    );
    Ok(Found {
        size: json!({
            "download_bytes": count(chosen.get("crate_size")),
            "unpacked_bytes": UNAVAILABLE,
            "file_count": UNAVAILABLE,
        }),
        author: author(&publisher, &owners, first.as_ref(), previous.as_ref()),
        yanked: Value::Bool(chosen.get("yanked") == Some(&Value::Bool(true))),
        deprecated: Value::Null,
        version,
        direct,
        establishment,
    })
}

/// The npm document URL of the package `name`.
fn npm_url(name: &str) -> String {
    format!("{NPM_REGISTRY}{}", name.replace('/', "%2f"))
}

/// The sorted dependency names of the npm package `name` at its `latest` version.
pub(super) fn npm_dependencies(
    transport: &dyn Transport,
    name: &str,
) -> Result<Vec<String>, String> {
    let release = get_json(
        transport,
        &format!("{}/latest", npm_url(name)),
        NPM_VERSION_CAP,
    )?;
    let mut names: Vec<String> = mapping(mapping(Some(&release)).get("dependencies"))
        .keys()
        .cloned()
        .collect();
    names.sort();
    Ok(names)
}

/// The npm package `name` at its `dist-tags.latest`, the version `pnpm add` would pick.
pub(super) fn screen_npm(transport: &dyn Transport, name: &str) -> Result<Found, String> {
    if name.chars().count() > NPM_NAME_CAP || !npm_name(name) {
        return Err("the name breaks the npm name rule".to_owned());
    }
    let url = npm_url(name);
    let body = fetch(transport, &url, NPM_META_CAP)?;
    let packument: Packument =
        serde_json::from_slice(&body).map_err(|_| format!("{url}: not JSON"))?;
    let versions = &packument.versions;
    let times = mapping(packument.rest.get("time"));
    let release_of = |number: &str| {
        versions
            .iter()
            .find(|(key, _)| key == number)
            .map(|(_, value)| value)
    };
    let version = match mapping(packument.rest.get("dist-tags")).get("latest") {
        Some(Value::String(version)) if version_rule(version) => version.clone(),
        _ => return Err("the packument has no valid dist-tags.latest".to_owned()),
    };
    let Some(release) = release_of(&version).filter(|release| release.is_object()) else {
        return Err(format!("version {version} is not in the packument"));
    };
    let dist = mapping(release.get("dist"));
    let by =
        |number: &str| scalar(mapping(mapping(release_of(number)).get("_npmUser")).get("name"));
    let time_of = |number: &str| times.get(number).and_then(Value::as_str);
    // Stable, so equal times keep the packument's order.
    let mut by_date: Vec<&str> = versions
        .iter()
        .map(|(key, _)| key.as_str())
        .filter(|key| time_of(key).is_some())
        .collect();
    by_date.sort_by_key(|key| time_of(key));
    let publisher = by(&version);
    let chosen_at = sort_key(times.get(&version));
    let previous = by_date
        .iter()
        .rev()
        .find(|key| time_of(key).is_some_and(|time| time < chosen_at.as_str()))
        .map(|key| by(key));
    let first = by_date
        .iter()
        .find(|key| !publisher.is_null() && by(key) == publisher)
        .and_then(|key| times.get(*key));
    let maintainers: Vec<Value> = match packument.rest.get("maintainers") {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.is_object())
            .map(|item| scalar(item.get("name")))
            .collect(),
        _ => Vec::new(),
    };
    let repository = if truthy(release.get("repository")) {
        release.get("repository")
    } else {
        packument.rest.get("repository")
    };
    let repository = match repository {
        Some(object @ Value::Object(_)) => scalar(object.get("url")),
        other => scalar(other),
    };
    let deprecated = match release.get("deprecated") {
        given if !truthy(given) => Value::Null,
        Some(text @ Value::String(_)) => scalar(Some(text)),
        _ => Value::from("deprecated"),
    };
    let mut direct: Vec<String> = mapping(release.get("dependencies"))
        .keys()
        .cloned()
        .collect();
    direct.sort();
    let mut establishment = Map::new();
    establishment.insert("created".to_owned(), known(scalar(times.get("created"))));
    establishment.insert("releases".to_owned(), Value::from(versions.len()));
    establishment.insert("downloads".to_owned(), Value::from(UNAVAILABLE));
    establishment.insert("repository".to_owned(), repository);
    establishment.insert(
        "last_release".to_owned(),
        known(scalar(by_date.last().and_then(|last| times.get(*last)))),
    );
    Ok(Found {
        size: json!({
            "download_bytes": UNAVAILABLE,
            "unpacked_bytes": count(dist.get("unpackedSize")),
            "file_count": count(dist.get("fileCount")),
        }),
        author: author(&publisher, &maintainers, first, previous.as_ref()),
        yanked: Value::Null,
        deprecated,
        version,
        direct,
        establishment,
    })
}
