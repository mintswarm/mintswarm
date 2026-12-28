//! The helpers the tracker tools share: the token from [`TOKEN_VAR`], the `OWNER/NAME` split,
//! the runtime of one tool run and the reads a tracker tool needs, whether it writes or only
//! reads, and the keeper's and the bee's logins from their App configs. [`super::artefact`],
//! [`super::pr`], [`super::field`], [`super::glossary`], [`super::ancestor_decisions`],
//! [`super::intake_trust`], [`super::corpus`] and [`super::issue`] use them.

use std::path::{Path, PathBuf};

use mintswarm_domain::tracker::Login;
use mintswarm_github::{AppConfig, GitHubReads, Kinds, Token};
use mintswarm_rules::py::repr_str;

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

/// The `role`'s bot login, `<slug>[bot]`, from its App config at `$variable` when set and
/// non-empty, else at `under_home` of `$HOME`; [`super::ancestor_decisions`], `tool corpus
/// sync` and [`super::intake_trust`] read the keeper's and the bee's this way.
pub(crate) fn app_login(
    env: Env<'_>,
    role: &str,
    variable: &str,
    under_home: fn(&Path) -> PathBuf,
) -> Result<String, String> {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    let path = match (set(variable), set("HOME")) {
        (Some(path), _) => PathBuf::from(path),
        (None, Some(home)) => under_home(Path::new(&home)),
        (None, None) => {
            return Err(format!(
                "cannot find the {role}'s config: neither {variable} nor HOME is set"
            ));
        }
    };
    let config = AppConfig::load(&path)
        .map_err(|error| format!("the {role}'s config: {error} (see README.md, Roles)"))?;
    let usable = !config.slug.is_empty()
        && config
            .slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    if !usable {
        return Err(format!(
            "the {role}'s config {} has no usable slug ({}; see README.md, Roles)",
            path.display(),
            repr_str(&config.slug)
        ));
    }
    Ok(config.bot_login().0)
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
