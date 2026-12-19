//! The blockers of a repository's open issues, and who set the label they are listed by, a
//! hundred issues a page, through a read-only GraphQL query.
//!
//! An issue listing says how many issues block each entry, not which; this read gives which, with
//! each blocker's repository and state, so a caller that has the listing needs no request per
//! issue. The values are those [`GitHubReads::read_dependencies`] gives.
//!
//! What GitHub does not show is left out rather than failed: a `null` blocker from its issue's
//! list, and an issue that is `null`, or whose blockers are, from the result. An error whose
//! `path` lies inside one issue changes nothing else, so one refused issue never hides the others
//! of its page; any other error fails the read. The caller finds what is missing by comparing
//! each list with the total of the issue's listing entry, which also finds a list longer than
//! [`BLOCKERS_PER_ISSUE`] and the issues after the [`MAX_PAGES`]th page.
//!
//! The label's setter comes from the latest [`LABEL_EVENTS_PER_ISSUE`] label events of each
//! issue, decided as [`deciding_change`] says. An issue whose events GitHub does not show, or
//! whose events in that window do not decide the label while older ones exist, has no answer:
//! its setter was not read, which is not an unknown setter.

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Dependency, LabelSetters, Login, SetBy, deciding_change};

use crate::label_setters::{Events, events_connection};
use crate::reads::{GitHubReads, MAX_PAGES, PER_PAGE, ReadError, str_at, u64_at, unexpected};
use crate::rest::{GRAPHQL_PATH, Reply};
use crate::secret::Token;

/// How many blockers are read of one issue.
pub const BLOCKERS_PER_ISSUE: usize = 100;

/// How many of an issue's latest label events are read.
pub const LABEL_EVENTS_PER_ISSUE: usize = 60;

/// Which open issues [`GitHubReads::list_issue_blockers`] reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueFilter {
    /// Those carrying this label.
    Label(String),
    /// Those opened by this login.
    Creator(Login),
}

/// The blockers read of each open issue, by its number.
pub type IssueBlockers = BTreeMap<IssueNumber, Vec<Dependency>>;

/// What one [`GitHubReads::list_issue_blockers`] read gives of the open issues.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenIssues {
    /// The blockers shown of each issue.
    pub blockers: IssueBlockers,
    /// Who set the label the issues are listed by, for each issue whose label events decide it.
    pub setters: BTreeMap<IssueNumber, LabelSetters>,
}

impl OpenIssues {
    /// Adds what another read found: its blockers, and each issue's setters label by label, so
    /// one label's answer never replaces another's.
    pub fn merge(&mut self, other: Self) {
        self.blockers.extend(other.blockers);
        for (issue, setters) in other.setters {
            self.setters.entry(issue).or_default().merge(setters);
        }
    }
}

impl IssueFilter {
    /// The label the issues are listed by.
    fn label(&self) -> Option<&str> {
        match self {
            Self::Label(label) => Some(label),
            Self::Creator(_) => None,
        }
    }

    /// The type of the query's `$filter` variable, the argument it filters by, and its value.
    fn parts(&self) -> (&'static str, &'static str, Value) {
        match self {
            Self::Label(label) => ("[String!]", "labels: $filter", serde_json::json!([label])),
            Self::Creator(Login(login)) => (
                "String!",
                "filterBy: { createdBy: $filter }",
                login.as_str().into(),
            ),
        }
    }
}

impl GitHubReads {
    /// The blockers of each open issue `filter` names, and who set the label it lists by, as the
    /// module documentation says, oldest issue first a page at a time. An issue two pages show is
    /// kept once, as first read.
    pub async fn list_issue_blockers(
        &self,
        token: &Token,
        filter: &IssueFilter,
    ) -> Result<OpenIssues, ReadError> {
        let mut found = OpenIssues::default();
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let body = self.blockers_request(filter, after.as_deref());
            // A query changes nothing on GitHub.
            let reply = self
                .rest
                .post_idempotent(GRAPHQL_PATH, token, &body)
                .await?;
            let (issues, errors) = issues_page(&reply)?;
            let endpoint = &reply.endpoint;
            for (index, node) in (0u64..).zip(nodes_at(&issues, endpoint)?) {
                if let Some((number, listed)) = issue_blockers(node, endpoint)? {
                    found.blockers.entry(number).or_insert(listed);
                }
                let Some(label) = filter.label() else {
                    continue;
                };
                let refused = errors
                    .iter()
                    .filter_map(|error| refused_event(error, index))
                    .collect();
                if let Some((number, set_by)) = label_setter(node, label, &refused, endpoint)? {
                    let setters = found.setters.entry(number).or_default();
                    setters.insert(label, set_by);
                }
            }
            let page = issues.get("pageInfo").ok_or_else(|| unexpected(endpoint))?;
            let more = page
                .get("hasNextPage")
                .and_then(Value::as_bool)
                .ok_or_else(|| unexpected(endpoint))?;
            if !more {
                break;
            }
            after = Some(str_at(page, "endCursor", endpoint)?);
        }
        Ok(found)
    }

    /// The GraphQL request for the page of `filter`'s issues after the cursor `after`.
    fn blockers_request(&self, filter: &IssueFilter, after: Option<&str>) -> Value {
        let (kind, argument, value) = filter.parts();
        let events = events_connection(LABEL_EVENTS_PER_ISSUE, None);
        let query = format!(
            "query($owner: String!, $repo: String!, $filter: {kind}, $after: String) \
             {{ repository(owner: $owner, name: $repo) \
             {{ issues(first: {PER_PAGE}, after: $after, states: OPEN, {argument}, \
             orderBy: {{ field: CREATED_AT, direction: ASC }}) \
             {{ pageInfo {{ hasNextPage endCursor }} nodes {{ number \
             blockedBy(first: {BLOCKERS_PER_ISSUE}) \
             {{ nodes {{ number state repository {{ nameWithOwner }} }} }} {events} }} }} }} }}"
        );
        serde_json::json!({
            "query": query,
            "variables": {
                "owner": self.owner(),
                "repo": self.repo(),
                "filter": value,
                "after": after,
            },
        })
    }
}

/// Whether an error's `path` lies inside one issue of the page:
/// `["repository", "issues", "nodes", <index>, …]`.
fn inside_an_issue(error: &Value) -> bool {
    let Some(path) = error.get("path").and_then(Value::as_array) else {
        return false;
    };
    let names = ["repository", "issues", "nodes"];
    path.len() > names.len()
        && path.iter().zip(names).all(|(part, name)| part == name)
        && path[names.len()].is_u64()
}

/// The index of the label event `error` lies inside, when it lies inside one of the issue at
/// `issue` of the page:
/// `["repository", "issues", "nodes", <issue>, "timelineItems", "nodes", <event>, …]`.
fn refused_event(error: &Value, issue: u64) -> Option<u64> {
    let path = error.get("path").and_then(Value::as_array)?;
    let inside = inside_an_issue(error)
        && path.get(3).and_then(Value::as_u64) == Some(issue)
        && path.get(4).is_some_and(|part| part == "timelineItems")
        && path.get(5).is_some_and(|part| part == "nodes");
    path.get(6).filter(|_| inside).and_then(Value::as_u64)
}

/// The `issues` connection of one reply, with the errors of its single issues.
fn issues_page(reply: &Reply) -> Result<(Value, Vec<Value>), ReadError> {
    let (mut data, errors) = data_tolerating(reply, inside_an_issue)?;
    match data.pointer_mut("/repository/issues").map(Value::take) {
        Some(issues @ Value::Object(_)) => Ok((issues, errors)),
        _ => Err(unexpected(&reply.endpoint)),
    }
}

/// A GraphQL reply's `data` with its errors, when each of them is `tolerated`; any other error
/// fails the read. It reads the reply itself, since a reply may hold both data and the errors of
/// single items in it.
pub(crate) fn data_tolerating(
    reply: &Reply,
    tolerated: impl Fn(&Value) -> bool,
) -> Result<(Value, Vec<Value>), ReadError> {
    let endpoint = &reply.endpoint;
    if !reply.status.is_success() {
        return Err(ReadError::Status {
            endpoint: endpoint.clone(),
            status: reply.status.as_u16(),
        });
    }
    let mut body =
        serde_json::from_slice::<Value>(&reply.body).map_err(|_| unexpected(endpoint))?;
    let errors = match body.get_mut("errors").map(Value::take) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(errors)) => errors,
        Some(_) => return Err(unexpected(endpoint)),
    };
    if !errors.iter().all(tolerated) {
        return Err(ReadError::GraphQl {
            endpoint: endpoint.clone(),
            types: errors
                .iter()
                .map(|error| {
                    error
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect(),
        });
    }
    match body.get_mut("data").map(Value::take) {
        Some(data @ Value::Object(_)) => Ok((data, errors)),
        _ => Err(unexpected(endpoint)),
    }
}

/// The `nodes` of a connection.
fn nodes_at<'a>(connection: &'a Value, endpoint: &str) -> Result<&'a Vec<Value>, ReadError> {
    connection
        .get("nodes")
        .and_then(Value::as_array)
        .ok_or_else(|| unexpected(endpoint))
}

/// One issue's number and the blockers shown of it; `None` for an issue that is `null` or whose
/// blockers are.
fn issue_blockers(
    issue: &Value,
    endpoint: &str,
) -> Result<Option<(IssueNumber, Vec<Dependency>)>, ReadError> {
    let Some(listed) = issue
        .get("blockedBy")
        .filter(|blockers| !blockers.is_null())
        .filter(|blockers| !blockers.get("nodes").is_some_and(Value::is_null))
    else {
        return Ok(None);
    };
    let blockers = nodes_at(listed, endpoint)?
        .iter()
        // A blocker whose repository is hidden is as unreadable as a `null` one.
        .filter(|blocker| blocker.get("repository").is_some_and(|at| !at.is_null()))
        .map(|blocker| blocker_of(blocker, endpoint))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some((
        IssueNumber(u64_at(issue, "number", endpoint)?),
        blockers,
    )))
}

/// One issue's number and who set its `label`, where the events at `refused` each came with an
/// error; `None` for an issue that is `null`, whose events are, or whose events in the window do
/// not reach back to the label's.
fn label_setter(
    issue: &Value,
    label: &str,
    refused: &HashSet<u64>,
    endpoint: &str,
) -> Result<Option<(IssueNumber, SetBy)>, ReadError> {
    let Some(listed) = issue
        .get("timelineItems")
        .filter(|events| !events.is_null())
        .filter(|events| !events.get("nodes").is_some_and(Value::is_null))
    else {
        return Ok(None);
    };
    let events = Events::of(listed, refused, endpoint)?;
    let change = deciding_change(label, &events.changes);
    if change.is_none() && events.before.is_some() {
        return Ok(None);
    }
    Ok(Some((
        IssueNumber(u64_at(issue, "number", endpoint)?),
        SetBy::of(change),
    )))
}

/// One node of `blockedBy` as the REST read gives it.
fn blocker_of(blocker: &Value, endpoint: &str) -> Result<Dependency, ReadError> {
    Ok(Dependency {
        repository: blocker
            .pointer("/repository/nameWithOwner")
            .and_then(Value::as_str)
            .ok_or_else(|| unexpected(endpoint))?
            .to_owned(),
        number: IssueNumber(u64_at(blocker, "number", endpoint)?),
        // GraphQL spells a state in upper case.
        open: str_at(blocker, "state", endpoint)?.eq_ignore_ascii_case("open"),
    })
}
