//! `setup apps --recover`: finishes the sign-in, keeper or bee App that exists on GitHub without
//! stored credentials, or whose settings write failed, through the write path creation uses, so
//! no App is left half-stored. The App is the first role, in the order sign-in, keeper, bee,
//! whose `apps` entry is not set, which is the role a stopped run stopped at, since each round is
//! written before the next starts.
//!
//! [`run`] refuses nothing that [`super::steps`] has not already refused (every `apps` entry
//! set), and starts once the checks before the page, the `key-store` step's among them, have
//! passed:
//!
//! - **Key:** from `--key`, read once and never printed, or else the stored `<name>-private-key`;
//!   with neither, the `app-key` step fails with `no-key`.
//! - **App check:** `GET /app` under a JWT issued by the client id. The answer's slug must be the
//!   App's name, its client id the given one, and its owner `--owner` when given, compared
//!   ignoring case; otherwise nothing is stored.
//! - **Client secret**, for the sign-in App alone: the stored `<name>-client-secret`, or else a
//!   newly generated one pasted at the prompt, which names the settings page where it is
//!   generated. The keeper and the bee use none.
//! - **Webhook secret:** the stored `<name>-webhook-secret`, or else a generated one, sent with
//!   `PATCH /app/hook/config`, the secret alone, only when the installation has the role's
//!   webhook URL, which is when the manifest made the App's hook active.
//! - **Writes:** the changed entries in one retried transaction, then the settings block and the
//!   permissions check, as creation does ([`super::finish`]); the run then creates the roles
//!   still missing and walks through Device Flow.
//!
//! It exits [`REFUSED`] when nothing was stored and nothing changed on GitHub, and [`FAILED`]
//! after.

use std::fs;

use mintswarm_core::auth_service::mint_login_token;
use mintswarm_core::ext::{PgTx, SecretStore};
use mintswarm_domain::auth::SecretRef;
use mintswarm_github::app_creation::{Outcome, State, Step};
use mintswarm_github::{AppCallError, Grants, SecretBytes, authenticated_app, set_webhook_secret};

use super::{
    Created, Entries, FAILED, Lines, Out, REFUSED, Recovery, Store, Stored, finish,
    recover_command, say, with_detail,
};

/// The stored versions of an App's entries, each `None` when it has none, or, for the client
/// secret, when the role uses none.
struct Kept {
    private_key: Option<SecretBytes>,
    client_secret: Option<SecretBytes>,
    webhook_secret: Option<SecretBytes>,
}

/// Reads the newest version of each of `entries` in one transaction, which it rolls back.
async fn kept(store: &Store, entries: &Entries) -> Result<Kept, String> {
    let tx = PgTx::begin(&store.pool)
        .await
        .map_err(|error| crate::serve::chain(&error))?;
    let read = async |entry: &SecretRef| {
        store
            .store
            .read(&tx, entry)
            .await
            .map(|entry| entry.map(|entry| entry.value))
            .map_err(|error| crate::serve::chain(&error))
    };
    let client_secret = match &entries.client_secret {
        Some(entry) => read(entry).await?,
        None => None,
    };
    let kept = Kept {
        private_key: read(&entries.private_key).await?,
        client_secret,
        webhook_secret: read(&entries.webhook_secret).await?,
    };
    tx.rollback()
        .await
        .map_err(|error| crate::serve::chain(&error))?;
    Ok(kept)
}

/// Runs the recovery of `recovery` for the App at hand in `out`, with `store` open, as the module
/// doc describes: the sign-in App once it is stored, `None` for the keeper and the bee, or the
/// exit code of a failure, which it reports.
pub(super) async fn run(
    out: &mut Out<'_>,
    recovery: &Recovery,
    store: &Store,
    lines: &mut Lines,
) -> Result<Option<Created>, u8> {
    let request = out.request;
    let config = out.config;
    let role = out.spec.role;
    let mut facts = out.facts();
    facts.rerun = Some(recover_command(request, Some(&recovery.client_id), false));
    let entries = Entries::of(&out.name, role);
    let kept = match kept(store, &entries).await {
        Ok(kept) => kept,
        Err(detail) => {
            let facts = with_detail(&facts, format!("cannot read the stored entries: {detail}"));
            return Err(out.fail(Step::KeyStore, Outcome::Unavailable, &facts, REFUSED));
        }
    };
    out.at(Step::AppKey, &facts, REFUSED);
    let (key, key_is_new) = match &recovery.key {
        Some(path) => match fs::read(path) {
            Ok(bytes) => (SecretBytes::new(bytes), true),
            Err(error) => {
                let facts = with_detail(
                    &facts,
                    format!("cannot read --key {}: {}", path.display(), error.kind()),
                );
                return Err(out.fail(Step::AppKey, Outcome::NoKey, &facts, REFUSED));
            }
        },
        None => match kept.private_key {
            Some(key) => (key, false),
            None => return Err(out.fail(Step::AppKey, Outcome::NoKey, &facts, REFUSED)),
        },
    };
    out.show(Step::AppKey, State::Waiting, &facts);
    let api = &config.github.api;
    let app = match authenticated_app(api, &recovery.client_id, &key).await {
        Ok(app) => app,
        Err(error) => {
            let mut facts = facts.clone();
            let outcome = match error {
                AppCallError::Key => {
                    facts.detail = Some("the key is not an RSA private key in PEM".to_owned());
                    Outcome::NoKey
                }
                AppCallError::Refused { status, .. } => {
                    facts.status = Some(status);
                    Outcome::Refused
                }
                AppCallError::Transport { .. } => Outcome::Unreachable,
                AppCallError::Malformed { .. } => Outcome::MalformedAnswer,
            };
            return Err(out.fail(Step::AppKey, outcome, &facts, REFUSED));
        }
    };
    let owner_matches = request
        .owner
        .as_ref()
        .is_none_or(|owner| owner.eq_ignore_ascii_case(&app.owner.login));
    if app.slug != out.name || app.client_id != recovery.client_id || !owner_matches {
        let mut facts = facts.clone();
        facts.fields = vec![
            format!("slug:{}", app.slug),
            format!("client_id:{}", app.client_id),
            format!("owner:{}", app.owner.login),
        ];
        return Err(out.fail(Step::AppKey, Outcome::OtherApp, &facts, REFUSED));
    }
    facts.id = Some(app.id);
    out.show(Step::AppKey, State::Done, &facts);
    let mut values = Vec::new();
    if key_is_new {
        values.push((entries.private_key.clone(), key.clone()));
    }
    // Only the sign-in App has a client secret entry; the keeper's and the bee's are never kept.
    if let Some(entry) = &entries.client_secret
        && kept.client_secret.is_none()
    {
        let page = super::settings_url(&facts.web, request.owner.as_deref(), &out.name);
        say(
            out.stdout,
            &format!(
                "{}'s client secret cannot be read back: generate a new one under Client secrets at {page}, and paste it here:",
                out.name
            ),
        );
        let secret = loop {
            let Some(line) = lines.next().await else {
                let facts = with_detail(&facts, "end of input at the client secret");
                return Err(out.fail(Step::AppKey, Outcome::Stopped, &facts, REFUSED));
            };
            let line = line.trim();
            if !line.is_empty() {
                break SecretBytes::new(line.as_bytes().to_vec());
            }
        };
        values.push((entry.clone(), secret));
    }
    if kept.webhook_secret.is_none() {
        let Ok(secret) = mint_login_token() else {
            let facts = with_detail(&facts, "no webhook secret could be made");
            return Err(out.fail(Step::KeyStore, Outcome::Unavailable, &facts, REFUSED));
        };
        let secret = SecretBytes::new(secret.into_bytes());
        if config.installation.webhook_url(role).is_some() {
            out.at(Step::WebhookSecret, &facts, FAILED);
            out.show(Step::WebhookSecret, State::Waiting, &facts);
            match set_webhook_secret(api, &recovery.client_id, &key, &secret).await {
                Ok(()) => out.show(Step::WebhookSecret, State::Done, &facts),
                Err(AppCallError::Refused { status, .. }) => {
                    let mut facts = facts.clone();
                    facts.status = Some(status);
                    return Err(out.fail(Step::WebhookSecret, Outcome::Refused, &facts, REFUSED));
                }
                Err(_) => {
                    return Err(out.fail(
                        Step::WebhookSecret,
                        Outcome::Unreachable,
                        &facts,
                        FAILED,
                    ));
                }
            }
        }
        values.push((entries.webhook_secret.clone(), secret));
    }
    drop(key);
    let stored = Stored {
        slug: app.slug,
        id: app.id,
        client_id: app.client_id,
        values,
        grants: Some(Grants {
            permissions: app.permissions,
            events: app.events,
        }),
    };
    finish(out, store, stored, lines).await
}
