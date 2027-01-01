//! Reads of a hosted repository without a clone, design §9.4: the plane pins the base commit and
//! reads config and stage definitions through the hosting integration.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use crate::ids::{PrNumber, RevId};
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

/// The git host remotes are on, `hostname[:port]`, in canonical form: ASCII lower case, with a
/// port of `443`, the https default, dropped. [`GitHost::default`] is `github.com`.
///
/// [`GitHost::parse`] reads DNS labels of ASCII letters, digits and inner hyphens, 1 to 63
/// bytes each and at most 253 in all, separated by dots, with an optional decimal port from 1
/// to 65535 written without a leading zero. It refuses anything else, such as a scheme, a path,
/// user info, whitespace or shell metacharacters, so the host is safe to name in a git config
/// key or to compare with git's credential `host=` line.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GitHost(String);

/// The git host when none is configured.
pub const DEFAULT_GIT_HOST: &str = "github.com";

/// Why a text is not a git host: it breaks [`GitHost::parse`]'s grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidGitHost;

impl fmt::Display for InvalidGitHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "must be hostname[:port]: dot-separated DNS labels of ASCII letters, digits and \
             inner hyphens, with an optional port from 1 to 65535",
        )
    }
}

impl std::error::Error for InvalidGitHost {}

impl GitHost {
    /// The host `text` names, in canonical form, or [`InvalidGitHost`] when it breaks the
    /// grammar.
    pub fn parse(text: &str) -> Result<Self, InvalidGitHost> {
        let (hostname, port) = match text.split_once(':') {
            Some((hostname, port)) => (hostname, Some(port)),
            None => (text, None),
        };
        if hostname.is_empty() || hostname.len() > 253 || !hostname.split('.').all(is_dns_label) {
            return Err(InvalidGitHost);
        }
        let port = match port {
            None => None,
            Some(port) => Some(parse_port(port).ok_or(InvalidGitHost)?),
        };
        let hostname = hostname.to_ascii_lowercase();
        Ok(Self(match port {
            None | Some(443) => hostname,
            Some(port) => format!("{hostname}:{port}"),
        }))
    }

    /// The host in canonical form, `hostname[:port]`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The hostname, without the port.
    pub fn hostname(&self) -> &str {
        self.0
            .split_once(':')
            .map_or(self.0.as_str(), |(hostname, _)| hostname)
    }

    /// Whether the URL authority `authority` is this host, compared in canonical form: ASCII
    /// lower case, with a `:443` port dropped. An authority that is not a git host, such as
    /// one with user info, is never this host.
    pub fn matches_authority(&self, authority: &str) -> bool {
        GitHost::parse(authority).is_ok_and(|other| other == *self)
    }
}

impl Default for GitHost {
    fn default() -> Self {
        Self(DEFAULT_GIT_HOST.to_owned())
    }
}

impl fmt::Display for GitHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The display link of artefact `number` on issue `issue` of the repository `repo`
/// (`owner/name`) on [`DEFAULT_GIT_HOST`]. It is rendered from the three values; nothing reads
/// an artefact's number back out of it.
pub fn artefact_url(repo: &str, issue: u64, number: u64) -> String {
    format!("https://{DEFAULT_GIT_HOST}/{repo}/issues/{issue}/artifacts/{number}")
}

/// Whether `label` is a DNS label: 1 to 63 ASCII letters, digits and hyphens, with no hyphen
/// first or last.
fn is_dns_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// A decimal port from 1 to 65535 with no leading zero.
fn parse_port(port: &str) -> Option<u16> {
    if port.is_empty() || port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok().filter(|&port| port != 0)
}

/// The repository a git remote URL names: its host and its `owner/name`, as written.
///
/// [`RemoteRepository::parse`] reads three forms on the configured [`GitHost`], `github.com`
/// by default, each optionally ending in `.git` and a `/`:
///
/// - `https://<git>/owner/name`, whose authority is compared with the whole host in canonical
///   form;
/// - `ssh://git@<hostname>[:port]/owner/name`, whose hostname alone is compared;
/// - `git@<hostname>:owner/name`, whose hostname alone is compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRepository {
    /// The code host.
    pub host: Host,
    /// The repository, `owner/name`, as the remote writes it.
    pub repository: String,
}

impl RemoteRepository {
    /// The repository `remote` names on the git host `git`, or `None` for any other scheme,
    /// another host, or a path that is not exactly two non-empty segments.
    pub fn parse(remote: &str, git: &GitHost) -> Option<Self> {
        let path = if let Some(rest) = remote.strip_prefix("https://") {
            let (authority, path) = rest.split_once('/')?;
            git.matches_authority(authority).then_some(path)?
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
            hostname
                .eq_ignore_ascii_case(git.hostname())
                .then_some(path)?
        } else {
            let rest = remote.strip_prefix("git@")?;
            let (hostname, path) = rest.split_once(':')?;
            hostname
                .eq_ignore_ascii_case(git.hostname())
                .then_some(path)?
        };
        let host = Host::Github;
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
    /// credential is refused or lacks the permission to read it. A change or a commit the
    /// host does not show is this class too.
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

/// Where a change stands on the host: merged, with the commit its merge made, or not merged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeCommit {
    /// The change is merged, and this is the commit its merge made on the base branch.
    Merged(RevId),
    /// The change is open, or closed without being merged.
    NotMerged,
}

/// How one commit stands to another in the history the host shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ancestry {
    /// The head commit is the base commit or descends from it.
    Descends,
    /// The head commit does not descend from the base commit: it is behind it, or the two
    /// have diverged.
    DoesNotDescend,
}

/// Reads of merged changes and commit ancestry in one hosted repository, without a clone.
///
/// Both reads fail closed: a change the host does not know, or a commit it does not show, is
/// an error, never [`MergeCommit::NotMerged`] or [`Ancestry::Descends`].
pub trait MergeReads: Send + Sync {
    /// Whether the change `change` is merged, and the commit its merge made when it is. An
    /// unknown change is [`RepoReadError::Inaccessible`].
    fn merge_commit(
        &self,
        change: PrNumber,
    ) -> impl Future<Output = Result<MergeCommit, RepoReadError>> + Send;

    /// Whether commit `head` is commit `base` or descends from it. Both must be full commit
    /// ids or the read fails with [`RepoReadError::InvalidRev`] before any request; a commit
    /// the host does not show is [`RepoReadError::Inaccessible`].
    fn ancestry(
        &self,
        head: &RevId,
        base: &RevId,
    ) -> impl Future<Output = Result<Ancestry, RepoReadError>> + Send;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{GitHost, Host, RemoteRepository, RepoReadError, artefact_url};

    #[test]
    fn an_artefact_link_is_rendered_from_repository_issue_and_number() {
        assert_eq!(
            artefact_url("o/r", 7, 3),
            "https://github.com/o/r/issues/7/artifacts/3"
        );
    }

    fn parse(remote: &str) -> Option<RemoteRepository> {
        RemoteRepository::parse(remote, &GitHost::default())
    }

    fn git(text: &str) -> GitHost {
        GitHost::parse(text).unwrap()
    }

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
            assert_eq!(parse(remote), github("o/r"), "{remote}");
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
            assert_eq!(parse(remote), github("o/r"), "{remote}");
        }
    }

    #[test]
    fn the_hostname_is_matched_in_any_case_and_the_repository_kept_as_written() {
        assert_eq!(parse("https://GitHub.COM/Owner/Repo"), github("Owner/Repo"));
        assert_eq!(parse("git@GITHUB.com:Owner/Repo.git"), github("Owner/Repo"));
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
            assert_eq!(parse(remote), None, "{remote:?}");
        }
    }

    #[test]
    fn the_default_git_host_is_github() {
        assert_eq!(GitHost::default().as_str(), "github.com");
        assert_eq!(GitHost::default(), git("GitHub.com:443"));
    }

    #[test]
    fn a_git_host_is_kept_in_lower_case_without_the_https_port() {
        assert_eq!(git("localhost:8443").as_str(), "localhost:8443");
        assert_eq!(git("Git.Example.test").as_str(), "git.example.test");
        assert_eq!(git("Git.Example.test:443").as_str(), "git.example.test");
        assert_eq!(
            git("git.example.test:65535").as_str(),
            "git.example.test:65535"
        );
        assert_eq!(git("a-b.c1").as_str(), "a-b.c1");
        assert_eq!(git("Git.Example.test:8443").hostname(), "git.example.test");
        assert_eq!(git("Git.Example.test").to_string(), "git.example.test");
    }

    #[test]
    fn a_git_host_outside_the_grammar_is_refused() {
        let long_label = "a".repeat(64);
        let long_host = vec!["a".repeat(63); 4].join(".");
        for text in [
            "",
            "https://git.example.test",
            "git.example.test/x",
            "user@git.example.test",
            "git.example.test:0",
            "git.example.test:70000",
            "git.example.test:",
            "localhost:08443",
            "git.example.test:+1",
            "git.example.test:1:2",
            "-git.example.test",
            "git-.example.test",
            "git..example.test",
            ".git.example.test",
            "git.example.test.",
            "git example.test",
            " git.example.test",
            "git.example.test;rm",
            "git_example.test",
            "[::1]:8443",
            "gït.example.test",
            &long_label,
            &long_host,
        ] {
            assert!(GitHost::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn a_remote_on_the_configured_host_is_read() {
        let host = git("Git.Example.test:8443");
        let on = |remote: &str| RemoteRepository::parse(remote, &host);
        assert_eq!(on("https://git.example.test:8443/o/r.git"), github("o/r"));
        assert_eq!(on("https://GIT.example.TEST:8443/o/r"), github("o/r"));
        assert_eq!(on("ssh://git@git.example.test:22/o/r"), github("o/r"));
        assert_eq!(on("git@Git.Example.Test:o/r"), github("o/r"));
        for remote in [
            "https://git.example.test/o/r",
            "https://git.example.test:443/o/r",
            "https://git.example.test:9443/o/r",
            "https://github.com/o/r",
            "https://user@git.example.test:8443/o/r",
            "git@github.com:o/r",
            "ssh://git@other.test/o/r",
        ] {
            assert_eq!(on(remote), None, "{remote}");
        }
    }

    #[test]
    fn the_https_port_is_matched_whether_or_not_it_is_written() {
        let host = git("git.example.test");
        for remote in [
            "https://git.example.test/o/r",
            "https://Git.Example.Test:443/o/r",
        ] {
            assert_eq!(
                RemoteRepository::parse(remote, &host),
                github("o/r"),
                "{remote}"
            );
        }
        assert_eq!(parse("https://github.com:443/o/r"), github("o/r"));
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
