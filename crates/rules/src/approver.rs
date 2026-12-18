//! Who may approve: the tracker issue's owner, whether a sender counts as its approver, and
//! whether a pull request's approvals cover its CODEOWNERS approval groups (design B4, Q11).
//!
//! The owner here is the tracker issue's owner: the issue's author when a person filed it, or
//! else the author of the nearest person-filed ancestor on its parent chain. An issue with
//! neither is unowned, and any person with write access, never a bot, approves it. It is not
//! the owner of a work item in [`mintswarm_domain::ownership`]: owning a work item gives no
//! right to approve it.
//!
//! - [`OwnerWalk`]: the owner walk, one parent read at a time, so the caller reads lazily.
//! - [`item_owner`]: the owner of a tracked item for trust (design D5), which differs from the
//!   walk: only an author the plane classes as itself (SELF) passes ownership on from the
//!   parent, and any other bot gives no owner.
//! - [`issue_approver`]: whether a sender is the issue's approver: a person, the owner when the
//!   issue has one, and with write access.
//! - [`root_owners`]: the root code owners, whom the waits of an unowned issue are assigned to.
//! - [`cover`]: whether the non-bot approvers with write access satisfy every approval group
//!   of a pull request's changed paths.
//! - [`covering_set`]: the user code owners to request review from, chosen so that every
//!   approval group a user can cover has one of them, and none can be dropped.
//!
//! Logins are compared without regard to ASCII case. Nothing here reads the tracker; the
//! caller supplies every read.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use mintswarm_domain::approval::{self, ApprovalGroup, Facts, Protection};
use mintswarm_domain::codeowners::{CodeOwners, Owner};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Login, ParentIssue, RepoRole, is_bot};

/// What the owner walk needs next, or the owner it found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerStep {
    /// The owner: the person who filed issue `from`.
    Owner { owner: Login, from: IssueNumber },
    /// Read this issue's parent and pass it to [`OwnerWalk::parent`].
    ReadParent(IssueNumber),
    /// The issue was filed by a bot, and no ancestor up its parent chain was filed by a
    /// person: it is unowned.
    Unowned,
}

/// The owner of a tracker issue, as the owner walk ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IssueOwner {
    /// The person who filed the issue or its nearest person-filed ancestor.
    Person(Login),
    /// No person filed the issue or any ancestor.
    Unowned,
}

/// Why the owner walk found no owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnerError {
    /// The parent chain of `issue` comes back to `at`, which it has already passed.
    Loop { issue: IssueNumber, at: IssueNumber },
    /// The author of `from`, the owner found, is not a valid login.
    InvalidLogin { from: IssueNumber, login: Login },
}

impl fmt::Display for OwnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loop { issue, at } => write!(
                f,
                "#{}: the parent chain loops at #{}; no person-filed ancestor was found",
                issue.0, at.0
            ),
            Self::InvalidLogin { from, login } => {
                write!(
                    f,
                    "#{}'s author is not a valid login: {:?}",
                    from.0, login.0
                )
            }
        }
    }
}

impl std::error::Error for OwnerError {}

/// The walk up an issue's parent chain to its owner, one parent read per step.
///
/// [`OwnerWalk::start`] takes the issue's own author. While it answers
/// [`OwnerStep::ReadParent`], the caller reads that issue's parent and passes it to
/// [`OwnerWalk::parent`], until an answer is the owner, [`OwnerStep::Unowned`] or an error.
/// Once it has answered so,
/// it answers the same again.
#[derive(Clone, Debug)]
pub struct OwnerWalk {
    issue: IssueNumber,
    seen: BTreeSet<IssueNumber>,
    outcome: Result<OwnerStep, OwnerError>,
}

impl OwnerWalk {
    /// Starts the walk at `issue`, filed by `author`, a bot when `author_is_bot`; returns the
    /// walk and its first answer.
    pub fn start(
        issue: IssueNumber,
        author: &Login,
        author_is_bot: bool,
    ) -> (Self, Result<OwnerStep, OwnerError>) {
        let mut walk = Self {
            issue: issue.clone(),
            seen: BTreeSet::from([issue.clone()]),
            outcome: Ok(OwnerStep::ReadParent(issue.clone())),
        };
        walk.outcome = walk.at(issue, Some(author), author_is_bot);
        let first = walk.outcome.clone();
        (walk, first)
    }

    /// Takes the parent read that the last [`OwnerStep::ReadParent`] asked for: `None` when the
    /// issue has no parent.
    pub fn parent(&mut self, parent: Option<&ParentIssue>) -> Result<OwnerStep, OwnerError> {
        if !matches!(self.outcome, Ok(OwnerStep::ReadParent(_))) {
            return self.outcome.clone();
        }
        self.outcome = match parent {
            None => Ok(OwnerStep::Unowned),
            Some(parent) if !self.seen.insert(parent.number.clone()) => Err(OwnerError::Loop {
                issue: self.issue.clone(),
                at: parent.number.clone(),
            }),
            Some(parent) => self.at(
                parent.number.clone(),
                parent.author.as_ref(),
                parent.author_is_bot,
            ),
        };
        self.outcome.clone()
    }

    /// The answer at `current`, filed by `author`.
    fn at(
        &self,
        current: IssueNumber,
        author: Option<&Login>,
        author_is_bot: bool,
    ) -> Result<OwnerStep, OwnerError> {
        match person(author, author_is_bot) {
            None => Ok(OwnerStep::ReadParent(current)),
            Some(login) if is_login(&login.0) => Ok(OwnerStep::Owner {
                owner: login.clone(),
                from: current,
            }),
            Some(login) => Err(OwnerError::InvalidLogin {
                from: current,
                login: login.clone(),
            }),
        }
    }
}

/// The owner of a tracked item for trust, design D5 (B15): the person who filed it, the
/// parent's owner when the plane itself (a SELF-classed author) filed it, and none when any
/// other bot did.
///
/// `author` filed the item, a bot when `author_is_bot`; `author_is_self` says whether the
/// caller classes the author as the plane's own App. `parent_owner` is the owner stored on the
/// parent's row, itself found by this rule, so a chain of SELF-filed issues resolves to the
/// first person, and one filed by another bot anywhere on the chain gives `None`.
///
/// Unlike [`OwnerWalk`], which approvals use, this never skips a bot that is not SELF. A
/// person's login that is not a valid owner login gives `None`.
pub fn item_owner(
    author: &Login,
    author_is_bot: bool,
    author_is_self: bool,
    parent_owner: Option<&Login>,
) -> Option<Login> {
    if author_is_self {
        return parent_owner.cloned();
    }
    person(Some(author), author_is_bot)
        .filter(|login| is_login(&login.0))
        .cloned()
}

/// The author when a person filed the issue: named, not flagged as a bot, and with no
/// `[bot]` login, as `assign-approvers.py`'s `person()` decides.
fn person(author: Option<&Login>, author_is_bot: bool) -> Option<&Login> {
    author.filter(|login| !author_is_bot && !is_bot(&login.0, None))
}

/// Whether `login` is a valid owner login: `^[A-Za-z0-9-]+$`.
fn is_login(login: &str) -> bool {
    !login.is_empty() && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Why a sender is not the issue's approver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotApprover {
    /// The sender is a bot.
    Bot,
    /// The issue has an owner, and the sender is not it.
    NotOwner,
    /// The sender is the owner but has this role, which cannot write to the repository.
    NoWriteAccess(RepoRole),
}

impl fmt::Display for NotApprover {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bot => f.write_str("the sender is a bot"),
            Self::NotOwner => f.write_str("the sender is not the issue's owner"),
            Self::NoWriteAccess(role) => {
                write!(f, "the sender has no write access (role {role:?})")
            }
        }
    }
}

impl std::error::Error for NotApprover {}

/// Whether `sender`, a bot when `sender_is_bot`, with `role` on the repository, is the approver
/// of an issue whose owner is `owner`.
///
/// A bot never is, whatever its role: one flagged so, or with a `[bot]` login. Then, when the
/// issue has an owner, the sender must be the owner, compared without regard to ASCII case;
/// an unowned issue takes any person. The sender must have write, maintain or admin access.
pub fn issue_approver(
    sender: &Login,
    sender_is_bot: bool,
    owner: &IssueOwner,
    role: RepoRole,
) -> Result<(), NotApprover> {
    if sender_is_bot || is_bot(&sender.0, None) {
        return Err(NotApprover::Bot);
    }
    if let IssueOwner::Person(owner) = owner
        && !sender.0.eq_ignore_ascii_case(&owner.0)
    {
        return Err(NotApprover::NotOwner);
    }
    if !role.can_write() {
        return Err(NotApprover::NoWriteAccess(role));
    }
    Ok(())
}

/// The root code owners: the individual logins of the last rule whose pattern covers every
/// path, written `*`, `**` or `/**`.
///
/// Teams, e-mail owners and bots are left out, a login named twice counts once, compared
/// without regard to ASCII case, and the order is the file's. Rules after the last such rule
/// own narrower paths and do not change it. No such rule gives none.
pub fn root_owners(rules: &CodeOwners) -> Vec<Login> {
    let Some(rule) = rules
        .rules()
        .iter()
        .rev()
        .find(|rule| matches!(rule.pattern.as_str(), "*" | "**" | "/**"))
    else {
        return Vec::new();
    };
    let mut logins: Vec<Login> = Vec::new();
    for owner in &rule.owners {
        if let Owner::User(login) = owner
            && !is_bot(&login.0, None)
            && !logins
                .iter()
                .any(|seen| seen.0.eq_ignore_ascii_case(&login.0))
        {
            logins.push(login.clone());
        }
    }
    logins
}

/// A login that approved a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approver {
    pub login: Login,
    /// Whether the login is a bot, as the review read flags it.
    pub is_bot: bool,
}

/// How far a pull request's approvals cover its approval groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cover {
    /// The indices of the groups an approver satisfies, in group order.
    pub satisfied: Vec<usize>,
    /// The indices of the groups still waiting for an approver, in group order.
    pub open: Vec<usize>,
    /// Whether there is at least one group and every group is satisfied.
    pub covered: bool,
}

/// Whether `approvers` cover every one of `groups`, with each login's role from `roles`.
///
/// Bots are dropped first, flagged or with a `[bot]` login, and a login missing from `roles`
/// has [`RepoRole::NoAccess`]. The rest go through [`approval::evaluate`] with no team members
/// and the default protection, so only the groups decide: a group owned only by teams or
/// e-mail owners stays open, and the unowned group takes any approver with write access.
/// No groups, as for a pull request that changes no path, is never covered.
pub fn cover(
    groups: &[ApprovalGroup],
    approvers: &[Approver],
    roles: &BTreeMap<Login, RepoRole>,
) -> Cover {
    let people: Vec<Login> = approvers
        .iter()
        .filter(|approver| !approver.is_bot && !is_bot(&approver.login.0, None))
        .map(|approver| approver.login.clone())
        .collect();
    let teams = BTreeMap::new();
    let has_write = |login: &Login| {
        roles
            .get(login)
            .copied()
            .unwrap_or(RepoRole::NoAccess)
            .can_write()
    };
    let facts = Facts {
        teams: &teams,
        has_write: &has_write,
    };
    let status = approval::evaluate(groups, &people, &facts, &Protection::default());
    Cover {
        covered: !groups.is_empty() && status.open.is_empty(),
        satisfied: status.satisfied,
        open: status.open,
    }
}

/// The reviewers [`covering_set`] chose, and the groups they leave uncovered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoveringSet {
    /// The chosen logins, sorted by their lower-case form, each spelt as the first group that
    /// names it spells it.
    pub chosen: Vec<Login>,
    /// The indices of the groups no chosen login covers, in group order: those whose user code
    /// owners are all bots or not `eligible`, or that only teams or e-mail owners own, and the
    /// unowned group when nobody is chosen.
    pub uncovered: Vec<usize>,
}

/// The covering set of `groups`: user code owners chosen so that every group a user can cover
/// has one of them, and none can be dropped without leaving such a group uncovered.
///
/// The candidates of a group are its [`Owner::User`] logins that are not bots and that
/// `eligible` accepts, compared without regard to ASCII case. Groups with the same candidates
/// count once. The choice is greedy: the candidate in the most groups still open, ties to the
/// lowest lower-case login, until none is open. The picks are then gone through in order, and
/// each one whose groups are all covered by the other picks still kept is dropped. The unowned
/// group is covered by anyone chosen, since everyone chosen may approve it.
///
/// The set is irredundant, not always the smallest: in rare overlaps a smaller one exists.
pub fn covering_set(groups: &[ApprovalGroup], eligible: impl Fn(&Login) -> bool) -> CoveringSet {
    let mut candidates: Vec<Login> = Vec::new();
    let mut sets: Vec<BTreeSet<usize>> = Vec::new();
    let mut uncovered = Vec::new();
    let mut unowned = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        let approval::Eligibility::Owners(owners) = &group.eligible else {
            unowned.push(index);
            continue;
        };
        let mut set = BTreeSet::new();
        for owner in owners {
            let Owner::User(login) = owner else {
                continue;
            };
            if is_bot(&login.0, None) || !eligible(login) {
                continue;
            }
            let at = match candidates
                .iter()
                .position(|seen| seen.0.eq_ignore_ascii_case(&login.0))
            {
                Some(at) => at,
                None => {
                    candidates.push(login.clone());
                    candidates.len() - 1
                }
            };
            set.insert(at);
        }
        if set.is_empty() {
            uncovered.push(index);
        } else if !sets.contains(&set) {
            sets.push(set);
        }
    }
    let lower = |at: &usize| candidates[*at].0.to_ascii_lowercase();
    let mut open: Vec<&BTreeSet<usize>> = sets.iter().collect();
    let mut picks: Vec<usize> = Vec::new();
    while !open.is_empty() {
        let best = (0..candidates.len())
            .map(|at| (open.iter().filter(|set| set.contains(&at)).count(), at))
            .filter(|(count, _)| *count > 0)
            .max_by(|(a, at_a), (b, at_b)| a.cmp(b).then_with(|| lower(at_b).cmp(&lower(at_a))));
        let Some((_, at)) = best else {
            break;
        };
        picks.push(at);
        open.retain(|set| !set.contains(&at));
    }
    let mut kept = picks.clone();
    for pick in picks {
        let others: Vec<usize> = kept.iter().copied().filter(|at| *at != pick).collect();
        let redundant = sets
            .iter()
            .filter(|set| set.contains(&pick))
            .all(|set| others.iter().any(|at| set.contains(at)));
        if redundant {
            kept = others;
        }
    }
    kept.sort_by_key(lower);
    if kept.is_empty() {
        uncovered.extend(unowned);
        uncovered.sort_unstable();
    }
    CoveringSet {
        chosen: kept.iter().map(|at| candidates[*at].clone()).collect(),
        uncovered,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(name: &str) -> Login {
        Login(name.to_owned())
    }

    #[test]
    fn person_author_is_owner() {
        assert_eq!(
            item_owner(&login("zmij"), false, false, None),
            Some(login("zmij"))
        );
        assert_eq!(
            item_owner(&login("zmij"), false, false, Some(&login("someone"))),
            Some(login("zmij")),
            "a person's own authorship wins over the parent's owner"
        );
    }

    #[test]
    fn self_author_takes_parent_owner() {
        let bee = login("mintswarm-dev-bee[bot]");
        assert_eq!(
            item_owner(&bee, true, true, Some(&login("zmij"))),
            Some(login("zmij"))
        );
        assert_eq!(item_owner(&bee, true, true, None), None);

        // The parent's owner was itself inherited from a person through a SELF-filed parent.
        let parent_owner = item_owner(&bee, true, true, Some(&login("zmij")));
        assert_eq!(
            item_owner(&bee, true, true, parent_owner.as_ref()),
            Some(login("zmij"))
        );
    }

    #[test]
    fn other_bot_has_no_owner() {
        let zmij = login("zmij");
        assert_eq!(
            item_owner(&login("renovate"), true, false, Some(&zmij)),
            None,
            "flagged as a bot"
        );
        assert_eq!(
            item_owner(&login("dependabot[bot]"), false, false, Some(&zmij)),
            None,
            "a [bot] login"
        );

        // A SELF child of an issue another bot filed has no owner either.
        let parent_owner = item_owner(&login("dependabot[bot]"), true, false, Some(&zmij));
        assert_eq!(
            item_owner(
                &login("mintswarm-dev-bee[bot]"),
                true,
                true,
                parent_owner.as_ref()
            ),
            None
        );
    }

    #[test]
    fn invalid_person_login_has_no_owner() {
        assert_eq!(item_owner(&login("not a login"), false, false, None), None);
    }
}
