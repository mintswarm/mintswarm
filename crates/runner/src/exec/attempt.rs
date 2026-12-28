//! The attempt supervisor and the worker pool: each stage attempt runs as its own harness process
//! in a fresh tree with its job inputs, under a wall clock, a stall watch and one corrective
//! turn, and its outcome is recorded.
//!
//! [`run`] supervises one attempt, through any [`HarnessAdapter`]:
//!
//! 1. It prepares the tree from its [`TreeSource`], empties the harness directory, writes the
//!    input set fresh under `<tree>/.mintswarm/job/inputs/` and opens the tool directory from its
//!    [`ToolSource`].
//! 2. It records the attempt's row and its input manifest.
//! 3. It runs the first turn. Once the turn's process group is recorded, `AttemptStarted` is
//!    appended to the link outbox. A first launch or spawn that fails appends one
//!    `AttemptStartFailed` instead, ends the row as `failed`, and nothing else is appended.
//! 4. A reply the output rules refuse, from a run that succeeded and named its session, gets one
//!    corrective turn quoting the rule. A second fault, or a fault with no session to correct,
//!    is `invalid_output`; a corrective turn that cannot spawn is `failed`.
//! 5. It hashes the inputs again: each changed, removed or added path is one `Warning`.
//! 6. It records the outcome, the usage, the transcript blob and the output's sha256, and
//!    appends `Usage` and `AttemptOutcome`.
//!
//! The outcome is, in order: the supervisor's own stop (`timed_out`, `stalled`, or `cancelled`
//! on the pool's shutdown); `failed` when the corrective turn could not start; the transcript's
//! outcome when it did not succeed; `invalid_output` after a fault that was not corrected; and
//! `succeeded`. The transcript's own word for how the run ended is kept in the reason.
//!
//! [`WorkerPool`] runs at most `workers` attempts at once and recovers, on its start, the
//! attempts a runner left unfinished ([`recover`]).

mod inputs;
mod places;
mod pool;
mod recover;
mod sample;
#[cfg(test)]
mod tests;
mod turn;

use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mintswarm_config::StageFrontmatter;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{
    AttemptOutcome, AttemptOutcomeKind, AttemptStartFailed, AttemptStartFailedReason,
    AttemptStarted, RunnerEvent, Usage as UsageEvent, Warning, runner_event, usage,
};
use mintswarm_rules::output::{Capture, Fault, capture, check_expected};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::exec::store::{AttemptEnd, InputRow, NewAttempt, Store, StoreError, outcome_name};
use crate::harness::adapter::{HarnessAdapter, Launch, StageLaunch, Transcript};
use turn::{Stop, TurnEnd, TurnEvent, run_turn};

pub use inputs::{
    Change, INPUTS_DIR, InputError, InputFile, InputSet, Manifest, ManifestEntry, changes,
    inputs_dir,
};
pub use places::{
    OpenTools, PlaceError, Places, ServedTools, SnapshotTree, ToolSource, TreeSource,
};
pub use pool::WorkerPool;
pub use recover::{Recovery, boot_id, recover, start_time};
pub use turn::{CORRECTIVE_STDERR_LOG, STDERR_LOG};

/// The thresholds and waits of the supervision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorSettings {
    /// How long a group may be quiet before a stall is suspected.
    pub suspect_after: Duration,
    /// How much longer it may stay quiet after the suspicion before it is stopped as stalled.
    pub grace: Duration,
    /// How often the group is sampled.
    pub sample_every: Duration,
    /// How long the leader has to exit after the interrupt, before SIGTERM.
    pub interrupt_wait: Duration,
    /// How long the leader has to exit after SIGTERM, before SIGKILL.
    pub term_wait: Duration,
    /// How many bytes of standard error are kept.
    pub stderr_cap: usize,
}

impl Default for SupervisorSettings {
    /// Suspicion after 10 minutes of quiet and a stall after 20 more, a sample every 30 s, 10 s
    /// after the interrupt and 10 s after SIGTERM, and 64 KiB of standard error.
    fn default() -> SupervisorSettings {
        SupervisorSettings {
            suspect_after: Duration::from_secs(10 * 60),
            grace: Duration::from_secs(20 * 60),
            sample_every: Duration::from_secs(30),
            interrupt_wait: Duration::from_secs(10),
            term_wait: Duration::from_secs(10),
            stderr_cap: 64 * 1024,
        }
    }
}

/// One attempt to run.
#[derive(Clone, Debug)]
pub struct AttemptSpec {
    /// The attempt's id.
    pub attempt_id: String,
    /// The job it belongs to.
    pub job_id: String,
    /// The lease epoch its events are fenced by; 0 for a standalone runner.
    pub lease_epoch: u64,
    /// The step it runs.
    pub step: String,
    /// Its number within the step, from 1.
    pub n: u32,
    /// The harness's name, such as `claude`, as the attempt row records it.
    pub harness: String,
    /// The stage's frontmatter.
    pub frontmatter: StageFrontmatter,
    /// The stage's body, with its fragments spliced in.
    pub body: String,
    /// The project instructions.
    pub instructions: String,
    /// The prompt of the first turn.
    pub prompt: String,
    /// The model, when it overrides the stage's tier.
    pub model: Option<String>,
    /// The effort, when one is set.
    pub effort: Option<String>,
    /// The turn limit, when one is set.
    pub max_turns: Option<u32>,
    /// The job inputs, written fresh for the attempt.
    pub inputs: InputSet,
    /// The artefact the stage returns.
    pub artefact: ArtefactKind,
    /// The stage round.
    pub round: u32,
    /// The attempt's wall clock, shared by both turns.
    pub wall_clock: Duration,
}

/// How an attempt ended.
#[derive(Clone, Debug, PartialEq)]
pub struct AttemptReport {
    /// Its outcome.
    pub outcome: AttemptOutcomeKind,
    /// Why it ended so.
    pub reason: String,
    /// The captured document, when it succeeded.
    pub capture: Option<Capture>,
    /// The last turn's transcript; `None` when no turn started.
    pub transcript: Option<Transcript>,
    /// The turns that started: 0, 1 or 2.
    pub turns: u32,
    /// How the inputs differed after the attempt.
    pub changes: Vec<Change>,
}

/// Why an attempt could not be supervised to its end.
#[derive(Debug, thiserror::Error)]
pub enum AttemptError {
    /// The tree or the tool directory could not be prepared.
    #[error(transparent)]
    Places(#[from] PlaceError),
    /// The inputs or the harness directory could not be written.
    #[error(transparent)]
    Inputs(#[from] InputError),
    /// The store could not record the attempt.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The pool is shutting down and starts no attempt.
    #[error("the worker pool is shutting down")]
    ShutDown,
}

/// A link event of the attempt `attempt_id` of `job_id`, at `at`.
pub(crate) fn link_event(
    job_id: &str,
    attempt_id: &str,
    lease_epoch: u64,
    at: SystemTime,
    body: runner_event::Body,
) -> RunnerEvent {
    RunnerEvent {
        seq: 0,
        at: Some(Timestamp::from(at)),
        job_id: job_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_epoch,
        body: Some(body),
    }
}

/// What the supervisor shares with every attempt it runs.
struct Supervisor<'a> {
    spec: &'a AttemptSpec,
    store: &'a Mutex<Store>,
    adapter: &'a dyn HarnessAdapter,
    settings: &'a SupervisorSettings,
    shutdown: &'a watch::Receiver<bool>,
}

/// What a turn's run tells about the attempt.
enum Judged {
    /// The attempt ends with this outcome and reason.
    Ended(AttemptOutcomeKind, String),
    /// The reply was captured.
    Captured(Box<Capture>),
    /// The reply broke an output rule.
    Fault(Fault),
}

/// Supervises one attempt of `spec` from its preparation to its recorded outcome; see the
/// module doc. An error means that the runner could not prepare or record it; an attempt that
/// failed is a report.
pub async fn run(
    spec: &AttemptSpec,
    tree: &dyn TreeSource,
    tools: &dyn ToolSource,
    store: &Mutex<Store>,
    adapter: &dyn HarnessAdapter,
    settings: &SupervisorSettings,
    shutdown: &watch::Receiver<bool>,
) -> Result<AttemptReport, AttemptError> {
    let supervisor = Supervisor {
        spec,
        store,
        adapter,
        settings,
        shutdown,
    };
    supervisor.run(tree, tools).await
}

impl Supervisor<'_> {
    /// Runs `f` on the store.
    fn with_store<T>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut store)
    }

    /// A link event of this attempt, now.
    fn event(&self, body: runner_event::Body) -> RunnerEvent {
        link_event(
            &self.spec.job_id,
            &self.spec.attempt_id,
            self.spec.lease_epoch,
            SystemTime::now(),
            body,
        )
    }

    async fn run(
        &self,
        tree: &dyn TreeSource,
        tools: &dyn ToolSource,
    ) -> Result<AttemptReport, AttemptError> {
        let spec = self.spec;
        let places = tree.prepare()?;
        inputs::remove_all(&places.harness_dir)?;
        inputs::make_dir(&places.harness_dir)?;
        let manifest = spec.inputs.write_fresh(&places.tree)?;
        let tool_dir = tools.open(&spec.attempt_id)?;

        let rows: Vec<InputRow> = manifest
            .files
            .iter()
            .map(|(path, entry)| InputRow {
                path: path.clone(),
                sha256: entry.sha256.clone(),
                source: entry.source.clone(),
            })
            .collect();
        self.with_store(|store| {
            store.transaction(|tx| {
                tx.start_attempt(&NewAttempt {
                    attempt_id: spec.attempt_id.clone(),
                    job_id: spec.job_id.clone(),
                    step: spec.step.clone(),
                    n: spec.n,
                    harness: spec.harness.clone(),
                    model: spec.model.clone(),
                    effort: spec.effort.clone(),
                    lease_epoch: spec.lease_epoch,
                })?;
                tx.record_inputs(&spec.job_id, &spec.attempt_id, &rows)
            })
        })?;

        let supervised = self.supervise(&places, &manifest, tool_dir).await;
        if supervised.is_err() {
            self.abandon();
        }
        supervised
    }

    /// Runs the turns of an attempt whose row is recorded, and records how it ended.
    async fn supervise(
        &self,
        places: &Places,
        manifest: &Manifest,
        tool_dir: Box<dyn OpenTools>,
    ) -> Result<AttemptReport, AttemptError> {
        let spec = self.spec;
        let stage = StageLaunch {
            frontmatter: spec.frontmatter.clone(),
            body: spec.body.clone(),
            instructions: spec.instructions.clone(),
            prompt: spec.prompt.clone(),
            model: spec.model.clone(),
            effort: spec.effort.clone(),
            max_turns: spec.max_turns,
            worktree: places.tree.clone(),
            harness_dir: places.harness_dir.clone(),
            tool_dir: tool_dir.path().to_path_buf(),
        };
        let first_launch = match self.adapter.launch(&stage) {
            Ok(launch) => launch,
            Err(error) => return self.start_failed(error.to_string()),
        };
        let deadline = Instant::now() + spec.wall_clock;
        let first = match self
            .turn(&first_launch, deadline, &places.harness_dir, true)
            .await?
        {
            Ok(first) => first,
            Err(error) => {
                return self.start_failed(format!(
                    "cannot spawn {}: {error}",
                    first_launch.program.display()
                ));
            }
        };

        let mut turns = vec![first];
        let (outcome, reason, captured) = match self.judge(&turns[0]) {
            Judged::Ended(kind, reason) => (kind, reason, None),
            Judged::Captured(captured) => (
                AttemptOutcomeKind::Succeeded,
                String::new(),
                Some(*captured),
            ),
            Judged::Fault(fault) => match turns[0].transcript.session_id.clone() {
                None => (
                    AttemptOutcomeKind::InvalidOutput,
                    format!(
                        "the reply breaks {} and the harness named no session to correct: {}",
                        fault.rule, fault.fault
                    ),
                    None,
                ),
                Some(session) => {
                    let launch = self
                        .adapter
                        .correct(&first_launch, &session, &fault.explain());
                    match self
                        .turn(&launch, deadline, &places.harness_dir, false)
                        .await?
                    {
                        Err(error) => (
                            AttemptOutcomeKind::Failed,
                            format!(
                                "the corrective turn could not start: cannot spawn {}: {error}",
                                launch.program.display()
                            ),
                            None,
                        ),
                        Ok(second) => {
                            let judged = self.judge(&second);
                            turns.push(second);
                            match judged {
                                Judged::Ended(kind, reason) => (kind, reason, None),
                                Judged::Captured(captured) => (
                                    AttemptOutcomeKind::Succeeded,
                                    String::new(),
                                    Some(*captured),
                                ),
                                Judged::Fault(again) => (
                                    AttemptOutcomeKind::InvalidOutput,
                                    format!(
                                        "the corrected reply still breaks {}: {}",
                                        again.rule, again.fault
                                    ),
                                    None,
                                ),
                            }
                        }
                    }
                }
            },
        };
        drop(tool_dir);

        let changes = changes(&places.tree, manifest);
        self.finish(&turns, outcome, &reason, captured.as_ref(), &changes)?;
        Ok(AttemptReport {
            outcome,
            reason,
            capture: captured,
            transcript: turns.last().map(|turn| turn.transcript.clone()),
            turns: u32::try_from(turns.len()).unwrap_or(u32::MAX),
            changes,
        })
    }

    /// Ends the row of an attempt the runner could not record to its end as `failed`, once its
    /// group is gone: every turn has killed its group and reaped its leader by then. A row left
    /// unfinished would keep a pgid that a later restart could kill in another group. A store
    /// that fails again leaves the row as it is.
    fn abandon(&self) {
        let ended = self.with_store(|store| {
            store.end_attempt(
                &self.spec.attempt_id,
                &AttemptEnd {
                    outcome: AttemptOutcomeKind::Failed,
                    session_id: None,
                    output_sha256: None,
                    transcript_blob: None,
                },
            )
        });
        if let Err(error) = ended {
            tracing::warn!(
                attempt = %self.spec.attempt_id,
                error = %error,
                "an attempt the runner could not record stays unfinished"
            );
        }
    }

    /// Runs one turn, recording its group, and on the first turn `AttemptStarted`, as soon as it
    /// is spawned, and a stall suspicion as a `Warning`. The inner error is a failed spawn.
    async fn turn(
        &self,
        launch: &Launch,
        deadline: Instant,
        harness_dir: &Path,
        first: bool,
    ) -> Result<std::io::Result<TurnEnd>, StoreError> {
        let mut failed: Option<StoreError> = None;
        let mut on_event = |event: TurnEvent<'_>| {
            let recorded = match event {
                TurnEvent::Group(group) => self.with_store(|store| {
                    store.transaction(|tx| {
                        tx.set_attempt_group(&self.spec.attempt_id, group)?;
                        if first {
                            tx.append_link_event(
                                &self.event(runner_event::Body::Started(AttemptStarted {})),
                            )?;
                        }
                        Ok(())
                    })
                }),
                TurnEvent::Suspect(quiet) => self.with_store(|store| {
                    store
                        .append_link_event(&self.event(runner_event::Body::Warning(Warning {
                            message: format!(
                                "the harness has shown no CPU, I/O or output for {} s; a stall \
                                 is suspected",
                                quiet.as_secs()
                            ),
                        })))
                        .map(|_| ())
                }),
            };
            if let Err(error) = recorded {
                failed.get_or_insert(error);
            }
        };
        let ended = run_turn(
            self.adapter,
            launch,
            deadline,
            self.settings,
            self.shutdown,
            &harness_dir.join(if first {
                turn::STDERR_LOG
            } else {
                turn::CORRECTIVE_STDERR_LOG
            }),
            &mut on_event,
        )
        .await;
        match failed {
            Some(error) => Err(error),
            None => Ok(ended),
        }
    }

    /// What `turn` tells about the attempt; see the module doc for the order.
    fn judge(&self, turn: &TurnEnd) -> Judged {
        let transcript = &turn.transcript;
        let said = transcript
            .terminal_reason
            .as_deref()
            .map(|word| format!("; the harness reported {word}"))
            .unwrap_or_default();
        if let Some(stop) = turn.stop {
            let (kind, reason) = match stop {
                Stop::TimedOut => (
                    AttemptOutcomeKind::TimedOut,
                    format!(
                        "the wall clock of {} s ran out",
                        self.spec.wall_clock.as_secs_f64()
                    ),
                ),
                Stop::Stalled => (
                    AttemptOutcomeKind::Stalled,
                    format!(
                        "the harness showed no CPU, I/O or output for {} s",
                        (self.settings.suspect_after + self.settings.grace).as_secs_f64()
                    ),
                ),
                Stop::Cancelled => (
                    AttemptOutcomeKind::Cancelled,
                    "the worker pool shut down".to_owned(),
                ),
            };
            return Judged::Ended(kind, format!("{reason}{said}"));
        }
        if transcript.outcome != AttemptOutcomeKind::Succeeded {
            return Judged::Ended(
                transcript.outcome,
                format!(
                    "the run ended as {}{said}",
                    outcome_name(transcript.outcome)
                ),
            );
        }
        let path = format!(".mintswarm/job/outputs/{}.md", self.spec.artefact.as_str());
        let reply = transcript.final_reply.as_deref().unwrap_or_default();
        let captured = capture(reply, self.spec.round, &path).and_then(|captured| {
            check_expected(&captured.outcome, self.spec.artefact).map(|()| captured)
        });
        match captured {
            Ok(captured) => Judged::Captured(Box::new(captured)),
            Err(fault) => Judged::Fault(fault),
        }
    }

    /// Ends the row as `failed` and appends one `AttemptStartFailed` with `detail`.
    fn start_failed(&self, detail: String) -> Result<AttemptReport, AttemptError> {
        self.with_store(|store| {
            store.transaction(|tx| {
                tx.end_attempt(
                    &self.spec.attempt_id,
                    &AttemptEnd {
                        outcome: AttemptOutcomeKind::Failed,
                        session_id: None,
                        output_sha256: None,
                        transcript_blob: None,
                    },
                )?;
                tx.append_link_event(&self.event(runner_event::Body::StartFailed(
                    AttemptStartFailed {
                        reason: AttemptStartFailedReason::Unsupported.into(),
                        detail: detail.clone(),
                    },
                )))?;
                Ok(())
            })
        })?;
        Ok(AttemptReport {
            outcome: AttemptOutcomeKind::Failed,
            reason: detail,
            capture: None,
            transcript: None,
            turns: 0,
            changes: Vec::new(),
        })
    }

    /// Records the end of an attempt whose first turn started: the input warnings, the row's
    /// outcome, the usage rows and event, and the outcome event.
    fn finish(
        &self,
        turns: &[TurnEnd],
        outcome: AttemptOutcomeKind,
        reason: &str,
        captured: Option<&Capture>,
        changes: &[Change],
    ) -> Result<(), StoreError> {
        let stdout: Vec<u8> = turns
            .iter()
            .flat_map(|turn| turn.stdout.iter().copied())
            .collect();
        let usages: Vec<(Tokens, f64)> = turns
            .iter()
            .filter_map(|turn| turn.transcript.usage)
            .map(|usage| (usage.tokens, usage.cost_usd))
            .collect();
        let session_id = turns
            .iter()
            .rev()
            .find_map(|turn| turn.transcript.session_id.clone());
        let output_sha256 = captured
            .and_then(|captured| captured.outcome.outputs.first())
            .map(|output| output.sha256.clone());
        self.with_store(|store| {
            let transcript_blob = if stdout.is_empty() {
                None
            } else {
                Some(store.put_blob(&stdout)?)
            };
            store.transaction(|tx| {
                for change in changes {
                    tx.append_link_event(&self.event(runner_event::Body::Warning(Warning {
                        message: format!(
                            "the job input {}/{} was {} by the harness",
                            INPUTS_DIR.join("/"),
                            change.path(),
                            change.verb()
                        ),
                    })))?;
                }
                tx.end_attempt(
                    &self.spec.attempt_id,
                    &AttemptEnd {
                        outcome,
                        session_id: session_id.clone(),
                        output_sha256: output_sha256.clone(),
                        transcript_blob: transcript_blob.clone(),
                    },
                )?;
                for (seq, (tokens, cost)) in (1..).zip(&usages) {
                    tx.record_usage(&self.spec.attempt_id, seq, tokens, *cost)?;
                }
                if !usages.is_empty() {
                    tx.append_link_event(&self.event(runner_event::Body::Usage(UsageEvent {
                        cost: Some(usage::Cost {
                            amount: usages.iter().map(|(_, cost)| cost).sum(),
                            currency: "USD".to_owned(),
                            basis: "reported".to_owned(),
                        }),
                        limits: Vec::new(),
                        source: self.spec.harness.clone(),
                        observed_at: Some(Timestamp::from(SystemTime::now())),
                    })))?;
                }
                tx.append_link_event(&self.event(runner_event::Body::Outcome(AttemptOutcome {
                    kind: outcome.into(),
                    reason: reason.to_owned(),
                    head: None,
                })))?;
                Ok(())
            })
        })
    }
}
