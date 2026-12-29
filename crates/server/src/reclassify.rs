//! `mintswarm-server reclassify split` and `reclassify check-parent`: re-type an implementation
//! issue as a plan when its analysis proposes a split, and check that a parent is a plan or a
//! design issue, as the keeper, with tokens minted in process.
//!
//! Both take the issue types from the `kinds` of the mapping of the project's tracker on
//! `--repo`, read at the `--base` commit through
//! [`mapping_kinds`](mintswarm_core::reclassify::mapping_kinds); the project record comes from the
//! project setup file `--setup`. `split` reads the analysis's split before anything is sent: with
//! `proposed: false` it prints `kind: implementation` and sends nothing. Its comment links the
//! analysis artefact by the number `--analysis-artefact` gives, rendered with `--repo` and the
//! issue by [`artefact_url`]. The flow itself is [`mintswarm_core::reclassify`]'s.
//!
//! Exit 0 on success or a no-op. Exit 1 for a parent that is neither type, a type GitHub did not
//! take, and any failure while reaching GitHub or answered by it. Exit 2 for a bad argument, an
//! unusable analysis or setup file, a refused mapping (missing, in another repository, in labels
//! mode, or naming no type the action needs), an issue that is neither the implementation nor
//! the plan type, and a keeper refusal before any request. A mapping read that fails is classed
//! by the keeper error a read kept, when one did, and otherwise by the read error: a location
//! outside the repository, a revision that is not a commit id or a path no read can take exit 2,
//! any other read error 1, and any other loader refusal 2. Every non-zero exit writes one
//! `mintswarm-server reclassify: ` line on stderr.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;

use mintswarm_config::{ProjectConfigError, load_project_setup};
use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_core::reclassify::{
    self, ReclassifyError, SplitError, check_parent, mapping_kinds, report,
};
use mintswarm_domain::hosting::{RepoReadError, artefact_url};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::project::{ProjectRecord, ProjectRecordError};
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached, or of an unusable input.
pub const REFUSED: u8 = 2;
/// The exit code of a parent check that refuses, a type GitHub did not take, or a failure while
/// reaching GitHub or answered by it.
pub const FAILED: u8 = 1;

/// The command's name in its stderr lines.
const NAME: &str = "reclassify";

/// What both subcommands are given.
#[derive(Clone, Debug)]
pub struct Common {
    /// The repository the issue is in, as `OWNER/NAME`.
    pub repo: String,
    /// The project setup file the record is read from.
    pub setup: PathBuf,
    /// The settings commit the mapping is read at, a full commit id.
    pub base: String,
    /// The issue number.
    pub issue: u64,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub enum Request {
    /// Re-classify the issue when its analysis proposes a split.
    Split {
        /// The repository, setup file, base and issue.
        common: Common,
        /// The published analysis.
        analysis: PathBuf,
        /// The analysis artefact's number on the issue.
        analysis_artefact: u64,
    },
    /// Check the parent's type.
    CheckParent(Common),
}

/// Why `reclassify` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("--base must be a full commit id, not '{0}'")]
    Base(String),
    #[error("cannot read the analysis {}", path.display())]
    ReadAnalysis {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Split(#[from] SplitError),
    #[error("cannot read the project setup {}", path.display())]
    ReadSetup {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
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
    Reclassify(#[from] ReclassifyError),
    #[error("the lines could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_)
            | Self::Records(_)
            | Self::Base(_)
            | Self::ReadAnalysis { .. }
            | Self::Split(_)
            | Self::ReadSetup { .. }
            | Self::LoadSetup { .. }
            | Self::Record { .. } => REFUSED,
            Self::Keeper(error) => keeper_code(error),
            Self::Reclassify(error) => reclassify_code(error),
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

fn reclassify_code(error: &ReclassifyError) -> u8 {
    match error {
        ReclassifyError::NoTracker { .. }
        | ReclassifyError::MappingDocument { .. }
        | ReclassifyError::NoKinds
        | ReclassifyError::KindLabels
        | ReclassifyError::KindNotMapped(_)
        | ReclassifyError::NotImplementation { .. } => REFUSED,
        ReclassifyError::NotAParent { .. } => FAILED,
        ReclassifyError::Keeper(error) => keeper_code(error),
        ReclassifyError::Mapping {
            keeper: Some(error),
            ..
        } => keeper_code(error),
        ReclassifyError::Mapping {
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

/// Runs `request` on GitHub at `source` as the keeper, with `lookup` reading the environment and
/// `key_env` the key store's environment.
///
/// Writes the lines the module doc names to `stdout` and gives 0 when done; otherwise writes
/// nothing to `stdout`, one `mintswarm-server reclassify: ` line to `stderr`, and gives
/// [`REFUSED`] or [`FAILED`] as the module doc says.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let lines = match act(request, source, lookup, key_env).await {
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
async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<String, CommandError> {
    let common = match request {
        Request::Split { common, .. } | Request::CheckParent(common) => common,
    };
    let (owner, repo) =
        split_repo(&common.repo).ok_or_else(|| CommandError::Repo(common.repo.clone()))?;
    if !is_commit_id(&common.base) {
        return Err(CommandError::Base(common.base.clone()));
    }
    let base = RevId(common.base.clone());
    let issue = IssueNumber(common.issue);
    let split = match request {
        Request::Split {
            analysis,
            analysis_artefact,
            ..
        } => {
            let text =
                std::fs::read_to_string(analysis).map_err(|source| CommandError::ReadAnalysis {
                    path: analysis.clone(),
                    source,
                })?;
            let split = reclassify::read_split(&text)?;
            if !split.proposed {
                return Ok("kind: implementation\n".to_owned());
            }
            Some((
                split,
                artefact_url(&common.repo, common.issue, *analysis_artefact),
            ))
        }
        Request::CheckParent(_) => None,
    };
    let record = record(&common.setup)?;
    let keeper = common
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let kinds = mapping_kinds(&keeper, &record, &common.repo, &base).await?;
    match split {
        Some((split, url)) => {
            let done = reclassify::split(&keeper, issue, &split, &url, &kinds).await?;
            Ok(report(
                &done.old,
                &done.new,
                &split.finding,
                Some(done.link.as_str()),
            ))
        }
        None => Ok(format!("{}\n", check_parent(&keeper, issue, &kinds).await?)),
    }
}

/// The project record the setup file at `path` holds.
fn record(path: &PathBuf) -> Result<ProjectRecord, CommandError> {
    let text = std::fs::read_to_string(path).map_err(|source| CommandError::ReadSetup {
        path: path.clone(),
        source,
    })?;
    load_project_setup(&text)
        .map_err(|source| CommandError::LoadSetup {
            path: path.clone(),
            source,
        })?
        .into_record()
        .map_err(|source| CommandError::Record {
            path: path.clone(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_config::{LocationKind, ProjectConfigError};
    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_core::mint::MintError;
    use mintswarm_core::reclassify::{ReclassifyError, SplitError};
    use mintswarm_core::tracker::github::GitHubTrackerError;
    use mintswarm_core::watch::KeeperConfigError;
    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::project::ProjectRecordError;
    use mintswarm_domain::tracker::IssueType;
    use mintswarm_github::{ClientError, TokenError};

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

    fn read(error: RepoReadError) -> ReclassifyError {
        ReclassifyError::Mapping {
            error: Box::new(ProjectConfigError::Read {
                document: "config.yaml".to_owned(),
                kind: LocationKind::Settings,
                path: ".mintswarm/config.yaml".to_owned(),
                error,
            }),
            keeper: None,
        }
    }

    fn kept(error: KeeperError) -> ReclassifyError {
        ReclassifyError::Mapping {
            error: Box::new(ProjectConfigError::Read {
                document: "config.yaml".to_owned(),
                kind: LocationKind::Settings,
                path: ".mintswarm/config.yaml".to_owned(),
                error: RepoReadError::Unexpected,
            }),
            keeper: Some(Box::new(error)),
        }
    }

    #[test]
    fn every_error_has_its_exit_code() {
        let path = || PathBuf::from("/nowhere/setup.yaml");
        let io = || std::io::Error::from(std::io::ErrorKind::NotFound);
        let cases = [
            (CommandError::Repo("widgets".to_owned()), REFUSED),
            (CommandError::Base("HEAD".to_owned()), REFUSED),
            (
                CommandError::ReadAnalysis {
                    path: path(),
                    source: io(),
                },
                REFUSED,
            ),
            (CommandError::Split(SplitError::NoSplit), REFUSED),
            (
                CommandError::ReadSetup {
                    path: path(),
                    source: io(),
                },
                REFUSED,
            ),
            (
                CommandError::Record {
                    path: path(),
                    source: ProjectRecordError::SettingsLocationMissing,
                },
                REFUSED,
            ),
            (CommandError::Keeper(mint_refused()), REFUSED),
            (
                CommandError::Keeper(KeeperError::Client(ClientError::Client)),
                REFUSED,
            ),
            (CommandError::Keeper(mint_failed()), FAILED),
            (
                ReclassifyError::NoTracker {
                    repo: "octo/widgets".to_owned(),
                }
                .into(),
                REFUSED,
            ),
            (ReclassifyError::NoKinds.into(), REFUSED),
            (ReclassifyError::KindLabels.into(), REFUSED),
            (
                ReclassifyError::KindNotMapped(IssueType::Design).into(),
                REFUSED,
            ),
            (
                ReclassifyError::NotImplementation {
                    issue: 7,
                    found: None,
                    implementation: "Task".to_owned(),
                }
                .into(),
                REFUSED,
            ),
            (
                ReclassifyError::NotAParent {
                    issue: 7,
                    found: Some("Task".to_owned()),
                    plan: "Plan".to_owned(),
                    design: "Design".to_owned(),
                }
                .into(),
                FAILED,
            ),
            (
                ReclassifyError::Keeper(KeeperError::Tracker(GitHubTrackerError::TypeNotSet {
                    expected: "Plan".to_owned(),
                    found: None,
                }))
                .into(),
                FAILED,
            ),
            (
                ReclassifyError::Mapping {
                    error: Box::new(ProjectConfigError::Missing {
                        document: "config.yaml".to_owned(),
                        kind: LocationKind::Settings,
                        path: ".mintswarm/config.yaml".to_owned(),
                    }),
                    keeper: None,
                }
                .into(),
                REFUSED,
            ),
            (read(RepoReadError::OutOfRepository).into(), REFUSED),
            (read(RepoReadError::InvalidRev).into(), REFUSED),
            (read(RepoReadError::InvalidPath).into(), REFUSED),
            (read(RepoReadError::Inaccessible).into(), FAILED),
            (
                read(RepoReadError::Transport("reset".to_owned())).into(),
                FAILED,
            ),
            (kept(mint_refused()).into(), REFUSED),
            (kept(mint_failed()).into(), FAILED),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
