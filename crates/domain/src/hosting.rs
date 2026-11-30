//! Reads of a hosted repository without a clone, design §9.4: the plane pins the base commit and
//! reads config and stage definitions through the hosting integration.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use crate::ids::RevId;
use crate::vcs::{BranchName, RepoPath};

/// The code host of a project, of one of its repositories, or the kind of one of its trackers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Host {
    /// `github`.
    Github,
}

impl Host {
    /// The host's name in the config and in the `projects` table.
    pub fn name(self) -> &'static str {
        match self {
            Host::Github => "github",
        }
    }
}

/// Why a repository read failed. Every host maps its own errors into these classes, with this
/// type's text, so a caller can tell a rate limit from any other failure without knowing the
/// host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepoReadError {
    /// The host refused the request for a rate limit; it may say how long to wait.
    RateLimited {
        /// The delay the host asked for, if any.
        retry_after: Option<Duration>,
    },
    /// The repository or its branch is missing or not shown to the credential, or the
    /// credential is refused or lacks the permission to read it.
    Inaccessible,
    /// The branch name is not valid, as [`BranchName::is_valid`] reads it, so it is not sent.
    InvalidBranch,
    /// The path cannot be named on the host: not UTF-8, empty, with an empty, `.` or `..`
    /// segment, or with a leading or trailing `/`.
    InvalidPath,
    /// The revision is not a full commit id, so a read at it could follow a moving ref.
    InvalidRev,
    /// The file is too large for the host to return inline.
    TooLarge,
    /// The file is not UTF-8 text.
    NotText,
    /// The host answered with a status or a shape the reader does not expect.
    Unexpected,
    /// The request could not be sent or its answer not read.
    Transport(String),
}

impl fmt::Display for RepoReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited {
                retry_after: Some(delay),
            } => write!(f, "rate limited; retry after {}s", delay.as_secs()),
            Self::RateLimited { retry_after: None } => f.write_str("rate limited"),
            Self::Inaccessible => f.write_str("the repository or its branch is not accessible"),
            Self::InvalidBranch => f.write_str("the branch name is not valid"),
            Self::InvalidPath => f.write_str("the path cannot be read from the host"),
            Self::InvalidRev => f.write_str("the revision is not a full commit id"),
            Self::TooLarge => f.write_str("the file is too large to read inline"),
            Self::NotText => f.write_str("the file is not UTF-8 text"),
            Self::Unexpected => f.write_str("the host's answer is not of the expected shape"),
            Self::Transport(detail) => write!(f, "transport error: {detail}"),
        }
    }
}

impl std::error::Error for RepoReadError {}

impl RepoReadError {
    /// The delay a rate limit asked for; `None` for every other class, or when the host gave
    /// none.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after } => *retry_after,
            _ => None,
        }
    }

    /// Whether the host refused the read for a rate limit.
    pub fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }
}

/// Where a CODEOWNERS file is looked for, in order: the first that exists is the one in force.
pub const CODEOWNERS_PATHS: [&str; 3] = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/// The CODEOWNERS file in force at a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeOwnersFile {
    /// Which of [`CODEOWNERS_PATHS`] it was found at.
    pub path: RepoPath,
    pub text: String,
}

/// Reads of one hosted repository at a commit, without a clone.
pub trait RepoReads: Send + Sync {
    /// The commit at the head of `branch`, such as the work branch
    /// ([`ProjectSetup::work_branch`](crate::setup::ProjectSetup::work_branch)). An invalid
    /// name is refused as [`RepoReadError::InvalidBranch`] before any request.
    fn branch_head(
        &self,
        branch: &BranchName,
    ) -> impl Future<Output = Result<RevId, RepoReadError>> + Send;

    /// The repository's default branch, which setup offers as the work branch's default.
    fn default_branch(&self) -> impl Future<Output = Result<BranchName, RepoReadError>> + Send;

    /// The bytes of the file at `path` in commit `rev`, which must be a full commit id or the
    /// read fails with [`RepoReadError::InvalidRev`]. `None` means there is no file at the path,
    /// the same meaning as [`Vcs::read_blob`](crate::vcs::Vcs::read_blob).
    ///
    /// A host may also answer `None` when it does not show the commit or the repository at
    /// all: one it does not know, or one the credential can no longer see. A caller should pin
    /// `rev` with [`branch_head`](Self::branch_head) through the same reader
    /// first, which reports lost access as [`RepoReadError::Inaccessible`], before it treats
    /// `None` as an absent file.
    fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::RepoReadError;

    fn others() -> [RepoReadError; 8] {
        [
            RepoReadError::Inaccessible,
            RepoReadError::InvalidBranch,
            RepoReadError::InvalidPath,
            RepoReadError::InvalidRev,
            RepoReadError::TooLarge,
            RepoReadError::NotText,
            RepoReadError::Unexpected,
            RepoReadError::Transport("GET /repos/a/b: the request failed".into()),
        ]
    }

    #[test]
    fn a_rate_limit_carries_its_delay() {
        let limited = RepoReadError::RateLimited {
            retry_after: Some(Duration::from_secs(7)),
        };
        assert!(limited.is_rate_limited());
        assert_eq!(limited.retry_after(), Some(Duration::from_secs(7)));
    }

    #[test]
    fn a_rate_limit_without_a_delay_has_none() {
        let limited = RepoReadError::RateLimited { retry_after: None };
        assert!(limited.is_rate_limited());
        assert_eq!(limited.retry_after(), None);
    }

    #[test]
    fn other_classes_are_not_rate_limits() {
        for error in others() {
            assert!(!error.is_rate_limited(), "{error:?}");
            assert_eq!(error.retry_after(), None, "{error:?}");
        }
    }

    #[test]
    fn every_class_has_its_own_text() {
        let mut texts: Vec<String> = others().iter().map(ToString::to_string).collect();
        texts.push(RepoReadError::RateLimited { retry_after: None }.to_string());
        texts.push(
            RepoReadError::RateLimited {
                retry_after: Some(Duration::from_secs(2)),
            }
            .to_string(),
        );
        let count = texts.len();
        texts.sort();
        texts.dedup();
        assert_eq!(texts.len(), count, "{texts:?}");
    }
}
