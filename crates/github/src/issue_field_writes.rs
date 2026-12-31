//! Creating an organisation's issue fields and adding options to one, with the token its caller
//! gives it: the operator's for the operator's `project fields setup` (#313), and a person's user
//! token for their admin write of the action endpoint table's `issue_fields` row (design #634
//! §10.2 and §12), whose permissions are [`IssueFieldWrites::permissions`]. It never renames or
//! removes an option.
//!
//! - [`IssueFieldWrites::fields`] lists the organisation's issue fields by name and id, and
//!   [`IssueFieldWrites::field`] reads one field's options by id.
//! - [`IssueFieldWrites::create_field`] creates a field: `POST /orgs/{org}/issue-fields` with its
//!   name, its `data_type` (`single_select` with its options, or `text`) and the options.
//! - [`IssueFieldWrites::add_options`] adds options to a field: `PATCH
//!   /orgs/{org}/issue-fields/{id}` with every option the field already holds, by id and with its
//!   own name, and the new names, so the field keeps the others as they are.
//!
//! Each write gives, per field and option, a [`Written`]: `Created`, `Present` or `Refused` with
//! the HTTP status. A 422 is read again: the organisation's fields, and the field, are listed,
//! and what is there now is `Present`, what is not `Refused`. GitHub's error text is never read.
//! A 403 or a 404 is `Refused`; any other failure is an [`IssueFieldWriteError`].
//!
//! Repeating either write leaves GitHub as one success would, or answers with a 422 that the
//! second listing reads as present, so both are retried as idempotent requests.

use reqwest::StatusCode;
use serde_json::{Value, json};

use mintswarm_domain::retry::{Exhausted, RetryPolicy};

use crate::admin::OrgAdmin;
use crate::config::valid_name;
use crate::rest::{ClientError, Reply, Rest};
use crate::retry::Gate;
use crate::secret::Token;
use crate::token::Permissions;

/// Fields are listed this many to a page.
const PER_PAGE: usize = 100;
/// At most this many pages of fields are read.
const MAX_PAGES: usize = 100;

/// What one write did to a field or an option.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    /// The write made it.
    Created,
    /// It was there already, or a refused write found it there on the second listing.
    Present,
    /// GitHub refused it with this HTTP status, and it is not there.
    Refused(u16),
}

/// An organisation's issue field: its id, its name and its options, by id and name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueField {
    /// The field's id.
    pub id: u64,
    /// The field's name.
    pub name: String,
    /// Its options, by id and name, in GitHub's order; empty for a field with none.
    pub options: Vec<(u64, String)>,
}

/// What [`IssueFieldWrites::create_field`] did: to the field, and to each of its options, in the
/// order given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldCreated {
    /// The field.
    pub field: Written,
    /// Each option, by name.
    pub options: Vec<(String, Written)>,
}

/// Why a field write or read failed. It names the endpoint and the status, never a token or a
/// body.
#[derive(Debug, thiserror::Error)]
pub enum IssueFieldWriteError {
    /// The request did not get an answer GitHub's API gives to it.
    #[error("{endpoint}: no answer")]
    Exhausted {
        /// The method and path.
        endpoint: String,
        /// The retries' last failure.
        #[source]
        source: Exhausted,
    },
    /// GitHub answered with a status this client does not read as a refusal.
    #[error("{endpoint}: answered {status}")]
    Status {
        /// The method and path.
        endpoint: String,
        /// The HTTP status.
        status: u16,
    },
    /// GitHub's answer is not the JSON expected.
    #[error("{endpoint}: not the expected JSON")]
    Unexpected {
        /// The method and path.
        endpoint: String,
    },
}

/// Creates the issue fields of one organisation, and adds options to them, with the token its
/// caller gives it.
#[derive(Debug)]
pub struct IssueFieldWrites {
    rest: Rest,
    org: String,
    token: Token,
}

impl IssueFieldWrites {
    /// Writes to the issue fields of the organisation `org` on the API at `api_base`, calling
    /// with `token` and retrying with the default [`RetryPolicy`]. An organisation name GitHub
    /// would refuse is [`ClientError::InvalidName`].
    pub fn new(api_base: &str, org: &str, token: Token) -> Result<Self, ClientError> {
        if !valid_name(org) {
            return Err(ClientError::InvalidName {
                what: "organisation",
                value: org.to_owned(),
            });
        }
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            org: org.to_owned(),
            token,
        })
    }

    /// The writes retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The permissions a token for the writes holds: the organisation admin set,
    /// [`OrgAdmin::permissions`].
    pub fn permissions() -> Permissions {
        OrgAdmin::permissions()
    }

    fn fields_path(&self) -> String {
        format!("/orgs/{}/issue-fields", self.org)
    }

    fn field_path(&self, id: u64) -> String {
        format!("/orgs/{}/issue-fields/{id}", self.org)
    }

    /// The organisation's issue fields, by id and name, with no options.
    pub async fn fields(&self) -> Result<Vec<IssueField>, IssueFieldWriteError> {
        let mut fields = Vec::new();
        for page in 1..=MAX_PAGES {
            let path = format!("{}?per_page={PER_PAGE}&page={page}", self.fields_path());
            let endpoint = format!("GET {path}");
            let reply = self.get(&path).await?;
            let body = success(&reply, &endpoint)?;
            let listed = body.as_array().ok_or_else(|| unexpected(&endpoint))?;
            for field in listed {
                let id = field.get("id").and_then(Value::as_u64);
                let name = field.get("name").and_then(Value::as_str);
                let (Some(id), Some(name)) = (id, name) else {
                    return Err(unexpected(&endpoint));
                };
                fields.push(IssueField {
                    id,
                    name: name.to_owned(),
                    options: Vec::new(),
                });
            }
            if listed.len() < PER_PAGE {
                break;
            }
        }
        Ok(fields)
    }

    /// The issue field `id`, with its options; `None` when GitHub answers 404.
    pub async fn field(&self, id: u64) -> Result<Option<IssueField>, IssueFieldWriteError> {
        let path = self.field_path(id);
        let endpoint = format!("GET {path}");
        let reply = self.get(&path).await?;
        if reply.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = success(&reply, &endpoint)?;
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| unexpected(&endpoint))?;
        let options = match body.get("options") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(options)) => options
                .iter()
                .map(|option| {
                    Some((
                        option.get("id")?.as_u64()?,
                        option.get("name")?.as_str()?.to_owned(),
                    ))
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| unexpected(&endpoint))?,
            Some(_) => return Err(unexpected(&endpoint)),
        };
        Ok(Some(IssueField {
            id,
            name: name.to_owned(),
            options,
        }))
    }

    /// Creates the field `name`: a single-select field with `options` when they are given, in
    /// their order, or a text field when they are `None`.
    ///
    /// A 201 makes the field and every option `Created`. A 422 lists the organisation's fields
    /// and, when the field is now there, the field: it is `Present`, and each option `Present`
    /// when the field holds it and `Refused` when it does not; a field not there is `Refused`,
    /// with every option. A 403 or a 404 is `Refused` for the field and every option.
    pub async fn create_field(
        &self,
        name: &str,
        options: Option<&[String]>,
    ) -> Result<FieldCreated, IssueFieldWriteError> {
        let path = self.fields_path();
        let endpoint = format!("POST {path}");
        let body = match options {
            Some(options) => json!({
                "name": name,
                "data_type": "single_select",
                "options": options.iter().map(|option| json!({ "name": option })).collect::<Vec<_>>(),
            }),
            None => json!({ "name": name, "data_type": "text" }),
        };
        let options = options.unwrap_or_default();
        let all = |written| FieldCreated {
            field: written,
            options: options
                .iter()
                .map(|option| (option.clone(), written))
                .collect(),
        };
        // Idempotent: a repeat after the create landed is refused with a 422 for the taken
        // name, which the second listing below reads as present.
        let sent = self.rest.post_idempotent(&path, &self.token, &body).await;
        let reply = sent.map_err(|source| exhausted(&endpoint, source))?;
        match reply.status.as_u16() {
            200 | 201 => Ok(all(Written::Created)),
            403 | 404 => Ok(all(Written::Refused(reply.status.as_u16()))),
            422 => {
                let Some(found) = self
                    .fields()
                    .await?
                    .into_iter()
                    .find(|field| field.name == name)
                else {
                    return Ok(all(Written::Refused(422)));
                };
                let held = self.field(found.id).await?.map(|field| field.options);
                let held = held.unwrap_or_default();
                Ok(FieldCreated {
                    field: Written::Present,
                    options: options
                        .iter()
                        .map(|option| (option.clone(), present_or_refused(&held, option)))
                        .collect(),
                })
            }
            status => Err(IssueFieldWriteError::Status { endpoint, status }),
        }
    }

    /// Adds the options `new` to the field `field_id`, which holds `existing`, by id and name:
    /// every existing option is sent by its id with its own name, so none is renamed or
    /// removed, and each new one by its name.
    ///
    /// A success makes every new option `Created`. A 422 reads the field again, and each new
    /// option is `Present` when it holds it and `Refused` when it does not. A 403 or a 404 is
    /// `Refused` for every new option.
    pub async fn add_options(
        &self,
        field_id: u64,
        existing: &[(u64, String)],
        new: &[String],
    ) -> Result<Vec<(String, Written)>, IssueFieldWriteError> {
        let path = self.field_path(field_id);
        let endpoint = format!("PATCH {path}");
        let mut options: Vec<Value> = existing
            .iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect();
        options.extend(new.iter().map(|name| json!({ "name": name })));
        let body = json!({ "options": options });
        let all = |written| {
            new.iter()
                .map(|option| (option.clone(), written))
                .collect::<Vec<_>>()
        };
        let gate: Gate<'_> = Box::new(|| Box::pin(async {}));
        // Safe to repeat: the body names the whole option list, so a repeat after it landed
        // leaves the field as one success would, or is refused with a 422 that the read below
        // tells apart.
        let sent = self.rest.patch(&path, &self.token, &body, gate).await;
        let reply = sent.map_err(|source| exhausted(&endpoint, source))?;
        match reply.status.as_u16() {
            200 | 201 => Ok(all(Written::Created)),
            403 | 404 => Ok(all(Written::Refused(reply.status.as_u16()))),
            422 => {
                let held = self
                    .field(field_id)
                    .await?
                    .map(|field| field.options)
                    .unwrap_or_default();
                Ok(new
                    .iter()
                    .map(|option| (option.clone(), present_or_refused(&held, option)))
                    .collect())
            }
            status => Err(IssueFieldWriteError::Status { endpoint, status }),
        }
    }

    async fn get(&self, path: &str) -> Result<Reply, IssueFieldWriteError> {
        self.rest
            .get(path, &self.token, None)
            .await
            .map_err(|source| exhausted(&format!("GET {path}"), source))
    }
}

/// `Present` when `held` holds an option named `name`, `Refused(422)` when it does not.
fn present_or_refused(held: &[(u64, String)], name: &str) -> Written {
    if held.iter().any(|(_, held)| held == name) {
        Written::Present
    } else {
        Written::Refused(422)
    }
}

/// The body of a successful reply, or the status as the error.
fn success(reply: &Reply, endpoint: &str) -> Result<Value, IssueFieldWriteError> {
    if !reply.status.is_success() {
        return Err(IssueFieldWriteError::Status {
            endpoint: endpoint.to_owned(),
            status: reply.status.as_u16(),
        });
    }
    serde_json::from_slice(&reply.body).map_err(|_| unexpected(endpoint))
}

fn unexpected(endpoint: &str) -> IssueFieldWriteError {
    IssueFieldWriteError::Unexpected {
        endpoint: endpoint.to_owned(),
    }
}

fn exhausted(endpoint: &str, source: Exhausted) -> IssueFieldWriteError {
    IssueFieldWriteError::Exhausted {
        endpoint: endpoint.to_owned(),
        source,
    }
}
