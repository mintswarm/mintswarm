//! Whether a login belongs to the owner of a repository, read with a token the caller passes
//! in.
//!
//! A bot is answered first, from its login and type, with no request. On a repository an
//! organisation owns, a login is a member when its membership of that organisation is active:
//! `GET /orgs/{org}/memberships/{login}`, which answers 404 rather than redirecting a requester
//! that cannot see private members. A pending invitation and a 404 are external; any other
//! refusal is an error, never external. On a repository a person owns, the owner and a
//! collaborator who may push are members, and anyone else is external.
//!
//! The owner's kind decides which token the read needs, so [`MembershipReads::read_owner_kind`]
//! reads it from the repository with a token that asks only for metadata, and
//! [`MembershipReads::permissions`] gives the set for each kind.

use mintswarm_domain::project::OwnerKind;
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::tracker::{Login, is_bot};
use serde_json::Value;

use crate::reads::{GitHubReads, ReadError, unexpected};
use crate::rest::{ClientError, path_segment};
use crate::secret::Token;
use crate::token::Permissions;

/// How a login stands to the owner of a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Membership {
    /// A member of the owning organisation, or, on a person's repository, the owner or a
    /// collaborator who may push.
    Member,
    /// Anyone else who is not a bot.
    External,
    /// A bot account, which is never external.
    Bot,
}

/// Reads how logins stand to the owner of one repository.
#[derive(Debug)]
pub struct MembershipReads {
    reads: GitHubReads,
}

impl MembershipReads {
    /// Reads of `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)). It retries with the default [`RetryPolicy`] and pauses
    /// every later call after a rate limit that names a wait.
    pub fn new(api_base: &str, owner: &str, repo: &str) -> Result<Self, ClientError> {
        Ok(Self {
            reads: GitHubReads::plain(api_base, owner, repo)?,
        })
    }

    /// The reads retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self
    }

    /// The permissions a token for [`MembershipReads::read`] asks for on a repository `owner`
    /// owns: reading the organisation's members and the repository's metadata for an
    /// organisation, and the metadata alone for a person, whose installation holds no
    /// organisation permission. The metadata alone also serves
    /// [`MembershipReads::read_owner_kind`].
    pub fn permissions(owner: OwnerKind) -> Permissions {
        match owner {
            OwnerKind::Organisation => Permissions::read(["members", "metadata"]),
            OwnerKind::Person => Permissions::read(["metadata"]),
        }
    }

    /// Whether the repository's owner is an organisation or a person, from the repository's
    /// `owner.type`: `Organization` or `User`. Any other value, or none, is
    /// [`ReadError::Unexpected`].
    pub async fn read_owner_kind(&self, token: &Token) -> Result<OwnerKind, ReadError> {
        let path = self.reads.repo_path();
        let body = self.reads.get(token, &path).await?;
        match body.pointer("/owner/type").and_then(Value::as_str) {
            Some("Organization") => Ok(OwnerKind::Organisation),
            Some("User") => Ok(OwnerKind::Person),
            _ => Err(unexpected(&format!("GET {path}"))),
        }
    }

    /// How `login`, whose user type GitHub gave as `user_type`, stands to the repository's
    /// owner, which is of kind `owner`.
    ///
    /// A bot is [`Membership::Bot`] with no request. On an organisation's repository, an active
    /// membership is [`Membership::Member`], and a pending one or a 404 [`Membership::External`].
    /// On a person's repository, the owner (compared ASCII case-insensitively) is a member with
    /// no request, and anyone else is a member when their role may push. Any other refusal is an
    /// error, and a membership `state` other than `active` or `pending`
    /// [`ReadError::Unexpected`].
    pub async fn read(
        &self,
        token: &Token,
        owner: OwnerKind,
        login: &Login,
        user_type: Option<&str>,
    ) -> Result<Membership, ReadError> {
        if is_bot(&login.0, user_type) {
            return Ok(Membership::Bot);
        }
        match owner {
            OwnerKind::Organisation => self.organisation_member(token, login).await,
            OwnerKind::Person => {
                if login.0.eq_ignore_ascii_case(self.reads.owner()) {
                    return Ok(Membership::Member);
                }
                let role = self.reads.read_permission(token, login).await?;
                Ok(if role.can_write() {
                    Membership::Member
                } else {
                    Membership::External
                })
            }
        }
    }

    /// `login`'s membership of the organisation that owns the repository.
    async fn organisation_member(
        &self,
        token: &Token,
        login: &Login,
    ) -> Result<Membership, ReadError> {
        let path = format!(
            "/orgs/{}/memberships/{}",
            self.reads.owner(),
            path_segment(&login.0)
        );
        let body = match self.reads.get(token, &path).await {
            Ok(body) => body,
            Err(ReadError::NotFound { .. }) => return Ok(Membership::External),
            Err(error) => return Err(error),
        };
        match body.get("state").and_then(Value::as_str) {
            Some("active") => Ok(Membership::Member),
            Some("pending") => Ok(Membership::External),
            _ => Err(unexpected(&format!("GET {path}"))),
        }
    }
}
