//! The fake plane's dispatch: each runner's queue of assignments, the latest
//! assignment of each attempt for re-delivery, and the runners whose
//! `Hello.step_kinds` dispatch ignores, with the rules that change them.
//!
//! Every rule runs with the plane's mutex held, as the ledger's do.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use super::credentials::current_lease;
use super::ledger::{AttemptRecord, AttemptState, EndReason, SessionKey};
use super::stream::Command;
use super::{Plane, State};
use crate::check::Receive;
use crate::runner::v1::{ArtefactKind, Assignment, Lease, StageJob, StepJob, assignment};

/// The full commit id the fake's jobs start from when the test names none.
const FAKE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// The sha256 of the fake's pinned policy blob, which it never serves.
const FAKE_POLICY_SHA256: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The dispatch side of the plane's state.
#[derive(Debug, Default)]
pub(super) struct Dispatch {
    /// Each runner's queued assignments, in queue order.
    queues: HashMap<String, VecDeque<Assignment>>,
    /// The latest assignment of each attempt, by attempt id.
    assigned: HashMap<String, Assignment>,
    /// The runners whose `Hello.step_kinds` dispatch ignores.
    ignore_step_kinds: HashSet<String>,
}

impl Dispatch {
    /// Forgets every queue, assignment and bypass.
    pub(super) fn clear(&mut self) {
        self.queues.clear();
        self.assigned.clear();
        self.ignore_step_kinds.clear();
    }
}

/// The job id, attempt id and lease epoch an assignment is fenced by.
fn fence(assignment: &Assignment) -> (&str, &str, u64) {
    let (job_id, attempt_id) = match &assignment.work {
        Some(assignment::Work::Stage(stage)) => (stage.job_id.as_str(), stage.attempt_id.as_str()),
        Some(assignment::Work::Step(step)) => (step.job_id.as_str(), step.attempt_id.as_str()),
        None => ("", ""),
    };
    let epoch = assignment.lease.as_ref().map_or(0, |lease| lease.epoch);
    (job_id, attempt_id, epoch)
}

/// A `StageJob` of `job_id` that passes the `stage_job` receive check.
pub(super) fn default_stage_job(job_id: &str, attempt_id: &str) -> StageJob {
    StageJob {
        job_id: job_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        issue: 1,
        components: vec!["core".to_owned()],
        stage: "implement".to_owned(),
        harness: "claude".to_owned(),
        model: "fake-model".to_owned(),
        effort: None,
        base: FAKE_COMMIT.to_owned(),
        instructions: FAKE_COMMIT.to_owned(),
        artefact: ArtefactKind::Plan.into(),
        round: 1,
        inputs: Vec::new(),
        policy_sha256: FAKE_POLICY_SHA256.to_owned(),
        item_rules: Vec::new(),
        tracker: None,
        sources: None,
    }
}

/// `work` as a step of `attempt_id` of `job_id`, starting from the fake's
/// commit when it names no `base`.
pub(super) fn step_work(job_id: &str, attempt_id: &str, mut work: StepJob) -> StepJob {
    job_id.clone_into(&mut work.job_id);
    attempt_id.clone_into(&mut work.attempt_id);
    if work.base.is_empty() {
        FAKE_COMMIT.clone_into(&mut work.base);
    }
    work
}

impl Plane {
    /// Writes the attempt's lease row at `epoch`, stores the assignment and
    /// queues it for the runner, then wakes the runner's open claims.
    ///
    /// # Panics
    ///
    /// When the attempt's row is at a higher epoch than `epoch`, or at
    /// `epoch` for another runner or job, or the assignment fails its receive
    /// check: each is a bug in the calling test.
    pub(super) fn queue_assignment(
        &self,
        state: &mut State,
        runner_id: &str,
        job_id: &str,
        attempt_id: &str,
        epoch: u64,
        work: assignment::Work,
    ) {
        let until = state.clock.now() + Duration::from_secs(self.lease_seconds.into());
        let ledger = &mut state.ledger;
        match ledger.attempts.get(attempt_id) {
            Some(row) if row.lease_epoch > epoch => panic!(
                "attempt {attempt_id} is at lease epoch {}, above the assigned epoch {epoch}",
                row.lease_epoch
            ),
            Some(row)
                if row.lease_epoch == epoch
                    && (row.runner_id != runner_id || row.job_id != job_id) =>
            {
                panic!(
                    "attempt {attempt_id} at lease epoch {epoch} is held by runner {} for job {}, \
                     not by runner {runner_id} for job {job_id}",
                    row.runner_id, row.job_id
                )
            }
            Some(row) if row.lease_epoch == epoch => {}
            _ => {
                ledger.attempts.insert(
                    attempt_id.to_owned(),
                    AttemptRecord {
                        runner_id: runner_id.to_owned(),
                        job_id: job_id.to_owned(),
                        lease_epoch: epoch,
                        expires_at: until,
                        state: AttemptState::Assigned,
                    },
                );
            }
        }
        let dispatch = &mut ledger.dispatch;
        let earlier = dispatch
            .assigned
            .iter()
            .filter(|(id, stored)| *id != attempt_id && fence(stored).0 == job_id)
            .count();
        let attempt_number = u32::try_from(earlier).map_or(u32::MAX, |n| n.saturating_add(1));
        let assignment = Assignment {
            work: Some(work),
            lease: Some(Lease {
                epoch,
                expires_at: Some(until.into()),
            }),
            checkpoint: None,
            attempt_number,
            api_key: None,
        }
        .receive()
        .unwrap_or_else(|error| panic!("the fake plane built a malformed assignment: {error}"));
        dispatch
            .assigned
            .insert(attempt_id.to_owned(), assignment.clone());
        dispatch
            .queues
            .entry(runner_id.to_owned())
            .or_default()
            .push_back(assignment);
        Self::recheck_held(state, attempt_id);
        state.ledger.command(runner_id, Command::WorkQueued);
    }

    /// Takes up to `slots` of the runner's queued assignments for the
    /// session `key`, in queue order, renewing each lease taken.
    ///
    /// A step whose kind is not in `step_kinds` stays queued unless the
    /// runner's bypass is set; an assignment whose lease is no longer current
    /// is dropped.
    pub(super) fn take_work(
        &self,
        state: &mut State,
        runner_id: &str,
        key: &SessionKey,
        step_kinds: &[i32],
        slots: u32,
    ) -> Result<Vec<Assignment>, EndReason> {
        state.ledger.check(runner_id, key)?;
        let now = state.clock.now();
        let until = now + Duration::from_secs(self.lease_seconds.into());
        let ledger = &mut state.ledger;
        let bypass = ledger.dispatch.ignore_step_kinds.contains(runner_id);
        let Some(queue) = ledger.dispatch.queues.get_mut(runner_id) else {
            return Ok(Vec::new());
        };
        let slots = usize::try_from(slots).unwrap_or(usize::MAX);
        let mut taken = Vec::new();
        let mut kept = VecDeque::with_capacity(queue.len());
        while let Some(mut item) = queue.pop_front() {
            let undeclared = matches!(
                &item.work,
                Some(assignment::Work::Step(step)) if !bypass && !step_kinds.contains(&step.step)
            );
            if taken.len() >= slots || undeclared {
                kept.push_back(item);
                continue;
            }
            let (job_id, attempt_id, epoch) = fence(&item);
            match ledger.attempts.get_mut(attempt_id) {
                Some(row)
                    if row.runner_id == runner_id
                        && row.job_id == job_id
                        && row.lease_epoch == epoch
                        && row.held()
                        && now < row.expires_at =>
                {
                    row.expires_at = until;
                    if let Some(lease) = &mut item.lease {
                        lease.expires_at = Some(until.into());
                    }
                    taken.push(item);
                }
                // Its lease is gone: revoked, lost, finished, re-granted or
                // run out.
                _ => {}
            }
        }
        *queue = kept;
        Ok(taken)
    }

    /// Queues again each stored assignment of the runner that is still
    /// `Assigned` at its epoch and within its lease, and not queued already
    /// (design §7.2).
    pub(super) fn requeue_unstarted(state: &mut State, runner_id: &str) {
        let mut unstarted: Vec<Assignment> = state
            .ledger
            .dispatch
            .assigned
            .values()
            .filter(|stored| {
                let (job_id, attempt_id, epoch) = fence(stored);
                current_lease(state, runner_id, job_id, attempt_id, epoch)
                    && state
                        .ledger
                        .attempts
                        .get(attempt_id)
                        .is_some_and(|row| row.state == AttemptState::Assigned)
            })
            .cloned()
            .collect();
        unstarted.sort_by(|a, b| fence(a).1.cmp(fence(b).1));
        let queue = state
            .ledger
            .dispatch
            .queues
            .entry(runner_id.to_owned())
            .or_default();
        for stored in unstarted {
            let attempt_id = fence(&stored).1;
            if !queue.iter().any(|queued| fence(queued).1 == attempt_id) {
                queue.push_back(stored);
            }
        }
    }

    /// Sets or clears the runner's step-kinds bypass, then wakes its open
    /// claims.
    pub(super) fn set_ignore_step_kinds(state: &mut State, runner_id: &str, ignore: bool) {
        let bypass = &mut state.ledger.dispatch.ignore_step_kinds;
        if ignore {
            bypass.insert(runner_id.to_owned());
        } else {
            bypass.remove(runner_id);
        }
        state.ledger.command(runner_id, Command::WorkQueued);
    }
}
