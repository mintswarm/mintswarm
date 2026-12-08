//! Commit attribution: the identity a pull request's commit counts for in the CLA check, by
//! design §9.2.
//!
//! A commit counts for its author when the code host resolved the author to an account that is
//! neither a bot nor a login under `exempt.logins`. A bot or exempt author is exempt only on a
//! verified commit whose committer is that same account and not `web-flow`, because the code
//! host verifies the committer's signature, never the author's. Any other such commit counts for
//! its committer when the commit is verified and the committer is a person, not `web-flow`, and
//! otherwise for the PR author, since an unverified committer is as freely written as an author.

use std::num::NonZeroU64;

use mintswarm_config::Cla;
use mintswarm_domain::cla::{Account, PrCommit};
use mintswarm_domain::tracker::{Login, is_bot};

/// The account GitHub commits web edits and API writes with, whatever author the caller set.
pub const WEB_FLOW: &str = "web-flow";

/// An account a contribution names: a login, with the code host's id when it is known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Who {
    /// The login.
    pub login: Login,
    /// The code host's numeric id of the account; `None` when only the login is known.
    pub id: Option<NonZeroU64>,
}

impl Who {
    /// The account's login and id.
    pub fn of(account: &Account) -> Self {
        Self {
            login: account.login.clone(),
            id: Some(account.id),
        }
    }
}

/// The identity one commit counts for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attribution {
    /// The commit's author, an account that is neither a bot nor exempt.
    Author(Who),
    /// The commit's bot or exempt author, on a verified commit it committed itself.
    Exempt(Who),
    /// The verified committer of a commit whose bot or exempt author is not exempt.
    Committer(Who),
    /// The PR author, for a bot or exempt-authored commit no verified person committed.
    PrAuthor,
    /// An author the code host resolved to no account, as the commit names it.
    Unresolved {
        /// The name the commit gives; empty when it gives none.
        name: String,
        /// The e-mail the commit gives; empty when it gives none.
        email: String,
    },
}

/// The identity `commit` counts for under `cla`.
pub fn attribute(commit: &PrCommit, cla: &Cla) -> Attribution {
    let Some(author) = &commit.author.account else {
        return Attribution::Unresolved {
            name: commit.author.name.clone().unwrap_or_default(),
            email: commit.author.email.clone().unwrap_or_default(),
        };
    };
    if !is_bot_account(author) && !is_exempt_login(&author.login, cla) {
        return Attribution::Author(Who::of(author));
    }
    if commit.verified
        && let Some(committer) = &commit.committer.account
        && !is_web_flow(&committer.login)
    {
        if committer.id == author.id {
            return Attribution::Exempt(Who::of(author));
        }
        if !is_bot_account(committer) {
            return Attribution::Committer(Who::of(committer));
        }
    }
    Attribution::PrAuthor
}

/// Whether `login` is under `exempt.logins`, ignoring ASCII case.
pub fn is_exempt_login(login: &Login, cla: &Cla) -> bool {
    cla.exempt_logins()
        .iter()
        .any(|exempt| exempt.eq_ignore_ascii_case(&login.0))
}

/// Whether `login` is `web-flow`, ignoring ASCII case.
pub fn is_web_flow(login: &Login) -> bool {
    login.0.eq_ignore_ascii_case(WEB_FLOW)
}

fn is_bot_account(account: &Account) -> bool {
    is_bot(&account.login.0, account.user_type.as_deref())
}
