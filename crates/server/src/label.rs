//! `mintswarm-server label add` and `label remove`: add a label to an issue or a pull request
//! with the re-add rule, or remove one, as the keeper, with a token minted in process. `add`
//! leaves a label the keeper added last, and removes and adds again one another sender added
//! last; `remove` writes nothing when the label is absent. Neither prints anything. The keeper's
//! App config is refused when it is missing, has no usable slug, or is the bee's, and an
//! inherited `MSW_TOKEN` is never read.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{KeyStoreEnv, KeyStoreError};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, or one GitHub answered.
pub const FAILED: u8 = 1;

/// Which of the two subcommands runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Add the label, with the re-add rule.
    Add,
    /// Remove the label.
    Remove,
}

impl Action {
    /// The subcommand's name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Add => "label add",
            Self::Remove => "label remove",
        }
    }
}

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The issue or pull request number.
    pub item: u64,
    /// The label's name.
    pub label: String,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `label add` or `label remove` did not finish.
#[derive(Debug, thiserror::Error)]
enum LabelCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
}

impl LabelCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Records(_) => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_) => FAILED,
        }
    }
}

/// Runs `action` on the label `request` names, on GitHub at `source` as the keeper, with
/// `lookup` reading the environment and `key_env` the key store's environment. Gives 0 when
/// done, printing nothing; otherwise one `mintswarm-server label add: ` or `label remove: ` line
/// on `stderr`, and [`REFUSED`] for a bad argument or a refusal before GitHub is reached, and
/// [`FAILED`] for anything else.
pub async fn run(
    action: Action,
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stderr: &mut impl Write,
) -> u8 {
    match label(action, request, source, lookup, key_env).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(action.name(), &error));
            error.exit_code()
        }
    }
}

async fn label(
    action: Action,
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<(), LabelCommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| LabelCommandError::Repo(request.repo.clone()))?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<LabelCommandError>)?;
    let item = IssueNumber(request.item);
    match action {
        Action::Add => keeper.add_label(item, &request.label).await?,
        Action::Remove => keeper.remove_label(item, &request.label).await?,
    };
    Ok(())
}
