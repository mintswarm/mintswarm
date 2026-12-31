//! Creating an organisation's issue type, with a token the caller passes in: the organisation
//! admin write of the action endpoint table's `issue_types` row, design #634 §10.2 and §12.
//!
//! [`IssueTypeWrites::create`] sends `POST /orgs/{org}/issue-types`
//! ([issue types](https://docs.github.com/en/rest/orgs/issue-types)) with an
//! [`IssueTypeCreate`], and returns the type GitHub made, by id and name.
//!
//! A create is not safe to repeat, since GitHub refuses a second type of the same name, so it is
//! sent as a create with a probe that lists `GET /orgs/{org}/issue-types` and counts the create
//! as landed only when a type of the same name is there. Every attempt takes a grant of the
//! [`ContentLimiter`] first. GitHub's refusals come back as the classes of the crate's pull
//! request writes: a 404 [`PullWriteError::NotFound`], a 403 that is not a rate limit
//! [`PullWriteError::Refused`], a 422 [`PullWriteError::Unprocessable`] and any other failure
//! [`PullWriteError::Status`].

use std::sync::Arc;

use reqwest::StatusCode;
use serde::Serialize;
use serde_json::Value;

use mintswarm_domain::retry::RetryPolicy;

use crate::admin::OrgAdmin;
use crate::config::valid_name;
use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::rest::{ClientError, Reply, Rest};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// An issue type to create.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IssueTypeCreate {
    /// Its name, unique among the organisation's issue types.
    pub name: String,
    /// Its description; left out when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Its colour by GitHub's name, such as `blue`; left out when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Whether it is enabled for the organisation's repositories.
    pub is_enabled: bool,
}

/// An issue type GitHub made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueTypeMade {
    /// Its id.
    pub id: u64,
    /// Its name.
    pub name: String,
}

/// Creates the issue types of one organisation.
#[derive(Debug)]
pub struct IssueTypeWrites {
    rest: Rest,
    org: String,
    limiter: Arc<ContentLimiter>,
}

impl IssueTypeWrites {
    /// Writes to the issue types of the organisation `org` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)), budgeted by `limiter`. It retries with the default
    /// [`RetryPolicy`] and pauses every later call after a rate limit that names a wait. An
    /// organisation name GitHub would refuse is [`ClientError::InvalidName`].
    pub fn new(
        api_base: &str,
        org: &str,
        limiter: Arc<ContentLimiter>,
    ) -> Result<Self, ClientError> {
        if !valid_name(org) {
            return Err(ClientError::InvalidName {
                what: "organisation",
                value: org.to_owned(),
            });
        }
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            org: org.to_owned(),
            limiter,
        })
    }

    /// The writes retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The permissions a token for [`IssueTypeWrites::create`] holds: the organisation admin
    /// set, [`OrgAdmin::permissions`].
    pub fn permissions() -> Permissions {
        OrgAdmin::permissions()
    }

    /// Creates `issue_type` in the organisation and returns it as GitHub made it. A create whose
    /// attempt may have landed is answered by the organisation's type of the same name.
    pub async fn create(
        &self,
        token: &Token,
        issue_type: &IssueTypeCreate,
    ) -> Result<IssueTypeMade, PullWriteError> {
        let path = self.types_path();
        let body = serde_json::to_value(issue_type).map_err(|_| PullWriteError::Unexpected {
            endpoint: format!("POST {path}"),
        })?;
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, &issue_type.name)));
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let sent = self.rest.create(&path, token, &body, probe, gate).await;
        let reply = pull_write_success(&self.limiter, sent)?;
        let made = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|made| made_type(&made));
        made.ok_or(PullWriteError::Unexpected {
            endpoint: reply.endpoint,
        })
    }

    /// Whether an earlier attempt to create the type `name` landed: a type of that name among the
    /// organisation's. None of the name is [`Landing::NotLanded`]; a failed or unreadable
    /// listing [`Landing::Unknown`].
    async fn probe(&self, token: &Token, name: &str) -> Landing {
        let Ok(reply) = self.rest.get(&self.types_path(), token, None).await else {
            return Landing::Unknown;
        };
        if !reply.status.is_success() {
            return Landing::Unknown;
        }
        let Ok(Value::Array(types)) = serde_json::from_slice::<Value>(&reply.body) else {
            return Landing::Unknown;
        };
        let Some(found) = types
            .into_iter()
            .find(|listed| listed.get("name").and_then(Value::as_str) == Some(name))
        else {
            return Landing::NotLanded;
        };
        let Ok(body) = serde_json::to_vec(&found) else {
            return Landing::Unknown;
        };
        Landing::Landed(Reply {
            status: StatusCode::CREATED,
            body,
            ..reply
        })
    }

    fn types_path(&self) -> String {
        format!("/orgs/{}/issue-types", self.org)
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// The id and name of a type as GitHub gives it.
fn made_type(made: &Value) -> Option<IssueTypeMade> {
    Some(IssueTypeMade {
        id: made.get("id")?.as_u64()?,
        name: made.get("name")?.as_str()?.to_owned(),
    })
}
