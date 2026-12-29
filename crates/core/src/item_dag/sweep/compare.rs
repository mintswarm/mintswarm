//! Which issues of a sweep's batch need single-issue jobs: the batch's listed entries and
//! blockers against the DAG's rows, with the judgement `reconcile` makes of one issue.
//!
//! [`compare`] is pure, and only plans: `reconcile` stays the one writer of issue rows. Each
//! issue is chosen by the first [`Rule`] that holds for it, in the order the rules are declared,
//! and gets that rule's [`Jobs`].
//!
//! - **Closed issues** are judged by [`Rule::Changed`] alone, and get the `reconcile` alone: a
//!   swept evaluation of a closed issue writes nothing. A row closed with the entry's own
//!   `updated_at` is unchanged.
//! - **Trust** is judged by who set an issue's trusted labels, as the batch read them, by the
//!   project's [`TrustRule`] with the setters' roles read before the batch. An issue with no row
//!   that is not trusted gets nothing, whoever its owner is.
//! - **Unread setters.** The batch holds the setters of open issues only, as far back as its
//!   window reaches. When a trusted label's setter is not among them, an issue with a row keeps
//!   the row's answer, so a refused read never looks like a change. An open issue with no row gets
//!   nothing and is counted, and a closed one gets its `reconcile`, which reads the setter.
//! - **Open and trusted only.** [`Rule::Decides`] to [`Rule::Approval`] and [`Rule::Updated`]
//!   apply to trusted issues, since an evaluation skips every other one, and only in a project
//!   with `tracker.state`. Without it an issue gets the `reconcile` alone in place of the pair.
//! - **The value** is read as the approvals evaluation reads it: an unset one is `none`, and the
//!   labels pair `awaiting approval` and `plan approved` is `plan approved`. An unconfigured
//!   value and any other label conflict ask for nothing, since both evaluators only stop at them.
//! - **Unread blockers.** An issue's blockers are unread when the batch gives fewer of them than
//!   its entry counts, whatever the reason, unless its row stores the same blockers and the same
//!   shortfall: then `reconcile` saw no more either. An issue with unread blockers is compared
//!   with the blockers its row stores, so a refused read never looks like a change, and its
//!   blockers are judged by no other rule. Only a count that is not the row's is a change.
//! - **The bound.** When more than [`UNREAD_LIMIT`] issues match [`Rule::Unread`], it plans none
//!   of them and the [`Comparison`] says so.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_config::{
    AWAITING_APPROVAL, BLOCKED, DONE, Eligibility, IMPLEMENTING, PLAN_APPROVED, QUEUED,
    StateSettings, StatusMode,
};
use mintswarm_domain::field::{FieldRead, FieldSource, FieldValue, read_labels};
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::{ItemKey, ItemState, Observed, RowWrite, TrackedItem, diff};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Dependency, Issue, IssueType, LabelSetters, ParentIssue};
use mintswarm_github::{IssueBlockers, IssueDetails};

use crate::approvals::write::approvals_value;
use crate::executor::reconcile::{
    FieldValues, Judged, dependency_key, field_names, is_self, issue_state, judge, observe,
    parent_owner, utc_time,
};
use crate::state_sync::rule::{Cause, Facts, decide, open_blockers};
use crate::trust_permissions::{Roles, TrustRule};
use crate::watch::{AdmissionSettings, ProjectSenders};

/// How many issues with unread blockers a sweep plans pairs for; when there are more, it plans
/// none of them.
pub const UNREAD_LIMIT: usize = 10;

/// One issue as a listing gave it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedIssue {
    /// Its fields.
    pub issue: Issue,
    /// What its entry says beside them.
    pub details: IssueDetails,
}

/// What one sweep read of a project's tracker repository, and what it judges it with.
#[derive(Clone, Copy, Debug)]
pub struct Batch<'a> {
    /// The project.
    pub project: &'a ProjectId,
    /// The tracker repository, `owner/name` in ASCII lower case.
    pub repository: &'a str,
    /// The project's loaded settings.
    pub settings: &'a AdmissionSettings,
    /// Classes an issue's author, as `reconcile` classes it.
    pub senders: &'a ProjectSenders,
    /// The project's intake trust rule.
    pub rule: &'a TrustRule,
    /// The roles of the setters in `setters`, read before the batch.
    pub roles: &'a Roles,
    /// Whether the project plans `evaluate` jobs; without `tracker.state` it does not either.
    pub evaluates: bool,
    /// The listed issues, open and closed.
    pub listed: &'a BTreeMap<IssueNumber, ListedIssue>,
    /// Whether every listing that gives open issues answered, so an open row that is not listed
    /// has closed or lost its trust.
    pub complete: bool,
    /// The blockers read of the open issues.
    pub blockers: &'a IssueBlockers,
    /// Who set the trusted labels of the open issues, as far as they were read.
    pub setters: &'a BTreeMap<IssueNumber, LabelSetters>,
    /// The repository's full rows.
    pub rows: &'a BTreeMap<IssueNumber, TrackedItem>,
    /// The time [`Rule::Updated`] starts at, RFC 3339; with `None` it covers every issue.
    pub updated_since: Option<&'a str>,
}

/// Why an issue gets jobs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// It has no row, or its row or edges differ from the batch.
    Changed,
    /// A blocker in another repository has another state than its stored row. One in the tracker
    /// repository is left out: no blockers read refreshes its row, so it would match each time.
    BlockerState,
    /// State-sync's [`decide`] would write another value over the batch's facts.
    Decides,
    /// The status is not the one its `queued`, `blocked` or `done` value sets.
    Status,
    /// It is a Plan in `implementing` whose sub-issues are all completed.
    ChildrenDone,
    /// Its value waits for an approval, or is a `plan approved` whose effects may be unfinished.
    Approval,
    /// Its blockers are unread, and no rule above holds.
    Unread,
    /// Its row is open, and no complete listing of open issues gives it.
    Unlisted,
    /// It was updated since the last sweep's listing, and no rule above holds: another delivery
    /// may have brought the row up to date while a command's own was lost.
    Updated,
}

impl Rule {
    /// Every rule, in order.
    pub const ALL: [Self; 9] = [
        Self::Changed,
        Self::BlockerState,
        Self::Decides,
        Self::Status,
        Self::ChildrenDone,
        Self::Approval,
        Self::Unread,
        Self::Unlisted,
        Self::Updated,
    ];

    /// The rule's name in the sweep's log line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::BlockerState => "blocker_state",
            Self::Decides => "decides",
            Self::Status => "status",
            Self::ChildrenDone => "children_done",
            Self::Approval => "approval",
            Self::Unread => "unread",
            Self::Unlisted => "unlisted",
            Self::Updated => "updated",
        }
    }
}

/// The jobs an issue gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jobs {
    /// Its `reconcile` and the `evaluate` it blocks.
    Pair,
    /// Its `reconcile` alone.
    Reconcile,
    /// Its `evaluate` alone.
    Evaluate,
}

/// One issue that gets jobs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The issue.
    pub issue: IssueNumber,
    /// The first rule that holds for it.
    pub rule: Rule,
    /// What it gets.
    pub jobs: Jobs,
}

/// What [`compare`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comparison {
    /// The issues that get jobs, by number, each once.
    pub choices: Vec<Choice>,
    /// How many open issues have unread blockers, whichever rule chose them.
    pub unread: usize,
    /// How many open issues have no row and a trusted label whose setter is unread, so nothing
    /// was chosen for them.
    pub unread_setters: usize,
    /// Whether more than [`UNREAD_LIMIT`] issues match [`Rule::Unread`], so none was chosen by
    /// it.
    pub over_limit: bool,
}

/// The issues of `batch` that need jobs; see the module documentation.
pub fn compare(batch: &Batch<'_>) -> Comparison {
    let mut choices = BTreeMap::new();
    let mut unread = 0;
    let mut unread_setters = 0;
    let mut waiting = BTreeSet::new();
    for (number, listed) in batch.listed {
        let judged = batch.judge_entry(number, listed);
        if judged.unread {
            unread += 1;
        }
        if judged.unread_setter {
            unread_setters += 1;
        }
        if judged.rule == Some(Rule::Unread) {
            waiting.insert(number);
        }
        if let Some(rule) = judged.rule {
            choices.insert(number, (rule, batch.jobs_of(rule, listed)));
        }
    }
    let over_limit = waiting.len() > UNREAD_LIMIT;
    if over_limit {
        for number in waiting {
            let updated = batch
                .listed
                .get(number)
                .is_some_and(|listed| batch.updated(number, listed));
            if updated {
                choices.insert(number, (Rule::Updated, Jobs::Evaluate));
            } else {
                choices.remove(number);
            }
        }
    }
    if batch.complete {
        for (number, item) in batch.rows {
            if item.row.state.counts_open() && !batch.listed.contains_key(number) {
                choices.insert(number, (Rule::Unlisted, Jobs::Reconcile));
            }
        }
    }
    Comparison {
        choices: choices
            .into_iter()
            .map(|(number, (rule, jobs))| Choice {
                issue: number.clone(),
                rule,
                jobs,
            })
            .collect(),
        unread,
        unread_setters,
        over_limit,
    }
}

/// What the rules find of one entry.
struct EntryJudged {
    /// The first rule that holds; [`Rule::Unread`] before the bound is applied.
    rule: Option<Rule>,
    /// Whether its blockers are unread.
    unread: bool,
    /// Whether nothing was judged because a trusted label's setter is unread.
    unread_setter: bool,
}

/// The blockers an issue is compared with.
struct Blockers {
    list: Vec<Dependency>,
    /// Whether the batch's own list is not all of them, so `list` is the row's.
    unread: bool,
}

impl Batch<'_> {
    /// The key of `number` in the tracker repository.
    fn key(&self, number: &IssueNumber) -> ItemKey {
        ItemKey::new(self.project.clone(), self.repository, number.clone())
    }

    /// `tracker.state`, when the project evaluates.
    fn state(&self) -> Option<&StateSettings> {
        self.settings.state.as_ref().filter(|_| self.evaluates)
    }

    fn jobs_of(&self, rule: Rule, listed: &ListedIssue) -> Jobs {
        match rule {
            Rule::Unlisted => Jobs::Reconcile,
            Rule::Updated => Jobs::Evaluate,
            _ if self.state().is_none() || !is_open(&listed.issue) => Jobs::Reconcile,
            _ => Jobs::Pair,
        }
    }

    /// The first rule that holds for the listed issue `number`.
    fn judge_entry(&self, number: &IssueNumber, listed: &ListedIssue) -> EntryJudged {
        let row = self.rows.get(number);
        let found = |rule, unread| EntryJudged {
            rule,
            unread,
            unread_setter: false,
        };
        let Some(trusted) = self.trusted(number, listed) else {
            // Only an open issue has its labels' setters in the batch: `reconcile` reads a
            // closed one's.
            return if is_open(&listed.issue) {
                EntryJudged {
                    rule: None,
                    unread: false,
                    unread_setter: true,
                }
            } else {
                found(Some(Rule::Changed), false)
            };
        };
        if row.is_none() && !trusted {
            return found(None, false);
        }
        let Some(judged) = self.judged(listed, row, trusted) else {
            // Whose issue it is cannot be told without its parent: `reconcile` reads it.
            return found(Some(Rule::Changed), false);
        };
        if !is_open(&listed.issue) {
            return found(
                (!closed_alike(&listed.issue, row)).then_some(Rule::Changed),
                false,
            );
        }
        let total = listed.issue.blocked_by;
        let blockers = self.blockers(number, total, row);
        let unread = blockers.unread;
        if self.differs(number, listed, row, judged, &blockers) {
            return found(Some(Rule::Changed), unread);
        }
        if !unread && row.is_some_and(|row| self.foreign_state_moved(row, &blockers.list)) {
            return found(Some(Rule::BlockerState), unread);
        }
        let asked = self.state().filter(|_| trusted).and_then(|state| {
            let value = value_of(state, listed)?;
            let open = (!unread).then(|| open_blockers(&blockers.list, total));
            self.asks(state, &value, listed, row, open)
        });
        if asked.is_some() {
            return found(asked, unread);
        }
        if unread {
            return found(Some(Rule::Unread), unread);
        }
        found(
            self.updated(number, listed).then_some(Rule::Updated),
            unread,
        )
    }

    /// Whether the listed issue `number` passes intake trust. With a trusted label whose setter
    /// is unread, and no other that makes it trusted, the answer is its row's, and `None` when it
    /// has no row.
    fn trusted(&self, number: &IssueNumber, listed: &ListedIssue) -> Option<bool> {
        match eligibility(self.rule, self.roles, &listed.issue, self.setters) {
            Eligibility::Trusted => Some(true),
            Eligibility::Untrusted => Some(false),
            // A row of no work kind is never admissible, so it does not tell; every row an
            // issue keeps without being admitted came from a trusted read.
            Eligibility::Unread => self.rows.get(number).map(|item| {
                let work = item.row.kind.and_then(|kind| kind.work());
                item.row.admissible || work.is_none()
            }),
        }
    }

    /// `reconcile`'s judgement of `listed`, whose row is `row` and whose intake trust answer is
    /// `trusted`. The author of a parent with no full row comes from the parent's own entry;
    /// without one, the row's owner stands while the parent is the row's, and otherwise nothing
    /// can be judged: `None`.
    fn judged(
        &self,
        listed: &ListedIssue,
        row: Option<&TrackedItem>,
        trusted: bool,
    ) -> Option<Judged> {
        let issue = &listed.issue;
        let parent = listed.details.parent.as_ref();
        let parent_row = parent.and_then(|number| self.rows.get(number));
        let entry = parent.and_then(|number| self.listed.get(number));
        let by_plane = is_self(
            self.senders,
            self.repository,
            &issue.author,
            issue.author_is_bot,
        );
        let kept = if let (true, Some(number), None, None) = (by_plane, parent, parent_row, entry) {
            let row = row.filter(|row| row.parent.as_ref() == Some(&self.key(number)))?;
            Some(row.row.provenance.as_ref()?.owner.clone())
        } else {
            None
        };
        let author = entry.map(|entry| ParentIssue {
            number: entry.issue.number.clone(),
            author: Some(entry.issue.author.clone()),
            author_is_bot: entry.issue.author_is_bot,
        });
        Some(judge(
            self.senders,
            self.repository,
            issue,
            trusted,
            || {
                kept.unwrap_or_else(|| {
                    parent_owner(self.senders, self.repository, author.as_ref(), parent_row)
                })
            },
            row,
        ))
    }

    /// The blockers the open issue `number` is compared with, of the `total` its entry counts.
    fn blockers(&self, number: &IssueNumber, total: u64, row: Option<&TrackedItem>) -> Blockers {
        let read = self.blockers.get(number).cloned().unwrap_or_default();
        let shortfall = total.saturating_sub(count(read.len()));
        let same = |row: &TrackedItem| {
            let stored: BTreeSet<&ItemKey> = row.blockers.iter().map(|known| &known.key).collect();
            let read: BTreeSet<ItemKey> = read
                .iter()
                .map(|blocker| dependency_key(self.project, blocker))
                .collect();
            row.row.unread_blockers == shortfall && read.iter().eq(stored)
        };
        if shortfall == 0 || row.is_some_and(same) {
            return Blockers {
                list: read,
                unread: false,
            };
        }
        let stored = row.into_iter().flat_map(|row| &row.blockers);
        Blockers {
            list: stored
                .map(|known| Dependency {
                    repository: known.key.repository().to_owned(),
                    number: known.key.issue().clone(),
                    open: known.state.counts_open(),
                })
                .collect(),
            unread: true,
        }
    }

    /// Whether a `reconcile` of the open `listed` would change its row or edges. Unread blockers
    /// differ only by their count.
    fn differs(
        &self,
        number: &IssueNumber,
        listed: &ListedIssue,
        row: Option<&TrackedItem>,
        judged: Judged,
        blockers: &Blockers,
    ) -> bool {
        let fields = FieldValues::Read(
            field_names(self.settings)
                .iter()
                .map(|name| listed.details.fields.get(name).cloned())
                .collect(),
        );
        let mut observed = observe(
            &self.key(number),
            self.settings,
            &listed.issue,
            blockers.list.clone(),
            listed
                .details
                .parent
                .as_ref()
                .map(|parent| self.key(parent)),
            Some(&fields),
            judged,
            row,
        );
        if let Some(row) = row.filter(|_| blockers.unread) {
            let stored = row.row.unread_blockers;
            if listed.issue.blocked_by != count(row.blockers.len()).saturating_add(stored) {
                return true;
            }
            observed.unread_blockers = stored;
        }
        let change = diff(row, &Observed::Issue(observed), false);
        change.row != RowWrite::Unchanged || change.edges.is_some()
    }

    /// Whether one of `blockers` in another repository has another state than `row` stores.
    fn foreign_state_moved(&self, row: &TrackedItem, blockers: &[Dependency]) -> bool {
        blockers.iter().any(|blocker| {
            let key = dependency_key(self.project, blocker);
            key.repository() != self.repository
                && row.blockers.iter().any(|known| {
                    known.key == key && known.state != ItemState::from_open(blocker.open)
                })
        })
    }

    /// The first rule that holds for the value `value` of an open, trusted issue with `open`
    /// open blockers, `None` when they are unread.
    fn asks(
        &self,
        state: &StateSettings,
        value: &str,
        listed: &ListedIssue,
        row: Option<&TrackedItem>,
        open: Option<u64>,
    ) -> Option<Rule> {
        let writes = open.is_some_and(|open_blockers| {
            let facts = Facts {
                closed: false,
                open_blockers,
                current: value,
                children: None,
            };
            decide(facts, &Cause::Sweep).next.is_some()
        });
        if writes {
            return Some(Rule::Decides);
        }
        let status = state
            .option(value)
            .filter(|_| state.status == StatusMode::IssueStatus)
            .filter(|_| [QUEUED, BLOCKED, DONE].contains(&value))
            .and_then(|option| option.status.as_ref());
        if status.is_some() && status != listed.details.status.as_ref() {
            return Some(Rule::Status);
        }
        if value == IMPLEMENTING
            && listed.issue.issue_type == Some(IssueType::Plan)
            && self.children_done(listed, row)
        {
            return Some(Rule::ChildrenDone);
        }
        [AWAITING_APPROVAL, PLAN_APPROVED]
            .contains(&value)
            .then_some(Rule::Approval)
    }

    /// Whether the issue has sub-issues and all of them are completed, by its entry's counts or
    /// by the closed children the DAG holds.
    fn children_done(&self, listed: &ListedIssue, row: Option<&TrackedItem>) -> bool {
        let total = listed.issue.sub_issues;
        let closed = row
            .into_iter()
            .flat_map(|row| &row.children)
            .filter(|child| child.repository() == self.repository)
            .filter_map(|child| self.rows.get(child.issue()))
            .filter(|child| !child.row.state.counts_open())
            .count();
        total > 0 && (listed.details.sub_issues_completed >= total || count(closed) >= total)
    }

    /// Whether [`Rule::Updated`] holds for `listed`: an open, trusted issue with a configured
    /// value, updated at or after the rule's time. A time that cannot be read counts as after.
    fn updated(&self, number: &IssueNumber, listed: &ListedIssue) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let time = |text: Option<&str>| text.and_then(parse_utc_seconds);
        is_open(&listed.issue)
            && self.trusted(number, listed) == Some(true)
            && value_of(state, listed).is_some()
            && time(self.updated_since)
                .zip(time(listed.issue.updated_at.as_deref()))
                .is_none_or(|(since, updated)| updated >= since)
    }
}

/// Whether `issue` passes the intake trust `rule`, by the setters the batch read and their
/// roles `roles`.
pub(super) fn eligibility(
    rule: &TrustRule,
    roles: &Roles,
    issue: &Issue,
    setters: &BTreeMap<IssueNumber, LabelSetters>,
) -> Eligibility {
    let none = LabelSetters::default();
    let setters = setters.get(&issue.number).unwrap_or(&none);
    rule.judge(&issue.labels, setters, roles).eligibility
}

pub(super) fn is_open(issue: &Issue) -> bool {
    issue_state(issue) == ItemState::Open
}

fn count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

/// Whether `row` is closed with the closed `issue`'s own `updated_at`.
fn closed_alike(issue: &Issue, row: Option<&TrackedItem>) -> bool {
    row.is_some_and(|row| {
        let stored = row
            .row
            .tracker
            .as_ref()
            .and_then(|stored| stored.updated_at);
        row.row.state == ItemState::Closed
            && stored.is_some()
            && stored == issue.updated_at.as_deref().and_then(utc_time)
    })
}

/// The `msw-state` value of `listed`; `None` for one no evaluation acts on.
fn value_of(state: &StateSettings, listed: &ListedIssue) -> Option<String> {
    let read = match &state.source {
        FieldSource::Labels { label } => {
            let labels: Vec<&str> = listed.issue.labels.iter().map(String::as_str).collect();
            read_labels(label, &labels)
        }
        FieldSource::Field { name } => match listed.details.fields.get(name) {
            None => FieldRead::Unset,
            Some(value) => FieldRead::Value(FieldValue {
                field_id: None,
                option_id: None,
                name: value.clone(),
            }),
        },
    };
    approvals_value(Ok(read), state)
        .ok()
        .map(|(value, _)| value)
}
