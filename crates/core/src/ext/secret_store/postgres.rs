//! [`PgSecretStore`], the [`SecretStore`] in the `secret_versions` table.
//!
//! - **Key.** [`PgSecretStore::open`] takes the key from the `secret_store` settings: the text
//!   `MINTSWARM_SECRET_STORE_KEY` gives, or the `secret_store.key` entry read from its key
//!   store. The text, surrounding whitespace trimmed, is the standard base64 of exactly
//!   [`KEY_LEN`] bytes. A key that cannot be read or decoded is an [`OpenError`], which names
//!   where the key came from and never shows it.
//! - **Encryption.** Each version is encrypted with XChaCha20-Poly1305 under the key, with a
//!   random 24-byte nonce, and with the entry's name, a 0 byte and the version's 16 bytes as
//!   associated data, so a row copied under another name or version does not decrypt.
//! - **Versions.** A version is a UUIDv7 minted when it is written; a read gives the greatest,
//!   and a delete removes every version of the entry.
//! - **Statements.** Each runs in the caller's [`PgTx`], under its answer limit.
//!
//! Neither the store's `Debug` output nor any error shows the key or a value.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use mintswarm_config::{KeySource, SECRET_STORE_KEY_ENV, SecretStoreSettings};
use mintswarm_domain::auth::SecretRef;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, SecretBytes, Tools, read_key};
use ring::rand::{SecureRandom as _, SystemRandom};
use uuid::Uuid;

use super::{SecretEntry, SecretStore, SecretVersion};
use crate::ext::{PgTx, PgTxError};
use crate::limited::{SessionFailure, StatementError};

/// The length of the store's key, in bytes.
pub const KEY_LEN: usize = 32;

/// The length of a version's nonce, in bytes.
const NONCE_LEN: usize = 24;

/// Where a key read from the settings' entry comes from, as errors name it.
const ENTRY_ORIGIN: &str = "secret_store.key";

/// Adds version `$2` of entry `$1`, encrypted as `$4` with nonce `$3`.
const WRITE: &str = "INSERT INTO mintswarm.secret_versions (name, version, nonce, ciphertext) \
     VALUES ($1::text, $2::uuid, $3::bytea, $4::bytea)";

/// The newest version of entry `$1`: its version, nonce and ciphertext.
const READ: &str = "SELECT version, nonce, ciphertext FROM mintswarm.secret_versions \
     WHERE name = $1::text ORDER BY version DESC LIMIT 1";

/// Deletes every version of entry `$1`.
const DELETE: &str = "DELETE FROM mintswarm.secret_versions WHERE name = $1::text";

/// Why the store could not be opened. No case shows the key.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    /// The environment the key store is read in cannot be read, for a `secret_store.key` entry.
    #[error("the environment to read secret_store.key in cannot be read")]
    KeyEnv(#[source] KeyStoreError),
    /// The `secret_store.key` entry cannot be read from its key store.
    #[error("secret_store.key cannot be read")]
    KeyRead(#[source] KeyStoreError),
    /// The key is not the standard base64 of [`KEY_LEN`] bytes.
    #[error("the key {origin} gives is not the base64 of {KEY_LEN} bytes")]
    KeyFormat {
        /// Where the key came from: `secret_store.key` or `MINTSWARM_SECRET_STORE_KEY`.
        origin: &'static str,
    },
}

/// Why a write, a read or a delete failed. No case shows the key or a value.
#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    /// A statement of the transaction failed.
    #[error("the SecretStore's transaction failed")]
    Tx(#[source] PgTxError),
    /// A value could not be encrypted: no random nonce could be made, or the value is too long.
    #[error("a version of secret entry `{}` cannot be encrypted", .name.0)]
    Encrypt {
        /// The entry.
        name: SecretRef,
    },
    /// The newest version of an entry does not decrypt under the store's key: the key is not
    /// the one it was written under, or the row was changed or copied.
    #[error("the newest version of secret entry `{}` does not decrypt", .name.0)]
    Decrypt {
        /// The entry.
        name: SecretRef,
    },
}

impl SecretStoreError {
    /// Whether what was sent may have been committed all the same.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Tx(error) => error.may_have_committed(),
            Self::Encrypt { .. } | Self::Decrypt { .. } => false,
        }
    }
}

impl From<StatementError> for SecretStoreError {
    fn from(error: StatementError) -> Self {
        Self::Tx(error.into())
    }
}

impl SessionFailure for SecretStoreError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Tx(error) => error.keeps_session(),
            Self::Encrypt { .. } | Self::Decrypt { .. } => true,
        }
    }
}

/// The SecretStore in the `secret_versions` table, encrypting under its key. It holds no pool:
/// every call runs in the caller's [`PgTx`].
#[derive(Clone)]
pub struct PgSecretStore {
    cipher: XChaCha20Poly1305,
    random: SystemRandom,
}

impl fmt::Debug for PgSecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PgSecretStore { key: <redacted> }")
    }
}

impl PgSecretStore {
    /// Opens the store with the key of `settings`: the given key, or the `secret_store.key`
    /// entry read with `tools` in `env`. An error of `env` counts only for an entry.
    pub async fn open(
        settings: &SecretStoreSettings,
        tools: &Tools,
        env: Result<KeyStoreEnv, KeyStoreError>,
    ) -> Result<Self, OpenError> {
        let key = match &settings.key {
            KeySource::Given(secret) => {
                decode_key(secret.expose().as_bytes(), SECRET_STORE_KEY_ENV)?
            }
            KeySource::Entry(entry) => {
                let env = env.map_err(OpenError::KeyEnv)?;
                let bytes = read_key(entry.store, &entry.service, &entry.account, tools, &env)
                    .await
                    .map_err(OpenError::KeyRead)?;
                decode_key(bytes.expose(), ENTRY_ORIGIN)?
            }
        };
        Ok(Self {
            cipher: XChaCha20Poly1305::new(&key.into()),
            random: SystemRandom::new(),
        })
    }
}

/// The key `text` holds: the standard base64, surrounding whitespace trimmed, of [`KEY_LEN`]
/// bytes. `origin` names where it came from.
fn decode_key(text: &[u8], origin: &'static str) -> Result<[u8; KEY_LEN], OpenError> {
    let refused = || OpenError::KeyFormat { origin };
    let text = std::str::from_utf8(text).map_err(|_| refused())?;
    let bytes = SecretBytes::new(STANDARD.decode(text.trim()).map_err(|_| refused())?);
    <[u8; KEY_LEN]>::try_from(bytes.expose()).map_err(|_| refused())
}

/// The associated data of version `version` of entry `name`: the name, a 0 byte and the
/// version's 16 bytes.
fn associated_data(name: &SecretRef, version: &Uuid) -> Vec<u8> {
    let mut data = Vec::with_capacity(name.0.len() + 17);
    data.extend_from_slice(name.0.as_bytes());
    data.push(0);
    data.extend_from_slice(version.as_bytes());
    data
}

impl SecretStore for PgSecretStore {
    type Error = SecretStoreError;

    async fn write(
        &self,
        tx: &PgTx,
        name: &SecretRef,
        value: &[u8],
    ) -> Result<SecretVersion, SecretStoreError> {
        let refused = || SecretStoreError::Encrypt { name: name.clone() };
        let version = Uuid::now_v7();
        let mut nonce = [0u8; NONCE_LEN];
        self.random.fill(&mut nonce).map_err(|_| refused())?;
        let aad = associated_data(name, &version);
        let ciphertext = self
            .cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: value,
                    aad: &aad,
                },
            )
            .map_err(|_| refused())?;
        tx.limited()
            .execute(WRITE, &[&name.0, &version, &nonce.as_slice(), &ciphertext])
            .await?;
        Ok(SecretVersion(version))
    }

    async fn read(
        &self,
        tx: &PgTx,
        name: &SecretRef,
    ) -> Result<Option<SecretEntry>, SecretStoreError> {
        let Some(row) = tx.limited().query_opt(READ, &[&name.0]).await? else {
            return Ok(None);
        };
        let refused = || SecretStoreError::Decrypt { name: name.clone() };
        let version: Uuid = row.get(0);
        let nonce: Vec<u8> = row.get(1);
        let ciphertext: Vec<u8> = row.get(2);
        if nonce.len() != NONCE_LEN {
            return Err(refused());
        }
        let aad = associated_data(name, &version);
        let value = self
            .cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| refused())?;
        Ok(Some(SecretEntry {
            version: SecretVersion(version),
            value: SecretBytes::new(value),
        }))
    }

    async fn delete(&self, tx: &PgTx, name: &SecretRef) -> Result<bool, SecretStoreError> {
        let deleted = tx.limited().execute(DELETE, &[&name.0]).await?;
        Ok(deleted > 0)
    }
}
