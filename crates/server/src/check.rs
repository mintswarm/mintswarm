//! `mintswarm-server check`: the live checks of the plane's own files, each reading only the
//! file it is given, but for the project setup check, which also reads the config and the keeper
//! manifest. [`run`] checks a repository config's state names against the state rule, a
//! keeper App manifest's subscriptions against [`KEEPER_SUBSCRIBED`], the authentication doc
//! against the `mintswarm.auth.v1` contract, the metrics doc's journal line against the OTLP
//! codec, a stage-result schema file, a directory of frontmatter schemas, a directory of
//! data-shape schemas and the Control API's OpenAPI directory against the descriptors, or writes
//! those generated files. With a project setup file, it also loads the repository config through
//! the transitional split, with the keeper's slug-to-role pair from the keeper manifest's `name`,
//! and checks that every code repository of the setup has its repository settings document.
//!
//! A rule a file breaks is a [`Finding`]; a file that cannot be read or written, a text input
//! that is not UTF-8, or a schema or an OpenAPI document that does not generate is an
//! [`Error`].

use std::fmt;
use std::future::{Future, ready};
use std::path::{Path, PathBuf};

use mintswarm_config::{
    CONFIG_FILE, ESCALATED, IMPLEMENTING, LocationReader, Pins, load_project_config,
    load_project_setup, load_repo_config, missing_repository_settings,
};
use mintswarm_core::state_sync::rule::{
    BlockerChange, BlockerChangeKind, Cause, Children, Facts, decide, open_blockers,
};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::project::{AppRole, Location, ProjectRecord};
use mintswarm_domain::tracker::IssueState;
use mintswarm_domain::vcs::{Entry, EntryKind, Listing, RepoPath};
use mintswarm_proto::{otlp, schema};

use crate::control_api;
use crate::webhooks::KEEPER_SUBSCRIBED;

/// The flag of the config check.
pub const CONFIG: &str = "config";
/// The flag of the keeper manifest check.
pub const KEEPER_MANIFEST: &str = "keeper-manifest";
/// The flag of the authentication doc check.
pub const AUTHENTICATION: &str = "authentication";
/// The flag of the metrics doc check.
pub const METRICS: &str = "metrics";
/// The flag of the stage-result schema check.
pub const STAGE_RESULT_SCHEMA: &str = "stage-result-schema";
/// The flag of the frontmatter schemas check.
pub const FRONTMATTER_SCHEMAS: &str = "frontmatter-schemas";
/// The flag of the data-shape schemas check.
pub const DATA_SCHEMAS: &str = "data-schemas";
/// The flag of the Control API's OpenAPI document check.
pub const OPENAPI: &str = "openapi";
/// The flag of the repository settings document check over a project setup file.
pub const PROJECT_SETUP: &str = "project-setup";

/// The commit the project setup check pins both locations at: its reader serves every commit.
const UNPINNED: &str = "0000000000000000000000000000000000000000";

/// The suffix of every file in a schema directory.
const SCHEMA_SUFFIX: &str = ".schema.json";
/// The suffix of every file in the OpenAPI directory.
const OPENAPI_SUFFIX: &str = ".json";

/// The service whose every method the authentication doc names.
pub const AUTH_SERVICE: &str = "mintswarm.auth.v1.AuthService";

/// Each `ActionKind` value with its row label in design #634, §12 or §10.1, in the doc's order.
pub const ACTION_ROWS: [(&str, &str); 23] = [
    ("comment", "Comment on an issue or PR"),
    ("edit_comment", "Edit own comment, react"),
    ("react", "Edit own comment, react"),
    ("update_artefact", "Update a design artefact"),
    ("add_label", "Add or remove a label (incl. `mintswarm`)"),
    ("remove_label", "Add or remove a label (incl. `mintswarm`)"),
    ("set_field", "Set an issue field"),
    ("review", "Review a PR"),
    ("approve_design", "Approve a plan, design or decomposition"),
    ("approve_plan", "Approve a plan, design or decomposition"),
    (
        "approve_decomposition",
        "Approve a plan, design or decomposition",
    ),
    ("settings_write", "Settings-branch write (§10.1)"),
    ("branch_protection", "Branch protection, rulesets"),
    ("rulesets", "Branch protection, rulesets"),
    ("repository_settings", "Repository settings"),
    ("issue_types", "Issue types, issue fields (organisation)"),
    ("issue_fields", "Issue types, issue fields (organisation)"),
    ("merge", "Merge"),
    ("accept_owners", "Accept owners (§10.1)"),
    (
        "runner_registration_token",
        "Runner registration tokens (§10.1)",
    ),
    ("login_token", "Static login tokens (§10.1)"),
    ("revoke_any_session", "Revoking any session (§10.1)"),
    ("plane_settings", "Other plane-record settings (§10.1)"),
];

/// The header that starts the authentication doc's `ActionKind` table.
pub const ACTION_KIND_HEADER: &str = "| `ActionKind` value |";

/// The enums, messages and package the authentication doc names in backticks, besides the
/// service's methods.
pub const CONTRACT_NAMES: [&str; 9] = [
    "ActionKind",
    "AvailabilityState",
    "AvailabilityReason",
    "ClientKind",
    "LinkState",
    "ActionAvailability",
    "ActionRefusal",
    "Secret",
    "mintswarm.common.v1",
];

/// The internal type names the authentication doc never mentions, in any case: it names the
/// behaviour, not the traits behind it.
pub const FORBIDDEN_TERMS: [&str; 2] = ["authprovider", "secretstore"];

/// The heading of the metrics doc's journal line section.
pub const JOURNAL_HEADING: &str = "## Journal lines";

/// The link to the codec the journal line section's prose carries.
pub const CODEC_LINK: &str = "](../../crates/proto/src/otlp.rs)";

/// The terms of the codec's rules, which the journal line section's prose never restates, in
/// any case.
pub const JOURNAL_TERMS: [&str; 6] = [
    "base64",
    "lowercamelcase",
    "stringif",
    "intvalue",
    "sorted",
    "hex",
];

/// The files to check, each optional.
#[derive(Clone, Debug, Default)]
pub struct Paths {
    /// A repository config, `.mintswarm/config.yaml`.
    pub config: Option<PathBuf>,
    /// The keeper App's manifest.
    pub keeper_manifest: Option<PathBuf>,
    /// The authentication architecture doc.
    pub authentication: Option<PathBuf>,
    /// The metrics architecture doc.
    pub metrics: Option<PathBuf>,
    /// The committed stage-result schema.
    pub stage_result_schema: Option<PathBuf>,
    /// The directory of the committed frontmatter schemas, one `<kind>.schema.json` per kind
    /// with frontmatter.
    pub frontmatter_schemas: Option<PathBuf>,
    /// The directory of the committed data-shape schemas, one `<data_kind>.schema.json` per
    /// data shape.
    pub data_schemas: Option<PathBuf>,
    /// The directory of the committed Control API OpenAPI document, holding
    /// [`control_api::OPENAPI_FILE`] alone.
    pub openapi: Option<PathBuf>,
    /// A project setup file, `.mintswarm/dogfood/project-setup.yaml`, whose code repositories
    /// must each have a repository settings document in [`Paths::config`] loaded through the
    /// transitional split with the keeper pair from [`Paths::keeper_manifest`].
    pub project_setup: Option<PathBuf>,
}

/// A rule a checked file breaks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// The flag of the check that found it.
    pub flag: &'static str,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.flag, self.message)
    }
}

/// An input the checks cannot use.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file cannot be read.
    #[error("cannot read {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// A file or its directory cannot be written.
    #[error("cannot write {}: {source}", path.display())]
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// A text input is not UTF-8.
    #[error("{} is not UTF-8", path.display())]
    NotUtf8 {
        /// The file.
        path: PathBuf,
    },
    /// A schema does not generate.
    #[error("a schema does not generate: {0}")]
    Schema(#[from] schema::Error),
    /// The embedded descriptors do not decode, or lack the auth service.
    #[error("the descriptors are unusable: {0}")]
    Descriptors(String),
    /// The Control API's OpenAPI document does not generate.
    #[error("the OpenAPI document does not generate: {0}")]
    OpenApi(#[from] control_api::Error),
    /// The runtime the project config load runs on cannot be built.
    #[error("cannot build a runtime: {0}")]
    Runtime(std::io::Error),
}

/// A generated file of a directory: its name and its bytes.
struct Generated {
    /// The file's name in its directory.
    file_name: String,
    /// The file's text.
    text: String,
}

impl From<schema::SchemaFile> for Generated {
    fn from(file: schema::SchemaFile) -> Self {
        Self {
            file_name: file.file_name,
            text: file.text,
        }
    }
}

/// Runs the check of every path given, in the flags' order, and gives their findings. With
/// `write`, the stage-result schema is written to its path, the frontmatter and data-shape
/// schemas into their directories and the Control API's OpenAPI document into its directory,
/// instead of compared, creating any missing directories and removing any `*.schema.json` in
/// either schema directory, and any `*.json` in the OpenAPI directory, that nothing generates.
///
/// # Errors
///
/// Returns the first input that cannot be used; see [`Error`].
pub fn run(paths: &Paths, write: bool) -> Result<Vec<Finding>, Error> {
    let mut findings = Vec::new();
    if let Some(path) = &paths.config {
        findings.extend(check_config(&read_text(path)?));
    }
    if let Some(path) = &paths.keeper_manifest {
        findings.extend(check_keeper_manifest(&read_text(path)?));
    }
    if let Some(path) = &paths.project_setup {
        findings.extend(match (&paths.config, &paths.keeper_manifest) {
            (Some(config), Some(manifest)) => {
                check_project_setup(&read_text(path)?, &read(config)?, &read_text(manifest)?)?
            }
            _ => vec![finding(
                PROJECT_SETUP,
                "needs a config and a keeper manifest beside it",
            )],
        });
    }
    if let Some(path) = &paths.authentication {
        findings.extend(check_authentication(&read_text(path)?)?);
    }
    if let Some(path) = &paths.metrics {
        findings.extend(check_metrics(&read_text(path)?));
    }
    if let Some(path) = &paths.stage_result_schema {
        let generated = schema::stage_result_schema()?;
        if write {
            write_schema(path, &generated)?;
        } else {
            findings.extend(check_schema(path, &read(path)?, &generated));
        }
    }
    let directories = [
        (
            FRONTMATTER_SCHEMAS,
            "kind's frontmatter schema",
            &paths.frontmatter_schemas,
            schema::frontmatter_schemas as fn() -> Result<Vec<schema::SchemaFile>, schema::Error>,
        ),
        (
            DATA_SCHEMAS,
            "data shape's schema",
            &paths.data_schemas,
            schema::data_schemas,
        ),
    ];
    for (flag, owner, dir, generate) in directories {
        if let Some(dir) = dir {
            let generated: Vec<Generated> = generate()?.into_iter().map(Generated::from).collect();
            if write {
                write_directory(dir, SCHEMA_SUFFIX, &generated)?;
            } else {
                findings.extend(check_directory(
                    flag,
                    owner,
                    dir,
                    SCHEMA_SUFFIX,
                    &generated,
                )?);
            }
        }
    }
    if let Some(dir) = &paths.openapi {
        let generated = [Generated {
            file_name: control_api::OPENAPI_FILE.to_owned(),
            text: control_api::openapi_document()?,
        }];
        if write {
            write_directory(dir, OPENAPI_SUFFIX, &generated)?;
        } else {
            findings.extend(check_directory(
                OPENAPI,
                "Control API OpenAPI document",
                dir,
                OPENAPI_SUFFIX,
                &generated,
            )?);
        }
    }
    Ok(findings)
}

/// The methods of [`AUTH_SERVICE`], from the embedded descriptors, in their order.
///
/// # Errors
///
/// [`Error::Descriptors`] when the descriptors do not decode or lack the service.
pub fn auth_methods() -> Result<Vec<String>, Error> {
    let pool = mintswarm_proto::descriptor_pool().map_err(Error::Descriptors)?;
    let service = pool
        .get_service_by_name(AUTH_SERVICE)
        .ok_or_else(|| Error::Descriptors(format!("no descriptor for {AUTH_SERVICE}")))?;
    Ok(service
        .methods()
        .map(|method| method.name().to_owned())
        .collect())
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(|source| Error::Read {
        path: path.to_path_buf(),
        source,
    })
}

fn read_text(path: &Path) -> Result<String, Error> {
    String::from_utf8(read(path)?).map_err(|_| Error::NotUtf8 {
        path: path.to_path_buf(),
    })
}

fn finding(flag: &'static str, message: impl Into<String>) -> Finding {
    Finding {
        flag,
        message: message.into(),
    }
}

/// The config loads, has `tracker.state` listing [`ESCALATED`], and the state rule reaches a
/// fixed point from every configured name.
fn check_config(text: &str) -> Vec<Finding> {
    let config = match load_repo_config(text) {
        Ok(config) => config,
        Err(error) => return vec![finding(CONFIG, format!("does not load: {error}"))],
    };
    let Some(state) = config.state() else {
        return vec![finding(CONFIG, "has no tracker.state")];
    };
    let names: Vec<&str> = state.options.iter().map(|o| o.name.as_str()).collect();
    let mut findings = Vec::new();
    if !names.contains(&ESCALATED) {
        findings.push(finding(
            CONFIG,
            format!("tracker.state does not list `{ESCALATED}`"),
        ));
    }
    for name in names {
        if let Some(message) = fixpoint_break(name) {
            findings.push(finding(CONFIG, message));
        }
    }
    findings
}

/// Why the state rule does not reach a fixed point in one step from `name`, if it does not: for
/// an issue that is no decomposed parent, and for a parent with each mix of no or one open child
/// and no or one completed child, the state a decision puts the issue in is applied, and the
/// rule decides again on the children facts an evaluation of the new value and state reads.
fn fixpoint_break(name: &str) -> Option<String> {
    let changed = Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(9),
            repository: "mintswarm/mintswarm".to_owned(),
            change: BlockerChangeKind::Closed,
        }],
    };
    let empty = Cause::Triggered {
        blocker_changes: Vec::new(),
    };
    let causes = [Cause::Sweep, empty, changed];
    let blocker_counts = [0, 1, 2, 3, open_blockers(&[], 1)];
    let some = |open, completed| Some(Children { open, completed });
    let children_facts = [None, some(0, 0), some(0, 1), some(1, 0), some(1, 1)];
    for closed in [false, true] {
        for blockers in blocker_counts {
            for children in children_facts {
                for cause in &causes {
                    let first = decide(facts(name, closed, blockers, children), cause);
                    if first.next.is_none() && first.issue.is_none() {
                        continue;
                    }
                    let next = first.next.unwrap_or(name);
                    let closed_now = match first.issue {
                        None => closed,
                        Some(IssueState::Open) => false,
                        Some(IssueState::Closed(_)) => true,
                    };
                    let again = decide(facts(next, closed_now, blockers, children), cause);
                    if again.next.is_some() || again.issue.is_some() {
                        return Some(format!(
                            "the state rule moves `{name}` to `{next}` and then to {:?}, \
                             issue state {:?} (closed {closed}, blockers {blockers}, children \
                             {children:?}, {cause:?})",
                            again.next, again.issue
                        ));
                    }
                }
            }
        }
    }
    None
}

/// The facts an evaluation of `current` reads, with a parent's real `children` counts: it reads
/// them when the parent is open in `implementing`, or closed in any value, since a closed issue
/// is evaluated only on its own close or under the children mark.
fn facts(current: &str, closed: bool, open_blockers: u64, children: Option<Children>) -> Facts<'_> {
    Facts {
        closed,
        open_blockers,
        current,
        children: children.filter(|_| closed || current == IMPLEMENTING),
    }
}

/// The manifest's `default_events` are [`KEEPER_SUBSCRIBED`], in order.
fn check_keeper_manifest(text: &str) -> Vec<Finding> {
    let manifest: serde_json::Value = match serde_json::from_str(text) {
        Ok(manifest) => manifest,
        Err(error) => return vec![finding(KEEPER_MANIFEST, format!("is not JSON: {error}"))],
    };
    let events: Option<Vec<&str>> = manifest
        .get("default_events")
        .and_then(serde_json::Value::as_array)
        .and_then(|events| events.iter().map(serde_json::Value::as_str).collect());
    match events {
        None => vec![finding(
            KEEPER_MANIFEST,
            "default_events is not a list of strings",
        )],
        Some(events) if events == KEEPER_SUBSCRIBED => Vec::new(),
        Some(events) => vec![finding(
            KEEPER_MANIFEST,
            format!(
                "default_events are {events:?}, but the keeper subscribes to \
                 {KEEPER_SUBSCRIBED:?}"
            ),
        )],
    }
}

/// Every code repository of the project `setup` holds has its repository settings document,
/// once `config` is loaded as the `config.yaml` of both its locations, through the transitional
/// split, with the pair of the keeper `manifest`'s `name` and [`AppRole::Keeper`].
fn check_project_setup(setup: &str, config: &[u8], manifest: &str) -> Result<Vec<Finding>, Error> {
    let record = load_project_setup(setup)
        .map_err(|error| error.to_string())
        .and_then(|draft| draft.into_record().map_err(|error| error.to_string()));
    let record = match record {
        Ok(record) => record,
        Err(error) => {
            return Ok(vec![finding(
                PROJECT_SETUP,
                format!("does not load: {error}"),
            )]);
        }
    };
    let name = serde_json::from_str::<serde_json::Value>(manifest)
        .ok()
        .and_then(|manifest| manifest.get("name")?.as_str().map(str::to_owned));
    let Some(name) = name else {
        return Ok(vec![finding(
            PROJECT_SETUP,
            "the keeper manifest has no name to pair with the keeper role",
        )]);
    };
    let reader = OneFileReader::new(&record, config);
    // The reader serves its one file at any commit, so the pins name none in particular.
    let pins = Pins {
        definitions: RevId(UNPINNED.to_owned()),
        settings: RevId(UNPINNED.to_owned()),
    };
    let pairs = [(name, AppRole::Keeper)];
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(Error::Runtime)?;
    let loaded = runtime.block_on(load_project_config(&reader, &record, &pins, Some(&pairs)));
    let config = match loaded {
        Ok(config) => config,
        Err(error) => {
            return Ok(vec![finding(
                PROJECT_SETUP,
                format!("the config does not load through the transitional split: {error}"),
            )]);
        }
    };
    Ok(missing_repository_settings(&config)
        .into_iter()
        .map(|repo_key| {
            finding(
                PROJECT_SETUP,
                format!(
                    "the code repository {repo_key} has no repository settings document \
                     repository-settings/{repo_key}.yaml"
                ),
            )
        })
        .collect())
}

/// A [`LocationReader`] serving one file as the `config.yaml` of a record's definitions and
/// settings locations, at any commit, and nothing else.
struct OneFileReader<'a> {
    /// Each location's repository with the path of its `config.yaml`.
    files: Vec<(String, RepoPath)>,
    /// The file's bytes.
    bytes: &'a [u8],
}

impl<'a> OneFileReader<'a> {
    fn new(record: &ProjectRecord, bytes: &'a [u8]) -> Self {
        let mut files: Vec<(String, RepoPath)> = Vec::new();
        for location in [record.definitions(), record.settings()] {
            let file = (location.repository.clone(), config_path(location));
            if !files.contains(&file) {
                files.push(file);
            }
        }
        Self { files, bytes }
    }
}

/// The path of `config.yaml` under `location`, from its repository's root.
fn config_path(location: &Location) -> RepoPath {
    let path = if location.path.is_empty() {
        CONFIG_FILE.to_owned()
    } else {
        format!("{}/{CONFIG_FILE}", location.path)
    };
    RepoPath(path.into_bytes())
}

impl LocationReader for OneFileReader<'_> {
    fn read(
        &self,
        location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let served = self
            .files
            .iter()
            .any(|(repository, file)| *repository == location.repository && file == path);
        ready(Ok(served.then(|| self.bytes.to_vec())))
    }

    fn list(
        &self,
        location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send {
        let mut entries = self
            .files
            .iter()
            .filter(|(repository, _)| *repository == location.repository)
            .map(|(_, file)| Entry {
                path: file.clone(),
                kind: EntryKind::File,
            })
            .peekable();
        ready(if entries.peek().is_none() {
            Err(RepoReadError::Inaccessible)
        } else {
            Ok(Listing::of_entries(path, entries))
        })
    }
}

/// The first two cells of each row of the doc's `ActionKind` table, or why it cannot be read.
fn action_kind_table(doc: &str) -> Result<Vec<(String, String)>, String> {
    let mut lines = doc
        .lines()
        .skip_while(|line| !line.starts_with(ACTION_KIND_HEADER));
    if lines.next().is_none() {
        return Err("has no ActionKind table".to_owned());
    }
    lines
        .skip(1)
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split(" | ").map(str::trim).collect();
            match cells.as_slice() {
                [value, label, ..] => Ok(((*value).to_owned(), (*label).to_owned())),
                _ => Err(format!("has a short ActionKind row: {line}")),
            }
        })
        .collect()
}

/// The doc maps every `ActionKind` value to its §12 or §10.1 row, names every method of the service and
/// every [`CONTRACT_NAMES`] entry in backticks, and names no [`FORBIDDEN_TERMS`] entry.
fn check_authentication(doc: &str) -> Result<Vec<Finding>, Error> {
    let mut findings = Vec::new();
    match action_kind_table(doc) {
        Err(message) => findings.push(finding(AUTHENTICATION, message)),
        Ok(table) => {
            let expected: Vec<(String, String)> = ACTION_ROWS
                .iter()
                .map(|(value, label)| (format!("`{value}`"), (*label).to_owned()))
                .collect();
            if table != expected {
                let missing: Vec<_> = expected.iter().filter(|row| !table.contains(row)).collect();
                let unexpected: Vec<_> =
                    table.iter().filter(|row| !expected.contains(row)).collect();
                findings.push(finding(
                    AUTHENTICATION,
                    format!(
                        "the ActionKind table is not design #634 §12 and §10.1's: missing {missing:?}, \
                         unexpected {unexpected:?}"
                    ),
                ));
            }
        }
    }
    let methods = auth_methods()?;
    let names = methods
        .iter()
        .map(String::as_str)
        .chain(CONTRACT_NAMES.iter().copied());
    for name in names {
        if !doc.contains(&format!("`{name}`")) {
            findings.push(finding(AUTHENTICATION, format!("does not name `{name}`")));
        }
    }
    let lowercase = doc.to_lowercase();
    for term in FORBIDDEN_TERMS {
        if lowercase.contains(term) {
            findings.push(finding(AUTHENTICATION, format!("mentions {term}")));
        }
    }
    Ok(findings)
}

/// The doc's journal line section, from its heading to the next `## `.
fn journal_section(doc: &str) -> Option<&str> {
    let start = doc.find(&format!("\n{JOURNAL_HEADING}\n"))? + 1;
    let rest = &doc[start..];
    let end = rest[3..].find("\n## ").map_or(rest.len(), |i| i + 4);
    Some(&rest[..end])
}

/// The section's fenced blocks, and its text outside them.
fn fences(section: &str) -> (Vec<String>, String) {
    let mut blocks = Vec::new();
    let mut outside = String::new();
    let mut current: Option<Vec<&str>> = None;
    for line in section.lines() {
        if line.starts_with("```") {
            match current.take() {
                Some(block) => blocks.push(block.join("\n")),
                None => current = Some(Vec::new()),
            }
        } else if let Some(block) = current.as_mut() {
            block.push(line);
        } else {
            outside.push_str(line);
            outside.push('\n');
        }
    }
    (blocks, outside)
}

/// The journal line section shows exactly one line, which the codec decodes and writes back
/// byte for byte, and its prose links the codec and restates none of [`JOURNAL_TERMS`].
fn check_metrics(doc: &str) -> Vec<Finding> {
    let Some(section) = journal_section(doc) else {
        return vec![finding(
            METRICS,
            format!("has no `{JOURNAL_HEADING}` section"),
        )];
    };
    let (blocks, outside) = fences(section);
    let mut findings = Vec::new();
    match blocks.as_slice() {
        [line] => {
            if let Err(error) = otlp::decode_line(line) {
                findings.push(finding(
                    METRICS,
                    format!("the journal line does not decode: {error}"),
                ));
            } else {
                match otlp::json::from_json(line) {
                    Ok(export) if otlp::json::to_json(&export) == *line => {}
                    _ => findings.push(finding(
                        METRICS,
                        "the journal line is not the codec's own output",
                    )),
                }
            }
        }
        _ => findings.push(finding(
            METRICS,
            format!(
                "the journal line section has {} fenced blocks, not one",
                blocks.len()
            ),
        )),
    }
    if !outside.contains(CODEC_LINK) {
        findings.push(finding(
            METRICS,
            "the journal line section does not link crates/proto/src/otlp.rs",
        ));
    }
    let lower = outside.to_lowercase();
    for term in JOURNAL_TERMS {
        if lower.contains(term) {
            findings.push(finding(
                METRICS,
                format!("the journal line section restates a rule: {term}"),
            ));
        }
    }
    findings
}

/// The schema file holds exactly the generated bytes.
fn check_schema(path: &Path, bytes: &[u8], generated: &str) -> Option<Finding> {
    (bytes != generated.as_bytes()).then(|| {
        finding(
            STAGE_RESULT_SCHEMA,
            format!(
                "{} differs from the descriptors; rewrite it with `mintswarm-server check \
                 --stage-result-schema {} --write`",
                path.display(),
                path.display()
            ),
        )
    })
}

/// The names of the files in `dir` ending in `suffix`, sorted; none when `dir` does not exist.
fn generated_files(dir: &Path, suffix: &str) -> Result<Vec<String>, Error> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(Error::Read {
                path: dir.to_path_buf(),
                source,
            });
        }
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| Error::Read {
            path: dir.to_path_buf(),
            source,
        })?;
        if let Some(name) = entry.file_name().to_str()
            && name.ends_with(suffix)
        {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Each generated file is in `dir` with exactly its bytes, and `dir` holds no other file ending
/// in `suffix`; the findings carry `flag`, and a stray file is named as no `owner`, for example
/// no "data shape's schema".
fn check_directory(
    flag: &'static str,
    owner: &str,
    dir: &Path,
    suffix: &str,
    generated: &[Generated],
) -> Result<Vec<Finding>, Error> {
    let rewrite = format!(
        "rewrite them with `mintswarm-server check --{flag} {} --write`",
        dir.display()
    );
    let mut findings = Vec::new();
    for file in generated {
        let path = dir.join(&file.file_name);
        match std::fs::read(&path) {
            Ok(bytes) if bytes == file.text.as_bytes() => {}
            Ok(_) => findings.push(finding(
                flag,
                format!("{} differs from the descriptors; {rewrite}", path.display()),
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => findings.push(finding(
                flag,
                format!("{} is missing; {rewrite}", path.display()),
            )),
            Err(source) => return Err(Error::Read { path, source }),
        }
    }
    for name in generated_files(dir, suffix)? {
        if !generated.iter().any(|file| file.file_name == name) {
            findings.push(finding(
                flag,
                format!("{} is no {owner}; {rewrite}", dir.join(name).display()),
            ));
        }
    }
    Ok(findings)
}

/// Writes every generated file into `dir`, creating it, and removes every other file ending in
/// `suffix` there.
fn write_directory(dir: &Path, suffix: &str, generated: &[Generated]) -> Result<(), Error> {
    std::fs::create_dir_all(dir).map_err(|source| Error::Write {
        path: dir.to_path_buf(),
        source,
    })?;
    for file in generated {
        let path = dir.join(&file.file_name);
        std::fs::write(&path, &file.text).map_err(|source| Error::Write { path, source })?;
    }
    for name in generated_files(dir, suffix)? {
        if !generated.iter().any(|file| file.file_name == name) {
            let path = dir.join(name);
            std::fs::remove_file(&path).map_err(|source| Error::Write { path, source })?;
        }
    }
    Ok(())
}

fn write_schema(path: &Path, generated: &str) -> Result<(), Error> {
    let failed = |source| Error::Write {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    std::fs::write(path, generated).map_err(failed)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use mintswarm_proto::auth::v1::ActionKind;

    use super::ACTION_ROWS;

    /// The fixed table holds exactly the generated `ActionKind` values, so neither drifts alone.
    #[test]
    fn action_rows_hold_the_generated_values() {
        let generated: BTreeSet<String> = (1..=i32::from(u8::MAX))
            .filter_map(|number| ActionKind::try_from(number).ok())
            .map(|kind| {
                kind.as_str_name()
                    .strip_prefix("ACTION_KIND_")
                    .expect("every value has the prefix")
                    .to_ascii_lowercase()
            })
            .collect();
        let fixed: BTreeSet<String> = ACTION_ROWS
            .iter()
            .map(|(value, _)| (*value).to_owned())
            .collect();
        assert_eq!(generated, fixed);
    }
}
