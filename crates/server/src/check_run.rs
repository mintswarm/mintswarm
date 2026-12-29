//! `mintswarm-server check-run`: sets the keeper's check run of a name on a pull request's
//! head, or on a given commit of it, to a state, with a given title decoded, trimmed and put on
//! one line or a fixed title per state without one, a summary from a UTF-8 file, and
//! optionally a text from a UTF-8 file, an external id, a details URL and annotations from a
//! JSON file, as the keeper, with a token minted in process, and prints nothing. A run that
//! already holds the name, commit, state and content, and whose annotation count covers the
//! annotations, is left as it is. The marker guard refuses a title, a summary, a text, or an
//! annotation title or message holding a `<!-- mintswarm:` line, and a blank title, a title,
//! summary or text longer than GitHub takes, a commit that is not a full commit id, an
//! annotation with no valid span of lines and an annotations file that is not a JSON list of
//! annotations are refused, all before any request. A commit that is not the head, or one the
//! head descends from that the base branch does not contain, fails. The keeper's App config
//! is refused when it is missing, has no usable slug, or is the bee's, and an inherited
//! `MSW_TOKEN` is never read.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_github::{Annotation, CheckRunContent, CheckRunState, KeyStoreEnv, KeyStoreError};

use crate::records::{HandleError, RecordArgs, RecordError};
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
    /// The commit to set the run on, a full commit id of the pull request; its head if none.
    pub sha: Option<String>,
    /// The run's title, before it is decoded; the state's fixed title if none.
    pub title: Option<String>,
    /// The file holding the summary, UTF-8.
    pub summary_file: PathBuf,
    /// The file holding the run's text, UTF-8, if any.
    pub text_file: Option<PathBuf>,
    /// The run's external id, if any.
    pub external_id: Option<String>,
    /// The run's details URL, if any.
    pub details_url: Option<String>,
    /// The file holding the run's annotations, a JSON list, if any.
    pub annotations_file: Option<PathBuf>,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `check-run` did not finish.
#[derive(Debug, thiserror::Error)]
enum CheckRunCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("cannot read the {what} file {}", path.display())]
    Read {
        what: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the {what} file {} is not UTF-8", path.display())]
    NotText { what: &'static str, path: PathBuf },
    #[error("the annotations file {} is not a JSON list of annotations", path.display())]
    Annotations { path: PathBuf },
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
}

impl CheckRunCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_)
            | Self::Records(_)
            | Self::Read { .. }
            | Self::NotText { .. }
            | Self::Annotations { .. } => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_) => FAILED,
        }
    }
}

/// Runs `check-run`: sets the run `request` names on GitHub at `source` as the keeper, with
/// `lookup` reading the environment and `key_env` the key store's environment. Gives 0 when
/// done, printing nothing; otherwise one `mintswarm-server check-run: ` line on `stderr`, and
/// [`REFUSED`] for a bad argument, an unusable summary, text or annotations file or a refusal
/// before GitHub is reached, the marker guard's and a blank title among them, and [`FAILED`]
/// for anything else, a commit that is not a commit of the pull request among them.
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
    let content = content(request)?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CheckRunCommandError>)?;
    let commit = request.sha.clone().map(RevId);
    keeper
        .set_check_run(
            PrNumber(request.pr),
            &request.name,
            request.state,
            commit.as_ref(),
            request.title.as_deref(),
            &content,
        )
        .await?;
    Ok(())
}

/// The content `request` asks for, its title left empty for the write to fill: the files read, refused when one
/// cannot be read, is not UTF-8, or for the annotations does not parse as a list of them.
fn content(request: &Request) -> Result<CheckRunContent, CheckRunCommandError> {
    let summary = read_text("summary", &request.summary_file)?;
    let text = request
        .text_file
        .as_deref()
        .map(|path| read_text("text", path))
        .transpose()?;
    let annotations = match &request.annotations_file {
        Some(path) => {
            let json = read_text("annotations", path)?;
            serde_json::from_str::<Vec<Annotation>>(&json).map_err(|_| {
                CheckRunCommandError::Annotations {
                    path: path.to_owned(),
                }
            })?
        }
        None => Vec::new(),
    };
    Ok(CheckRunContent {
        text,
        external_id: request.external_id.clone(),
        details_url: request.details_url.clone(),
        annotations,
        ..CheckRunContent::new(String::new(), summary)
    })
}

/// The text of the `what` file at `path`, refused when it cannot be read or is not UTF-8.
fn read_text(what: &'static str, path: &Path) -> Result<String, CheckRunCommandError> {
    let bytes = std::fs::read(path).map_err(|source| CheckRunCommandError::Read {
        what,
        path: path.to_owned(),
        source,
    })?;
    String::from_utf8(bytes).map_err(|_| CheckRunCommandError::NotText {
        what,
        path: path.to_owned(),
    })
}
