//! `mintswarm-runner tool new-packages`: lists the packages a change adds or upgrades, for the
//! review stage's dependency verdict, the port of `dependencies/new-packages.py`.
//!
//! ```text
//! mintswarm-runner tool new-packages --worktree DIR --base REF --head REV --out DIR
//! ```
//!
//! Run at the worktree root. The arguments follow [`plan_args`](super::super::plan_args): each
//! flag once, as `--name value`, all three required, and a `--base` that does not start with
//! `-`. It first removes any `DIR/packages.json` left by an earlier run, so the off, no-change
//! and error paths leave none. `REF` and `REV` are resolved as `git rev-parse --verify --quiet
//! --end-of-options <ref>^{commit}` resolves them, so `--base origin/<work branch>` reads that
//! ref; the tool never fetches.
//!
//! The project config is loaded at the base commit, from the record of the project setup file
//! in the checkout; the worktree's documents are never opened. `pipeline.review.dependencies` is
//! read from the checkout repository's view: `off`, or absent, prints `dependency review: off`
//! and writes nothing. A checkout without a usable project setup file exits 2. When the project
//! config does not load, the definitions location's config file at the base is checked as it
//! stands: a base without one, a config that is not UTF-8, not valid YAML or not a mapping, and
//! a config without `pipeline.plan.approval` (the shape before the stage blocks included) exit 2,
//! each naming the file and the last naming that key, and any other refusal exits 2 as
//! `config: <the loader's error>`.
//!
//! With `agent`, it lists the dependency-relevant paths the diff of the two trees reports, with
//! renames off: files named `Cargo.toml`, `Cargo.lock`, `package.json`, `pnpm-lock.yaml`,
//! `pnpm-workspace.yaml` or `.npmrc`, and paths that are or end in `/.cargo/config.toml` or
//! `/.cargo/config`. Such a path that is not UTF-8 exits 2. With none, it prints `no dependency
//! change` and writes nothing.
//!
//! Otherwise it reads each changed `Cargo.lock` (as TOML) and `pnpm-lock.yaml` (as YAML, through
//! the config loader's YAML reader) at the base and the head, each side's mode taken from the
//! diff: a side where the file is absent counts as empty, and a side that is not a regular file
//! is a problem. A package is reported when its (name, version, source) is in the head lockfile
//! and not in the base; `previous` holds the base versions of that name, `checksum` the
//! `Cargo.lock` `checksum` and `integrity` the pnpm `resolution.integrity`, each null when the
//! lockfile has none. Path packages (a `Cargo.lock` entry without `source`) are not reported.
//! Problems are a lockfile that cannot be read, which includes a `Cargo.lock` top-level key other
//! than `version`, `package`, `metadata` or `patch` and a package key other than `name`,
//! `version`, `source`, `checksum`, `dependencies` or `replace`, so no table is dropped silently,
//! and a changed `Cargo.toml` or `package.json` with no changed lockfile of its ecosystem.
//!
//! It writes `DIR/packages.json` with the keys `base`, `head`, `changed`, `packages` and
//! `problems`, as Python's `json.dumps(indent=2, sort_keys=True)` writes it, and prints `N new or
//! upgraded packages, M problems: DIR/packages.json`, with `DIR` normalised as Python's `Path`
//! normalises it.
//!
//! Errors go to stderr as `new-packages: <message>`. Exits 0 on success and 2 on unusable input,
//! never 1. No program other than git runs, and every git command goes through
//! [`GitStore`].

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_config::{DependencyReview, parse_yaml};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::records::Json;
use mintswarm_domain::vcs::{DiffOpts, RepoPath, Vcs};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::json::{Style, dumps, to_file_text, to_json};
use mintswarm_rules::py::repr_str;
use serde_json::{Map, Value};

use crate::exec::git::GitStore;
use crate::tool::atomic_write;
use crate::tool::plan_args::{self, Spec};
use crate::tool::project_setup::{ConfigAt, checkout_view, config_at};

/// The usage line, given with every argument refusal.
pub const USAGE: &str =
    "usage: mintswarm-runner tool new-packages --worktree DIR --base REF --head REV --out DIR";

const SPEC: Spec = Spec {
    required: &["--base", "--head", "--out"],
    optional: &[],
    usage: USAGE,
    issue: false,
};

/// The output file's name under `--out`.
const OUTPUT: &str = "packages.json";
/// The manifests, by file name, with their ecosystem.
const MANIFESTS: [(&str, Ecosystem); 2] = [
    ("Cargo.toml", Ecosystem::Cargo),
    ("package.json", Ecosystem::Npm),
];
/// The lockfiles, by file name, with their ecosystem.
const LOCKFILES: [(&str, Ecosystem); 2] = [
    ("Cargo.lock", Ecosystem::Cargo),
    ("pnpm-lock.yaml", Ecosystem::Npm),
];
/// The package-manager settings, by file name.
const SETTINGS: [&str; 2] = ["pnpm-workspace.yaml", ".npmrc"];
/// The Cargo configs, by path.
const CARGO_CONFIGS: [&str; 2] = [".cargo/config.toml", ".cargo/config"];
/// The crates.io sources.
const CRATES_IO: [&str; 2] = [
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
];
/// The source of a package from the npm registry.
const NPM_REGISTRY: &str = "registry";
/// The top-level keys a `Cargo.lock` may hold.
const CARGO_LOCK_KEYS: [&str; 4] = ["version", "package", "metadata", "patch"];
/// The keys a `Cargo.lock` package may hold.
const CARGO_PACKAGE_KEYS: [&str; 6] = [
    "name",
    "version",
    "source",
    "checksum",
    "dependencies",
    "replace",
];
/// Git's modes of a regular file.
const REGULAR: [u32; 2] = [0o100644, 0o100755];

/// The package ecosystems.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ecosystem {
    Cargo,
    Npm,
}

impl Ecosystem {
    fn name(self) -> &'static str {
        match self {
            Ecosystem::Cargo => "cargo",
            Ecosystem::Npm => "npm",
        }
    }

    fn lockfile(self) -> &'static str {
        match self {
            Ecosystem::Cargo => "Cargo.lock",
            Ecosystem::Npm => "pnpm-lock.yaml",
        }
    }
}

/// One package of a lockfile.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    name: String,
    version: String,
    source: String,
    registry: bool,
    direct: bool,
    checksum: Option<String>,
    integrity: Option<String>,
}

/// One changed dependency path, with its modes at the base and the head.
#[derive(Clone, Debug)]
struct Changed {
    path: String,
    old_mode: Option<u32>,
    new_mode: Option<u32>,
}

/// What a successful run prints.
enum Done {
    /// The dependency review is off.
    Off,
    /// No dependency path changed.
    NoChange,
    /// The report was written.
    Written { packages: usize, problems: usize },
}

/// Run the tool with `argv`, the arguments after `new-packages`, in `worktree`.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let mut summary_path = String::new();
    match execute(argv, worktree, &mut summary_path) {
        Ok(done) => {
            let line = match done {
                Done::Off => "dependency review: off".to_owned(),
                Done::NoChange => "no dependency change".to_owned(),
                Done::Written { packages, problems } => {
                    format!(
                        "{packages} new or upgraded packages, {problems} problems: {summary_path}"
                    )
                }
            };
            let _ = writeln!(stdout, "{line}");
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "new-packages: {unusable}");
            Err(unusable)
        }
    }
}

fn execute(argv: &[OsString], cwd: &Path, summary_path: &mut String) -> Result<Done, Unusable> {
    let args = plan_args::parse(argv, &SPEC)?;
    let out_arg = args.required("--out");
    let out_text = python_path(out_arg);
    let target_text = if out_text.ends_with('/') {
        format!("{out_text}{OUTPUT}")
    } else {
        format!("{out_text}/{OUTPUT}")
    };
    *summary_path = format!("{out_text}/{OUTPUT}");
    let out_dir = cwd.join(out_arg);
    let target = out_dir.join(OUTPUT);
    if std::fs::symlink_metadata(&target).is_ok() && std::fs::remove_file(&target).is_err() {
        return Err(Unusable::new(format!(
            "cannot remove the stale {target_text}"
        )));
    }

    let checkout =
        GitStore::open_checkout(cwd).map_err(|_| Unusable::new("not in a git repository"))?;
    let store = &checkout.store;
    let resolve = |name: &str| match store.resolve_rev(args.required(name)) {
        Ok(Some(id)) => Ok(id),
        _ => Err(Unusable::new(format!(
            "ref {} does not resolve to a commit",
            repr_str(args.required(name))
        ))),
    };
    let base = resolve("--base")?;
    let head = resolve("--head")?;

    if review_mode(&checkout.top, store, &base)? == DependencyReview::Off {
        return Ok(Done::Off);
    }
    let changed = changed_paths(store, &base, &head)?;
    if changed.is_empty() {
        return Ok(Done::NoChange);
    }
    let (report, packages, problems) = report(store, &base, &head, &changed);
    let json =
        to_json(&report).map_err(|_| Unusable::new(format!("cannot write {target_text}")))?;
    let text = to_file_text(
        &json,
        Style {
            indent: Some(2),
            ensure_ascii: true,
            sort_keys: true,
        },
    );
    std::fs::create_dir_all(&out_dir)
        .and_then(|()| atomic_write::write(&target, text.as_bytes()))
        .map_err(|_| Unusable::new(format!("cannot write {target_text}")))?;
    Ok(Done::Written { packages, problems })
}

/// `text` as Python's `str(PurePosixPath(text))` gives it: repeated `/` collapsed, exactly two
/// leading `/` kept, a trailing `/` and `.` components dropped, and `.` for an empty result.
fn python_path(text: &str) -> String {
    let root = if text.starts_with("//") && !text.starts_with("///") {
        "//"
    } else if text.starts_with('/') {
        "/"
    } else {
        ""
    };
    let parts: Vec<&str> = text
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    match (root, parts.is_empty()) {
        ("", true) => ".".to_owned(),
        (root, _) => format!("{root}{}", parts.join("/")),
    }
}

/// `pipeline.review.dependencies` from the checkout repository's view of the project config at
/// `base`, in the checkout whose work tree's top is `top`; when the project config does not load,
/// why, from the definitions location's config file at `base`.
fn review_mode(top: &Path, store: &GitStore, base: &RevId) -> Result<DependencyReview, Unusable> {
    let (path, bytes, error) = match config_at(top, store, base).map_err(Unusable::new)? {
        ConfigAt::Loaded { config, repository } => {
            let view = checkout_view(&config, &repository).map_err(Unusable::new)?;
            return Ok(view.config().dependency_review());
        }
        ConfigAt::Unloaded { path, bytes, error } => (path, bytes, error),
    };
    let at = &base.0;
    let Some(bytes) = bytes else {
        return Err(Unusable::new(format!("no {path} at {at}")));
    };
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Unusable::new(format!("{path} at {at} is not UTF-8")))?;
    let config =
        parse_yaml(text).map_err(|_| Unusable::new(format!("{path} at {at} is not valid YAML")))?;
    let Value::Object(config) = config else {
        return Err(Unusable::new(format!("{path} at {at} is not a mapping")));
    };
    let plan = match config.get("pipeline") {
        Some(Value::Object(pipeline)) => pipeline.get("plan"),
        _ => None,
    };
    if !matches!(plan, Some(Value::Object(plan)) if plan.contains_key("approval")) {
        return Err(Unusable::new("config: pipeline.plan.approval is missing"));
    }
    Err(Unusable::new(format!("config: {error}")))
}

/// The sorted dependency paths the diff of the two trees reports, with their modes.
fn changed_paths(store: &GitStore, base: &RevId, head: &RevId) -> Result<Vec<Changed>, Unusable> {
    let opts = DiffOpts {
        raw: true,
        ..DiffOpts::default()
    };
    let changes = store
        .diff(base, head, opts, &[])
        .map_err(|_| Unusable::new("git diff failed"))?;
    let mut changed = Vec::new();
    for file in changes.files {
        if !relevant(&file.path.0) {
            continue;
        }
        let path = String::from_utf8(file.path.0)
            .map_err(|_| Unusable::new("a dependency path is not UTF-8"))?;
        changed.push(Changed {
            path,
            old_mode: file.old_mode,
            new_mode: file.new_mode,
        });
    }
    changed.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(changed)
}

/// The file name of `path`: what follows its last `/`.
fn file_name<T: AsRef<[u8]> + ?Sized>(path: &T) -> &[u8] {
    let path = path.as_ref();
    match path.iter().rposition(|&byte| byte == b'/') {
        Some(slash) => &path[slash + 1..],
        None => path,
    }
}

/// Whether `path` is a dependency path.
fn relevant(path: &[u8]) -> bool {
    let name = file_name(path);
    let named = |list: &[&str]| list.iter().any(|known| known.as_bytes() == name);
    if named(&MANIFESTS.map(|(name, _)| name))
        || named(&LOCKFILES.map(|(name, _)| name))
        || named(&SETTINGS)
    {
        return true;
    }
    CARGO_CONFIGS.iter().any(|config| {
        path == config.as_bytes()
            || path
                .strip_suffix(config.as_bytes())
                .is_some_and(|rest| rest.ends_with(b"/"))
    })
}

fn ecosystem_of(table: &[(&str, Ecosystem)], path: &str) -> Option<Ecosystem> {
    let name = file_name(path);
    table
        .iter()
        .find(|(known, _)| known.as_bytes() == name)
        .map(|(_, ecosystem)| *ecosystem)
}

/// The report, and its numbers of packages and problems.
fn report(
    store: &GitStore,
    base: &RevId,
    head: &RevId,
    changed: &[Changed],
) -> (Value, usize, usize) {
    let mut packages: Vec<(String, String, String, String, Value)> = Vec::new();
    let mut problems: Vec<(String, String)> = Vec::new();
    for change in changed {
        let Some(ecosystem) = ecosystem_of(&LOCKFILES, &change.path) else {
            continue;
        };
        let mut sides = Vec::new();
        for (side, rev, mode) in [
            ("base", base, change.old_mode),
            ("head", head, change.new_mode),
        ] {
            match read_side(store, rev, &change.path, mode)
                .and_then(|data| lock_entries(ecosystem, &data))
            {
                Ok(entries) => sides.push(entries),
                Err(reason) => problems.push((
                    change.path.clone(),
                    format!("cannot read the {side} lockfile: {reason}"),
                )),
            }
        }
        let [before, after] = sides.as_slice() else {
            continue;
        };
        let known: BTreeSet<(&str, &str, &str)> = before
            .iter()
            .map(|entry| {
                (
                    entry.name.as_str(),
                    entry.version.as_str(),
                    entry.source.as_str(),
                )
            })
            .collect();
        for entry in after {
            if known.contains(&(
                entry.name.as_str(),
                entry.version.as_str(),
                entry.source.as_str(),
            )) {
                continue;
            }
            let previous: BTreeSet<&str> = before
                .iter()
                .filter(|old| old.name == entry.name)
                .map(|old| old.version.as_str())
                .collect();
            let record = serde_json::json!({
                "ecosystem": ecosystem.name(),
                "lockfile": change.path,
                "name": entry.name,
                "version": entry.version,
                "previous": previous.into_iter().collect::<Vec<_>>(),
                "source": entry.source,
                "registry": entry.registry,
                "direct": entry.direct,
                "checksum": entry.checksum,
                "integrity": entry.integrity,
            });
            packages.push((
                change.path.clone(),
                entry.name.clone(),
                entry.version.clone(),
                entry.source.clone(),
                record,
            ));
        }
    }
    let locked: Vec<Ecosystem> = changed
        .iter()
        .filter_map(|change| ecosystem_of(&LOCKFILES, &change.path))
        .collect();
    for change in changed {
        if let Some(ecosystem) = ecosystem_of(&MANIFESTS, &change.path)
            && !locked.contains(&ecosystem)
        {
            problems.push((
                change.path.clone(),
                format!("manifest changed with no {} change", ecosystem.lockfile()),
            ));
        }
    }
    // stable, as Python's sort is
    packages.sort_by(|a, b| (&a.0, &a.1, &a.2, &a.3).cmp(&(&b.0, &b.1, &b.2, &b.3)));
    problems.sort();
    let counts = (packages.len(), problems.len());
    let report = serde_json::json!({
        "base": base.0,
        "head": head.0,
        "changed": changed.iter().map(|change| change.path.as_str()).collect::<Vec<_>>(),
        "packages": packages.into_iter().map(|package| package.4).collect::<Vec<_>>(),
        "problems": problems
            .into_iter()
            .map(|(path, problem)| serde_json::json!({"path": path, "problem": problem}))
            .collect::<Vec<_>>(),
    });
    (report, counts.0, counts.1)
}

/// A lockfile's bytes at `rev` given its mode there: empty when absent, a problem when it is not
/// a regular file or cannot be read.
fn read_side(
    store: &GitStore,
    rev: &RevId,
    path: &str,
    mode: Option<u32>,
) -> Result<Vec<u8>, String> {
    match mode {
        None | Some(0) => Ok(Vec::new()),
        Some(mode) if REGULAR.contains(&mode) => store
            .read_blob(rev, &RepoPath(path.as_bytes().to_vec()))
            .map(Option::unwrap_or_default)
            .map_err(|_| format!("git read failed at {}", rev.0)),
        Some(mode) => Err(format!("not a regular file at {} (mode {mode:06o})", rev.0)),
    }
}

fn lock_entries(ecosystem: Ecosystem, data: &[u8]) -> Result<Vec<Entry>, String> {
    match ecosystem {
        Ecosystem::Cargo => cargo_entries(data),
        Ecosystem::Npm => npm_entries(data),
    }
}

/// Whether `data` holds only what Python's `bytes.strip` strips: space, `\t`, `\n`, `\r`,
/// `\x0b` and `\x0c`.
fn blank(data: &[u8]) -> bool {
    data.iter()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\x0b' | b'\x0c'))
}

// --- Cargo.lock --------------------------------------------------------------

/// One `Cargo.lock` package, checked.
struct CargoPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    dependencies: Vec<String>,
}

/// The `package` tables of a `Cargo.lock`, each checked, so no table is dropped silently.
fn parse_cargo_lock(data: &[u8]) -> Result<Vec<CargoPackage>, String> {
    let text = std::str::from_utf8(data).map_err(|_| "not UTF-8".to_owned())?;
    if blank(data) {
        return Ok(Vec::new());
    }
    let lock: toml::Table = text.parse().map_err(|_| "not valid TOML".to_owned())?;
    let mut keys: Vec<&String> = lock.keys().collect();
    keys.sort();
    if let Some(key) = keys
        .into_iter()
        .find(|key| !CARGO_LOCK_KEYS.contains(&key.as_str()))
    {
        return Err(format!("unknown top-level key {}", repr_str(key)));
    }
    let tables = match lock.get("package") {
        None => return Ok(Vec::new()),
        Some(toml::Value::Array(tables)) => tables,
        Some(_) => return Err("package is not an array of tables".to_owned()),
    };
    let mut packages = Vec::new();
    for (index, table) in tables.iter().enumerate() {
        let number = index + 1;
        let toml::Value::Table(table) = table else {
            return Err(format!("package {number} is not a table"));
        };
        let text = |key: &str| match table.get(key) {
            Some(toml::Value::String(value)) if !value.is_empty() => Some(value.clone()),
            _ => None,
        };
        let (Some(name), Some(version)) = (text("name"), text("version")) else {
            return Err(format!("package {number} has no string name and version"));
        };
        let optional = |key: &str| match table.get(key) {
            None => Ok(None),
            Some(toml::Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(format!(
                "package {number} ({name}) has a {key} that is not a string"
            )),
        };
        let source = optional("source")?;
        let checksum = optional("checksum")?;
        let dependencies = match table.get("dependencies") {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    format!(
                        "package {number} ({name}) has dependencies that are not a list of strings"
                    )
                })?,
            Some(_) => {
                return Err(format!(
                    "package {number} ({name}) has dependencies that are not a list of strings"
                ));
            }
        };
        let mut keys: Vec<&String> = table.keys().collect();
        keys.sort();
        if let Some(key) = keys
            .into_iter()
            .find(|key| !CARGO_PACKAGE_KEYS.contains(&key.as_str()))
        {
            return Err(format!(
                "package {number} ({name}) has an unknown key {}",
                repr_str(key)
            ));
        }
        packages.push(CargoPackage {
            name,
            version,
            source,
            checksum,
            dependencies,
        });
    }
    Ok(packages)
}

/// Every `Cargo.lock` package with a source, direct when a path package depends on it.
fn cargo_entries(data: &[u8]) -> Result<Vec<Entry>, String> {
    let packages = parse_cargo_lock(data)?;
    let mut wanted: Vec<(&str, Option<&str>)> = Vec::new();
    for member in packages.iter().filter(|package| package.source.is_none()) {
        for dependency in &member.dependencies {
            let mut parts = dependency.split(' ');
            let name = parts.next().unwrap_or_default();
            wanted.push((name, parts.next()));
        }
    }
    Ok(packages
        .iter()
        .filter_map(|package| {
            let source = package.source.as_ref()?;
            let direct = wanted.iter().any(|(name, version)| {
                *name == package.name && version.is_none_or(|version| version == package.version)
            });
            Some(Entry {
                name: package.name.clone(),
                version: package.version.clone(),
                source: source.clone(),
                registry: CRATES_IO.contains(&source.as_str()),
                direct,
                checksum: package.checksum.clone(),
                integrity: None,
            })
        })
        .collect())
}

// --- pnpm-lock.yaml ----------------------------------------------------------

/// Whether Python reads `value` as false: null, false, zero, or an empty string, list or mapping.
fn falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(value) => !value,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
    }
}

/// The mapping `key` of `map` holds, read as Python's `map.get(key) or {}`: a falsy value is
/// empty, and any other value that is not a mapping is `None`.
fn mapping_or_empty<'a>(
    map: &'a Map<String, Value>,
    key: &str,
) -> Option<Option<&'a Map<String, Value>>> {
    match map.get(key) {
        None => Some(None),
        Some(value) if falsy(value) => Some(None),
        Some(Value::Object(inner)) => Some(Some(inner)),
        Some(_) => None,
    }
}

/// Name and version of a pnpm `packages` key: `name@version`, a peer suffix `(…)` cut and one
/// leading `/` dropped.
fn split_key(key: &str) -> Result<(String, String), String> {
    let bare = key.split('(').next().unwrap_or_default();
    let bare = bare.strip_prefix('/').unwrap_or(bare);
    match bare.rfind('@') {
        Some(at) if at > 0 && at + 1 < bare.len() => {
            Ok((bare[..at].to_owned(), bare[at + 1..].to_owned()))
        }
        _ => Err(format!("unrecognised package key {}", repr_str(key))),
    }
}

/// `value` as compact JSON, `json.dumps(value, sort_keys=True, separators=(",", ":"),
/// ensure_ascii=False)`.
fn compact(value: &Value) -> String {
    let scalar = |json: Json| dumps(&json, Style::LINE);
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => to_json(number).map_or_else(|_| number.to_string(), scalar),
        Value::String(text) => scalar(Json::String(text.clone())),
        Value::Array(items) => {
            let items: Vec<String> = items.iter().map(compact).collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            let entries: Vec<String> = entries
                .into_iter()
                .map(|(key, value)| {
                    format!("{}:{}", scalar(Json::String(key.clone())), compact(value))
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
    }
}

/// A git or directory resolution field in a source: a string as is, absent or null as `None`,
/// anything else as compact JSON.
fn field(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "None".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(value) => compact(value),
    }
}

/// The source of a pnpm `resolution`, and whether it is the npm registry.
fn npm_source(resolution: Option<&Value>) -> (String, bool) {
    if let Some(Value::Object(map)) = resolution {
        if map.len() == 1 && map.contains_key("integrity") {
            return (NPM_REGISTRY.to_owned(), true);
        }
        if let Some(Value::String(tarball)) = map.get("tarball") {
            return (tarball.clone(), false);
        }
        match map.get("type") {
            Some(Value::String(kind)) if kind == "git" => {
                return (
                    format!(
                        "git+{}#{}",
                        field(map.get("repo")),
                        field(map.get("commit"))
                    ),
                    false,
                );
            }
            Some(Value::String(kind)) if kind == "directory" => {
                return (format!("directory:{}", field(map.get("directory"))), false);
            }
            _ => {}
        }
    }
    (compact(resolution.unwrap_or(&Value::Null)), false)
}

/// (name, version) of every direct dependency of every importer.
fn importer_pairs(lock: &Map<String, Value>) -> Result<BTreeSet<(String, String)>, String> {
    let whole = Value::Object(lock.clone());
    let importers: Vec<&Value> = match lock.get("importers") {
        None | Some(Value::Null) => vec![&whole],
        Some(Value::Object(importers)) => importers.values().collect(),
        Some(_) => return Err("importers is not a mapping".to_owned()),
    };
    let mut pairs = BTreeSet::new();
    for importer in importers {
        let Value::Object(importer) = importer else {
            return Err("an importer is not a mapping".to_owned());
        };
        for group in ["dependencies", "devDependencies", "optionalDependencies"] {
            let Some(deps) = mapping_or_empty(importer, group) else {
                return Err(format!("{group} of an importer is not a mapping"));
            };
            for (name, spec) in deps.into_iter().flatten() {
                let version = match spec {
                    Value::Object(spec) => spec.get("version"),
                    spec => Some(spec),
                };
                let Some(Value::String(version)) = version else {
                    continue;
                };
                let version = version.split('(').next().unwrap_or_default();
                let version = version.trim_start_matches('/');
                match version.rfind('@') {
                    // an alias: `real@1.0.0`
                    Some(at) if at > 0 => {
                        pairs.insert((version[..at].to_owned(), version[at + 1..].to_owned()))
                    }
                    _ => pairs.insert((name.clone(), version.to_owned())),
                };
            }
        }
    }
    Ok(pairs)
}

/// Every package of a `pnpm-lock.yaml`, deduplicated and sorted with a missing value read as an
/// empty string.
fn npm_entries(data: &[u8]) -> Result<Vec<Entry>, String> {
    let text = std::str::from_utf8(data).map_err(|_| "not UTF-8".to_owned())?;
    if blank(data) {
        return Ok(Vec::new());
    }
    let lock = parse_yaml(text).map_err(|_| "not valid YAML".to_owned())?;
    let Value::Object(lock) = lock else {
        return Err("not a mapping".to_owned());
    };
    let Some(packages) = mapping_or_empty(&lock, "packages") else {
        return Err("packages is not a mapping".to_owned());
    };
    let direct = importer_pairs(&lock)?;
    let mut entries = BTreeSet::new();
    for (key, entry) in packages.into_iter().flatten() {
        let (name, version) = split_key(key)?;
        let resolution = match entry {
            Value::Object(entry) => entry.get("resolution"),
            _ => None,
        };
        let (source, registry) = npm_source(resolution);
        let integrity = match resolution {
            Some(Value::Object(map)) => map
                .get("integrity")
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        };
        let is_direct = direct.contains(&(name.clone(), version.clone()));
        entries.insert(Entry {
            name,
            version,
            source,
            registry,
            direct: is_direct,
            checksum: None,
            integrity,
        });
    }
    let mut entries: Vec<Entry> = entries.into_iter().collect();
    entries.sort_by(|a, b| {
        let key = |entry: &Entry| {
            (
                entry.name.clone(),
                entry.version.clone(),
                entry.source.clone(),
                entry.registry,
                entry.direct,
                entry.checksum.clone().unwrap_or_default(),
                entry.integrity.clone().unwrap_or_default(),
            )
        };
        key(a).cmp(&key(b))
    });
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn out_paths_normalise_as_python_paths() {
        for (given, expected) in [
            ("out", "out"),
            ("out/", "out"),
            ("a//b/./c/", "a/b/c"),
            ("./a", "a"),
            (".", "."),
            ("./", "."),
            ("/", "/"),
            ("//", "//"),
            ("///x", "/x"),
            ("//x//y", "//x/y"),
            ("a/../b", "a/../b"),
        ] {
            assert_eq!(python_path(given), expected, "{given}");
        }
    }

    #[test]
    fn dependency_paths_are_recognised() {
        for path in [
            "Cargo.toml",
            "crates/a/Cargo.lock",
            "web/package.json",
            "web/pnpm-lock.yaml",
            "pnpm-workspace.yaml",
            "x/.npmrc",
            ".cargo/config.toml",
            "x/.cargo/config",
        ] {
            assert!(relevant(path.as_bytes()), "{path}");
        }
        for path in [
            "README.md",
            "x.cargo/config",
            "Cargo.toml.bak",
            "cargo/config",
        ] {
            assert!(!relevant(path.as_bytes()), "{path}");
        }
    }

    #[test]
    fn compact_json_is_sorted_and_unescaped() {
        let value = serde_json::json!({"b": [1, 2.5, null], "a": "é\n", "c": {"z": true}});
        assert_eq!(
            compact(&value),
            "{\"a\":\"é\\n\",\"b\":[1,2.5,null],\"c\":{\"z\":true}}"
        );
    }

    #[test]
    fn pnpm_falsy_groups_read_as_empty() {
        let lock = b"packages: 0\nimporters:\n  .:\n    dependencies: ''\n";
        assert_eq!(npm_entries(lock), Ok(Vec::new()));
        assert_eq!(
            npm_entries(b"packages: [1]\n"),
            Err("packages is not a mapping".to_owned())
        );
    }

    #[test]
    fn resolution_fields_render_as_documented() {
        let resolution = serde_json::json!({"type": "git", "repo": "https://x", "commit": 7});
        assert_eq!(npm_source(Some(&resolution)).0, "git+https://x#7");
        let resolution = serde_json::json!({"type": "directory"});
        assert_eq!(npm_source(Some(&resolution)).0, "directory:None");
        assert_eq!(npm_source(None).0, "null");
    }
}
