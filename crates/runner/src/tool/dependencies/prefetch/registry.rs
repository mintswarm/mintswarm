//! The crates.io and npm fetches and the trimming of their metadata.
//!
//! Every request goes through the [`Transport`] the tool is given. JSON documents are read with
//! `serde_json`, except for the npm packument's top level, which a local reader reads so that its
//! `versions` keep their document order: ties in `history` and the pick of `previous` break in the
//! registry's order, as `json.loads` gives it.

use std::collections::HashMap;
use std::fmt;
use std::io::Write;

use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use super::{ARCHIVE_CAP, MIB, PackageError, TEXT_CAP};
use crate::tool::dependencies::archive::{ArchiveError, Expected, check_digest};
use crate::tool::dependencies::transport::{Method, Refusal, Transport, TransportError};

/// The most bytes a crates.io metadata response may have.
const CRATES_META_CAP: usize = 32 * MIB;
/// The most bytes an npm packument or version document may have.
const NPM_META_CAP: usize = 64 * MIB;
/// The prefix of every npm document and tarball URL.
const NPM_TARBALLS: &str = "https://registry.npmjs.org/";
/// How many releases `history` keeps, newest first.
const HISTORY: usize = 20;
/// The most characters a script's text keeps.
const SCRIPT_CAP: usize = 1000;
/// The most characters a script's name keeps.
const SCRIPT_NAME_CAP: usize = 100;
/// The crate fields kept from the crates.io response.
const CRATE_FIELDS: [&str; 6] = [
    "created_at",
    "updated_at",
    "downloads",
    "recent_downloads",
    "repository",
    "homepage",
];
/// The version fields kept from the crates.io response.
const VERSION_FIELDS: [&str; 5] = [
    "created_at",
    "yanked",
    "license",
    "downloads",
    "rust_version",
];

/// The body of `url`, at most `cap` bytes, as a [`PackageError`] naming the URL on failure.
fn fetch(transport: &dyn Transport, url: &str, cap: usize) -> Result<Vec<u8>, PackageError> {
    transport
        .request(Method::Get, url, cap, None)
        .map_err(|error| PackageError::failed(format!("{url}: {error}")))
}

/// `body`, fetched from `url`, read as JSON.
fn parse_json(url: &str, body: &[u8]) -> Result<Value, PackageError> {
    serde_json::from_slice(body).map_err(|_| PackageError::failed(format!("{url}: not JSON")))
}

/// Downloads the archive at `url`, at most [`ARCHIVE_CAP`] bytes, into `packed`.
fn download(
    transport: &dyn Transport,
    url: &str,
    packed: &mut dyn Write,
) -> Result<(), TransportError> {
    transport.download(url, ARCHIVE_CAP, &mut |chunk: &[u8]| {
        packed.write_all(chunk).map_err(|error| error.to_string())
    })
}

/// The JSON document at `url`, at most `cap` bytes.
fn fetch_json(transport: &dyn Transport, url: &str, cap: usize) -> Result<Value, PackageError> {
    parse_json(url, &fetch(transport, url, cap)?)
}

/// `text` percent-encoded as Python's `urllib.parse.quote(text, safe="")` encodes it: every
/// UTF-8 byte outside `A-Za-z0-9_.-~`.
pub(crate) fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `value` when it is a scalar, a string cut to `limit` characters; null otherwise.
pub(super) fn scalar_cut(value: Option<&Value>, limit: usize) -> Value {
    match value {
        Some(Value::String(text)) => Value::String(text.chars().take(limit).collect()),
        Some(value @ (Value::Null | Value::Bool(_) | Value::Number(_))) => value.clone(),
        _ => Value::Null,
    }
}

/// `value` when it is a scalar, a string cut to [`TEXT_CAP`] characters; null otherwise.
pub(crate) fn scalar(value: Option<&Value>) -> Value {
    scalar_cut(value, TEXT_CAP)
}

/// `key` of `value` when `value` is an object; a non-object reads as empty.
fn field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|map| map.get(key))
}

/// Whether `value` is truthy as Python reads it.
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

/// `str(value or "")` as Python gives it for the values a registry sends: a falsy value is
/// empty, a string is itself, `true` is `True`, and a number or a container is its JSON text.
pub(crate) fn sort_key(value: Option<&Value>) -> String {
    match value {
        _ if !truthy(value) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(_)) => "True".to_owned(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// `items` sorted by `key`, newest first and stable, so equal keys keep their order, cut to
/// [`HISTORY`] entries.
pub(super) fn newest<T>(items: Vec<T>, key: impl Fn(&T) -> String) -> Vec<T> {
    let mut keyed: Vec<(String, T)> = items.into_iter().map(|item| (key(&item), item)).collect();
    keyed.sort_by(|a, b| b.0.cmp(&a.0));
    keyed
        .into_iter()
        .take(HISTORY)
        .map(|(_, item)| item)
        .collect()
}

/// The first of `items` with the greatest `key`, as Python's `max` picks it; `max_by_key` would
/// pick the last.
pub(crate) fn first_max<T, K: Ord>(
    items: impl IntoIterator<Item = T>,
    key: impl Fn(&T) -> K,
) -> Option<T> {
    let mut best: Option<(K, T)> = None;
    for item in items {
        let candidate = key(&item);
        if best.as_ref().is_none_or(|(top, _)| candidate > *top) {
            best = Some((candidate, item));
        }
    }
    best.map(|(_, item)| item)
}

/// The trimmed metadata of the crate `name` at `version`, its archive downloaded into `packed`.
pub(super) fn crate_package(
    transport: &dyn Transport,
    name: &str,
    version: &str,
    packed: &mut dyn Write,
) -> Result<Value, PackageError> {
    let quoted = quote(name);
    let api = format!("https://crates.io/api/v1/crates/{quoted}");
    let meta = fetch_json(transport, &api, CRATES_META_CAP)?;
    let owners = fetch_json(transport, &format!("{api}/owners"), CRATES_META_CAP)?;
    let info = field(Some(&meta), "crate");
    let Some(Value::Array(versions)) = field(Some(&meta), "versions") else {
        return Err(PackageError::failed(
            "the crates.io response has no versions",
        ));
    };
    let versions: Vec<&Value> = versions.iter().filter(|v| v.is_object()).collect();
    let Some(release) = versions
        .iter()
        .copied()
        .find(|v| v.get("num").and_then(Value::as_str) == Some(version))
    else {
        return Err(PackageError::failed(format!(
            "version {version} is not on crates.io"
        )));
    };
    let created = |v: &Value| sort_key(v.get("created_at"));
    let locked = created(release);
    let before = first_max(
        versions
            .iter()
            .copied()
            .filter(|v| !locked.is_empty() && created(v) < locked),
        |v| created(v),
    );
    let login = |v: &Value| scalar(field(v.get("published_by"), "login"));
    let mut crate_fields = Map::new();
    for key in CRATE_FIELDS {
        crate_fields.insert(key.to_owned(), scalar(field(info, key)));
    }
    let mut version_fields = Map::new();
    for key in VERSION_FIELDS {
        version_fields.insert(key.to_owned(), scalar(release.get(key)));
    }
    version_fields.insert("published_by".to_owned(), login(release));
    let owners: Vec<Value> = match field(Some(&owners), "users") {
        Some(Value::Array(users)) => users
            .iter()
            .filter(|user| user.is_object())
            .map(|user| {
                serde_json::json!({
                    "login": scalar(user.get("login")),
                    "kind": scalar(user.get("kind")),
                })
            })
            .collect(),
        _ => Vec::new(),
    };
    let history: Vec<Value> = newest(versions.clone(), |v| created(v))
        .into_iter()
        .map(|v| {
            serde_json::json!({
                "num": scalar(v.get("num")),
                "created_at": scalar(v.get("created_at")),
                "yanked": scalar(v.get("yanked")),
            })
        })
        .collect();
    let mut trimmed = Map::new();
    trimmed.insert("crate".to_owned(), Value::Object(crate_fields));
    trimmed.insert("version".to_owned(), Value::Object(version_fields));
    trimmed.insert("owners".to_owned(), Value::Array(owners));
    trimmed.insert("versions_count".to_owned(), Value::from(versions.len()));
    trimmed.insert("history".to_owned(), Value::Array(history));
    if !locked.is_empty() {
        let previous = before.map_or(Value::Null, |v| {
            serde_json::json!({
                "num": scalar(v.get("num")),
                "created_at": scalar(v.get("created_at")),
                "published_by": login(v),
            })
        });
        trimmed.insert("previous".to_owned(), previous);
    }
    let archive_url = format!(
        "https://static.crates.io/crates/{quoted}/{quoted}-{}.crate",
        quote(version)
    );
    download(transport, &archive_url, packed)
        .map_err(|error| PackageError::failed(format!("{archive_url}: {error}")))?;
    Ok(Value::Object(trimmed))
}

/// An npm packument's top level: its `versions` in document order, and every other key.
#[derive(Debug, Default)]
pub(crate) struct Packument {
    /// The `versions` object as pairs in document order. A key given twice keeps its first
    /// place and its last value, as `json.loads` does; a `versions` that is not an object reads
    /// as empty.
    pub(crate) versions: Vec<(String, Value)>,
    /// Every other top-level key, a key given twice keeping its last value.
    pub(crate) rest: Map<String, Value>,
}

impl<'de> Deserialize<'de> for Packument {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(PackumentVisitor)
    }
}

/// Reads any JSON value into a [`Packument`]; a value that is not an object reads as empty.
struct PackumentVisitor;

/// Implements the visits of a non-object value, each consuming it and giving `$empty`.
macro_rules! skip_non_objects {
    ($empty:expr) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($empty)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($empty)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($empty)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($empty)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok($empty)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok($empty)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($empty)
        }
    };
}

impl<'de> Visitor<'de> for PackumentVisitor {
    type Value = Packument;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    skip_non_objects!(Packument::default());

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut packument = Packument::default();
        while let Some(key) = map.next_key::<String>()? {
            if key == "versions" {
                packument.versions = map.next_value::<OrderedVersions>()?.0;
            } else {
                let value = map.next_value::<Value>()?;
                packument.rest.insert(key, value);
            }
        }
        Ok(packument)
    }
}

/// The `versions` object in document order, or empty for any other value.
struct OrderedVersions(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for OrderedVersions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(OrderedVisitor)
    }
}

struct OrderedVisitor;

impl<'de> Visitor<'de> for OrderedVisitor {
    type Value = OrderedVersions;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    skip_non_objects!(OrderedVersions(Vec::new()));

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut pairs: Vec<(String, Value)> = Vec::new();
        let mut places: HashMap<String, usize> = HashMap::new();
        while let Some(key) = map.next_key::<String>()? {
            let value = map.next_value::<Value>()?;
            match places.get(&key) {
                Some(place) => pairs[*place].1 = value,
                None => {
                    places.insert(key.clone(), pairs.len());
                    pairs.push((key, value));
                }
            }
        }
        Ok(OrderedVersions(pairs))
    }
}

/// `body`, fetched from `url`, read as a [`Packument`].
pub(super) fn parse_packument(url: &str, body: &[u8]) -> Result<Packument, PackageError> {
    serde_json::from_slice(body).map_err(|_| PackageError::failed(format!("{url}: not JSON")))
}

/// A Python `repr` of a scalar as [`scalar`] gives it.
fn scalar_repr(value: &Value) -> String {
    match value {
        Value::String(text) => mintswarm_rules::py::repr_str(text),
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        other => other.to_string(),
    }
}

/// The trimmed metadata of the npm package `name` at `version`, whose lockfile `integrity` must
/// hold a sha512 hash, its tarball downloaded into `packed`.
pub(super) fn npm_package(
    transport: &dyn Transport,
    name: &str,
    version: &str,
    integrity: &str,
    packed: &mut dyn Write,
) -> Result<Value, PackageError> {
    if let Err(error @ ArchiveError::NoSha512) =
        check_digest(&[][..], &Expected::Integrity(integrity))
    {
        return Err(error.into());
    }
    let url = format!("{NPM_TARBALLS}{}", name.replace('/', "%2f"));
    // The packument, its versions and times, and the release; or, when the packument is over its
    // cap, the version document alone, with no versions.
    let (packument, versions, release) =
        match transport.request(Method::Get, &url, NPM_META_CAP, None) {
            Ok(body) => {
                let mut packument = parse_packument(&url, &body)?;
                let versions = std::mem::take(&mut packument.versions);
                let release = versions
                    .iter()
                    .find(|(key, _)| key == version)
                    .map(|(_, value)| value.clone());
                (Some(packument), Some(versions), release)
            }
            Err(TransportError::Refused(Refusal::OverCap)) => {
                let document = fetch_json(
                    transport,
                    &format!("{url}/{}", quote(version)),
                    NPM_META_CAP,
                )?;
                let matches = document.get("version").and_then(Value::as_str) == Some(version);
                (None, None, matches.then_some(document))
            }
            Err(error) => return Err(PackageError::failed(format!("{url}: {error}"))),
        };
    let Some(release) = release.filter(Value::is_object) else {
        return Err(PackageError::failed(format!(
            "version {version} is not on registry.npmjs.org"
        )));
    };
    let tarball = match field(release.get("dist"), "tarball") {
        Some(Value::String(tarball)) if tarball.starts_with(NPM_TARBALLS) => tarball.clone(),
        other => {
            return Err(PackageError::refused(format!(
                "dist.tarball is not on {NPM_TARBALLS}: {}",
                scalar_repr(&scalar(other))
            )));
        }
    };
    let empty = Map::new();
    let times = packument
        .as_ref()
        .and_then(|packument| packument.rest.get("time"))
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let maintainers = match &packument {
        Some(packument) => packument.rest.get("maintainers"),
        None => release.get("maintainers"),
    };
    let mut trimmed = Map::new();
    trimmed.insert(
        "source".to_owned(),
        Value::from(if packument.is_some() {
            "packument"
        } else {
            "version document"
        }),
    );
    trimmed.insert("created".to_owned(), scalar(times.get("created")));
    trimmed.insert("modified".to_owned(), scalar(times.get("modified")));
    match &versions {
        Some(versions) => {
            let (history, locked, previous) = npm_history(versions, times, version);
            trimmed.insert("versions_count".to_owned(), Value::from(versions.len()));
            trimmed.insert("history".to_owned(), Value::Array(history));
            if let Some(locked) = locked {
                trimmed.insert("time".to_owned(), Value::String(locked));
                trimmed.insert("previous".to_owned(), previous);
            } else {
                trimmed.insert("time".to_owned(), Value::Null);
            }
        }
        None => {
            for key in ["versions_count", "history", "time", "previous"] {
                trimmed.insert(key.to_owned(), Value::Null);
            }
        }
    }
    let names: Vec<Value> = match maintainers {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.is_object())
            .map(|item| scalar(item.get("name")))
            .collect(),
        _ => Vec::new(),
    };
    trimmed.insert("maintainers".to_owned(), Value::Array(names));
    trimmed.insert(
        "publisher".to_owned(),
        scalar(field(release.get("_npmUser"), "name")),
    );
    let either = |key: &str, inner: &str| match release.get(key) {
        Some(object @ Value::Object(_)) => scalar(field(Some(object), inner)),
        other => scalar(other),
    };
    trimmed.insert("license".to_owned(), either("license", "type"));
    trimmed.insert("repository".to_owned(), either("repository", "url"));
    trimmed.insert("deprecated".to_owned(), scalar(release.get("deprecated")));
    let mut scripts = Map::new();
    if let Some(Value::Object(given)) = release.get("scripts") {
        for (key, value) in given {
            scripts.insert(
                key.chars().take(SCRIPT_NAME_CAP).collect(),
                scalar_cut(Some(value), SCRIPT_CAP),
            );
        }
    }
    trimmed.insert("scripts".to_owned(), Value::Object(scripts));
    trimmed.insert(
        "hasInstallScript".to_owned(),
        scalar(release.get("hasInstallScript")),
    );
    trimmed.insert("downloads".to_owned(), Value::from("unavailable"));
    download(transport, &tarball, packed).map_err(|error| match error {
        TransportError::Refused(
            Refusal::Scheme | Refusal::Host | Refusal::Port | Refusal::Userinfo,
        ) => PackageError::refused(format!("dist.tarball: {tarball}: {error}")),
        error => PackageError::failed(format!("{tarball}: {error}")),
    })?;
    Ok(Value::Object(trimmed))
}

/// The `history`, the locked version's publish time and `previous` of an npm packument's
/// `versions` and `times`. The time is `None` when the locked version has no string time, and
/// `previous` is then left out by the caller.
fn npm_history(
    versions: &[(String, Value)],
    times: &Map<String, Value>,
    version: &str,
) -> (Vec<Value>, Option<String>, Value) {
    let time_of = |key: &str| times.get(key).and_then(Value::as_str);
    let locked: Option<String> = time_of(version).map(|time| time.chars().take(TEXT_CAP).collect());
    let mut previous = Value::Null;
    if let Some(locked) = locked.as_deref().filter(|locked| !locked.is_empty()) {
        let earlier = versions
            .iter()
            .filter(|(key, _)| time_of(key).is_some_and(|time| time < locked));
        if let Some((key, value)) = first_max(earlier, |(key, _)| time_of(key).unwrap_or_default())
        {
            previous = serde_json::json!({
                "version": scalar(Some(&Value::String(key.clone()))),
                "time": scalar(times.get(key)),
                "publisher": scalar(field(value.get("_npmUser"), "name")),
            });
        }
    }
    let items: Vec<Value> = versions
        .iter()
        .map(|(key, value)| {
            serde_json::json!({
                "version": key,
                "time": scalar(times.get(key)),
                "deprecated": truthy(field(Some(value), "deprecated")),
            })
        })
        .collect();
    let history = newest(items, |item| sort_key(item.get("time")));
    (history, locked, previous)
}
