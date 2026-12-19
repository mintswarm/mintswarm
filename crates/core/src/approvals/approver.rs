//! The reads behind who approves (design B4, Q11): the tracker issue's owner, whether a sender
//! is its approver, a pull request's CODEOWNERS approval groups at a base ([`pr_groups`]),
//! whether its approvals cover them ([`pr_cover`]), and whom to request its review from
//! ([`choose_reviewers`]); and the one owner assignment every wait on the owner makes, to the
//! owner or, on an unowned issue, to the root code owners.
//!
//! The owner is the tracker issue's owner, as [`mintswarm_rules::approver`] defines it, not the
//! owner of a work item: owning a work item gives no right to approve it. This module reads
//! parents, roles, the CODEOWNERS file and the changed paths, and decides nothing itself.

use std::collections::BTreeMap;

use mintswarm_domain::approval::{self, ApprovalGroup, Eligibility};
use mintswarm_domain::codeowners::{self, LineError, Owner};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    AssignmentReason, Assignments, CodeOwners, Collaborators, Issue, Login, RepoRole, is_bot,
};
use mintswarm_rules::approver::{
    self as rule, Approver, Cover, IssueOwner, NotApprover, OwnerError, OwnerStep, OwnerWalk,
};

/// Why the owner of an issue could not be found or assigned.
#[derive(Debug, thiserror::Error)]
pub enum ApproverError<E: std::error::Error + 'static> {
    /// A tracker read, or the assignment, failed.
    #[error(transparent)]
    Tracker(E),
    /// The parent chain gives no owner.
    #[error(transparent)]
    Owner(OwnerError),
    /// `issue` is unowned, and no base to read its root code owners at was given, or the
    /// CODEOWNERS file there names none.
    #[error("#{}: unowned, and no root code owners to assign", issue.0)]
    NoAssignee { issue: IssueNumber },
}

/// The owner of `issue`, as the caller read it: its author when a person filed it, or else the
/// author of the nearest person-filed ancestor, read one parent at a time; with neither, the
/// issue is unowned.
pub async fn issue_owner<T: Collaborators>(
    tracker: &T,
    issue: &Issue,
) -> Result<IssueOwner, ApproverError<T::Error>> {
    let (mut walk, mut step) =
        OwnerWalk::start(issue.number.clone(), &issue.author, issue.author_is_bot);
    loop {
        match step.map_err(ApproverError::Owner)? {
            OwnerStep::Owner { owner, .. } => return Ok(IssueOwner::Person(owner)),
            OwnerStep::Unowned => return Ok(IssueOwner::Unowned),
            OwnerStep::ReadParent(number) => {
                let parent = tracker
                    .read_parent(number)
                    .await
                    .map_err(ApproverError::Tracker)?;
                step = walk.parent(parent.as_ref());
            }
        }
    }
}

/// Whether a wait for `reason` is a wait on the issue's owner: `plan`, `design`,
/// `decomposition`, `needs_input`, `external_steps` and `escalation`. A `pr` or `merge` wait
/// is on the code owners instead.
pub fn owner_reason(reason: AssignmentReason) -> bool {
    match reason {
        AssignmentReason::Plan
        | AssignmentReason::Design
        | AssignmentReason::Decomposition
        | AssignmentReason::NeedsInput
        | AssignmentReason::ExternalSteps
        | AssignmentReason::Escalation => true,
        AssignmentReason::Pr | AssignmentReason::Merge => false,
    }
}

/// The root code owners under the CODEOWNERS file at `base`, a commit the caller pins, as
/// [`rule::root_owners`] picks them; no file gives none.
pub async fn root_owners<T: CodeOwners>(tracker: &T, base: RevId) -> Result<Vec<Login>, T::Error> {
    Ok(tracker
        .read_codeowners(base)
        .await?
        .map(|file| rule::root_owners(&codeowners::parse(&file.text).rules))
        .unwrap_or_default())
}

/// Assigns `issue` for a wait of `reason` to its owner, or, when it is unowned, to its root
/// code owners at `base`, and gives the logins assigned.
///
/// The owner is `owner` when the caller already read it, or else read with [`issue_owner`].
/// With no owner, or unowned with no `base` or no root code owners there, no one is assigned.
/// Callers pass owner reasons only, those for which [`owner_reason`] holds: a `pr` or `merge`
/// wait waits on the code owners of the change, not on the owner.
pub async fn assign_owner<T: Collaborators + Assignments + CodeOwners>(
    tracker: &T,
    issue: &Issue,
    owner: Option<IssueOwner>,
    base: Option<RevId>,
    reason: AssignmentReason,
) -> Result<Vec<Login>, ApproverError<T::Error>> {
    let owner = match owner {
        Some(owner) => owner,
        None => issue_owner(tracker, issue).await?,
    };
    let logins = match owner {
        IssueOwner::Person(login) => vec![login],
        IssueOwner::Unowned => {
            let no_assignee = || ApproverError::NoAssignee {
                issue: issue.number.clone(),
            };
            let base = base.ok_or_else(no_assignee)?;
            let logins = root_owners(tracker, base)
                .await
                .map_err(ApproverError::Tracker)?;
            if logins.is_empty() {
                return Err(no_assignee());
            }
            logins
        }
    };
    tracker
        .assign(issue.number.clone(), logins.clone(), reason)
        .await
        .map_err(ApproverError::Tracker)?;
    Ok(logins)
}

/// Whether `sender`, a bot when `sender_is_bot`, is the approver of `issue`: the inner result
/// is the rule's answer, the outer one whether the reads it needs succeeded.
///
/// It reads the owner, then the sender's role with the login as given. On an unowned issue any
/// person with write access is the approver.
pub async fn issue_approver<T: Collaborators>(
    tracker: &T,
    issue: &Issue,
    sender: &Login,
    sender_is_bot: bool,
) -> Result<Result<(), NotApprover>, ApproverError<T::Error>> {
    let owner = issue_owner(tracker, issue).await?;
    let role = tracker
        .read_permission(sender.clone())
        .await
        .map_err(ApproverError::Tracker)?;
    Ok(rule::issue_approver(sender, sender_is_bot, &owner, role))
}

/// A pull request's approval groups at a base, and how far its approvals cover them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrCover {
    /// The approval groups of the changed paths, in [`approval::groups`]' order.
    pub groups: Vec<ApprovalGroup>,
    /// How far the approvals cover them, by index into `groups`.
    pub cover: Cover,
    /// The CODEOWNERS lines left out as invalid, which own nothing.
    pub line_errors: Vec<LineError>,
}

/// A pull request's approval groups at a base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrGroups {
    /// The approval groups of the changed paths, in [`approval::groups`]' order.
    pub groups: Vec<ApprovalGroup>,
    /// The CODEOWNERS lines left out as invalid, which own nothing.
    pub line_errors: Vec<LineError>,
}

/// The approval groups of `pr`'s changed paths under the CODEOWNERS file at `base`, a commit
/// the caller pins.
///
/// No CODEOWNERS file means no rules, so every path is in the unowned group. Each path a change
/// touches counts, a rename's previous one too.
pub async fn pr_groups<T: CodeOwners>(
    tracker: &T,
    pr: PrNumber,
    base: RevId,
) -> Result<PrGroups, T::Error> {
    let parsed = tracker
        .read_codeowners(base)
        .await?
        .map(|file| codeowners::parse(&file.text))
        .unwrap_or_default();
    let files = tracker.read_changed_files(pr).await?;
    let groups = approval::groups(&parsed.rules, files.iter().flat_map(|file| file.paths()));
    Ok(PrGroups {
        groups,
        line_errors: parsed.errors,
    })
}

/// Whether `approvers` cover the approval groups of `pr`'s changed paths under the CODEOWNERS
/// file at `base`, a commit the caller pins, as [`pr_groups`] reads them.
///
/// Each distinct non-bot approver's role is read once, with the login as given.
pub async fn pr_cover<T: CodeOwners + Collaborators>(
    tracker: &T,
    pr: PrNumber,
    base: RevId,
    approvers: &[Approver],
) -> Result<PrCover, T::Error> {
    let PrGroups {
        groups,
        line_errors,
    } = pr_groups(tracker, pr, base).await?;
    let mut roles = BTreeMap::new();
    for approver in approvers {
        if approver.is_bot || is_bot(&approver.login.0, None) || roles.contains_key(&approver.login)
        {
            continue;
        }
        let role = tracker.read_permission(approver.login.clone()).await?;
        roles.insert(approver.login.clone(), role);
    }
    let cover = rule::cover(&groups, approvers, &roles);
    Ok(PrCover {
        groups,
        cover,
        line_errors,
    })
}

/// Why a user code owner was left out before the reviewers were chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftOut {
    /// The owner opened the pull request.
    Author,
    /// The owner is a bot.
    Bot,
    /// The owner has this role, which cannot write to the repository.
    NoWriteAccess(RepoRole),
}

/// Why an approval group has no chosen reviewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uncovered {
    /// A team or e-mail owner owns it too, and no user can be chosen: GitHub requests those
    /// owners itself.
    LeftToGitHub,
    /// Nobody who may approve it can be asked: its user owners were all left out, or, for the
    /// unowned group, nobody was chosen at all.
    NoReviewer,
}

/// The reviewers chosen for a pull request, and what they leave out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reviewers {
    /// The approval groups of the changed paths, in [`approval::groups`]' order.
    pub groups: Vec<ApprovalGroup>,
    /// The chosen logins, as [`rule::covering_set`] chose and sorted them.
    pub chosen: Vec<Login>,
    /// The user code owners left out before the choice, each once, in the order the groups
    /// first name them.
    pub left_out: Vec<(Login, LeftOut)>,
    /// The groups no chosen login covers, by index into `groups`, in group order.
    pub uncovered: Vec<(usize, Uncovered)>,
    /// The CODEOWNERS lines left out as invalid, which own nothing.
    pub line_errors: Vec<LineError>,
}

/// The reviewers to request for `pr` under the CODEOWNERS file at `base`, a commit the caller
/// pins: the covering set of its approval groups, as [`pr_groups`] reads them and
/// [`rule::covering_set`] chooses.
///
/// Each distinct user code owner, compared without regard to ASCII case, is left out when it
/// is a bot or is `author`, and otherwise its role is read once, with the login as the file
/// spells it first; one that cannot write is left out too. A team or e-mail owner is never
/// chosen.
pub async fn choose_reviewers<T: CodeOwners + Collaborators>(
    tracker: &T,
    pr: PrNumber,
    base: RevId,
    author: Option<&Login>,
) -> Result<Reviewers, T::Error> {
    let PrGroups {
        groups,
        line_errors,
    } = pr_groups(tracker, pr, base).await?;
    let mut seen: Vec<Login> = Vec::new();
    let mut left_out: Vec<(Login, LeftOut)> = Vec::new();
    for group in &groups {
        let Eligibility::Owners(owners) = &group.eligible else {
            continue;
        };
        for owner in owners {
            let Owner::User(login) = owner else {
                continue;
            };
            if seen.iter().any(|known| same(known, login)) {
                continue;
            }
            seen.push(login.clone());
            let why = if is_bot(&login.0, None) {
                Some(LeftOut::Bot)
            } else if author.is_some_and(|author| same(author, login)) {
                Some(LeftOut::Author)
            } else {
                let role = tracker.read_permission(login.clone()).await?;
                (!role.can_write()).then_some(LeftOut::NoWriteAccess(role))
            };
            if let Some(why) = why {
                left_out.push((login.clone(), why));
            }
        }
    }
    let eligible = |login: &Login| !left_out.iter().any(|(out, _)| same(out, login));
    let set = rule::covering_set(&groups, eligible);
    let uncovered = set
        .uncovered
        .iter()
        .map(|&index| {
            let others = match &groups[index].eligible {
                Eligibility::Owners(owners) => owners
                    .iter()
                    .any(|owner| matches!(owner, Owner::Team(_) | Owner::Email(_))),
                Eligibility::AnyoneWithWriteAccess => false,
            };
            let why = if others {
                Uncovered::LeftToGitHub
            } else {
                Uncovered::NoReviewer
            };
            (index, why)
        })
        .collect();
    Ok(Reviewers {
        groups,
        chosen: set.chosen,
        left_out,
        uncovered,
        line_errors,
    })
}

/// Whether two logins name one account: GitHub compares logins without regard to ASCII case.
fn same(a: &Login, b: &Login) -> bool {
    a.0.eq_ignore_ascii_case(&b.0)
}
