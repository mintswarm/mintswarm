//! The factory branch rule: the issue a `mintswarm/<N>-<slug>` branch names. The keeper's
//! `checks::linked_issue` and the fact backfill's pull request facts both read it here, so the
//! live merge facts and the backfilled ones go on the same item.

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::vcs::BranchName;

/// The prefix of every factory branch.
pub const BRANCH_PREFIX: &str = "mintswarm/";

/// The issue a factory branch names: `N` of `mintswarm/<N>-<slug>`, or `None` for any other
/// branch.
pub fn factory_issue(branch: &BranchName) -> Option<IssueNumber> {
    let rest = branch.0.strip_prefix(BRANCH_PREFIX)?;
    let (number, slug) = rest.split_once('-')?;
    if number.is_empty() || slug.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().map(IssueNumber)
}
