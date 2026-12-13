//! What the plane stores about priority (#322, design §7 of #298) and how each work-item job's
//! level is resolved from its reads (#323, design §5, §6.4 and §6.5): the `priority_changed`
//! event the job log keeps when a job's effective level changes, the effective level's encoding
//! in `jobs.priority`, and the pure rules of a priority read pass.
//!
//! - **Own level.** [`own_from_reading`] maps one [`FieldReading`] of an issue's priority field,
//!   or no role, to the job's own level, its [`PrioritySource`] and the value to store. A
//!   sub-issue with no value of its own takes its parent's own level ([`Recompute`]'s parent
//!   rule), and only a parent level that was set or inherited counts, never a default.
//! - **Re-resolution.** [`Previous::changed`] is the one rule for whether the role's mapping
//!   changed since the last pass; when it did, every stored [`FieldRead`] is re-resolved with
//!   [`own_level`] ([`reresolve`]), with no tracker request, and [`due_on_change`] names the
//!   rows a stored value cannot re-resolve, which the same pass reads again.
//! - **Effective level.** [`effective_levels`] raises each item's level to the highest level of
//!   the open jobs of the same project it blocks, to a fixpoint; a cycle takes its highest level
//!   in every member, and `priority_from` names the issue the level came from, the lowest
//!   number winning a tie.
//!
//! [`recompute`] ties them together over the stored rows of one project; [`PgPriority`] runs it
//! in one locked transaction of the job queue and writes the columns and the events.
//!
//! Each project's stride schedule is kept by the store, through
//! [`load_share`](crate::store::Transaction::load_share) and
//! [`save_share`](crate::store::Transaction::save_share).

mod postgres;
mod sql;

use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use mintswarm_domain::field::{FieldMap, FieldRead};
use mintswarm_domain::ids::{IssueNumber, ProjectId, WorkItemId};
use mintswarm_domain::priority::{Priority, PrioritySource, own_level};
use serde_json::{Value, json};

use crate::field_maps::FieldReading;
use crate::job_log::{NewEvent, Source};

pub use postgres::{Applied, PgPriority, PgPriorityError, Snapshot};

/// The job log kind of the event a change of a job's effective level gives.
pub const PRIORITY_CHANGED: &str = "priority_changed";

/// Why a `priority_changed` body cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum PriorityChangedError {
    /// The body is not a JSON object with a job, a from, a to and a source, each a known value.
    #[error("the body is not a priority_changed event")]
    Body,
}

/// A change of a job's effective level, as the job log keeps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PriorityChanged {
    /// The job queue's job (`jobs.id`).
    pub job: i64,
    /// The level before, or `None` when the job had none.
    pub from: Option<Priority>,
    /// The level after.
    pub to: Priority,
    /// Where the new level came from.
    pub source: PrioritySource,
}

impl PriorityChanged {
    /// The event's body: JSON `{"job", "from", "to", "source"}`, with the levels and the source
    /// by name and `from` null when the job had no level.
    pub fn body(&self) -> Vec<u8> {
        json!({
            "job": self.job,
            "from": self.from.map(Priority::as_str),
            "to": self.to.as_str(),
            "source": self.source.as_str(),
        })
        .to_string()
        .into_bytes()
    }

    /// A body read back. An unknown level or source name is refused.
    pub fn parse(body: &[u8]) -> Result<Self, PriorityChangedError> {
        let value: Value = serde_json::from_slice(body).map_err(|_| PriorityChangedError::Body)?;
        let job = value
            .get("job")
            .and_then(Value::as_i64)
            .ok_or(PriorityChangedError::Body)?;
        let from = match value.get("from") {
            Some(Value::Null) => None,
            Some(Value::String(name)) => Some(level(name)?),
            _ => return Err(PriorityChangedError::Body),
        };
        let to = value
            .get("to")
            .and_then(Value::as_str)
            .ok_or(PriorityChangedError::Body)
            .and_then(level)?;
        let source = value
            .get("source")
            .and_then(Value::as_str)
            .and_then(|name| {
                PrioritySource::ALL
                    .iter()
                    .copied()
                    .find(|source| source.as_str() == name)
            })
            .ok_or(PriorityChangedError::Body)?;
        Ok(Self {
            job,
            from,
            to,
            source,
        })
    }

    /// The plane's job log event of this change, for the job's project and issue, at `at`.
    pub fn event(&self, project_id: ProjectId, issue: IssueNumber, at: SystemTime) -> NewEvent {
        NewEvent {
            job_id: Some(self.job),
            project_id: Some(project_id),
            issue: Some(issue),
            attempt: None,
            lease_epoch: None,
            source: Source::Plane { runner: None },
            at: Some(at),
            kind: PRIORITY_CHANGED.to_owned(),
            body: self.body(),
            runner_job: None,
        }
    }
}

/// The level named `name`.
fn level(name: &str) -> Result<Priority, PriorityChangedError> {
    Priority::ALL
        .iter()
        .copied()
        .find(|level| level.as_str() == name)
        .ok_or(PriorityChangedError::Body)
}

/// A work-item job's effective level as `jobs.priority` holds it: low 0, medium 1, high 2 and
/// urgent 3, so the queue's `priority DESC` order takes the more urgent first.
pub fn effective_rank(level: Priority) -> i32 {
    match level {
        Priority::Low => 0,
        Priority::Medium => 1,
        Priority::High => 2,
        Priority::Urgent => 3,
    }
}

/// The level `jobs.priority` holds as `rank`, `None` outside low 0 to urgent 3.
pub fn level_of_rank(rank: i32) -> Option<Priority> {
    Priority::ALL
        .iter()
        .copied()
        .find(|level| effective_rank(*level) == rank)
}

/// Whether the role's mapping changed since the pass before: the one rule a pass's change
/// check and its re-resolution both use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Previous {
    /// A pass that makes no change check, such as an admission read: never changed.
    Skip,
    /// The sha256 of the mapping the previous `priority_read` run carried, `None` when it
    /// carried none, which counts as changed.
    Carried(Option<String>),
}

impl Previous {
    /// Whether the mapping with `sha256` differs from the one before.
    pub fn changed(&self, sha256: &str) -> bool {
        match self {
            Self::Skip => false,
            Self::Carried(None) => true,
            Self::Carried(Some(previous)) => previous != sha256,
        }
    }
}

/// One open work-item job of a project, with its priority columns as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredJob {
    /// The job (`jobs.id`).
    pub job: i64,
    /// Its work item.
    pub item: WorkItemId,
    /// The work item's tracker number.
    pub issue: IssueNumber,
    /// `jobs.priority`, the effective level's rank once the job was read.
    pub priority: i32,
    /// `priority_own`.
    pub own: Option<Priority>,
    /// `priority_source`.
    pub source: Option<PrioritySource>,
    /// `priority_value`: the [`FieldRead`] the tracker answered, `None` when no read gave one.
    pub value: Option<FieldRead>,
    /// `priority_from`.
    pub from: Option<IssueNumber>,
    /// `priority_read_at`: the clock of the reading the columns came from.
    pub read_at: Option<SystemTime>,
}

/// The edges of the work-item DAG between rows of the project's own repository, by number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Links {
    /// Each row's parent.
    pub parent: BTreeMap<IssueNumber, IssueNumber>,
    /// The `blocked_by` edges, as (blocked, blocker).
    pub blocked_by: BTreeSet<(IssueNumber, IssueNumber)>,
}

/// What one read of an issue's priority gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemReading {
    /// The project has no `priority` role, or its source is `off`: nothing was read.
    Off,
    /// The role's reading, and the [`FieldRead`] the tracker answered when the read succeeded.
    Field {
        /// What the field maps give the consumer.
        reading: FieldReading<Priority>,
        /// The tracker's answer, `None` when the read returned an error or was not made.
        read: Option<FieldRead>,
    },
}

/// One reading of an issue, with the database clock taken just before its request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reading {
    /// The clock; a stored row takes the reading only when this is newer than its
    /// `priority_read_at`.
    pub at: SystemTime,
    /// What the read gave.
    pub reading: ItemReading,
}

/// A parent with no open job, as read for the parent rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentReading {
    /// The parent holds a mapped option: its level counts.
    Level(Priority),
    /// The parent holds no value: the rule goes on to its own parent.
    Unset,
    /// Anything else: no parent level.
    Other,
}

impl ParentReading {
    /// The parent reading `reading` gives.
    pub fn of(reading: &FieldReading<Priority>) -> Self {
        match reading {
            FieldReading::Mapped(option) => Self::Level(option.reads_as),
            FieldReading::Unset => Self::Unset,
            _ => Self::Other,
        }
    }
}

/// A job's own level, as one reading or re-resolution gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
    /// The level.
    pub level: Priority,
    /// Where it came from.
    pub source: PrioritySource,
    /// The value to store in `priority_value`.
    pub value: Option<FieldRead>,
    /// The parent it was inherited from, with source `parent` only.
    pub parent: Option<IssueNumber>,
}

/// Whether `reading` needs the parent rule's level.
fn needs_parent(reading: &ItemReading) -> bool {
    matches!(
        reading,
        ItemReading::Field {
            reading: FieldReading::Unset | FieldReading::Unresolved { last_good: None },
            ..
        }
    )
}

/// The own level one reading gives, `default` being the role's default, and `parent` the
/// parent rule's parent and level; `None` when the reading writes nothing.
///
/// | Reading | Own level | Source | Stored value |
/// | --- | --- | --- | --- |
/// | no role, or `source: off` | medium | `off` | none |
/// | `Mapped` | `reads_as` | `tracker` | the read |
/// | `Unset`, or `Unresolved` with no last level, with a parent level | the parent's | `parent` | the read, none for `Unresolved` |
/// | `Unset` with no parent level | the default | `unset` | the read |
/// | `Unresolved` with no last level and no parent level | medium | `unset` | none |
/// | `Fallback` with a finding | the default | `default` | the read when it succeeded |
/// | `Fallback` without a finding | the default | `unreadable` | none |
/// | `LastGood`, or `Unresolved` with a last level | nothing is written | | |
pub fn own_from_reading(
    reading: &ItemReading,
    default: Priority,
    parent: Option<(IssueNumber, Priority)>,
) -> Option<Own> {
    let (reading, read) = match reading {
        ItemReading::Off => {
            return Some(Own {
                level: Priority::Medium,
                source: PrioritySource::Off,
                value: None,
                parent: None,
            });
        }
        ItemReading::Field { reading, read } => (reading, read),
    };
    let inherit = |value: Option<FieldRead>, otherwise: Priority| match parent.clone() {
        Some((number, level)) => Own {
            level,
            source: PrioritySource::Parent,
            value,
            parent: Some(number),
        },
        None => Own {
            level: otherwise,
            source: PrioritySource::Unset,
            value,
            parent: None,
        },
    };
    match reading {
        FieldReading::Mapped(option) => Some(Own {
            level: option.reads_as,
            source: PrioritySource::Tracker,
            value: read.clone(),
            parent: None,
        }),
        FieldReading::Unset => Some(inherit(read.clone(), default)),
        FieldReading::Unresolved { last_good: None } => Some(inherit(None, Priority::Medium)),
        FieldReading::Fallback {
            value,
            finding: Some(_),
            ..
        } => Some(Own {
            level: *value,
            source: PrioritySource::Default,
            value: read.clone(),
            parent: None,
        }),
        FieldReading::Fallback {
            value,
            finding: None,
            ..
        } => Some(Own {
            level: *value,
            source: PrioritySource::Unreadable,
            value: None,
            parent: None,
        }),
        FieldReading::LastGood { .. } | FieldReading::Unresolved { last_good: Some(_) } => None,
    }
}

/// The own level the stored `value` gives under `map`, with `parent` the parent rule's parent
/// and level: [`own_level`], with no tracker request.
pub fn reresolve(
    map: &FieldMap<Priority>,
    value: &FieldRead,
    parent: Option<(IssueNumber, Priority)>,
) -> Own {
    let (level, source) = own_level(map, value, parent.as_ref().map(|(_, level)| *level));
    Own {
        level,
        source,
        value: Some(value.clone()),
        parent: if source == PrioritySource::Parent {
            parent.map(|(number, _)| number)
        } else {
            None
        },
    }
}

/// The issues a changed mapping cannot re-resolve from their stored values, which the pass
/// reads again: a row with no stored value, a row whose stored value is a labels conflict (a
/// fresh read under the new mapping may give one mapped value), and a parent-sourced row whose
/// parent has no stored level.
pub fn due_on_change(jobs: &[StoredJob], links: &Links) -> BTreeSet<IssueNumber> {
    let stored: BTreeSet<&IssueNumber> = jobs
        .iter()
        .filter(|job| job.own.is_some())
        .map(|job| &job.issue)
        .collect();
    jobs.iter()
        .filter(|job| match &job.value {
            None | Some(FieldRead::Conflict(_)) => true,
            Some(_) => {
                job.source == Some(PrioritySource::Parent)
                    && links
                        .parent
                        .get(&job.issue)
                        .is_none_or(|parent| !stored.contains(parent))
            }
        })
        .map(|job| job.issue.clone())
        .collect()
}

/// A level and the issue it came from, ordered so that the greater is the higher level, and
/// at one level the lower issue number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The level.
    pub level: Priority,
    /// The issue whose own level it is.
    pub issue: IssueNumber,
}

impl Origin {
    /// Whether `self` wins over `other`.
    fn beats(&self, other: &Self) -> bool {
        self.level > other.level || (self.level == other.level && self.issue < other.issue)
    }
}

/// The highest level among the items each item blocks, directly or through others, with the
/// issue it came from, from each item's own level in `own`. Only edges whose ends both hold an
/// own level count. Levels rise until nothing changes, so a cycle takes its highest level in
/// every member; an item that blocks nothing is absent.
pub fn effective_levels(
    own: &BTreeMap<IssueNumber, Priority>,
    blocked_by: &BTreeSet<(IssueNumber, IssueNumber)>,
) -> BTreeMap<IssueNumber, Origin> {
    let edges: Vec<&(IssueNumber, IssueNumber)> = blocked_by
        .iter()
        .filter(|(blocked, blocker)| own.contains_key(blocked) && own.contains_key(blocker))
        .collect();
    let mut best: BTreeMap<&IssueNumber, Origin> = own
        .iter()
        .map(|(issue, level)| {
            (
                issue,
                Origin {
                    level: *level,
                    issue: issue.clone(),
                },
            )
        })
        .collect();
    loop {
        let mut changed = false;
        for (blocked, blocker) in &edges {
            let candidate = best[blocked].clone();
            if candidate.beats(&best[blocker]) {
                best.insert(blocker, candidate);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut raised: BTreeMap<IssueNumber, Origin> = BTreeMap::new();
    for (blocked, blocker) in edges {
        let candidate = &best[blocked];
        if raised.get(blocker).is_none_or(|held| candidate.beats(held)) {
            raised.insert(blocker.clone(), candidate.clone());
        }
    }
    raised
}

/// What a pass gives [`recompute`] beside the stored rows.
#[derive(Clone, Debug)]
pub struct Pass<'a> {
    /// The role's map, `None` when the role is absent or off or did not resolve.
    pub map: Option<&'a FieldMap<Priority>>,
    /// Whether the stored values are re-resolved under `map`: the mapping changed.
    pub reresolve: bool,
    /// The readings of the pass, by issue.
    pub readings: &'a BTreeMap<IssueNumber, Reading>,
    /// The readings of parents with no open job, for the parent rule.
    pub parents: &'a BTreeMap<IssueNumber, ParentReading>,
}

/// One job's priority columns after a pass, for a job whose columns change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    /// The job.
    pub job: i64,
    /// Its tracker number.
    pub issue: IssueNumber,
    /// `priority_own`.
    pub own: Priority,
    /// `priority_source`.
    pub source: PrioritySource,
    /// `priority_value`.
    pub value: Option<FieldRead>,
    /// `priority_from`.
    pub from: Option<IssueNumber>,
    /// `priority_read_at`.
    pub read_at: SystemTime,
    /// `jobs.priority`, the effective level's rank.
    pub priority: i32,
    /// The `priority_changed` event the update gives: when the job had no own level or its
    /// effective level changed.
    pub changed: Option<PriorityChanged>,
}

/// A job's own level as the pass leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    own: Option<Priority>,
    source: Option<PrioritySource>,
    value: Option<FieldRead>,
    parent: Option<IssueNumber>,
    read_at: Option<SystemTime>,
}

impl State {
    /// The state of `job` as stored. A parent-sourced row names its parent in `priority_from`
    /// unless its level was raised; a raised one takes the parent from `links`.
    fn stored(job: &StoredJob, links: &Links) -> Self {
        let raised = job
            .own
            .is_some_and(|own| job.priority > effective_rank(own));
        let parent = match job.source {
            Some(PrioritySource::Parent) if raised => links
                .parent
                .get(&job.issue)
                .cloned()
                .or_else(|| job.from.clone()),
            Some(PrioritySource::Parent) => job.from.clone(),
            _ => None,
        };
        Self {
            own: job.own,
            source: job.source,
            value: job.value.clone(),
            parent,
            read_at: job.read_at,
        }
    }

    /// The state `own` gives, read at `read_at`.
    fn of(own: Own, read_at: Option<SystemTime>) -> Self {
        Self {
            own: Some(own.level),
            source: Some(own.source),
            value: own.value,
            parent: own.parent,
            read_at,
        }
    }
}

/// Whether `job` already holds what an off reading gives, `medium` with source `off` and no
/// value, so the reading keeps its stored row, read time included, and writes nothing.
fn is_off(job: &StoredJob) -> bool {
    job.own == Some(Priority::Medium)
        && job.source == Some(PrioritySource::Off)
        && job.value.is_none()
}

/// The recompute of one project's rows: each job's own level, memoised, and the parent rule.
struct Recompute<'a> {
    jobs: &'a [StoredJob],
    links: &'a Links,
    pass: &'a Pass<'a>,
    by_issue: BTreeMap<&'a IssueNumber, Vec<usize>>,
    states: Vec<Option<State>>,
    parent_levels: BTreeMap<IssueNumber, Option<(IssueNumber, Priority)>>,
    visiting: BTreeSet<IssueNumber>,
}

impl<'a> Recompute<'a> {
    fn new(jobs: &'a [StoredJob], links: &'a Links, pass: &'a Pass<'a>) -> Self {
        let mut by_issue: BTreeMap<&IssueNumber, Vec<usize>> = BTreeMap::new();
        for (index, job) in jobs.iter().enumerate() {
            by_issue.entry(&job.issue).or_default().push(index);
        }
        Self {
            jobs,
            links,
            pass,
            by_issue,
            states: vec![None; jobs.len()],
            parent_levels: BTreeMap::new(),
            visiting: BTreeSet::new(),
        }
    }

    /// The own level of job `index` after the pass: its reading when that is newer than its
    /// stored read and, for an off reading, the job is not off already, else its stored value re-resolved when the mapping changed, else as stored.
    fn state(&mut self, index: usize) -> State {
        if let Some(state) = &self.states[index] {
            return state.clone();
        }
        let job = &self.jobs[index];
        let pass = self.pass;
        let reading = pass
            .readings
            .get(&job.issue)
            .filter(|reading| job.read_at.is_none_or(|at| reading.at > at))
            .filter(|reading| !(reading.reading == ItemReading::Off && is_off(job)));
        let default = pass.map.map_or(Priority::Medium, FieldMap::default);
        let state = if let Some(reading) = reading {
            let parent = if needs_parent(&reading.reading) {
                self.parent_level(&job.issue)
            } else {
                None
            };
            match own_from_reading(&reading.reading, default, parent) {
                Some(own) => State::of(own, Some(reading.at)),
                None => State::stored(job, self.links),
            }
        } else if let (true, Some(map), Some(value)) = (pass.reresolve, pass.map, &job.value)
            && job.source != Some(PrioritySource::Off)
        {
            let parent = if *value == FieldRead::Unset {
                self.parent_level(&job.issue)
            } else {
                None
            };
            State::of(reresolve(map, value, parent), job.read_at)
        } else {
            State::stored(job, self.links)
        };
        self.states[index] = Some(state.clone());
        state
    }

    /// The parent rule for `issue`: its parent in the project's repository, and that parent's
    /// level when it was set or inherited. A parent with open jobs gives the highest own level
    /// among them whose source is `tracker` or `parent`; one with none gives its reading's
    /// mapped level, and an unset reading goes on to its own parent. A parent elsewhere, or a
    /// chain that comes back to an issue it passed, gives none.
    fn parent_level(&mut self, issue: &IssueNumber) -> Option<(IssueNumber, Priority)> {
        if let Some(level) = self.parent_levels.get(issue) {
            return level.clone();
        }
        if !self.visiting.insert(issue.clone()) {
            return None;
        }
        let level = self.parent_level_of(issue);
        self.visiting.remove(issue);
        self.parent_levels.insert(issue.clone(), level.clone());
        level
    }

    fn parent_level_of(&mut self, issue: &IssueNumber) -> Option<(IssueNumber, Priority)> {
        let parent = self.links.parent.get(issue)?.clone();
        if let Some(indices) = self.by_issue.get(&parent).cloned() {
            return indices
                .into_iter()
                .map(|index| self.state(index))
                .filter(|state| {
                    matches!(
                        state.source,
                        Some(PrioritySource::Tracker | PrioritySource::Parent)
                    )
                })
                .filter_map(|state| state.own)
                .max()
                .map(|level| (parent, level));
        }
        match self.pass.parents.get(&parent) {
            Some(ParentReading::Level(level)) => Some((parent, *level)),
            Some(ParentReading::Unset) => {
                self.parent_level(&parent).map(|(_, level)| (parent, level))
            }
            Some(ParentReading::Other) | None => None,
        }
    }
}

/// The priority columns of each job of `jobs`, one project's open work-item jobs, after
/// `pass`, for the jobs whose columns change: each job's own level ([`own_from_reading`],
/// [`reresolve`] and the parent rule), then the effective levels over `links`' `blocked_by`
/// edges ([`effective_levels`]). A job's `priority_from` is the issue its effective level came
/// from when a job it blocks raised it, else its parent when the source is `parent`, else none.
/// A job left with no own level is left alone.
pub fn recompute(jobs: &[StoredJob], links: &Links, pass: &Pass<'_>) -> Vec<Update> {
    let mut run = Recompute::new(jobs, links, pass);
    let states: Vec<State> = (0..jobs.len()).map(|index| run.state(index)).collect();
    let mut own: BTreeMap<IssueNumber, Priority> = BTreeMap::new();
    for (job, state) in jobs.iter().zip(&states) {
        if let Some(level) = state.own {
            own.entry(job.issue.clone())
                .and_modify(|held| *held = (*held).max(level))
                .or_insert(level);
        }
    }
    let raised = effective_levels(&own, &links.blocked_by);
    let mut updates = Vec::new();
    for (job, state) in jobs.iter().zip(states) {
        let (Some(level), Some(source), Some(read_at)) = (state.own, state.source, state.read_at)
        else {
            continue;
        };
        let (effective, from) = match raised.get(&job.issue) {
            Some(origin) if origin.level > level => (origin.level, Some(origin.issue.clone())),
            _ => (
                level,
                if source == PrioritySource::Parent {
                    state.parent.clone()
                } else {
                    None
                },
            ),
        };
        let priority = effective_rank(effective);
        let unchanged = job.own == Some(level)
            && job.source == Some(source)
            && job.value == state.value
            && job.from == from
            && job.read_at == Some(read_at)
            && job.priority == priority;
        if unchanged {
            continue;
        }
        let changed = (job.own.is_none() || job.priority != priority).then(|| PriorityChanged {
            job: job.job,
            from: job.own.and_then(|_| level_of_rank(job.priority)),
            to: effective,
            source,
        });
        updates.push(Update {
            job: job.job,
            issue: job.issue.clone(),
            own: level,
            source,
            value: state.value,
            from,
            read_at,
            priority,
            changed,
        });
    }
    updates
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::priority::{Priority, PrioritySource};

    use super::{PriorityChanged, PriorityChangedError, effective_rank};

    #[test]
    fn a_body_round_trips() {
        for (from, source) in [
            (None, PrioritySource::Tracker),
            (Some(Priority::Low), PrioritySource::Parent),
        ] {
            let changed = PriorityChanged {
                job: 42,
                from,
                to: Priority::Urgent,
                source,
            };
            assert_eq!(PriorityChanged::parse(&changed.body()).unwrap(), changed);
        }
    }

    #[test]
    fn an_unknown_name_is_refused() {
        for body in [
            r#"{"job": 1, "from": null, "to": "critical", "source": "tracker"}"#,
            r#"{"job": 1, "from": "none", "to": "low", "source": "tracker"}"#,
            r#"{"job": 1, "from": null, "to": "low", "source": "guess"}"#,
            r#"{"job": 1, "to": "low", "source": "tracker"}"#,
            "not json",
        ] {
            assert!(
                matches!(
                    PriorityChanged::parse(body.as_bytes()),
                    Err(PriorityChangedError::Body)
                ),
                "{body}"
            );
        }
    }

    #[test]
    fn ranks_ascend_with_the_levels() {
        let ranks: Vec<i32> = Priority::ALL.iter().copied().map(effective_rank).collect();
        assert_eq!(ranks, [0, 1, 2, 3]);
    }
}

#[cfg(test)]
mod resolver_tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use mintswarm_domain::field::{
        FieldFinding, FieldMap, FieldMapSpec, FieldRead, FieldValue, OptionSpec, SourceSpec,
    };
    use mintswarm_domain::ids::{IssueNumber, WorkItemId};
    use mintswarm_domain::priority::{Priority, PrioritySource};

    use super::{
        ItemReading, Links, Origin, Own, ParentReading, Pass, Previous, Reading, StoredJob,
        due_on_change, effective_levels, effective_rank, own_from_reading, recompute, reresolve,
    };
    use crate::field_maps::{FieldReading, ValueSource};

    fn option(name: &str, range: &str) -> OptionSpec {
        OptionSpec {
            name: name.into(),
            range: range.into(),
            write: false,
            reads_as: None,
        }
    }

    /// A map with default `medium` and options P0 urgent, P1 high, P2 medium, P3 low.
    fn map() -> FieldMap<Priority> {
        map_with(&[
            ("P0", "urgent"),
            ("P1", "high"),
            ("P2", "medium"),
            ("P3", "low"),
        ])
    }

    fn map_with(options: &[(&str, &str)]) -> FieldMap<Priority> {
        FieldMap::new(FieldMapSpec {
            source: SourceSpec::Field {
                name: "Priority".into(),
            },
            default: "medium".into(),
            options: options
                .iter()
                .map(|(name, range)| option(name, range))
                .collect(),
        })
        .expect("the map is valid")
    }

    fn value(name: &str) -> FieldRead {
        FieldRead::Value(FieldValue {
            field_id: Some(1),
            option_id: None,
            name: name.into(),
        })
    }

    fn mapped(name: &str) -> ItemReading {
        ItemReading::Field {
            reading: FieldReading::Mapped(map().option(name).expect("mapped").clone()),
            read: Some(value(name)),
        }
    }

    fn unset() -> ItemReading {
        ItemReading::Field {
            reading: FieldReading::Unset,
            read: Some(FieldRead::Unset),
        }
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000 + seconds)
    }

    fn n(number: u64) -> IssueNumber {
        IssueNumber(number)
    }

    /// A never-read job of issue `issue`.
    fn job(issue: u64) -> StoredJob {
        StoredJob {
            job: i64::try_from(issue).unwrap() * 10,
            item: WorkItemId(issue.to_string()),
            issue: n(issue),
            priority: 0,
            own: None,
            source: None,
            value: None,
            from: None,
            read_at: None,
        }
    }

    /// A job of `issue` read at `at(0)` as `level` from `source` with `value`.
    fn read(
        issue: u64,
        level: Priority,
        source: PrioritySource,
        value: Option<FieldRead>,
    ) -> StoredJob {
        StoredJob {
            priority: effective_rank(level),
            own: Some(level),
            source: Some(source),
            value,
            read_at: Some(at(0)),
            ..job(issue)
        }
    }

    fn readings(list: Vec<(u64, ItemReading)>) -> BTreeMap<IssueNumber, Reading> {
        list.into_iter()
            .map(|(issue, reading)| {
                (
                    n(issue),
                    Reading {
                        at: at(60),
                        reading,
                    },
                )
            })
            .collect()
    }

    /// The (issue, own, source, priority, from) of each update.
    fn outcome(
        jobs: &[StoredJob],
        links: &Links,
        pass: &Pass<'_>,
    ) -> Vec<(u64, Priority, PrioritySource, i32, Option<u64>)> {
        recompute(jobs, links, pass)
            .into_iter()
            .map(|update| {
                (
                    update.issue.0,
                    update.own,
                    update.source,
                    update.priority,
                    update.from.map(|from| from.0),
                )
            })
            .collect()
    }

    #[test]
    fn each_reading_maps_as_the_table_says() {
        let parent = Some((n(9), Priority::High));
        let own =
            |reading: ItemReading, parent| own_from_reading(&reading, Priority::Medium, parent);
        let expect = |level, source, value: Option<FieldRead>, parent: Option<u64>| {
            Some(Own {
                level,
                source,
                value,
                parent: parent.map(n),
            })
        };
        assert_eq!(
            own(ItemReading::Off, parent.clone()),
            expect(Priority::Medium, PrioritySource::Off, None, None)
        );
        assert_eq!(
            own(mapped("P0"), parent.clone()),
            expect(
                Priority::Urgent,
                PrioritySource::Tracker,
                Some(value("P0")),
                None
            )
        );
        assert_eq!(
            own(unset(), parent.clone()),
            expect(
                Priority::High,
                PrioritySource::Parent,
                Some(FieldRead::Unset),
                Some(9)
            )
        );
        assert_eq!(
            own(unset(), None),
            expect(
                Priority::Medium,
                PrioritySource::Unset,
                Some(FieldRead::Unset),
                None
            )
        );
        let unresolved = || ItemReading::Field {
            reading: FieldReading::Unresolved { last_good: None },
            read: None,
        };
        assert_eq!(
            own(unresolved(), parent.clone()),
            expect(Priority::High, PrioritySource::Parent, None, Some(9))
        );
        assert_eq!(
            own(unresolved(), None),
            expect(Priority::Medium, PrioritySource::Unset, None, None)
        );
        let conflict = FieldRead::Conflict(Vec::new());
        assert_eq!(
            own(
                ItemReading::Field {
                    reading: FieldReading::Fallback {
                        value: Priority::Medium,
                        source: ValueSource::Unreadable,
                        finding: Some(FieldFinding::LabelsConflict),
                    },
                    read: Some(conflict.clone()),
                },
                parent.clone()
            ),
            expect(
                Priority::Medium,
                PrioritySource::Default,
                Some(conflict),
                None
            )
        );
        assert_eq!(
            own(
                ItemReading::Field {
                    reading: FieldReading::Fallback {
                        value: Priority::Medium,
                        source: ValueSource::Unreadable,
                        finding: Some(FieldFinding::OptionUnmapped),
                    },
                    read: None,
                },
                parent.clone()
            ),
            expect(Priority::Medium, PrioritySource::Default, None, None)
        );
        assert_eq!(
            own(
                ItemReading::Field {
                    reading: FieldReading::Fallback {
                        value: Priority::Medium,
                        source: ValueSource::Default,
                        finding: None,
                    },
                    read: None,
                },
                parent.clone()
            ),
            expect(Priority::Medium, PrioritySource::Unreadable, None, None)
        );
        for reading in [
            FieldReading::LastGood {
                value: Priority::Low,
            },
            FieldReading::Unresolved {
                last_good: Some(Priority::Low),
            },
        ] {
            assert_eq!(
                own(
                    ItemReading::Field {
                        reading,
                        read: None
                    },
                    parent.clone()
                ),
                None
            );
        }
    }

    #[test]
    fn previous_changes_only_as_its_rule_says() {
        assert!(!Previous::Skip.changed("a"));
        assert!(Previous::Carried(None).changed("a"));
        assert!(!Previous::Carried(Some("a".into())).changed("a"));
        assert!(Previous::Carried(Some("a".into())).changed("b"));
    }

    #[test]
    fn a_stored_parent_level_counts_when_set_or_inherited_only() {
        let links = Links {
            parent: BTreeMap::from([(n(2), n(1))]),
            ..Links::default()
        };
        let parents = BTreeMap::new();
        for (source, inherited) in [
            (PrioritySource::Tracker, true),
            (PrioritySource::Parent, true),
            (PrioritySource::Default, false),
            (PrioritySource::Unset, false),
            (PrioritySource::Unreadable, false),
        ] {
            let jobs = [read(1, Priority::High, source, None), job(2)];
            let readings = readings(vec![(2, unset())]);
            let pass = Pass {
                map: Some(&map()),
                reresolve: false,
                readings: &readings,
                parents: &parents,
            };
            let expected = if inherited {
                (2, Priority::High, PrioritySource::Parent, 2, Some(1))
            } else {
                (2, Priority::Medium, PrioritySource::Unset, 1, None)
            };
            assert_eq!(outcome(&jobs, &links, &pass), [expected], "{source}");
        }
    }

    #[test]
    fn a_parent_with_no_open_job_counts_by_its_reading_and_recurses_when_unset() {
        // 3's parent 2 has no job and is unset; 2's parent 1 has no job and reads high.
        let links = Links {
            parent: BTreeMap::from([(n(3), n(2)), (n(2), n(1))]),
            ..Links::default()
        };
        let jobs = [job(3)];
        let readings = readings(vec![(3, unset())]);
        let map = map();
        let parents = BTreeMap::from([
            (n(2), ParentReading::Unset),
            (n(1), ParentReading::Level(Priority::High)),
        ]);
        let pass = Pass {
            map: Some(&map),
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        assert_eq!(
            outcome(&jobs, &links, &pass),
            [(3, Priority::High, PrioritySource::Parent, 2, Some(2))]
        );
        // A parent elsewhere has no edge in `links`, so it gives none; so does an unread one.
        let none = Pass {
            parents: &BTreeMap::new(),
            ..pass
        };
        assert_eq!(
            outcome(&jobs, &links, &none),
            [(3, Priority::Medium, PrioritySource::Unset, 1, None)]
        );
        let elsewhere = Links::default();
        assert_eq!(
            outcome(&jobs, &elsewhere, &pass),
            [(3, Priority::Medium, PrioritySource::Unset, 1, None)]
        );
    }

    #[test]
    fn a_parent_cycle_gives_no_level() {
        let links = Links {
            parent: BTreeMap::from([(n(1), n(2)), (n(2), n(1))]),
            ..Links::default()
        };
        let map = map();
        let parents = BTreeMap::from([(n(2), ParentReading::Unset)]);
        let readings = readings(vec![(1, unset())]);
        let pass = Pass {
            map: Some(&map),
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        assert_eq!(
            outcome(&[job(1)], &links, &pass),
            [(1, Priority::Medium, PrioritySource::Unset, 1, None)]
        );
    }

    #[test]
    fn a_blocker_takes_the_highest_level_it_blocks_through_a_chain() {
        // 1 blocks 2, 2 blocks 3: 3 is urgent, so both 1 and 2 rise, naming 3.
        let own = BTreeMap::from([
            (n(1), Priority::Low),
            (n(2), Priority::Medium),
            (n(3), Priority::Urgent),
        ]);
        let blocked_by = BTreeSet::from([(n(2), n(1)), (n(3), n(2))]);
        let raised = effective_levels(&own, &blocked_by);
        let urgent = Origin {
            level: Priority::Urgent,
            issue: n(3),
        };
        assert_eq!(raised.get(&n(1)), Some(&urgent));
        assert_eq!(raised.get(&n(2)), Some(&urgent));
        assert_eq!(raised.get(&n(3)), None);
    }

    #[test]
    fn a_cycle_takes_its_highest_level_and_a_tie_names_the_lowest_number() {
        let own = BTreeMap::from([
            (n(4), Priority::Low),
            (n(5), Priority::High),
            (n(6), Priority::High),
        ]);
        let blocked_by = BTreeSet::from([(n(4), n(5)), (n(5), n(6)), (n(6), n(4))]);
        let raised = effective_levels(&own, &blocked_by);
        for issue in [4, 5, 6] {
            assert_eq!(
                raised.get(&n(issue)),
                Some(&Origin {
                    level: Priority::High,
                    issue: n(5)
                }),
                "{issue}"
            );
        }
        // An edge to an item with no own level counts for nothing.
        let raised = effective_levels(
            &BTreeMap::from([(n(1), Priority::Low)]),
            &BTreeSet::from([(n(2), n(1))]),
        );
        assert!(raised.is_empty());
    }

    #[test]
    fn a_raised_job_names_the_issue_and_an_unraised_one_its_parent() {
        let links = Links {
            parent: BTreeMap::new(),
            blocked_by: BTreeSet::from([(n(2), n(1))]),
        };
        let map = map();
        let parents = BTreeMap::new();
        let readings = readings(vec![(1, mapped("P3")), (2, mapped("P0"))]);
        let pass = Pass {
            map: Some(&map),
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        assert_eq!(
            outcome(&[job(1), job(2)], &links, &pass),
            [
                (1, Priority::Low, PrioritySource::Tracker, 3, Some(2)),
                (2, Priority::Urgent, PrioritySource::Tracker, 3, None),
            ]
        );
    }

    #[test]
    fn an_older_reading_and_an_unchanged_row_write_nothing() {
        let map = map();
        let parents = BTreeMap::new();
        let mut stored = read(
            1,
            Priority::Urgent,
            PrioritySource::Tracker,
            Some(value("P0")),
        );
        stored.read_at = Some(at(120));
        let readings = readings(vec![(1, mapped("P3"))]);
        let pass = Pass {
            map: Some(&map),
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        assert!(recompute(&[stored.clone()], &Links::default(), &pass).is_empty());
        stored.read_at = Some(at(60));
        let same = readings_of(vec![(1, mapped("P0"))], at(60));
        let pass = Pass {
            readings: &same,
            ..pass
        };
        assert!(recompute(&[stored], &Links::default(), &pass).is_empty());
    }

    fn readings_of(
        list: Vec<(u64, ItemReading)>,
        when: SystemTime,
    ) -> BTreeMap<IssueNumber, Reading> {
        list.into_iter()
            .map(|(issue, reading)| (n(issue), Reading { at: when, reading }))
            .collect()
    }

    #[test]
    fn the_first_read_and_a_level_change_give_an_event_and_nothing_else_does() {
        let map = map();
        let parents = BTreeMap::new();
        let readings = readings(vec![(1, mapped("P2")), (2, mapped("P0"))]);
        let pass = Pass {
            map: Some(&map),
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        // 1 is read for the first time at its old rank; 2 changes level; 3 changes only its
        // value's read time.
        let mut three = read(
            3,
            Priority::Medium,
            PrioritySource::Tracker,
            Some(value("P2")),
        );
        three.issue = n(3);
        let more = readings_of(vec![(3, mapped("P2"))], at(30));
        let mut all = readings.clone();
        all.extend(more);
        let pass = Pass {
            readings: &all,
            ..pass
        };
        let jobs = [
            StoredJob {
                priority: 1,
                ..job(1)
            },
            read(2, Priority::Low, PrioritySource::Tracker, Some(value("P3"))),
            three,
        ];
        let updates = recompute(&jobs, &Links::default(), &pass);
        let events: Vec<_> = updates
            .iter()
            .map(|update| (update.issue.0, update.changed.map(|c| (c.from, c.to))))
            .collect();
        assert_eq!(
            events,
            [
                (1, Some((None, Priority::Medium))),
                (2, Some((Some(Priority::Low), Priority::Urgent))),
                (3, None),
            ]
        );
    }

    #[test]
    fn a_changed_mapping_reresolves_stored_values_and_parent_rows_after_their_parents() {
        // P1 now reads as urgent; 2 is an unset sub-issue of 1.
        let changed = map_with(&[
            ("P0", "urgent"),
            ("P1", "urgent"),
            ("P2", "medium"),
            ("P3", "low"),
        ]);
        let links = Links {
            parent: BTreeMap::from([(n(2), n(1))]),
            ..Links::default()
        };
        let jobs = [
            read(
                2,
                Priority::High,
                PrioritySource::Parent,
                Some(FieldRead::Unset),
            ),
            read(
                1,
                Priority::High,
                PrioritySource::Tracker,
                Some(value("P1")),
            ),
            read(
                3,
                Priority::Medium,
                PrioritySource::Default,
                Some(FieldRead::Conflict(Vec::new())),
            ),
        ];
        let none = BTreeMap::new();
        let parents = BTreeMap::new();
        let pass = Pass {
            map: Some(&changed),
            reresolve: true,
            readings: &none,
            parents: &parents,
        };
        assert_eq!(
            outcome(&jobs, &links, &pass),
            [
                (2, Priority::Urgent, PrioritySource::Parent, 3, Some(1)),
                (1, Priority::Urgent, PrioritySource::Tracker, 3, None),
            ]
        );
        let updates = recompute(&jobs, &links, &pass);
        assert!(updates.iter().all(|update| update.read_at == at(0)));
        assert_eq!(
            reresolve(&changed, &FieldRead::Conflict(Vec::new()), None).source,
            PrioritySource::Default
        );
    }

    #[test]
    fn a_changed_mapping_marks_the_rows_it_cannot_reresolve_due() {
        let links = Links {
            parent: BTreeMap::from([(n(4), n(9)), (n(5), n(1))]),
            ..Links::default()
        };
        let jobs = [
            read(
                1,
                Priority::High,
                PrioritySource::Tracker,
                Some(value("P1")),
            ),
            read(2, Priority::Medium, PrioritySource::Unreadable, None),
            read(
                3,
                Priority::Medium,
                PrioritySource::Default,
                Some(FieldRead::Conflict(Vec::new())),
            ),
            read(
                4,
                Priority::High,
                PrioritySource::Parent,
                Some(FieldRead::Unset),
            ),
            read(
                5,
                Priority::High,
                PrioritySource::Parent,
                Some(FieldRead::Unset),
            ),
            job(6),
        ];
        assert_eq!(
            due_on_change(&jobs, &links),
            BTreeSet::from([n(2), n(3), n(4), n(6)])
        );
    }

    #[test]
    fn off_makes_every_job_medium_off() {
        let readings = readings(vec![(1, ItemReading::Off), (2, ItemReading::Off)]);
        let parents = BTreeMap::new();
        let pass = Pass {
            map: None,
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        let jobs = [
            job(1),
            read(
                2,
                Priority::Urgent,
                PrioritySource::Tracker,
                Some(value("P0")),
            ),
        ];
        assert_eq!(
            outcome(&jobs, &Links::default(), &pass),
            [
                (1, Priority::Medium, PrioritySource::Off, 1, None),
                (2, Priority::Medium, PrioritySource::Off, 1, None),
            ]
        );
    }

    #[test]
    fn an_off_reading_of_a_job_already_off_writes_nothing() {
        let readings = readings(vec![(1, ItemReading::Off)]);
        let parents = BTreeMap::new();
        let pass = Pass {
            map: None,
            reresolve: false,
            readings: &readings,
            parents: &parents,
        };
        let jobs = [read(1, Priority::Medium, PrioritySource::Off, None)];
        assert!(recompute(&jobs, &Links::default(), &pass).is_empty());
    }
}
