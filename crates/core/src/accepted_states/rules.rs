//! The branch rules the ownership policy relies on, read from GitHub or stated by the host
//! operator: whether a branch requires Code Owners review and whether it dismisses stale
//! approvals.
//!
//! [`branch_rules`] reads the rules of one branch through [`BranchRulesReads`] and folds them
//! with [`fold_rules`]: each fact holds when any applicable `pull_request` rule sets it, since
//! GitHub enforces every ruleset that covers the branch. The read lists ruleset rules only, the
//! organisation's included; classic branch protection is not among them. So a read that fails,
//! and a read with no `pull_request` rule, which classic protection alone would give, count as
//! unreadable, and the operator's stated rules, when given, stand in for them.

use std::fmt;
use std::sync::Arc;

use mintswarm_config::StatedRules;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{BranchRule, Rule};

use super::{OwnershipRead, Unavailable};

/// The read's name in an [`Unavailable`].
const READ: &str = "branch_rules";

/// The two branch rules the ownership policy relies on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuleFacts {
    /// Whether a change needs a code owner's review.
    pub code_owner_review: bool,
    /// Whether a new push dismisses earlier approvals.
    pub dismiss_stale_approvals: bool,
}

impl From<StatedRules> for RuleFacts {
    fn from(stated: StatedRules) -> Self {
        Self {
            code_owner_review: stated.code_owner_review,
            dismiss_stale_approvals: stated.dismiss_stale_approvals,
        }
    }
}

/// A branch's rules, and where they come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BranchRules {
    /// Read from the branch's ruleset rules.
    Read(RuleFacts),
    /// Stated by the host operator, since they could not be read.
    Stated(RuleFacts),
    /// Neither read nor stated: why the read gave nothing.
    Unreadable(Unavailable),
}

/// The branch rules read of one repository, failing as [`Unavailable`].
pub trait BranchRulesReads: Send + Sync {
    /// The rules that apply to `branch`, from every ruleset that covers it.
    fn branch_rules<'a>(&'a self, branch: &'a BranchName) -> OwnershipRead<'a, Vec<BranchRule>>;
}

/// The branch rules reads of a placement's two repositories; the same reads when the settings
/// location is in the default repository.
#[derive(Clone)]
pub struct PlacementRules {
    /// The default repository's.
    pub default: Arc<dyn BranchRulesReads>,
    /// The settings location's repository's.
    pub settings: Arc<dyn BranchRulesReads>,
}

impl fmt::Debug for PlacementRules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacementRules").finish_non_exhaustive()
    }
}

/// The facts `rules` give, each true when any `pull_request` rule among them sets it; `None`
/// when no rule is a `pull_request` rule.
pub fn fold_rules(rules: &[BranchRule]) -> Option<RuleFacts> {
    rules
        .iter()
        .filter_map(|rule| match &rule.rule {
            Rule::PullRequest(parameters) => Some(parameters),
            _ => None,
        })
        .fold(None, |facts: Option<RuleFacts>, parameters| {
            let facts = facts.unwrap_or_default();
            Some(RuleFacts {
                code_owner_review: facts.code_owner_review || parameters.require_code_owner_review,
                dismiss_stale_approvals: facts.dismiss_stale_approvals
                    || parameters.dismiss_stale_reviews_on_push,
            })
        })
}

/// The rules of `branch` read through `reads`: [`BranchRules::Read`] when the read gives a
/// `pull_request` rule, otherwise [`BranchRules::Stated`] from `stated` when given, and
/// otherwise [`BranchRules::Unreadable`]. A name git refuses is read as nothing.
pub async fn branch_rules(
    reads: &dyn BranchRulesReads,
    branch: &BranchName,
    stated: Option<StatedRules>,
) -> BranchRules {
    let unreadable = if BranchName::is_valid(&branch.0) {
        match reads.branch_rules(branch).await {
            Ok(rules) => match fold_rules(&rules) {
                Some(facts) => return BranchRules::Read(facts),
                None => Unavailable {
                    read: READ,
                    error: "no ruleset pull_request rule applies to the branch".to_owned(),
                },
            },
            Err(unavailable) => unavailable,
        }
    } else {
        Unavailable {
            read: READ,
            error: "not a valid branch name".to_owned(),
        }
    };
    match stated {
        Some(stated) => BranchRules::Stated(stated.into()),
        None => BranchRules::Unreadable(unreadable),
    }
}
