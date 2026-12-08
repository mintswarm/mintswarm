//! The envoy's role config: the public identifiers of the sign-in App, at
//! `~/.config/mintswarm/envoy-app.json` or the file [`ENVOY_CONFIG_VAR`] names. It names no key
//! store, since the device flow the envoy starts signs nothing: its client id is all it needs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::config::valid_name;
use crate::identity::valid_slug;

/// The environment variable that names the envoy's configuration file in place of
/// [`EnvoyConfig::default_path`].
pub const ENVOY_CONFIG_VAR: &str = "MSW_ENVOY_CONFIG";

/// The envoy App's identifiers. Unknown fields, key fields among them, are ignored: the envoy has
/// no private key.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct EnvoyConfig {
    /// The App's numeric id.
    pub app_id: u64,
    /// The App's slug, for example `acme-envoy`.
    pub slug: String,
    /// The App's client id: the device flow's client id.
    pub client_id: String,
}

/// Why the envoy's configuration could not be used.
#[derive(Debug, thiserror::Error)]
pub enum EnvoyConfigError {
    /// The file could not be read.
    #[error("cannot read the envoy config {}: {source}", path.display())]
    Read {
        /// The configuration file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The file is not a valid envoy configuration.
    #[error("the envoy config {} is not valid: {source}", path.display())]
    Parse {
        /// The configuration file.
        path: PathBuf,
        /// The underlying error.
        source: serde_json::Error,
    },
    /// The slug holds a character other than a letter, a digit or `-`, or is empty.
    #[error("the envoy config {} has an unusable slug '{slug}'", path.display())]
    InvalidSlug {
        /// The configuration file.
        path: PathBuf,
        /// The slug.
        slug: String,
    },
    /// The client id does not match `[A-Za-z0-9][A-Za-z0-9._-]*`.
    #[error("the envoy config {} has an unusable client_id '{client_id}'", path.display())]
    InvalidClientId {
        /// The configuration file.
        path: PathBuf,
        /// The client id.
        client_id: String,
    },
}

impl EnvoyConfig {
    /// The envoy's configuration file below `home`: `home/.config/mintswarm/envoy-app.json`.
    pub fn default_path(home: &Path) -> PathBuf {
        home.join(".config")
            .join("mintswarm")
            .join("envoy-app.json")
    }

    /// The envoy's configuration file: the value of [`ENVOY_CONFIG_VAR`] when it is set and not
    /// empty, otherwise [`EnvoyConfig::default_path`] below `home`.
    pub fn config_path(lookup: impl Fn(&str) -> Option<OsString>, home: &Path) -> PathBuf {
        lookup(ENVOY_CONFIG_VAR)
            .filter(|value| !value.is_empty())
            .map_or_else(|| Self::default_path(home), PathBuf::from)
    }

    /// Reads and checks the configuration at `path`, refusing a slug outside letters, digits and
    /// `-` and a client id outside `[A-Za-z0-9][A-Za-z0-9._-]*`.
    pub fn load(path: &Path) -> Result<Self, EnvoyConfigError> {
        let text = std::fs::read(path).map_err(|source| EnvoyConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        let config: Self =
            serde_json::from_slice(&text).map_err(|source| EnvoyConfigError::Parse {
                path: path.to_owned(),
                source,
            })?;
        if !valid_slug(&config.slug) {
            return Err(EnvoyConfigError::InvalidSlug {
                path: path.to_owned(),
                slug: config.slug,
            });
        }
        if !valid_name(&config.client_id) {
            return Err(EnvoyConfigError::InvalidClientId {
                path: path.to_owned(),
                client_id: config.client_id,
            });
        }
        Ok(config)
    }

    /// Loads the configuration [`EnvoyConfig::config_path`] names, with `lookup` reading the
    /// environment and `home` the home directory.
    pub fn resolve(
        lookup: impl Fn(&str) -> Option<OsString>,
        home: &Path,
    ) -> Result<Self, EnvoyConfigError> {
        Self::load(&Self::config_path(lookup, home))
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{ENVOY_CONFIG_VAR, EnvoyConfig, EnvoyConfigError};

    /// An environment that holds only `MSW_ENVOY_CONFIG`, set to `value` when given.
    fn lookup(value: Option<&Path>) -> impl Fn(&str) -> Option<OsString> {
        let value = value.map(|path| path.as_os_str().to_owned());
        move |name| {
            if name == "MSW_ENVOY_CONFIG" {
                value.clone()
            } else {
                None
            }
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn config_text(app_id: u64, slug: &str, client_id: &str) -> String {
        serde_json::json!({"app_id": app_id, "slug": slug, "client_id": client_id}).to_string()
    }

    fn written(text: &str) -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("envoy-app.json");
        write(&path, text);
        (home, path)
    }

    #[test]
    fn the_variable_is_msw_envoy_config() {
        assert_eq!(ENVOY_CONFIG_VAR, "MSW_ENVOY_CONFIG");
    }

    #[test]
    fn default_path_is_below_home() {
        assert_eq!(
            EnvoyConfig::default_path(Path::new("/home/u")),
            Path::new("/home/u/.config/mintswarm/envoy-app.json")
        );
    }

    #[test]
    fn config_path_takes_the_variable() {
        let named = Path::new("/elsewhere/envoy.json");
        assert_eq!(
            EnvoyConfig::config_path(lookup(Some(named)), Path::new("/home/u")),
            named
        );
    }

    #[test]
    fn config_path_ignores_an_empty_variable() {
        assert_eq!(
            EnvoyConfig::config_path(lookup(Some(Path::new(""))), Path::new("/home/u")),
            Path::new("/home/u/.config/mintswarm/envoy-app.json")
        );
    }

    #[test]
    fn resolves_from_the_variable() {
        let home = tempfile::tempdir().unwrap();
        write(
            &EnvoyConfig::default_path(home.path()),
            &config_text(1, "default-envoy", "Iv23liDefault"),
        );
        let named = home.path().join("named").join("envoy.json");
        write(&named, &config_text(2, "named-envoy", "Iv23liNamed"));
        let config = EnvoyConfig::resolve(lookup(Some(&named)), home.path()).unwrap();
        assert_eq!(
            config,
            EnvoyConfig {
                app_id: 2,
                slug: String::from("named-envoy"),
                client_id: String::from("Iv23liNamed"),
            }
        );
    }

    #[test]
    fn resolves_from_the_default_path() {
        let home = tempfile::tempdir().unwrap();
        write(
            &EnvoyConfig::default_path(home.path()),
            &config_text(1, "default-envoy", "Iv23liDefault"),
        );
        let config = EnvoyConfig::resolve(lookup(None), home.path()).unwrap();
        assert_eq!(
            config,
            EnvoyConfig {
                app_id: 1,
                slug: String::from("default-envoy"),
                client_id: String::from("Iv23liDefault"),
            }
        );
    }

    #[test]
    fn refuses_a_malformed_slug() {
        for slug in ["acme/envoy", "a.b", "a_b", "a b", ""] {
            let (_home, path) = written(&config_text(1, slug, "Iv23liAbc"));
            match EnvoyConfig::load(&path) {
                Err(EnvoyConfigError::InvalidSlug { path: at, slug: s }) => {
                    assert_eq!(at, path, "{slug:?}");
                    assert_eq!(s, slug);
                }
                other => panic!("slug {slug:?} gave {other:?}"),
            }
        }
    }

    #[test]
    fn refuses_a_malformed_client_id() {
        for client_id in ["-lead", ".lead", "has space", "a/b", ""] {
            let (_home, path) = written(&config_text(1, "acme-envoy", client_id));
            match EnvoyConfig::load(&path) {
                Err(EnvoyConfigError::InvalidClientId { path: at, .. }) => {
                    assert_eq!(at, path, "{client_id:?}");
                }
                other => panic!("client id {client_id:?} gave {other:?}"),
            }
        }
    }

    #[test]
    fn ignores_key_fields() {
        let (_home, path) = written(
            r#"{"app_id": 3, "slug": "acme-envoy", "client_id": "Iv23liAbc",
                "keychain_service": "acme-envoy", "key_store": "file"}"#,
        );
        assert_eq!(
            EnvoyConfig::load(&path).unwrap(),
            EnvoyConfig {
                app_id: 3,
                slug: String::from("acme-envoy"),
                client_id: String::from("Iv23liAbc"),
            }
        );
    }

    #[test]
    fn refuses_a_missing_field() {
        let (_home, path) = written(r#"{"app_id": 1, "slug": "acme-envoy"}"#);
        assert!(matches!(
            EnvoyConfig::load(&path),
            Err(EnvoyConfigError::Parse { path: at, .. }) if at == path
        ));
    }

    #[test]
    fn load_reports_the_path() {
        let missing = Path::new("/nonexistent/mintswarm/envoy-app.json");
        let error = EnvoyConfig::load(missing).unwrap_err();
        assert!(matches!(&error, EnvoyConfigError::Read { path, .. } if path == missing));
        assert!(error.to_string().contains("/nonexistent/mintswarm"));
    }
}
