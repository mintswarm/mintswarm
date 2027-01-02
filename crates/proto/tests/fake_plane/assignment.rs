//! The fake plane's assignments, dispatch and credential answers, over a raw
//! client: `assign` and `assign_work`, claims answered at once, the
//! step-kinds rule and its bypass, re-delivery on a replacing stream, and
//! fenced credential answers with held and armed push grants.
//!
//! Every response is read with `Stream::body`, under the hang guard and the
//! `ConnectResponse` receive check; every received `Assignment` also passes
//! `Assignment::receive`.

use std::time::Duration;

use mintswarm_proto::check::Receive;
use mintswarm_proto::fakes::plane::{AttemptState, SeededLease};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{
    Assignment, AttemptStarted, Claim, ClaimResult, CommitParameters, CredentialDenialReason,
    CredentialFence, CredentialRequest, CredentialResponse, CredentialTarget, FetchBinding,
    GateCommand, GatesParameters, Hello, LocationRole, LocationTarget, MemoryStoreTarget,
    OpenPullRequestBinding, PlaneAttemptState, PushBinding, StepJob, StepKind, assignment,
    claim_result, connect_request, credential_request, credential_response, credential_target,
    runner_event, step_job,
};

use super::super::memory_store;
use super::{Down, EPOCH, Fixture, RunningFakePlane, Stream, fixture, hello, job_event, plane};

/// The job most tests assign.
const JOB: &str = "job-1";

/// The attempt most tests assign.
const ATTEMPT: &str = "attempt-1";

/// A full commit id for push bindings.
const COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// A started frozen-clock fake with a stream whose `Hello` declares `kinds`.
async fn declaring(kinds: &[StepKind]) -> (Fixture, Stream) {
    let mut fake = fixture(plane().frozen_clock()).await;
    let (stream, _) = fake.accepted_with(hello_with(kinds)).await;
    (fake, stream)
}

fn hello_with(kinds: &[StepKind]) -> Hello {
    Hello {
        step_kinds: kinds.iter().map(|&kind| kind.into()).collect(),
        ..hello(EPOCH, 0, 0)
    }
}

fn claim_slots(request_id: &str, slots: u32) -> connect_request::Body {
    connect_request::Body::Claim(Claim {
        request_id: request_id.to_owned(),
        slots,
    })
}

fn commit_step() -> StepJob {
    StepJob {
        step: StepKind::Commit.into(),
        parameters: Some(step_job::Parameters::Commit(CommitParameters {
            message: "feat(core): commit the change".to_owned(),
        })),
        ..StepJob::default()
    }
}

fn gates_step() -> StepJob {
    StepJob {
        step: StepKind::Gates.into(),
        parameters: Some(step_job::Parameters::Gates(GatesParameters {
            gates: vec![GateCommand {
                name: "rust-test".to_owned(),
                command: "cargo nextest run".to_owned(),
                timeout_seconds: None,
            }],
        })),
        ..StepJob::default()
    }
}

/// The next message, which must be a `ClaimResult` for `request_id`.
async fn claim_result(stream: &mut Stream, request_id: &str) -> ClaimResult {
    match stream.body().await {
        Down::ClaimResult(result) => {
            assert_eq!(result.request_id, request_id);
            result
        }
        other => panic!("expected a ClaimResult, got {other:?}"),
    }
}

/// The next message's assignments, each passing `Assignment::receive`.
async fn assignments(stream: &mut Stream, request_id: &str) -> Vec<Assignment> {
    let result = claim_result(stream, request_id).await;
    assert_eq!(result.result, None, "the claim got assignments");
    result
        .assignments
        .into_iter()
        .map(|assignment| assignment.receive().unwrap())
        .collect()
}

/// The attempt id an assignment's work names.
fn attempt_of(assignment: &Assignment) -> &str {
    match &assignment.work {
        Some(assignment::Work::Stage(stage)) => &stage.attempt_id,
        Some(assignment::Work::Step(step)) => &step.attempt_id,
        None => panic!("the assignment has no work"),
    }
}

/// Asserts that the open claim `request_id` gets `no_work` only once the
/// claim wait has passed.
async fn no_work_after_the_wait(fake: &Fixture, stream: &mut Stream, request_id: &str) {
    stream.sync().await;
    fake.running.advance(Duration::from_secs(30)).await;
    let result = claim_result(stream, request_id).await;
    assert!(result.assignments.is_empty());
    assert!(matches!(
        result.result,
        Some(claim_result::Result::NoWork(_))
    ));
}

/// Reports `attempt_started` for `attempt_id` at `seq` and awaits its `Ack`.
async fn start(stream: &mut Stream, seq: u64, attempt_id: &str) {
    let started = runner_event::Body::Started(AttemptStarted {});
    stream.events(vec![job_event(seq, attempt_id, 1, started)]);
    assert_eq!(stream.ack().await, seq);
}

/// The repository the fake's project holds.
fn repo() -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::RepoKey("app".to_owned())),
    }
}

/// The project's memory store.
fn memory() -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::MemoryStore(MemoryStoreTarget {})),
    }
}

/// The project's location of `role`.
fn location(role: LocationRole) -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::Location(LocationTarget {
            role: role.into(),
        })),
    }
}

/// A request on `target`, fenced by `fence` when there is one.
fn unfenced_or(
    request_id: &str,
    target: CredentialTarget,
    fence: Option<CredentialFence>,
    binding: credential_request::Binding,
) -> connect_request::Body {
    connect_request::Body::CredentialRequest(CredentialRequest {
        request_id: request_id.to_owned(),
        target: Some(target),
        fence,
        binding: Some(binding),
    })
}

/// A request on the repository, fenced by `job_id`, [`ATTEMPT`] and `lease_epoch`.
fn request(
    request_id: &str,
    job_id: &str,
    lease_epoch: u64,
    binding: credential_request::Binding,
) -> connect_request::Body {
    let fence = CredentialFence {
        job_id: job_id.to_owned(),
        attempt_id: ATTEMPT.to_owned(),
        lease_epoch,
    };
    unfenced_or(request_id, repo(), Some(fence), binding)
}

fn push_binding() -> credential_request::Binding {
    credential_request::Binding::Push(PushBinding {
        branch: "mintswarm/1-change".to_owned(),
        commit: COMMIT.to_owned(),
        expected_remote_head: None,
        changes_bundle_sha256: super::DIGEST.to_owned(),
        memory_change: None,
    })
}

fn open_pull_request_binding() -> credential_request::Binding {
    credential_request::Binding::OpenPullRequest(OpenPullRequestBinding {
        head_branch: "mintswarm/1-change".to_owned(),
        base_branch: "main".to_owned(),
        head_commit: COMMIT.to_owned(),
    })
}

fn push(request_id: &str, lease_epoch: u64) -> connect_request::Body {
    request(request_id, JOB, lease_epoch, push_binding())
}

fn fetch(request_id: &str, job_id: &str, lease_epoch: u64) -> connect_request::Body {
    let binding = credential_request::Binding::Fetch(FetchBinding {});
    request(request_id, job_id, lease_epoch, binding)
}

/// The next message, which must be a `CredentialResponse` for `request_id`.
async fn credential(stream: &mut Stream, request_id: &str) -> credential_response::Result {
    match stream.body().await {
        Down::CredentialResponse(CredentialResponse {
            request_id: answered,
            result,
        }) => {
            assert_eq!(answered, request_id);
            result.unwrap()
        }
        other => panic!("expected a CredentialResponse, got {other:?}"),
    }
}

/// Asserts that the next message grants a credential expiring at
/// `expires_at` with `permission`.
async fn granted(stream: &mut Stream, request_id: &str, expires_at: Timestamp, permission: &str) {
    match credential(stream, request_id).await {
        credential_response::Result::Credential(found) => {
            assert_eq!(found.expires_at, Some(expires_at));
            assert_eq!(found.permissions, [permission]);
        }
        other => panic!("expected a credential, got {other:?}"),
    }
}

/// Asserts that the next message denies `request_id` for `reason`.
async fn denied(stream: &mut Stream, request_id: &str, reason: CredentialDenialReason) {
    match credential(stream, request_id).await {
        credential_response::Result::Denied(denied) => {
            assert_eq!(denied.reason(), reason);
        }
        other => panic!("expected a denial, got {other:?}"),
    }
}

/// Asserts that the next message denies `request_id` for a stale fence.
async fn stale(stream: &mut Stream, request_id: &str) {
    denied(stream, request_id, CredentialDenialReason::StaleFence).await;
}

fn in_300s(running: &RunningFakePlane) -> Timestamp {
    (running.now() + Duration::from_secs(300)).into()
}

#[tokio::test]
async fn assign_and_assign_work_go_out_in_one_claim_result() {
    let (fake, mut stream) = declaring(&[StepKind::Commit]).await;
    let runner = fake.runner_id.clone();

    fake.running.assign(&runner, JOB, ATTEMPT, 1);
    fake.running
        .assign_work(&runner, "job-2", "attempt-2", 1, commit_step());
    stream.send(claim_slots("claim-1", 2));

    let taken = assignments(&mut stream, "claim-1").await;
    assert_eq!(taken.len(), 2);
    match &taken[0].work {
        Some(assignment::Work::Stage(stage)) => {
            assert_eq!(
                (stage.job_id.as_str(), stage.attempt_id.as_str()),
                (JOB, ATTEMPT)
            );
        }
        other => panic!("expected a stage job first, got {other:?}"),
    }
    match &taken[1].work {
        Some(assignment::Work::Step(step)) => {
            assert_eq!(step.step(), StepKind::Commit);
            assert_eq!(step.attempt_id, "attempt-2");
        }
        other => panic!("expected a step job second, got {other:?}"),
    }
    let renewed = Timestamp::from(fake.running.now() + Duration::from_secs(60));
    for taken in &taken {
        assert_eq!(taken.attempt_number, 1);
        let lease = taken.lease.as_ref().unwrap();
        assert_eq!(
            (lease.epoch, lease.expires_at.as_ref()),
            (1, Some(&renewed))
        );
    }
}

#[tokio::test]
async fn assign_answers_an_open_claim_without_the_clock() {
    let (fake, mut stream) = declaring(&[]).await;
    let before = fake.running.now();
    stream.send(claim_slots("claim-1", 1));
    stream.sync().await;

    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);

    let taken = assignments(&mut stream, "claim-1").await;
    assert_eq!(taken.iter().map(attempt_of).collect::<Vec<_>>(), [ATTEMPT]);
    assert_eq!(fake.running.now(), before);
}

#[tokio::test]
async fn hooks_take_the_conformance_target_arguments() {
    let (fake, mut stream) = declaring(&[]).await;
    let assign: fn(&RunningFakePlane, &str, &str, &str, u64) = RunningFakePlane::assign;
    let grant: fn(&RunningFakePlane, &str, Duration) = RunningFakePlane::grant_push_credential;

    assign(&fake.running, &fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(claim_slots("claim-1", 1));
    let taken = assignments(&mut stream, "claim-1").await;
    assert_eq!(taken.iter().map(attempt_of).collect::<Vec<_>>(), [ATTEMPT]);

    grant(&fake.running, ATTEMPT, Duration::from_secs(300));
    stream.send(push("push-1", 1));
    granted(
        &mut stream,
        "push-1",
        in_300s(&fake.running),
        "contents: write",
    )
    .await;
}

#[tokio::test]
async fn undeclared_step_kind_is_not_dispatched() {
    let (fake, mut stream) = declaring(&[]).await;

    fake.running
        .assign_work(&fake.runner_id, JOB, ATTEMPT, 1, gates_step());
    stream.send(claim_slots("claim-1", 1));

    no_work_after_the_wait(&fake, &mut stream, "claim-1").await;
}

#[tokio::test]
async fn step_kinds_bypass_dispatches_it() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running
        .assign_work(&fake.runner_id, JOB, ATTEMPT, 1, gates_step());
    stream.send(claim_slots("claim-1", 1));
    stream.sync().await;

    fake.running.ignore_step_kinds(&fake.runner_id, true);

    let taken = assignments(&mut stream, "claim-1").await;
    match &taken[..] {
        [
            Assignment {
                work: Some(assignment::Work::Step(step)),
                ..
            },
        ] => assert_eq!(step.step(), StepKind::Gates),
        other => panic!("expected the gates step, got {other:?}"),
    }
}

#[tokio::test]
async fn work_behind_a_skipped_step_still_goes_out() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running
        .assign_work(&fake.runner_id, "job-2", "attempt-2", 1, gates_step());
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);

    stream.send(claim_slots("claim-1", 1));
    let taken = assignments(&mut stream, "claim-1").await;
    assert_eq!(taken.iter().map(attempt_of).collect::<Vec<_>>(), [ATTEMPT]);

    stream.send(claim_slots("claim-2", 1));
    stream.sync().await;
    fake.running.ignore_step_kinds(&fake.runner_id, true);
    let taken = assignments(&mut stream, "claim-2").await;
    assert_eq!(
        taken.iter().map(attempt_of).collect::<Vec<_>>(),
        ["attempt-2"],
        "the skipped gates step stayed queued"
    );
}

#[tokio::test]
async fn cleared_bypass_holds_an_undeclared_step_again() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.ignore_step_kinds(&fake.runner_id, true);
    fake.running
        .assign_work(&fake.runner_id, JOB, ATTEMPT, 1, gates_step());
    stream.send(claim_slots("claim-1", 1));
    assert_eq!(assignments(&mut stream, "claim-1").await.len(), 1);

    fake.running.ignore_step_kinds(&fake.runner_id, false);
    fake.running
        .assign_work(&fake.runner_id, "job-2", "attempt-2", 1, gates_step());
    stream.send(claim_slots("claim-2", 1));

    no_work_after_the_wait(&fake, &mut stream, "claim-2").await;
}

#[tokio::test]
async fn unstarted_attempt_is_redelivered_on_a_replacing_stream() {
    let (mut fake, mut first) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    first.send(claim_slots("claim-1", 1));
    assert_eq!(assignments(&mut first, "claim-1").await.len(), 1);

    let mut second = fake.accepted().await;
    second.send(claim_slots("claim-2", 1));

    let taken = assignments(&mut second, "claim-2").await;
    assert_eq!(taken.iter().map(attempt_of).collect::<Vec<_>>(), [ATTEMPT]);
}

#[tokio::test]
async fn started_attempt_is_not_redelivered() {
    let (mut fake, mut first) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    first.send(claim_slots("claim-1", 1));
    assert_eq!(assignments(&mut first, "claim-1").await.len(), 1);
    start(&mut first, 1, ATTEMPT).await;

    let mut second = fake.accepted().await;
    second.send(claim_slots("claim-2", 1));

    no_work_after_the_wait(&fake, &mut second, "claim-2").await;
}

#[tokio::test]
async fn repeated_assign_of_a_started_attempt_is_delivered() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(claim_slots("claim-1", 1));
    assert_eq!(assignments(&mut stream, "claim-1").await.len(), 1);
    start(&mut stream, 1, ATTEMPT).await;

    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(claim_slots("claim-2", 1));

    let taken = assignments(&mut stream, "claim-2").await;
    assert_eq!(taken.iter().map(attempt_of).collect::<Vec<_>>(), [ATTEMPT]);
    assert_eq!(
        fake.running.attempt(ATTEMPT).unwrap().state,
        AttemptState::Started
    );
}

#[tokio::test]
async fn new_attempt_of_a_running_job_is_delivered() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(claim_slots("claim-1", 1));
    assert_eq!(assignments(&mut stream, "claim-1").await.len(), 1);
    start(&mut stream, 1, ATTEMPT).await;

    fake.running.assign(&fake.runner_id, JOB, "attempt-2", 1);
    stream.send(claim_slots("claim-2", 1));

    let taken = assignments(&mut stream, "claim-2").await;
    assert_eq!(
        taken.iter().map(attempt_of).collect::<Vec<_>>(),
        ["attempt-2"]
    );
    assert_eq!(taken[0].attempt_number, 2);
}

#[tokio::test]
async fn held_push_request_is_answered_on_grant() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(push("push-1", 1));
    stream.sync().await;

    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));

    granted(
        &mut stream,
        "push-1",
        in_300s(&fake.running),
        "contents: write",
    )
    .await;
}

#[tokio::test]
async fn armed_grant_answers_a_push_request_at_once() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));

    stream.send(push("push-1", 1));

    granted(
        &mut stream,
        "push-1",
        in_300s(&fake.running),
        "contents: write",
    )
    .await;
}

#[tokio::test]
async fn grant_after_a_replacing_stream_arms_for_the_new_stream() {
    let (mut fake, mut first) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    first.send(push("push-1", 1));
    first.sync().await;
    let mut second = fake.accepted().await;

    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));
    second.send(push("push-2", 1));

    granted(
        &mut second,
        "push-2",
        in_300s(&fake.running),
        "contents: write",
    )
    .await;
}

#[tokio::test]
async fn fetch_at_the_current_lease_is_granted() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);

    stream.send(fetch("fetch-1", JOB, 1));

    let hour = Timestamp::from(fake.running.now() + Duration::from_secs(60 * 60));
    granted(&mut stream, "fetch-1", hour, "contents: read").await;
}

#[tokio::test]
async fn fenced_definitions_location_fetch_is_minted_under_the_lease() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    let fence = CredentialFence {
        job_id: JOB.to_owned(),
        attempt_id: ATTEMPT.to_owned(),
        lease_epoch: 1,
    };

    stream.send(unfenced_or(
        "fetch-1",
        location(LocationRole::Definitions),
        Some(fence),
        credential_request::Binding::Fetch(FetchBinding {}),
    ));

    let hour = Timestamp::from(fake.running.now() + Duration::from_secs(60 * 60));
    granted(&mut stream, "fetch-1", hour, "contents: read").await;
}

#[tokio::test]
async fn fenced_open_pull_request_is_granted_at_once() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);

    stream.send(request("pr-1", JOB, 1, open_pull_request_binding()));

    let hour = Timestamp::from(fake.running.now() + Duration::from_secs(60 * 60));
    granted(&mut stream, "pr-1", hour, "pull_requests: write").await;
}

#[tokio::test]
async fn unfenced_request_is_minted_at_once_by_intention() {
    let mut fake = fixture(plane().memory_store(memory_store()).frozen_clock()).await;
    let mut stream = fake.accepted().await;
    let hour = Timestamp::from(fake.running.now() + Duration::from_secs(60 * 60));

    for (id, binding, permission) in [
        (
            "fetch-1",
            credential_request::Binding::Fetch(FetchBinding {}),
            "contents: read",
        ),
        ("push-1", push_binding(), "contents: write"),
        ("pr-1", open_pull_request_binding(), "pull_requests: write"),
    ] {
        for target in [
            repo(),
            memory(),
            location(LocationRole::Definitions),
            location(LocationRole::Settings),
        ] {
            stream.send(unfenced_or(id, target, None, binding.clone()));
            granted(&mut stream, id, hour, permission).await;
        }
    }
}

#[tokio::test]
async fn memory_store_target_without_a_seeded_store_is_unknown() {
    let (_fake, mut stream) = declaring(&[]).await;

    let binding = credential_request::Binding::Fetch(FetchBinding {});
    stream.send(unfenced_or("fetch-1", memory(), None, binding));

    denied(
        &mut stream,
        "fetch-1",
        CredentialDenialReason::UnknownTarget,
    )
    .await;
}

#[tokio::test]
async fn lower_epoch_request_is_denied_stale_fence() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 2);

    stream.send(push("push-1", 1));
    stale(&mut stream, "push-1").await;

    stream.send(fetch("fetch-1", "job-2", 2));
    stale(&mut stream, "fetch-1").await;
}

#[tokio::test]
async fn held_push_request_is_denied_when_revoked() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(push("push-1", 1));
    stream.sync().await;

    assert!(fake.running.revoke_lease(ATTEMPT));

    stale(&mut stream, "push-1").await;
}

#[tokio::test]
async fn held_push_request_is_denied_when_regranted() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(push("push-1", 1));
    stream.sync().await;

    fake.seed(ATTEMPT, 2, None);

    stale(&mut stream, "push-1").await;
}

#[tokio::test]
async fn held_push_request_is_denied_after_its_lease_expires() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.send(push("push-1", 1));
    stream.sync().await;
    fake.running.advance(Duration::from_secs(61)).await;

    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));

    stale(&mut stream, "push-1").await;
}

#[tokio::test]
async fn armed_grant_does_not_survive_a_regrant() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));
    fake.seed(ATTEMPT, 2, None);

    stream.send(push("push-1", 2));
    stream.sync().await;
    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));

    granted(
        &mut stream,
        "push-1",
        in_300s(&fake.running),
        "contents: write",
    )
    .await;
}

#[tokio::test]
async fn revoke_discards_the_armed_grant_at_once() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));
    assert!(fake.running.revoke_lease(ATTEMPT));
    fake.seed(ATTEMPT, 1, None);

    stream.send(push("push-1", 1));
    stream.sync().await;
    fake.running
        .grant_push_credential(ATTEMPT, Duration::from_secs(300));

    granted(
        &mut stream,
        "push-1",
        in_300s(&fake.running),
        "contents: write",
    )
    .await;
}

#[tokio::test]
async fn seeded_lease_is_not_redelivered() {
    let mut fake = fixture(plane().frozen_clock()).await;
    fake.running.seed_lease(SeededLease {
        runner_id: fake.runner_id.clone(),
        job_id: JOB.to_owned(),
        attempt_id: ATTEMPT.to_owned(),
        lease_epoch: 1,
        state: PlaneAttemptState::Assigned,
        expires_at: None,
        outbox_epoch: None,
    });
    let mut stream = fake.accepted().await;

    stream.send(claim_slots("claim-1", 1));

    no_work_after_the_wait(&fake, &mut stream, "claim-1").await;
}

#[tokio::test]
async fn revoked_queued_assignment_is_not_dispatched() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    fake.running.revoke_lease(ATTEMPT);

    stream.send(claim_slots("claim-1", 1));

    no_work_after_the_wait(&fake, &mut stream, "claim-1").await;
}

#[tokio::test]
async fn expired_queued_assignment_is_not_dispatched() {
    let (fake, mut stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    stream.sync().await;
    fake.running.advance(Duration::from_secs(61)).await;

    stream.send(claim_slots("claim-1", 1));

    no_work_after_the_wait(&fake, &mut stream, "claim-1").await;
}

#[tokio::test]
async fn superseded_session_takes_no_work() {
    let (mut fake, mut first) = declaring(&[]).await;
    first.send(claim_slots("claim-1", 1));
    first.sync().await;
    let mut second = fake.accepted().await;

    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
    second.send(claim_slots("claim-2", 1));

    let taken = assignments(&mut second, "claim-2").await;
    assert_eq!(taken.iter().map(attempt_of).collect::<Vec<_>>(), [ATTEMPT]);
    assert!(matches!(first.body().await, Down::GoAway(_)));
    first.ends_ok().await;
}

#[tokio::test]
#[should_panic(expected = "above the assigned epoch")]
async fn assign_below_the_current_epoch_panics() {
    let (fake, _stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 2);

    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);
}

#[tokio::test]
#[should_panic(expected = "is held by runner")]
async fn assign_at_the_current_epoch_for_another_job_panics() {
    let (fake, _stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);

    fake.running.assign(&fake.runner_id, "job-2", ATTEMPT, 1);
}

#[tokio::test]
#[should_panic(expected = "is held by runner")]
async fn assign_at_the_current_epoch_for_another_runner_panics() {
    let (fake, _stream) = declaring(&[]).await;
    fake.running.assign(&fake.runner_id, JOB, ATTEMPT, 1);

    fake.running.assign("runner-other", JOB, ATTEMPT, 1);
}
