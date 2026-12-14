//! The claim order (design §6.0 to §6.3 and §8): the order in which one project's ready runner
//! jobs are served, shared by the assigner pass and the runner's take.
//!
//! A project's candidates fall into three classes ([`ClaimClass`]), served in this order:
//!
//! 1. continuations, the jobs of a work item whose phase 2 has started;
//! 2. phase-1 stages, strictly by priority score, then readiness (`open_since`), then id;
//! 3. phase-2 entries, in the order of the project's stride schedule ([`ShareState::ranked`]).
//!
//! The phase-2 guard lets the entry next in line go before the phase-1 stages once it has
//! waited longer than the guard. [`ranked`] builds one project's list, [`merged`] merges the
//! lists of several projects by class, score, readiness and id, and [`admit`] walks the result
//! for one claim, skipping without a charge what the claimer may not take or what does not fit, so the
//! caller charges only the entries it grants. No rule here reads a clock: the caller passes its
//! own.

use std::cmp::Reverse;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::ids::{JobId, ProjectId};
use mintswarm_domain::priority::{EntryCandidate, Priority, ShareState};
use mintswarm_domain::scale::Size;

use crate::job::assignment::id_order;
use crate::job::kind::Kind;
use crate::job::v1::JobKind;

/// The kinds of a work item's phase 2: from implement to landing. A work item that holds a job
/// of one of them, and no implement job that was never leased, has started its phase 2.
pub const PHASE_TWO_KINDS: &[JobKind] = &[
    JobKind::Implement,
    JobKind::Commit,
    JobKind::Gates,
    JobKind::SummariseGates,
    JobKind::Push,
    JobKind::Review,
    JobKind::Address,
    JobKind::LandingFloor,
    JobKind::LandingJudge,
    JobKind::DecideLanding,
    JobKind::Land,
    JobKind::Rebase,
    JobKind::Resolve,
];

/// A candidate's class in the claim order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClaimClass {
    /// A job of a work item whose phase 2 has started: served first and never charged.
    Continuation,
    /// A phase-1 stage: served by priority score and never charged.
    PhaseOne,
    /// A phase-2 entry, the implement job of a work item whose phase 2 has not started: ordered
    /// and charged by the stride schedule.
    Entry,
}

/// The class of a job of `kind` whose work item has started its phase 2 when `item_started`:
/// every job of a started item is a continuation, the implement job of any other item is the
/// entry, and every other job is phase 1. A job with no work item has not started.
pub fn classify(kind: Kind, item_started: bool) -> ClaimClass {
    if item_started {
        ClaimClass::Continuation
    } else if kind == Kind::Job(JobKind::Implement) {
        ClaimClass::Entry
    } else {
        ClaimClass::PhaseOne
    }
}

/// The level a stored `jobs.priority` reads as: low 0 up to urgent 3, and medium for any other
/// value, such as a service job's own priority.
pub fn level_of(priority: i32) -> Priority {
    match priority {
        0 => Priority::Low,
        2 => Priority::High,
        3 => Priority::Urgent,
        _ => Priority::Medium,
    }
}

/// One ready runner job of a project, as the claim order reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimCandidate {
    /// The job.
    pub job: JobId,
    /// Its project, its own or its work item's.
    pub project: Option<ProjectId>,
    /// Its class.
    pub class: ClaimClass,
    /// Its effective level.
    pub level: Priority,
    /// When it last joined the open list: a phase-1 stage's readiness.
    pub open_since: SystemTime,
    /// When it became ready to enter phase 2; `None` reads as the claim's own time.
    pub phase2_ready_at: Option<SystemTime>,
}

/// Milliseconds since the Unix epoch, 0 before it.
fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// One project's `candidates` in the claim order, under the project's stride schedule `share`,
/// its phase-2 guard `guard` and the clock reading `now`:
///
/// 1. continuations;
/// 2. the phase-2 head, the first entry in the stride schedule's order, when it has waited
///    longer than `guard` since its `phase2_ready_at` and a phase-1 stage is waiting;
/// 3. phase-1 stages;
/// 4. the other phase-2 entries, in the stride schedule's order.
///
/// Continuations and phase-1 stages each go by priority score, higher first, then by
/// `open_since`, then by id, a decimal id by its value. Entries go as [`ShareState::ranked`]
/// orders them at cost 1, each with [`Size::M`]. `share` is not changed.
pub fn ranked<'a>(
    candidates: &'a [ClaimCandidate],
    share: &ShareState,
    guard: Duration,
    now: SystemTime,
) -> Vec<&'a ClaimCandidate> {
    let strict = |class: ClaimClass| {
        let mut jobs: Vec<&ClaimCandidate> =
            candidates.iter().filter(|c| c.class == class).collect();
        jobs.sort_by(|a, b| {
            (
                Reverse(share.score(a.level)),
                a.open_since,
                id_order(&a.job),
            )
                .cmp(&(
                    Reverse(share.score(b.level)),
                    b.open_since,
                    id_order(&b.job),
                ))
        });
        jobs
    };
    let continuations = strict(ClaimClass::Continuation);
    let phase_one = strict(ClaimClass::PhaseOne);
    let entries: Vec<&ClaimCandidate> = candidates
        .iter()
        .filter(|c| c.class == ClaimClass::Entry)
        .collect();
    let stride: Vec<EntryCandidate> = entries
        .iter()
        .map(|c| EntryCandidate {
            job: c.job.clone(),
            level: c.level,
            ready_at: millis(c.phase2_ready_at.unwrap_or(now)),
            size: Size::M,
        })
        .collect();
    let mut entries: Vec<&ClaimCandidate> = share
        .ranked(&stride, |_| 1)
        .iter()
        .filter_map(|job| entries.iter().copied().find(|c| &c.job == job))
        .collect();
    let overdue = entries.first().is_some_and(|head| {
        let ready = head.phase2_ready_at.unwrap_or(now);
        now.duration_since(ready).is_ok_and(|waited| waited > guard)
    });
    let mut order = continuations;
    if overdue && !phase_one.is_empty() {
        order.push(entries.remove(0));
    }
    order.extend(phase_one);
    order.extend(entries);
    order
}

/// One project's list as [`merged`] takes it: the list [`ranked`] gave and the stride schedule it
/// was ranked under, whose scores weigh its heads.
pub type ProjectList<'a, 's> = (Vec<&'a ClaimCandidate>, &'s ShareState);

/// Several projects' ranked lists merged into one claim order, each project's own order kept.
///
/// At each step the list whose head goes first across projects gives its head, by, in order:
///
/// 1. its tier: a continuation, then a phase-1 stage or an entry the phase-2 guard moved ahead
///    of its project's waiting phase-1 stages, then any other entry;
/// 2. its priority score under its own project's schedule, higher first;
/// 3. its readiness: `open_since` for a continuation or a phase-1 stage, `phase2_ready_at` for
///    an entry, `now` when it has none;
/// 4. its id, a decimal id by its value.
///
/// So no project goes ahead of another by its id. Fair share between projects is not decided
/// here.
pub fn merged<'a>(lists: Vec<ProjectList<'a, '_>>, now: SystemTime) -> Vec<&'a ClaimCandidate> {
    let total = lists.iter().map(|(list, _)| list.len()).sum();
    let mut next = vec![0_usize; lists.len()];
    let mut order = Vec::with_capacity(total);
    loop {
        let head = lists
            .iter()
            .enumerate()
            .filter_map(|(i, (list, share))| {
                let at = next[i];
                let candidate = *list.get(at)?;
                let tier = match candidate.class {
                    ClaimClass::Continuation => 0,
                    ClaimClass::PhaseOne => 1,
                    ClaimClass::Entry
                        if list[at + 1..]
                            .iter()
                            .any(|later| later.class == ClaimClass::PhaseOne) =>
                    {
                        1
                    }
                    ClaimClass::Entry => 2,
                };
                let ready = match candidate.class {
                    ClaimClass::Entry => candidate.phase2_ready_at.unwrap_or(now),
                    _ => candidate.open_since,
                };
                let key = (
                    tier,
                    Reverse(share.score(candidate.level)),
                    ready,
                    id_order(&candidate.job),
                );
                Some((key, i, candidate))
            })
            .min_by(|a, b| a.0.cmp(&b.0));
        let Some((_, i, candidate)) = head else {
            break;
        };
        next[i] += 1;
        order.push(candidate);
    }
    order
}

/// What one claim admits from a ranked list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Admitted {
    /// The admitted jobs, in claim order.
    pub jobs: Vec<JobId>,
    /// The level of each admitted phase-2 entry, in claim order: what the caller charges, at
    /// cost 1 each, once it grants them.
    pub charges: Vec<Priority>,
}

/// Walks `ranked` in order and admits, up to `limit`, every candidate that `eligible` accepts
/// (the claimer may take it) and `fits` accepts (the fit check of #299 S8; `|_| true` until it
/// exists). A candidate either refuses is skipped and not charged, so it keeps its place for the
/// next claim. Only admitted entries are charged.
pub fn admit(
    ranked: &[&ClaimCandidate],
    eligible: impl Fn(&ClaimCandidate) -> bool,
    fits: impl Fn(&ClaimCandidate) -> bool,
    limit: usize,
) -> Admitted {
    let mut admitted = Admitted::default();
    for candidate in ranked {
        if admitted.jobs.len() >= limit {
            break;
        }
        if !eligible(candidate) || !fits(candidate) {
            continue;
        }
        admitted.jobs.push(candidate.job.clone());
        if candidate.class == ClaimClass::Entry {
            admitted.charges.push(candidate.level);
        }
    }
    admitted
}
