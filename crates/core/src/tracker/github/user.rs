//! The writes a person starts, made with their user token (design #634 §11.1, W8): a comment,
//! an edit of their comment, a `+1` reaction, an artefact update, a label added or removed, a
//! field set, a review, and the approval comment of a design, a plan or a decomposition.
//!
//! [`UserWrites`] holds no client and no token. Each write builds the one `mintswarm-github`
//! client it needs, for that write only, with a [`ContentLimiter`] of its own and
//! [`USER_WRITE_RETRY`], and takes the user token per call, as a merge takes its token. So
//! neither the installation's content budget nor its pause after a rate limit sees a person's
//! write, and a pause one person's rate limit starts ends with that person's call. A comment's
//! and an approval's probe, and a review's, match the person's own login, so a retry after an
//! ambiguous attempt finds the person's landed comment or review, never a bot's.
//!
//! A field write's client is made
//! [`with_user_refusals`](mintswarm_github::FieldClient::with_user_refusals): it knows no field
//! id, so it reads the issue's field values, and maybe the repository's and then the
//! organisation's issue fields, before it
//! writes, and every reply of those reads and of the write is classified in the user-refusal
//! mode. The id is resolved as the installation's tracker resolves one it does not hold, and is
//! not kept.
//!
//! [`UserWrite::check`] refuses a target that does not fit the write before any request. Only
//! GitHub's 403 and 404 are [`UserWriteError::Refused`]; a 401 is
//! [`UserWriteError::Unauthorised`]; a rate limit whose wait does not fit in what is left of the
//! call's total ends the call unsent, as [`UserWriteError::RateLimited`]; anything else is
//! [`UserWriteError::Failed`]. No error carries a token or a body.

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::field::{FieldError, FieldRef, FieldSource, LabelPattern};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::retry::{
    DEFAULT_ATTEMPTS, DEFAULT_BASE_DELAY, DEFAULT_MAX_DELAY, Exhausted, Failure, RetryPolicy,
};
use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    ClientError, Clock, CommentClient, CommentError, ContentLimiter, FieldClient, FieldRefusal,
    IssueWrites, LabelWrites, LineComment, PullWriteError, ReviewEvent, ReviewWrites,
    SECONDARY_LIMIT_WAIT, Token, WriteError,
};
use mintswarm_proto::auth::v1::ActionKind;

use super::resolve_field_id;
use crate::availability::Target;

/// The retry policy of a person's write: the default attempts and delays, within 10 seconds in
/// all, so a rate limit whose wait does not fit ends the call at once with its wait, and only a
/// shorter one is waited out within the person's own request.
pub const USER_WRITE_RETRY: RetryPolicy = RetryPolicy {
    attempts: DEFAULT_ATTEMPTS,
    base_delay: DEFAULT_BASE_DELAY,
    max_delay: DEFAULT_MAX_DELAY,
    total: Duration::from_secs(10),
};

/// One write a person starts, with what GitHub takes for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserWrite {
    /// A comment on an issue or a pull request.
    Comment {
        /// The comment's text.
        body: String,
    },
    /// The comment of the target, the person's own, set to `body`.
    EditComment {
        /// The comment's new text.
        body: String,
    },
    /// A `+1` reaction on the target comment.
    React,
    /// The artefact numbered `number` on the target issue (its per-issue number) set to `body`.
    UpdateArtefact {
        /// The artefact's number on its issue.
        number: u64,
        /// The artefact's new body.
        body: String,
    },
    /// A label added to an issue or a pull request.
    AddLabel {
        /// The label's name.
        label: String,
    },
    /// A label removed from an issue or a pull request.
    RemoveLabel {
        /// The label's name.
        label: String,
    },
    /// A role's field on the target issue set to `option`, or cleared for `None`.
    SetField {
        /// The role's field, as the project maps it.
        field: FieldRef,
        /// The option to set, or `None` to clear the field.
        option: Option<String>,
    },
    /// A review of the target pull request, pinned to `commit`.
    Review {
        /// The commit the review is of.
        commit: RevId,
        /// What the review says of the pull request.
        event: ReviewEvent,
        /// The review's text.
        body: String,
        /// Its comments on lines of the diff.
        comments: Vec<LineComment>,
    },
    /// The person's approval of the target issue's design, as a comment.
    ApproveDesign {
        /// The approval's text.
        body: String,
    },
    /// The person's approval of the target issue's plan, as a comment.
    ApprovePlan {
        /// The approval's text.
        body: String,
    },
    /// The person's approval of the target issue's decomposition, as a comment.
    ApproveDecomposition {
        /// The approval's text.
        body: String,
    },
}

/// A target that does not fit its write: nothing was read, written or sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the target does not fit the {} write", .kind.as_str_name())]
pub struct InvalidTarget {
    /// The write's action.
    pub kind: ActionKind,
}

impl UserWrite {
    /// The write's action.
    pub fn kind(&self) -> ActionKind {
        match self {
            Self::Comment { .. } => ActionKind::Comment,
            Self::EditComment { .. } => ActionKind::EditComment,
            Self::React => ActionKind::React,
            Self::UpdateArtefact { .. } => ActionKind::UpdateArtefact,
            Self::AddLabel { .. } => ActionKind::AddLabel,
            Self::RemoveLabel { .. } => ActionKind::RemoveLabel,
            Self::SetField { .. } => ActionKind::SetField,
            Self::Review { .. } => ActionKind::Review,
            Self::ApproveDesign { .. } => ActionKind::ApproveDesign,
            Self::ApprovePlan { .. } => ActionKind::ApprovePlan,
            Self::ApproveDecomposition { .. } => ActionKind::ApproveDecomposition,
        }
    }

    /// What the write's webhook echo names of it, kept on its user action record for echo
    /// linking: the label's name for a label added or removed; for a field set in field mode,
    /// `<field name>=<option>`, or `<field name>=` for a clear; for a field set in labels mode,
    /// the option's label, and `None` for a clear, which no echo names; the commit for a review;
    /// and `None` for every other write.
    pub fn value(&self) -> Option<String> {
        match self {
            Self::AddLabel { label } | Self::RemoveLabel { label } => Some(label.clone()),
            Self::SetField { field, option } => match &field.source {
                FieldSource::Field { name } => {
                    Some(format!("{name}={}", option.as_deref().unwrap_or_default()))
                }
                FieldSource::Labels { label } => option.as_deref().and_then(|option| {
                    LabelPattern::new(label).map(|pattern| pattern.label(option))
                }),
            },
            Self::Review { commit, .. } => Some(commit.0.clone()),
            Self::Comment { .. }
            | Self::EditComment { .. }
            | Self::React
            | Self::UpdateArtefact { .. }
            | Self::ApproveDesign { .. }
            | Self::ApprovePlan { .. }
            | Self::ApproveDecomposition { .. } => None,
        }
    }

    /// Whether `target` fits the write, with no call: an edit and a reaction need a comment, a
    /// review a pull request, an artefact update, a field and the three approvals an issue, and a
    /// comment and the labels take an issue or a pull request. No item write takes a repository.
    ///
    /// # Errors
    ///
    /// [`InvalidTarget`] for a target of another kind.
    pub fn check(&self, target: &Target) -> Result<(), InvalidTarget> {
        let fits = match self {
            Self::EditComment { .. } | Self::React => matches!(target, Target::Comment { .. }),
            Self::Review { .. } => matches!(target, Target::Pull { .. }),
            Self::UpdateArtefact { .. }
            | Self::SetField { .. }
            | Self::ApproveDesign { .. }
            | Self::ApprovePlan { .. }
            | Self::ApproveDecomposition { .. } => matches!(target, Target::Item { .. }),
            Self::Comment { .. } | Self::AddLabel { .. } | Self::RemoveLabel { .. } => {
                matches!(target, Target::Item { .. } | Target::Pull { .. })
            }
        };
        if fits {
            Ok(())
        } else {
            Err(InvalidTarget { kind: self.kind() })
        }
    }
}

/// Why a person's write was not made, or may not have been.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UserWriteError {
    /// The target does not fit the write; nothing was sent.
    #[error(transparent)]
    Invalid(#[from] InvalidTarget),
    /// GitHub refused the write, or a read it needed, with a 403 that is not a rate limit or a
    /// 404: the person may not make it.
    #[error("GitHub refused the write: {detail}")]
    Refused {
        /// The method and path, and how GitHub refused.
        detail: String,
    },
    /// GitHub answered a call with the user token with 401: it no longer takes the token.
    #[error("GitHub did not take the user token: {detail}")]
    Unauthorised {
        /// The method and path.
        detail: String,
    },
    /// A rate limit ended the call: its wait did not fit in what was left of the call's total.
    #[error("rate limited for {wait:?}")]
    RateLimited {
        /// The wait GitHub named, or [`SECONDARY_LIMIT_WAIT`] when it named none.
        wait: Duration,
    },
    /// Any other failure.
    #[error("the write failed: {detail}")]
    Failed {
        /// What failed, without a token or a body.
        detail: String,
        /// Whether the same write may succeed later.
        may_clear: bool,
        /// Whether the write may have landed: an attempt was made before the call gave up.
        may_have_landed: bool,
    },
}

/// Makes a person's writes with their user token, building the client each needs for that write
/// only.
#[derive(Clone, Debug)]
pub struct UserWrites {
    pub(super) api_base: String,
    pub(super) clock: Clock,
}

impl UserWrites {
    /// Writes on the API at `api_base` (normally [`GITHUB_API`](mintswarm_github::GITHUB_API)),
    /// each client's limiter and probes timed by `clock`.
    pub fn new(api_base: &str, clock: Clock) -> Self {
        Self {
            api_base: api_base.to_owned(),
            clock,
        }
    }

    /// Makes `write` on `target` with the user `token` of `author`, the person's linked login,
    /// and gives the GitHub object id it returned: the comment's, the artefact's number on its
    /// issue, the reaction's or the review's; `None` for labels and fields, whose replies hold
    /// none.
    ///
    /// # Errors
    ///
    /// [`UserWriteError::Invalid`] before any request for a target that does not fit, and the
    /// other variants as the module's docs say.
    pub async fn write(
        &self,
        token: &Token,
        author: &Login,
        target: &Target,
        write: &UserWrite,
    ) -> Result<Option<String>, UserWriteError> {
        write.check(target)?;
        let (owner, repo) = target.repository().split_once('/').ok_or_else(|| {
            not_built(&ClientError::InvalidName {
                what: "repository",
                value: target.repository().to_owned(),
            })
        })?;
        let issue = IssueNumber(
            target
                .number()
                .ok_or(InvalidTarget { kind: write.kind() })?,
        );
        match write {
            UserWrite::Comment { body }
            | UserWrite::ApproveDesign { body }
            | UserWrite::ApprovePlan { body }
            | UserWrite::ApproveDecomposition { body } => {
                let client = CommentClient::new(
                    &self.api_base,
                    owner,
                    repo,
                    author.clone(),
                    self.limiter(),
                    self.clock.clone(),
                )
                .map_err(|error| not_built(&error))?
                .with_retry(USER_WRITE_RETRY);
                let comment = client
                    .post_unkeyed(token, issue, body)
                    .await
                    .map_err(comment_error)?;
                Ok(Some(comment.id.to_string()))
            }
            UserWrite::EditComment { body } => {
                let comment = self
                    .issue_writes(owner, repo)?
                    .edit_comment(token, comment_of(target, write.kind())?, body)
                    .await
                    .map_err(write_error)?;
                Ok(Some(comment.id.to_string()))
            }
            UserWrite::React => {
                let reaction = self
                    .issue_writes(owner, repo)?
                    .react(token, comment_of(target, write.kind())?)
                    .await
                    .map_err(write_error)?;
                Ok(Some(reaction.to_string()))
            }
            UserWrite::UpdateArtefact { number, body } => {
                self.issue_writes(owner, repo)?
                    .update_artifact(token, issue, *number, body)
                    .await
                    .map_err(write_error)?;
                Ok(Some(number.to_string()))
            }
            UserWrite::AddLabel { label } => {
                self.label_writes(owner, repo)?
                    .add(token, issue, &[label.as_str()])
                    .await
                    .map_err(write_error)?;
                Ok(None)
            }
            UserWrite::RemoveLabel { label } => {
                self.label_writes(owner, repo)?
                    .remove(token, issue, label)
                    .await
                    .map_err(write_error)?;
                Ok(None)
            }
            UserWrite::SetField { field, option } => {
                let client = FieldClient::new(&self.api_base, owner, repo)
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .with_user_refusals();
                set_field(&client, token, issue, field, option.as_deref())
                    .await
                    .map_err(|error| field_error(&client, error))?;
                Ok(None)
            }
            UserWrite::Review {
                commit,
                event,
                body,
                comments,
            } => {
                let review = ReviewWrites::new(&self.api_base, owner, repo, self.limiter())
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .submit(
                        token,
                        PrNumber(issue.0),
                        commit,
                        *event,
                        body,
                        comments,
                        author,
                    )
                    .await
                    .map_err(pull_error)?;
                Ok(Some(review.id.to_string()))
            }
        }
    }

    /// A content budget of the write's own.
    pub(super) fn limiter(&self) -> Arc<ContentLimiter> {
        Arc::new(ContentLimiter::new(self.clock.clone()))
    }

    fn issue_writes(&self, owner: &str, repo: &str) -> Result<IssueWrites, UserWriteError> {
        Ok(
            IssueWrites::new(&self.api_base, owner, repo, self.limiter())
                .map_err(|error| not_built(&error))?
                .with_retry(USER_WRITE_RETRY),
        )
    }

    fn label_writes(&self, owner: &str, repo: &str) -> Result<LabelWrites, UserWriteError> {
        Ok(
            LabelWrites::new(&self.api_base, owner, repo, self.limiter())
                .map_err(|error| not_built(&error))?
                .with_retry(USER_WRITE_RETRY),
        )
    }
}

/// Sets `field` on `issue` to `option` in one pass of `client` with `token`, resolving a
/// field-mode id first.
async fn set_field(
    client: &FieldClient,
    token: &Token,
    issue: IssueNumber,
    field: &FieldRef,
    option: Option<&str>,
) -> Result<(), FieldError> {
    let pass = client.pass(token);
    let id = match &field.source {
        FieldSource::Field { name } => Some(resolve_field_id(&pass, &issue, name).await?),
        FieldSource::Labels { .. } => None,
    };
    pass.set_field(issue, field, id, option).await
}

/// The comment id of the target of an edit or a reaction, which [`UserWrite::check`] admitted.
fn comment_of(target: &Target, kind: ActionKind) -> Result<u64, UserWriteError> {
    match target {
        Target::Comment { comment, .. } => Ok(*comment),
        Target::Item { .. } | Target::Pull { .. } | Target::Repository { .. } => {
            Err(InvalidTarget { kind }.into())
        }
    }
}

/// A client that could not be built: its repository's name is not one GitHub takes.
pub(super) fn not_built(error: &ClientError) -> UserWriteError {
    UserWriteError::Failed {
        detail: error.to_string(),
        may_clear: false,
        may_have_landed: false,
    }
}

/// A call its retries gave up on: a rate limit ends it with its wait, anything else may have
/// landed when an attempt was made.
pub(super) fn exhausted(exhausted: &Exhausted) -> UserWriteError {
    match exhausted.last {
        Failure::RateLimited { wait } => UserWriteError::RateLimited {
            wait: wait.unwrap_or(SECONDARY_LIMIT_WAIT),
        },
        _ => UserWriteError::Failed {
            detail: exhausted.to_string(),
            may_clear: exhausted.may_clear(),
            may_have_landed: exhausted.attempts > 0,
        },
    }
}

/// A status that is not a refusal: a server error may clear.
pub(super) fn status(detail: String, status: u16) -> UserWriteError {
    match status {
        401 => UserWriteError::Unauthorised { detail },
        _ => UserWriteError::Failed {
            detail,
            may_clear: status >= 500,
            may_have_landed: false,
        },
    }
}

/// An answer GitHub gave with a success that cannot be read: the write landed.
pub(super) fn unreadable(detail: String) -> UserWriteError {
    UserWriteError::Failed {
        detail,
        may_clear: false,
        may_have_landed: true,
    }
}

/// An issue or label write's error.
fn write_error(error: WriteError) -> UserWriteError {
    let detail = error.to_string();
    match error {
        WriteError::Refused { .. } | WriteError::NotFound { .. } => {
            UserWriteError::Refused { detail }
        }
        WriteError::Status { status: code, .. } => status(detail, code),
        WriteError::Exhausted(gave_up) => exhausted(&gave_up),
        WriteError::Unexpected { .. } => unreadable(detail),
        WriteError::InvalidName | WriteError::DuplicateName { .. } => UserWriteError::Failed {
            detail,
            may_clear: false,
            may_have_landed: false,
        },
    }
}

/// A comment's error.
fn comment_error(error: CommentError) -> UserWriteError {
    let detail = error.to_string();
    match error {
        CommentError::NotFound { .. } | CommentError::Status { status: 403, .. } => {
            UserWriteError::Refused { detail }
        }
        CommentError::Status { status: code, .. } => status(detail, code),
        CommentError::Exhausted(gave_up) => exhausted(&gave_up),
        CommentError::Unexpected { .. } => unreadable(detail),
        CommentError::Blank | CommentError::Unmarked => UserWriteError::Failed {
            detail,
            may_clear: false,
            may_have_landed: false,
        },
    }
}

/// A review's error.
pub(super) fn pull_error(error: PullWriteError) -> UserWriteError {
    let detail = error.to_string();
    match error {
        PullWriteError::Refused { .. } | PullWriteError::NotFound { .. } => {
            UserWriteError::Refused { detail }
        }
        PullWriteError::Status { status: code, .. } => status(detail, code),
        PullWriteError::Exhausted(gave_up) => exhausted(&gave_up),
        PullWriteError::Unexpected { .. } => unreadable(detail),
        PullWriteError::InvalidRev | PullWriteError::Unprocessable { .. } => {
            UserWriteError::Failed {
                detail,
                may_clear: false,
                may_have_landed: false,
            }
        }
    }
}

/// A field pass's error, its reads' and its write's alike, read through `client`'s refusal
/// forms.
fn field_error(client: &FieldClient, error: FieldError) -> UserWriteError {
    let detail = error.to_string();
    match client.refusal(&error) {
        Some(FieldRefusal::Unauthorised) => return UserWriteError::Unauthorised { detail },
        Some(FieldRefusal::Forbidden | FieldRefusal::NotFound) => {
            return UserWriteError::Refused { detail };
        }
        None => {}
    }
    match error {
        FieldError::Exhausted(gave_up) => exhausted(&gave_up),
        FieldError::Transport(_) => UserWriteError::Failed {
            detail,
            may_clear: true,
            may_have_landed: false,
        },
        FieldError::Field(_) | FieldError::Refused(_) => UserWriteError::Failed {
            detail,
            may_clear: false,
            may_have_landed: false,
        },
    }
}
