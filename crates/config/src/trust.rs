//! Whom the plane trusts, design §5.3 (B4) and design #900 §7–§8, in two forms:
//!
//! - The legacy tables under `tracker` in today's `config.yaml`. `tracker.ingest` says which
//!   issues are trusted to start a job: [`Trust::trusts_owner`] is its issue-trust predicate,
//!   over an issue's labels and its owner, and [`Trust::trusts`] calls it with the issue's author.
//!   `tracker.actions` says who is trusted with each decision action, an [`ActionTable`] with one
//!   [`ActionTrust`] row per [`Action`], whose `apps` are App slugs.
//! - The intake trust of `trust.yaml`, an [`IntakeTrust`], which adds a permission rule: an
//!   owner with at least the configured [`TrustPermission`] on the tracker is trusted, unless a
//!   non-empty author list replaces that rule. The legacy predicate is the same rule with the
//!   permission rule off.
//! - The role-named action tables of `settings.yaml` `actions` and each
//!   `repository-settings/<repo-key>.yaml`, a [`RoleActionTable`] of [`RoleActionTrust`] rows
//!   whose `apps` are [`AppRole`]s. [`Action::home`] says which document each action belongs in.
//!
//! In every form only [`Action::Merge`] may trust an App. [`Action::NAMES`] is the only place the
//! action names are spelled.

use mintswarm_domain::project::AppRole;
use mintswarm_domain::tracker::{Issue, LabelSetters, Login, RepoRole, SetBy};

use crate::DocumentKind;

/// `tracker.ingest.match`: how the trusted labels and authors combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustMatch {
    /// A trusted label or a trusted author is enough.
    Any,
    /// Both a trusted label and a trusted author are needed.
    All,
}

impl TrustMatch {
    pub(crate) const NAMES: [(&'static str, TrustMatch); 2] =
        [("any", TrustMatch::Any), ("all", TrustMatch::All)];
}

/// `tracker.ingest`, typed. The default trusts nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trust {
    /// `trusted.labels`.
    pub labels: Vec<String>,
    /// `trusted.authors`.
    pub authors: Vec<Login>,
    /// The logins of the Apps mintswarm itself works as, trusted without being listed. Empty in
    /// a loaded config, which never names them: [`Trust::with_own`] adds them.
    pub own: Vec<Login>,
    /// `match`, `any` when absent.
    pub r#match: TrustMatch,
}

/// Whether an issue passes intake trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eligibility {
    /// It carries a trusted label that a trusted actor set.
    Trusted,
    /// It carries no trusted label, or each one's setter is known not to be trusted or is
    /// unknown.
    Untrusted,
    /// It carries a trusted label whose setter was not read, and no other makes it trusted.
    Unread,
}

impl Default for Trust {
    fn default() -> Self {
        Trust {
            labels: Vec::new(),
            authors: Vec::new(),
            own: Vec::new(),
            r#match: TrustMatch::Any,
        }
    }
}

impl Trust {
    /// The trust that also accepts a label set by one of `own`, the logins of the Apps
    /// mintswarm itself works as, in place of any it held.
    #[must_use]
    pub fn with_own(self, own: Vec<Login>) -> Self {
        Self { own, ..self }
    }

    /// The trusted labels among an issue's `labels`, as the issue spells them: those whose
    /// setters decide whether it is eligible.
    pub fn carried(&self, labels: &[String]) -> Vec<String> {
        carried(&self.labels, labels).cloned().collect()
    }

    /// Whether an issue with `labels`, set by `setters`, is eligible for work: it carries a
    /// trusted label that one of `authors` or `own` set, whoever wrote the issue.
    ///
    /// An unknown setter is never trusted. With several trusted labels one trusted setter is
    /// enough, and the answer is unread when none has one and a setter was not read. Labels and
    /// logins are compared ASCII case-insensitively, as GitHub treats them.
    pub fn eligible(&self, labels: &[String], setters: &LabelSetters) -> Eligibility {
        eligible(&self.labels, labels, setters, |login| {
            lists(&self.authors, login) || lists(&self.own, login)
        })
    }

    /// Whether `issue` is trusted, with its author as its owner:
    /// [`Trust::trusts_owner`] over the issue's labels and `Some(&issue.author)`.
    pub fn trusts(&self, issue: &Issue) -> bool {
        self.trusts_owner(&issue.labels, Some(&issue.author))
    }

    /// Whether an issue with `labels`, owned by `owner`, is trusted: it carries a trusted label
    /// or its owner is a trusted author under `any`, and both under `all`. The one issue-trust
    /// predicate.
    ///
    /// An issue with no owner (`None`) never has a trusted author, so under `any` only a label
    /// can trust it and under `all` nothing does. Labels and logins are compared ASCII
    /// case-insensitively, as GitHub treats them. An empty list matches nothing.
    pub fn trusts_owner(&self, labels: &[String], owner: Option<&Login>) -> bool {
        trusted(
            Rule {
                labels: &self.labels,
                permission: TrustPermission::Off,
                authors: &self.authors,
                r#match: self.r#match,
            },
            labels,
            owner,
            None,
        )
    }
}

/// `ingest.trusted.permission` in `trust.yaml`: the least permission on the tracker an owner
/// needs to be a trusted author, when the author list is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustPermission {
    /// Write access or higher.
    Write,
    /// Maintain access or higher.
    Maintain,
    /// Admin access.
    Admin,
    /// No permission is enough: the permission rule trusts no one.
    Off,
}

impl TrustPermission {
    /// Each value's name in `ingest.trusted.permission`.
    pub const NAMES: [(&'static str, TrustPermission); 4] = [
        ("write", TrustPermission::Write),
        ("maintain", TrustPermission::Maintain),
        ("admin", TrustPermission::Admin),
        ("none", TrustPermission::Off),
    ];

    /// Whether an owner with the role `role` on the tracker has at least this permission.
    pub fn admits(self, role: RepoRole) -> bool {
        match self {
            TrustPermission::Write => {
                matches!(role, RepoRole::Write | RepoRole::Maintain | RepoRole::Admin)
            }
            TrustPermission::Maintain => matches!(role, RepoRole::Maintain | RepoRole::Admin),
            TrustPermission::Admin => role == RepoRole::Admin,
            TrustPermission::Off => false,
        }
    }
}

/// `ingest` in `trust.yaml`, typed. The default trusts nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntakeTrust {
    /// `trusted.labels`.
    pub labels: Vec<String>,
    /// `trusted.permission`, `write` when absent from a present `ingest`.
    pub permission: TrustPermission,
    /// `trusted.authors`: when not empty, it replaces the permission rule.
    pub authors: Vec<Login>,
    /// `match`, `any` when absent.
    pub r#match: TrustMatch,
}

impl Default for IntakeTrust {
    fn default() -> Self {
        IntakeTrust {
            labels: Vec::new(),
            permission: TrustPermission::Off,
            authors: Vec::new(),
            r#match: TrustMatch::Any,
        }
    }
}

impl IntakeTrust {
    /// Whether an issue with `labels`, set by `setters`, is eligible for work, as
    /// [`Trust::eligible`] decides it: the setter is one of `own`, the Apps mintswarm itself
    /// works as, or is trusted by these settings.
    ///
    /// A non-empty `authors` decides alone which other setters are trusted. With `authors`
    /// empty, the setter's role on the tracker, from `role_of`, must be known (`Some`) and
    /// admitted by [`IntakeTrust::permission`]; [`TrustPermission::Off`] admits no one.
    pub fn eligible(
        &self,
        own: &[Login],
        labels: &[String],
        setters: &LabelSetters,
        role_of: impl Fn(&Login) -> Option<RepoRole>,
    ) -> Eligibility {
        eligible(&self.labels, labels, setters, |login| {
            lists(own, login)
                || if self.authors.is_empty() {
                    role_of(login).is_some_and(|role| self.permission.admits(role))
                } else {
                    lists(&self.authors, login)
                }
        })
    }

    /// Whether an issue with `labels`, owned by `owner` whose role on the tracker is
    /// `permission`, is trusted: it carries a trusted label or its owner is a trusted author
    /// under `any`, and both under `all`.
    ///
    /// The owner is a trusted author when listed in a non-empty `authors`, which decides alone.
    /// With `authors` empty, the owner's role must be known (`Some`) and admitted by
    /// [`IntakeTrust::permission`]; [`TrustPermission::Off`] admits no one. An issue with no owner
    /// never has a trusted author. Labels and logins are compared ASCII case-insensitively.
    pub fn trusts_owner(
        &self,
        labels: &[String],
        owner: Option<&Login>,
        permission: Option<RepoRole>,
    ) -> bool {
        trusted(
            Rule {
                labels: &self.labels,
                permission: self.permission,
                authors: &self.authors,
                r#match: self.r#match,
            },
            labels,
            owner,
            permission,
        )
    }
}

/// Whether `logins` names `login`, compared ASCII case-insensitively.
fn lists(logins: &[Login], login: &Login) -> bool {
    logins
        .iter()
        .any(|listed| listed.0.eq_ignore_ascii_case(&login.0))
}

/// The labels of `labels` that `trusted` names, compared ASCII case-insensitively.
fn carried<'a>(trusted: &[String], labels: &'a [String]) -> impl Iterator<Item = &'a String> {
    labels
        .iter()
        .filter(|label| trusted.iter().any(|t| t.eq_ignore_ascii_case(label)))
}

/// The one intake trust rule: whether an issue with `labels`, set by `setters`, carries one of
/// the `trusted` labels set by a login `trusts` accepts.
fn eligible(
    trusted: &[String],
    labels: &[String],
    setters: &LabelSetters,
    trusts: impl Fn(&Login) -> bool,
) -> Eligibility {
    let mut answer = Eligibility::Untrusted;
    for label in carried(trusted, labels) {
        match setters.get(label) {
            Some(SetBy::Known(setter)) if trusts(&setter.login) => return Eligibility::Trusted,
            Some(_) => {}
            None => answer = Eligibility::Unread,
        }
    }
    answer
}

/// The settings the one issue-trust rule reads.
struct Rule<'a> {
    labels: &'a [String],
    permission: TrustPermission,
    authors: &'a [Login],
    r#match: TrustMatch,
}

/// The one issue-trust rule, which [`Trust::trusts_owner`] calls with the permission rule off and
/// [`IntakeTrust::trusts_owner`] with its own.
fn trusted(
    rule: Rule<'_>,
    labels: &[String],
    owner: Option<&Login>,
    permission: Option<RepoRole>,
) -> bool {
    let label = labels
        .iter()
        .any(|label| rule.labels.iter().any(|t| t.eq_ignore_ascii_case(label)));
    let author = owner.is_some_and(|owner| {
        if rule.authors.is_empty() {
            permission.is_some_and(|role| rule.permission.admits(role))
        } else {
            rule.authors
                .iter()
                .any(|t| t.0.eq_ignore_ascii_case(&owner.0))
        }
    });
    match rule.r#match {
        TrustMatch::Any => label || author,
        TrustMatch::All => label && author,
    }
}

/// A decision action whose actor the plane checks against `tracker.actions`.
///
/// The discriminants index [`Action::NAMES`] and the rows of an [`ActionTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    /// Approving a plan.
    ApprovePlan,
    /// Approving a design.
    ApproveDesign,
    /// Approving a decomposition.
    ApproveDecomposition,
    /// Approving a pull request.
    ApprovePr,
    /// Merging a pull request.
    Merge,
}

/// The number of actions, and of rows in an [`ActionTable`].
const ACTIONS: usize = 5;

impl Action {
    /// Each action's name in `tracker.actions`, in discriminant order. The only place the names
    /// are spelled.
    pub const NAMES: [(&'static str, Action); ACTIONS] = [
        ("approve_plan", Action::ApprovePlan),
        ("approve_design", Action::ApproveDesign),
        ("approve_decomposition", Action::ApproveDecomposition),
        ("approve_pr", Action::ApprovePr),
        ("merge", Action::Merge),
    ];

    /// Every action, in [`Action::NAMES`] order.
    pub const ALL: [Action; ACTIONS] = {
        let mut all = [Action::ApprovePlan; ACTIONS];
        let mut n = 0;
        while n < ACTIONS {
            all[n] = Action::NAMES[n].1;
            // NAMES is in discriminant order, so `as_str` and the table can index by it.
            assert!(Action::NAMES[n].1 as usize == n);
            n += 1;
        }
        all
    };

    /// The action's name in `tracker.actions`.
    pub const fn as_str(self) -> &'static str {
        Action::NAMES[self as usize].0
    }

    /// The action named `name`, if one is.
    pub fn from_name(name: &str) -> Option<Action> {
        Action::NAMES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, action)| *action)
    }

    /// The document the action's row belongs in: `settings.yaml` for the project's approvals,
    /// and the repository settings document for [`Action::ApprovePr`] and [`Action::Merge`], which
    /// act on a code repository.
    pub fn home(self) -> DocumentKind {
        match self {
            Action::ApprovePlan | Action::ApproveDesign | Action::ApproveDecomposition => {
                DocumentKind::Settings
            }
            Action::ApprovePr | Action::Merge => DocumentKind::RepositorySettings,
        }
    }
}

/// `people` of an action row, in `tracker.actions` and in the role-named actions blocks of
/// `settings.yaml` and the repository settings documents: which people are trusted with an
/// action.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum People {
    /// The issue's owner, with write access and not a bot, or, on an unowned issue, any person
    /// with write access, not a bot; issue approvals only.
    IssueOwner,
    /// The owners `CODEOWNERS` gives for the change; [`Action::ApprovePr`] only.
    Codeowners,
    /// No one; allowed in every row.
    #[default]
    None,
}

impl People {
    /// Each rule's name in `people` of an action row, in every actions block.
    pub const NAMES: [(&'static str, People); 3] = [
        ("issue_owner", People::IssueOwner),
        ("codeowners", People::Codeowners),
        ("none", People::None),
    ];

    /// Whether the rule may stand in `action`'s row.
    pub fn allowed_in(self, action: Action) -> bool {
        match self {
            People::IssueOwner => matches!(
                action,
                Action::ApprovePlan | Action::ApproveDesign | Action::ApproveDecomposition
            ),
            People::Codeowners => action == Action::ApprovePr,
            People::None => true,
        }
    }
}

/// One `tracker.actions.<action>` row. The default trusts no one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionTrust {
    /// `people`.
    pub people: People,
    /// `apps`: App slugs, without the `[bot]` suffix their logins carry; empty in every row
    /// but [`Action::Merge`].
    pub apps: Vec<String>,
    /// `required_checks`: the names of the keeper checks, the check runs `apps` make, that must
    /// be `success` for a merge when they are on the head; a listed check with no run on the
    /// head does not block the merge. Empty in every row but [`Action::Merge`].
    pub required_checks: Vec<String>,
}

/// `tracker.actions`, typed: one row for every [`Action`], so no row can be missing. The default
/// trusts no one with any action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionTable {
    rows: [ActionTrust; ACTIONS],
}

impl ActionTable {
    /// `action`'s row.
    pub fn get(&self, action: Action) -> &ActionTrust {
        &self.rows[action as usize]
    }

    pub(crate) fn get_mut(&mut self, action: Action) -> &mut ActionTrust {
        &mut self.rows[action as usize]
    }

    /// The table with `action`'s row set to `row`, for a table built in code.
    ///
    /// Nothing here checks the row against its action: the loader of `tracker.actions` checks
    /// [`People::allowed_in`] and the App rule, this builder does not.
    ///
    /// ```
    /// use mintswarm_config::{Action, ActionTable, ActionTrust, People};
    ///
    /// let owner = ActionTrust {
    ///     people: People::IssueOwner,
    ///     apps: Vec::new(),
    ///     required_checks: Vec::new(),
    /// };
    /// let table = ActionTable::default()
    ///     .with(Action::ApprovePlan, owner.clone())
    ///     .with(Action::ApproveDesign, owner.clone())
    ///     .with(Action::ApproveDecomposition, owner);
    /// assert_eq!(table.get(Action::ApproveDesign).people, People::IssueOwner);
    /// assert_eq!(table.get(Action::Merge).people, People::None);
    /// ```
    #[must_use]
    pub fn with(mut self, action: Action, row: ActionTrust) -> Self {
        *self.get_mut(action) = row;
        self
    }
}

/// One row of a role-named actions block: `settings.yaml` `actions.<action>` or
/// `actions.<action>` in a repository settings document. The default trusts no one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleActionTrust {
    /// `people`.
    pub people: People,
    /// `apps`: App roles; empty in every row but [`Action::Merge`], whose only allowed role is
    /// [`AppRole::Keeper`].
    pub apps: Vec<AppRole>,
    /// `required_checks`: the names of the keeper checks that must be `success` for a merge when
    /// they are on the head; a listed check with no run on the head does not block the merge.
    /// Empty in every row but [`Action::Merge`].
    pub required_checks: Vec<String>,
}

/// A role-named actions block, typed: one row for every [`Action`], an absent row trusting no
/// one. The default trusts no one with any action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleActionTable {
    rows: [RoleActionTrust; ACTIONS],
}

impl RoleActionTable {
    /// `action`'s row.
    pub fn get(&self, action: Action) -> &RoleActionTrust {
        &self.rows[action as usize]
    }

    pub(crate) fn get_mut(&mut self, action: Action) -> &mut RoleActionTrust {
        &mut self.rows[action as usize]
    }
}
