//! `mintswarm-server workflow-runs approve`: approves a pull request's workflow runs that wait
//! for approval on the head `--head` names, as the keeper, with a token minted in process, and
//! prints the approved runs on stdout as one `workflow_runs` JSON document and LF,
//! `{"approved":[]}` when none waits. Only runs of the given head are approved, and no pull
//! request is read. The keeper's App config is refused when it is missing, has no usable slug,
//! or is the bee's, and an inherited `MSW_TOKEN` is never read.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::RevId;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, one GitHub answered, or a document that
/// could not be written.
pub const FAILED: u8 = 1;

/// The command's name in its stderr lines.
const NAME: &str = "workflow-runs approve";

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The pull request number.
    pub pr: u64,
    /// The head whose waiting runs are approved, a full commit id.
    pub head: String,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `workflow-runs approve` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("--head must be a full commit id, not '{0}'")]
    Head(String),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error("the approved runs could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Records(_) | Self::Head(_) => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_) | Self::Write => FAILED,
        }
    }
}

/// Runs `workflow-runs approve` for `request` on GitHub at `source` as the keeper, with `lookup`
/// reading the environment and `key_env` the key store's environment, and writes the approved
/// runs to `stdout` as JSON and LF. Gives 0 when done; otherwise one
/// `mintswarm-server workflow-runs approve: ` line on `stderr`, and [`REFUSED`] for a bad
/// argument or a refusal before GitHub is reached, and [`FAILED`] for anything else.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match approve(request, source, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(NAME, &error));
            error.exit_code()
        }
    }
}

async fn approve(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), CommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    if !is_commit_id(&request.head) {
        return Err(CommandError::Head(request.head.clone()));
    }
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let approved = keeper
        .approve_workflow_runs(&RevId(request.head.clone()))
        .await?;
    let mut text = serde_json::to_string(&approved).map_err(|_| CommandError::Write)?;
    text.push('\n');
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| CommandError::Write)
}
