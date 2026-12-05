//! The retry rule of a queued job and its defaults: the domain side of the job queue's model,
//! whose rest, the job and interaction kinds among it, is tested in
//! `crates/proto/tests/job_queue.rs`.

#![cfg(test)]

use std::time::Duration;

use mintswarm_domain::job::ATTEMPT_CAP;
use mintswarm_domain::queue::{
    DEFAULT_ASSIGNMENT_TIMEOUT, DEFAULT_BACKOFF_SECONDS, Retries, RetryDecision,
};

const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

#[test]
fn backoff_doubles_per_attempt() {
    let delays: Vec<_> = (1..=4)
        .map(|n| {
            match (Retries {
                max_attempts: 10,
                backoff_seconds: 30,
            })
            .decide(n)
            {
                RetryDecision::Retry { delay } => delay.as_secs(),
                RetryDecision::Escalate => panic!("attempt {n} escalated"),
                RetryDecision::Refuse => panic!("attempt {n} refused"),
            }
        })
        .collect();
    assert_eq!(delays, [30, 60, 120, 240]);
    assert_eq!(
        RETRIES.decide(0),
        RetryDecision::Retry {
            delay: Duration::from_secs(30)
        },
        "attempt 0 is read as 1"
    );
}

#[test]
fn backoff_saturates() {
    let retries = Retries {
        max_attempts: u32::MAX,
        backoff_seconds: 30,
    };
    for n in [64, 65, 1_000, u32::MAX - 1] {
        assert_eq!(
            retries.decide(n),
            RetryDecision::Retry {
                delay: Duration::from_secs(u64::MAX)
            }
        );
    }
}

#[test]
fn retries_default_to_the_attempt_cap_and_thirty_seconds() {
    assert_eq!(
        Retries::default(),
        Retries {
            max_attempts: ATTEMPT_CAP,
            backoff_seconds: 30,
        }
    );
    assert_eq!(DEFAULT_BACKOFF_SECONDS, 30);
}

#[test]
fn the_assignment_timeout_defaults_to_two_minutes() {
    assert_eq!(DEFAULT_ASSIGNMENT_TIMEOUT, Duration::from_secs(120));
}
