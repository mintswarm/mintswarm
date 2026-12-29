//! `mintswarm-server pr snapshot`: reads a pull request's PR snapshot as the keeper, with a
//! token minted in process, and prints it on stdout as one JSON document and LF.
//! `mintswarm-server pr close` and `pr reopen` close and reopen a pull request as the keeper,
//! printing nothing; a reopen GitHub refuses exits [`REOPEN_REFUSED`]. The keeper's App config
//! is refused when it is missing, has no usable slug, or is the bee's, and an inherited
//! `MSW_TOKEN` is never read.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::PrNumber;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, ReopenOutcome};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, one GitHub answered, or a snapshot that
/// could not be written.
pub const FAILED: u8 = 1;
/// The exit code of a reopen GitHub refused.
pub const REOPEN_REFUSED: u8 = 3;

/// A state change of a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Close it.
    Close,
    /// Reopen it.
    Reopen,
}

impl Action {
    /// The subcommand's name in its stderr lines.
    pub fn name(self) -> &'static str {
        match self {
            Self::Close => "pr close",
            Self::Reopen => "pr reopen",
        }
    }
}

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The pull request number.
    pub pr: u64,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why a `pr` subcommand did not finish.
#[derive(Debug, thiserror::Error)]
enum PrCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error("the snapshot could not be written to stdout")]
    Write,
    #[error("GitHub refused to reopen the pull request")]
    ReopenRefused,
}

impl PrCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Records(_) => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_) | Self::Write => FAILED,
            Self::ReopenRefused => REOPEN_REFUSED,
        }
    }
}

/// Runs `pr snapshot`: reads the snapshot of the pull request `request` names on GitHub at
/// `source` as the keeper, with `lookup` reading the environment and `key_env` the key store's
/// environment, and writes it to `stdout` as JSON and LF. Gives 0 with the snapshot; otherwise
/// writes nothing to `stdout` and one `mintswarm-server pr snapshot: ` line to `stderr`, and
/// gives [`REFUSED`] for a bad argument or a refusal before GitHub is reached, and [`FAILED`]
/// for anything else.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match snapshot(request, source, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line("pr snapshot", &error));
            error.exit_code()
        }
    }
}

async fn snapshot(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), PrCommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| PrCommandError::Repo(request.repo.clone()))?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<PrCommandError>)?;
    let snapshot = keeper.pr_snapshot(PrNumber(request.pr)).await?;
    let mut text = serde_json::to_string(&snapshot).map_err(|_| PrCommandError::Write)?;
    text.push('\n');
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| PrCommandError::Write)
}

/// Runs `pr close` or `pr reopen` on the pull request `request` names on GitHub at `source` as
/// the keeper, with `lookup` reading the environment and `key_env` the key store's environment.
/// Gives 0 when done, printing nothing; otherwise one `mintswarm-server pr close: ` or
/// `mintswarm-server pr reopen: ` line on `stderr`, and [`REOPEN_REFUSED`] for a reopen GitHub
/// refused, [`REFUSED`] for a bad argument or a refusal before GitHub is reached, and [`FAILED`]
/// for anything else.
pub async fn run_state(
    action: Action,
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stderr: &mut impl Write,
) -> u8 {
    match set_state(action, request, source, lookup, key_env).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(action.name(), &error));
            error.exit_code()
        }
    }
}

async fn set_state(
    action: Action,
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<(), PrCommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| PrCommandError::Repo(request.repo.clone()))?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<PrCommandError>)?;
    let pr = PrNumber(request.pr);
    match action {
        Action::Close => keeper.close_pr(pr).await?,
        Action::Reopen => match keeper.reopen_pr(pr).await? {
            ReopenOutcome::Reopened => {}
            ReopenOutcome::Refused => return Err(PrCommandError::ReopenRefused),
        },
    }
    Ok(())
}
