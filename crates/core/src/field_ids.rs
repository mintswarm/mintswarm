//! The field-id cache (#1180, design #900 T5): the ids of the field-mode fields a tracker's
//! mapping names, resolved from their names and kept in the plane's `field_ids` table.
//!
//! - **Keys.** An entry is keyed by the project, the tracker's host, its field account and the
//!   field's name, so the trackers of one account that name one mapping share it. The field
//!   account ([`field_account`]) is the tracker's `field_account`, or else the owner of its
//!   locator, in ASCII lower case. Each entry holds the settings commit of the mapping it was
//!   resolved for.
//! - **Names.** Only the mapping's field-mode names are resolved ([`field_mode_names`]): those of
//!   its state, short title, verdicts, `components` and `fields` roles. A labels-mode source asks
//!   for nothing. [`field_mode_fields`] gives the same fields but the components field, each with
//!   the shape the mapping asks of it, for the operator's `project fields setup`.
//! - **Resolution.** A name with no entry at the lookup's settings commit is resolved through a
//!   [`FieldIdResolver`], outside any transaction, all of a lookup's misses in one call. The
//!   plane's resolver is [`InstallationFieldIdResolver`], which mints one token from the tracker's
//!   installation and reads the id from the field values of an issue of the tracker, the one the
//!   caller names or else the tracker's highest admitted item, then from the repository's issue
//!   fields, then from the field account's organisation listing, falling through when GitHub
//!   refuses either to the token.
//! - **Unresolved.** A name neither gives is reported in [`FieldIds::unresolved`], logged, and
//!   never stored.
//! - **Invalidation.** A lookup at another settings commit resolves every name again, and
//!   [`FieldIdCache::forget_on`] drops an entry after a write refused for an unknown id.
//! - **Shared.** The entries live in Postgres, so every plane instance reads the same ones, and a
//!   project's deletion deletes its entries.
//!
//! No error carries a token.

mod store;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use deadpool_postgres::Pool;
use mintswarm_config::{MappingDocument, TrackerMapping};
use mintswarm_domain::field::{FieldError, FieldFinding, FieldOption, FieldSource};
use mintswarm_domain::ids::{IssueNumber, ProjectId, RevId};
use mintswarm_domain::project::Tracker;
use mintswarm_domain::role::{PriorityRole, SizeRole};
use mintswarm_domain::scale::Scale;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{ClientError, FieldClient, RetryPolicy, TokenClient, TokenError};
use mintswarm_rules::plan_decision::envelope::BANDS;

pub use store::FieldIdStoreError;

use crate::ext::PgTx;

/// The account whose issue fields `tracker`'s field-mode fields belong to: its `field_account`,
/// or else the part of its locator before `/`, in ASCII lower case.
pub fn field_account(tracker: &Tracker) -> Login {
    let account = match &tracker.field_account {
        Some(account) => account.0.as_str(),
        None => tracker
            .locator
            .split_once('/')
            .map_or(tracker.locator.as_str(), |(owner, _)| owner),
    };
    Login(account.to_ascii_lowercase())
}

/// The shape a field-mode section of a mapping asks of its field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldShape {
    /// A single-select field with these options, by name, in mapping order.
    SingleSelect(Vec<String>),
    /// A free-text field.
    Text,
}

/// The fields `document` puts in field mode, by name, each with its shape: the state's field
/// over its options, each verdict's over the five bands, each field role's over its map's options,
/// and the short title's as text. A field two sections name gets the options of both, in the
/// order they are first named. The `components` block is left out, since its options are the
/// project's components, not the mapping's. Labels-mode sources add nothing. A document that
/// does not type is the error.
pub fn field_mode_fields(
    document: &MappingDocument,
) -> Result<BTreeMap<String, FieldShape>, mintswarm_config::Error> {
    let mapping = TrackerMapping::from_document(document)?;
    let mut fields: BTreeMap<String, FieldShape> = BTreeMap::new();
    let mut add = |source: Option<&FieldSource>, shape: FieldShape| {
        let Some(FieldSource::Field { name }) = source else {
            return;
        };
        match (fields.get_mut(name), shape) {
            (None, shape) => {
                fields.insert(name.clone(), shape);
            }
            (Some(FieldShape::SingleSelect(known)), FieldShape::SingleSelect(more)) => {
                for option in more {
                    if !known.contains(&option) {
                        known.push(option);
                    }
                }
            }
            (Some(_), _) => {}
        }
    };
    if let Some(state) = mapping.state() {
        let options = state.options.iter().map(|option| option.name.clone());
        add(
            Some(&state.source),
            FieldShape::SingleSelect(options.collect()),
        );
    }
    let bands = || FieldShape::SingleSelect(BANDS.iter().map(|band| band.0.to_owned()).collect());
    add(mapping.plan_verdict(), bands());
    add(mapping.decomp_verdict(), bands());
    if let Some(map) = mapping.field_map::<SizeRole>() {
        add(Some(map.source()), map_options(map.options()));
    }
    if let Some(map) = mapping.field_map::<PriorityRole>() {
        add(Some(map.source()), map_options(map.options()));
    }
    add(mapping.short_title(), FieldShape::Text);
    Ok(fields)
}

/// A field role's map options as a single-select shape, in map order.
fn map_options<S: Scale>(options: &[FieldOption<S>]) -> FieldShape {
    FieldShape::SingleSelect(options.iter().map(|option| option.name.clone()).collect())
}

/// The names of the fields `document` puts in field mode: those of its state, short title and
/// verdicts, of its size and priority fields, and of its `components` block. Labels-mode
/// sources add nothing. A document that does not type is the error.
///
/// They are the names of [`field_mode_fields`] and the `components` block's field, read from its
/// JSON, its `field` when its `source` is `field`: the config crate checks it only as strings and
/// does not type it.
pub fn field_mode_names(
    document: &MappingDocument,
) -> Result<BTreeSet<String>, mintswarm_config::Error> {
    let mut names: BTreeSet<String> = field_mode_fields(document)?.into_keys().collect();
    if let Some(name) = document.components.as_ref().and_then(components_field) {
        names.insert(name);
    }
    Ok(names)
}

/// The field a `components` block names in field mode.
fn components_field(block: &serde_json::Value) -> Option<String> {
    if block.get("source")?.as_str()? != "field" {
        return None;
    }
    Some(block.get("field")?.as_str()?.to_owned())
}

/// What a lookup gives: the id of each field-mode name resolved, and why each other one is not.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldIds {
    /// The ids, by field name.
    pub ids: BTreeMap<String, u64>,
    /// The names not resolved, with the reason.
    pub unresolved: BTreeMap<String, Unresolved>,
}

/// Why a field's id was not resolved. Nothing is stored for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unresolved {
    /// Neither the issue read nor the field account's listing shows the field.
    NotFound,
    /// The tracker names no installation to mint from.
    NoInstallation,
    /// The resolution failed.
    Failed {
        /// The error, in our words and its sources'.
        detail: String,
    },
}

impl fmt::Display for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no issue read and no listing shows the field"),
            Self::NoInstallation => f.write_str("the tracker names no installation"),
            Self::Failed { detail } => write!(f, "the resolution failed: {detail}"),
        }
    }
}

/// Why a resolution failed as a whole. No case carries a token.
#[derive(Debug, thiserror::Error)]
pub enum FieldIdReadError {
    /// The tracker names no installation to mint from.
    #[error("the tracker names no installation")]
    NoInstallation,
    /// The tracker's locator is not a repository GitHub accepts, `owner/name`, or a client
    /// cannot be built.
    #[error("the tracker's field client could not be built")]
    Client(#[source] ClientError),
    /// The tracker's installation token could not be minted.
    #[error("the field resolution's token could not be minted")]
    Token(#[source] TokenError),
}

/// What a resolution gives per name: its id, `None` when nothing shows it, or the error.
pub type Resolved = BTreeMap<String, Result<Option<u64>, FieldError>>;

/// A resolution's future.
pub type FieldIdRead<'a> =
    Pin<Box<dyn Future<Output = Result<Resolved, FieldIdReadError>> + Send + 'a>>;

/// Resolves field names to ids on a tracker.
pub trait FieldIdResolver: Send + Sync {
    /// The id of each of `names` on `tracker`, whose fields belong to `account`, read from
    /// `issue`'s field values when one is given and then from `account`'s listing.
    fn resolve<'a>(
        &'a self,
        tracker: &'a Tracker,
        account: &'a Login,
        issue: Option<IssueNumber>,
        names: &'a [String],
    ) -> FieldIdRead<'a>;
}

/// The plane's [`FieldIdResolver`]: it mints one token from the tracker's installation, by its
/// id, with [`FieldClient::permissions`], and reads the ids with it.
pub struct InstallationFieldIdResolver {
    api_base: String,
    tokens: Arc<TokenClient>,
    retry: Option<RetryPolicy>,
}

impl fmt::Debug for InstallationFieldIdResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstallationFieldIdResolver")
            .field("api_base", &self.api_base)
            .finish_non_exhaustive()
    }
}

impl InstallationFieldIdResolver {
    /// A resolver on the API at `api_base`, minting with `tokens`.
    pub fn new(api_base: &str, tokens: Arc<TokenClient>) -> Self {
        Self {
            api_base: api_base.to_owned(),
            tokens,
            retry: None,
        }
    }

    /// The resolver with its reads retrying with `policy`.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// A field client for `owner/name`.
    fn client(&self, owner: &str, name: &str) -> Result<FieldClient, ClientError> {
        let client = FieldClient::new(&self.api_base, owner, name)?;
        Ok(match self.retry {
            Some(policy) => client.with_retry(policy),
            None => client,
        })
    }
}

impl FieldIdResolver for InstallationFieldIdResolver {
    /// Refuses a tracker without an installation before any request, then mints one token for
    /// the tracker's repository. Each name is read from `issue`'s field values, then from the
    /// repository's issue fields and then the organisation listing of `account`, both read
    /// through a client for `account` when it is not the locator's owner. Sources that do not
    /// show the field, which is also what a source refused to the token gives, fall through to
    /// `None`, or to the issue read's error.
    fn resolve<'a>(
        &'a self,
        tracker: &'a Tracker,
        account: &'a Login,
        issue: Option<IssueNumber>,
        names: &'a [String],
    ) -> FieldIdRead<'a> {
        Box::pin(async move {
            let installation = tracker
                .installation_id
                .as_ref()
                .ok_or(FieldIdReadError::NoInstallation)?;
            let Some((owner, name)) = tracker.locator.split_once('/') else {
                return Err(FieldIdReadError::Client(ClientError::InvalidName {
                    what: "repository",
                    value: tracker.locator.clone(),
                }));
            };
            let issues = self.client(owner, name).map_err(FieldIdReadError::Client)?;
            let listing = if account.0.eq_ignore_ascii_case(owner) {
                None
            } else {
                Some(
                    self.client(&account.0, name)
                        .map_err(FieldIdReadError::Client)?,
                )
            };
            let token = self
                .tokens
                .token_for_installation(installation, owner, name, &FieldClient::permissions())
                .await
                .map_err(FieldIdReadError::Token)?;
            let pass = issues.pass(&token);
            let listing_pass = listing.as_ref().map(|client| client.pass(&token));
            let listing_pass = listing_pass.as_ref().unwrap_or(&pass);
            let mut resolved = Resolved::new();
            for field in names {
                let from_issue = match &issue {
                    Some(issue) => pass.issue_field_id(issue.clone(), field).await,
                    None => Ok(None),
                };
                let result = match from_issue {
                    Ok(Some(id)) => Ok(Some(id)),
                    from_issue => match listing_pass.field_id(field).await {
                        Ok(id) => Ok(Some(id)),
                        Err(FieldError::Field(FieldFinding::FieldMissing)) => from_issue,
                        Err(error) => Err(error),
                    },
                };
                resolved.insert(field.clone(), result);
            }
            Ok(resolved)
        })
    }
}

/// The field-id cache: the `field_ids` table on `pool`, resolving misses through `resolver`.
#[derive(Clone)]
pub struct FieldIdCache {
    pool: Pool,
    resolver: Arc<dyn FieldIdResolver>,
}

impl fmt::Debug for FieldIdCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldIdCache").finish_non_exhaustive()
    }
}

impl FieldIdCache {
    /// The cache on `pool`, resolving misses through `resolver`.
    pub fn new(pool: Pool, resolver: Arc<dyn FieldIdResolver>) -> Self {
        Self { pool, resolver }
    }

    /// The ids of the field-mode names of `mapping`, the mapping document `project`'s `tracker`
    /// names, at the settings commit `commit`.
    ///
    /// A name stored at `commit` is served from the table. Every other one is a miss, and all
    /// misses are resolved in one call to the resolver, from `issue` or else from the tracker's
    /// highest admitted item, and stored at `commit`. A name not resolved is reported, logged and
    /// not stored. A table that cannot be read counts every name as a miss, and an id that cannot
    /// be stored is returned all the same. A mapping that does not type is the error, before any
    /// read or request.
    pub async fn ids(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        mapping: &MappingDocument,
        commit: &RevId,
        issue: Option<IssueNumber>,
    ) -> Result<FieldIds, mintswarm_config::Error> {
        let names: Vec<String> = field_mode_names(mapping)?.into_iter().collect();
        let account = field_account(tracker);
        let mut ids = FieldIds::default();
        if names.is_empty() {
            return Ok(ids);
        }
        match self
            .current(project, tracker, &account, &names, commit)
            .await
        {
            Ok(current) => ids.ids = current,
            Err(error) => {
                tracing::warn!(
                    project = %project.0,
                    tracker = %tracker.tracker_key,
                    error = %error,
                    "the field-id cache could not be read"
                );
            }
        }
        let misses: Vec<String> = names
            .into_iter()
            .filter(|name| !ids.ids.contains_key(name))
            .collect();
        if misses.is_empty() {
            return Ok(ids);
        }
        let issue = match issue {
            Some(issue) => Some(issue),
            None => self.admitted_issue(project, tracker).await,
        };
        let resolved: BTreeMap<String, Result<Option<u64>, Unresolved>> = match self
            .resolver
            .resolve(tracker, &account, issue, &misses)
            .await
        {
            Ok(resolved) => resolved
                .into_iter()
                .map(|(name, result)| {
                    let result = result.map_err(|error| Unresolved::Failed {
                        detail: error.to_string(),
                    });
                    (name, result)
                })
                .collect(),
            Err(error) => {
                let reason = match error {
                    FieldIdReadError::NoInstallation => Unresolved::NoInstallation,
                    error => Unresolved::Failed {
                        detail: error_chain(&error),
                    },
                };
                misses
                    .iter()
                    .map(|name| (name.clone(), Err(reason.clone())))
                    .collect()
            }
        };
        let mut found = BTreeMap::new();
        for name in misses {
            let outcome = match resolved.get(&name) {
                Some(Ok(Some(id))) => Ok(*id),
                Some(Ok(None)) | None => Err(Unresolved::NotFound),
                Some(Err(reason)) => Err(reason.clone()),
            };
            match outcome {
                Ok(id) => {
                    found.insert(name, id);
                }
                Err(reason) => {
                    tracing::warn!(
                        project = %project.0,
                        tracker = %tracker.tracker_key,
                        field = %name,
                        reason = %reason,
                        "a field id is unresolved"
                    );
                    ids.unresolved.insert(name, reason);
                }
            }
        }
        if !found.is_empty()
            && let Err(error) = self.store(project, tracker, &account, &found, commit).await
        {
            tracing::warn!(
                project = %project.0,
                tracker = %tracker.tracker_key,
                error = %error,
                "resolved field ids could not be stored"
            );
        }
        ids.ids.extend(found);
        Ok(ids)
    }

    /// Drops the entry of the field `name` of `project`'s `tracker` while it holds `id`, when
    /// `error`, which a write with `id` gave, calls for resolving the id again
    /// ([`FieldError::should_resolve_again`]), so the next lookup resolves it.
    pub async fn forget_on(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        name: &str,
        id: u64,
        error: &FieldError,
    ) {
        if !error.should_resolve_again() {
            return;
        }
        let account = field_account(tracker);
        let result = async {
            let tx = PgTx::begin(&self.pool)
                .await
                .map_err(FieldIdStoreError::Tx)?;
            if let Err(error) = store::forget(&tx, project, tracker.kind, &account, name, id).await
            {
                let _ = tx.rollback().await;
                return Err(error);
            }
            tx.commit().await.map_err(FieldIdStoreError::Tx)
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(
                project = %project.0,
                tracker = %tracker.tracker_key,
                field = %name,
                error = %error,
                "a refused field id could not be forgotten"
            );
        }
    }

    /// The stored ids of `names` at `commit`, in a transaction it rolls back.
    async fn current(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        account: &Login,
        names: &[String],
        commit: &RevId,
    ) -> Result<BTreeMap<String, u64>, FieldIdStoreError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(FieldIdStoreError::Tx)?;
        let current = store::current(&tx, project, tracker.kind, account, names, commit).await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        current
    }

    /// The tracker's highest admitted item, `None` when it has none or the table cannot be read.
    async fn admitted_issue(&self, project: &ProjectId, tracker: &Tracker) -> Option<IssueNumber> {
        let read = async {
            let tx = PgTx::begin(&self.pool)
                .await
                .map_err(FieldIdStoreError::Tx)?;
            let issue = store::admitted_issue(&tx, project, &tracker.locator).await;
            let _ = tx.rollback().await;
            issue
        }
        .await;
        match read {
            Ok(issue) => issue.map(IssueNumber),
            Err(error) => {
                tracing::warn!(
                    project = %project.0,
                    tracker = %tracker.tracker_key,
                    error = %error,
                    "the tracker's admitted items could not be read"
                );
                None
            }
        }
    }

    /// Stores each of `found` at `commit`, in one transaction.
    async fn store(
        &self,
        project: &ProjectId,
        tracker: &Tracker,
        account: &Login,
        found: &BTreeMap<String, u64>,
        commit: &RevId,
    ) -> Result<(), FieldIdStoreError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(FieldIdStoreError::Tx)?;
        for (name, id) in found {
            if let Err(error) =
                store::upsert(&tx, project, tracker.kind, account, name, *id, commit).await
            {
                let _ = tx.rollback().await;
                return Err(error);
            }
        }
        tx.commit().await.map_err(FieldIdStoreError::Tx)
    }
}

/// `error` and its sources, joined by `: `.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use mintswarm_config::{MappingDocument, REQUIRED_OPTIONS};
    use mintswarm_rules::plan_decision::envelope::BANDS;
    use serde_json::{Value, json};

    use super::{FieldShape, field_mode_fields, field_mode_names};

    /// A mapping document of `value`.
    fn document(value: Value) -> MappingDocument {
        serde_json::from_value(value).expect("a mapping document")
    }

    fn single(options: &[&str]) -> FieldShape {
        FieldShape::SingleSelect(options.iter().map(|option| (*option).to_owned()).collect())
    }

    fn bands() -> FieldShape {
        FieldShape::SingleSelect(BANDS.iter().map(|band| band.0.to_owned()).collect())
    }

    /// The flat state on the field `msw-state`, over the required options.
    fn flat_state() -> Value {
        let options: Vec<Value> = REQUIRED_OPTIONS
            .iter()
            .map(|name| json!({ "name": name }))
            .collect();
        json!({ "source": "field", "field": "msw-state", "label": "msw-state:{option}", "status": "off", "options": options })
    }

    #[test]
    fn every_field_mode_section_gives_its_field_and_shape() {
        let mapping = document(json!({
            "state": flat_state(),
            "plan_verdict": { "source": "field", "field": "msw-plan", "label": "msw-plan:{option}" },
            "decomp_verdict": { "source": "field", "field": "msw-decomp", "label": "msw-decomp:{option}" },
            "short_title": { "source": "field", "field": "msw-short-title", "label": "msw-short-title:{option}" },
            "components": { "source": "field", "field": "Component", "label": "component:{option}" },
            "fields": {
                "size": {
                    "source": "field", "field": "Effort", "label": "effort:{option}", "default": "M",
                    "options": {
                        "XS": { "range": "XS" }, "S": { "range": "S" }, "M": { "range": "M" },
                        "L": { "range": "L" }, "XL": { "range": "XL" }, "2XL": { "range": "2XL" },
                        "3XL": { "range": "3XL" }, "4XL": { "range": "4XL" },
                    },
                },
                "priority": {
                    "source": "field", "field": "Priority", "label": "priority:{option}", "default": "medium",
                    "options": {
                        "High": { "range": "high", "write": false },
                        "Medium": { "range": "medium", "write": false },
                        "Low": { "range": "low", "write": false },
                        "Urgent": { "range": "urgent", "write": false },
                    },
                },
            },
        }));
        let fields = field_mode_fields(&mapping).expect("the mapping types");
        let mut expected = BTreeMap::new();
        expected.insert("msw-state".to_owned(), single(&REQUIRED_OPTIONS));
        expected.insert("msw-plan".to_owned(), bands());
        expected.insert("msw-decomp".to_owned(), bands());
        expected.insert("msw-short-title".to_owned(), FieldShape::Text);
        let FieldShape::SingleSelect(effort) = &fields["Effort"] else {
            panic!("Effort is a single select: {fields:?}");
        };
        let mut effort = effort.clone();
        effort.sort();
        let mut sizes = vec!["XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL"];
        sizes.sort_unstable();
        assert_eq!(effort, sizes);
        let FieldShape::SingleSelect(priority) = &fields["Priority"] else {
            panic!("Priority is a single select: {fields:?}");
        };
        assert_eq!(priority.len(), 4, "{priority:?}");
        for name in ["Effort", "Priority"] {
            expected.insert(name.to_owned(), fields[name].clone());
        }
        assert_eq!(fields, expected);
        assert!(!fields.contains_key("Component"), "{fields:?}");
        let names = field_mode_names(&mapping).expect("the mapping types");
        assert!(names.contains("Component"));
        assert_eq!(names.len(), fields.len() + 1);
    }

    #[test]
    fn a_section_form_state_gives_its_options_in_lifecycle_order_then_the_extra() {
        let mapping = document(json!({
            "state": {
                "source": "field", "field": "msw-state", "label": "msw-state:{option}", "status": "off",
                "states": { "queued": { "option": "waiting" } },
                "extra": [{ "name": "plan approved" }],
            },
        }));
        let fields = field_mode_fields(&mapping).expect("the mapping types");
        let FieldShape::SingleSelect(options) = &fields["msw-state"] else {
            panic!("the state is a single select: {fields:?}");
        };
        assert!(options.contains(&"waiting".to_owned()), "{options:?}");
        assert!(!options.contains(&"queued".to_owned()), "{options:?}");
        assert_eq!(options.last().map(String::as_str), Some("plan approved"));
        assert_eq!(fields.len(), 1, "{fields:?}");
    }

    #[test]
    fn labels_mode_and_off_give_no_field() {
        let mapping = document(json!({
            "state": {
                "source": "labels", "label": "s:{option}", "status": "off",
                "options": REQUIRED_OPTIONS.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
            },
            "plan_verdict": { "source": "labels", "label": "plan:{option}" },
            "short_title": { "source": "labels", "label": "title:{option}" },
            "components": { "source": "labels", "label": "component:{name}" },
            "fields": {
                "size": { "source": "off" },
                "priority": {
                    "source": "labels", "label": "priority:{option}", "default": "medium",
                    "options": {
                        "High": { "range": "high" }, "Medium": { "range": "medium" },
                        "Low": { "range": "low" }, "Urgent": { "range": "urgent" },
                    },
                },
            },
        }));
        assert!(
            field_mode_fields(&mapping)
                .expect("the mapping types")
                .is_empty()
        );
        assert!(
            field_mode_names(&mapping)
                .expect("the mapping types")
                .is_empty()
        );
    }

    #[test]
    fn two_verdicts_on_one_field_give_it_the_bands_once() {
        let mapping = document(json!({
            "plan_verdict": { "source": "field", "field": "Verdict", "label": "verdict:{option}" },
            "decomp_verdict": { "source": "field", "field": "Verdict", "label": "verdict:{option}" },
        }));
        let fields = field_mode_fields(&mapping).expect("the mapping types");
        assert_eq!(fields.get("Verdict"), Some(&bands()));
    }
}
