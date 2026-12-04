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

    /// The host whose hostname is `hostname`, compared in ASCII lower case, or `None` for a
    /// hostname no host has.
    pub fn from_hostname(hostname: &str) -> Option<Self> {
        hostname
            .eq_ignore_ascii_case("github.com")
            .then_some(Host::Github)
    }
}

/// The repository a git remote URL names: its host and its `owner/name`, as written.
///
/// [`RemoteRepository::parse`] reads three forms, each optionally ending in `.git` and a `/`:
///
/// - `https://github.com/owner/name`
/// - `ssh://git@github.com[:port]/owner/name`
/// - `git@github.com:owner/name`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRepository {
    /// The code host.
    pub host: Host,
    /// The repository, `owner/name`, as the remote writes it.
    pub repository: String,
}

impl RemoteRepository {
    /// The repository `remote` names, or `None` for any other scheme, an unknown host, or a
    /// path that is not exactly two non-empty segments.
    pub fn parse(remote: &str) -> Option<Self> {
        let (hostname, path) = if let Some(rest) = remote.strip_prefix("https://") {
            rest.split_once('/')?
        } else if let Some(rest) = remote.strip_prefix("ssh://") {
            let (authority, path) = rest.split_once('/')?;
            let hostport = authority.strip_prefix("git@")?;
            let hostname = match hostport.split_once(':') {
                Some((hostname, port))
                    if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    hostname
                }
                Some(_) => return None,
                None => hostport,
            };
            (hostname, path)
        } else if let Some(rest) = remote.strip_prefix("git@") {
            rest.split_once(':')?
        } else {
            return None;
        };
        let host = Host::from_hostname(hostname)?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let path = path.strip_suffix(".git").unwrap_or(path);
        let (owner, name) = path.split_once('/')?;
        let segment_ok = |segment: &str| !segment.is_empty() && !segment.contains(['/', ':']);
        if !segment_ok(owner) || !segment_ok(name) {
            return None;
        }
        Some(Self {
            host,
            repository: format!("{owner}/{name}"),
        })
    }

    /// Whether this is the repository `repository` on `host`: the host exactly, the repository
    /// in ASCII lower case.
    pub fn matches(&self, host: Host, repository: &str) -> bool {
        self.host == host && self.repository.eq_ignore_ascii_case(repository)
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
    /// The location is outside the tree of the repository the reader serves: in another
    /// repository, or on another ref of the same one.
    OutOfRepository,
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
            Self::OutOfRepository => {
                f.write_str("the location is outside the tree of the repository this reader serves")
            }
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

    use super::{Host, RemoteRepository, RepoReadError};

    fn github(repository: &str) -> Option<RemoteRepository> {
        Some(RemoteRepository {
            host: Host::Github,
            repository: repository.to_owned(),
        })
    }

    #[test]
    fn each_remote_form_names_the_repository() {
        for remote in [
            "https://github.com/o/r",
            "ssh://git@github.com/o/r",
            "ssh://git@github.com:22/o/r",
            "git@github.com:o/r",
        ] {
            assert_eq!(RemoteRepository::parse(remote), github("o/r"), "{remote}");
        }
    }

    #[test]
    fn a_git_suffix_and_a_trailing_slash_are_dropped() {
        for remote in [
            "https://github.com/o/r.git",
            "https://github.com/o/r/",
            "https://github.com/o/r.git/",
            "ssh://git@github.com/o/r.git",
            "git@github.com:o/r.git",
            "git@github.com:o/r/",
        ] {
            assert_eq!(RemoteRepository::parse(remote), github("o/r"), "{remote}");
        }
    }

    #[test]
    fn the_hostname_is_matched_in_any_case_and_the_repository_kept_as_written() {
        assert_eq!(
            RemoteRepository::parse("https://GitHub.COM/Owner/Repo"),
            github("Owner/Repo")
        );
        assert_eq!(
            RemoteRepository::parse("git@GITHUB.com:Owner/Repo.git"),
            github("Owner/Repo")
        );
    }

    #[test]
    fn other_shapes_are_refused() {
        for remote in [
            "",
            "https://github.com/o",
            "https://github.com/o/r/x",
            "https://github.com//r",
            "https://github.com/o/",
            "https://gitlab.com/o/r",
            "git@gitlab.com:o/r",
            "http://github.com/o/r",
            "file:///o/r",
            "ssh://github.com/o/r",
            "ssh://git@github.com:x/o/r",
            "github.com/o/r",
            "git@github.com:o",
            "git@github.com:o/r/x",
        ] {
            assert_eq!(RemoteRepository::parse(remote), None, "{remote:?}");
        }
    }

    #[test]
    fn a_match_compares_the_host_and_the_repository_in_lower_case() {
        let remote = github("Owner/Repo").unwrap();
        assert!(remote.matches(Host::Github, "owner/repo"));
        assert!(remote.matches(Host::Github, "OWNER/REPO"));
        assert!(!remote.matches(Host::Github, "owner/other"));
    }

    fn others() -> [RepoReadError; 9] {
        [
            RepoReadError::Inaccessible,
            RepoReadError::InvalidBranch,
            RepoReadError::InvalidPath,
            RepoReadError::InvalidRev,
            RepoReadError::TooLarge,
            RepoReadError::NotText,
            RepoReadError::Unexpected,
            RepoReadError::Transport("GET /repos/a/b: the request failed".into()),
            RepoReadError::OutOfRepository,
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
