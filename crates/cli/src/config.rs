//! The CLI's own config file.
//!
//! The file is TOML, read from `--config PATH`, else
//! `$XDG_CONFIG_HOME/mintswarm/cli.toml`, else `$HOME/.config/mintswarm/cli.toml`. A default
//! path that does not exist reads as an empty config; a `--config` file that does not exist is
//! an error. Its keys are `address`, the plane's API listener as an `http` URI, and `project`,
//! the project commands use when `--project` is not given, and `timeout`, the whole seconds a
//! command may wait for the plane's answer, connect included: 30 by default, at least 1.
//! Unknown keys are refused.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use tonic::transport::Endpoint;

use crate::error::Error;

/// The API listener's default address, `serve --api-listen`'s default.
pub const DEFAULT_ADDRESS: &str = "http://127.0.0.1:8788";

/// The default call deadline, in seconds.
pub const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// The config file's path under the config directory.
const FILE: &str = "mintswarm/cli.toml";

/// The config file as written.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    address: Option<String>,
    project: Option<String>,
    timeout: Option<i64>,
}

/// The CLI's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The plane's API listener, an `http` URI.
    pub address: String,
    /// The project commands use when `--project` is not given.
    pub project: Option<String>,
    /// How long a command may wait for the plane's answer, connect included.
    pub timeout: Duration,
}

impl Config {
    /// Reads the config from `explicit`, or from the default path when `None`.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] when `explicit` does not exist, the file cannot be read or parsed,
    /// it holds an unknown key, its `address` is not an `http` URI, or its `timeout` is not a
    /// whole number of seconds of at least 1.
    pub fn load(explicit: Option<&Path>) -> Result<Self, Error> {
        let file = match explicit {
            Some(path) => read(path)?.ok_or_else(|| {
                Error::Config(format!("the config file {} does not exist", path.display()))
            })?,
            None => match config_dir().map(|dir| dir.join(FILE)) {
                Some(path) => read(&path)?.unwrap_or_default(),
                None => File::default(),
            },
        };
        let address = file.address.unwrap_or_else(|| DEFAULT_ADDRESS.to_owned());
        check_address(&address)?;
        let timeout = match file.timeout {
            None => DEFAULT_TIMEOUT_SECS,
            Some(secs) => u64::try_from(secs)
                .ok()
                .filter(|secs| *secs >= 1)
                .ok_or_else(|| {
                    Error::Config(format!(
                        "timeout {secs} is not a number of seconds of at least 1"
                    ))
                })?,
        };
        Ok(Self {
            address,
            project: file.project,
            timeout: Duration::from_secs(timeout),
        })
    }

    /// The plane's origin, which keys the session store: `http://`, the address's host in lower
    /// case and, when the address names one, `:` and its port as written, with no path and no
    /// trailing slash.
    pub fn origin(&self) -> String {
        // `load` has checked that the address parses as an `http` URI with a host.
        let uri = Endpoint::from_shared(self.address.clone())
            .map(|endpoint| endpoint.uri().clone())
            .unwrap_or_default();
        let host = uri.host().unwrap_or_default().to_ascii_lowercase();
        match uri.port() {
            Some(port) => format!("http://{host}:{}", port.as_str()),
            None => format!("http://{host}"),
        }
    }
}

/// The user's config directory, `$XDG_CONFIG_HOME`, else `$HOME/.config`, when either is set.
pub(crate) fn config_dir() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".config")))
}

/// Reads and parses the file at `path`, `None` when it does not exist.
fn read(path: &Path) -> Result<Option<File>, Error> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Error::Config(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    toml::from_str(&text)
        .map(Some)
        .map_err(|error| Error::Config(format!("{}: {error}", path.display())))
}

/// Refuses an `address` that is not a URI with the scheme `http` and a host.
fn check_address(address: &str) -> Result<(), Error> {
    let endpoint = Endpoint::from_shared(address.to_owned())
        .map_err(|error| Error::Config(format!("address {address:?} is not a URI: {error}")))?;
    let uri = endpoint.uri();
    if uri.scheme_str() != Some("http") || uri.host().is_none() {
        return Err(Error::Config(format!(
            "address {address:?} is not an http URI, such as {DEFAULT_ADDRESS}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_address_is_accepted() {
        assert!(check_address(DEFAULT_ADDRESS).is_ok());
    }

    #[test]
    fn other_addresses_are_refused() {
        for address in ["127.0.0.1:8788", "https://127.0.0.1:8788", "not a uri", ""] {
            assert!(
                matches!(check_address(address), Err(Error::Config(_))),
                "{address:?}"
            );
        }
    }

    #[test]
    fn unknown_key_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("cli.toml");
        std::fs::write(&path, "adress = \"http://127.0.0.1:1\"\n").expect("the file is written");
        assert!(matches!(Config::load(Some(&path)), Err(Error::Config(_))));
    }

    #[test]
    fn timeout_is_read() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("cli.toml");
        std::fs::write(&path, "timeout = 1\n").expect("the file is written");
        let config = Config::load(Some(&path)).expect("the config loads");
        assert_eq!(config.timeout, Duration::from_secs(1));
    }

    #[test]
    fn invalid_timeout_is_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("cli.toml");
        for timeout in ["0", "-1", "1.5", "\"30\""] {
            std::fs::write(&path, format!("timeout = {timeout}\n")).expect("the file is written");
            assert!(
                matches!(Config::load(Some(&path)), Err(Error::Config(_))),
                "{timeout}"
            );
        }
    }

    #[test]
    fn origin_is_scheme_host_and_port() {
        let origin = |address: &str| {
            Config {
                address: address.to_owned(),
                project: None,
                timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            }
            .origin()
        };
        assert_eq!(origin("http://127.0.0.1:8788/"), "http://127.0.0.1:8788");
        assert_eq!(
            origin("http://Plane.Example:80/x"),
            "http://plane.example:80"
        );
        assert_eq!(origin("http://plane.example"), "http://plane.example");
    }

    #[test]
    fn explicit_file_is_read() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("cli.toml");
        std::fs::write(
            &path,
            "address = \"http://127.0.0.1:1\"\nproject = \"widgets\"\n",
        )
        .expect("the file is written");
        let config = Config::load(Some(&path)).expect("the config loads");
        assert_eq!(
            config,
            Config {
                address: "http://127.0.0.1:1".to_owned(),
                project: Some("widgets".to_owned()),
                timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            }
        );
    }
}
