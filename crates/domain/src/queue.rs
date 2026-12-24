//! The retry rule of a queued job: the resolved retry settings of one job kind, [`Retries`],
//! what they decide after a counted failure, and the defaults `pipeline.retries`,
//! `queue.assignment_timeout` and `pipeline.affinity_grace` fall back to.
//!
//! They stay here because `mintswarm-config` resolves [`Retries`] and sits below
//! `mintswarm-proto`. The queue model itself, the queued job and its rules, the retry settings of
//! every kind and the `JobQueue` contract, lives in `mintswarm_proto::job::queue`.
//! `docs/architecture/job-queue.md` describes the model as a whole.

use std::time::Duration;

/// The number of failed attempts after which a stage escalates instead of running again (#3).
pub const ATTEMPT_CAP: u32 = 3;

/// The `backoff_seconds` of [`Retries::default`], the backoff `pipeline.retries` falls back to.
pub const DEFAULT_BACKOFF_SECONDS: u64 = 30;

/// The resolved retry settings of one job kind: the `pipeline.retries` pair, after the per-stage
/// override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retries {
    /// The counted failures after which the job escalates instead of running again.
    pub max_attempts: u32,
    /// The backoff after the first failure; it doubles with each further one.
    pub backoff_seconds: u64,
}

impl Default for Retries {
    /// The pair `pipeline.retries` falls back to: [`ATTEMPT_CAP`] attempts and a backoff of
    /// [`DEFAULT_BACKOFF_SECONDS`].
    fn default() -> Self {
        Self {
            max_attempts: ATTEMPT_CAP,
            backoff_seconds: DEFAULT_BACKOFF_SECONDS,
        }
    }
}

impl Retries {
    /// Whether a job with `attempts` counted failures has run out of retries.
    pub const fn exhausted(self, attempts: u32) -> bool {
        attempts >= self.max_attempts
    }

    /// The retry rule: what follows the `attempts`-th counted failure. Exhausted, the job
    /// escalates; otherwise it waits `backoff_seconds * 2^(attempts - 1)`, saturating, with
    /// `attempts` 0 read as 1.
    pub fn decide(self, attempts: u32) -> RetryDecision {
        if self.exhausted(attempts) {
            return RetryDecision::Escalate;
        }
        let doublings = attempts.max(1) - 1;
        let factor = 2u64.checked_pow(doublings).unwrap_or(u64::MAX);
        RetryDecision::Retry {
            delay: Duration::from_secs(self.backoff_seconds.saturating_mul(factor)),
        }
    }

    /// [`Retries::decide`] with the host's wait: a retry waits the larger of the backoff and
    /// `retry_after`, and an exhausted job escalates as it does without one.
    pub fn decide_after(self, attempts: u32, retry_after: Option<Duration>) -> RetryDecision {
        match self.decide(attempts) {
            RetryDecision::Retry { delay } => RetryDecision::Retry {
                delay: retry_after.map_or(delay, |wait| delay.max(wait)),
            },
            RetryDecision::Escalate => RetryDecision::Escalate,
            RetryDecision::Refuse => RetryDecision::Refuse,
        }
    }
}

/// Whether a failed attempt may be retried at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetryClass {
    /// The retry rule applies: the job runs again until its retries run out.
    #[default]
    Retryable,
    /// The job must never run again: the failure refuses it, whatever the retries left.
    Never,
}

/// What the retry rule decides after a counted failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDecision {
    /// Run again once `delay` has passed.
    Retry {
        /// The backoff.
        delay: Duration,
    },
    /// The retries ran out: a person must clear the job's escalation first.
    Escalate,
    /// The failure carried [`RetryClass::Never`]: the job is refused and never runs again,
    /// whatever the retries left.
    Refuse,
}

/// `queue.assignment_timeout` when absent: how long an assigned runner has to claim a job
/// before the assigner pass may move it to another runner.
pub const DEFAULT_ASSIGNMENT_TIMEOUT: Duration = Duration::from_secs(120);

/// `pipeline.affinity_grace` when absent: how long a bound job waits for its run's home runner,
/// once the assigner finds the home away, before the run may be reported as having lost it.
pub const DEFAULT_AFFINITY_GRACE: Duration = Duration::from_secs(15 * 60);

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Retries, RetryDecision};

    const RETRIES: Retries = Retries {
        max_attempts: 3,
        backoff_seconds: 30,
    };

    fn retry(seconds: u64) -> RetryDecision {
        RetryDecision::Retry {
            delay: Duration::from_secs(seconds),
        }
    }

    #[test]
    fn decide_after_with_no_wait_is_decide() {
        assert_eq!(RETRIES.decide_after(1, None), retry(30));
        assert_eq!(RETRIES.decide_after(2, None), RETRIES.decide(2));
    }

    #[test]
    fn a_shorter_wait_keeps_the_backoff() {
        assert_eq!(
            RETRIES.decide_after(2, Some(Duration::from_secs(10))),
            retry(60)
        );
    }

    #[test]
    fn a_longer_wait_replaces_the_backoff() {
        assert_eq!(
            RETRIES.decide_after(1, Some(Duration::from_secs(3600))),
            retry(3600)
        );
    }

    #[test]
    fn an_exhausted_job_escalates_whatever_the_wait() {
        assert_eq!(
            RETRIES.decide_after(3, Some(Duration::from_secs(3600))),
            RetryDecision::Escalate
        );
    }
}
