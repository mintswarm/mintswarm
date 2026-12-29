//! `mintswarm-server review post`: posts one review on a pull request as the keeper, with tokens
//! minted in process, by the posting rule of [`mintswarm_core::keeper::review`]: pinned to the
//! judged head `--head`, the report from `--body-file` as its body, and one line comment per
//! text of `--lines` whose finding (from the review document `--review`) has its position in the
//! pull request's diff. The event is `REQUEST_CHANGES` when a finding is at or above
//! `pipeline.clear`, read at the `--base` commit through the project record of the setup file
//! `--setup`, and `COMMENT` otherwise; `APPROVE` is never sent. Before a `COMMENT` review the
//! keeper's own earlier `REQUEST_CHANGES` reviews are dismissed. It prints `event: comment` or
//! `event: request_changes`, then `review: URL`.
//!
//! Exit 0 when posted. Exit 2 for a bad argument, an unreadable or non-UTF-8 file, an unusable
//! setup file, a document that is not a review, a texts file that does not parse, a line text
//! for no finding, a text the marker guard refuses, a repository the project does not hold, and
//! a keeper refusal before any request. A project config read that fails is classed by the
//! keeper error a read kept, when one did, and otherwise by the read error: a location outside
//! the repository, a revision that is not a commit id or a path no read can take exit 2, any
//! other read error 1, and any other loader refusal 2. Anything else exits 1. Every non-zero exit
//! writes one `mintswarm-server review post: ` line on stderr.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::{ProjectConfigError, load_project_setup};
use mintswarm_core::keeper::review::{ReviewPostError, read_findings, read_texts};
use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::project::{ProjectRecord, ProjectRecordError};
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached, or of an unusable input.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, or one GitHub answered.
pub const FAILED: u8 = 1;

/// The command's name in its stderr lines.
const NAME: &str = "review post";

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The pull request number.
    pub pr: u64,
    /// The judged head the review is pinned to, a full commit id.
    pub head: String,
    /// The base commit `pipeline.clear` is read at, a full commit id.
    pub base: String,
    /// The project setup file the project record is read from.
    pub setup: PathBuf,
    /// The review document whose frontmatter holds the findings.
    pub review: PathBuf,
    /// The report text, UTF-8.
    pub body_file: PathBuf,
    /// The line texts, a `texts` JSON document; none when absent.
    pub lines: Option<PathBuf>,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `review post` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("--{flag} must be a full commit id, not '{value}'")]
    Commit { flag: &'static str, value: String },
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{} is not UTF-8", path.display())]
    NotText { path: PathBuf },
    #[error("the project setup {}", path.display())]
    LoadSetup {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    #[error("the project setup {}", path.display())]
    Record {
        path: PathBuf,
        #[source]
        source: ProjectRecordError,
    },
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error(transparent)]
    Post(#[from] ReviewPostError),
    #[error("the review could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_)
            | Self::Records(_)
            | Self::Commit { .. }
            | Self::Read { .. }
            | Self::NotText { .. }
            | Self::LoadSetup { .. }
            | Self::Record { .. } => REFUSED,
            Self::Keeper(error) => keeper_code(error),
            Self::Post(error) => post_code(error),
            Self::Write => FAILED,
        }
    }
}

/// [`REFUSED`] for a keeper error before any request, [`FAILED`] otherwise.
fn keeper_code(error: &KeeperError) -> u8 {
    if error.before_request() {
        REFUSED
    } else {
        FAILED
    }
}

fn post_code(error: &ReviewPostError) -> u8 {
    match error {
        ReviewPostError::Keeper(error) => keeper_code(error),
        ReviewPostError::NoRepository { .. } => REFUSED,
        ReviewPostError::Settings {
            keeper: Some(error),
            ..
        } => keeper_code(error),
        ReviewPostError::Settings {
            error,
            keeper: None,
        } => match error.as_ref() {
            ProjectConfigError::Read { error, .. } => match error {
                RepoReadError::OutOfRepository
                | RepoReadError::InvalidRev
                | RepoReadError::InvalidPath => REFUSED,
                _ => FAILED,
            },
            _ => REFUSED,
        },
    }
}

/// Runs `review post` for `request` on GitHub at `source` as the keeper, with `lookup` reading
/// the environment and `key_env` the key store's environment.
///
/// Writes the two lines the module doc names to `stdout` and gives 0 when done; otherwise one
/// `mintswarm-server review post: ` line to `stderr`, and [`REFUSED`] or [`FAILED`] as the
/// module doc says.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let lines = match post(request, source, lookup, key_env).await {
        Ok(lines) => lines,
        Err(error) => return fail(stderr, &error),
    };
    match stdout
        .write_all(lines.as_bytes())
        .and_then(|()| stdout.flush())
    {
        Ok(()) => 0,
        Err(_) => fail(stderr, &CommandError::Write),
    }
}

fn fail(stderr: &mut impl Write, error: &CommandError) -> u8 {
    // Nothing more can be done when stderr fails too; the exit code still says it.
    let _ = writeln!(stderr, "{}", error_line(NAME, error));
    error.exit_code()
}

/// The lines to print, each ending in LF.
async fn post(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<String, CommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    let head = commit("head", &request.head)?;
    let base = commit("base", &request.base)?;
    let findings = read_findings(&read_text(&request.review)?)?;
    let report = read_text(&request.body_file)?;
    let lines = match &request.lines {
        Some(path) => read_texts(&read_text(path)?)?,
        None => Vec::new(),
    };
    let record = record(&request.setup)?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let posted = keeper
        .post_review(
            PrNumber(request.pr),
            &head,
            &base,
            &record,
            &findings,
            &report,
            &lines,
        )
        .await?;
    Ok(format!(
        "event: {}\nreview: {}\n",
        posted.event.as_str(),
        posted.url
    ))
}

/// `value` as a commit, refused unless it is a full commit id.
fn commit(flag: &'static str, value: &str) -> Result<RevId, CommandError> {
    if is_commit_id(value) {
        Ok(RevId(value.to_owned()))
    } else {
        Err(CommandError::Commit {
            flag,
            value: value.to_owned(),
        })
    }
}

/// The text of the file at `path`, refused when it cannot be read or is not UTF-8.
fn read_text(path: &Path) -> Result<String, CommandError> {
    let bytes = std::fs::read(path).map_err(|source| CommandError::Read {
        path: path.to_owned(),
        source,
    })?;
    String::from_utf8(bytes).map_err(|_| CommandError::NotText {
        path: path.to_owned(),
    })
}

/// The project record the setup file at `path` holds.
fn record(path: &Path) -> Result<ProjectRecord, CommandError> {
    let text = read_text(path)?;
    load_project_setup(&text)
        .map_err(|source| CommandError::LoadSetup {
            path: path.to_owned(),
            source,
        })?
        .into_record()
        .map_err(|source| CommandError::Record {
            path: path.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_config::{LocationKind, ProjectConfigError};
    use mintswarm_core::keeper::review::ReviewPostError;
    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_core::mint::MintError;
    use mintswarm_core::watch::KeeperConfigError;
    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_github::{PullWriteError, TokenError};

    use super::{CommandError, FAILED, REFUSED};

    fn mint_refused() -> KeeperError {
        KeeperError::Mint(MintError::Keeper(KeeperConfigError::BeePath {
            path: PathBuf::from("/nowhere/keeper-app.json"),
        }))
    }

    fn mint_failed() -> KeeperError {
        KeeperError::Mint(MintError::Token(TokenError::Status {
            endpoint: "POST /app/installations/1/access_tokens".to_owned(),
            status: 404.try_into().expect("a status code"),
        }))
    }

    fn read(error: RepoReadError, keeper: Option<KeeperError>) -> CommandError {
        ReviewPostError::Settings {
            error: Box::new(ProjectConfigError::Read {
                document: "settings.yaml".to_owned(),
                kind: LocationKind::Settings,
                path: ".mintswarm/settings.yaml".to_owned(),
                error,
            }),
            keeper: keeper.map(Box::new),
        }
        .into()
    }

    #[test]
    fn every_error_has_its_exit_code() {
        let cases = [
            (CommandError::Repo("widgets".to_owned()), REFUSED),
            (
                CommandError::Commit {
                    flag: "head",
                    value: "HEAD".to_owned(),
                },
                REFUSED,
            ),
            (
                CommandError::NotText {
                    path: PathBuf::from("/nowhere/body.md"),
                },
                REFUSED,
            ),
            (CommandError::Keeper(mint_refused()), REFUSED),
            (
                CommandError::Keeper(KeeperError::ReviewInput {
                    reason: "not a review".to_owned(),
                }),
                REFUSED,
            ),
            (
                ReviewPostError::Keeper(KeeperError::NoFinding { index: 4 }).into(),
                REFUSED,
            ),
            (
                ReviewPostError::Keeper(KeeperError::MarkerGuard {
                    line: "<!-- mintswarm: steer -->".to_owned(),
                })
                .into(),
                REFUSED,
            ),
            (
                ReviewPostError::Keeper(KeeperError::PullWrite(PullWriteError::InvalidRev)).into(),
                FAILED,
            ),
            (
                ReviewPostError::NoRepository {
                    repo: "acme/widgets".to_owned(),
                }
                .into(),
                REFUSED,
            ),
            (read(RepoReadError::OutOfRepository, None), REFUSED),
            (read(RepoReadError::InvalidRev, None), REFUSED),
            (read(RepoReadError::Inaccessible, None), FAILED),
            (
                read(RepoReadError::Unexpected, Some(mint_refused())),
                REFUSED,
            ),
            (read(RepoReadError::Unexpected, Some(mint_failed())), FAILED),
            (
                ReviewPostError::Settings {
                    error: Box::new(ProjectConfigError::Missing {
                        document: "settings.yaml".to_owned(),
                        kind: LocationKind::Settings,
                        path: ".mintswarm/settings.yaml".to_owned(),
                    }),
                    keeper: None,
                }
                .into(),
                REFUSED,
            ),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
