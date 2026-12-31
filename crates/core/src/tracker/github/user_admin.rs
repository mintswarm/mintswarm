//! The admin writes a person starts, made with their user token (design #634 §10.2 and §12): one
//! write per endpoint admin row, branch protection, rulesets, repository settings, issue types
//! and issue fields.
//!
//! [`UserWrites::admin_write`] builds the one `mintswarm-github` client its write needs, for that
//! write only, with [`USER_WRITE_RETRY`], as the item writes do. Every client but the issue
//! fields' has a [`ContentLimiter`](mintswarm_github::ContentLimiter) of its own and takes the
//! user token per call; [`IssueFieldWrites`], the operator's `project fields setup` client, has
//! no content budget and is given the user token when it is built for the write. No admin write
//! asks for an installation token. The repository's writes go to `owner/name`, and the issue
//! types and issue fields to its owner, the organisation.
//!
//! Errors map onto [`UserWriteError`] as the item writes' do: GitHub's 403 and 404 are
//! [`UserWriteError::Refused`], a 401 [`UserWriteError::Unauthorised`], a rate limit whose wait
//! does not fit [`UserWriteError::RateLimited`], and anything else [`UserWriteError::Failed`]. A
//! ruleset holding a rule with no typed form, or a branch name git refuses, is
//! [`UserWriteError::Failed`] with nothing sent. An issue field the organisation refused with a
//! 403 or a 404 is [`UserWriteError::Refused`]; a field made, or there already with every option
//! it was given, is done; any other field answer is [`UserWriteError::Failed`].

use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    BranchProtection, BranchProtectionError, BranchProtectionWrites, ClientError, FieldCreated,
    IssueFieldWriteError, IssueFieldWrites, IssueTypeCreate, IssueTypeWrites, RepositorySettings,
    RepositorySettingsWrites, Ruleset, RulesetClient, RulesetError, Token, Written,
};
use mintswarm_proto::auth::v1::ActionKind;

use super::user::{
    USER_WRITE_RETRY, UserWriteError, UserWrites, exhausted, not_built, pull_error, status,
    unreadable,
};

/// One admin write a person starts, with what GitHub takes for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdminWrite {
    /// The whole protection of one of the repository's branches.
    BranchProtection {
        /// The branch.
        branch: BranchName,
        /// Its new protection, which replaces the one it has.
        protection: BranchProtection,
    },
    /// A ruleset created on the repository.
    Rulesets {
        /// The ruleset.
        ruleset: Ruleset,
    },
    /// The repository's settings that `settings` holds.
    RepositorySettings {
        /// The settings to set; the others are kept.
        settings: RepositorySettings,
    },
    /// An issue type created in the repository's organisation.
    IssueTypes {
        /// The type.
        issue_type: IssueTypeCreate,
    },
    /// An issue field created in the repository's organisation.
    IssueFields {
        /// The field's name.
        name: String,
        /// Its options, in order, for a single-select field; `None` for a text field.
        options: Option<Vec<String>>,
    },
}

impl AdminWrite {
    /// The write's action, one of the endpoint admin rows.
    pub fn kind(&self) -> ActionKind {
        match self {
            Self::BranchProtection { .. } => ActionKind::BranchProtection,
            Self::Rulesets { .. } => ActionKind::Rulesets,
            Self::RepositorySettings { .. } => ActionKind::RepositorySettings,
            Self::IssueTypes { .. } => ActionKind::IssueTypes,
            Self::IssueFields { .. } => ActionKind::IssueFields,
        }
    }
}

impl UserWrites {
    /// Makes the admin `write` on `repository`, `owner/name`, with the user `token`, and gives the
    /// GitHub object id it returned: the ruleset's id or the issue type's; `None` for branch
    /// protection, the repository's settings and an issue field.
    ///
    /// # Errors
    ///
    /// The variants as the module's docs say.
    pub async fn admin_write(
        &self,
        token: &Token,
        repository: &str,
        write: &AdminWrite,
    ) -> Result<Option<String>, UserWriteError> {
        let (owner, repo) = repository.split_once('/').ok_or_else(|| {
            not_built(&ClientError::InvalidName {
                what: "repository",
                value: repository.to_owned(),
            })
        })?;
        match write {
            AdminWrite::BranchProtection { branch, protection } => {
                BranchProtectionWrites::new(&self.api_base, owner, repo, self.limiter())
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .update(token, branch, protection)
                    .await
                    .map_err(protection_error)?;
                Ok(None)
            }
            AdminWrite::Rulesets { ruleset } => {
                let made = RulesetClient::new(&self.api_base, owner, repo, self.limiter())
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .create(token, ruleset)
                    .await
                    .map_err(ruleset_error)?;
                Ok(Some(made.id.to_string()))
            }
            AdminWrite::RepositorySettings { settings } => {
                RepositorySettingsWrites::new(&self.api_base, owner, repo, self.limiter())
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .update(token, settings)
                    .await
                    .map_err(pull_error)?;
                Ok(None)
            }
            AdminWrite::IssueTypes { issue_type } => {
                let made = IssueTypeWrites::new(&self.api_base, owner, self.limiter())
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .create(token, issue_type)
                    .await
                    .map_err(pull_error)?;
                Ok(Some(made.id.to_string()))
            }
            AdminWrite::IssueFields { name, options } => {
                let created = IssueFieldWrites::new(&self.api_base, owner, token.clone())
                    .map_err(|error| not_built(&error))?
                    .with_retry(USER_WRITE_RETRY)
                    .create_field(name, options.as_deref())
                    .await
                    .map_err(field_write_error)?;
                field_created(owner, &created)?;
                Ok(None)
            }
        }
    }
}

/// A write refused before any request: nothing was sent.
fn unsent(detail: String) -> UserWriteError {
    UserWriteError::Failed {
        detail,
        may_clear: false,
        may_have_landed: false,
    }
}

/// A branch protection update's error.
fn protection_error(error: BranchProtectionError) -> UserWriteError {
    match error {
        BranchProtectionError::InvalidBranch => unsent(error.to_string()),
        BranchProtectionError::Write(error) => pull_error(error),
    }
}

/// A ruleset create's error.
fn ruleset_error(error: RulesetError) -> UserWriteError {
    match error {
        RulesetError::InvalidBranch | RulesetError::UntypedRule { .. } => unsent(error.to_string()),
        RulesetError::Read(_) => unreadable(error.to_string()),
        RulesetError::Write(error) => pull_error(error),
    }
}

/// An issue field write's error, its second listing's included.
fn field_write_error(error: IssueFieldWriteError) -> UserWriteError {
    let detail = error.to_string();
    match error {
        IssueFieldWriteError::Exhausted { source, .. } => exhausted(&source),
        IssueFieldWriteError::Status {
            status: 403 | 404, ..
        } => UserWriteError::Refused { detail },
        IssueFieldWriteError::Status { status: code, .. } => status(detail, code),
        IssueFieldWriteError::Unexpected { .. } => unreadable(detail),
    }
}

/// What an issue field create did, as the write's outcome: done for a field made or there
/// already with every option it was given.
fn field_created(organisation: &str, created: &FieldCreated) -> Result<(), UserWriteError> {
    let endpoint = format!("POST /orgs/{organisation}/issue-fields");
    let every_option = created
        .options
        .iter()
        .all(|(_, written)| matches!(written, Written::Created | Written::Present));
    match created.field {
        Written::Refused(code @ (403 | 404)) => Err(UserWriteError::Refused {
            detail: format!("{endpoint}: refused with {code}"),
        }),
        Written::Created | Written::Present if every_option => Ok(()),
        Written::Created | Written::Present => Err(UserWriteError::Failed {
            detail: format!("{endpoint}: the field is there without every option"),
            may_clear: false,
            may_have_landed: true,
        }),
        Written::Refused(code) => Err(UserWriteError::Failed {
            detail: format!("{endpoint}: refused with {code}"),
            may_clear: false,
            may_have_landed: false,
        }),
    }
}
