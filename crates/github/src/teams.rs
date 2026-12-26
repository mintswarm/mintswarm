//! The members of a team of the repository's owner, read with a token the caller passes in.
//!
//! [`GitHubReads::read_team_members`] pages `GET /orgs/{owner}/teams/{slug}/members` and keeps
//! every login GitHub lists, bots included, in its order. A team the token cannot see, or that
//! is not there, is [`ReadError::NotFound`], and any other refusal [`ReadError::Status`].

use mintswarm_domain::tracker::Login;

use crate::reads::{GitHubReads, ReadError, str_at};
use crate::rest::path_segment;
use crate::secret::Token;
use crate::token::Permissions;

impl GitHubReads {
    /// The permissions a token for [`GitHubReads::read_team_members`] asks for: reading the
    /// organisation's members and the repository's metadata, as GitHub's team members endpoint
    /// (<https://docs.github.com/en/rest/teams/members>) asks.
    pub fn team_permissions() -> Permissions {
        Permissions::read(["members", "metadata"])
    }

    /// Every member of the team `slug` of the repository's owner, as the host lists them, bots
    /// included. A list of more than [`MAX_PAGES`](crate::MAX_PAGES) pages is
    /// [`ReadError::TooManyPages`], and a member without a login [`ReadError::Unexpected`].
    pub async fn read_team_members(
        &self,
        token: &Token,
        slug: &str,
    ) -> Result<Vec<Login>, ReadError> {
        let path = format!(
            "/orgs/{}/teams/{}/members",
            path_segment(self.owner()),
            path_segment(slug)
        );
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .map(|member| str_at(member, "login", &endpoint).map(Login))
            .collect()
    }
}
