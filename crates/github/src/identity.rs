//! The bee's bot identity: the login and noreply e-mail its commits are written as, resolved from
//! its role configuration alone. Resolving it reads no key store and needs no token.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use mintswarm_domain::tracker::Login;

use crate::config::{AppConfig, ConfigError};

/// The environment variable that names the bee's configuration file in place of
/// [`AppConfig::default_path`].
pub const BEE_CONFIG_VAR: &str = "MSW_APP_CONFIG";

/// The login and noreply e-mail of the bee's bot user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BotIdentity {
    /// The bot's login: `<slug>[bot]`.
    pub login: Login,
    /// The bot's noreply e-mail: `<bot_user_id>+<slug>[bot]@users.noreply.github.com`.
    pub email: String,
}

/// Why the bee's bot identity could not be resolved.
#[derive(Debug, thiserror::Error)]
pub enum BotIdentityError {
    /// The configuration could not be loaded.
    #[error("cannot use the App config {}", path.display())]
    Config {
        /// The configuration file.
        path: PathBuf,
        /// Why.
        #[source]
        source: ConfigError,
    },
    /// The slug holds a character other than a letter, a digit or `-`, or is empty.
    #[error("the App config {} has an unusable slug '{slug}'", path.display())]
    InvalidSlug {
        /// The configuration file.
        path: PathBuf,
        /// The slug.
        slug: String,
    },
    /// The configuration records no `bot_user_id`, so the noreply e-mail cannot be derived.
    #[error("the App config {} has no bot_user_id", path.display())]
    NoBotUserId {
        /// The configuration file.
        path: PathBuf,
    },
}

impl BotIdentity {
    /// The bee's configuration file: the value of [`BEE_CONFIG_VAR`] when it is set and not
    /// empty, otherwise [`AppConfig::default_path`] below `home`.
    pub fn config_path(lookup: impl Fn(&str) -> Option<OsString>, home: &Path) -> PathBuf {
        lookup(BEE_CONFIG_VAR)
            .filter(|value| !value.is_empty())
            .map_or_else(|| AppConfig::default_path(home), PathBuf::from)
    }

    /// The identity `config`, loaded from `path`, gives, refusing a slug outside letters, digits
    /// and `-` and a configuration without a `bot_user_id`.
    pub fn from_config(path: &Path, config: &AppConfig) -> Result<Self, BotIdentityError> {
        if !valid_slug(&config.slug) {
            return Err(BotIdentityError::InvalidSlug {
                path: path.to_owned(),
                slug: config.slug.clone(),
            });
        }
        let email = config
            .noreply_email()
            .ok_or_else(|| BotIdentityError::NoBotUserId {
                path: path.to_owned(),
            })?;
        Ok(Self {
            login: config.bot_login(),
            email,
        })
    }

    /// Resolves the bee's identity from the configuration [`BotIdentity::config_path`] names,
    /// with `lookup` reading the environment and `home` the home directory.
    pub fn resolve(
        lookup: impl Fn(&str) -> Option<OsString>,
        home: &Path,
    ) -> Result<Self, BotIdentityError> {
        let path = Self::config_path(lookup, home);
        let config = match AppConfig::load(&path) {
            Ok(config) => config,
            Err(source) => return Err(BotIdentityError::Config { path, source }),
        };
        Self::from_config(&path, &config)
    }
}

/// Whether `slug` is non-empty and holds only ASCII letters, digits and `-`: the rule an App's
/// slug must meet before its bot login, `<slug>[bot]`, is used.
pub fn valid_slug(slug: &str) -> bool {
    !slug.is_empty() && slug.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

#[cfg(test)]
mod tests {
    use super::valid_slug;

    #[test]
    fn slug_rule() {
        for good in ["acme-bee", "A1", "-lead"] {
            assert!(valid_slug(good), "{good}");
        }
        for bad in ["", "a.b", "a_b", "a b", "a/b", "é", "a\n"] {
            assert!(!valid_slug(bad), "{bad:?}");
        }
    }
}
