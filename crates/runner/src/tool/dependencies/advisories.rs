//! The advisory source: which known advisories affect each of a batch of packages at exact
//! versions. The dependency screen reaches advisories only through [`AdvisorySource`];
//! [`OsvSource`] is its first implementation, and another source can be added beside it.
//!
//! [`OsvSource`] asks `api.osv.dev`, which covers RustSec and the GitHub advisories, about the
//! ecosystems `crates.io` and `npm`, through the caller's [`Transport`]. It POSTs
//! [`QUERYBATCH`] in chunks of [`CHUNK`] queries, follows each `next_page_token` up to
//! [`MAX_PAGES`] pages, and GETs `/v1/vulns/<id>` once for each advisory id. A withdrawn entry
//! is dropped; every other entry is kept, informational RustSec ones included.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::transport::{Method, QUERYBATCH, Transport};

/// OSV's API root.
pub const OSV: &str = "https://api.osv.dev";

/// The most queries one batch query carries.
pub const CHUNK: usize = 1000;

/// The most pages followed for any package; a package with more fails the whole query.
pub const MAX_PAGES: usize = 20;

/// The cap on a batch query's response.
pub const BATCH_CAP: usize = 16 * 1024 * 1024;

/// The cap on an advisory entry's response.
pub const VULN_CAP: usize = 4 * 1024 * 1024;

/// The most characters kept of a summary or an alias.
pub const TEXT_CAP: usize = 500;

/// The name [`OsvSource`] gives as each advisory's source.
pub const OSV_SOURCE: &str = "osv";

/// A package ecosystem an advisory source is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ecosystem {
    /// Rust crates, `crates.io` to OSV.
    Crates,
    /// npm packages, `npm` to OSV.
    Npm,
}

impl Ecosystem {
    /// The ecosystem's name in OSV's queries.
    pub fn name(self) -> &'static str {
        match self {
            Ecosystem::Crates => "crates.io",
            Ecosystem::Npm => "npm",
        }
    }
}

/// A package at an exact version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Package {
    /// The package's ecosystem.
    pub ecosystem: Ecosystem,
    /// The package's name in its registry.
    pub name: String,
    /// The exact version.
    pub version: String,
}

/// One advisory that affects a package version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advisory {
    /// The advisory's id, such as a RUSTSEC or GHSA id.
    pub id: String,
    /// Its summary, or the start of its details when it has no summary.
    pub summary: String,
    /// Its other ids, sorted.
    pub aliases: Vec<String>,
    /// The advisory source that reported it.
    pub source: String,
}

/// An advisory query that failed: the packages it covers cannot be screened.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdvisoryError {
    /// The transport failed for `url`.
    #[error("{url}: {reason}")]
    Transport {
        /// The URL requested.
        url: String,
        /// The transport's error.
        reason: String,
    },
    /// The response for `url` is not JSON.
    #[error("{url}: not JSON")]
    NotJson {
        /// The URL requested.
        url: String,
    },
    /// A batch query's results do not match its queries one to one.
    #[error("querybatch: the results do not match the queries")]
    Mismatch,
    /// A batch query's result does not have the expected shape.
    #[error("querybatch: {0}")]
    Malformed(&'static str),
    /// Some package has more than [`MAX_PAGES`] pages.
    #[error("querybatch: more than {MAX_PAGES} pages")]
    TooManyPages,
    /// The entry fetched for `id` is not that advisory's.
    #[error("{url}: not the entry for {id}")]
    WrongEntry {
        /// The URL requested.
        url: String,
        /// The id asked for.
        id: String,
    },
}

/// Each package's advisories, or the error that stopped them being read.
pub type Answer = BTreeMap<Package, Result<Vec<Advisory>, AdvisoryError>>;

/// Known advisories for packages.
pub trait AdvisorySource {
    /// The source's name, as each advisory's `source` gives it.
    fn name(&self) -> &str;

    /// The advisories that affect each of `packages`, sorted by id, keyed by package. A
    /// package's value is an error when its advisories could not be fully read.
    ///
    /// # Errors
    ///
    /// An [`AdvisoryError`] when the query fails as a whole.
    fn query(&self, packages: &[Package]) -> Result<Answer, AdvisoryError>;
}

/// Advisories from `api.osv.dev` through the caller's transport.
pub struct OsvSource<'a> {
    transport: &'a dyn Transport,
}

impl<'a> OsvSource<'a> {
    /// An OSV source over `transport`.
    pub fn new(transport: &'a dyn Transport) -> Self {
        Self { transport }
    }

    /// The JSON of `url`'s response to `method` with `body`, at most `cap` bytes long.
    fn call(
        &self,
        method: Method,
        url: &str,
        cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Value, AdvisoryError> {
        let data = self
            .transport
            .request(method, url, cap, body)
            .map_err(|error| AdvisoryError::Transport {
                url: url.to_owned(),
                reason: error.to_string(),
            })?;
        serde_json::from_slice(&data).map_err(|_| AdvisoryError::NotJson {
            url: url.to_owned(),
        })
    }

    /// The advisory ids OSV lists for each of `packages`, in its order, every page followed.
    fn ids(&self, packages: &[&Package]) -> Result<Vec<Vec<String>>, AdvisoryError> {
        let mut found: Vec<Vec<String>> = vec![Vec::new(); packages.len()];
        let mut pending: Vec<(usize, Option<String>)> =
            (0..packages.len()).map(|index| (index, None)).collect();
        for _ in 0..MAX_PAGES {
            if pending.is_empty() {
                return Ok(found);
            }
            let mut following = Vec::new();
            for chunk in pending.chunks(CHUNK) {
                let queries: Vec<Value> = chunk
                    .iter()
                    .map(|(index, token)| query(packages[*index], token.as_deref()))
                    .collect();
                let body = serde_json::json!({ "queries": queries }).to_string();
                let answer =
                    self.call(Method::Post, QUERYBATCH, BATCH_CAP, Some(body.as_bytes()))?;
                let results = answer
                    .get("results")
                    .and_then(Value::as_array)
                    .filter(|results| results.len() == chunk.len())
                    .ok_or(AdvisoryError::Mismatch)?;
                for ((index, _), result) in chunk.iter().zip(results) {
                    let result = result
                        .as_object()
                        .ok_or(AdvisoryError::Malformed("a result is not an object"))?;
                    let vulns: &[Value] = match result.get("vulns") {
                        None => &[],
                        Some(vulns) => vulns
                            .as_array()
                            .ok_or(AdvisoryError::Malformed("vulns is not a list"))?,
                    };
                    for vuln in vulns {
                        let id = vuln
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|id| !id.is_empty())
                            .ok_or(AdvisoryError::Malformed("an entry has no id"))?;
                        if !found[*index].iter().any(|seen| seen == id) {
                            found[*index].push(id.to_owned());
                        }
                    }
                    match result.get("next_page_token") {
                        None | Some(Value::Null) => {}
                        Some(Value::String(token)) if token.is_empty() => {}
                        Some(Value::String(token)) => following.push((*index, Some(token.clone()))),
                        Some(_) => {
                            return Err(AdvisoryError::Malformed(
                                "next_page_token is not a string",
                            ));
                        }
                    }
                }
            }
            pending = following;
        }
        if pending.is_empty() {
            Ok(found)
        } else {
            Err(AdvisoryError::TooManyPages)
        }
    }

    /// The advisory `id`, or `None` when it is withdrawn.
    fn details(&self, id: &str) -> Result<Option<Advisory>, AdvisoryError> {
        let url = format!("{OSV}/v1/vulns/{}", encode(id));
        let entry = self.call(Method::Get, &url, VULN_CAP, None)?;
        if entry.get("id").and_then(Value::as_str) != Some(id) {
            return Err(AdvisoryError::WrongEntry {
                url,
                id: id.to_owned(),
            });
        }
        let withdrawn = match entry.get("withdrawn") {
            None | Some(Value::Null) => false,
            Some(Value::String(at)) => !at.is_empty(),
            Some(_) => true,
        };
        if withdrawn {
            return Ok(None);
        }
        let mut aliases: Vec<String> = entry
            .get("aliases")
            .and_then(Value::as_array)
            .map(|aliases| aliases.iter().filter_map(Value::as_str).map(text).collect())
            .unwrap_or_default();
        aliases.sort();
        let mut summary = entry
            .get("summary")
            .and_then(Value::as_str)
            .map(text)
            .unwrap_or_default();
        if summary.is_empty() {
            summary = entry
                .get("details")
                .and_then(Value::as_str)
                .map(text)
                .unwrap_or_default();
        }
        Ok(Some(Advisory {
            id: id.to_owned(),
            summary,
            aliases,
            source: OSV_SOURCE.to_owned(),
        }))
    }
}

impl AdvisorySource for OsvSource<'_> {
    fn name(&self) -> &str {
        OSV_SOURCE
    }

    fn query(&self, packages: &[Package]) -> Result<Answer, AdvisoryError> {
        let mut seen = BTreeSet::new();
        let unique: Vec<&Package> = packages
            .iter()
            .filter(|package| seen.insert(*package))
            .collect();
        let mut answer = Answer::new();
        if unique.is_empty() {
            return Ok(answer);
        }
        let found = self.ids(&unique)?;
        let mut cache: BTreeMap<&str, Result<Option<Advisory>, AdvisoryError>> = BTreeMap::new();
        for (package, ids) in unique.iter().zip(&found) {
            let mut advisories = Vec::new();
            let mut failed = None;
            for id in ids {
                let entry = cache.entry(id.as_str()).or_insert_with(|| self.details(id));
                match entry {
                    Ok(Some(advisory)) => advisories.push(advisory.clone()),
                    Ok(None) => {}
                    Err(error) => {
                        failed = Some(error.clone());
                        break;
                    }
                }
            }
            let value = match failed {
                Some(error) => Err(error),
                None => {
                    advisories.sort_by(|a, b| a.id.cmp(&b.id));
                    Ok(advisories)
                }
            };
            answer.insert((*package).clone(), value);
        }
        Ok(answer)
    }
}

/// The batch query for `package`, on the page `token` names when there is one.
fn query(package: &Package, token: Option<&str>) -> Value {
    let mut query = serde_json::json!({
        "package": { "ecosystem": package.ecosystem.name(), "name": package.name },
        "version": package.version,
    });
    if let (Some(token), Some(object)) = (token, query.as_object_mut()) {
        object.insert("page_token".to_owned(), Value::from(token));
    }
    query
}

/// `id` percent-encoded for a URL path segment: only ASCII letters, digits and `-._~` are kept.
fn encode(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// At most [`TEXT_CAP`] characters of `value`.
fn text(value: &str) -> String {
    value.chars().take(TEXT_CAP).collect()
}

#[cfg(test)]
mod tests;
