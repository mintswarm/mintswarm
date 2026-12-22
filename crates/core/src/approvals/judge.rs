//! The approval judge, design #548 §6.3: every command comment of an issue, judged in one pass.
//!
//! [`judge`] is pure: the caller reads the issue, its comments, its owner and that owner's
//! role, its `msw-state` value and, when needed, that value's history, and passes them in
//! [`Facts`]; nothing here reads or writes. Each `approve` or `reject` a person posted is judged by the nine ordered checks of
//! §6.3, and the first that fails is its [`Refusal`]; one that passes every check is bound to
//! the current approval package's kind, URL, comment id and sha256. A `reject` that names a
//! target stage and passes all nine is refused by a tenth check, because the plane does not act
//! on targets yet; it decides nothing. An `approve` that passes the first ten is refused by an
//! eleventh check when the package has no binding list, or one that does not read
//! ([`command::bindings`]), so the session posts a new package; a `reject` approves nothing and
//! needs no list. A passing command's [`Binding`] carries the list's entries. A `help` or a near
//! miss gets its answer's context, and a partial reading is answered only by its near miss, if it
//! has one.
//!
//! The judge reads no artefact. Check 12, that each listed artefact's canonical bytes still hash
//! to its entry, is applied after judging, by
//! [`write::check_and_store`](super::write::check_and_store), before anything is written.
//!
//! [`judge_label`] judges the sender of a `plan approved` label the same way, by checks 1–4, 6, 7
//! and 11: the label is the command, the `approve_plan` row is its action whatever the package,
//! and the delivery's time is its time.
//!
//! The plane's own comments, those by one of [`Facts::self_logins`], are where packages,
//! records and answers come from. One that opens with a package or record marker is never a
//! command; any other that holds a command line is judged as a bot's. A command one of them
//! already answers gives no outcome, so a delivery seen twice is answered once. The one
//! exception is the no-owner refusal (check 3, [`Refusal::NoOwner`]): a command whose only
//! answers are that refusal is judged again, since the issue may since read as unowned, which
//! any person with write access approves. Refused again, it gives no outcome, so it is never
//! answered twice. One not after the latest package stays answered, since check 7 refuses it.
//!
//! Check 5 asks whether the issue was `awaiting approval` when the command was posted, not when
//! it is judged. While the value is `awaiting approval` it passes at once. Otherwise it replays
//! the `msw-state` history, [`Facts::history`], to the command's time. The history is used only
//! when it is [`placed`], its whole replay reading as the current value. The command passes when
//! the issue was `awaiting approval` both before the command's second and after every change in
//! it, so a change in the same second fails closed. A history not read, or not placed, judges
//! the current value. A replay reads as a value thus: no option is `none`, one option is that
//! option, the `awaiting approval` and `plan approved` pair is `plan approved`, and any other set
//! reads as no value.
//!
//! Comments are taken in `(created_at, id)` order. "Predates" and "edited" compare the RFC 3339
//! strings as the tracker gives them.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;

use mintswarm_config::{
    AWAITING_APPROVAL, Action, ActionTable, NONE, PLAN_APPROVED, People, Stage,
};
use mintswarm_domain::field::{FieldChange, options_after};
use mintswarm_domain::tracker::{Comment, Issue, Login, RepoRole, is_bot};
use mintswarm_rules::approver::{IssueOwner, NotApprover, issue_approver};
use mintswarm_rules::command::{
    self, BindingEntry, BindingsError, Command, Hint, PackageKind, PackageRead, Reading, TARGETS,
};
use mintswarm_rules::render::decision::{self, Marker, Ruling};
use mintswarm_rules::render::message::{Messages, Reason, Rendered};
use mintswarm_rules::template::RenderFault;

use super::trigger::Sender;
use super::write::StoreRefusal;
use crate::tracker::UNTRUSTED_ISSUE;

/// Who approves the issue, as the caller read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approver<'a> {
    /// The owner was not read, because [`needs_approver`] said no command needs it.
    NotRead,
    /// The parent chain gives no owner.
    NoOwner,
    /// The issue's owner and the owner's role on the repository.
    Owner { login: &'a Login, role: RepoRole },
    /// The issue is unowned, so any person with write access approves it: the role of each
    /// person whose command is judged, by login as given. A login missing from `roles` has
    /// [`RepoRole::NoAccess`].
    Unowned {
        roles: &'a BTreeMap<Login, RepoRole>,
    },
}

impl Approver<'_> {
    /// Whether a person's command by `author` could decide: the owner's, compared ASCII
    /// case-insensitively, or, on an unowned issue, one whose author can write; with no owner
    /// read, or none found, no command can.
    fn could_decide(&self, author: &Login) -> bool {
        match self {
            Self::NotRead | Self::NoOwner => false,
            Self::Owner { login, .. } => author.0.eq_ignore_ascii_case(&login.0),
            Self::Unowned { roles } => role_in(roles, author).can_write(),
        }
    }
}

/// `login`'s role in `roles`, [`RepoRole::NoAccess`] when missing.
fn role_in(roles: &BTreeMap<Login, RepoRole>, login: &Login) -> RepoRole {
    roles.get(login).copied().unwrap_or(RepoRole::NoAccess)
}

/// What the judge is given: the caller's fresh reads and the repository's settings.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    /// The issue, as re-read.
    pub issue: &'a Issue,
    /// All its comments, in any order.
    pub comments: &'a [Comment],
    /// Whether the issue passes intake trust, for check 2.
    pub trusted: bool,
    /// The owner and role, for checks 3 and 4.
    pub approver: Approver<'a>,
    /// The `msw-state` value, `none` when unset.
    pub state: &'a str,
    /// The `msw-state` changes in timeline order, which check 5 replays to a command's time
    /// when `state` is not `awaiting approval`; `None` when they were not read, as they are read
    /// only on need.
    pub history: Option<&'a [FieldChange]>,
    /// `tracker.actions`, whose row for the package's kind check 3 reads.
    pub actions: &'a ActionTable,
    /// The plane's own logins, whose comments are its packages, records and answers.
    pub self_logins: &'a [Login],
}

/// The latest approval package on an issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package<'a> {
    /// The package's comment.
    pub comment: &'a Comment,
    /// What it asks to approve.
    pub kind: PackageKind,
    /// The digest its second line binds; `None` when the package is not current.
    pub sha256: Option<String>,
    /// Its binding list as [`command::bindings`] reads it: empty when it has none.
    pub bindings: Result<Vec<BindingEntry>, BindingsError>,
}

impl Package<'_> {
    /// What a command passing every check on this package binds, with the list's entries, none
    /// when the list does not read; `None` when the package is not current.
    pub fn binding(&self) -> Option<Binding> {
        Some(Binding {
            kind: self.kind,
            package_url: self.comment.url.clone(),
            package_id: self.comment.id,
            sha256: self.sha256.clone()?,
            entries: self.bindings.clone().unwrap_or_default(),
        })
    }

    /// Check 11: the package's binding list holds entries and reads.
    fn list_check(&self) -> Result<(), Refusal> {
        match &self.bindings {
            Ok(entries) if entries.is_empty() => Err(Refusal::NoBindingList),
            Ok(_) => Ok(()),
            Err(error) => Err(Refusal::BadBindingList(error.clone())),
        }
    }
}

/// What a passing command binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// The package's kind, the decision's context.
    pub kind: PackageKind,
    /// The package comment's URL.
    pub package_url: String,
    /// The package comment's id.
    pub package_id: u64,
    /// The digest the package's second line binds.
    pub sha256: String,
    /// Every artefact the package's binding list binds, the main one included; empty when the
    /// package has none.
    pub entries: Vec<BindingEntry>,
}

/// Why a command is not carried out, one class per failing check of §6.3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Check 1: the sender is a bot, the plane's own logins included.
    Bot,
    /// Check 2: the issue is not trusted.
    Untrusted,
    /// Check 3: the action's row in `tracker.actions` does not trust the issue's owner.
    NotTrustedWith(Action),
    /// Check 3: the issue's parent chain gives no owner.
    NoOwner,
    /// Check 3: the sender is not the issue's owner.
    NotOwner,
    /// Check 4: the sender, the owner or, on an unowned issue, any person, has this role,
    /// which cannot write.
    NoWriteAccess(RepoRole),
    /// Check 5: the issue is not awaiting approval; its `msw-state` value.
    NotAwaiting(String),
    /// Check 6: the issue has no current approval package.
    NoPackage,
    /// Check 7: the command is not after the current package.
    Predates,
    /// Check 8: the command was edited after it was posted.
    Edited,
    /// Check 9: the current package is already decided.
    AlreadyDecided,
    /// Check 10: the `reject` names this target stage, which the plane does not act on yet.
    TargetNotActedOn(Stage),
    /// Check 11: the approved package has no binding list.
    NoBindingList,
    /// Check 11: the approved package's binding list does not read.
    BadBindingList(BindingsError),
    /// Check 12, applied after judging by
    /// [`write::check_and_store`](super::write::check_and_store): a listed artefact cannot be
    /// approved as listed, for this reason, which names the entry.
    Bytes(StoreRefusal),
}

impl Refusal {
    /// The number of the failing check, 1 to 12.
    pub fn check(&self) -> u8 {
        match self {
            Self::Bot => 1,
            Self::Untrusted => 2,
            Self::NotTrustedWith(_) | Self::NoOwner | Self::NotOwner => 3,
            Self::NoWriteAccess(_) => 4,
            Self::NotAwaiting(_) => 5,
            Self::NoPackage => 6,
            Self::Predates => 7,
            Self::Edited => 8,
            Self::AlreadyDecided => 9,
            Self::TargetNotActedOn(_) => 10,
            Self::NoBindingList | Self::BadBindingList(_) => 11,
            Self::Bytes(_) => 12,
        }
    }

    /// The reason as the evaluation report and the logs give it. The answer's sentence is the
    /// one `reason.md` writes for [`Refusal::named`].
    pub fn reason(&self) -> String {
        match self {
            Self::Bot => "the sender is a bot".to_owned(),
            Self::Untrusted => UNTRUSTED_ISSUE.to_owned(),
            Self::NotTrustedWith(action) => format!(
                "`tracker.actions.{}` does not trust the issue's owner",
                action.as_str()
            ),
            Self::NoOwner => "the issue has no owner who filed it or an ancestor".to_owned(),
            Self::NotOwner => "the sender is not the issue's owner".to_owned(),
            Self::NoWriteAccess(_) => "the sender has no write access to the repository".to_owned(),
            Self::NotAwaiting(state) => {
                format!("the issue is not awaiting approval (msw-state {state})")
            }
            Self::NoPackage => "the issue has no current approval package".to_owned(),
            Self::Predates => "it predates the current approval package".to_owned(),
            Self::Edited => "it was edited after it was posted".to_owned(),
            Self::AlreadyDecided => "the current approval package is already decided".to_owned(),
            Self::TargetNotActedOn(stage) => {
                let word = TARGETS
                    .into_iter()
                    .find(|(_, target)| target == stage)
                    .map_or_else(|| stage.name(), |(word, _)| word);
                format!(
                    "it names the target `{word}`, which the plane does not act on yet; \
                     nothing changed"
                )
            }
            Self::NoBindingList => "the approval package has no binding list of the artefacts \
                 it binds; a new package must list them"
                .to_owned(),
            Self::BadBindingList(error) => {
                format!("the approval package's binding list does not read: {error}")
            }
            Self::Bytes(reason) => reason.to_string(),
        }
    }

    /// The reason by its name, with the values its sentence names, as `reason.md` takes it.
    pub fn named(&self) -> Reason {
        match self {
            Self::Bot => Reason::new("Bot"),
            Self::Untrusted => Reason::new("Untrusted"),
            Self::NotTrustedWith(action) => {
                Reason::new("NotTrustedWith").with("action", action.as_str())
            }
            Self::NoOwner => Reason::new(NO_OWNER),
            Self::NotOwner => Reason::new("NotOwner"),
            Self::NoWriteAccess(_) => Reason::new("NoWriteAccess"),
            Self::NotAwaiting(state) => Reason::new("NotAwaiting").with("state", state.as_str()),
            Self::NoPackage => Reason::new("NoPackage"),
            Self::Predates => Reason::new("Predates"),
            Self::Edited => Reason::new("Edited"),
            Self::AlreadyDecided => Reason::new("AlreadyDecided"),
            Self::TargetNotActedOn(stage) => {
                let word = TARGETS
                    .into_iter()
                    .find(|(_, target)| target == stage)
                    .map_or_else(|| stage.name(), |(word, _)| word);
                Reason::new("TargetNotActedOn").with("target", word)
            }
            Self::NoBindingList => Reason::new("NoBindingList"),
            Self::BadBindingList(error) => {
                Reason::new("BadBindingList").with("error", error.to_string())
            }
            Self::Bytes(reason) => reason.named(),
        }
    }

    /// The answer to `command` that gives this reason, rendered by `messages`. The no-owner
    /// refusal carries its name in a stable line, since [`judge`] reads it back; no other refusal
    /// is read back.
    ///
    /// # Errors
    ///
    /// When the default template does not render.
    pub fn answer(&self, messages: &Messages, command: u64) -> Result<Rendered, RenderFault> {
        match self {
            Self::NoOwner => decision::named_refusal(messages, command, &self.named()),
            _ => decision::refusal(messages, command, &self.named()),
        }
    }
}

/// The name of [`Refusal::NoOwner`] in the stable line of its answer.
const NO_OWNER: &str = "NoOwner";

/// The reason of a no-owner refusal posted before refusals carried a stable line: a reader copy
/// of comments that exist, which a change to `reason.md` leaves alone.
const OLD_NO_OWNER_REASON: &str = "the issue has no owner who filed it or an ancestor";

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason())
    }
}

/// What the judge makes of one comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// An `approve` that passed every check.
    Approve {
        binding: Binding,
        /// The comment's other lines, as [`command::read`] gives them.
        note: String,
    },
    /// A `reject` that passed every check.
    Reject { binding: Binding, note: String },
    /// An `approve` or `reject` that failed a check.
    Refused(Refusal),
    /// A `help`: the package kind its answer lists the commands of, `None` when no approval
    /// is awaited.
    Help { context: Option<PackageKind> },
    /// A near miss, with the context as for [`Verdict::Help`].
    Hint {
        hint: Hint,
        context: Option<PackageKind>,
    },
}

/// One judged comment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judged {
    /// The comment's id, which an answer names.
    pub comment: u64,
    /// Its author.
    pub author: Login,
    pub verdict: Verdict,
}

/// A command needed the approver, but the caller passed [`Approver::NotRead`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("an approve or reject needs the issue's owner, which was not read")]
pub struct ApproverNotRead;

/// The value a set of `msw-state` options reads as: `none` for none, the one option, `plan
/// approved` for the labels pair `awaiting approval` and `plan approved`, and `None` for any
/// other set.
fn value_of(options: &BTreeSet<String>) -> Option<String> {
    let names: Vec<&str> = options.iter().map(String::as_str).collect();
    match names.as_slice() {
        [] => Some(NONE.to_owned()),
        [one] => Some((*one).to_owned()),
        [AWAITING_APPROVAL, PLAN_APPROVED] => Some(PLAN_APPROVED.to_owned()),
        _ => None,
    }
}

/// Whether `history`, replayed whole, reads as `state`: only then does check 5 trust it to place
/// a command.
pub fn placed(history: &[FieldChange], state: &str) -> bool {
    value_of(&options_after(history)).as_deref() == Some(state)
}

/// Check 5 for a command posted at `at`, RFC 3339.
fn awaiting_at(facts: &Facts<'_>, at: &str) -> Result<(), Refusal> {
    if facts.state == AWAITING_APPROVAL {
        return Ok(());
    }
    let Some(history) = facts.history.filter(|history| placed(history, facts.state)) else {
        return Err(Refusal::NotAwaiting(facts.state.to_owned()));
    };
    let before = value_of(&options_after(
        history.iter().filter(|change| change.at.as_str() < at),
    ));
    let through = value_of(&options_after(
        history.iter().filter(|change| change.at.as_str() <= at),
    ));
    let awaiting = |value: &Option<String>| value.as_deref() == Some(AWAITING_APPROVAL);
    if awaiting(&before) && awaiting(&through) {
        return Ok(());
    }
    // The value at the command's time: the one its second left, or, when that second moved the
    // issue into `awaiting approval`, the one before it.
    let value = if awaiting(&through) { before } else { through };
    Err(Refusal::NotAwaiting(
        value.unwrap_or_else(|| facts.state.to_owned()),
    ))
}

/// The order comments are taken in.
fn order(comment: &Comment) -> (&str, u64) {
    (comment.created_at.as_str(), comment.id)
}

/// Whether `login` is one of `self_logins`, compared ASCII case-insensitively.
fn is_own(login: &Login, self_logins: &[Login]) -> bool {
    self_logins
        .iter()
        .any(|own| own.0.eq_ignore_ascii_case(&login.0))
}

/// Whether `comment`'s author is a bot: flagged so, with a `[bot]` login, or one of the
/// plane's own logins.
fn by_bot(comment: &Comment, self_logins: &[Login]) -> bool {
    comment.author_is_bot || is_bot(&comment.author.0, None) || is_own(&comment.author, self_logins)
}

/// Whether `body` opens with a package or record marker, which the plane writes.
fn is_plane_record(body: &str) -> bool {
    command::package(body).is_some() || decision::read(body).is_some()
}

/// The comments in judging order.
fn sorted(comments: &[Comment]) -> Vec<&Comment> {
    let mut sorted: Vec<&Comment> = comments.iter().collect();
    sorted.sort_by(|a, b| order(a).cmp(&order(b)));
    sorted
}

/// The latest approval package among `comments`: the latest comment by one of `self_logins`
/// that [`command::package`] reads, current or not.
pub fn latest_package<'a>(comments: &'a [Comment], self_logins: &[Login]) -> Option<Package<'a>> {
    let mut latest: Option<Package<'a>> = None;
    for comment in comments {
        if !is_own(&comment.author, self_logins) {
            continue;
        }
        let Some(read) = command::package(&comment.body) else {
            continue;
        };
        if latest
            .as_ref()
            .is_some_and(|known| order(known.comment) > order(comment))
        {
            continue;
        }
        let (kind, sha256) = match read {
            PackageRead::Current { kind, sha256 } => (kind, Some(sha256)),
            PackageRead::NotCurrent(kind) => (kind, None),
        };
        latest = Some(Package {
            comment,
            kind,
            sha256,
            bindings: command::bindings(&comment.body),
        });
    }
    latest
}

/// Whether `body`, the plane's answer to command `id`, is its no-owner refusal: by its stable line
/// or, when it has none, by the text that refusal had before it carried one, with CRLF line ends
/// made LF and trailing white space not compared.
fn is_no_owner_refusal(body: &str, id: u64) -> bool {
    match decision::refusal_line(body) {
        Some(line) => line.reasons == [NO_OWNER],
        None => {
            body.replace("\r\n", "\n").trim_end()
                == decision::old_refusal(id, OLD_NO_OWNER_REASON).trim_end()
        }
    }
}

/// A command of `comments` still to answer.
struct Open<'a> {
    comment: &'a Comment,
    reading: Reading,
    /// Whether its author is a bot.
    bot: bool,
    /// Whether its only answers are the no-owner refusal, so it is judged again.
    again: bool,
}

/// The commands of `comments` that are still to answer, in judging order: those no own
/// comment answers, and those whose only answers are the no-owner refusal, judged again. A
/// no-owner-refused command not after the latest package stays answered: check 7 refuses it
/// against that package and any later one, so judging it again could never pass.
fn open_commands<'a>(comments: &'a [Comment], self_logins: &[Login]) -> Vec<Open<'a>> {
    let latest = latest_package(comments, self_logins).map(|package| order(package.comment));
    let sorted = sorted(comments);
    let mut answered = HashSet::new();
    let mut refused_no_owner = HashSet::new();
    for comment in sorted
        .iter()
        .filter(|comment| is_own(&comment.author, self_logins))
    {
        if let Some(id) = decision::answer_of(&comment.body) {
            if is_no_owner_refusal(&comment.body, id) {
                refused_no_owner.insert(id);
            } else {
                answered.insert(id);
            }
        }
    }
    sorted
        .into_iter()
        .filter(|comment| {
            let record = is_own(&comment.author, self_logins) && is_plane_record(&comment.body);
            let stale = refused_no_owner.contains(&comment.id)
                && latest.is_some_and(|latest| order(comment) <= latest);
            !record && !stale && !answered.contains(&comment.id)
        })
        .filter_map(|comment| {
            let reading = command::read(&comment.body)?;
            Some(Open {
                comment,
                reading,
                bot: by_bot(comment, self_logins),
                again: refused_no_owner.contains(&comment.id),
            })
        })
        .collect()
}

/// Whether any `approve` or `reject` by a person is still to answer: only then does
/// [`judge`] need the owner and role, so the caller reads them only then.
pub fn needs_approver(comments: &[Comment], self_logins: &[Login]) -> bool {
    open_commands(comments, self_logins)
        .iter()
        .any(|open| !open.bot && is_decision(&open.reading))
}

/// The distinct person authors, logins as given, of the `approve` and `reject` commands still
/// to answer, in judging order: whose roles [`Approver::Unowned`] needs.
pub fn deciders(comments: &[Comment], self_logins: &[Login]) -> Vec<Login> {
    let mut logins: Vec<Login> = Vec::new();
    for open in open_commands(comments, self_logins) {
        if !open.bot && is_decision(&open.reading) && !logins.contains(&open.comment.author) {
            logins.push(open.comment.author.clone());
        }
    }
    logins
}

/// Whether an `approve` or `reject` that could decide is still to answer and was posted before
/// `at`, the RFC 3339 strings compared: such a command, not a label set after it, decides the
/// package. Only a person's command can decide: the owner's, compared ASCII
/// case-insensitively, or, on an unowned issue, one by a person with write access; with no
/// owner, none can.
pub fn decision_before(
    comments: &[Comment],
    self_logins: &[Login],
    approver: &Approver<'_>,
    at: &str,
) -> bool {
    open_commands(comments, self_logins).iter().any(|open| {
        !open.bot
            && is_decision(&open.reading)
            && !is_targeted(&open.reading)
            && approver.could_decide(&open.comment.author)
            && open.comment.created_at.as_str() < at
    })
}

/// Whether `reading` is an `approve` or a `reject`.
fn is_decision(reading: &Reading) -> bool {
    matches!(
        reading,
        Reading::Command {
            command: Command::Approve | Command::Reject,
            ..
        }
    )
}

/// Whether `reading` is a command that names a target stage, which decides nothing yet.
fn is_targeted(reading: &Reading) -> bool {
    matches!(
        reading,
        Reading::Command {
            target: Some(_),
            ..
        }
    )
}

/// The action an approval of `kind` is.
fn action_of(kind: PackageKind) -> Action {
    match kind {
        PackageKind::Plan => Action::ApprovePlan,
        PackageKind::Design => Action::ApproveDesign,
        PackageKind::Decomposition => Action::ApproveDecomposition,
    }
}

/// Every command comment of the issue still to answer, judged in `(created_at, id)` order.
///
/// A help or near miss from a bot gives no outcome, and so does a command judged again after
/// the no-owner refusal that is refused again. Fails only when an `approve` or `reject` reaches
/// check 3 while the approver is [`Approver::NotRead`].
pub fn judge(facts: &Facts<'_>) -> Result<Vec<Judged>, ApproverNotRead> {
    let package = latest_package(facts.comments, facts.self_logins);
    let awaiting = facts.state == AWAITING_APPROVAL;
    let context = package
        .as_ref()
        .map(|package| package.kind)
        .filter(|_| awaiting);
    let current = package.as_ref().and_then(|package| {
        let binding = package.binding()?;
        Some((package.comment, binding))
    });
    let mut taken = decided(facts.comments, facts.self_logins).is_some();
    let mut judged = Vec::new();
    for Open {
        comment,
        reading,
        bot,
        again,
    } in open_commands(facts.comments, facts.self_logins)
    {
        let verdict = match reading {
            Reading::Hint(hint)
            | Reading::Partial {
                hint: Some(hint), ..
            } if !bot => Verdict::Hint { hint, context },
            Reading::Partial { .. } => continue,
            Reading::Command {
                command: Command::Help,
                ..
            } if !bot => Verdict::Help { context },
            Reading::Hint(_)
            | Reading::Command {
                command: Command::Help,
                ..
            } => continue,
            Reading::Command {
                command,
                target,
                note,
            } => {
                let passed = checks(
                    facts,
                    comment,
                    bot,
                    package.as_ref(),
                    current.as_ref(),
                    taken,
                )?;
                // Check 11, for an approve only: the package lists what it binds.
                let listed = package.as_ref().map_or(Ok(()), Package::list_check);
                match (passed, target.filter(|_| command == Command::Reject)) {
                    (Err(refusal), _) => Verdict::Refused(refusal),
                    // Check 10: a target is not acted on yet, so the reject decides nothing.
                    (Ok(_), Some(stage)) => Verdict::Refused(Refusal::TargetNotActedOn(stage)),
                    (Ok(binding), None) if command == Command::Reject => {
                        taken = true;
                        Verdict::Reject { binding, note }
                    }
                    (Ok(binding), None) => match listed {
                        Err(refusal) => Verdict::Refused(refusal),
                        Ok(()) => {
                            taken = true;
                            Verdict::Approve { binding, note }
                        }
                    },
                }
            }
        };
        // A command judged again already has its refusal; a second one stays silent.
        if again && matches!(verdict, Verdict::Refused(_)) {
            continue;
        }
        judged.push(Judged {
            comment: comment.id,
            author: comment.author.clone(),
            verdict,
        });
    }
    Ok(judged)
}

/// The kind and ruling of the latest decision record by one of `self_logins` that follows the
/// latest package, when that package is current; `None` when the package is not decided yet,
/// is not current, or there is none.
pub fn decided(comments: &[Comment], self_logins: &[Login]) -> Option<(PackageKind, Ruling)> {
    let package = latest_package(comments, self_logins)?;
    package.sha256.as_ref()?;
    comments
        .iter()
        .filter(|comment| {
            is_own(&comment.author, self_logins) && order(comment) > order(package.comment)
        })
        .filter_map(|comment| match decision::read(&comment.body) {
            Some(Marker::Decision { kind, ruling, .. }) => Some((comment, kind, ruling)),
            _ => None,
        })
        .max_by(|a, b| order(a.0).cmp(&order(b.0)))
        .map(|(_, kind, ruling)| (kind, ruling))
}

/// Whether the current package is decided by a plan approval record, with or without an answer
/// line: only then may `plan approved` stand.
pub fn plan_approved_recorded(comments: &[Comment], self_logins: &[Login]) -> bool {
    decided(comments, self_logins) == Some((PackageKind::Plan, Ruling::Approved))
}

/// Checks 1 to 4 for `author`, a bot when `bot`: the sender, the issue's trust, `action`'s row
/// and the owner rule, and the owner's role. With no action, the owner rule alone.
fn person_checks(
    facts: &Facts<'_>,
    author: &Login,
    bot: bool,
    action: Option<Action>,
) -> Result<Result<(), Refusal>, ApproverNotRead> {
    // Check 1.
    if bot {
        return Ok(Err(Refusal::Bot));
    }
    // Check 2.
    if !facts.trusted {
        return Ok(Err(Refusal::Untrusted));
    }
    // Checks 3 and 4: the action's row, then the owner rule.
    if let Some(action) = action
        && facts.actions.get(action).people != People::IssueOwner
    {
        return Ok(Err(Refusal::NotTrustedWith(action)));
    }
    match facts.approver {
        Approver::NotRead => Err(ApproverNotRead),
        Approver::NoOwner => Ok(Err(Refusal::NoOwner)),
        Approver::Owner { login, role } => Ok(refusal_of(issue_approver(
            author,
            bot,
            &IssueOwner::Person(login.clone()),
            role,
        ))),
        Approver::Unowned { roles } => Ok(refusal_of(issue_approver(
            author,
            bot,
            &IssueOwner::Unowned,
            role_in(roles, author),
        ))),
    }
}

/// The refusal for the approver rule's answer.
fn refusal_of(answer: Result<(), NotApprover>) -> Result<(), Refusal> {
    answer.map_err(|not| match not {
        NotApprover::Bot => Refusal::Bot,
        NotApprover::NotOwner => Refusal::NotOwner,
        NotApprover::NoWriteAccess(role) => Refusal::NoWriteAccess(role),
    })
}

/// The first of checks 1–4, 6, 7 and 11 the sender of a `plan approved` label fails, or, when it
/// passes them all, what the label binds.
///
/// Checks 1 to 4 read the `approve_plan` row whatever the latest package's kind. The sender is
/// a bot when the delivery says so, by a `[bot]` login, or as one of the plane's own logins.
/// Check 6 takes only a current plan package, and check 7 needs the sender's time strictly
/// after the package's, as RFC 3339 strings, so a label in the package's second fails closed.
pub fn judge_label(
    facts: &Facts<'_>,
    sender: &Sender,
) -> Result<Result<Binding, Refusal>, ApproverNotRead> {
    let bot =
        sender.is_bot || is_bot(&sender.login.0, None) || is_own(&sender.login, facts.self_logins);
    if let Err(refusal) = person_checks(facts, &sender.login, bot, Some(Action::ApprovePlan))? {
        return Ok(Err(refusal));
    }
    // Check 6.
    let Some((package, binding)) = latest_package(facts.comments, facts.self_logins)
        .filter(|package| package.kind == PackageKind::Plan)
        .and_then(|package| {
            let binding = package.binding()?;
            Some((package, binding))
        })
    else {
        return Ok(Err(Refusal::NoPackage));
    };
    // Check 7.
    if sender.at.as_str() <= package.comment.created_at.as_str() {
        return Ok(Err(Refusal::Predates));
    }
    // Check 11.
    if let Err(refusal) = package.list_check() {
        return Ok(Err(refusal));
    }
    Ok(Ok(binding))
}

/// The first of §6.3's checks `comment` fails, or, when it passes them all, what it binds.
fn checks(
    facts: &Facts<'_>,
    comment: &Comment,
    bot: bool,
    package: Option<&Package<'_>>,
    current: Option<&(&Comment, Binding)>,
    decided: bool,
) -> Result<Result<Binding, Refusal>, ApproverNotRead> {
    // Checks 1 to 4: the context's row, then the owner rule; with no package, the rule alone.
    let action = package.map(|package| action_of(package.kind));
    if let Err(refusal) = person_checks(facts, &comment.author, bot, action)? {
        return Ok(Err(refusal));
    }
    // Check 5, at the command's time.
    if let Err(refusal) = awaiting_at(facts, &comment.created_at) {
        return Ok(Err(refusal));
    }
    // Check 6.
    let Some((package, binding)) = current else {
        return Ok(Err(Refusal::NoPackage));
    };
    // Check 7.
    if order(comment) <= order(package) {
        return Ok(Err(Refusal::Predates));
    }
    // Check 8.
    if comment.updated_at != comment.created_at {
        return Ok(Err(Refusal::Edited));
    }
    // Check 9.
    if decided {
        return Ok(Err(Refusal::AlreadyDecided));
    }
    Ok(Ok(binding.clone()))
}
