//! `mintswarm-server cla`: moves the plane's CLA records between its database and the files
//! `tool cla check` reads and prints. `cla rows` prints a project's signatures, or a pull
//! request's commits, in the shapes the check reads through `--signatures` and `--commits`;
//! `cla record` stores what a check printed and prints the pull request's signatures still
//! without evidence; `cla mark-evidence` sets the evidence comment's URL on such signatures.

use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_core::cla::{ClaProject, ClaStore, ClaStoreError};
use mintswarm_core::plane::Config;
use mintswarm_domain::cla::ClaCheckOutput;
use mintswarm_domain::data_kinds::ClaSignaturesData;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::token::{error_line, split_repo};

/// The exit code of a refusal before the database is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure in or after reaching the database.
pub const FAILED: u8 = 1;

/// Which rows `cla rows` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rows {
    /// Every signature of the repository's project, as `ClaSignaturesData`.
    Signatures,
    /// The pull request's commits, as `ClaCommitsSeen`.
    Commits,
}

/// What is asked for, as given on the command line: one variant per subcommand.
#[derive(Clone, Debug)]
pub enum Request {
    /// `cla rows`.
    Rows {
        /// The repository, as `OWNER/NAME`.
        repo: String,
        /// The pull request number.
        pr: u64,
        /// The rows to print.
        rows: Rows,
    },
    /// `cla record`.
    Record {
        /// The repository, as `OWNER/NAME`.
        repo: String,
        /// The pull request number.
        pr: u64,
        /// The file holding what `tool cla check` printed.
        from: PathBuf,
    },
    /// `cla mark-evidence`.
    MarkEvidence {
        /// The repository, as `OWNER/NAME`.
        repo: String,
        /// The file holding the signatures to mark, as `cla record` printed them.
        from: PathBuf,
        /// The evidence comment's URL.
        url: String,
    },
}

impl Request {
    /// The subcommand's name, as `cla <sub>`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Rows { .. } => "cla rows",
            Self::Record { .. } => "cla record",
            Self::MarkEvidence { .. } => "cla mark-evidence",
        }
    }

    fn repo(&self) -> &str {
        match self {
            Self::Rows { repo, .. }
            | Self::Record { repo, .. }
            | Self::MarkEvidence { repo, .. } => repo,
        }
    }
}

/// Why a `cla` subcommand did not finish.
#[derive(Debug, thiserror::Error)]
enum ClaCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} does not parse", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(transparent)]
    Store(#[from] ClaStoreError),
    #[error("no project holds the repository {0}")]
    NoProject(String),
    #[error("the rows could not be written to stdout")]
    Write,
}

impl ClaCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Read { .. } | Self::Parse { .. } => REFUSED,
            Self::Store(_) | Self::NoProject(_) | Self::Write => FAILED,
        }
    }
}

/// Runs a `cla` subcommand on the database `config` names, writing its JSON and LF to `stdout`
/// (`cla mark-evidence` writes nothing). Gives 0 when done; otherwise writes nothing to
/// `stdout` and one `mintswarm-server cla <sub>: ` line to `stderr`, and gives [`REFUSED`] for a
/// bad argument or a `--from` file that cannot be read or does not parse, and [`FAILED`] for
/// anything else.
pub async fn run(
    request: &Request,
    config: &Config,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match execute(request, config, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(request.name(), &error));
            error.exit_code()
        }
    }
}

async fn execute(
    request: &Request,
    config: &Config,
    stdout: &mut impl Write,
) -> Result<(), ClaCommandError> {
    let repo = request.repo();
    if split_repo(repo).is_none() {
        return Err(ClaCommandError::Repo(repo.to_owned()));
    }
    match request {
        Request::Rows { pr, rows, .. } => {
            let (store, project) = open(config, repo).await?;
            match rows {
                Rows::Signatures => write_json(stdout, &store.signatures(&project).await?),
                Rows::Commits => write_json(stdout, &store.commits(&project, *pr).await?),
            }
        }
        Request::Record { pr, from, .. } => {
            let output: ClaCheckOutput = read_json(from)?;
            let (mut store, project) = open(config, repo).await?;
            let unmarked = store
                .record(&project, *pr, &output.signatures, &output.commits)
                .await?;
            write_json(stdout, &unmarked)
        }
        Request::MarkEvidence { from, url, .. } => {
            let rows: ClaSignaturesData = read_json(from)?;
            let (mut store, project) = open(config, repo).await?;
            store.mark_evidence(&project, &rows, url).await?;
            Ok(())
        }
    }
}

/// Connects to the database and finds the project holding `repo`.
async fn open(config: &Config, repo: &str) -> Result<(ClaStore, ClaProject), ClaCommandError> {
    let store = ClaStore::connect(config).await?;
    let project = store
        .project_of(repo)
        .await?
        .ok_or_else(|| ClaCommandError::NoProject(repo.to_owned()))?;
    Ok((store, project))
}

/// The JSON file at `path`, read as `T`.
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, ClaCommandError> {
    let bytes = std::fs::read(path).map_err(|source| ClaCommandError::Read {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| ClaCommandError::Parse {
        path: path.to_owned(),
        source,
    })
}

/// Writes `value` as JSON and LF to `stdout`.
fn write_json(stdout: &mut impl Write, value: &impl Serialize) -> Result<(), ClaCommandError> {
    let mut line = serde_json::to_string(value).map_err(|_| ClaCommandError::Write)?;
    line.push('\n');
    stdout
        .write_all(line.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| ClaCommandError::Write)
}
