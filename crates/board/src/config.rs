//! The board's configuration, read from the environment only.
//!
//! [`Config::from_vars`] reads seven variables: `BOARD_REPO` (`owner/name`), `BOARD_APP_ID`,
//! `BOARD_APP_KEY` (the App's PEM private key as the value), the optional
//! `BOARD_WEBHOOK_SECRET`, `BOARD_LISTEN` (default [`DEFAULT_LISTEN`]), `BOARD_POLL_SECS`
//! (default [`DEFAULT_POLL_SECS`]) and `BOARD_FULL_SECS` (default [`DEFAULT_FULL_SECS`]). An error names the variable and never quotes its value, and
//! the key and the secret are held so that `Config`'s `Debug` output is redacted.

use std::ffi::OsString;
use std::net::SocketAddr;

use mintswarm_github::{SecretBytes, WebhookSecret};

/// The address the board listens on without `BOARD_LISTEN`.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8080";

/// The seconds between polls without `BOARD_POLL_SECS`.
pub const DEFAULT_POLL_SECS: u64 = 60;

/// The seconds between full re-reads without `BOARD_FULL_SECS`: one hour.
pub const DEFAULT_FULL_SECS: u64 = 3_600;

/// The longest poll or full re-read interval accepted: one day.
pub const MAX_POLL_SECS: u64 = 86_400;

/// The board's configuration.
#[derive(Clone, Debug)]
pub struct Config {
    /// The repository's owner.
    pub owner: String,
    /// The repository's name.
    pub repo: String,
    /// The GitHub App's id, the issuer of its JWTs.
    pub app_id: u64,
    /// The App's PEM private key.
    pub app_key: SecretBytes,
    /// The webhook secret; without it the webhook route is not mounted.
    pub webhook_secret: Option<WebhookSecret>,
    /// The address to listen on.
    pub listen: SocketAddr,
    /// The seconds between polls, from 1 to [`MAX_POLL_SECS`]. A poll lists the issues and pull
    /// requests and reads again only those whose `updated_at` changed.
    pub poll_secs: u64,
    /// The seconds between full re-reads of every item, from 1 to [`MAX_POLL_SECS`]. The
    /// served board is updated in place as the re-read goes, never emptied.
    pub full_secs: u64,
}

/// Why the configuration was refused. It names the variable, never its value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// A required variable is not set.
    #[error("{name} is not set")]
    Missing {
        /// The variable.
        name: &'static str,
    },
    /// A variable's value is not valid.
    #[error("{name} is not valid: it must be {rule}")]
    Invalid {
        /// The variable.
        name: &'static str,
        /// What the value must be.
        rule: &'static str,
    },
}

impl Config {
    /// The configuration from `vars`, such as [`std::env::vars_os`]; variables other than the
    /// six `BOARD_*` ones are ignored.
    pub fn from_vars(
        vars: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<Self, ConfigError> {
        let mut repo = None;
        let mut app_id = None;
        let mut app_key = None;
        let mut secret = None;
        let mut listen = None;
        let mut poll = None;
        let mut full = None;
        for (name, value) in vars {
            let slot = match name.to_str() {
                Some("BOARD_REPO") => &mut repo,
                Some("BOARD_APP_ID") => &mut app_id,
                Some("BOARD_APP_KEY") => &mut app_key,
                Some("BOARD_WEBHOOK_SECRET") => &mut secret,
                Some("BOARD_LISTEN") => &mut listen,
                Some("BOARD_POLL_SECS") => &mut poll,
                Some("BOARD_FULL_SECS") => &mut full,
                _ => continue,
            };
            *slot = Some(value);
        }

        let (owner, repo) = repository(text("BOARD_REPO", required("BOARD_REPO", repo)?)?)?;
        let app_id = text("BOARD_APP_ID", required("BOARD_APP_ID", app_id)?)?
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or(ConfigError::Invalid {
                name: "BOARD_APP_ID",
                rule: "an integer above 0",
            })?;
        let app_key = required("BOARD_APP_KEY", app_key)?.into_encoded_bytes();
        if app_key.is_empty() {
            return Err(ConfigError::Invalid {
                name: "BOARD_APP_KEY",
                rule: "a PEM private key, not empty",
            });
        }
        let webhook_secret = match secret {
            None => None,
            Some(value) => Some(WebhookSecret::new(value.into_encoded_bytes()).ok_or(
                ConfigError::Invalid {
                    name: "BOARD_WEBHOOK_SECRET",
                    rule: "a secret, not empty",
                },
            )?),
        };
        let listen = match listen {
            None => DEFAULT_LISTEN.to_owned(),
            Some(value) => text("BOARD_LISTEN", value)?,
        }
        .parse::<SocketAddr>()
        .map_err(|_| ConfigError::Invalid {
            name: "BOARD_LISTEN",
            rule: "a socket address such as 127.0.0.1:8080",
        })?;
        let poll_secs = seconds("BOARD_POLL_SECS", poll, DEFAULT_POLL_SECS)?;
        let full_secs = seconds("BOARD_FULL_SECS", full, DEFAULT_FULL_SECS)?;
        Ok(Self {
            owner,
            repo,
            app_id,
            app_key: SecretBytes::new(app_key),
            webhook_secret,
            listen,
            poll_secs,
            full_secs,
        })
    }

    /// The repository as `owner/name`.
    pub fn repository(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// The interval `name` gives, from 1 to [`MAX_POLL_SECS`] seconds, or `default` without it.
fn seconds(name: &'static str, value: Option<OsString>, default: u64) -> Result<u64, ConfigError> {
    match value {
        None => Ok(default),
        Some(value) => text(name, value)?
            .parse::<u64>()
            .ok()
            .filter(|secs| (1..=MAX_POLL_SECS).contains(secs))
            .ok_or(ConfigError::Invalid {
                name,
                rule: "an integer from 1 to 86400",
            }),
    }
}

fn required(name: &'static str, value: Option<OsString>) -> Result<OsString, ConfigError> {
    value.ok_or(ConfigError::Missing { name })
}

/// The value as UTF-8 text.
fn text(name: &'static str, value: OsString) -> Result<String, ConfigError> {
    value.into_string().map_err(|_| ConfigError::Invalid {
        name,
        rule: "UTF-8 text",
    })
}

/// `owner/name`, each part one or more of `[A-Za-z0-9._-]`.
fn repository(value: String) -> Result<(String, String), ConfigError> {
    let part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    };
    match value.split_once('/') {
        Some((owner, name)) if part(owner) && part(name) => Ok((owner.to_owned(), name.to_owned())),
        _ => Err(ConfigError::Invalid {
            name: "BOARD_REPO",
            rule: "owner/name, each of letters, digits, '.', '_' and '-'",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKER: &str = "MARKER-s3cr3t-board";

    fn vars(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
            .collect()
    }

    fn base() -> Vec<(&'static str, &'static str)> {
        vec![
            ("BOARD_REPO", "octo/board"),
            ("BOARD_APP_ID", "42"),
            ("BOARD_APP_KEY", "-----BEGIN PRIVATE KEY-----"),
        ]
    }

    fn with(extra: &[(&'static str, &'static str)]) -> Result<Config, ConfigError> {
        let mut pairs = base();
        for (name, value) in extra {
            pairs.retain(|(n, _)| n != name);
            pairs.push((name, value));
        }
        Config::from_vars(vars(&pairs))
    }

    fn invalid(name: &'static str, value: &'static str) -> Option<&'static str> {
        match with(&[(name, value)]) {
            Err(ConfigError::Invalid { name, .. }) => Some(name),
            _ => None,
        }
    }

    #[test]
    fn applies_the_defaults() {
        let config = with(&[]).unwrap();
        assert_eq!(config.owner, "octo");
        assert_eq!(config.repo, "board");
        assert_eq!(config.repository(), "octo/board");
        assert_eq!(config.app_id, 42);
        assert_eq!(config.listen, "127.0.0.1:8080".parse().unwrap());
        assert_eq!(config.poll_secs, 60);
        assert_eq!(config.full_secs, 3_600);
        assert!(config.webhook_secret.is_none());
    }

    #[test]
    fn reads_the_optional_variables() {
        let config = with(&[
            ("BOARD_LISTEN", "0.0.0.0:9000"),
            ("BOARD_POLL_SECS", "86400"),
            ("BOARD_FULL_SECS", "600"),
            ("BOARD_WEBHOOK_SECRET", "s"),
            ("OTHER", "ignored"),
        ])
        .unwrap();
        assert_eq!(config.listen, "0.0.0.0:9000".parse().unwrap());
        assert_eq!(config.poll_secs, 86_400);
        assert_eq!(config.full_secs, 600);
        assert!(config.webhook_secret.is_some());
    }

    #[test]
    fn refuses_an_invalid_full_interval() {
        for value in ["0", "86401", "hourly"] {
            assert_eq!(
                with(&[("BOARD_FULL_SECS", value)]).unwrap_err(),
                ConfigError::Invalid {
                    name: "BOARD_FULL_SECS",
                    rule: "an integer from 1 to 86400",
                }
            );
        }
    }

    #[test]
    fn refuses_missing_required_variables() {
        for name in ["BOARD_REPO", "BOARD_APP_ID", "BOARD_APP_KEY"] {
            let mut pairs = base();
            pairs.retain(|(n, _)| *n != name);
            assert_eq!(
                Config::from_vars(vars(&pairs)).unwrap_err(),
                ConfigError::Missing { name }
            );
        }
    }

    #[test]
    fn refuses_invalid_values() {
        for value in [
            "octo",
            "octo/",
            "/board",
            "octo/bo/ard",
            "octo/bo ard",
            "oc!to/board",
        ] {
            assert_eq!(invalid("BOARD_REPO", value), Some("BOARD_REPO"), "{value}");
        }
        for value in ["0", "-1", "x", ""] {
            assert_eq!(
                invalid("BOARD_APP_ID", value),
                Some("BOARD_APP_ID"),
                "{value}"
            );
        }
        assert_eq!(invalid("BOARD_APP_KEY", ""), Some("BOARD_APP_KEY"));
        assert_eq!(
            invalid("BOARD_WEBHOOK_SECRET", ""),
            Some("BOARD_WEBHOOK_SECRET")
        );
        for value in ["localhost", "127.0.0.1", "8080", ""] {
            assert_eq!(
                invalid("BOARD_LISTEN", value),
                Some("BOARD_LISTEN"),
                "{value}"
            );
        }
        for value in ["0", "86401", "x", "-5", ""] {
            assert_eq!(
                invalid("BOARD_POLL_SECS", value),
                Some("BOARD_POLL_SECS"),
                "{value}"
            );
        }
    }

    #[test]
    fn an_error_never_quotes_the_value() {
        let error = with(&[("BOARD_POLL_SECS", MARKER)]).unwrap_err();
        assert!(!error.to_string().contains(MARKER));
        let error = with(&[("BOARD_REPO", MARKER)]).unwrap_err();
        assert!(!error.to_string().contains(MARKER));
    }

    #[test]
    fn debug_output_is_redacted() {
        let config = with(&[("BOARD_APP_KEY", MARKER), ("BOARD_WEBHOOK_SECRET", MARKER)]).unwrap();
        let debug = format!("{config:?}");
        assert!(!debug.contains(MARKER), "{debug}");
        assert!(debug.contains("redacted"), "{debug}");
    }
}
