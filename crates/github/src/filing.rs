//! Keyed filing (#790): an issue filed once for an idempotency key, with its type, labels,
//! milestone, issue field values and closed state, over [`IssueWrites`] and [`FieldClient`]. This
//! module's wording is the reference; `mintswarm-runner tool issue file` is its command line, and
//! there is no Python counterpart.
//!
//! [`IssueFiling::file`] runs these steps:
//!
//! 1. **Marker.** The body gets the key's marker as its last line
//!    ([`mintswarm_domain::issue_key`]). A body that already holds a key marker line is refused
//!    before any request.
//! 2. **Lookup.** The issues the creator opened since `since` are listed
//!    ([`IssueWrites::recent_issues`]), and those whose body carries the key are counted. One is
//!    found; two or more is [`FilingError::SeveralCarriers`], and nothing is filed. A listing
//!    longer than [`MAX_PAGES`](crate::MAX_PAGES) pages fails, and a later `since` trims it.
//! 3. **Create.** When none carries the key, the issue is created
//!    ([`IssueWrites::create_issue`]) with the marked body, the type when one is given, the labels
//!    and the milestone. GitHub's answer is checked: the type's name equals the one sent, every
//!    label sent is held (ignoring ASCII case) and the milestone equals the one sent; anything
//!    GitHub did not keep is [`FilingError::NotKept`].
//! 4. **Unknown outcome.** A create that ends in [`WriteError::Exhausted`] may have landed, so the
//!    lookup runs again. One issue carrying the key is this run's issue: it is read once
//!    ([`IssueWrites::read_issue`]), checked as in step 3, and reported as filed. None sends one
//!    more create. When that also ends unknown, the lookup runs a last time, and when it still
//!    finds nothing the run is [`FilingError::Unknown`], naming the key, so a re-run with it is
//!    safe. At most two creates are sent.
//! 5. **Field values, only where unset.** Each requested field is read first
//!    ([`FieldPass::read_named`]); a field that holds a non-blank value is left as it is,
//!    whatever the value. An unset or blank field's id is resolved through the caller's
//!    [`FieldIds`], and the value is written through a [`FieldRef`] whose only option is the
//!    value, so the write's answer check applies. On an error that calls for resolving again
//!    ([`FieldError::should_resolve_again`]), a fresh pass reads the field again, resolves another
//!    id, skipping the one that failed, and writes once more. No id is
//!    [`FilingError::NoFieldId`], and a second rejection, or no other id,
//!    [`FilingError::FieldRejected`].
//! 6. **Close, only while open.** A close is sent last, and only when the issue is open: a new
//!    issue, or a found one whose state is `open` ([`IssueWrites::close_issue`]). A duplicate's
//!    target is given by number and read for its database id. The answer's reason must equal the
//!    one sent. An issue already closed keeps its state and its reason, whatever the filing asks.
//! 7. **Found.** A found issue goes through steps 5 and 6 only, so a part-done filing is
//!    completed and a person's later edits survive. A filing never reopens an issue, and never
//!    changes a found issue's type, labels or milestone. It reports [`Outcome::Found`].
//!
//! Every error after a create names the issue's number, so a re-run with the same key finds it
//! and finishes it.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, SystemTime};

use mintswarm_domain::field::{FieldError, FieldFinding, FieldRef, FieldSource};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_key::{IssueKey, holds_key_marker, key_of, with_key};
use mintswarm_domain::tracker::Login;

use crate::fields::{FieldClient, FieldPass};
use crate::secret::Token;
use crate::token::Permissions;
use crate::writes::{CreatedIssue, IssueClose, IssueWrites, NewIssue, RecentIssue, WriteError};

/// How a filed issue is closed: completed, not planned, or as a duplicate of the issue numbered
/// `of`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closed {
    /// Closed as completed.
    Completed,
    /// Closed as not planned.
    NotPlanned,
    /// Closed as a duplicate of another issue.
    Duplicate {
        /// The number of the issue this one duplicates.
        of: IssueNumber,
    },
}

impl Closed {
    /// GitHub's name of the close's reason.
    fn reason(&self) -> &'static str {
        match self {
            Closed::Completed => "completed",
            Closed::NotPlanned => "not_planned",
            Closed::Duplicate { .. } => "duplicate",
        }
    }
}

/// One issue to file for a key.
#[derive(Clone, Debug)]
pub struct Filing<'a> {
    /// The idempotency key the body is marked with.
    pub key: &'a IssueKey,
    pub title: &'a str,
    /// The body without the key's marker, which the filing adds.
    pub body: &'a str,
    /// The name of the issue's GitHub type, `None` to send none.
    pub type_name: Option<&'a str>,
    /// Every label to add on the create, components and a labels-mode kind among them.
    pub labels: &'a [String],
    /// The number of the milestone, `None` for none.
    pub milestone: Option<u64>,
    /// The issue field values to set where unset, by field name, in order.
    pub fields: &'a [(String, String)],
    /// The closed state to leave a new or open issue in, `None` to leave it open.
    pub closed: Option<Closed>,
}

/// Whether a filing created its issue or found one that carried its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// This filing created the issue, including a create whose outcome was unknown and that the
    /// lookup found afterwards.
    Filed,
    /// An issue carrying the key was there before the filing.
    Found,
}

/// The issue a filing ended with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filed {
    pub number: IssueNumber,
    /// Where people read it.
    pub url: String,
    pub outcome: Outcome,
}

/// A future [`FieldIds::resolve`] returns.
pub type ResolveFuture<'a> = Pin<Box<dyn Future<Output = Result<Option<u64>, String>> + 'a>>;

/// Finds a field's id by its name, for the field value writes of a filing. How ids are found is
/// the caller's business: the runner reads its per-account cache, the plane its own ids.
pub trait FieldIds {
    /// The id of the field `name` for `issue`, read through `pass` where it needs GitHub, other
    /// than `skip`; `None` when no source yields one, and an error that names what failed.
    fn resolve<'a>(
        &'a self,
        pass: &'a FieldPass<'_>,
        issue: IssueNumber,
        name: &'a str,
        skip: Option<u64>,
    ) -> ResolveFuture<'a>;
}

/// Why a filing failed. A variant raised after the issue exists names its number.
#[derive(Debug)]
pub enum FilingError {
    /// The body already holds a key marker line. Nothing was sent.
    MarkerInBody,
    /// Two or more of the creator's issues carry the key. Nothing was filed.
    SeveralCarriers {
        key: IssueKey,
        issues: Vec<IssueNumber>,
    },
    /// The creator's issues could not be listed for the key.
    Lookup { key: IssueKey, source: WriteError },
    /// Both creates ended with an unknown outcome, and no issue carries the key.
    Unknown { key: IssueKey },
    /// GitHub's answer does not hold what was sent: a type, a label, the milestone or a close
    /// reason.
    NotKept { issue: IssueNumber, what: String },
    /// No id was found for a field.
    NoFieldId { issue: IssueNumber, field: String },
    /// GitHub rejected a field's write twice, or once with no other id to retry with.
    FieldRejected {
        issue: IssueNumber,
        field: String,
        source: FieldError,
    },
    /// A field's read or write, or its id's resolution, failed otherwise.
    Field {
        issue: IssueNumber,
        field: String,
        detail: String,
    },
    /// Another GitHub request failed: before the issue existed when `issue` is `None`.
    Write {
        issue: Option<IssueNumber>,
        source: WriteError,
    },
}

impl fmt::Display for FilingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MarkerInBody => f.write_str("the body already holds a key marker line"),
            Self::SeveralCarriers { key, issues } => {
                let numbers: Vec<String> = issues.iter().map(|n| format!("#{}", n.0)).collect();
                write!(
                    f,
                    "the key {key} is on several issues: {}; nothing was filed",
                    numbers.join(", ")
                )
            }
            Self::Lookup { key, source } => {
                write!(f, "cannot list the issues for the key {key}: {source}")?;
                if matches!(source, WriteError::Unexpected { .. }) {
                    write!(
                        f,
                        "; a page of the listing is not the expected JSON, or the listing is \
                         longer than {} pages, which a later since trims",
                        crate::reads::MAX_PAGES
                    )?;
                }
                Ok(())
            }
            Self::Unknown { key } => write!(
                f,
                "the create's outcome is unknown after the retry and no issue carries the key \
                 {key}; a re-run with the same key is safe"
            ),
            Self::NotKept { issue, what } => {
                write!(f, "#{}: GitHub did not keep {what}", issue.0)
            }
            Self::NoFieldId { issue, field } => {
                write!(f, "#{}: no field id found for {field:?}", issue.0)
            }
            Self::FieldRejected {
                issue,
                field,
                source,
            } => write!(
                f,
                "#{}: GitHub rejected the write to {field:?} and no other field id worked \
                 ({source})",
                issue.0
            ),
            Self::Field {
                issue,
                field,
                detail,
            } => write!(f, "#{}: field {field:?}: {detail}", issue.0),
            Self::Write {
                issue: Some(issue),
                source,
            } => write!(f, "#{}: {source}", issue.0),
            Self::Write {
                issue: None,
                source,
            } => write!(f, "{source}"),
        }
    }
}

impl std::error::Error for FilingError {}

/// Files issues once per key, with the writes and the field client of one repository.
#[derive(Debug)]
pub struct IssueFiling {
    writes: IssueWrites,
    fields: FieldClient,
}

/// The issue a filing works on, once it exists.
struct Target {
    number: u64,
    url: String,
    open: bool,
    outcome: Outcome,
}

impl IssueFiling {
    /// A filing over `writes` and `fields`, which must be bound to the same repository.
    pub fn new(writes: IssueWrites, fields: FieldClient) -> Self {
        Self { writes, fields }
    }

    /// The filing whose creates probe their creator's listing once, then again after each of
    /// `waits` ([`IssueWrites::with_listing_waits`]).
    #[must_use]
    pub fn with_listing_waits(mut self, waits: Vec<Duration>) -> Self {
        self.writes = self.writes.with_listing_waits(waits);
        self
    }

    /// The permissions a token for a filing asks for: writing issues, and reading the
    /// repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::write(["issues"]).and(Permissions::read(["metadata"]))
    }

    /// Files `filing` as the module doc's steps say, looking up the key among the issues
    /// `creator` opened at or after `since`, and resolving field ids through `ids`.
    pub async fn file(
        &self,
        token: &Token,
        filing: &Filing<'_>,
        ids: &dyn FieldIds,
        creator: &Login,
        since: SystemTime,
    ) -> Result<Filed, FilingError> {
        if holds_key_marker(filing.body) {
            return Err(FilingError::MarkerInBody);
        }
        let body = with_key(filing.body, filing.key);
        let target = match self.lookup(token, filing.key, creator, since).await? {
            Some(found) => Target {
                number: found.number.0,
                url: found.url,
                open: found.state == "open",
                outcome: Outcome::Found,
            },
            None => {
                let created = self.create(token, filing, &body, creator, since).await?;
                check_created(&created, filing)?;
                Target {
                    number: created.number.0,
                    url: created.url,
                    open: true,
                    outcome: Outcome::Filed,
                }
            }
        };
        for (name, value) in filing.fields {
            self.set_field(token, ids, target.number, name, value)
                .await?;
        }
        if let (true, Some(closed)) = (target.open, &filing.closed) {
            self.close(token, target.number, closed).await?;
        }
        Ok(Filed {
            number: IssueNumber(target.number),
            url: target.url,
            outcome: target.outcome,
        })
    }

    /// The one issue among `creator`'s since `since` whose body carries `key`, `None` when none
    /// does.
    async fn lookup(
        &self,
        token: &Token,
        key: &IssueKey,
        creator: &Login,
        since: SystemTime,
    ) -> Result<Option<RecentIssue>, FilingError> {
        let listed = self
            .writes
            .recent_issues(token, creator, since)
            .await
            .map_err(|source| FilingError::Lookup {
                key: key.clone(),
                source,
            })?;
        let mut carriers: Vec<RecentIssue> = listed
            .into_iter()
            .filter(|issue| key_of(&issue.body).as_ref() == Some(key))
            .collect();
        match carriers.len() {
            0 => Ok(None),
            1 => Ok(carriers.pop()),
            _ => Err(FilingError::SeveralCarriers {
                key: key.clone(),
                issues: carriers.iter().map(|issue| issue.number.clone()).collect(),
            }),
        }
    }

    /// The created issue: one create, and after an unknown outcome a lookup, then one more
    /// create when none carries the key, then a last lookup.
    async fn create(
        &self,
        token: &Token,
        filing: &Filing<'_>,
        body: &str,
        creator: &Login,
        since: SystemTime,
    ) -> Result<CreatedIssue, FilingError> {
        let new = NewIssue {
            title: filing.title,
            body,
            labels: filing.labels,
            type_name: filing.type_name,
            milestone: filing.milestone,
        };
        for _ in 0..2 {
            match self.writes.create_issue(token, &new, creator).await {
                Ok(created) => return Ok(created),
                Err(WriteError::Exhausted(_)) => {}
                Err(source) => {
                    return Err(FilingError::Write {
                        issue: None,
                        source,
                    });
                }
            }
            if let Some(found) = self.lookup(token, filing.key, creator, since).await? {
                let number = found.number;
                return self
                    .writes
                    .read_issue(token, number.clone())
                    .await
                    .map_err(|source| FilingError::Write {
                        issue: Some(number),
                        source,
                    });
            }
        }
        Err(FilingError::Unknown {
            key: filing.key.clone(),
        })
    }

    /// Sets the field `name` on `issue` to `value` when it holds no value.
    async fn set_field(
        &self,
        token: &Token,
        ids: &dyn FieldIds,
        issue: u64,
        name: &str,
        value: &str,
    ) -> Result<(), FilingError> {
        let field = |detail: String| FilingError::Field {
            issue: IssueNumber(issue),
            field: name.to_owned(),
            detail,
        };
        let only = FieldRef {
            source: FieldSource::Field {
                name: name.to_owned(),
            },
            options: vec![value.to_owned()],
        };
        let mut skip = None;
        let mut last = None;
        for _ in 0..2 {
            let pass = self.fields.pass(token);
            let current = pass
                .read_named(IssueNumber(issue), name)
                .await
                .map_err(|e| field(e.to_string()))?;
            if current.is_some_and(|current| !current.trim().is_empty()) {
                return Ok(());
            }
            let Some(id) = ids
                .resolve(&pass, IssueNumber(issue), name, skip)
                .await
                .map_err(field)?
            else {
                return Err(match last {
                    None => FilingError::NoFieldId {
                        issue: IssueNumber(issue),
                        field: name.to_owned(),
                    },
                    Some(source) => FilingError::FieldRejected {
                        issue: IssueNumber(issue),
                        field: name.to_owned(),
                        source,
                    },
                });
            };
            match pass
                .set_field(IssueNumber(issue), &only, Some(id), Some(value))
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) if error.should_resolve_again() => {
                    skip = Some(id);
                    last = Some(error);
                }
                Err(error) => return Err(field(error.to_string())),
            }
        }
        Err(FilingError::FieldRejected {
            issue: IssueNumber(issue),
            field: name.to_owned(),
            source: last.unwrap_or(FieldError::Field(FieldFinding::WriteRejected)),
        })
    }

    /// Closes the open `issue` as `closed`, and checks the reason GitHub then holds.
    async fn close(&self, token: &Token, issue: u64, closed: &Closed) -> Result<(), FilingError> {
        let write = |source| FilingError::Write {
            issue: Some(IssueNumber(issue)),
            source,
        };
        let close = match closed {
            Closed::Completed => IssueClose::Completed,
            Closed::NotPlanned => IssueClose::NotPlanned,
            Closed::Duplicate { of } => IssueClose::Duplicate {
                of: self
                    .writes
                    .read_issue(token, of.clone())
                    .await
                    .map_err(write)?
                    .id,
            },
        };
        let answer = self
            .writes
            .close_issue(token, IssueNumber(issue), close)
            .await
            .map_err(write)?;
        if answer.state != "closed" || answer.state_reason.as_deref() != Some(closed.reason()) {
            return Err(FilingError::NotKept {
                issue: IssueNumber(issue),
                what: format!("the close as {}", closed.reason()),
            });
        }
        Ok(())
    }
}

/// Checks that `created` holds the type, every label and the milestone `filing` sent.
fn check_created(created: &CreatedIssue, filing: &Filing<'_>) -> Result<(), FilingError> {
    let not_kept = |what: String| FilingError::NotKept {
        issue: created.number.clone(),
        what,
    };
    if let Some(type_name) = filing.type_name
        && created.type_name.as_deref() != Some(type_name)
    {
        return Err(not_kept(format!("the type {type_name:?}")));
    }
    if let Some(label) = filing.labels.iter().find(|label| {
        !created
            .labels
            .iter()
            .any(|held| held.eq_ignore_ascii_case(label))
    }) {
        return Err(not_kept(format!("the label {label:?}")));
    }
    if let Some(milestone) = filing.milestone
        && created.milestone != Some(milestone)
    {
        return Err(not_kept(format!("the milestone {milestone}")));
    }
    Ok(())
}
