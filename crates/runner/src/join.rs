//! `mintswarm-runner join <connection string>` (design §9.1): the runner joins a plane once.
//!
//! [`ConnectionString::decode`] reads `msw1_` followed by the unpadded base64url of a JSON object
//! of the plane's `url`, a registration `token` and, optionally, `ca_fingerprint`, the SHA-256 of
//! the plane's CA certificate's DER bytes in 64 hexadecimal digits. [`join`] then:
//!
//! 1. checks that the runner directory can be claimed, changing nothing
//!    ([`runner_dir::check_claim`]);
//! 2. connects with [`plane_channel::connect`], pinning the CA when a fingerprint was given and
//!    trusting the web roots otherwise, so a chain without the pinned CA fails before any RPC;
//! 3. generates the runner's Ed25519 key;
//! 4. calls `Register` with the registration token, the public key, the machine's facts and the
//!    code stores the directory holds ([`held_code_stores`]), which a claimable directory never
//!    holds, so none ([`register`]);
//! 5. only once `Register` succeeded, claims the directory and writes `key.ed25519`, `ca.pem`
//!    when a CA was pinned, and `runner.yaml` ([`runner_dir::claim_joined`]).
//!
//! The registration token is never written, and no error prints it.

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use mintswarm_proto::check::Receive;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::{
    REPOSITORY_MISMATCH, RegisterRequest, RegisterResponse, UPGRADE_REQUIRED,
};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use tonic::Code;
use tonic::transport::Channel;
use tonic_types::StatusExt as _;

use crate::exec::git::{HeldCodeStore, held_code_stores, unknown_git_probe};
use crate::plane_channel::{self, ChannelError, Fingerprint, Trust};
use crate::runner_dir::{self, Joined, RunnerDirError};

/// The prefix of a connection string of this format.
pub const PREFIX: &str = "msw1_";

/// The protocol minor version `join` registers with (design §10).
pub const PROTOCOL_MINOR: u32 = 0;

/// The longest `join` waits for the plane's answer to `Register`.
pub const REGISTER_TIMEOUT: Duration = Duration::from_secs(60);

/// A decoded connection string. Its `Debug` never shows the token.
#[derive(Clone)]
pub struct ConnectionString {
    url: String,
    token: String,
    ca_fingerprint: Option<Fingerprint>,
}

impl std::fmt::Debug for ConnectionString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionString")
            .field("url", &self.url)
            .field("token", &"<redacted>")
            .field("ca_fingerprint", &self.ca_fingerprint)
            .finish()
    }
}

/// Why a connection string could not be read. No variant holds the token.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    /// It does not start with [`PREFIX`].
    #[error("the connection string does not start with {PREFIX}")]
    Prefix,
    /// What follows the prefix is not unpadded base64url.
    #[error("the connection string is not {PREFIX} followed by unpadded base64url")]
    Base64,
    /// The payload is not a JSON object.
    #[error("the connection string does not hold a JSON object")]
    Json,
    /// The payload has a key the format does not know.
    #[error("the connection string holds an unknown key {0}")]
    UnknownKey(String),
    /// A key the format needs is missing, or is not a non-empty string.
    #[error("the connection string's {0} is missing or not a non-empty string")]
    Missing(&'static str),
    /// The `url` is not an `http://` or `https://` URL with a host.
    #[error("the connection string's url is not an http:// or https:// URL with a host")]
    Url,
    /// The `ca_fingerprint` is not 64 hexadecimal digits.
    #[error("the connection string's ca_fingerprint is not 64 hexadecimal digits")]
    Fingerprint,
}

impl ConnectionString {
    /// Decode `text`, a connection string.
    pub fn decode(text: &str) -> Result<ConnectionString, DecodeError> {
        let encoded = text.strip_prefix(PREFIX).ok_or(DecodeError::Prefix)?;
        let payload = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| DecodeError::Base64)?;
        let value: serde_json::Value =
            serde_json::from_slice(&payload).map_err(|_| DecodeError::Json)?;
        let object = value.as_object().ok_or(DecodeError::Json)?;
        if let Some(key) = object
            .keys()
            .find(|key| !["url", "token", "ca_fingerprint"].contains(&key.as_str()))
        {
            return Err(DecodeError::UnknownKey(key.clone()));
        }
        let text = |key: &'static str| {
            object
                .get(key)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or(DecodeError::Missing(key))
        };
        let url = text("url")?;
        if !is_plane_url(url) {
            return Err(DecodeError::Url);
        }
        let token = text("token")?;
        let ca_fingerprint = match object.get("ca_fingerprint") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .and_then(Fingerprint::parse)
                    .ok_or(DecodeError::Fingerprint)?,
            ),
        };
        Ok(ConnectionString {
            url: url.to_owned(),
            token: token.to_owned(),
            ca_fingerprint,
        })
    }

    /// The plane's URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The fingerprint of the plane's CA, when the connection string gives one.
    pub fn ca_fingerprint(&self) -> Option<Fingerprint> {
        self.ca_fingerprint
    }
}

/// Whether `url` is an `http://` or `https://` URL with a host.
fn is_plane_url(url: &str) -> bool {
    url.parse::<tonic::codegen::http::Uri>().is_ok_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.host().is_some_and(|host| !host.is_empty())
    })
}

/// Why `join` failed. No variant holds the token.
#[derive(Debug, thiserror::Error)]
pub enum JoinError {
    /// The runner directory cannot be claimed, or its files cannot be written.
    #[error(transparent)]
    RunnerDir(#[from] RunnerDirError),
    /// The channel to the plane could not be made.
    #[error(transparent)]
    Channel(#[from] ChannelError),
    /// The key could not be generated.
    #[error("cannot generate the runner's Ed25519 key")]
    Key,
    /// `Register` answered `UNAUTHENTICATED`.
    #[error(
        "the plane refused the registration token: it is unknown, expired, used up or revoked; \
         ask for a new connection string"
    )]
    TokenRefused,
    /// `Register` answered `FAILED_PRECONDITION` with [`REPOSITORY_MISMATCH`].
    #[error(
        "the plane refused the registration: a repository this runner holds is not one of the \
         project's ({0})"
    )]
    RepositoryMismatch(String),
    /// `Register` answered `FAILED_PRECONDITION` with [`UPGRADE_REQUIRED`].
    #[error(
        "the plane refused the registration: it needs a newer mintswarm-runner than {version} ({0})",
        version = env!("CARGO_PKG_VERSION")
    )]
    UpgradeRequired(String),
    /// `Register` answered another status.
    #[error("the plane refused the registration with {code:?}: {message}")]
    Refused {
        /// The status code.
        code: Code,
        /// The status message.
        message: String,
    },
    /// `Register`'s answer fails its receive check.
    #[error("the plane's answer to Register is malformed: {0}")]
    Malformed(String),
    /// The plane did not answer `Register` within the deadline.
    #[error("the plane did not answer Register within {} s", .0.as_secs_f64())]
    Timeout(Duration),
}

/// Call `Register` on `channel` with `request`, within [`REGISTER_TIMEOUT`]; see
/// [`register_within`].
pub async fn register(
    channel: Channel,
    request: RegisterRequest,
) -> Result<RegisterResponse, JoinError> {
    register_within(channel, request, REGISTER_TIMEOUT).await
}

/// Call `Register` on `channel` with `request`, mapping a refusal to its [`JoinError`]: by its
/// code, and for `FAILED_PRECONDITION` by its `google.rpc.ErrorInfo` reason, never its domain.
/// A plane that has not answered within `deadline` fails with [`JoinError::Timeout`]. The answer
/// is receive-checked.
pub async fn register_within(
    channel: Channel,
    request: RegisterRequest,
    deadline: Duration,
) -> Result<RegisterResponse, JoinError> {
    let mut client = RunnerServiceClient::new(channel);
    let answer = tokio::time::timeout(deadline, client.register(request))
        .await
        .map_err(|_| JoinError::Timeout(deadline))?;
    let status = match answer {
        Ok(response) => {
            return response
                .into_inner()
                .receive()
                .map_err(|error| JoinError::Malformed(error.to_string()));
        }
        Err(status) => status,
    };
    let message = status.message().to_owned();
    let reason = status
        .get_details_error_info()
        .map(|info| info.reason)
        .unwrap_or_default();
    Err(match (status.code(), reason.as_str()) {
        (Code::Unauthenticated, _) => JoinError::TokenRefused,
        (Code::FailedPrecondition, REPOSITORY_MISMATCH) => JoinError::RepositoryMismatch(message),
        (Code::FailedPrecondition, UPGRADE_REQUIRED) => JoinError::UpgradeRequired(message),
        (code, _) => JoinError::Refused { code, message },
    })
}

/// Join the plane `connection` names from the runner directory `dir`, in the order the module
/// docs give, and return the runner id the plane answered.
pub async fn join(dir: &Path, connection: &ConnectionString) -> Result<String, JoinError> {
    runner_dir::check_claim(dir)?;
    let trust = match connection.ca_fingerprint {
        Some(fingerprint) => Trust::Pinned(fingerprint),
        None => Trust::WebRoots,
    };
    let connected = plane_channel::connect(&connection.url, trust).await?;

    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(|_| JoinError::Key)?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| JoinError::Key)?;
    let request = RegisterRequest {
        registration_token: Some(Secret {
            value: connection.token.clone(),
        }),
        public_key: pair.public_key().as_ref().to_vec(),
        repositories: held_code_stores(dir, &unknown_git_probe(), &mut std::io::stderr())
            .iter()
            .map(HeldCodeStore::register_repository)
            .collect(),
        host: rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        tags: Vec::new(),
        account: String::new(),
        workers_total: 1,
        runner_version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol_minor: PROTOCOL_MINOR,
    };
    let response = register(connected.channel, request).await?;

    let key_pem = pem("PRIVATE KEY", pkcs8.as_ref());
    let ca_pem = connected
        .pinned_ca
        .as_deref()
        .map(|der| pem("CERTIFICATE", der));
    runner_dir::claim_joined(
        dir,
        &Joined {
            key_pem: &key_pem,
            ca_pem: ca_pem.as_deref(),
            plane_address: &connection.url,
            runner_id: &response.runner_id,
            audience: &response.audience,
        },
    )?;
    Ok(response.runner_id)
}

/// `der` in PEM under `label`: standard base64 in lines of 64 characters, each ending in a
/// newline.
fn pem(label: &str, der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut text = format!("-----BEGIN {label}-----\n");
    for line in encoded.as_bytes().chunks(64) {
        // Base64 is ASCII, so every chunk is UTF-8.
        text.push_str(&String::from_utf8_lossy(line));
        text.push('\n');
    }
    text.push_str(&format!("-----END {label}-----\n"));
    text
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};

    use super::{ConnectionString, DecodeError, pem};

    const TOKEN: &str = "a-secret-registration-token";

    /// Whether an error is the one a case expects.
    type Expected = fn(&DecodeError) -> bool;

    fn encoded(json: &str) -> String {
        format!("msw1_{}", URL_SAFE_NO_PAD.encode(json))
    }

    #[test]
    fn decodes_the_url_the_token_and_the_fingerprint() {
        let fingerprint = "ab".repeat(32);
        let text = encoded(&format!(
            r#"{{"url":"https://plane.example.com","token":"{TOKEN}","ca_fingerprint":"{fingerprint}"}}"#
        ));
        let decoded = ConnectionString::decode(&text).expect("decodes");
        assert_eq!(decoded.url(), "https://plane.example.com");
        assert_eq!(decoded.token, TOKEN);
        assert_eq!(
            decoded.ca_fingerprint().map(|f| f.to_string()),
            Some(fingerprint)
        );
        assert!(!format!("{decoded:?}").contains(TOKEN));
    }

    #[test]
    fn decodes_without_a_fingerprint() {
        let text = encoded(&format!(
            r#"{{"url":"http://127.0.0.1:9","token":"{TOKEN}"}}"#
        ));
        let decoded = ConnectionString::decode(&text).expect("decodes");
        assert_eq!(decoded.ca_fingerprint(), None);
    }

    #[test]
    fn refuses_malformed_connection_strings_without_printing_the_token() {
        let good = format!(r#"{{"url":"https://p.example","token":"{TOKEN}"}}"#);
        // A payload whose padded base64url ends in `=`.
        let mut padded = good.clone();
        while padded.len() % 3 == 0 {
            padded.push(' ');
        }
        let cases: Vec<(String, Expected)> = vec![
            (format!("msw2_{}", URL_SAFE_NO_PAD.encode(&good)), |e| {
                matches!(e, DecodeError::Prefix)
            }),
            (format!("msw1_{}", URL_SAFE.encode(&padded)), |e| {
                matches!(e, DecodeError::Base64)
            }),
            ("msw1_!!".to_owned(), |e| matches!(e, DecodeError::Base64)),
            (encoded(&format!("[\"{TOKEN}\"]")), |e| {
                matches!(e, DecodeError::Json)
            }),
            (encoded(&format!("{{\"token\":\"{TOKEN}\"")), |e| {
                matches!(e, DecodeError::Json)
            }),
            (
                encoded(&format!(
                    r#"{{"url":"https://p.example","token":"{TOKEN}","extra":1}}"#
                )),
                |e| matches!(e, DecodeError::UnknownKey(_)),
            ),
            (encoded(&format!(r#"{{"token":"{TOKEN}"}}"#)), |e| {
                matches!(e, DecodeError::Missing("url"))
            }),
            (encoded(r#"{"url":"https://p.example","token":""}"#), |e| {
                matches!(e, DecodeError::Missing("token"))
            }),
            (
                encoded(&format!(r#"{{"url":"ftp://p.example","token":"{TOKEN}"}}"#)),
                |e| matches!(e, DecodeError::Url),
            ),
            (
                encoded(&format!(r#"{{"url":"https://","token":"{TOKEN}"}}"#)),
                |e| matches!(e, DecodeError::Url),
            ),
            (
                encoded(&format!(
                    r#"{{"url":"https://p.example","token":"{TOKEN}","ca_fingerprint":"abc"}}"#
                )),
                |e| matches!(e, DecodeError::Fingerprint),
            ),
            (
                encoded(&format!(
                    r#"{{"url":"https://p.example","token":"{TOKEN}","ca_fingerprint":7}}"#
                )),
                |e| matches!(e, DecodeError::Fingerprint),
            ),
        ];
        for (text, expected) in cases {
            let error = ConnectionString::decode(&text).expect_err(&text);
            assert!(expected(&error), "{text}: {error:?}");
            assert!(!error.to_string().contains(TOKEN), "{error}");
            assert!(!format!("{error:?}").contains(TOKEN), "{error:?}");
        }
    }

    #[test]
    fn pem_wraps_base64_at_64_characters() {
        let text = pem("CERTIFICATE", &[0; 60]);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "-----BEGIN CERTIFICATE-----");
        assert_eq!(lines[1].len(), 64);
        assert_eq!(lines[2].len(), 16);
        assert_eq!(lines[3], "-----END CERTIFICATE-----");
        assert!(text.ends_with("-----\n"));
    }
}
