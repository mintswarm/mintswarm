//! `mintswarm-server request-review`: request a pull request's review from a covering set of its
//! code owners, as the keeper, with tokens minted in process.
//!
//! The approval groups of the pull request's changed paths come from CODEOWNERS at `--base`, a
//! full commit id, read through the keeper's shared base-ref reader, as
//! [`choose_reviewers`] reads and chooses them: the pull request's author, bots and owners
//! without write access are left out, and the rest go through the covering set. Everyone chosen
//! is requested, whether or not they reviewed before, in one request, and GitHub's answer must
//! name each of them. Then each is printed on its own line on stdout.
//!
//! Each owner left out, each invalid CODEOWNERS line and each group without a chosen reviewer
//! gets one `note:` line on stderr; a group is named by its CODEOWNERS line and pattern. A group
//! whose only owners are users or bots who were all left out ends the run with exit
//! [`PARTIAL`], after the others are requested and printed. A group with a team or e-mail owner
//! is left to GitHub, and paths no rule owns are covered by anyone chosen. The keeper's App
//! config is refused when it is missing, has no usable slug, or is the bee's, and an inherited
//! `MSW_TOKEN` is never read.

use std::ffi::OsString;
use std::fmt;
use std::io::Write;

use mintswarm_core::approvals::approver::{LeftOut, Reviewers, Uncovered, choose_reviewers};
use mintswarm_core::keeper_client::KeeperError;
use mintswarm_core::mint::MintSource;
use mintswarm_domain::approval::{Eligibility, GroupKey};
use mintswarm_domain::codeowners::Owner;
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{Login, ReviewRequests};
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, one GitHub answered, a pull request that
/// changes no path or has nobody to ask, a login GitHub's answer does not name, or logins that
/// were requested but could not be written.
pub const FAILED: u8 = 1;
/// The exit code of a request sent, checked and printed, with an approval group whose own code
/// owners could not be asked.
pub const PARTIAL: u8 = 3;

/// The subcommand's name, as its lines open with it.
const NAME: &str = "request-review";

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The pull request number.
    pub pr: u64,
    /// The commit CODEOWNERS is read at, as given.
    pub base: String,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `request-review` did not finish, or finished in part.
#[derive(Debug, thiserror::Error)]
enum RequestReviewError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("--base must be a full commit id, not '{0}'")]
    Base(String),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error("#{pr} changes no path, so no review was requested")]
    NoPaths { pr: u64 },
    #[error("CODEOWNERS at --base owns none of #{pr}'s changed paths, so no review was requested")]
    NoCodeOwners { pr: u64 },
    #[error("no code owner of #{pr}'s changed paths can be asked, so no review was requested")]
    NoReviewer { pr: u64 },
    #[error(
        "{} requested, but the logins could not be written to stdout",
        joined(logins)
    )]
    Write { logins: Vec<Login> },
    #[error(
        "review requested in part: {groups} approval group(s) of #{pr} have no code owner who \
         could be asked"
    )]
    Partial { pr: u64, groups: usize },
}

impl RequestReviewError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Records(_) | Self::Base(_) => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Partial { .. } => PARTIAL,
            Self::Keeper(_)
            | Self::NoPaths { .. }
            | Self::NoCodeOwners { .. }
            | Self::NoReviewer { .. }
            | Self::Write { .. } => FAILED,
        }
    }
}

/// `logins`, comma-separated.
fn joined(logins: &[Login]) -> String {
    logins
        .iter()
        .map(|login| login.0.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why an owner was left out, as a note says it.
struct Why(LeftOut);

impl fmt::Display for Why {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            LeftOut::Author => f.write_str("opened the pull request"),
            LeftOut::Bot => f.write_str("is a bot"),
            LeftOut::NoWriteAccess(role) => write!(f, "has no write access (role {role:?})"),
        }
    }
}

/// Requests review of the pull request `request` names from a covering set of its code owners,
/// on GitHub at `source` as the keeper, with `lookup` reading the environment and `key_env` the
/// key store's environment.
///
/// Writes one `mintswarm-server request-review: note: ` line to `stderr` for each owner left
/// out, each invalid CODEOWNERS line and each approval group without a chosen reviewer. Once
/// GitHub's answer names everyone chosen, writes each login and LF to `stdout`. Gives 0 when
/// done; [`PARTIAL`], with one more line on `stderr`, when an approval group whose owners are
/// all users or bots has none who could be asked; otherwise writes nothing to `stdout` and one
/// line to `stderr`, and gives [`REFUSED`] for a bad argument or a refusal before GitHub is
/// reached, and [`FAILED`] for anything else.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match act(request, source, lookup, key_env, stdout, stderr).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(NAME, &error));
            error.exit_code()
        }
    }
}

async fn act(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<(), RequestReviewError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| RequestReviewError::Repo(request.repo.clone()))?;
    if !is_commit_id(&request.base) {
        return Err(RequestReviewError::Base(request.base.clone()));
    }
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<RequestReviewError>)?;
    let pr = PrNumber(request.pr);
    let author = keeper.read_pull_author(pr.clone()).await?;
    let reviewers = choose_reviewers(
        &keeper,
        pr.clone(),
        RevId(request.base.clone()),
        author.as_ref(),
    )
    .await?;
    write_notes(&reviewers, stderr);
    if reviewers.groups.is_empty() {
        return Err(RequestReviewError::NoPaths { pr: request.pr });
    }
    if reviewers.chosen.is_empty() {
        let owned = reviewers
            .groups
            .iter()
            .any(|group| matches!(group.key, GroupKey::Rule { .. }));
        return Err(if owned {
            RequestReviewError::NoReviewer { pr: request.pr }
        } else {
            RequestReviewError::NoCodeOwners { pr: request.pr }
        });
    }
    let logins = reviewers.chosen.clone();
    keeper.request_reviewers(pr, logins.clone()).await?;
    let text: String = logins
        .iter()
        .map(|login| format!("{}\n", login.0))
        .collect();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| RequestReviewError::Write { logins })?;
    let without = reviewers
        .uncovered
        .iter()
        .filter(|(_, why)| *why == Uncovered::NoReviewer)
        .count();
    if without > 0 {
        return Err(RequestReviewError::Partial {
            pr: request.pr,
            groups: without,
        });
    }
    Ok(())
}

/// Writes the notes on `reviewers` to `stderr`: the invalid CODEOWNERS lines, the owners left
/// out, and the owned groups without a chosen reviewer. A failed write is not reported; the
/// exit code still says how the run ended.
fn write_notes(reviewers: &Reviewers, stderr: &mut impl Write) {
    let mut lines = Vec::new();
    for error in &reviewers.line_errors {
        lines.push(format!("{error}; the line is left out and owns nothing"));
    }
    for (login, why) in &reviewers.left_out {
        lines.push(format!("{} is left out: it {}", login.0, Why(*why)));
    }
    for (index, why) in &reviewers.uncovered {
        let GroupKey::Rule { line, pattern } = &reviewers.groups[*index].key else {
            continue;
        };
        let group = format!("the approval group of CODEOWNERS line {line} ({pattern})");
        lines.push(match why {
            Uncovered::LeftToGitHub => format!(
                "{group} has no user code owner to ask; its team and e-mail owners are left to \
                 GitHub"
            ),
            Uncovered::NoReviewer => {
                format!(
                    "{group} has no code owner who could be asked: {}",
                    reasons(reviewers, *index)
                )
            }
        });
    }
    for line in lines {
        let _ = writeln!(stderr, "mintswarm-server {NAME}: note: {line}");
    }
}

/// Why each user or bot owner of group `index` was left out, as a note lists them.
fn reasons(reviewers: &Reviewers, index: usize) -> String {
    let Eligibility::Owners(owners) = &reviewers.groups[index].eligible else {
        return "nobody was chosen".to_owned();
    };
    let named: Vec<String> = owners
        .iter()
        .filter_map(|owner| match owner {
            Owner::User(login) => reviewers
                .left_out
                .iter()
                .find(|(out, _)| out.0.eq_ignore_ascii_case(&login.0))
                .map(|(out, why)| format!("{} {}", out.0, Why(*why))),
            _ => None,
        })
        .collect();
    if named.is_empty() {
        "it names no user code owner".to_owned()
    } else {
        named.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_core::mint::MintError;
    use mintswarm_core::tracker::github::GitHubTrackerError;
    use mintswarm_core::watch::KeeperConfigError;
    use mintswarm_domain::ids::RevId;
    use mintswarm_domain::tracker::Login;
    use mintswarm_github::ClientError;

    use super::{FAILED, PARTIAL, REFUSED, RequestReviewError};

    #[test]
    fn every_error_has_its_exit_code() {
        let cases = [
            (RequestReviewError::Repo("widgets".to_owned()), REFUSED),
            (RequestReviewError::Base("master".to_owned()), REFUSED),
            (
                RequestReviewError::Keeper(KeeperError::Mint(MintError::Keeper(
                    KeeperConfigError::BeePath {
                        path: PathBuf::from("/nowhere/keeper-app.json"),
                    },
                ))),
                REFUSED,
            ),
            (
                RequestReviewError::Keeper(KeeperError::Client(ClientError::Client)),
                REFUSED,
            ),
            (
                RequestReviewError::Keeper(KeeperError::UnknownCommit {
                    rev: RevId("0".repeat(40)),
                }),
                FAILED,
            ),
            (
                RequestReviewError::Keeper(KeeperError::Tracker(
                    GitHubTrackerError::ReviewersNotRequested {
                        logins: vec![Login("alice".to_owned())],
                    },
                )),
                FAILED,
            ),
            (RequestReviewError::NoPaths { pr: 7 }, FAILED),
            (RequestReviewError::NoCodeOwners { pr: 7 }, FAILED),
            (RequestReviewError::NoReviewer { pr: 7 }, FAILED),
            (
                RequestReviewError::Write {
                    logins: vec![Login("alice".to_owned())],
                },
                FAILED,
            ),
            (RequestReviewError::Partial { pr: 7, groups: 1 }, PARTIAL),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
