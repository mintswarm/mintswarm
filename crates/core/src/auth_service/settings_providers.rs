//! The settings provider reader: the login providers of `installation.yaml` at the config
//! repository's settings location, read at that location's accepted commit and swapped into the
//! served set's settings layer ([`LoginProviders::serve_settings`]).
//!
//! - **When.** [`SettingsProviders::spawn`] reads on each wake; the plane wakes it after every
//!   run of the config repository's project's accepted-state loop. Until the first read, only
//!   the server config's providers are served.
//! - **What.** [`SettingsProviders::reread`] tests the bootstrap fallback first
//!   ([`admin_check::bootstrap_fallback`]): while it is in force no settings provider is served.
//!   It then reads the settings location's stored accepted commit, never a head, so under drift
//!   a newer head is never read; the document at that commit, through the settings location's
//!   file reads; and parses it with [`read_installation`]. A settings oidc entry's client
//!   secret is read from the store of secrets on every read, and only once
//!   [`settings_client_secret`] accepts its name again; an entry whose secret is unusable is
//!   left out.
//! - **Definite answers.** A fallback in force, no accepted state, no document and a refused
//!   document each empty the settings layer and the provider conflict.
//! - **Unavailable reads.** A failed fallback test, accepted-state read or document read changes
//!   nothing, the conflict included, and logs one warning: the last set read is kept.
//!
//! It writes no `accepted_states` row, runs no recompute and writes no entry in the store of
//! secrets.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use deadpool_postgres::Pool;
use mintswarm_config::{
    PlaneConfig, ProviderKind, ProviderSettings, SETTINGS_CLIENT_SECRET_PREFIX, read_installation,
    settings_client_secret,
};
use mintswarm_domain::ids::{ProjectId, ProviderId, RevId};
use mintswarm_domain::project::Location;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::accepted::AcceptedReads;
use super::oidc::{ClientSecret, IssuerHttp, OidcLogin, read_client_secret};
use super::providers::LoginProviders;
use crate::accepted_states::{FileText, Placement, Unavailable};
use crate::admin_check;
use crate::availability::ownership::AcceptedStateSource;
use crate::ext::PgSecretStore;

/// What one read of the installation document's providers did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsRead {
    /// The bootstrap fallback is in force: no settings provider is served.
    Fallback,
    /// The settings location has no accepted state: no settings provider is served.
    NoState,
    /// The accepted commit holds no `installation.yaml`: no settings provider is served.
    NoDocument,
    /// `read_installation` refused the document at `path`: no settings provider is served.
    Refused {
        /// The key path of the refusal, empty for the document's root.
        path: String,
    },
    /// The document's providers at `commit` are served, but for the `refused` ids, which the
    /// server config file defines.
    Served {
        /// The accepted commit read.
        commit: RevId,
        /// The ids kept as the provider conflict, sorted.
        refused: Vec<ProviderId>,
    },
    /// A read was unavailable: the last set read is kept, its conflict too.
    Kept,
}

/// The reader of the installation document's login providers for one plane.
pub struct SettingsProviders {
    providers: Arc<LoginProviders>,
    source: Arc<dyn AcceptedStateSource>,
    placement: Placement,
    reads: AcceptedReads,
    home: Option<Location>,
    secrets: Option<(PgSecretStore, Pool)>,
    http: Option<IssuerHttp>,
}

impl fmt::Debug for SettingsProviders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsProviders")
            .field("placement", &self.placement)
            .finish_non_exhaustive()
    }
}

impl SettingsProviders {
    /// The reader of `config`'s config repository's installation document, filling
    /// `providers`, reading accepted commits from `source` and the repositories through the
    /// config repository's project's entry of `reads`, its oidc client secrets from `secrets`,
    /// the store of secrets on a pool, and building its oidc providers on `http`.
    ///
    /// `None` when the plane has no config repository, no project serves it, or that project
    /// has no placement or no reads: then only the server config's providers are
    /// served.
    pub fn of(
        config: &PlaneConfig,
        providers: Arc<LoginProviders>,
        source: Arc<dyn AcceptedStateSource>,
        reads: &BTreeMap<ProjectId, AcceptedReads>,
        secrets: Option<(PgSecretStore, Pool)>,
        http: Option<IssuerHttp>,
    ) -> Option<Self> {
        let repository = config.installation.config_repository.as_deref()?;
        let project = config.projects.iter().find(|project| {
            project
                .repositories()
                .iter()
                .any(|served| served.repository.eq_ignore_ascii_case(repository))
        })?;
        let placement = Placement::of(project)?;
        let reads = reads.get(&placement.project)?.clone();
        Some(Self {
            providers,
            source,
            placement,
            reads,
            home: config.config_settings_location().cloned(),
            secrets,
            http,
        })
    }

    /// The config repository's project, whose accepted-state loop wakes the reader.
    pub fn project(&self) -> &ProjectId {
        &self.placement.project
    }

    /// Reads the installation document's providers once and swaps them in, as the module docs
    /// say.
    pub async fn reread(&self) -> SettingsRead {
        let kept = |error: &dyn fmt::Display| {
            tracing::warn!(
                "the login providers of installation.yaml are kept as last read: {error}"
            );
            SettingsRead::Kept
        };
        match admin_check::bootstrap_fallback(
            self.source.as_ref(),
            self.reads.ownership.default.as_ref(),
            Some(&self.placement),
        )
        .await
        {
            Ok(true) => {
                self.providers.clear_settings();
                return SettingsRead::Fallback;
            }
            Ok(false) => {}
            Err(error) => return kept(&error),
        }
        let commit = match self.source.settings_location(&self.placement.project).await {
            Ok(Some(commit)) => commit,
            Ok(None) => {
                self.providers.clear_settings();
                return SettingsRead::NoState;
            }
            Err(error) => return kept(&error),
        };
        let path = self.placement.settings_path();
        let text = match self.reads.files.settings.text_at(&commit, &path).await {
            Ok(Some(FileText::Text(text))) => text,
            Ok(Some(FileText::NotText)) => {
                return kept(&Unavailable {
                    read: "file_text",
                    error: format!("{path} is not UTF-8 text"),
                });
            }
            Ok(Some(FileText::TooLarge)) => {
                return kept(&Unavailable {
                    read: "file_text",
                    error: format!("{path} is too large to read inline"),
                });
            }
            Ok(None) => {
                self.providers.clear_settings();
                return SettingsRead::NoDocument;
            }
            Err(error) => return kept(&error),
        };
        let content = match read_installation(&text, &self.placement.settings, self.home.as_ref()) {
            Ok(content) => content,
            Err(error) => {
                tracing::warn!(
                    commit = %commit.0,
                    "installation.yaml is refused, so no login provider of it is served: {error}"
                );
                self.providers.clear_settings();
                return SettingsRead::Refused {
                    path: error.path().to_owned(),
                };
            }
        };
        let secrets = self.client_secrets(&content.providers).await;
        let oidc = self.http.as_ref().map(|http| {
            secrets
                .iter()
                .fold(OidcLogin::new(http.clone()), |login, (id, secret)| {
                    login.with_secret(id.clone(), secret.clone())
                })
        });
        let refused =
            self.providers
                .serve_settings(&content.providers, oidc.as_ref(), &secrets, &commit);
        SettingsRead::Served { commit, refused }
    }

    /// The client secret of each oidc entry of `providers` that names one, read from the store
    /// of secrets only once [`settings_client_secret`] accepts its name; an entry whose name it
    /// refuses, or whose secret is unusable, is left out with one warning that never holds a
    /// value.
    async fn client_secrets(
        &self,
        providers: &BTreeMap<ProviderId, ProviderSettings>,
    ) -> BTreeMap<ProviderId, ClientSecret> {
        let mut secrets = BTreeMap::new();
        for (id, provider) in providers {
            let ProviderKind::Oidc(settings) = &provider.kind else {
                continue;
            };
            let Some(reference) = &settings.client_secret else {
                continue;
            };
            if !settings_client_secret(reference) {
                tracing::warn!(
                    "providers.{id}.client_secret of installation.yaml must name an entry under {prefix}, so provider {id} is not served",
                    id = id.0,
                    prefix = SETTINGS_CLIENT_SECRET_PREFIX,
                );
                continue;
            }
            let Some((store, pool)) = &self.secrets else {
                tracing::warn!(
                    "providers.{id}.client_secret of installation.yaml cannot be read without the store of secrets, so provider {id} is not served",
                    id = id.0
                );
                continue;
            };
            match read_client_secret(store, pool, reference).await {
                Ok(secret) => {
                    secrets.insert(id.clone(), secret);
                }
                Err(why) => tracing::warn!(
                    "providers.{id}.client_secret of installation.yaml cannot be used, so provider {id} is not served: {why}",
                    id = id.0
                ),
            }
        }
        secrets
    }

    /// Runs [`SettingsProviders::reread`] on each of `wake`'s notifications until the process
    /// ends.
    pub fn spawn(self, wake: Arc<Notify>) -> JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                wake.notified().await;
                self.reread().await;
            }
        })
    }
}
