//! The helpers the tracker tools share: the token from [`TOKEN_VAR`], the `OWNER/NAME` split,
//! the runtime of one tool run and the reads a tracker tool needs, whether it writes or only
//! reads. [`super::artefact`], [`super::pr`], [`super::field`], [`super::glossary`] and
//! [`super::ancestor_decisions`] use them.

use mintswarm_domain::tracker::Login;
use mintswarm_github::{GitHubReads, Kinds, Token};

use super::run_gates::Env;

/// The variable the token is read from.
pub const TOKEN_VAR: &str = "MSW_TOKEN";

/// The bot login the reads are built with; no tracker tool's reads use it.
const UNUSED_BOT: &str = "mintswarm-runner-tool";

/// `OWNER/NAME` as its owner and name.
pub(crate) fn split_repo(repo: &str) -> Result<(&str, &str), String> {
    repo.split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| "--repo must be OWNER/NAME".to_owned())
}

/// The token in [`TOKEN_VAR`]; an empty or absent one is an error naming the variable.
pub(crate) fn read_token(env: Env<'_>) -> Result<Token, String> {
    env(TOKEN_VAR)
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
        .map(|value| Token::new(value, 0))
        .ok_or_else(|| {
            format!(
                "{TOKEN_VAR} holds no token: the runner requests one before a tool reaches GitHub"
            )
        })
}

/// A current-thread runtime for one tool run.
pub(crate) fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))
}

/// The reads a tracker tool needs, of `owner/name` on `api_base`, with fixed issue kinds,
/// trusted logins and bot login, which no tracker tool's reads use.
pub(crate) fn reads(api_base: &str, owner: &str, name: &str) -> Result<GitHubReads, String> {
    GitHubReads::new(
        api_base,
        owner,
        name,
        Kinds::issue_types([]),
        Vec::new(),
        Login(UNUSED_BOT.to_owned()),
    )
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repo_is_owner_slash_name() {
        assert_eq!(split_repo("acme/w"), Ok(("acme", "w")));
        for bad in ["acme", "/w", "acme/", "a/b/c"] {
            assert!(split_repo(bad).is_err(), "{bad}");
        }
    }
}
