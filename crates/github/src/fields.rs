//! Reads and writes of a role's field on GitHub issues, design §4.3 and §4.6: issue fields by
//! id, or one label per option.
//!
//! A field is configured by name only; the caller resolves its id (for example with
//! [`FieldPass::field_id`], which reads the repository's issue fields, then the organisation's,
//! and shares the client's pause after a rate limit) and passes it to each read and write, and
//! resolves it again when an error calls for it. A caller may
//! also learn the id from an issue that shows the field, with [`FieldPass::issue_field_id`], which
//! reads the same response the pass's reads use.
//!
//! A [`FieldClient`] is bound to one repository and keeps an ETag cache across passes. A
//! [`FieldPass`] is one pass over issues with one token: every role of an issue is read from one
//! response per resource, and the next pass revalidates it with `If-None-Match`. Field-class
//! refusals become [`FieldError::Field`] and every other refusal [`FieldError::Refused`], in
//! [`classify`] only; transient failures are the retry layer's, and end in
//! [`FieldError::Exhausted`] when its retries run out.
//!
//! A client made [`with_user_refusals`](FieldClient::with_user_refusals), for writes a person
//! makes with their user token, classifies every reply of its passes, reads and writes alike, with
//! three refusal forms of its own: a 401, a 403, and a 404 that names neither an option nor a
//! field. [`FieldClient::refusal`] reads them back as a [`FieldRefusal`]. Every other reply is
//! classified as any client classifies it, and a client without the mode never has the forms.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::Mutex;

use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldRead, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::retry::RetryPolicy;

use crate::catalogue::field_id_by_name;
use crate::etag::{ETAG_CACHE_LIMIT, EtagCache};
use crate::rest::{ClientError, Reply, Rest, check_names, error_text, path_segment};
use crate::secret::Token;
use crate::token::Permissions;

/// The per-issue resources a pass reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Resource {
    /// `issues/{n}/issue-field-values`.
    FieldValues,
    /// `issues/{n}`, for its labels.
    Issue,
}

type Key = (u64, Resource);

/// How GitHub refused a call of a client made
/// [`with_user_refusals`](FieldClient::with_user_refusals), as [`FieldClient::refusal`] reads it
/// back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldRefusal {
    /// A 401: GitHub no longer takes the token.
    Unauthorised,
    /// A 403 that is not a rate limit.
    Forbidden,
    /// A 404 whose text names neither an option nor a field.
    NotFound,
}

/// Which refusal forms [`classify_with`] gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusals {
    /// The forms every client has.
    Plain,
    /// The forms of a person's user token as well: a 401, a 403 and a plain 404 are each
    /// [`FieldError::Refused`] with a text of its own.
    User,
}

/// The text of a user-mode 401 after its endpoint.
const UNAUTHORISED: &str = "401 unauthorised";
/// The text of a user-mode 403 after its endpoint.
const FORBIDDEN: &str = "403 forbidden";
/// The text of a user-mode plain 404 after its endpoint.
const NOT_FOUND: &str = "404 not found";

/// Reads and writes role fields on the issues of one repository.
#[derive(Debug)]
pub struct FieldClient {
    rest: Rest,
    owner: String,
    repo: String,
    /// The last ETag and body of each issue's resources, kept across passes.
    etags: Mutex<EtagCache<Key>>,
    /// The refusal forms its passes classify replies with.
    refusals: Refusals,
}

impl FieldClient {
    /// A client for `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)), retrying with the default [`RetryPolicy`] and
    /// pausing every later call after a rate limit that names a wait.
    pub fn new(api_base: &str, owner: &str, repo: &str) -> Result<Self, ClientError> {
        check_names(owner, repo)?;
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            etags: Mutex::new(EtagCache::new(ETAG_CACHE_LIMIT)),
            refusals: Refusals::Plain,
        })
    }

    /// The client for writes a person makes with their user token: every reply its passes
    /// classify, the reads a write makes first among them, gives a 401, a 403 or a 404 that names
    /// neither an option nor a field as a refusal [`refusal`](Self::refusal) reads back.
    #[must_use]
    pub fn with_user_refusals(mut self) -> Self {
        self.refusals = Refusals::User;
        self
    }

    /// The refusal `error` is, when this client was made
    /// [`with_user_refusals`](Self::with_user_refusals) and `error` is one of its three forms;
    /// `None` for anything else, and always for a client without the mode.
    pub fn refusal(&self, error: &FieldError) -> Option<FieldRefusal> {
        if self.refusals != Refusals::User {
            return None;
        }
        let FieldError::Refused(detail) = error else {
            return None;
        };
        [
            (UNAUTHORISED, FieldRefusal::Unauthorised),
            (FORBIDDEN, FieldRefusal::Forbidden),
            (NOT_FOUND, FieldRefusal::NotFound),
        ]
        .into_iter()
        .find(|(text, _)| detail.ends_with(&format!(": {text}")))
        .map(|(_, refusal)| refusal)
    }

    /// The client retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The permissions a token for its passes asks for, from its
    /// [`TokenClient`](crate::TokenClient): writing issues, and reading the repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::write(["issues"]).and(Permissions::read(["metadata"]))
    }

    /// A pass over issues with `token`, which must allow what the pass does: reading issues and
    /// their fields, and writing them for [`FieldPass::set_field`].
    pub fn pass(&self, token: &Token) -> FieldPass<'_> {
        FieldPass {
            client: self,
            token: token.clone(),
            memo: Mutex::new(HashMap::new()),
        }
    }

    fn issue_path(&self, issue: u64) -> String {
        format!("/repos/{}/{}/issues/{issue}", self.owner, self.repo)
    }

    fn path(&self, issue: u64, resource: Resource) -> String {
        match resource {
            Resource::FieldValues => format!("{}/issue-field-values", self.issue_path(issue)),
            Resource::Issue => self.issue_path(issue),
        }
    }
}

/// One pass over issues: each issue's resources are fetched at most once, and every read of the
/// pass is served from that response.
#[derive(Debug)]
pub struct FieldPass<'a> {
    client: &'a FieldClient,
    token: Token,
    memo: Mutex<HashMap<Key, Arc<Value>>>,
}

impl FieldPass<'_> {
    /// The value of the role's field on `issue`.
    ///
    /// `field_id` is the id the caller resolved from the field's name; labels mode ignores it,
    /// and a field-mode read without one is `field_missing`, before any request.
    /// A field-mode value whose field has the mapped name but another id is
    /// `field_recreated`; [`FieldError::should_resolve_again`] tells the caller to resolve the
    /// id again by name.
    pub async fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        field_id: Option<u64>,
    ) -> Result<FieldRead, FieldError> {
        match &field.source {
            FieldSource::Field { name } => {
                let field_id = resolved(field_id)?;
                let entries = self.fetch(issue.0, Resource::FieldValues).await?;
                let endpoint = format!("GET {}", self.client.path(issue.0, Resource::FieldValues));
                resolve_values(&entries, name, field_id, &field.options, &endpoint)
            }
            FieldSource::Labels { label } => {
                let pattern = checked_pattern(label)?;
                let labels = self.labels(issue.0).await?;
                resolve_labels(&labels, &pattern, &field.options)
            }
        }
    }

    /// The id of the field named `name` as `issue`'s `issue-field-values` show it: the
    /// `issue_field_id` of the first entry whose `issue_field_name` is `name`, or `None` when no
    /// entry has that name.
    ///
    /// It reads the pass's copy of the values, so a later [`read_field`](Self::read_field) of the
    /// issue in the same pass sends no second request.
    pub async fn issue_field_id(
        &self,
        issue: IssueNumber,
        name: &str,
    ) -> Result<Option<u64>, FieldError> {
        let entries = self.fetch(issue.0, Resource::FieldValues).await?;
        let entries = entries.as_array().ok_or_else(|| {
            FieldError::Transport(format!(
                "GET {}: not the expected JSON",
                self.client.path(issue.0, Resource::FieldValues)
            ))
        })?;
        Ok(entries
            .iter()
            .find(|entry| entry.get("issue_field_name").and_then(Value::as_str) == Some(name))
            .and_then(|entry| entry.get("issue_field_id").and_then(Value::as_u64)))
    }

    /// The id of the field named `name`: from the issue fields of the client's repository, or
    /// else from those of the organisation that owns it, or `field_missing` when neither has a
    /// field of that name.
    ///
    /// It is read afresh on each call, through the client the pass's other requests go through, so
    /// one pause after a rate limit holds for all of them.
    pub async fn field_id(&self, name: &str) -> Result<u64, FieldError> {
        field_id_by_name(
            &self.client.rest,
            &self.token,
            &self.client.owner,
            &self.client.repo,
            name,
            self.client.refusals,
        )
        .await
    }

    /// The raw value of the field named `name` on `issue`: the first entry of its
    /// `issue-field-values` whose `issue_field_name` is `name` gives its single-select option's
    /// name, or else its text `value`. `None` when no entry has that name or its value is empty.
    ///
    /// It reads the pass's copy of the values, revalidated with the client's ETag cache, so
    /// further reads of the issue in the same pass send no second request.
    pub async fn read_named(
        &self,
        issue: IssueNumber,
        name: &str,
    ) -> Result<Option<String>, FieldError> {
        let entries = self.fetch(issue.0, Resource::FieldValues).await?;
        let entries = entries.as_array().ok_or_else(|| {
            FieldError::Transport(format!(
                "GET {}: not the expected JSON",
                self.client.path(issue.0, Resource::FieldValues)
            ))
        })?;
        Ok(named_value(entries, name))
    }

    /// Sets the role's field on `issue` to the option `option`, or clears it for `None`.
    ///
    /// `field_id` is the id the caller resolved from the field's name, as for
    /// [`read_field`](Self::read_field).
    /// An option the map does not list is refused with `option_unmapped` before any request,
    /// as is a label pattern without `{option}` with `field_missing`.
    /// A write GitHub refuses, or answers with another value, is `write_rejected`, and one whose
    /// answer shows the mapped name under another id is `field_recreated`; both call for
    /// resolving the id again ([`FieldError::should_resolve_again`]).
    pub async fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        field_id: Option<u64>,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        if let Some(name) = option
            && !field.options.iter().any(|known| known == name)
        {
            return Err(FieldError::Field(FieldFinding::OptionUnmapped));
        }
        match &field.source {
            FieldSource::Field { name } => {
                let field_id = resolved(field_id)?;
                self.write_value(issue.0, name, field_id, &field.options, option)
                    .await?;
            }
            FieldSource::Labels { label } => {
                let pattern = checked_pattern(label)?;
                self.write_labels(issue.0, &pattern, option).await?;
            }
        }
        self.forget(issue.0).await;
        Ok(())
    }

    async fn write_value(
        &self,
        issue: u64,
        name: &str,
        field_id: u64,
        options: &[String],
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        let path = self.client.path(issue, Resource::FieldValues);
        let Some(value) = option else {
            let reply = self
                .client
                .rest
                .delete(&clear_path(&path, field_id), &self.token)
                .await?;
            // A 404 after an attempt that may have landed is that attempt's clear.
            let gone = reply.status == StatusCode::NOT_FOUND && reply.after_ambiguous;
            return if reply.status.is_success() || gone {
                Ok(())
            } else {
                Err(self.classify(&reply, Op::Write))
            };
        };
        let body = serde_json::json!({
            "issue_field_values": [{"field_id": field_id, "value": value}],
        });
        // Setting a field to a value leaves it at that value however often it is repeated.
        let reply = self
            .client
            .rest
            .post_idempotent(&path, &self.token, &body)
            .await?;
        if !reply.status.is_success() {
            return Err(self.classify(&reply, Op::Write));
        }
        // Whatever the answer holds other than the value written, recreated field aside, is a
        // rejected write, so the caller resolves the field again.
        match resolve_values(&reply.json()?, name, field_id, options, &reply.endpoint) {
            Ok(FieldRead::Value(got)) if got.name == value => Ok(()),
            Err(
                error @ (FieldError::Transport(_)
                | FieldError::Refused(_)
                | FieldError::Exhausted(_)
                | FieldError::Field(FieldFinding::FieldRecreated)),
            ) => Err(error),
            _ => Err(FieldError::Field(FieldFinding::WriteRejected)),
        }
    }

    async fn write_labels(
        &self,
        issue: u64,
        pattern: &Pattern<'_>,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        // Only the role's labels are touched, so labels others changed since the pass's copy
        // was fetched stay as they are. The target is added before the others are removed: a
        // write cut short leaves a conflict to see, never a lost value.
        let mut present = false;
        let mut stale = Vec::new();
        for label in self.labels(issue).await? {
            let Some(found) = pattern.option_of(&label) else {
                continue;
            };
            if !present && option.is_some_and(|option| option.eq_ignore_ascii_case(found)) {
                present = true;
            } else {
                stale.push(label);
            }
        }
        let labels_path = format!("{}/labels", self.client.issue_path(issue));
        if let Some(option) = option.filter(|_| !present) {
            let body = serde_json::json!({ "labels": [pattern.label(option)] });
            // Adding a label the issue already has leaves its labels as they are, so a repeat
            // adds nothing.
            let reply = self
                .client
                .rest
                .post_idempotent(&labels_path, &self.token, &body)
                .await?;
            if !reply.status.is_success() {
                return Err(self.classify(&reply, Op::Write));
            }
        }
        for label in stale {
            let path = format!("{labels_path}/{}", path_segment(&label));
            let reply = self.client.rest.delete(&path, &self.token).await?;
            // A label someone else removed meanwhile, or an earlier attempt that may have landed
            // removed, is already where the write wants it.
            let gone = reply.status == StatusCode::NOT_FOUND
                && (reply.after_ambiguous
                    || error_text(&reply.body).contains("label does not exist"));
            if !reply.status.is_success() && !gone {
                return Err(self.classify(&reply, Op::Write));
            }
        }
        Ok(())
    }

    /// The names of `issue`'s labels, from the pass's copy of the issue.
    async fn labels(&self, issue: u64) -> Result<Vec<String>, FieldError> {
        let body = self.fetch(issue, Resource::Issue).await?;
        let bad = || {
            FieldError::Transport(format!(
                "GET {}: not the expected JSON",
                self.client.path(issue, Resource::Issue)
            ))
        };
        body.get("labels")
            .and_then(Value::as_array)
            .ok_or_else(bad)?
            .iter()
            .map(|label| match label {
                Value::String(name) => Some(name.clone()),
                other => other.get("name").and_then(Value::as_str).map(str::to_owned),
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(bad)
    }

    /// The pass's copy of an issue's resource: fetched once per pass, revalidated against the
    /// client's ETag cache.
    async fn fetch(&self, issue: u64, resource: Resource) -> Result<Arc<Value>, FieldError> {
        let key = (issue, resource);
        let mut memo = self.memo.lock().await;
        if let Some(body) = memo.get(&key) {
            return Ok(Arc::clone(body));
        }
        let cached = self.client.etags.lock().await.get(&key);
        let path = self.client.path(issue, resource);
        let reply = self
            .client
            .rest
            .get(
                &path,
                &self.token,
                cached.as_ref().map(|(etag, _)| etag.as_str()),
            )
            .await?;
        let body = if reply.status == StatusCode::NOT_MODIFIED {
            let (_, body) = cached.ok_or_else(|| {
                FieldError::Transport(format!("{}: 304 with nothing cached", reply.endpoint))
            })?;
            body
        } else if reply.status.is_success() {
            let body = Arc::new(reply.json()?);
            let mut etags = self.client.etags.lock().await;
            match reply.etag {
                Some(etag) => etags.insert(key, etag, Arc::clone(&body)),
                None => etags.remove(&key),
            }
            body
        } else {
            return Err(self.classify(&reply, Op::Read));
        };
        memo.insert(key, Arc::clone(&body));
        Ok(body)
    }

    /// A reply that is not a success, classified with the client's refusal forms.
    fn classify(&self, reply: &Reply, op: Op) -> FieldError {
        classify_with(reply, op, self.client.refusals)
    }

    /// Drops what this pass and the client hold for `issue`, after a write changed it.
    async fn forget(&self, issue: u64) {
        let mut memo = self.memo.lock().await;
        let mut etags = self.client.etags.lock().await;
        for resource in [Resource::FieldValues, Resource::Issue] {
            memo.remove(&(issue, resource));
            etags.remove(&(issue, resource));
        }
    }
}

/// The raw value of the field named `name` among `entries`, an issue's field values as a single
/// read and an issue listing both give them: the first entry of that name gives its single-select
/// option's name, or else its text `value`. `None` when no entry has the name or its value is
/// empty.
fn named_value(entries: &[Value], name: &str) -> Option<String> {
    let entry = entries
        .iter()
        .find(|entry| entry.get("issue_field_name").and_then(Value::as_str) == Some(name))?;
    entry
        .get("single_select_option")
        .and_then(|option| option.get("name"))
        .and_then(Value::as_str)
        .or_else(|| entry.get("value").and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The raw value of every set field among `entries`, by its name, each as [`named_value`] reads
/// it.
pub(crate) fn named_values(entries: &[Value]) -> BTreeMap<String, String> {
    entries
        .iter()
        .filter_map(|entry| entry.get("issue_field_name").and_then(Value::as_str))
        .filter_map(|name| Some((name.to_owned(), named_value(entries, name)?)))
        .collect()
}

/// The resolved id of a field-mode role, or `field_missing` when the caller has none, so it
/// resolves the id by the field's name ([`FieldError::should_resolve_again`]).
fn resolved(field_id: Option<u64>) -> Result<u64, FieldError> {
    field_id.ok_or(FieldError::Field(FieldFinding::FieldMissing))
}

/// The path a DELETE clears a field on an issue at, given the issue's `issue-field-values` path.
fn clear_path(values_path: &str, field_id: u64) -> String {
    format!("{values_path}/{field_id}")
}

/// Resolves a field against an issue's `issue-field-values` entries: the entry with the field's
/// id gives the value; failing that, an entry with the field's name but another id means the
/// field was recreated.
fn resolve_values(
    entries: &Value,
    name: &str,
    field_id: u64,
    options: &[String],
    endpoint: &str,
) -> Result<FieldRead, FieldError> {
    let entries = entries
        .as_array()
        .ok_or_else(|| FieldError::Transport(format!("{endpoint}: not the expected JSON")))?;
    if let Some(entry) = entries
        .iter()
        .find(|entry| entry.get("issue_field_id").and_then(Value::as_u64) == Some(field_id))
    {
        let option = entry.get("single_select_option");
        let value = option
            .and_then(|option| option.get("name"))
            .and_then(Value::as_str)
            .or_else(|| entry.get("value").and_then(Value::as_str))
            .unwrap_or_default();
        if value.is_empty() {
            return Ok(FieldRead::Unset);
        }
        if !options.iter().any(|known| known == value) {
            return Err(FieldError::Field(FieldFinding::OptionUnmapped));
        }
        return Ok(FieldRead::Value(FieldValue {
            field_id: Some(field_id),
            option_id: option
                .and_then(|option| option.get("id"))
                .and_then(Value::as_u64),
            name: value.to_owned(),
        }));
    }
    if entries
        .iter()
        .any(|entry| entry.get("issue_field_name").and_then(Value::as_str) == Some(name))
    {
        return Err(FieldError::Field(FieldFinding::FieldRecreated));
    }
    Ok(FieldRead::Unset)
}

/// Resolves a labels-mode role against an issue's labels.
fn resolve_labels(
    labels: &[String],
    pattern: &Pattern<'_>,
    options: &[String],
) -> Result<FieldRead, FieldError> {
    let mut values: Vec<(FieldValue, bool)> = labels
        .iter()
        .filter_map(|label| pattern.option_of(label))
        .map(|found| {
            let mapped = options
                .iter()
                .find(|known| known.eq_ignore_ascii_case(found));
            let name = mapped.map_or(found, String::as_str).to_owned();
            (
                FieldValue {
                    field_id: None,
                    option_id: None,
                    name,
                },
                mapped.is_some(),
            )
        })
        .collect();
    match values.len() {
        0 => Ok(FieldRead::Unset),
        1 => match values.pop() {
            Some((value, true)) => Ok(FieldRead::Value(value)),
            _ => Err(FieldError::Field(FieldFinding::OptionUnmapped)),
        },
        _ => Ok(FieldRead::Conflict(
            values.into_iter().map(|(value, _)| value).collect(),
        )),
    }
}

/// The domain's labels-mode matcher, shared so the edge and [`read_labels`] agree on R3.
///
/// [`read_labels`]: mintswarm_domain::field::read_labels
pub(crate) use mintswarm_domain::field::LabelPattern as Pattern;

/// The pattern's parts, or `field_missing` when it does not hold `{option}` exactly once: such a
/// pattern names no option, so the role maps no field.
pub(crate) fn checked_pattern(pattern: &str) -> Result<Pattern<'_>, FieldError> {
    Pattern::new(pattern).ok_or(FieldError::Field(FieldFinding::FieldMissing))
}

/// Whether a request read or wrote, for [`classify_with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Read,
    Write,
}

/// The error for a reply that is not a success: the only place statuses become errors. Rate
/// limits and server errors never get here, as the retry layer retries them and ends in
/// [`FieldError::Exhausted`]; a server error that did would be [`FieldError::Transport`]. Any
/// other status is GitHub's final answer, [`FieldError::Refused`].
pub(crate) fn classify(reply: &Reply, op: Op) -> FieldError {
    classify_with(reply, op, Refusals::Plain)
}

/// The error for a reply that is not a success, as [`classify`] gives it, with the refusal forms
/// of `refusals`: with [`Refusals::User`], a 401, a 403 and a 404 that names neither an option
/// nor a field are each [`FieldError::Refused`] with a text of its own, on a read and a write
/// alike. Every other reply is classified as with [`Refusals::Plain`].
pub(crate) fn classify_with(reply: &Reply, op: Op, refusals: Refusals) -> FieldError {
    let detail = || format!("{}: {}", reply.endpoint, reply.status);
    let text = error_text(&reply.body);
    let user = |form: &str| FieldError::Refused(format!("{}: {form}", reply.endpoint));
    match reply.status.as_u16() {
        404 | 422 if text.contains("option") => FieldError::Field(FieldFinding::OptionMissing),
        404 | 422 if text.contains("field") => FieldError::Field(FieldFinding::FieldMissing),
        401 if refusals == Refusals::User => user(UNAUTHORISED),
        403 if refusals == Refusals::User => user(FORBIDDEN),
        404 if refusals == Refusals::User => user(NOT_FOUND),
        422 if op == Op::Write => FieldError::Field(FieldFinding::WriteRejected),
        403 => FieldError::Field(match op {
            Op::Write => FieldFinding::WriteRejected,
            Op::Read => FieldFinding::FieldMissing,
        }),
        _ if reply.status.is_server_error() => FieldError::Transport(detail()),
        _ => FieldError::Refused(detail()),
    }
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;

    use mintswarm_domain::field::{FieldError, FieldFinding};

    use std::sync::Arc;

    use super::{
        FieldClient, FieldRefusal, Op, Pattern, Refusals, Resource, checked_pattern, classify,
        classify_with,
    };
    use crate::etag::EtagCache;
    use crate::rest::Reply;

    fn reply(status: u16, body: &str) -> Reply {
        Reply {
            endpoint: String::from("POST /repos/o/r/issues/7/issue-field-values"),
            status: StatusCode::from_u16(status).unwrap(),
            etag: None,
            rate_limited: false,
            retry_after: None,
            reset_wait: None,
            resource: crate::observe::RateResource::Core,
            next_page: None,
            date: None,
            body: body.as_bytes().to_vec(),
            after_ambiguous: false,
        }
    }

    fn field(finding: FieldFinding) -> FieldError {
        FieldError::Field(finding)
    }

    fn is_transport(error: &FieldError) -> bool {
        matches!(error, FieldError::Transport(_))
    }

    fn is_refused(error: &FieldError) -> bool {
        matches!(error, FieldError::Refused(_))
    }

    #[test]
    fn server_errors_that_reach_it_are_transport() {
        // The retry layer keeps them away; one that got here would still not be drift.
        for op in [Op::Read, Op::Write] {
            for status in [500, 502, 503] {
                assert!(is_transport(&classify(&reply(status, ""), op)));
            }
        }
        let error = classify(&reply(502, ""), Op::Write);
        assert_eq!(
            error.to_string(),
            "transport error: POST /repos/o/r/issues/7/issue-field-values: 502 Bad Gateway"
        );
    }

    #[test]
    fn options_are_checked_before_fields() {
        let body = r#"{"message":"Validation Failed","errors":[
            {"field":"value","message":"Option 'XXL' does not exist for field Effort"}]}"#;
        assert_eq!(
            classify(&reply(422, body), Op::Write),
            field(FieldFinding::OptionMissing)
        );
        assert_eq!(
            classify(&reply(404, r#"{"message":"Field not found"}"#), Op::Read),
            field(FieldFinding::FieldMissing)
        );
        let body = r#"{"message":"Validation Failed","errors":[{"field":"field_id"}]}"#;
        assert_eq!(
            classify(&reply(422, body), Op::Write),
            field(FieldFinding::FieldMissing)
        );
    }

    #[test]
    fn other_refusals_split_by_status_and_operation() {
        let body = r#"{"message":"Validation Failed"}"#;
        assert_eq!(
            classify(&reply(422, body), Op::Write),
            field(FieldFinding::WriteRejected)
        );
        assert!(is_refused(&classify(&reply(422, body), Op::Read)));
        let forbidden = r#"{"message":"Resource not accessible by integration"}"#;
        assert_eq!(
            classify(&reply(403, forbidden), Op::Write),
            field(FieldFinding::WriteRejected)
        );
        assert_eq!(
            classify(&reply(403, forbidden), Op::Read),
            field(FieldFinding::FieldMissing)
        );
        for op in [Op::Read, Op::Write] {
            assert!(is_refused(&classify(
                &reply(404, r#"{"message":"Not Found"}"#),
                op
            )));
            assert!(is_refused(&classify(&reply(401, ""), op)));
            assert!(is_refused(&classify(&reply(409, "not json"), op)));
        }
    }

    fn user_client() -> FieldClient {
        FieldClient::new("http://127.0.0.1:1", "o", "r")
            .unwrap()
            .with_user_refusals()
    }

    #[test]
    fn user_refusals_give_their_forms_on_reads_and_writes() {
        let client = user_client();
        let not_found = r#"{"message":"Not Found"}"#;
        let forbidden = r#"{"message":"Resource not accessible by personal access token"}"#;
        for op in [Op::Read, Op::Write] {
            let refusal = |status, body| {
                client.refusal(&classify_with(&reply(status, body), op, Refusals::User))
            };
            assert_eq!(refusal(401, ""), Some(FieldRefusal::Unauthorised));
            assert_eq!(refusal(403, forbidden), Some(FieldRefusal::Forbidden));
            assert_eq!(refusal(404, not_found), Some(FieldRefusal::NotFound));
        }
    }

    #[test]
    fn user_refusals_leave_every_other_reply_as_it_was() {
        let client = user_client();
        let rejected = r#"{"message":"Validation Failed"}"#;
        let field_missing = r#"{"message":"Field not found"}"#;
        assert_eq!(
            classify_with(&reply(422, rejected), Op::Write, Refusals::User),
            field(FieldFinding::WriteRejected)
        );
        for op in [Op::Read, Op::Write] {
            for (status, body) in [(422, rejected), (404, field_missing), (500, "")] {
                let error = classify_with(&reply(status, body), op, Refusals::User);
                assert_eq!(client.refusal(&error), None, "{status} on {op:?}");
            }
            assert_eq!(
                classify_with(&reply(404, field_missing), op, Refusals::User),
                field(FieldFinding::FieldMissing)
            );
        }
    }

    #[test]
    fn plain_refusals_keep_a_read_403_as_field_missing() {
        let forbidden = r#"{"message":"Resource not accessible by integration"}"#;
        assert_eq!(
            classify_with(&reply(403, forbidden), Op::Read, Refusals::Plain),
            field(FieldFinding::FieldMissing)
        );
        // A client without the mode never reads a refusal form back.
        let plain = FieldClient::new("http://127.0.0.1:1", "o", "r").unwrap();
        let unauthorised = classify_with(&reply(401, ""), Op::Write, Refusals::User);
        assert_eq!(plain.refusal(&unauthorised), None);
    }

    #[test]
    fn the_etag_cache_drops_its_oldest_entry_when_full() {
        let mut cache = EtagCache::new(2);
        let body = Arc::new(serde_json::Value::Null);
        cache.insert((1, Resource::Issue), "a".into(), Arc::clone(&body));
        cache.insert((2, Resource::Issue), "b".into(), Arc::clone(&body));
        // Storing a key again refreshes it without dropping another.
        cache.insert((1, Resource::Issue), "a2".into(), Arc::clone(&body));
        assert_eq!(cache.len(), 2);
        cache.insert((3, Resource::FieldValues), "c".into(), body);
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&(2, Resource::Issue)).is_none());
        assert_eq!(cache.get(&(1, Resource::Issue)).unwrap().0, "a2");
        assert_eq!(cache.get(&(3, Resource::FieldValues)).unwrap().0, "c");
    }

    #[test]
    fn patterns_match_case_insensitively_around_the_option() {
        let pattern = Pattern::new("effort:{option}").unwrap();
        assert_eq!(pattern.option_of("effort:S"), Some("S"));
        assert_eq!(pattern.option_of("Effort:XL"), Some("XL"));
        assert_eq!(pattern.option_of("effort:"), None);
        assert_eq!(pattern.option_of("priority:S"), None);
        assert_eq!(pattern.option_of("eff"), None);

        let pattern = Pattern::new("[{option}] size").unwrap();
        assert_eq!(pattern.option_of("[M] Size"), Some("M"));
        assert_eq!(pattern.option_of("[M] size!"), None);
        assert_eq!(pattern.option_of("[] size"), None);

        let pattern = Pattern::new("é:{option}").unwrap();
        assert_eq!(pattern.option_of("é:S"), Some("S"));
        assert_eq!(pattern.option_of("ab:S"), None);

        assert!(Pattern::new("effort").is_none());
        assert_eq!(
            checked_pattern("effort").unwrap_err(),
            FieldError::Field(FieldFinding::FieldMissing)
        );
        assert_eq!(
            checked_pattern("[{option}] size").unwrap().label("M"),
            "[M] size"
        );
    }
}
