//! The hook-config calls against the fake GitHub: a read gives the URL and never the masked
//! secret, an update sets the URL and secret with no `active` key, a JWT of a key the fake does
//! not know is refused with 401, and no error names more than the endpoint's template.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::process::{Command, Stdio};

use mintswarm_github::test_fixtures::fake_github::{FakeApp, FakeGitHub, FakeHook};
use mintswarm_github::{
    HOOK_CONFIG_READ, HOOK_CONFIG_UPDATE, HookConfigError, SecretBytes, Token, app_id_jwt,
    read_hook_config, update_hook_config,
};
use support::{key_pair, temp_dir};
use tempfile::TempDir;

const APP_ID: u64 = 7;
const URL: &str = "https://hooks.example.test/github/webhook/keeper";
const SECRET: &str = "fixture-hook-s3cret-4d5e6f";

/// The fake with one App registered under [`key_pair`], its hook seeded with `hook` when given.
fn start(hook: Option<FakeHook>) -> (FakeGitHub, TempDir) {
    let dir = temp_dir();
    let mut builder = FakeGitHub::builder(dir.path(), "acme/widgets").app(FakeApp {
        app_id: APP_ID,
        client_id: "Iv23liHookTest".to_owned(),
        slug: "acme-keeper".to_owned(),
        public_key_pem: Some(key_pair().public_pem.clone()),
        installation: None,
    });
    if let Some(hook) = hook {
        builder = builder.hook(APP_ID, hook);
    }
    (builder.start().unwrap(), dir)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A JWT of the registered App.
fn jwt() -> Token {
    app_id_jwt(
        APP_ID,
        &SecretBytes::new(key_pair().private_pem.clone()),
        now(),
    )
    .unwrap()
}

#[tokio::test]
async fn read_reports_the_url_and_never_the_secret() {
    let (fake, _dir) = start(Some(FakeHook {
        url: URL.to_owned(),
        secret: Some(SECRET.to_owned()),
        ..FakeHook::default()
    }));
    let config = read_hook_config(&fake.api_base(), &jwt()).await.unwrap();
    assert_eq!(config.url, URL);
    assert_eq!(config.content_type.as_deref(), Some("json"));
    assert_eq!(config.insecure_ssl.as_deref(), Some("0"));
    let shown = format!("{config:?}");
    assert!(
        !shown.contains(SECRET) && !shown.contains("****"),
        "{shown}"
    );
    assert_eq!(
        fake.api_requests(),
        [("GET".to_owned(), "/app/hook/config".to_owned())]
    );

    // A hook never configured reads with an empty URL.
    let (fresh, _fresh_dir) = start(None);
    let config = read_hook_config(&fresh.api_base(), &jwt()).await.unwrap();
    assert_eq!(config.url, "");
    assert_eq!(fresh.hook(APP_ID), None);
}

#[tokio::test]
async fn update_sets_url_and_secret_and_sends_no_active_key() {
    let (fake, _dir) = start(None);
    let secret = SecretBytes::new(SECRET.as_bytes().to_vec());
    let config = update_hook_config(&fake.api_base(), &jwt(), URL, &secret)
        .await
        .unwrap();
    assert_eq!(config.url, URL);
    assert_eq!(
        fake.hook(APP_ID),
        Some(FakeHook {
            url: URL.to_owned(),
            content_type: "json".to_owned(),
            insecure_ssl: "0".to_owned(),
            secret: Some(SECRET.to_owned()),
        })
    );
    assert_eq!(
        fake.api_requests(),
        [("PATCH".to_owned(), "/app/hook/config".to_owned())]
    );

    // The fake takes only the documented keys, so the update above sent no `active`: a body with
    // one is refused and changes nothing.
    let refused = reqwest::Client::new()
        .patch(format!("{}/app/hook/config", fake.api_base()))
        .header("Authorization", format!("Bearer {}", jwt().expose()))
        .header("Content-Type", "application/json")
        .body(r#"{"url":"https://other.example.test/","active":true}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status().as_u16(), 422);
    assert_eq!(fake.hook(APP_ID).unwrap().url, URL);
}

#[tokio::test]
async fn a_jwt_of_an_unregistered_key_is_refused_with_401() {
    let (fake, _dir) = start(None);
    let dir = temp_dir();
    let other = dir.path().join("other.pem");
    let generated = Command::new("openssl")
        .args(["genrsa", "-out"])
        .arg(&other)
        .arg("2048")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(generated.success());
    let forged = app_id_jwt(
        APP_ID,
        &SecretBytes::new(std::fs::read(&other).unwrap()),
        now(),
    )
    .unwrap();
    let read = read_hook_config(&fake.api_base(), &forged)
        .await
        .unwrap_err();
    assert!(
        matches!(
            read,
            HookConfigError::Refused {
                endpoint: HOOK_CONFIG_READ,
                status: 401
            }
        ),
        "{read:?}"
    );
    let secret = SecretBytes::new(SECRET.as_bytes().to_vec());
    let update = update_hook_config(&fake.api_base(), &forged, URL, &secret)
        .await
        .unwrap_err();
    assert!(
        matches!(
            update,
            HookConfigError::Refused {
                endpoint: HOOK_CONFIG_UPDATE,
                status: 401
            }
        ),
        "{update:?}"
    );
    assert_eq!(fake.hook(APP_ID), None);
}

#[tokio::test]
async fn errors_name_the_endpoint_template_only() {
    let (fake, _dir) = start(None);
    let token = jwt();
    let secret = SecretBytes::new(SECRET.as_bytes().to_vec());
    let mut errors = vec![
        HookConfigError::SecretNotText,
        update_hook_config(
            &fake.api_base(),
            &token,
            URL,
            &SecretBytes::new(vec![0xff, 0xfe]),
        )
        .await
        .unwrap_err(),
        // Nothing listens on port 1.
        read_hook_config("http://127.0.0.1:1", &token)
            .await
            .unwrap_err(),
        update_hook_config("http://127.0.0.1:1", &token, URL, &secret)
            .await
            .unwrap_err(),
        read_hook_config(&fake.api_base(), &Token::new("not-a-jwt".to_owned(), 0))
            .await
            .unwrap_err(),
    ];
    errors.push(HookConfigError::Malformed {
        endpoint: HOOK_CONFIG_UPDATE,
    });
    assert!(matches!(errors[1], HookConfigError::SecretNotText));
    assert!(matches!(
        errors[2],
        HookConfigError::Transport {
            endpoint: HOOK_CONFIG_READ
        }
    ));
    assert!(matches!(
        errors[3],
        HookConfigError::Transport {
            endpoint: HOOK_CONFIG_UPDATE
        }
    ));
    for error in &errors {
        for shown in [error.to_string(), format!("{error:?}")] {
            for needle in [
                URL,
                SECRET,
                token.expose(),
                "eyJ",
                "hooks.example",
                "127.0.0.1",
            ] {
                assert!(!shown.contains(needle), "{needle} in {shown}");
            }
        }
    }
    assert_eq!(fake.hook(APP_ID), None);
}
