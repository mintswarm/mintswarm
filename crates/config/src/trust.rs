//! Whom the plane trusts, design §5.3 (B4) and design #900 §7–§8, in two forms:
//!
//! - The legacy tables under `tracker` in today's `config.yaml`. `tracker.ingest` says which
//!   issues are trusted to start a job: [`Trust::eligible`] is its predicate, over an issue's
//!   labels and who set them. Who wrote the issue does not count.
//!   [`Trust::accepts`] extends it to the issue's title and body, by the edits made since.
//!   `tracker.actions` says who is trusted with each decision action, an [`ActionTable`] with one
//!   [`ActionTrust`] row per [`Action`], whose `apps` are App slugs.
//! - The intake trust of `trust.yaml`, an [`IntakeTrust`], which adds a permission rule: whoever
//!   has at least the configured [`TrustPermission`] on the tracker may set the trusted label,
//!   unless a non-empty author list replaces that rule. [`IntakeTrust::eligible`] decides by the
//!   same rule over labels and setters.
//! - The role-named action tables of `settings.yaml` `actions` and each
//!   `repository-settings/<repo-key>.yaml`, a [`RoleActionTable`] of [`RoleActionTrust`] rows
//!   whose `apps` are [`AppRole`]s. [`Action::home`] says which document each action belongs in.
//!
//! In every form only [`Action::Merge`] may trust an App. [`Action::NAMES`] is the only place the
//! action names are spelled.

use mintswarm_domain::issue_text::{IssueText, TextChange};
use mintswarm_domain::project::AppRole;
use mintswarm_domain::tracker::{LabelSetters, Login, RepoRole, SetBy, deciding_change};

use crate::DocumentKind;

/// `tracker.ingest`, typed. The default trusts nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trust {
    /// `trusted.labels`.
    pub labels: Vec<String>,
    /// `trusted.authors`: the people who may set a trusted label.
    pub authors: Vec<Login>,
    /// The logins of the Apps mintswarm itself works as, trusted without being listed. Empty in
    /// a loaded config, which never names them: [`Trust::with_own`] adds them.
    pub own: Vec<Login>,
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
        eligible(&self.labels, labels, setters, |login| self.trusts(login))
    }

    /// Whether `login` is a trusted actor: one of `authors` or of `own`.
    fn trusts(&self, login: &Login) -> bool {
        lists(&self.authors, login) || lists(&self.own, login)
    }

    /// Whether a job may work from `text`: a trusted actor took it in or wrote it, and every
    /// later edit is a trusted actor's.
    ///
    /// The starting point is the newest event by which a trusted actor set a trusted label that
    /// the issue still carries, judged as [`Trust::eligible`] judges it. Without one, `start`
    /// says whether an issue a trusted actor wrote starts at its creation.
    ///
    /// Every title change and body edit after the starting point must be a trusted actor's, not
    /// only the last one, and an editor the tracker does not name is none. An edit in the same
    /// second as the starting event counts as after it, and so does a title change newer in the
    /// timeline. A body edit comes from another list, so its time alone places it. After a
    /// creation come all of them.
    pub fn accepts(&self, text: &IssueText, start: TextStart) -> Acceptance {
        let (from, index) = match self.label_start(text) {
            Some((index, from)) => (from, Some(index)),
            None => match &text.author {
                Some(author) if start == TextStart::LabelOrAuthor && self.trusts(author) => {
                    (StartedAt::Creation(author.clone()), None)
                }
                _ => return Acceptance::NotTakenIn,
            },
        };
        let since = match index {
            Some(index) => text.events[index].at.as_deref(),
            None => Some(text.created_at.as_str()),
        };
        // From a creation, and from an event without a time, every edit counts as after it.
        let after = |at: Option<&str>| match (index, at, since) {
            (Some(_), Some(at), Some(since)) => at >= since,
            _ => true,
        };
        let titles =
            text.events
                .iter()
                .enumerate()
                .filter_map(|(place, event)| match &event.change {
                    TextChange::Title(actor) => {
                        let newer = index.is_some_and(|index| place < index);
                        (newer || after(event.at.as_deref())).then(|| TextEdit {
                            part: TextPart::Title,
                            editor: actor.as_ref().map(|actor| actor.login.clone()),
                            at: event.at.clone().unwrap_or_default(),
                        })
                    }
                    TextChange::Label(_) => None,
                });
        let bodies = text
            .edits
            .iter()
            .filter(|edit| after(Some(&edit.at)))
            .map(|edit| TextEdit {
                part: TextPart::Body,
                editor: edit.editor.clone(),
                at: edit.at.clone(),
            });
        let oldest = titles
            .chain(bodies)
            .filter(|edit| !edit.editor.as_ref().is_some_and(|login| self.trusts(login)))
            .min_by(|a, b| a.at.cmp(&b.at));
        if let Some(edit) = oldest {
            return Acceptance::Edited { edit, from };
        }
        // An event the tracker did not show may be a title change. After a label event there is
        // none: it would decide who set the label.
        let hidden = index.is_none()
            && text
                .events
                .iter()
                .filter_map(|event| event.label_change())
                .any(|change| change.label.is_none());
        let newest_edit = text
            .edits
            .iter()
            .map(|edit| edit.at.as_str())
            .chain(text.last_edited_at.as_deref())
            .max();
        let body_settled = index.is_some() && newest_edit.is_some_and(|at| !after(Some(at)));
        if !text.title_accounted || !(text.body_accounted || body_settled) {
            return Acceptance::Unread;
        }
        if hidden {
            return Acceptance::Hidden(from);
        }
        Acceptance::Accepted(from)
    }

    /// The newest event of `text` by which a trusted actor set a trusted label it still carries,
    /// by its index.
    fn label_start(&self, text: &IssueText) -> Option<(usize, StartedAt)> {
        self.carried(&text.labels)
            .into_iter()
            .filter_map(|label| {
                let changes = text.events.iter().filter_map(|event| event.label_change());
                let deciding = deciding_change(&label, changes)?;
                let mut setters = LabelSetters::default();
                setters.insert(&label, SetBy::of(Some(deciding)));
                let alone = std::slice::from_ref(&label);
                if self.eligible(alone, &setters) != Eligibility::Trusted {
                    return None;
                }
                let index = text.events.iter().position(|event| {
                    event
                        .label_change()
                        .is_some_and(|change| std::ptr::eq(change, deciding))
                })?;
                let setter = deciding.actor.as_ref()?.login.clone();
                Some((index, StartedAt::Label { label, setter }))
            })
            .min_by_key(|(index, _)| *index)
    }
}

/// Where the judgement of an issue's text may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextStart {
    /// Only at a trusted label a trusted actor set: an issue entering work.
    Label,
    /// There, or without one at the creation of an issue a trusted actor wrote: a parent, whose
    /// text a job is given.
    LabelOrAuthor,
}

/// The event by which a trusted actor made an issue's text count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartedAt {
    /// `setter` set the trusted `label`, as the issue spells it.
    Label { label: String, setter: Login },
    /// This author created the issue.
    Creation(Login),
}

/// A part of an issue's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPart {
    Title,
    Body,
}

/// One edit of an issue's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    /// The part it changed.
    pub part: TextPart,
    /// Who made it; `None` when the tracker names no one.
    pub editor: Option<Login>,
    /// When, RFC 3339.
    pub at: String,
}

/// Whether an issue's title and body may be handed to a job, as [`Trust::accepts`] decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acceptance {
    /// The text counts, from this starting point.
    Accepted(StartedAt),
    /// The text has no starting point: no trusted actor took it in or, where that is enough,
    /// wrote it.
    NotTakenIn,
    /// `edit`, made after the starting point `from`, is the oldest that does not count.
    Edited { edit: TextEdit, from: StartedAt },
    /// The history read does not account for the text, so there is no answer.
    Unread,
    /// The history accounts for the text, but after its creation, the starting point `from`, holds
    /// an event the tracker does not show, which may have changed the title. A later read shows it
    /// no better: a trusted label set by a trusted actor is the one way to take the text in.
    Hidden(StartedAt),
}

/// `ingest.trusted.permission` in `trust.yaml`: the least permission on the tracker that trusts
/// whoever set a trusted label, when the author list is empty.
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

    /// Whether the role `role` on the tracker has at least this permission.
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
}

impl Default for IntakeTrust {
    fn default() -> Self {
        IntakeTrust {
            labels: Vec::new(),
            permission: TrustPermission::Off,
            authors: Vec::new(),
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
