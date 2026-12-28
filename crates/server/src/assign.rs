//! `mintswarm-server assign` and `release`: assign an issue to its owner for a wait on that
//! person, or release the assignments the plane made, as the keeper, with tokens minted in
//! process.
//!
//! `assign` takes the owner reasons, for which
//! [`owner_reason`](mintswarm_core::approvals::approver::owner_reason) holds, and assigns the
//! issue's author, or for a bot-filed issue the author of the nearest person-filed ancestor,
//! through [`assign_owner`], the evaluator's own assignment; an unowned issue, with neither, is
//! assigned its root code owners, read from CODEOWNERS at `--base`, a full commit id. It prints
//! each login assigned on its own line on stdout. `pr` and `merge` assign the code owners #358 chooses, which does not exist yet, so
//! `assign` refuses them before anything is read or sent. `release` takes every reason, and
//! removes the assignments the keeper's or a bee's bot login or App made, keeping those a person
//! made. The keeper's App config is refused when it is missing, has no usable slug, or is the
//! bee's, and an inherited `MSW_TOKEN` is never read.
//!
//! Before anything is sent, the repository is resolved against the project records the record
//! options give ([`crate::records`]): with neither `--config` nor `--project-setup`, for a
//! repository the records do not name, and for a source tracker's, the command is refused.

use std::ffi::OsString;
use std::io::Write;

use clap::ValueEnum;
use mintswarm_core::approvals::approver::{ApproverError, assign_owner, owner_reason};
use mintswarm_core::keeper_client::{KeeperClient, KeeperError};
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{AssignmentReason, Assignments, Login};
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, one GitHub answered, an issue with no
/// owner or no one to assign, an assignee GitHub left unchanged, or a login assigned that could
/// not be written.
pub const FAILED: u8 = 1;

/// Which of the two subcommands runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Assign the issue's owner.
    Assign,
    /// Release the plane's assignments.
    Release,
}

impl Action {
    /// The subcommand's name.
    pub fn name(self) -> &'static str {
        match self {
            Self::Assign => "assign",
            Self::Release => "release",
        }
    }
}

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The issue number.
    pub issue: u64,
    /// Why the issue is assigned or released.
    pub reason: AssignmentReason,
    /// The commit `assign` reads an unowned issue's root code owners at, as given; `None` when
    /// not given.
    pub base: Option<String>,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// The reasons on the command line, one per [`AssignmentReason`], in snake case.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum ReasonArg {
    Plan,
    Design,
    Decomposition,
    NeedsInput,
    ExternalSteps,
    Escalation,
    Pr,
    Merge,
}

impl From<ReasonArg> for AssignmentReason {
    fn from(reason: ReasonArg) -> Self {
        match reason {
            ReasonArg::Plan => Self::Plan,
            ReasonArg::Design => Self::Design,
            ReasonArg::Decomposition => Self::Decomposition,
            ReasonArg::NeedsInput => Self::NeedsInput,
            ReasonArg::ExternalSteps => Self::ExternalSteps,
            ReasonArg::Escalation => Self::Escalation,
            ReasonArg::Pr => Self::Pr,
            ReasonArg::Merge => Self::Merge,
        }
    }
}

/// The name of `reason` as the command line gives it.
fn reason_name(reason: AssignmentReason) -> &'static str {
    match reason {
        AssignmentReason::Plan => "plan",
        AssignmentReason::Design => "design",
        AssignmentReason::Decomposition => "decomposition",
        AssignmentReason::NeedsInput => "needs_input",
        AssignmentReason::ExternalSteps => "external_steps",
        AssignmentReason::Escalation => "escalation",
        AssignmentReason::Pr => "pr",
        AssignmentReason::Merge => "merge",
    }
}

/// Why `assign` or `release` did not finish.
#[derive(Debug, thiserror::Error)]
enum AssignCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error(
        "a {} wait assigns the code owners #358 chooses, which does not exist yet; nothing was sent",
        reason_name(*.0)
    )]
    CodeOwners(AssignmentReason),
    #[error("--base must be a full commit id, not '{0}'")]
    Base(String),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error("#{issue} has no owner, and no one was assigned")]
    Owner {
        issue: u64,
        #[source]
        source: ApproverError<KeeperError>,
    },
    #[error(
        "#{issue} is unowned, and no one was assigned: --base is needed to read its root code \
         owners"
    )]
    NoBase { issue: u64 },
    #[error(
        "#{issue} is unowned and CODEOWNERS at --base names no root code owners, so no one was \
         assigned"
    )]
    NoRootOwners { issue: u64 },
    #[error(
        "{} assigned, but the logins could not be written to stdout",
        joined(logins)
    )]
    Write { logins: Vec<Login> },
}

/// `logins`, comma-separated.
fn joined(logins: &[Login]) -> String {
    logins
        .iter()
        .map(|login| login.0.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

impl AssignCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::CodeOwners(_) | Self::Base(_) => REFUSED,
            Self::Records(_) => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_)
            | Self::Owner { .. }
            | Self::NoBase { .. }
            | Self::NoRootOwners { .. }
            | Self::Write { .. } => FAILED,
        }
    }
}

/// Runs `action` on the issue `request` names, on GitHub at `source` as the keeper, with
/// `lookup` reading the environment and `key_env` the key store's environment.
///
/// `assign` writes each login assigned and LF to `stdout`; `release` writes nothing. Gives 0
/// when done; otherwise writes nothing more to `stdout` and one `mintswarm-server assign: ` or
/// `mintswarm-server release: ` line to `stderr`, and gives [`REFUSED`] for a bad argument (a
/// `--base` that is not a full commit id among them), an `assign` with a `pr` or `merge`
/// reason, records that refuse the repository ([`RecordError`]), a source tracker's among them,
/// or a refusal before GitHub is reached, and [`FAILED`] for anything else, an unowned
/// issue with no `--base` or no root code owners at it among them.
pub async fn run(
    action: Action,
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match act(action, request, source, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(action.name(), &error));
            error.exit_code()
        }
    }
}

async fn act(
    action: Action,
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), AssignCommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| AssignCommandError::Repo(request.repo.clone()))?;
    if action == Action::Assign && !owner_reason(request.reason) {
        return Err(AssignCommandError::CodeOwners(request.reason));
    }
    let base = match &request.base {
        Some(base) if !is_commit_id(base) => return Err(AssignCommandError::Base(base.clone())),
        base => base.clone().map(RevId),
    };
    let records = request.records.load(&lookup).await?;
    let keeper = records
        .keeper_handle(&request.repo, || {
            KeeperClient::new(owner, repo, source, lookup, key_env)
        })
        .map_err(|error| match error {
            HandleError::Record(error) => AssignCommandError::Records(error),
            HandleError::Build(error) => AssignCommandError::Keeper(error),
        })?;
    let keeper = &*keeper;
    let number = IssueNumber(request.issue);
    match action {
        Action::Assign => {
            let issue = keeper.read_issue(number).await?;
            let had_base = base.is_some();
            let logins = assign_owner(keeper, &issue, None, base, request.reason)
                .await
                .map_err(|error| match error {
                    ApproverError::Tracker(error) => AssignCommandError::Keeper(error),
                    owner @ ApproverError::Owner(_) => AssignCommandError::Owner {
                        issue: request.issue,
                        source: owner,
                    },
                    ApproverError::NoAssignee { .. } if had_base => {
                        AssignCommandError::NoRootOwners {
                            issue: request.issue,
                        }
                    }
                    ApproverError::NoAssignee { .. } => AssignCommandError::NoBase {
                        issue: request.issue,
                    },
                })?;
            let text: String = logins
                .iter()
                .map(|login| format!("{}\n", login.0))
                .collect();
            stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush())
                .map_err(|_| AssignCommandError::Write { logins })
        }
        Action::Release => Ok(keeper.release(number).await?),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::ValueEnum;
    use mintswarm_core::approvals::approver::ApproverError;
    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_core::mint::MintError;
    use mintswarm_core::tracker::github::GitHubTrackerError;
    use mintswarm_core::watch::KeeperConfigError;
    use mintswarm_domain::tracker::{AssignmentReason, Login};
    use mintswarm_github::{ClientError, TokenError};

    use super::{AssignCommandError, FAILED, REFUSED, ReasonArg, reason_name};

    #[test]
    fn every_reason_maps_to_its_assignment_reason() {
        let expected = [
            ("plan", AssignmentReason::Plan),
            ("design", AssignmentReason::Design),
            ("decomposition", AssignmentReason::Decomposition),
            ("needs_input", AssignmentReason::NeedsInput),
            ("external_steps", AssignmentReason::ExternalSteps),
            ("escalation", AssignmentReason::Escalation),
            ("pr", AssignmentReason::Pr),
            ("merge", AssignmentReason::Merge),
        ];
        assert_eq!(ReasonArg::value_variants().len(), expected.len());
        for (name, reason) in expected {
            let arg = ReasonArg::from_str(name, false).expect("a reason the command line takes");
            assert_eq!(AssignmentReason::from(arg), reason, "{name}");
            assert_eq!(reason_name(reason), name);
        }
    }

    #[test]
    fn every_error_has_its_exit_code() {
        let unchanged = || {
            KeeperError::Tracker(GitHubTrackerError::AssigneesUnchanged {
                logins: vec![Login("alice".to_owned())],
            })
        };
        let cases = [
            (AssignCommandError::Repo("widgets".to_owned()), REFUSED),
            (
                AssignCommandError::CodeOwners(AssignmentReason::Pr),
                REFUSED,
            ),
            (
                AssignCommandError::CodeOwners(AssignmentReason::Merge),
                REFUSED,
            ),
            (
                AssignCommandError::Keeper(KeeperError::Mint(MintError::Keeper(
                    KeeperConfigError::BeePath {
                        path: PathBuf::from("/nowhere/keeper-app.json"),
                    },
                ))),
                REFUSED,
            ),
            (
                AssignCommandError::Keeper(KeeperError::Client(ClientError::Client)),
                REFUSED,
            ),
            (
                AssignCommandError::Keeper(KeeperError::Mint(MintError::Token(
                    TokenError::Status {
                        endpoint: "POST /app/installations/1/access_tokens".to_owned(),
                        status: 404.try_into().expect("a status code"),
                    },
                ))),
                FAILED,
            ),
            (AssignCommandError::Keeper(unchanged()), FAILED),
            (
                AssignCommandError::Owner {
                    issue: 7,
                    source: ApproverError::Tracker(unchanged()),
                },
                FAILED,
            ),
            (AssignCommandError::Base("master".to_owned()), REFUSED),
            (AssignCommandError::NoBase { issue: 7 }, FAILED),
            (AssignCommandError::NoRootOwners { issue: 7 }, FAILED),
            (
                AssignCommandError::Write {
                    logins: vec![Login("alice".to_owned())],
                },
                FAILED,
            ),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }

    #[test]
    fn the_code_owner_refusal_names_358_and_says_nothing_was_sent() {
        for reason in [AssignmentReason::Pr, AssignmentReason::Merge] {
            let text = AssignCommandError::CodeOwners(reason).to_string();
            assert!(text.contains("#358"), "{text}");
            assert!(text.contains("nothing was sent"), "{text}");
            assert!(text.contains(reason_name(reason)), "{text}");
        }
    }
}
