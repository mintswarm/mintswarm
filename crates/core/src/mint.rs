//! Minting an installation token as one of the factory's Apps, the bee or the keeper, narrowed to
//! one repository and the permissions asked for. The keeper's App config goes through
//! [`keeper_config`], which refuses the bee's file, slug, App id or client id, and a missing
//! config or one with no usable slug, before any key is read or request sent.

use std::ffi::OsString;

use mintswarm_github::{
    AppConfig, BotIdentity, Clock, KeyStoreEnv, KeyStoreError, Permissions, RetryPolicy, Token,
    TokenClient, TokenError, Tools,
};

use crate::app_keys::AppKeyError;
use crate::watch::{KeeperConfigError, keeper_config};

/// Which App a token is minted as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The runner's App.
    Bee,
    /// The control plane's App.
    Keeper,
}

/// Why no token was minted.
#[derive(Debug, thiserror::Error)]
pub enum MintError {
    /// The key store's environment is unusable.
    #[error(transparent)]
    KeyEnv(#[from] KeyStoreError),
    /// The keeper's App config is refused by [`keeper_config`].
    #[error(transparent)]
    Keeper(#[from] KeeperConfigError),
    /// The token could not be minted.
    #[error(transparent)]
    Token(#[from] TokenError),
    /// The App's key could not be read from its SecretStore entry, or its token client built
    /// from it ([`crate::app_keys`]).
    #[error(transparent)]
    AppKey(#[from] AppKeyError),
}

impl MintError {
    /// Whether the mint failed before any request reached GitHub: on the environment, the role's
    /// config or SecretStore entry, the permission set or a name, the key, the JWT or the HTTP
    /// client. A failure while
    /// reaching GitHub, or one GitHub answered, is not.
    pub fn before_request(&self) -> bool {
        match self {
            Self::KeyEnv(_) | Self::Keeper(_) | Self::AppKey(_) => true,
            Self::Token(error) => match error {
                TokenError::NoPermissions
                | TokenError::InvalidName { .. }
                | TokenError::OutsideLimit { .. }
                | TokenError::Config(_)
                | TokenError::KeyStore(_)
                | TokenError::Jwt(_)
                | TokenError::Client => true,
                TokenError::Exhausted(_)
                | TokenError::Status { .. }
                | TokenError::Response { .. } => false,
            },
        }
    }
}

/// Where a mint goes and how it reads the App's key.
#[derive(Clone, Debug)]
pub struct MintSource {
    /// GitHub's REST API, normally [`GITHUB_API`](mintswarm_github::GITHUB_API).
    pub api_base: String,
    /// How each request is retried.
    pub retry: RetryPolicy,
    /// The key-store backends.
    pub tools: Tools,
}

/// An installation token for `owner/repo` as `role`, with `permissions` only, from GitHub at
/// `source`. `lookup` reads the environment for the role's config path, and `key_env` is the key
/// store's environment, whose home directory the default config paths are below.
///
/// The bee's config is the one [`BotIdentity::config_path`] names. The keeper's is the one
/// [`keeper_config`] gives, through [`keeper_token_client`], refused before any key is read or
/// request sent; the config it checked is the one minted with.
pub async fn mint_token(
    role: Role,
    owner: &str,
    repo: &str,
    permissions: &Permissions,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<Token, MintError> {
    let client = match role {
        Role::Bee => bee_token_client(source, &lookup, key_env)?,
        Role::Keeper => keeper_token_client(source, &lookup, key_env)?.0,
    };
    Ok(client.token(owner, repo, permissions).await?)
}

/// The bee's token client, with the source's retry: the App whose config
/// [`BotIdentity::config_path`] names, with `lookup` reading the environment and `key_env`'s home
/// directory the default path is below, its key read from the key store at each mint. Every bee
/// mint goes through here.
pub fn bee_token_client(
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<TokenClient, MintError> {
    let env = key_env?;
    Ok(TokenClient::new(
        source.api_base.clone(),
        BotIdentity::config_path(&lookup, &env.home),
        source.tools.clone(),
        env,
        Clock::system(),
    )?
    .with_retry(source.retry))
}

/// The keeper's token client, with the source's retry, and the App config it was built from.
///
/// The config is the one [`keeper_config`] gives and checks, with `lookup` reading the
/// environment and `key_env`'s home directory the default paths are below; the client is built
/// from that same config, so its file is not read again, and no inherited token such as
/// `MSW_TOKEN` is ever read. Every keeper mint goes through here.
pub(crate) fn keeper_token_client(
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<(TokenClient, AppConfig), MintError> {
    let env = key_env?;
    let (_, config) = keeper_config(&lookup, &env.home)?;
    let client = TokenClient::with_app_config(
        source.api_base.clone(),
        config.clone(),
        source.tools.clone(),
        env,
        Clock::system(),
    )?
    .with_retry(source.retry);
    Ok((client, config))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;

    use mintswarm_github::{ConfigError, Exhausted, Failure, JwtError, KeyStoreError, TokenError};

    use mintswarm_domain::auth::SecretRef;
    use mintswarm_domain::project::AppRole;

    use super::MintError;
    use crate::app_keys::AppKeyError;
    use crate::watch::KeeperConfigError;

    #[test]
    fn before_request_holds_for_every_failure_before_github_is_reached() {
        let path = PathBuf::from("/nowhere/keeper-app.json");
        let before = [
            MintError::KeyEnv(KeyStoreError::NoHome),
            MintError::KeyEnv(KeyStoreError::InvalidTimeout),
            MintError::Keeper(KeeperConfigError::BeePath { path: path.clone() }),
            MintError::Keeper(KeeperConfigError::BeeSlug {
                path: path.clone(),
                slug: "acme-bee".to_owned(),
            }),
            MintError::Keeper(KeeperConfigError::Slug {
                path: path.clone(),
                slug: "bad slug!".to_owned(),
            }),
            MintError::Keeper(KeeperConfigError::BeeApp {
                path: path.clone(),
                what: "app id",
            }),
            MintError::Keeper(KeeperConfigError::Load {
                path: path.clone(),
                source: ConfigError::NoKeyStore,
            }),
            MintError::Token(TokenError::NoPermissions),
            MintError::Token(TokenError::InvalidName {
                what: "permission",
                value: "Contents".to_owned(),
            }),
            MintError::Token(TokenError::OutsideLimit {
                name: "administration".to_owned(),
            }),
            MintError::Token(TokenError::Config(ConfigError::Read {
                path: path.clone(),
                source: io::Error::from(io::ErrorKind::NotFound),
            })),
            MintError::Token(TokenError::KeyStore(KeyStoreError::NotFound(
                "the key".to_owned(),
            ))),
            MintError::Token(TokenError::Jwt(JwtError::Key)),
            MintError::Token(TokenError::Client),
            MintError::AppKey(AppKeyError::NoVersion {
                role: AppRole::Bee,
                entry: SecretRef("bee-private-key".to_owned()),
            }),
        ];
        for error in &before {
            assert!(error.before_request(), "{error:?}");
        }
    }

    #[test]
    fn before_request_fails_for_every_failure_reaching_or_answered_by_github() {
        let endpoint = || "POST /app/installations/1/access_tokens".to_owned();
        let after = [
            MintError::Token(TokenError::Exhausted(Exhausted {
                endpoint: endpoint(),
                attempts: 1,
                last: Failure::Connect,
            })),
            MintError::Token(TokenError::Status {
                endpoint: endpoint(),
                status: 422.try_into().expect("a status code"),
            }),
            MintError::Token(TokenError::Response {
                endpoint: endpoint(),
                what: "not an installation token",
            }),
        ];
        for error in &after {
            assert!(!error.before_request(), "{error:?}");
        }
    }
}
