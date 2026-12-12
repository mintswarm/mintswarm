//! The plan mode: every package the plan's footprint declares under `new_dependencies`, at the
//! version the plan would bring in, screened from the registries, a bounded walk of their
//! dependency data, one advisory query and the typosquat rule.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use mintswarm_config::parse_yaml;
use mintswarm_domain::time::civil_from_days;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::plan_floor::footprint::{Dependency, read};
use serde_json::{Value, json};

use super::record::{Record, add_advisories, disqualify, envelope, unscreened, write};
use super::registry::{Found, crate_dependencies, npm_dependencies, screen_crate, screen_npm};
use super::review::days_since;
use crate::tool::dependencies::advisories::{AdvisorySource, Ecosystem, OsvSource};
use crate::tool::dependencies::prefetch::{crate_name, npm_name};
use crate::tool::dependencies::transport::Transport;
use crate::tool::dependencies::typosquat::{NamesError, PopularNames, normal};

/// The levels the walk descends, the declared package's direct dependencies being the first.
pub(super) const DEPTH: usize = 3;
/// The most registry requests one package's walk makes.
pub(super) const WALK_REQUESTS: usize = 40;

/// The arguments of a plan run, as given.
pub(super) struct PlanArgs<'a> {
    /// `--plan`: the plan document.
    pub(super) plan: &'a str,
    /// `--root`: the checkout the manifests are relative to.
    pub(super) root: &'a str,
    /// `--out`: the record to write.
    pub(super) out: &'a str,
}

/// The ecosystem a manifest's file name gives: `Cargo.toml` crates.io, `package.json` npm.
fn ecosystem_of(manifest: &str) -> Option<Ecosystem> {
    match manifest.rsplit('/').next() {
        Some("Cargo.toml") => Some(Ecosystem::Crates),
        Some("package.json") => Some(Ecosystem::Npm),
        _ => None,
    }
}

/// The lockfile name of `ecosystem`.
fn lockfile_name(ecosystem: Ecosystem) -> &'static str {
    match ecosystem {
        Ecosystem::Crates => "Cargo.lock",
        Ecosystem::Npm => "pnpm-lock.yaml",
    }
}

/// The record's name of `ecosystem`.
fn ecosystem_name(ecosystem: Ecosystem) -> &'static str {
    match ecosystem {
        Ecosystem::Crates => "crates.io",
        Ecosystem::Npm => "npm",
    }
}

/// Whether `path` is not a plain relative path: empty, absolute, with a backslash, or with an
/// empty, `.` or `..` part.
pub(super) fn unsafe_manifest(path: &str) -> bool {
    path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

/// The package names of a `Cargo.lock`, normalised; `None` when it is not readable: not TOML, or
/// with a `package` that is not an array of tables.
fn cargo_names(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let lock: toml::Table = text.parse().ok()?;
    let Some(toml::Value::Array(tables)) = lock.get("package") else {
        return None;
    };
    Some(
        tables
            .iter()
            .filter_map(|table| match table.get("name") {
                Some(toml::Value::String(name)) if !name.is_empty() => {
                    Some(normal(name, Ecosystem::Crates))
                }
                _ => None,
            })
            .collect(),
    )
}

/// The package names of a `pnpm-lock.yaml`, from its `packages` keys, normalised; `None` when it
/// is not readable: not YAML, or with a `packages` that is neither a mapping nor null. A key is
/// cut at its first `(`, its leading `/` dropped and split at its last `@` past the first
/// character.
fn pnpm_names(bytes: &[u8]) -> Option<BTreeSet<String>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let lock = parse_yaml(text).ok()?;
    let packages = match lock.get("packages") {
        None | Some(Value::Null) => return Some(BTreeSet::new()),
        Some(Value::Object(packages)) => packages,
        Some(_) => return None,
    };
    let mut names = BTreeSet::new();
    for key in packages.keys() {
        let head = key.split('(').next().unwrap_or_default();
        let bare = head.trim_start_matches('/');
        if let Some(at) = bare.rfind('@').filter(|at| *at > 0) {
            names.insert(normal(&bare[..at], Ecosystem::Npm));
        }
    }
    Some(names)
}

/// The lockfile nearest above `manifest` under `root`, searching from the manifest's directory up
/// to `root`: its path relative to `root`, the normalised names in it, and whether it could be
/// read. No lockfile gives no path, no names, and readable.
pub(super) fn lock_names(
    root: &Path,
    manifest: &str,
    ecosystem: Ecosystem,
) -> (Option<String>, BTreeSet<String>, bool) {
    let parts: Vec<&str> = manifest.split('/').collect();
    let directories = &parts[..parts.len().saturating_sub(1)];
    for depth in (0..=directories.len()).rev() {
        let mut path: Vec<&str> = directories[..depth].to_vec();
        path.push(lockfile_name(ecosystem));
        let relative = path.join("/");
        let file = root.join(&relative);
        if !fs::metadata(&file).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let Ok(bytes) = fs::read(&file) else {
            return (Some(relative), BTreeSet::new(), false);
        };
        let names = match ecosystem {
            Ecosystem::Crates => cargo_names(&bytes),
            Ecosystem::Npm => pnpm_names(&bytes),
        };
        return match names {
            Some(names) => (Some(relative), names, true),
            None => (Some(relative), BTreeSet::new(), false),
        };
    }
    (None, BTreeSet::new(), true)
}

/// The new transitive packages a walk of the registry dependency data finds from `direct`, the
/// dependencies of `root`, and whether the count is approximate. It descends [`DEPTH`] levels,
/// asks at most [`WALK_REQUESTS`] times, each dependency at its newest version, and skips the
/// names in `lockfile`. The cap, a failed request or a name it cannot ask about makes the count
/// approximate, and so does a frontier left when the levels run out.
pub(super) fn walk(
    transport: &dyn Transport,
    ecosystem: Ecosystem,
    root: &str,
    direct: &[String],
    lockfile: &BTreeSet<String>,
) -> (usize, bool) {
    let mut seen: BTreeSet<String> = BTreeSet::from([normal(root, ecosystem)]);
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut approximate = false;
    let mut requests = 0;
    let mut frontier: Vec<String> = Vec::new();
    let mut add = |name: &str, seen: &mut BTreeSet<String>, next: &mut Vec<String>| {
        let key = normal(name, ecosystem);
        if !lockfile.contains(&key) && !seen.contains(&key) {
            seen.insert(key.clone());
            found.insert(key);
            next.push(name.to_owned());
        }
    };
    for name in direct {
        add(name, &mut seen, &mut frontier);
    }
    let mut exhausted = true;
    for _ in 1..DEPTH {
        let mut following: Vec<String> = Vec::new();
        for name in &frontier {
            if requests >= WALK_REQUESTS {
                approximate = true;
                break;
            }
            let valid = match ecosystem {
                Ecosystem::Crates => crate_name(name),
                Ecosystem::Npm => npm_name(name),
            };
            if !valid {
                approximate = true;
                continue;
            }
            requests += 1;
            let asked = match ecosystem {
                Ecosystem::Crates => crate_dependencies(transport, name, None),
                Ecosystem::Npm => npm_dependencies(transport, name),
            };
            let Ok(dependencies) = asked else {
                approximate = true;
                continue;
            };
            for dependency in &dependencies {
                add(dependency, &mut seen, &mut following);
            }
        }
        frontier = following;
        if frontier.is_empty() {
            exhausted = false;
            break;
        }
    }
    if exhausted && !frontier.is_empty() {
        approximate = true;
    }
    (found.len(), approximate)
}

/// The record of one declared package, before advisories. An unsupported manifest, an unsafe
/// manifest path or a failed registry request makes it unscreened.
pub(super) fn screen_package(
    dependency: &Dependency,
    root: &Path,
    names: &PopularNames,
    transport: &dyn Transport,
    today: u64,
) -> Record {
    let (name, manifest) = (dependency.name.as_str(), dependency.manifest.as_str());
    let ecosystem = ecosystem_of(manifest);
    let mut record = Record::new();
    for (key, value) in [
        ("name", json!(name)),
        ("manifest", json!(manifest)),
        ("ecosystem", json!(ecosystem.map(ecosystem_name))),
        ("version", Value::Null),
        ("status", json!("screened")),
        ("reason", json!("")),
        ("disqualifiers", json!([])),
        ("size", Value::Null),
        ("dependencies", Value::Null),
        ("author", Value::Null),
        ("establishment", Value::Null),
        ("problems", Value::Null),
    ] {
        record.insert(key.to_owned(), value);
    }
    let Some(ecosystem) = ecosystem else {
        unscreened(&mut record, "unsupported manifest");
        return record;
    };
    if unsafe_manifest(manifest) {
        unscreened(
            &mut record,
            "the manifest path is not a plain relative path",
        );
        return record;
    }
    let typosquat_of = names.for_ecosystem(ecosystem).typosquat_of(name);
    record.insert(
        "problems".to_owned(),
        json!({
            "advisories": null,
            "yanked": null,
            "deprecated": null,
            "typosquat_of": typosquat_of,
        }),
    );
    let screened = match ecosystem {
        Ecosystem::Crates => screen_crate(transport, name),
        Ecosystem::Npm => screen_npm(transport, name),
    };
    let found: Found = match screened {
        Ok(found) => found,
        Err(reason) => {
            unscreened(&mut record, &reason);
            return record;
        }
    };
    let (lockfile, locked, readable) = lock_names(root, manifest, ecosystem);
    let (transitive, approximate) = walk(transport, ecosystem, name, &found.direct, &locked);
    let mut establishment = found.establishment;
    let age = days_since(establishment.get("created"), today);
    establishment.insert("age_days".to_owned(), age);
    for (key, value) in [
        ("version", json!(found.version)),
        ("size", found.size),
        (
            "dependencies",
            json!({
                "direct": found.direct.len(),
                "transitive": transitive,
                "approximate": approximate || !readable,
                "lockfile": lockfile,
            }),
        ),
        ("author", found.author),
        ("establishment", Value::Object(establishment)),
    ] {
        record.insert(key.to_owned(), value);
    }
    if let Some(Value::Object(problems)) = record.get_mut("problems") {
        problems.insert("yanked".to_owned(), found.yanked);
        problems.insert("deprecated".to_owned(), found.deprecated);
    }
    record
}

/// Screens the packages the plan at `args.plan` declares, with the manifests under `args.root`,
/// paths resolved against `cwd`, asking the registries and OSV through `transport`, with `names`
/// as the typosquat list and `today` as days since the epoch, and writes the record to
/// `args.out`; the line to print.
pub(super) fn plan(
    args: &PlanArgs<'_>,
    cwd: &Path,
    transport: &dyn Transport,
    names: Result<&PopularNames, NamesError>,
    today: u64,
) -> Result<String, Unusable> {
    let root = cwd.join(args.root);
    if !fs::metadata(&root).is_ok_and(|meta| meta.is_dir()) {
        return Err(Unusable::new(format!(
            "--root {} is not a directory",
            args.root
        )));
    }
    let text = fs::read_to_string(cwd.join(args.plan))
        .map_err(|error| Unusable::new(format!("cannot read the plan {}: {error}", args.plan)))?;
    let footprint = read(&text).map_err(|error| Unusable::new(error.message().to_owned()))?;
    let names = names.map_err(|error| Unusable::new(error.to_string()))?;
    let mut records: Vec<Record> = footprint
        .new_dependencies
        .iter()
        .map(|dependency| screen_package(dependency, &root, names, transport, today))
        .collect();
    let source = OsvSource::new(transport);
    add_advisories(&mut records, &source);
    for record in &mut records {
        disqualify(record);
    }
    let unscreened = records
        .iter()
        .filter(|record| record.get("status") == Some(&json!("unscreened")))
        .count();
    let disqualified = records
        .iter()
        .filter(|record| {
            record
                .get("disqualifiers")
                .and_then(Value::as_array)
                .is_some_and(|found| !found.is_empty())
        })
        .count();
    let screened = records.len() - unscreened;
    let (year, month, day) = civil_from_days(today);
    let date = format!("{year:04}-{month:02}-{day:02}");
    let written = envelope("plan", &date, source.name(), records);
    write(&cwd.join(args.out), &written)
        .map_err(|error| Unusable::new(format!("cannot write {}: {error}", args.out)))?;
    Ok(format!(
        "{screened} screened, {unscreened} unscreened, {disqualified} with disqualifiers: {}",
        args.out
    ))
}

#[cfg(test)]
mod tests;
