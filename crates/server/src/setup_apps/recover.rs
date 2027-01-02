//! `setup apps --recover`: finishes a sign-in App that exists on GitHub without stored
//! credentials, or whose settings write failed, through the write path creation uses, so no App
//! is left half-stored.
//!
//! [`run`] refuses nothing that [`super::steps`] has not already refused (`apps.sign-in` set),
//! then runs the `key-store` step's check and goes on:
//!
//! - **Key:** from `--key`, read once and never printed, or else the stored `<name>-private-key`;
//!   with neither, the `app-key` step fails with `no-key`.
//! - **App check:** `GET /app` under a JWT issued by the client id. The answer's slug must be the
//!   App's name, its client id the given one, and its owner `--owner` when given, compared
//!   ignoring case; otherwise nothing is stored.
//! - **Client secret:** the stored `<name>-client-secret`, or else a newly generated one pasted at
//!   the prompt, which names the settings page where it is generated.
//! - **Webhook secret:** the stored `<name>-webhook-secret`, or else a generated one, sent with
//!   `PATCH /app/hook/config`, the secret alone, only when the installation has the sign-in
//!   webhook URL, which is when the manifest made the App's hook active.
//! - **Writes:** the changed entries in one retried transaction, then the settings block, the
//!   permissions check and the Device Flow walk-through, as creation does ([`super::finish`]).
//!
//! It exits [`REFUSED`] when nothing was stored and nothing changed on GitHub, and [`FAILED`]
//! after.

use std::fs;

use mintswarm_core::auth_service::mint_login_token;
use mintswarm_core::ext::{PgTx, SecretStore};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::app_creation::{Outcome, State, Step};
use mintswarm_github::{AppCallError, Grants, SecretBytes, authenticated_app, set_webhook_secret};

use super::{
    Entries, FAILED, HostEnv, Lines, Out, REFUSED, Recovery, Store, Stored, finish, open_store,
    recover_command, say, with_detail,
};

/// The stored versions of an App's three entries, each `None` when it has none.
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
    let kept = Kept {
        private_key: read(&entries.private_key).await?,
        client_secret: read(&entries.client_secret).await?,
        webhook_secret: read(&entries.webhook_secret).await?,
    };
    tx.rollback()
        .await
        .map_err(|error| crate::serve::chain(&error))?;
    Ok(kept)
}

/// Runs the recovery of `recovery`, as the module doc describes.
pub(super) async fn run<L>(
    out: &mut Out<'_>,
    recovery: &Recovery,
    host: HostEnv<'_, L>,
    lines: &mut Lines,
) -> u8 {
    let request = out.request;
    let config = out.config;
    let mut facts = out.facts();
    facts.rerun = Some(recover_command(request, Some(&recovery.client_id), false));
    let Some(store) = open_store(out, host).await else {
        return REFUSED;
    };
    let entries = Entries::of(&out.name);
    let kept = match kept(&store, &entries).await {
        Ok(kept) => kept,
        Err(detail) => {
            let facts = with_detail(&facts, format!("cannot read the stored entries: {detail}"));
            return out.fail(Step::KeyStore, Outcome::Unavailable, &facts, REFUSED);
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
                return out.fail(Step::AppKey, Outcome::NoKey, &facts, REFUSED);
            }
        },
        None => match kept.private_key {
            Some(key) => (key, false),
            None => return out.fail(Step::AppKey, Outcome::NoKey, &facts, REFUSED),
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
            return out.fail(Step::AppKey, outcome, &facts, REFUSED);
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
        return out.fail(Step::AppKey, Outcome::OtherApp, &facts, REFUSED);
    }
    facts.id = Some(app.id);
    out.show(Step::AppKey, State::Done, &facts);
    let mut values = Vec::new();
    if key_is_new {
        values.push((entries.private_key.clone(), key.clone()));
    }
    if kept.client_secret.is_none() {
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
                return out.fail(Step::AppKey, Outcome::Stopped, &facts, REFUSED);
            };
            let line = line.trim();
            if !line.is_empty() {
                break SecretBytes::new(line.as_bytes().to_vec());
            }
        };
        values.push((entries.client_secret.clone(), secret));
    }
    if kept.webhook_secret.is_none() {
        let Ok(secret) = mint_login_token() else {
            let facts = with_detail(&facts, "no webhook secret could be made");
            return out.fail(Step::KeyStore, Outcome::Unavailable, &facts, REFUSED);
        };
        let secret = SecretBytes::new(secret.into_bytes());
        if config.installation.webhook_url(AppRole::SignIn).is_some() {
            out.at(Step::WebhookSecret, &facts, FAILED);
            out.show(Step::WebhookSecret, State::Waiting, &facts);
            match set_webhook_secret(api, &recovery.client_id, &key, &secret).await {
                Ok(()) => out.show(Step::WebhookSecret, State::Done, &facts),
                Err(AppCallError::Refused { status, .. }) => {
                    let mut facts = facts.clone();
                    facts.status = Some(status);
                    return out.fail(Step::WebhookSecret, Outcome::Refused, &facts, REFUSED);
                }
                Err(_) => {
                    return out.fail(Step::WebhookSecret, Outcome::Unreachable, &facts, FAILED);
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
    finish(out, &store, stored, lines).await
}
