//! The options of a role's field on GitHub, for the operator's admin commands (design §4.6). It
//! uses the token its caller gives it, never one the runner mints. Fields are configured by
//! name, so it also resolves a field's id from its name: through the repository's issue fields
//! first, which a repository owned by a personal account has too, then through the owning
//! organisation's field list.

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::field::{
    FieldCatalogue, FieldError, FieldFinding, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::retry::RetryPolicy;

use crate::fields::{Op, Refusals, checked_pattern, classify, classify_with};
use crate::reads::{GraphQlReply, graphql_reply};
use crate::rest::{ClientError, GRAPHQL_PATH, Reply, Rest, check_names};
use crate::secret::Token;

/// Labels are listed this many to a page.
const PER_PAGE: usize = 100;
/// At most this many pages of labels are read.
const MAX_PAGES: usize = 100;

/// The repository's issue fields, a page at a time, with the ids the REST paths take: a field's
/// `fullDatabaseId` and an option's `databaseId`. Only the two field types mintswarm uses are
/// asked for; nodes of the union's other types come back with their `__typename` alone.
const REPOSITORY_FIELDS_QUERY: &str = "query($owner: String!, $repo: String!, $after: String) { \
     repository(owner: $owner, name: $repo) { issueFields(first: 100, after: $after) { \
     pageInfo { hasNextPage endCursor } nodes { __typename \
     ... on IssueFieldSingleSelect { fullDatabaseId name options { databaseId name } } \
     ... on IssueFieldText { fullDatabaseId name } } } } }";

/// One of the repository's issue fields: its id, its name and its options' ids and names.
#[derive(Debug)]
struct RepositoryField {
    id: u64,
    name: String,
    options: Vec<(u64, String)>,
}

/// Lists a field's options in one repository, or its organisation, with the operator's token.
#[derive(Debug)]
pub struct GitHubFieldCatalogue {
    rest: Rest,
    owner: String,
    repo: String,
    token: Token,
}

impl GitHubFieldCatalogue {
    /// A catalogue for `owner/repo` on the API at `api_base`, calling with `token` and retrying
    /// with the default [`RetryPolicy`]. It pauses every later call after a rate limit that names
    /// a wait.
    pub fn new(api_base: &str, owner: &str, repo: &str, token: Token) -> Result<Self, ClientError> {
        check_names(owner, repo)?;
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            token,
        })
    }

    /// The catalogue retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    async fn get(&self, path: &str) -> Result<Reply, FieldError> {
        Ok(self.rest.get(path, &self.token, None).await?)
    }

    /// The id of the issue field named `name`: from the repository's issue fields, or else
    /// from the organisation's, or `field_missing` when neither has a field of that name.
    pub async fn field_id(&self, name: &str) -> Result<u64, FieldError> {
        field_id_by_name(
            &self.rest,
            &self.token,
            &self.owner,
            &self.repo,
            name,
            Refusals::Plain,
        )
        .await
    }

    /// Every option of the issue field `field_id`, mapped or not: as the repository's issue
    /// fields list them, or else as the organisation's field `field_id` lists them.
    pub async fn field_options(&self, field_id: u64) -> Result<Vec<FieldValue>, FieldError> {
        let listed = repository_fields(&self.rest, &self.token, &self.owner, &self.repo).await?;
        if let Some(field) = listed
            .into_iter()
            .flatten()
            .find(|field| field.id == field_id)
        {
            return Ok(field
                .options
                .into_iter()
                .map(|(option_id, name)| FieldValue {
                    field_id: Some(field_id),
                    option_id: Some(option_id),
                    name,
                })
                .collect());
        }
        let path = format!("/orgs/{}/issue-fields/{field_id}", self.owner);
        let bad = || FieldError::Transport(format!("GET {path}: not the expected JSON"));
        let reply = self.get(&path).await?;
        // The resource is the field itself, so a plain 404 means the field is missing.
        if reply.status == StatusCode::NOT_FOUND {
            return Err(FieldError::Field(FieldFinding::FieldMissing));
        }
        success(&reply)?
            .get("options")
            .and_then(Value::as_array)
            .ok_or_else(bad)?
            .iter()
            .map(|option| {
                Some(FieldValue {
                    field_id: Some(field_id),
                    option_id: Some(option.get("id")?.as_u64()?),
                    name: option.get("name")?.as_str()?.to_owned(),
                })
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(bad)
    }

    async fn label_options(&self, pattern: &str) -> Result<Vec<FieldValue>, FieldError> {
        let pattern = checked_pattern(pattern)?;
        let mut options = Vec::new();
        for page in 1..=MAX_PAGES {
            let path = format!(
                "/repos/{}/{}/labels?per_page={PER_PAGE}&page={page}",
                self.owner, self.repo
            );
            let body = success(&self.get(&path).await?)?;
            let labels = body.as_array().ok_or_else(|| {
                FieldError::Transport(format!("GET {path}: not the expected JSON"))
            })?;
            for label in labels {
                let name = label
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Some(option) = pattern.option_of(name) {
                    options.push(FieldValue {
                        field_id: None,
                        option_id: None,
                        name: option.to_owned(),
                    });
                }
            }
            if labels.len() < PER_PAGE {
                break;
            }
        }
        Ok(options)
    }
}

/// The id of the issue field named `name` of `owner/repo`, read through `rest` with `token`:
/// the repository's issue fields when they list it, and otherwise the organisation listing
/// [`organisation_listing_id`] reads with `refusals`. A repository read that gives nothing, for
/// whatever reason, falls through to the organisation; only a failed request stops it.
pub(crate) async fn field_id_by_name(
    rest: &Rest,
    token: &Token,
    owner: &str,
    repo: &str,
    name: &str,
    refusals: Refusals,
) -> Result<u64, FieldError> {
    let listed = repository_fields(rest, token, owner, repo).await?;
    if let Some(field) = listed
        .into_iter()
        .flatten()
        .find(|field| field.name == name)
    {
        return Ok(field.id);
    }
    organisation_listing_id(rest, token, owner, name, refusals).await
}

/// The issue fields of the repository `owner/repo`, read through `rest` with `token` by GraphQL
/// `repository.issueFields`, page by page.
///
/// It relies on GitHub's GraphQL schema: `issueFields` is a connection with `pageInfo` and
/// `nodes` over a union of field types; a single-select or text field's REST id is its
/// `fullDatabaseId`, a BigInt that GraphQL sends as a decimal string, and an option's is its
/// `databaseId`, an Int. A node without a usable id or name, such as one of the union's other
/// types, is skipped, as is an option without a numeric id.
///
/// `None` when the reply does not give the list: a status that is not a success, GraphQL
/// errors, a null repository or an unexpected shape. An error only when a request failed.
async fn repository_fields(
    rest: &Rest,
    token: &Token,
    owner: &str,
    repo: &str,
) -> Result<Option<Vec<RepositoryField>>, FieldError> {
    let mut fields = Vec::new();
    let mut after = Value::Null;
    for _ in 0..MAX_PAGES {
        let body = serde_json::json!({
            "query": REPOSITORY_FIELDS_QUERY,
            "variables": {"owner": owner, "repo": repo, "after": after},
        });
        // A query changes nothing on GitHub.
        let reply = rest.post_idempotent(GRAPHQL_PATH, token, &body).await?;
        let GraphQlReply::Data(data) = graphql_reply(&reply) else {
            return Ok(None);
        };
        let Some(connection) = data.pointer("/repository/issueFields") else {
            return Ok(None);
        };
        let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
            return Ok(None);
        };
        fields.extend(nodes.iter().filter_map(repository_field));
        let page = connection.get("pageInfo");
        let next = page
            .and_then(|page| page.get("hasNextPage"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        match page
            .and_then(|page| page.get("endCursor"))
            .and_then(Value::as_str)
        {
            Some(cursor) if next => after = Value::from(cursor),
            _ => break,
        }
    }
    Ok(Some(fields))
}

/// One node of `repository.issueFields`, or `None` when it has no usable id or name.
fn repository_field(node: &Value) -> Option<RepositoryField> {
    let id = big_int_id(node.get("fullDatabaseId")?)?;
    let name = node.get("name")?.as_str()?.to_owned();
    let options = node
        .get("options")
        .and_then(Value::as_array)
        .map(|options| {
            options
                .iter()
                .filter_map(|option| {
                    Some((
                        option.get("databaseId")?.as_u64()?,
                        option.get("name")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(RepositoryField { id, name, options })
}

/// A GraphQL BigInt as a `u64`: a string of decimal digits, or a JSON number. Anything else, or a
/// string that is empty, signed or out of range, is `None`.
fn big_int_id(value: &Value) -> Option<u64> {
    match value {
        Value::String(digits) if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            digits.parse().ok()
        }
        Value::Number(number) => number.as_u64(),
        _ => None,
    }
}

/// The id of the issue field named `name` of the organisation `owner`, read through `rest` with
/// `token` from `/orgs/{owner}/issue-fields`: the fallback after the repository's issue fields,
/// or `field_missing` when the organisation has no field of that name. A reply that is not a
/// success is classified with `refusals`, but with [`Refusals::Plain`] a 404 is
/// `field_missing` whatever its body: a personal account has no organisation listing.
async fn organisation_listing_id(
    rest: &Rest,
    token: &Token,
    owner: &str,
    name: &str,
    refusals: Refusals,
) -> Result<u64, FieldError> {
    for page in 1..=MAX_PAGES {
        let path = format!("/orgs/{owner}/issue-fields?per_page={PER_PAGE}&page={page}");
        let bad = || FieldError::Transport(format!("GET {path}: not the expected JSON"));
        let reply = rest.get(&path, token, None).await?;
        let body = if reply.status.is_success() {
            reply.json()?
        } else if reply.status == StatusCode::NOT_FOUND && refusals == Refusals::Plain {
            return Err(FieldError::Field(FieldFinding::FieldMissing));
        } else {
            return Err(classify_with(&reply, Op::Read, refusals));
        };
        let fields = body.as_array().ok_or_else(bad)?;
        if let Some(field) = fields
            .iter()
            .find(|field| field.get("name").and_then(Value::as_str) == Some(name))
        {
            return field.get("id").and_then(Value::as_u64).ok_or_else(bad);
        }
        if fields.len() < PER_PAGE {
            break;
        }
    }
    Err(FieldError::Field(FieldFinding::FieldMissing))
}

/// The body of a successful reply, or the reply classified as a read's error.
fn success(reply: &Reply) -> Result<Value, FieldError> {
    if reply.status.is_success() {
        reply.json()
    } else {
        Err(classify(reply, Op::Read))
    }
}

impl FieldCatalogue for GitHubFieldCatalogue {
    async fn options(&self, field: &FieldRef) -> Result<Vec<FieldValue>, FieldError> {
        match &field.source {
            FieldSource::Field { name } => self.field_options(self.field_id(name).await?).await,
            FieldSource::Labels { label } => self.label_options(label).await,
        }
    }
}
