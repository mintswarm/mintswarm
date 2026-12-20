//! The fake runner's work: the claims it makes and the assignments it takes.
//!
//! All of it is plain state under the runner's mutex, moved on only by a
//! received message or a call, so it needs no task of its own.

use std::time::SystemTime;

use super::{
    AttemptStatus, FakeRunner, Inner, RunnerAttempt, RunnerError, fenced_event, sha256_hex,
};
use crate::check::Receive as _;
use crate::fakes::scenarios::WorkStep;
use crate::runner::v1::{
    Assignment, AttemptOutcomeKind, AttemptStartFailed, AttemptStartFailedReason, AttemptStarted,
    Claim, ClaimResult, GateResult, Progress, StepKind, assignment, claim_result, connect_request,
    progress, runner_event,
};

/// The step kinds a runner declares unless set otherwise: the ones it
/// simulates.
pub(super) const DEFAULT_STEP_KINDS: [StepKind; 3] =
    [StepKind::Commit, StepKind::Gates, StepKind::Push];

/// The name of the gate a simulated gates step runs.
const FAKE_GATE: &str = "fake-gate";

/// The step the runner simulates for a `StepJob` of `kind`, if any.
fn simulated(kind: i32) -> Option<WorkStep> {
    match StepKind::try_from(kind) {
        Ok(StepKind::Commit) => Some(WorkStep::Commit),
        Ok(StepKind::Gates) => Some(WorkStep::Gates),
        _ => None,
    }
}

/// The fake head `attempt_id` commits on top of `previous`: a full commit id.
fn fake_head(attempt_id: &str, previous: Option<&str>) -> String {
    let mut head = sha256_hex(format!("{attempt_id} {}", previous.unwrap_or_default()).as_bytes());
    head.truncate(40);
    head
}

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
        if let Some(step) = step.and_then(simulated) {
            self.begin(attempt_id, step, at);
        }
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

    /// The running attempt `attempt_id`.
    fn running(&mut self, attempt_id: &str) -> Result<&mut RunnerAttempt, RunnerError> {
        self.attempts
            .get_mut(attempt_id)
            .filter(|attempt| attempt.status == AttemptStatus::Running)
            .ok_or_else(|| RunnerError::UnknownAttempt(attempt_id.to_owned()))
    }

    /// Puts the running attempt in `step`: a commit reaches its head at once,
    /// and gates report that they started.
    fn begin(&mut self, attempt_id: &str, step: WorkStep, at: SystemTime) {
        let Ok(attempt) = self.running(attempt_id) else {
            return;
        };
        attempt.step = Some(step);
        match step {
            WorkStep::Commit => {
                attempt.head = Some(fake_head(attempt_id, attempt.head.as_deref()));
            }
            WorkStep::Gates => self.progress(
                attempt_id,
                progress::Event::GateStarted(progress::GateStarted {
                    name: FAKE_GATE.to_owned(),
                }),
                at,
            ),
            WorkStep::Push => {}
        }
    }

    /// Finishes the attempt's step: a `StepJob` attempt ends succeeded, and a
    /// `StageJob` attempt runs on without a step.
    fn release(&mut self, attempt_id: &str, at: SystemTime) -> Result<(), RunnerError> {
        let attempt = self.running(attempt_id)?;
        let step_job = attempt.step_job;
        let step = attempt
            .step
            .take()
            .ok_or_else(|| RunnerError::WrongStep(attempt_id.to_owned()))?;
        if step == WorkStep::Gates {
            self.progress(
                attempt_id,
                progress::Event::GateFinished(progress::GateFinished {
                    name: FAKE_GATE.to_owned(),
                    result: GateResult::Passed.into(),
                }),
                at,
            );
        }
        if step_job {
            self.end(attempt_id, AttemptOutcomeKind::Succeeded, at);
        }
        Ok(())
    }

    /// Appends a `Progress` event of the attempt, fenced at its lease epoch.
    fn progress(&mut self, attempt_id: &str, event: progress::Event, at: SystemTime) {
        let Some(attempt) = self.attempts.get(attempt_id) else {
            return;
        };
        let event = fenced_event(
            &attempt.job_id,
            attempt_id,
            attempt.lease_epoch,
            at,
            runner_event::Body::Progress(Progress { event: Some(event) }),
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

    /// Begins the simulated `step` on the running `attempt_id`, which is in
    /// none. The step runs until [`release_step`](Self::release_step), or
    /// until the attempt ends. A commit reaches a new fake head at once, and
    /// gates report `gate_started`. The assignment of a `StepJob` begins its
    /// step by itself.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::UnknownAttempt`] for an attempt that is not
    /// running, or [`RunnerError::WrongStep`] for one that is in a step.
    pub fn start_step(&self, attempt_id: &str, step: WorkStep) -> Result<(), RunnerError> {
        let now = self.clock().now();
        let mut inner = self.lock();
        if inner.running(attempt_id)?.step.is_some() {
            return Err(RunnerError::WrongStep(attempt_id.to_owned()));
        }
        inner.begin(attempt_id, step, now);
        Ok(())
    }

    /// Finishes the step the running `attempt_id` is in. Gates report
    /// `gate_finished` as passed. The attempt of a `StepJob` then ends
    /// succeeded, with its head; any other runs on without a step.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::UnknownAttempt`] for an attempt that is not
    /// running, or [`RunnerError::WrongStep`] for one that is in no step.
    pub fn release_step(&self, attempt_id: &str) -> Result<(), RunnerError> {
        let now = self.clock().now();
        self.lock().release(attempt_id, now)
    }
}
