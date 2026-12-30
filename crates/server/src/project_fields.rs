//! The operator's admin commands on a tracker's field roles (#313, design #299 §4.4 and §4.6, as
//! #900 re-scopes them): `project fields setup`, `check` and `status`. They are the one place the
//! server lists a field's options, which is why `tests/field_catalogue.rs` leaves this module out
//! of its scan, and they list and write only with the operator's own token.
//!
//! - [`setup`] creates the fields, and the options, that the tracker's mapping names in field
//!   mode and the tracker's field account lacks ([`setup::run`]).
//! - [`check`] compares each field role's listed options with the mapping, records `ok` or the
//!   findings in `field_maps`, then checks the settings location ([`check::run`]).
//! - [`status`] prints each field role's state, `full_checked_at` and active findings.
//!
//! Each command reads the plane's settings at `--config` for the project record. Setup opens no
//! database and writes no file, document or id. The operator's token is read once from
//! `--token-file`, trimmed of surrounding white space, and is used only through an
//! [`OperatorTokens`] that gives it for every read and write; it is never printed or logged, and
//! no error carries it.
//!
//! Exit codes: [`PASSED`] when everything passed, warnings included; [`FAILED`] for an
//! error-level finding, a refusal from GitHub, or a write or record that failed; [`REFUSED`] for
//! a refusal before anything is written: settings that do not load, an unknown project or
//! tracker, an unreadable token file, and a field-mode mapping on a user account, which waits on
//! #2518. Every result is one line on stdout, and every refusal one
//! `mintswarm-server project fields <cmd>: ` line on stderr.

pub mod check;
pub mod settings;
pub mod setup;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mintswarm_config::{PlaneConfig, load_plane_config};
use mintswarm_core::field_maps::{FieldMapKey, PgFieldMaps};
use mintswarm_core::pins::github::GitHubPinHost;
use mintswarm_core::plane;
use mintswarm_core::tracker::github::InstallationTokens;
use mintswarm_domain::project::{OwnerKind, ProjectRecord, Tracker};
use mintswarm_domain::role::{PriorityRole, Role, SizeRole};
use mintswarm_domain::time::format_rfc3339_utc;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{GITHUB_API, MembershipReads, Permissions, Token, TokenError};

/// Everything passed; warnings may have been printed.
pub const PASSED: u8 = 0;
/// An error-level finding, a refusal from GitHub, or a write or record that failed.
pub const FAILED: u8 = 1;
/// A usage error, or a refusal before anything is written.
pub const REFUSED: u8 = 2;

/// The field roles, by name, in the order the commands take them.
pub const FIELD_ROLES: [&str; 2] = [SizeRole::NAME, PriorityRole::NAME];

/// What one of the commands is asked to do.
#[derive(Clone, Debug)]
pub struct Request {
    /// The plane's settings file.
    pub config: PathBuf,
    /// The project, by its id.
    pub project: String,
    /// The tracker, by its key; for `status`, `None` for every tracker of the project.
    pub tracker: Option<String>,
    /// The file holding the operator's token; `setup` and `check` require it.
    pub token_file: Option<PathBuf>,
    /// GitHub's REST API; `None` for the settings' `github.api`, or [`GITHUB_API`] without one.
    pub github_api: Option<String>,
}

/// A refusal before anything is written, as its one line says it.
#[derive(Debug)]
pub(crate) struct Refusal(pub(crate) String);

/// The settings and the project record a command works on, with its tracker when it names one.
pub(crate) struct Loaded {
    /// The plane's settings.
    pub(crate) config: PlaneConfig,
    /// The project's record.
    pub(crate) record: ProjectRecord,
    /// The tracker, for `setup` and `check`.
    pub(crate) tracker: Option<Tracker>,
    /// GitHub's REST API.
    pub(crate) api: String,
}

/// Loads `request`'s settings, project and tracker.
pub(crate) fn load(request: &Request) -> Result<Loaded, Refusal> {
    let text = std::fs::read_to_string(&request.config).map_err(|_| {
        Refusal(format!(
            "cannot read the settings file {}",
            request.config.display()
        ))
    })?;
    let config = load_plane_config(&text, |name| std::env::var_os(name)).map_err(|error| {
        Refusal(format!(
            "the settings file {} does not load: {error}",
            request.config.display()
        ))
    })?;
    let record = config
        .projects
        .iter()
        .find(|record| record.id().0 == request.project)
        .cloned()
        .ok_or_else(|| Refusal(format!("the settings name no project {}", request.project)))?;
    let tracker = match &request.tracker {
        None => None,
        Some(key) => Some(
            record
                .trackers()
                .iter()
                .find(|tracker| tracker.tracker_key.as_str() == key)
                .cloned()
                .ok_or_else(|| {
                    Refusal(format!(
                        "the project {} has no tracker {key}",
                        request.project
                    ))
                })?,
        ),
    };
    let api = request
        .github_api
        .clone()
        .unwrap_or_else(|| config.github.api.clone());
    let api = if api.is_empty() {
        GITHUB_API.to_owned()
    } else {
        api
    };
    Ok(Loaded {
        config,
        record,
        tracker,
        api,
    })
}

/// The operator's token from `path`, trimmed of surrounding white space. Neither the token nor
/// the file's bytes are in the refusal.
pub(crate) fn read_token(path: Option<&Path>) -> Result<Token, Refusal> {
    let path = path.ok_or_else(|| Refusal("--token-file is required".to_owned()))?;
    let bytes = std::fs::read(path)
        .map_err(|_| Refusal(format!("cannot read the token file {}", path.display())))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| Refusal(format!("the token file {} is not text", path.display())))?;
    let token = text.trim();
    if token.is_empty() {
        return Err(Refusal(format!(
            "the token file {} holds no token",
            path.display()
        )));
    }
    Ok(Token::new(token.to_owned(), 0))
}

/// The installation tokens of the operator: the operator's own token, for every repository and
/// every permission set. It mints nothing.
#[derive(Clone)]
pub struct OperatorTokens(Token);

impl OperatorTokens {
    /// The operator's `token`.
    pub fn new(token: Token) -> Self {
        Self(token)
    }
}

impl std::fmt::Debug for OperatorTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OperatorTokens")
    }
}

impl InstallationTokens for OperatorTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Ok(self.0.clone())
    }
}

/// The pin host on `api` over the operator's `token`, which the settings location is read
/// through.
pub(crate) fn operator_host(api: &str, token: &Token) -> GitHubPinHost<OperatorTokens> {
    GitHubPinHost::new(
        api,
        Arc::new(OperatorTokens::new(token.clone())),
        Login(String::new()),
    )
}

/// The owner and the name of a locator `owner/name`.
pub(crate) fn split(locator: &str) -> (&str, &str) {
    locator.split_once('/').unwrap_or((locator, ""))
}

/// Refuses `tracker` when its repository's owner is a person: the field-mode commands resolve an
/// organisation's issue fields only, and a user account's waits on #2518. A read that fails is
/// the error's line, for exit 1.
pub(crate) async fn organisation_only(
    api: &str,
    tracker: &Tracker,
    token: &Token,
) -> Result<Result<(), Refusal>, String> {
    let (owner, name) = split(&tracker.locator);
    let reads = MembershipReads::new(api, owner, name).map_err(|_| {
        format!(
            "the tracker's repository {} is not a valid name",
            tracker.locator
        )
    })?;
    match reads.read_owner_kind(token).await {
        Ok(OwnerKind::Organisation) => Ok(Ok(())),
        Ok(OwnerKind::Person) => Ok(Err(Refusal(format!(
            "the tracker {} is on a user account, whose issue fields are not resolved yet \
             (#2518); only an organisation's are",
            tracker.tracker_key
        )))),
        Err(error) => Err(format!(
            "the owner of {} cannot be read: {error}",
            tracker.locator
        )),
    }
}

/// Writes `line` to `to`; a line that cannot be written is lost, since the exit code still says
/// how the command ended.
pub(crate) fn line(to: &mut impl Write, line: &str) {
    let _ = writeln!(to, "{line}");
}

/// Runs `project fields setup` for `request`, as [`setup::run`] describes: exit [`PASSED`],
/// [`FAILED`] or [`REFUSED`].
pub async fn setup(request: &Request, out: &mut impl Write, err: &mut impl Write) -> u8 {
    setup::run(request, out, err).await
}

/// Runs `project fields check` for `request`, as [`check::run`] describes, with `env` the key
/// store's environment the SecretStore opens with.
pub async fn check(
    request: &Request,
    env: Result<mintswarm_github::KeyStoreEnv, mintswarm_github::KeyStoreError>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    check::run(request, env, out, err).await
}

/// Runs `project fields status` for `request`: one line per (tracker, field role) of the
/// project, or of `--tracker` alone, with its state and `full_checked_at`, `never` before any
/// passing check, or `none` when the role has no row yet; then one indented line per active
/// finding, with its option or issue. Exit [`PASSED`], [`REFUSED`] for settings that do not load
/// or an unknown project or tracker, and [`FAILED`] when the rows cannot be read.
pub async fn status(request: &Request, out: &mut impl Write, err: &mut impl Write) -> u8 {
    let refuse = |err: &mut dyn Write, message: &str| {
        let _ = writeln!(err, "mintswarm-server project fields status: {message}");
    };
    let loaded = match load(request) {
        Ok(loaded) => loaded,
        Err(Refusal(message)) => {
            refuse(err, &message);
            return REFUSED;
        }
    };
    let maps = match plane::database_config(&loaded.config.database)
        .map_err(|error| error.to_string())
        .and_then(|database| plane::open_pool(&database).map_err(|error| error.to_string()))
    {
        Ok(pool) => PgFieldMaps::new(pool),
        Err(error) => {
            refuse(err, &format!("the database cannot be opened: {error}"));
            return FAILED;
        }
    };
    let trackers: Vec<&Tracker> = match &loaded.tracker {
        Some(tracker) => vec![tracker],
        None => loaded.record.trackers().iter().collect(),
    };
    for tracker in trackers {
        for role in FIELD_ROLES {
            let key = FieldMapKey {
                project: loaded.record.id().clone(),
                tracker: tracker.tracker_key.clone(),
                role,
            };
            let row = match maps.get(&key, None).await {
                Ok((row, _)) => row,
                Err(error) => {
                    refuse(
                        err,
                        &format!(
                            "the row of {} {role} cannot be read: {error}",
                            tracker.tracker_key
                        ),
                    );
                    return FAILED;
                }
            };
            let Some(row) = row else {
                line(out, &format!("{} {role} none", tracker.tracker_key));
                continue;
            };
            let full = row
                .full_checked_at
                .map_or_else(|| "never".to_owned(), format_rfc3339_utc);
            line(
                out,
                &format!(
                    "{} {role} {} full_checked_at={full}",
                    tracker.tracker_key,
                    row.state.as_str()
                ),
            );
            for entry in row.drift.iter().filter(|entry| entry.is_active()) {
                let subject = match (&entry.option, &entry.issue) {
                    (Some(option), _) => format!(" {option:?}"),
                    (None, Some(issue)) => format!(" #{}", issue.0),
                    (None, None) if entry.is_nameless() => {
                        let issues: Vec<String> = entry
                            .issues
                            .iter()
                            .map(|mark| format!("#{}", mark.issue.0))
                            .collect();
                        format!(" on {}", issues.join(" "))
                    }
                    (None, None) => String::new(),
                };
                line(out, &format!("  {}{subject}", entry.finding.as_str()));
            }
        }
    }
    PASSED
}
