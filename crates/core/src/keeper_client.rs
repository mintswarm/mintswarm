//! The keeper's client for one repository: the one place the factory's tools act as the keeper,
//! the control plane's App, with tokens it mints in process.
//!
//! [`KeeperClient::new`] checks the keeper's App config with
//! [`keeper_config`](crate::watch::keeper_config), which refuses a missing config, one with no
//! usable slug, and the bee's file, slug, App id or client id, before any key is read or request
//! sent. Every token is minted from that checked config, narrowed to the repository and to the
//! permissions of the call, so an inherited token such as `MSW_TOKEN` is never read.
//!
//! [`KeeperClient::post_comment`] posts a comment once, keyed or not, and checks that the keeper
//! wrote it. [`KeeperClient::read_file_at`] is the shared base-ref reader: a file's text at a
//! commit, read through the tracker and never from a worktree.

use std::ffi::OsString;
use std::sync::Arc;

use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{Comment, Login};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_github::{
    ClientError, Clock, CommentClient, CommentError, ContentLimiter, GitHubReads, GitHubRepoReads,
    KeyStoreEnv, KeyStoreError, Kinds, Permissions, Token, TokenClient, is_commit_id,
    is_readable_path,
};

use crate::mint::{MintError, MintSource, keeper_token_client};
use crate::tracker::github::comment_key;

/// Why the keeper could not post or read. No variant carries a token.
#[derive(Debug, thiserror::Error)]
pub enum KeeperError {
    /// The keeper's App config was refused, or its token could not be minted.
    #[error(transparent)]
    Mint(#[from] MintError),
    /// A client could not be built: a repository name is not valid, or the HTTP client failed.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The comment could not be posted.
    #[error(transparent)]
    Comment(#[from] CommentError),
    /// The file could not be read.
    #[error(transparent)]
    Read(#[from] RepoReadError),
    /// The comment was posted, but by another login than the keeper's bot.
    #[error(
        "the comment was posted at {url} by {}, not {}: the keeper App config's slug \
         does not match the App that posted it; fix the config, and do not post the comment again",
        found.0,
        expected.0
    )]
    Author {
        /// The keeper's bot login, from its config's slug.
        expected: Login,
        /// The login GitHub names as the comment's author.
        found: Login,
        /// The posted comment's URL.
        url: String,
    },
    /// GitHub does not show the commit a file was read at, so a missing file cannot be told
    /// from a commit it does not know.
    #[error("GitHub does not show the commit {}", rev.0)]
    UnknownCommit {
        /// The commit.
        rev: RevId,
    },
}

impl KeeperError {
    /// Whether the call failed before any request reached GitHub: a refused mint, a client that
    /// could not be built, a body with nothing to post, or a revision or path no read can take.
    /// A failure while reaching GitHub, one GitHub answered, and an attempt that may have
    /// landed are not.
    pub fn before_request(&self) -> bool {
        match self {
            Self::Mint(error) => error.before_request(),
            Self::Client(_)
            | Self::Comment(CommentError::Unmarked | CommentError::Blank)
            | Self::Read(RepoReadError::InvalidRev | RepoReadError::InvalidPath) => true,
            Self::Comment(_) | Self::Read(_) | Self::Author { .. } | Self::UnknownCommit { .. } => {
                false
            }
        }
    }
}

/// The keeper acting on one repository, with tokens minted from its checked App config.
#[derive(Debug)]
pub struct KeeperClient {
    owner: String,
    repo: String,
    bot: Login,
    tokens: TokenClient,
    comments: CommentClient,
    /// Serves file reads only: its kinds and trusted logins are placeholders, so no issue is
    /// read through it.
    reads: GitHubReads,
}

impl KeeperClient {
    /// The keeper's client for `owner/repo`, on GitHub at `source`.
    ///
    /// `lookup` reads the environment for the keeper's config path, and `key_env` is the key
    /// store's environment, whose home directory the default config paths are below. The config
    /// is checked once, and refused before any key is read or request sent; its bot login is the
    /// author every comment must have.
    pub fn new(
        owner: &str,
        repo: &str,
        source: &MintSource,
        lookup: impl Fn(&str) -> Option<OsString>,
        key_env: Result<KeyStoreEnv, KeyStoreError>,
    ) -> Result<Self, KeeperError> {
        let (tokens, config) = keeper_token_client(source, lookup, key_env)?;
        let bot = config.bot_login();
        let clock = Clock::system();
        let comments = CommentClient::new(
            &source.api_base,
            owner,
            repo,
            bot.clone(),
            Arc::new(ContentLimiter::new(clock.clone())),
            clock,
        )?
        .with_retry(source.retry);
        let reads = GitHubReads::new(
            &source.api_base,
            owner,
            repo,
            Kinds::issue_types([]),
            Vec::new(),
            bot.clone(),
        )?
        .with_retry(source.retry);
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            bot,
            tokens,
            comments,
            reads,
        })
    }

    /// The permissions every keeper write mints: `issues` and `pull_requests` write, and
    /// `metadata` read.
    pub fn write_permissions() -> Permissions {
        Permissions::write(["issues", "pull_requests"]).and(Permissions::read(["metadata"]))
    }

    /// The keeper's bot login, `<slug>[bot]` from its checked config.
    pub fn bot(&self) -> &Login {
        &self.bot
    }

    /// Posts `body` on `issue` (an issue or a pull request) as the keeper, once.
    ///
    /// A body with a key line, as the tracker keys its comments, is posted with
    /// [`CommentClient::post_keyed_exact`], and any other with [`CommentClient::post_unkeyed`];
    /// either probe matches the whole body, so a body that quotes another record's marker line
    /// never takes that record for its own. A body that is blank is [`CommentError::Blank`]
    /// before any request. The posted comment's author must be [`bot`](KeeperClient::bot), compared
    /// ASCII case-insensitively, or the call is [`KeeperError::Author`], which carries the
    /// comment's URL: it was posted, and must not be posted again.
    pub async fn post_comment(
        &self,
        issue: IssueNumber,
        body: &str,
    ) -> Result<Comment, KeeperError> {
        if body.trim().is_empty() {
            return Err(CommentError::Blank.into());
        }
        let token = self.token(&Self::write_permissions()).await?;
        let comment = match comment_key(body) {
            Some(key) => {
                self.comments
                    .post_keyed_exact(&token, issue, &key, body)
                    .await?
            }
            None => self.comments.post_unkeyed(&token, issue, body).await?,
        };
        if !comment.author.0.eq_ignore_ascii_case(&self.bot.0) {
            return Err(KeeperError::Author {
                expected: self.bot.clone(),
                found: comment.author,
                url: comment.url,
            });
        }
        Ok(comment)
    }

    /// The text of the file at `path` in commit `rev`, read as the keeper through the tracker
    /// with a token for [`GitHubRepoReads::permissions`] only, and never from a worktree.
    ///
    /// `None` means the file is missing at a commit GitHub knows: a missing file is answered by
    /// checking the commit with [`GitHubRepoReads::has_commit`], and a commit GitHub does not
    /// show is [`KeeperError::UnknownCommit`]. A revision that is not a full commit id, or a
    /// path no read can take, is refused before any request.
    pub async fn read_file_at(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<String>, KeeperError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev.into());
        }
        if !is_readable_path(path) {
            return Err(RepoReadError::InvalidPath.into());
        }
        let token = self.token(&GitHubRepoReads::permissions()).await?;
        let reads = self.reads.repo_reads(&token);
        match reads.read_text(rev, path).await? {
            Some(text) => Ok(Some(text)),
            None if reads.has_commit(rev).await? => Ok(None),
            None => Err(KeeperError::UnknownCommit { rev: rev.clone() }),
        }
    }

    /// A keeper token for the repository with `permissions` only.
    async fn token(&self, permissions: &Permissions) -> Result<Token, KeeperError> {
        self.tokens
            .token(&self.owner, &self.repo, permissions)
            .await
            .map_err(|error| KeeperError::Mint(error.into()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::ids::RevId;
    use mintswarm_domain::retry::{Exhausted, Failure};
    use mintswarm_domain::tracker::Login;
    use mintswarm_github::{ClientError, CommentError, Permissions, TokenError};

    use super::{KeeperClient, KeeperError};
    use crate::mint::MintError;
    use crate::watch::KeeperConfigError;

    #[test]
    fn writes_mint_issues_and_pull_requests_write_with_metadata_read() {
        assert_eq!(
            KeeperClient::write_permissions(),
            Permissions::write(["issues", "pull_requests"]).and(Permissions::read(["metadata"]))
        );
    }

    #[test]
    fn before_request_holds_only_for_failures_before_github_is_reached() {
        let path = PathBuf::from("/nowhere/keeper-app.json");
        let before = [
            KeeperError::Mint(MintError::Keeper(KeeperConfigError::BeePath { path })),
            KeeperError::Mint(MintError::Token(TokenError::NoPermissions)),
            KeeperError::Client(ClientError::Client),
            KeeperError::Comment(CommentError::Unmarked),
            KeeperError::Comment(CommentError::Blank),
            KeeperError::Read(RepoReadError::InvalidRev),
            KeeperError::Read(RepoReadError::InvalidPath),
        ];
        for error in &before {
            assert!(error.before_request(), "{error:?}");
        }
        let endpoint = || "POST /repos/o/n/issues/7/comments".to_owned();
        let after = [
            KeeperError::Mint(MintError::Token(TokenError::Status {
                endpoint: endpoint(),
                status: 404.try_into().expect("a status code"),
            })),
            KeeperError::Comment(CommentError::Exhausted(Exhausted {
                endpoint: endpoint(),
                attempts: 1,
                last: Failure::Connect,
            })),
            KeeperError::Comment(CommentError::Status {
                endpoint: endpoint(),
                status: 403,
            }),
            KeeperError::Read(RepoReadError::Inaccessible),
            KeeperError::Author {
                expected: Login("acme-keeper[bot]".to_owned()),
                found: Login("acme-bee[bot]".to_owned()),
                url: "https://github.com/o/n/issues/7#issuecomment-1".to_owned(),
            },
            KeeperError::UnknownCommit {
                rev: RevId("a".repeat(40)),
            },
        ];
        for error in &after {
            assert!(!error.before_request(), "{error:?}");
        }
    }

    #[test]
    fn an_author_mismatch_says_the_comment_was_posted_and_the_slug_is_stale() {
        let url = "https://github.com/o/n/issues/7#issuecomment-1";
        let text = KeeperError::Author {
            expected: Login("acme-keeper[bot]".to_owned()),
            found: Login("acme-bee[bot]".to_owned()),
            url: url.to_owned(),
        }
        .to_string();
        assert!(text.contains("posted"), "{text}");
        assert!(text.contains(url), "{text}");
        assert!(text.contains("acme-bee[bot]"), "{text}");
        assert!(text.contains("acme-keeper[bot]"), "{text}");
        assert!(text.contains("slug does not match"), "{text}");
    }
}
