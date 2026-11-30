//! The bee's bot identity is resolved from its role config, at `MSW_APP_CONFIG` or the default
//! path below the home directory given, without reading a key store.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use mintswarm_domain::tracker::Login;
use mintswarm_github::{AppConfig, BEE_CONFIG_VAR, BotIdentity, BotIdentityError};

const LOGIN: &str = "acme-bee[bot]";
const EMAIL: &str = "7+acme-bee[bot]@users.noreply.github.com";

/// A config with `slug` and, when given, `bot_user_id` and `key_store`.
fn config(slug: &str, bot_user_id: Option<u64>, key_store: Option<&str>) -> String {
    let mut json = serde_json::json!({
        "app_id": 1,
        "slug": slug,
        "client_id": "Iv23liTest",
        "keychain_service": "acme-bee",
    });
    if let Some(id) = bot_user_id {
        json["bot_user_id"] = serde_json::Value::from(id);
    }
    if let Some(store) = key_store {
        json["key_store"] = serde_json::Value::from(store);
    }
    json.to_string()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An environment lookup over `vars`, never the process environment.
fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
    let vars: HashMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
        .collect();
    move |name| vars.get(name).cloned()
}

fn resolve_default(home: &Path, text: &str) -> Result<BotIdentity, BotIdentityError> {
    write(&AppConfig::default_path(home), text);
    BotIdentity::resolve(lookup(&[]), home)
}

fn expected() -> BotIdentity {
    BotIdentity {
        login: Login(String::from(LOGIN)),
        email: String::from(EMAIL),
    }
}

#[test]
fn reads_the_file_msw_app_config_names() {
    let home = tempfile::tempdir().unwrap();
    let custom: PathBuf = home.path().join("elsewhere").join("bee.json");
    write(&custom, &config("acme-bee", Some(7), Some("file")));
    assert!(!AppConfig::default_path(home.path()).exists());
    let env = lookup(&[(BEE_CONFIG_VAR, custom.to_str().unwrap())]);
    assert_eq!(BotIdentity::config_path(&env, home.path()), custom);
    assert_eq!(BotIdentity::resolve(env, home.path()).unwrap(), expected());
}

#[test]
fn reads_the_default_path_below_home_when_unset() {
    let home = tempfile::tempdir().unwrap();
    let text = config("acme-bee", Some(7), Some("file"));
    assert_eq!(
        BotIdentity::config_path(lookup(&[]), home.path()),
        home.path().join(".config/mintswarm/bee-app.json")
    );
    assert_eq!(resolve_default(home.path(), &text).unwrap(), expected());
}

#[test]
fn an_empty_msw_app_config_counts_as_unset() {
    let home = tempfile::tempdir().unwrap();
    write(
        &AppConfig::default_path(home.path()),
        &config("acme-bee", Some(7), Some("file")),
    );
    let env = lookup(&[(BEE_CONFIG_VAR, "")]);
    assert_eq!(
        BotIdentity::config_path(&env, home.path()),
        AppConfig::default_path(home.path())
    );
    assert_eq!(BotIdentity::resolve(env, home.path()).unwrap(), expected());
}

#[test]
fn a_missing_file_is_a_config_error() {
    let home = tempfile::tempdir().unwrap();
    assert!(matches!(
        BotIdentity::resolve(lookup(&[]), home.path()),
        Err(BotIdentityError::Config { .. })
    ));
}

#[test]
fn derives_login_and_email() {
    let home = tempfile::tempdir().unwrap();
    let identity = resolve_default(home.path(), &config("acme-bee", Some(7), None)).unwrap();
    assert_eq!(identity.login, Login(String::from("acme-bee[bot]")));
    assert_eq!(identity.email, "7+acme-bee[bot]@users.noreply.github.com");
}

#[test]
fn refuses_a_slug_outside_letters_digits_and_dash() {
    for slug in ["acme.bee", "acme_bee", "acme bee", ""] {
        let home = tempfile::tempdir().unwrap();
        let result = resolve_default(home.path(), &config(slug, Some(7), None));
        assert!(
            matches!(result, Err(BotIdentityError::InvalidSlug { .. })),
            "{slug:?}: {result:?}"
        );
    }
}

#[test]
fn refuses_a_config_without_bot_user_id() {
    let home = tempfile::tempdir().unwrap();
    let result = resolve_default(home.path(), &config("acme-bee", None, None));
    assert!(
        matches!(result, Err(BotIdentityError::NoBotUserId { .. })),
        "{result:?}"
    );
}

#[test]
fn resolves_with_an_unavailable_key_store() {
    // A `file` store with no `keys` directory under the home, a `pass` store with no `pass`
    // set up, and no store recorded at all, which `key_store()` refuses on Linux.
    for store in [Some("file"), Some("pass"), None] {
        let home = tempfile::tempdir().unwrap();
        let text = config("acme-bee", Some(7), store);
        assert!(!home.path().join(".config/mintswarm/keys").exists());
        let identity = resolve_default(home.path(), &text).unwrap();
        assert_eq!(identity, expected(), "{store:?}");
    }
}
