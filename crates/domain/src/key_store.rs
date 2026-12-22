//! The key stores that hold a key outside any repository, by the names role configs and the
//! plane's `secret_store` settings use for them, and the rule for the service and account names
//! an entry in one of them is found by.

use serde::Deserialize;

/// The key store that holds a key, such as an App's private key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyStore {
    /// The macOS login Keychain, through `security`.
    Keychain,
    /// The freedesktop Secret Service, through `secret-tool`.
    SecretService,
    /// The `pass` password store.
    Pass,
    /// A systemd credential, passed in `$CREDENTIALS_DIRECTORY` or decrypted with
    /// `systemd-creds`.
    SystemdCreds,
    /// An unencrypted file under `~/.config/mintswarm/keys`.
    File,
}

impl KeyStore {
    /// Every key store, in declaration order.
    pub const ALL: &[KeyStore] = &[
        Self::Keychain,
        Self::SecretService,
        Self::Pass,
        Self::SystemdCreds,
        Self::File,
    ];

    /// The name the configuration and `MSW_KEY_STORE` use for this store.
    pub fn name(self) -> &'static str {
        match self {
            Self::Keychain => "keychain",
            Self::SecretService => "secret-service",
            Self::Pass => "pass",
            Self::SystemdCreds => "systemd-creds",
            Self::File => "file",
        }
    }
}

/// Whether `value` matches `[A-Za-z0-9][A-Za-z0-9._-]*`, the names key stores accept.
pub fn valid_key_name(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::KeyStore;

    #[test]
    fn all_holds_every_store_once() {
        let names: Vec<&str> = KeyStore::ALL.iter().map(|store| store.name()).collect();
        assert_eq!(
            names,
            [
                "keychain",
                "secret-service",
                "pass",
                "systemd-creds",
                "file"
            ]
        );
    }
}
