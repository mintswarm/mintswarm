//! The fake runner's work: the claims it makes and the assignments it takes.
//!
//! All of it is plain state under the runner's mutex, moved on only by a
//! received message or a call, so it needs no task of its own.

use std::time::SystemTime;

use super::{AttemptStatus, FakeRunner, Inner, RunnerAttempt, RunnerError, fenced_event};
use crate::check::Receive as _;
use crate::runner::v1::{
    Assignment, AttemptStartFailed, AttemptStartFailedReason, AttemptStarted, Claim, ClaimResult,
    StepKind, assignment, claim_result, connect_request, runner_event,
};

/// The step kinds a runner declares unless set otherwise: the ones it
/// simulates.
pub(super) const DEFAULT_STEP_KINDS: [StepKind; 3] =
    [StepKind::Commit, StepKind::Gates, StepKind::Push];

impl Inner {
    /// The workers no running attempt takes; 0 when more attempts run than
    /// there are workers, as [`FakeRunner::hold_attempt`] allows.
    pub(super) fn workers_free(&self) -> u32 {
        let running = self
            .attempts
            .values()
            .filter(|attempt| attempt.status == AttemptStatus::Running)
            .count();
        self.workers
            .saturating_sub(u32::try_from(running).unwrap_or(u32::MAX))
    }

    /// Sends a `Claim` for one slot and returns its `request_id`.
    pub(super) fn send_claim(&mut self) -> Result<String, RunnerError> {
        self.claims += 1;
        let request_id = format!("claim-{}", self.claims);
        self.send(connect_request::Body::Claim(Claim {
            request_id: request_id.clone(),
            slots: 1,
        }))?;
        Ok(request_id)
    }

    /// Makes the automatic claim when one is due: automatic claiming is on, a
    /// stream is open, no automatic claim is open and a worker is free.
    pub(super) fn keep_claim(&mut self) {
        if !self.auto_claim
            || self.live.is_none()
            || self.open_claim.is_some()
            || self.workers_free() == 0
        {
            return;
        }
        // A stream that ended in between claims again on the next connect.
        self.open_claim = self.send_claim().ok();
    }

    /// Takes the assignments of `result`, then claims again if due. A refused
    /// automatic claim stays the open one, so no other follows it until the
    /// next accepted `Hello`: claiming again at once would loop.
    pub(super) fn on_claim_result(&mut self, result: &ClaimResult, at: SystemTime) {
        let refused = matches!(result.result, Some(claim_result::Result::Refused(_)));
        if !refused && self.open_claim.as_ref() == Some(&result.request_id) {
            self.open_claim = None;
        }
        for assignment in &result.assignments {
            self.take(assignment, at);
        }
        self.keep_claim();
    }

    /// Starts the assigned attempt, or refuses it as a duplicate or as
    /// unsupported; an attempt the runner already knows is ignored.
    fn take(&mut self, assignment: &Assignment, at: SystemTime) {
        let (job_id, attempt_id, step) = match &assignment.work {
            Some(assignment::Work::Stage(stage)) => (&stage.job_id, &stage.attempt_id, None),
            Some(assignment::Work::Step(step)) => (&step.job_id, &step.attempt_id, Some(step.step)),
            // The `ClaimResult` check refuses an assignment without work or lease.
            None => return,
        };
        let Some(lease) = &assignment.lease else {
            return;
        };
        if self.attempts.contains_key(attempt_id) {
            return;
        }
        let attempt = RunnerAttempt {
            job_id: job_id.clone(),
            lease_epoch: lease.epoch,
            status: AttemptStatus::Running,
            head: None,
            step: None,
            step_job: step.is_some(),
        };
        let job_runs = self
            .attempts
            .values()
            .any(|other| other.status == AttemptStatus::Running && other.job_id == *job_id);
        if job_runs {
            self.refuse(attempt_id, attempt, AttemptStartFailedReason::Duplicate, at);
            return;
        }
        // The `ClaimResult` check lets a step kind this build does not know
        // pass; the assignment's own check refuses it.
        if assignment.clone().receive().is_err()
            || step.is_some_and(|kind| !self.step_kinds.contains(&kind))
        {
            self.refuse(
                attempt_id,
                attempt,
                AttemptStartFailedReason::Unsupported,
                at,
            );
            return;
        }
        self.start(attempt_id, attempt, at);
    }

    /// Holds `attempt_id` and appends its `attempt_started`; returns that
    /// event's `seq`.
    pub(super) fn start(
        &mut self,
        attempt_id: &str,
        attempt: RunnerAttempt,
        at: SystemTime,
    ) -> u64 {
        let event = fenced_event(
            &attempt.job_id,
            attempt_id,
            attempt.lease_epoch,
            at,
            runner_event::Body::Started(AttemptStarted {}),
        );
        self.attempts.insert(attempt_id.to_owned(), attempt);
        self.append(event)
    }

    /// Appends the attempt's `attempt_start_failed` and keeps the attempt as
    /// refused, so a repeated delivery of it is ignored.
    fn refuse(
        &mut self,
        attempt_id: &str,
        attempt: RunnerAttempt,
        reason: AttemptStartFailedReason,
        at: SystemTime,
    ) {
        let event = fenced_event(
            &attempt.job_id,
            attempt_id,
            attempt.lease_epoch,
            at,
            runner_event::Body::StartFailed(AttemptStartFailed {
                reason: reason.into(),
                detail: String::new(),
            }),
        );
        self.attempts.insert(
            attempt_id.to_owned(),
            RunnerAttempt {
                status: AttemptStatus::Refused(reason),
                ..attempt
            },
        );
        self.append(event);
    }
}

impl FakeRunner {
    /// Sets the number of workers later messages report, 1 unless set. With
    /// automatic claiming on, a worker that is now free brings a claim.
    pub fn set_workers(&self, workers: u32) {
        let mut inner = self.lock();
        inner.workers = workers;
        inner.keep_claim();
    }

    /// Sets the step kinds the runner takes and the next `Hello` declares;
    /// commit, gates and push unless set.
    pub fn set_step_kinds(&self, kinds: impl IntoIterator<Item = StepKind>) {
        self.lock().step_kinds = kinds.into_iter().map(i32::from).collect();
    }

    /// Switches automatic claiming, off unless set. While it is on and a
    /// worker is free, the runner keeps one claim for one slot open on its
    /// stream, and claims again when it is answered, except by a refusal,
    /// after which it waits for the next accepted `Hello`.
    pub fn set_auto_claim(&self, on: bool) {
        let mut inner = self.lock();
        inner.auto_claim = on;
        inner.keep_claim();
    }
}
