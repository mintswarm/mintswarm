//! `mintswarm-runner tool field`: writing one tracker role of an issue, the port of
//! `msw-state.py set` and `short-title set`, over `mintswarm_github`'s [`FieldClient`] and
//! [`StatusClient`]. Its contract is in `.mintswarm/dogfood/github/README.md`, step 12.
//!
//! - `<name> set <value> --issue N --base COMMIT --repo OWNER/NAME` writes `value` to the role
//!   [`TrackerField`] maps `name` to, `state` or `short-title`, in field or labels mode as that
//!   section of the tracker mapping at the base commit says, never the worktree's.
//!
//! The mapping is the one the project's tracker on `--repo` names, read at the base commit's
//! settings location through the git location reader, from the checkout's own repository: the
//! project record comes from the setup file in the checkout. Its `state` may take either form,
//! flat `options` or `states` and `extra`, read through [`TrackerMapping`]. The tool reads no
//! `actions` from the mapping or the settings.
//!
//! The checks run in this order, and each refusal exits 2 with one `field: ` line on stderr
//! before any request: the arguments; the `--repo` shape; `--issue`; `--base`, a full commit id;
//! the name, which must have a role this tool writes; the repository's owner and name as GitHub
//! names them; the setup file in the checkout; the checkout's repository, which must hold the
//! definitions location in tree; the project's tracker on `--repo`; its mapping at the base; the
//! role's section in it and the value, one of the state's options for `state`, or
//! [`short_title::is_name`]'s shape for `short-title`; for `state` only, the repository config
//! at the base, read through the same setup file and location reader
//! ([`fact::item::base_config`]), which the `state_changed` item is read with; and a non-empty
//! `MSW_TOKEN`, the only
//! credential, which the tool never mints.
//!
//! - **`state`** reads the current value first. When the issue already holds it, the field or
//!   label write is skipped and the tool prints `state: unchanged`; otherwise it writes the value
//!   and prints `state: <value>`. Either way, with `tracker.state.status: issue_status` and an
//!   option that names a `status`, it then reads the issue status and, when it is another, sets
//!   it and reads it back in a fresh pass, so a rerun repairs a status GitHub moved.
//! - **Recording.** Only after a `state` write that changed the value, and after the status
//!   sync, the tool's last tracker write, it reads the issue once more (`GET issues/N`) for the
//!   fact's item, through [`fact::item`] and the config at the base, and appends a
//!   `state_changed` fact to the fact journal (`MINTSWARM_JOURNAL`, else under `HOME`, read
//!   through the environment closure) with `mintswarm.state.from` the value its check read, or
//!   `none` when the issue held no single value of `tracker.state.options` (none, several, or
//!   one that is not among them), `mintswarm.state.to` the
//!   value, and provenance `live` from `tool`. `state: unchanged` records nothing. A failed read
//!   or append is one `field: wrote <value> but state_changed was not recorded: …` line on
//!   stderr and exit 1: the write stands.
//! - **`short-title`** writes only when the issue holds none: a non-blank text in field mode
//!   (the literal `none` included) or a label matching the pattern in labels mode means it is
//!   set, and the tool prints `short-title: already set`; otherwise it writes the value and
//!   prints `short-title: <value>`.
//!
//! A field-mode id is resolved by name, in this order: the issue's own entry for the field, the
//! per-account cache `msw-state.py fields resolve` writes (read only here: `MSW_FIELD_CACHE`,
//! else `$HOME/.config/mintswarm/issue-fields.json`, keyed by the `--repo` owner in any case and
//! then by field name), then the organisation's fields. When an error calls for it
//! ([`FieldError::should_resolve_again`]), the id is resolved once more in a fresh pass, skipping
//! the one that failed, the check before the write is repeated, and the write is retried once.
//! Any failure once requests have started exits 1 with one `field: ` line on stderr: no id
//! found, a write rejected with no other id found, a status read-back that differs, or any other
//! GitHub or transport failure.
//!
//! Free text goes through the single-select client unchanged: a short title is written through a
//! [`FieldRef`] whose only option is the value, so the write's option check passes and its
//! answer check compares GitHub's answer with that same value. Labels mode checks for a short
//! title with a read whose option list is empty: no matching label reads as unset, one as
//! `option_unmapped` and several as a conflict, so any match means set.
//!
//! The environment is read only through the closure the caller passes in, and the tool starts
//! no process other than git, through [`GitStore`].

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mintswarm_config::{
    RepoConfig, StateSettings, StatusMode, TrackerField, TrackerMapping, load_tracker_mapping,
};
use mintswarm_domain::facts::catalogue::{Provenance, ProvenanceKind, ProvenanceSource};
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::short_title;
use mintswarm_github::{FieldClient, FieldPass, GitHubFieldCatalogue, StatusClient, Token};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::Value;

use super::changed::{failure, setup_error};
use super::fact;
use super::msw_vcs::checked_base;
use super::plan_args::{self, Spec};
use super::project_setup::{checkout_repository, record};
use super::run_gates::Env;
use super::tracker::{read_token, reads, runtime, split_repo};
use crate::exec::git::{GitError, GitLocationReader, GitStore};
use crate::journal::{self, JOURNAL_ENV};

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool field --worktree DIR <name> set <value> --issue N --base COMMIT --repo OWNER/NAME";

/// The variable naming the field id cache.
pub const CACHE_VAR: &str = "MSW_FIELD_CACHE";

/// The field id cache under `$HOME` when [`CACHE_VAR`] is unset.
const HOME_CACHE: &str = ".config/mintswarm/issue-fields.json";

const SPEC: Spec = Spec {
    required: &["--issue", "--base", "--repo"],
    optional: &[],
    usage: USAGE,
    issue: true,
};

/// Why a run stopped: input it cannot use, exit 2, or a failure once requests started, exit 1.
#[derive(Debug)]
enum Stop {
    Unusable(String),
    Failed(String),
}

impl From<Unusable> for Stop {
    fn from(unusable: Unusable) -> Self {
        Stop::Unusable(unusable.message().to_owned())
    }
}

/// What a run did to the role, for its stdout line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Done {
    /// The value was written.
    Written,
    /// The `state` value was already current.
    Unchanged,
    /// The issue already holds a short title.
    AlreadySet,
}

/// Runs `tool field` with the arguments after it, in the job's worktree `worktree`, reading the
/// environment through `env` and sending to the API at `api_base`, on a runtime of its own.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match runtime() {
        Ok(runtime) => runtime.block_on(set(argv, worktree, env, api_base, stdout, stderr)),
        Err(message) => report(Stop::Unusable(message), stderr),
    }
}

/// `tool field` with the arguments after it, as [`run`] runs it, on the caller's runtime.
pub async fn set(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    api_base: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match command(argv, cwd, env, api_base).await {
        Ok((field, value, done)) => {
            let _ = match done {
                Done::Written => writeln!(stdout, "{}: {value}", field.name()),
                Done::Unchanged => writeln!(stdout, "{}: unchanged", field.name()),
                Done::AlreadySet => writeln!(stdout, "{}: already set", field.name()),
            };
            Ok(Verdict::Clean)
        }
        Err(stop) => report(stop, stderr),
    }
}

/// The outcome of `stop`, with its one `field: ` line on `stderr`.
fn report(stop: Stop, stderr: &mut impl Write) -> Outcome {
    match stop {
        Stop::Unusable(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "field: {unusable}");
            Err(unusable)
        }
        Stop::Failed(message) => {
            let _ = writeln!(stderr, "field: {message}");
            Ok(Verdict::Hit)
        }
    }
}

/// The checked arguments of a run.
struct Request<'a> {
    owner: &'a str,
    repo: &'a str,
    issue: u64,
    token: Token,
    api_base: &'a str,
    cache: Option<PathBuf>,
    fields: FieldClient,
    statuses: StatusClient,
}

async fn command(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    api_base: &str,
) -> Result<(TrackerField, String, Done), Stop> {
    let args: Vec<&str> = argv
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<_>>()
        .ok_or_else(|| Stop::Unusable(format!("arguments must be UTF-8; {USAGE}")))?;
    let [name, "set", value, ..] = args.as_slice() else {
        return Err(Stop::Unusable(USAGE.to_owned()));
    };
    let flags = plan_args::parse(&argv[3..], &SPEC)?;
    let (owner, repo) = split_repo(flags.required("--repo")).map_err(Stop::Unusable)?;
    let issue = flags
        .required("--issue")
        .parse::<u64>()
        .map_err(|_| Stop::Unusable(format!("--issue is out of range; {USAGE}")))?;
    let (store, top, base) = base_commit(cwd, flags.required("--base"))?;

    let field = TrackerField::from_name(name).ok_or_else(|| {
        Stop::Unusable(format!(
            "{name:?} names no tracker role this tool writes: state or short-title"
        ))
    })?;
    // The clients check the repository's owner and name as GitHub names them, so a name GitHub
    // refuses is an argument refused before the setup is read.
    let fields = FieldClient::new(api_base, owner, repo)
        .map_err(|e| Stop::Unusable(format!("--repo: {e}")))?;
    let statuses = StatusClient::new(api_base, owner, repo)
        .map_err(|e| Stop::Unusable(format!("--repo: {e}")))?;
    let mapping = base_mapping(&store, &top, &base, flags.required("--repo")).await?;
    let role = Role::of(field, &mapping, value)?;
    // Only a state write records a fact, so only `state` reads the config its item needs.
    let config = match field {
        TrackerField::State => Some(
            fact::item::base_config_async(cwd, flags.required("--base"))
                .await
                .map_err(|e| {
                    Stop::Unusable(format!(
                        "the config at the base, for the state_changed item: {e}"
                    ))
                })?,
        ),
        _ => None,
    };
    let token = read_token(env).map_err(Stop::Unusable)?;
    let request = Request {
        owner,
        repo,
        issue,
        token,
        api_base,
        cache: cache_path(env),
        fields,
        statuses,
    };
    let (done, from) = role.write(&request, value).await?;
    if let (Some(config), Done::Written) = (&config, done) {
        record_state(&request, config, from, value, env)
            .await
            .map_err(|e| {
                Stop::Failed(format!(
                    "wrote {value} but state_changed was not recorded: {e}"
                ))
            })?;
    }
    Ok((field, (*value).to_owned(), done))
}

/// The value `state_changed` records as `from` when the issue holds none.
pub const NO_STATE: &str = "none";

/// Appends `state_changed` from `from` to `to` on the request's issue, read once more for the
/// item, to the journal the environment names.
async fn record_state(
    request: &Request<'_>,
    config: &RepoConfig,
    from: Option<String>,
    to: &str,
    env: Env<'_>,
) -> Result<(), String> {
    let reads = reads(request.api_base, request.owner, request.repo)?;
    let resolved = fact::item::read(
        &reads,
        &request.token,
        config,
        request.owner,
        request.repo,
        request.issue,
    )
    .await?;
    let dir = journal::directory(env(JOURNAL_ENV).as_deref(), env("HOME").as_deref())
        .map_err(|e| e.to_string())?;
    let time = fact::now_nanos(SystemTime::now()).map_err(|e| e.message().to_owned())?;
    let state = Fact::StateChanged(LogFact {
        item: resolved.item,
        time,
        concerns: None,
        attributes: kinds::StateChanged {
            provenance: Provenance {
                kind: ProvenanceKind::Live,
                source: ProvenanceSource::Tool,
                gaps: None,
            },
            from: from.unwrap_or_else(|| NO_STATE.to_owned()),
            to: to.to_owned(),
        },
    });
    fact::write(&state, &dir, &fact::origin(), SystemTime::now)
        .map(|_| ())
        .map_err(|e| e.message().to_owned())
}

/// The repository at `cwd`, the top of its work tree, and `base`, which must be a full commit id
/// of it.
fn base_commit(cwd: &Path, base: &str) -> Result<(GitStore, PathBuf, RevId), Stop> {
    let checkout = match GitStore::open_checkout(cwd) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => {
            return Err(Stop::Unusable("not in a repository".to_owned()));
        }
        Err(error) => return Err(failure(&error).into()),
    };
    let base =
        checked_base(&checkout.store, base).map_err(|setup| setup_error(&setup, "--base"))?;
    Ok((checkout.store, checkout.top, base))
}

/// The typed mapping of the project's tracker on `repo` at `base`: the record from the setup
/// file in the work tree `top`, and the mapping read through the git location reader over the
/// checkout's repository in `store`.
async fn base_mapping(
    store: &GitStore,
    top: &Path,
    base: &RevId,
    repo: &str,
) -> Result<TrackerMapping, Stop> {
    let record = record(top).map_err(|error| Stop::Unusable(error.to_string()))?;
    let repository = checkout_repository(&record).map_err(Stop::Unusable)?;
    let tracker = record
        .trackers()
        .iter()
        .find(|tracker| tracker.locator.eq_ignore_ascii_case(repo))
        .ok_or_else(|| {
            Stop::Unusable(format!(
                "--repo {repo} is the repository of no tracker of the project"
            ))
        })?;
    let reader = GitLocationReader::new(store, repository);
    let mapping = load_tracker_mapping(&reader, &record, &tracker.tracker_key, base)
        .await
        .map_err(|error| Stop::Unusable(format!("the tracker mapping at the base: {error}")))?;
    TrackerMapping::from_document(mapping.typed())
        .map_err(|error| Stop::Unusable(format!("{} at the base: {error}", mapping.source().name)))
}

/// The field id cache's path: [`CACHE_VAR`] when set and non-empty, else [`HOME_CACHE`] under
/// `$HOME`, else none.
fn cache_path(env: Env<'_>) -> Option<PathBuf> {
    let set = |name| env(name).filter(|value| !value.is_empty());
    set(CACHE_VAR)
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(HOME_CACHE)))
}

/// The role a run writes, with what its block at the base says.
enum Role<'a> {
    State {
        settings: &'a StateSettings,
        status: Option<&'a str>,
    },
    ShortTitle {
        source: &'a FieldSource,
    },
}

impl<'a> Role<'a> {
    /// `field`'s role in `mapping`, with `value` checked against it.
    fn of(field: TrackerField, mapping: &'a TrackerMapping, value: &str) -> Result<Role<'a>, Stop> {
        let missing = || {
            Stop::Unusable(format!(
                "the tracker mapping at the base has no {} section",
                field.role().trim_start_matches("tracker.")
            ))
        };
        match field {
            TrackerField::State => {
                let settings = mapping.state().ok_or_else(missing)?;
                let option = settings.option(value).ok_or_else(|| {
                    let names: Vec<&str> =
                        settings.options.iter().map(|o| o.name.as_str()).collect();
                    Stop::Unusable(format!(
                        "{value:?} is not one of the mapping's state options: {}",
                        names.join(", ")
                    ))
                })?;
                let status = match settings.status {
                    StatusMode::IssueStatus => option.status.as_deref(),
                    StatusMode::Off => None,
                };
                Ok(Role::State { settings, status })
            }
            TrackerField::ShortTitle => {
                let source = mapping.short_title().ok_or_else(missing)?;
                if !short_title::is_name(value) {
                    return Err(Stop::Unusable(format!(
                        "{value:?} is not a short title: two or three words of ASCII letters and \
                         digits, single-spaced, at most {} characters",
                        short_title::WIDTH
                    )));
                }
                Ok(Role::ShortTitle { source })
            }
        }
    }

    /// Writes `value` to the role on the request's issue, and syncs the status for `state`; with
    /// what, done, and the `state` value the last check read before the write.
    async fn write(
        &self,
        request: &Request<'_>,
        value: &str,
    ) -> Result<(Done, Option<String>), Stop> {
        let client = &request.fields;
        let write = Writer {
            role: self,
            value,
            issue: request.issue,
            from: RefCell::new(None),
        };
        let done = match self.source() {
            FieldSource::Field { name } => write.field_mode(client, request, name).await?,
            FieldSource::Labels { .. } => {
                let pass = client.pass(&request.token);
                write.attempt(&pass, None).await.map_err(failed)?
            }
        };
        if let Role::State {
            status: Some(status),
            ..
        } = self
        {
            sync_status(request, status).await?;
        }
        Ok((done, write.from.into_inner()))
    }

    fn source(&self) -> &FieldSource {
        match self {
            Role::State { settings, .. } => &settings.source,
            Role::ShortTitle { source } => source,
        }
    }
}

/// One value being written to one role of one issue.
struct Writer<'a> {
    role: &'a Role<'a>,
    value: &'a str,
    issue: u64,
    /// The `state` value the last check before a write read, `None` when the issue held none.
    from: RefCell<Option<String>>,
}

impl Writer<'_> {
    /// The field-mode write: the id resolved, the check, the write, and once more with another
    /// id when the error calls for it.
    async fn field_mode(
        &self,
        client: &FieldClient,
        request: &Request<'_>,
        name: &str,
    ) -> Result<Done, Stop> {
        let pass = client.pass(&request.token);
        if let Some(done) = self.precheck(&pass, name).await? {
            return Ok(done);
        }
        let Some(id) = resolve(&pass, request, self.issue, name, None).await? else {
            return Err(Stop::Failed(format!(
                "no field id found for {name:?} on #{}: set the field on one issue in GitHub, \
                 then run `msw-state.py fields resolve ISSUE`",
                self.issue
            )));
        };
        let error = match self.attempt(&pass, Some(id)).await {
            Ok(done) => return Ok(done),
            Err(error) if error.should_resolve_again() => error,
            Err(error) => return Err(failed(error)),
        };
        // The pass's copy of the issue still holds what was read before the failed write.
        let pass = client.pass(&request.token);
        if let Some(done) = self.precheck(&pass, name).await? {
            return Ok(done);
        }
        let Some(again) = resolve(&pass, request, self.issue, name, Some(id)).await? else {
            return Err(rejected(name, &error));
        };
        match self.attempt(&pass, Some(again)).await {
            Ok(done) => Ok(done),
            Err(error) if error.should_resolve_again() => Err(rejected(name, &error)),
            Err(error) => Err(failed(error)),
        }
    }

    /// The short-title check, which needs no field id, before the id is resolved; nothing for
    /// `state`, whose check reads through the resolved id.
    async fn precheck(&self, pass: &FieldPass<'_>, name: &str) -> Result<Option<Done>, Stop> {
        match self.role {
            Role::ShortTitle { .. } => match pass.read_named(IssueNumber(self.issue), name).await {
                Ok(Some(text)) if !text.trim().is_empty() => Ok(Some(Done::AlreadySet)),
                Ok(_) => Ok(None),
                Err(error) => Err(failed(error)),
            },
            Role::State { .. } => Ok(None),
        }
    }

    /// The check before the write, then the write, with the field id `id` in field mode.
    async fn attempt(&self, pass: &FieldPass<'_>, id: Option<u64>) -> Result<Done, FieldError> {
        match self.role {
            Role::State { settings, .. } => {
                let field = settings.field_ref();
                let current = match pass.read_field(IssueNumber(self.issue), &field, id).await {
                    Ok(FieldRead::Value(current)) if current.name == self.value => {
                        return Ok(Done::Unchanged);
                    }
                    Ok(FieldRead::Value(current)) => Some(current.name),
                    Ok(_) | Err(FieldError::Field(FieldFinding::OptionUnmapped)) => None,
                    Err(error) => return Err(error),
                };
                self.from.replace(current);
                pass.set_field(IssueNumber(self.issue), &field, id, Some(self.value))
                    .await?;
            }
            Role::ShortTitle { source } => {
                if let FieldSource::Labels { .. } = source {
                    let any = FieldRef {
                        source: (*source).clone(),
                        options: Vec::new(),
                    };
                    match pass.read_field(IssueNumber(self.issue), &any, None).await {
                        Ok(FieldRead::Unset) => {}
                        Ok(FieldRead::Value(_) | FieldRead::Conflict(_))
                        | Err(FieldError::Field(FieldFinding::OptionUnmapped)) => {
                            return Ok(Done::AlreadySet);
                        }
                        Err(error) => return Err(error),
                    }
                }
                let only = FieldRef {
                    source: (*source).clone(),
                    options: vec![self.value.to_owned()],
                };
                pass.set_field(IssueNumber(self.issue), &only, id, Some(self.value))
                    .await?;
            }
        }
        Ok(Done::Written)
    }
}

/// The id of the field `name`, from the issue's entry, the cache or the organisation, in that
/// order, skipping `skip`; `None` when no source yields one.
async fn resolve(
    pass: &FieldPass<'_>,
    request: &Request<'_>,
    issue: u64,
    name: &str,
    skip: Option<u64>,
) -> Result<Option<u64>, Stop> {
    let other = |id: &u64| Some(*id) != skip;
    if let Some(id) = pass
        .issue_field_id(IssueNumber(issue), name)
        .await
        .map_err(failed)?
        .filter(other)
    {
        return Ok(Some(id));
    }
    if let Some(path) = &request.cache
        && let Some(id) = cached(path, request.owner, name)?.filter(other)
    {
        return Ok(Some(id));
    }
    // The bot usually cannot read the organisation's fields; a refusal falls through.
    let catalogue = GitHubFieldCatalogue::new(
        request.api_base,
        request.owner,
        request.repo,
        request.token.clone(),
    )
    .map_err(|e| Stop::Failed(e.to_string()))?;
    Ok(catalogue.field_id(name).await.ok().filter(other))
}

/// The id the cache at `path` holds for `owner`, matched in any case, and the field `name`;
/// `None` when the file is missing or holds none. A malformed cache is a failure naming it.
fn cached(path: &Path, owner: &str, name: &str) -> Result<Option<u64>, Stop> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Stop::Failed(format!(
                "cannot read the field id cache {}: {error}",
                path.display()
            )));
        }
    };
    let malformed = || {
        Stop::Failed(format!(
            "the field id cache {} is malformed; fix or remove it",
            path.display()
        ))
    };
    let cache: Value = serde_json::from_str(&text).map_err(|_| malformed())?;
    let accounts = cache.as_object().ok_or_else(malformed)?;
    for ids in accounts.values() {
        let ids = ids.as_object().ok_or_else(malformed)?;
        if !ids.values().all(|id| id.as_u64().is_some()) {
            return Err(malformed());
        }
    }
    Ok(accounts
        .iter()
        .find(|(account, _)| account.eq_ignore_ascii_case(owner))
        .and_then(|(_, ids)| ids.get(name))
        .and_then(Value::as_u64))
}

/// Sets the request's issue status to `status` when it is another, and reads it back in a fresh
/// pass after setting it.
async fn sync_status(request: &Request<'_>, status: &str) -> Result<(), Stop> {
    let client = &request.statuses;
    let pass = client.pass(&request.token);
    let current = pass
        .read_status(IssueNumber(request.issue))
        .await
        .map_err(|e| Stop::Failed(format!("cannot read the issue status: {e}")))?;
    if current.as_deref() == Some(status) {
        return Ok(());
    }
    pass.set_status(IssueNumber(request.issue), status)
        .await
        .map_err(|e| Stop::Failed(format!("cannot set the issue status: {e}")))?;
    let got = client
        .pass(&request.token)
        .read_status(IssueNumber(request.issue))
        .await
        .map_err(|e| Stop::Failed(format!("cannot read the issue status back: {e}")))?;
    if got.as_deref() != Some(status) {
        return Err(Stop::Failed(format!(
            "#{}'s status reads back as {}, not {status:?}",
            request.issue,
            got.map_or_else(|| "none".to_owned(), |name| format!("{name:?}"))
        )));
    }
    Ok(())
}

/// A failure of a read or write.
fn failed(error: FieldError) -> Stop {
    Stop::Failed(error.to_string())
}

/// A write GitHub rejected, with no other id to retry with.
fn rejected(name: &str, error: &FieldError) -> Stop {
    Stop::Failed(format!(
        "GitHub rejected the write to {name:?} and no other field id was found ({error}): the \
         field may lack the option, which an organisation admin adds, or the field was \
         recreated, which `msw-state.py fields resolve ISSUE` fixes"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_is_keyed_by_owner_in_any_case_then_by_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("issue-fields.json");
        assert!(matches!(cached(&path, "acme", "msw-state"), Ok(None)));
        std::fs::write(
            &path,
            r#"{"Acme": {"msw-state": 11, "msw-short-title": 12}}"#,
        )
        .unwrap();
        assert!(matches!(cached(&path, "acme", "msw-state"), Ok(Some(11))));
        assert!(matches!(
            cached(&path, "ACME", "msw-short-title"),
            Ok(Some(12))
        ));
        assert!(matches!(cached(&path, "acme", "Effort"), Ok(None)));
        assert!(matches!(cached(&path, "other", "msw-state"), Ok(None)));
        for bad in [
            "[]",
            "{\"acme\": []}",
            "{\"acme\": {\"x\": \"1\"}}",
            "not json",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(
                matches!(cached(&path, "acme", "x"), Err(Stop::Failed(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_cache_path_prefers_its_variable_then_home() {
        let both = |name: &str| match name {
            CACHE_VAR => Some(OsString::from("/c/ids.json")),
            "HOME" => Some(OsString::from("/home/bee")),
            _ => None,
        };
        assert_eq!(cache_path(&both), Some(PathBuf::from("/c/ids.json")));
        let home = |name: &str| match name {
            CACHE_VAR => Some(OsString::new()),
            "HOME" => Some(OsString::from("/home/bee")),
            _ => None,
        };
        assert_eq!(
            cache_path(&home),
            Some(PathBuf::from(
                "/home/bee/.config/mintswarm/issue-fields.json"
            ))
        );
        assert_eq!(cache_path(&|_: &str| None), None);
    }
}
