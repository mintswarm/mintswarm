//! `mintswarm-server check-run`: sets the keeper's check run of a name on a pull request's
//! current head to a state, with a summary from a UTF-8 file, as the keeper, with a token minted
//! in process, and prints nothing. A run that already holds the name, head, state and summary is
//! left as it is. The marker guard refuses a summary holding a `<!-- mintswarm:` line, and a
//! summary longer than GitHub takes is refused, both before any request. The keeper's App config
//! is refused when it is missing, has no usable slug, or is the bee's, and an inherited
//! `MSW_TOKEN` is never read.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_core::keeper_client::{KeeperClient, KeeperError};
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::PrNumber;
use mintswarm_github::{CheckRunState, KeyStoreEnv, KeyStoreError};

use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, or one GitHub answered.
pub const FAILED: u8 = 1;

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The pull request number.
    pub pr: u64,
    /// The check run's name.
    pub name: String,
    /// The state to set.
    pub state: CheckRunState,
    /// The file holding the summary, UTF-8.
    pub summary_file: PathBuf,
}

/// Why `check-run` did not finish.
#[derive(Debug, thiserror::Error)]
enum CheckRunCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("cannot read the summary file {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the summary file {} is not UTF-8", path.display())]
    NotText { path: PathBuf },
    #[error(transparent)]
    Keeper(#[from] KeeperError),
}

impl CheckRunCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Read { .. } | Self::NotText { .. } => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_) => FAILED,
        }
    }
}

/// Runs `check-run`: sets the run `request` names on GitHub at `source` as the keeper, with
/// `lookup` reading the environment and `key_env` the key store's environment. Gives 0 when
/// done, printing nothing; otherwise one `mintswarm-server check-run: ` line on `stderr`, and
/// [`REFUSED`] for a bad argument, an unusable summary file or a refusal before GitHub is
/// reached, the marker guard's among them, and [`FAILED`] for anything else.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stderr: &mut impl Write,
) -> u8 {
    match set(request, source, lookup, key_env).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line("check-run", &error));
            error.exit_code()
        }
    }
}

async fn set(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<(), CheckRunCommandError> {
    let (owner, repo) = split_repo(&request.repo)
        .ok_or_else(|| CheckRunCommandError::Repo(request.repo.clone()))?;
    let summary = read_summary(&request.summary_file)?;
    let keeper = KeeperClient::new(owner, repo, source, lookup, key_env)?;
    keeper
        .set_check_run(PrNumber(request.pr), &request.name, request.state, &summary)
        .await?;
    Ok(())
}

/// The text of the summary file at `path`, refused when it cannot be read or is not UTF-8.
fn read_summary(path: &Path) -> Result<String, CheckRunCommandError> {
    let bytes = std::fs::read(path).map_err(|source| CheckRunCommandError::Read {
        path: path.to_owned(),
        source,
    })?;
    String::from_utf8(bytes).map_err(|_| CheckRunCommandError::NotText {
        path: path.to_owned(),
    })
}
