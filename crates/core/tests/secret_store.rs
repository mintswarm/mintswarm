//! Opening the Postgres SecretStore from the `secret_store` settings: a given key and a `file`
//! entry open it, and a key that cannot be read or is not the base64 of 32 bytes is refused,
//! naming where it came from and never showing it.

#![cfg(test)]

use std::error::Error as _;
use std::os::unix::fs::PermissionsExt as _;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mintswarm_config::{KeyEntry, KeySource, Secret, SecretStoreSettings};
use mintswarm_core::ext::{OpenError, PgSecretStore};
use mintswarm_domain::key_store::KeyStore;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, Tools};

const SERVICE: &str = "mintswarm-secret-store";
const ACCOUNT: &str = "plane";

/// The base64 of 32 bytes, each `byte`.
fn key_text(byte: u8, len: usize) -> String {
    STANDARD.encode(vec![byte; len])
}

fn given(text: &str) -> SecretStoreSettings {
    SecretStoreSettings {
        key: KeySource::Given(Secret::new(text)),
    }
}

fn entry() -> SecretStoreSettings {
    SecretStoreSettings {
        key: KeySource::Entry(KeyEntry {
            store: KeyStore::File,
            service: SERVICE.to_owned(),
            account: ACCOUNT.to_owned(),
        }),
    }
}

/// An environment with no home, which only an entry reads.
fn no_env() -> Result<KeyStoreEnv, KeyStoreError> {
    Err(KeyStoreError::NoHome)
}

/// The error's message, with its chain, and its `Debug` output.
fn shown(error: &OpenError) -> String {
    let mut text = format!("{error:?}\n{error}");
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// Asserts that no part of `key` appears in what `error` shows.
fn assert_hidden(error: &OpenError, key: &str) {
    let text = shown(error);
    for part in key.as_bytes().chunks(8) {
        let part = std::str::from_utf8(part).unwrap();
        assert!(!text.contains(part), "{text} shows {part}");
    }
}

/// A temporary home holding `value` as the `file` entry, 600 in a 700 `keys` directory.
fn home_with_key(value: Option<&str>) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let keys = home.path().join(".config").join("mintswarm").join("keys");
    std::fs::create_dir_all(&keys).unwrap();
    std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o700)).unwrap();
    if let Some(value) = value {
        let file = keys.join(format!("{SERVICE}@{ACCOUNT}"));
        std::fs::write(&file, value).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    home
}

#[tokio::test]
async fn a_given_valid_key_opens_the_store() {
    let key = key_text(7, 32);
    let store = PgSecretStore::open(&given(&format!(" {key}\n")), &Tools::default(), no_env())
        .await
        .expect("a given key of 32 bytes opens the store");
    let debug = format!("{store:?}");
    assert!(!debug.contains(&key), "{debug}");
}

#[tokio::test]
async fn a_given_key_that_is_not_base64_is_refused() {
    let key = "this-is-not-base64-at-all!";
    let error = PgSecretStore::open(&given(key), &Tools::default(), no_env())
        .await
        .expect_err("a key that is not base64 is refused");
    assert!(matches!(error, OpenError::KeyFormat { .. }), "{error:?}");
    assert!(
        error.to_string().contains("MINTSWARM_SECRET_STORE_KEY"),
        "{error}"
    );
    assert_hidden(&error, key);
}

#[tokio::test]
async fn a_given_key_of_31_bytes_is_refused() {
    let key = key_text(9, 31);
    let error = PgSecretStore::open(&given(&key), &Tools::default(), no_env())
        .await
        .expect_err("a key of 31 bytes is refused");
    assert!(matches!(error, OpenError::KeyFormat { .. }), "{error:?}");
    assert_hidden(&error, &key);
}

#[tokio::test]
async fn a_file_entry_opens_the_store() {
    let key = key_text(3, 32);
    let home = home_with_key(Some(&format!("{key}\n")));
    PgSecretStore::open(
        &entry(),
        &Tools::default(),
        Ok(KeyStoreEnv::new(home.path().to_owned())),
    )
    .await
    .expect("the file entry's key opens the store");
}

#[tokio::test]
async fn an_absent_file_entry_is_refused_naming_the_setting() {
    let home = home_with_key(None);
    let error = PgSecretStore::open(
        &entry(),
        &Tools::default(),
        Ok(KeyStoreEnv::new(home.path().to_owned())),
    )
    .await
    .expect_err("an absent entry is refused");
    assert!(matches!(error, OpenError::KeyRead(_)), "{error:?}");
    assert!(error.to_string().contains("secret_store.key"), "{error}");
}

#[tokio::test]
async fn a_file_entry_of_the_wrong_length_is_refused_without_showing_it() {
    let key = key_text(5, 16);
    let home = home_with_key(Some(&key));
    let error = PgSecretStore::open(
        &entry(),
        &Tools::default(),
        Ok(KeyStoreEnv::new(home.path().to_owned())),
    )
    .await
    .expect_err("a key of 16 bytes is refused");
    assert!(matches!(error, OpenError::KeyFormat { .. }), "{error:?}");
    assert!(error.to_string().contains("secret_store.key"), "{error}");
    assert_hidden(&error, &key);
}

#[tokio::test]
async fn an_entry_without_an_environment_is_refused() {
    let error = PgSecretStore::open(&entry(), &Tools::default(), no_env())
        .await
        .expect_err("an entry needs its environment");
    assert!(matches!(error, OpenError::KeyEnv(_)), "{error:?}");
    assert!(error.to_string().contains("secret_store.key"), "{error}");
}
