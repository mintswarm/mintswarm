//! The wire checks: one [`Receive`] impl for each top-level `runner/v1`
//! message that a runner or the plane receives, stopping at the first
//! violation. A field these checks do not name is free.
//!
//! `HelloAccepted`, `HelloRejected`, `Directive` and `Credential` have their
//! own impls too, beside `Assignment`: they are what a `PlaneLink` returns,
//! outside any envelope, and the conformance suite checks each of them.

use super::sources::source_refs;
use super::{At, Receive, ReceiveError, Rule, full_name, stage};
use crate::job::v1::{
    ItemRule, ItemRuleEffect, ItemRuleKind, PermissionAcknowledgement, PermissionAnswer,
    PermissionAnswered, PermissionDecision, PermissionRequest, ShellRedirectionOperator, item_rule,
    permission_acknowledgement, permission_request,
};
use crate::runner::v1::{
    ArtefactKind, Assignment, AttemptStartFailedReason, AuthenticateRequest, AuthenticateResponse,
    BlobPurpose, Checkpoint, ClaimRefusalReason, ClaimResult, ConnectRequest, ConnectResponse,
    Credential, CredentialDenialReason, CredentialRequest, CredentialResponse, Directive,
    DirectiveDisposition, GateResult, GetBlobRequest, GetBlobResponse, GoAwayReason, GoodbyeReason,
    Harness, HeldAttempt, Hello, HelloAccepted, HelloAck, HelloRejected, HelloRejectionStatus,
    InputRef, KeepRoundKind, LocationRole, MemoryApprovalMode, MemoryAssessed,
    MemoryAssessmentOutcome, MemoryChange, MemoryChangeKind, MemoryProvenance, MemoryStoreLocation,
    PlaneAttemptState, ProbeResult, ProjectLocation, ProjectRepository, PutBlobRequest,
    PutBlobResponse, QuestionSetAcknowledgement, QuestionSetRefusal, QuestionSetRequest,
    RegisterRequest, RegisterResponse, RunnerEvent, RunnerMode, RunnerState, StageJob,
    StatBlobsRequest, StatBlobsResponse, StepJob, StepKind, SuspendReason, assignment,
    claim_result, connect_request, connect_response, credential_request, credential_response,
    credential_target, directive, get_blob_response, hello_ack, lease_state, memory_provenance,
    permission_change_file, probe_result, progress, put_blob_request, question_set_acknowledgement,
    runner_event, step_job,
};

/// Implements [`Receive`] for `$message` through `$check`, which checks a
/// borrowed message from the top.
macro_rules! receive {
    ($($message:ty => $check:ident;)*) => {$(
        impl Receive for $message {
            type Error = ReceiveError;

            fn receive(self) -> Result<Self, ReceiveError> {
                let name = full_name::<Self>();
                $check(&At::root(&name), &self)?;
                Ok(self)
            }
        }
    )*};
}

receive! {
    RegisterRequest => register_request;
    AuthenticateRequest => authenticate_request;
    StatBlobsRequest => stat_blobs_request;
    PutBlobRequest => put_blob_request;
    GetBlobRequest => get_blob_request;
    ConnectRequest => connect_request;
    RegisterResponse => register_response;
    AuthenticateResponse => authenticate_response;
    StatBlobsResponse => stat_blobs_response;
    PutBlobResponse => put_blob_response;
    GetBlobResponse => get_blob_response;
    ConnectResponse => connect_response;
    Assignment => assignment_alone;
    HelloAccepted => hello_accepted;
    HelloRejected => hello_rejected;
    Directive => directive;
    Credential => credential;
}

type Checked = Result<(), ReceiveError>;

// Received by the plane.

fn register_request(at: &At<'_>, m: &RegisterRequest) -> Checked {
    at.secret("registration_token", &m.registration_token)?;
    at.non_empty("public_key", &m.public_key)?;
    let entries = m.repositories.iter().map(|r| (&*r.repo_key, &*r.remote));
    repositories(at, "repositories", entries)?;
    at.text("runner_version", &m.runner_version)
}

fn authenticate_request(at: &At<'_>, m: &AuthenticateRequest) -> Checked {
    at.text("client_assertion_type", &m.client_assertion_type)?;
    at.secret("client_assertion", &m.client_assertion)
}

fn stat_blobs_request(at: &At<'_>, m: &StatBlobsRequest) -> Checked {
    at.non_empty("sha256", &m.sha256)?;
    at.sha256_each("sha256", &m.sha256)
}

fn put_blob_request(at: &At<'_>, m: &PutBlobRequest) -> Checked {
    match at.present("part", &m.part)? {
        put_blob_request::Part::Header(header) => {
            let at = at.child("part.header");
            at.sha256("sha256", &header.sha256)?;
            blob_fence(&at, &header.attempt_id, header.lease_epoch)?;
            at.required::<BlobPurpose>("purpose", header.purpose)?;
            Ok(())
        }
        put_blob_request::Part::Chunk(_) => Ok(()),
    }
}

fn get_blob_request(at: &At<'_>, m: &GetBlobRequest) -> Checked {
    at.sha256("sha256", &m.sha256)?;
    at.id("attempt_id", &m.attempt_id)?;
    at.non_zero("lease_epoch", m.lease_epoch)?;
    at.required::<BlobPurpose>("purpose", m.purpose)?;
    Ok(())
}

fn connect_request(at: &At<'_>, m: &ConnectRequest) -> Checked {
    use connect_request::Body;
    let Some(body) = &m.body else {
        return Err(at.fail("body", Rule::NoBody));
    };
    match body {
        Body::Hello(hello) => self::hello(&at.child("body.hello"), hello),
        Body::Claim(claim) => {
            let at = at.child("body.claim");
            at.id("request_id", &claim.request_id)?;
            at.non_zero("slots", claim.slots.into())
        }
        Body::CancelClaim(cancel) => at
            .child("body.cancel_claim")
            .id("request_id", &cancel.request_id),
        Body::Heartbeat(heartbeat) => {
            let at = at.child("body.heartbeat");
            at.required::<RunnerState>("state", heartbeat.state)?;
            at.present("load", &heartbeat.load)?;
            held_attempts(&at, "held", &heartbeat.held)?;
            at.sha256("capabilities_digest", &heartbeat.capabilities_digest)?;
            for (index, job_id) in heartbeat.suspended_kept.iter().enumerate() {
                at.item("suspended_kept", index).id("", job_id)?;
            }
            for (index, limit) in heartbeat.budget.iter().enumerate() {
                at.item("budget", index).text("name", &limit.name)?;
            }
            Ok(())
        }
        Body::Events(batch) => {
            let at = at.child("body.events");
            at.non_empty("events", &batch.events)?;
            for (index, event) in batch.events.iter().enumerate() {
                runner_event(&at.item("events", index), event)?;
            }
            Ok(())
        }
        Body::Reauthenticate(reauthenticate) => at
            .child("body.reauthenticate")
            .secret("access_token", &reauthenticate.access_token),
        Body::Capabilities(update) => {
            let at = at.child("body.capabilities");
            probe_results(&at, &update.capabilities)?;
            harnesses(&at, &update.harnesses)
        }
        Body::CredentialRequest(request) => {
            credential_request(&at.child("body.credential_request"), request)
        }
        Body::Telemetry(telemetry) => {
            // The OTLP content is left to the receiver.
            at.child("body.telemetry")
                .present("metrics", &telemetry.metrics)?;
            Ok(())
        }
        Body::Goodbye(goodbye) => {
            at.child("body.goodbye")
                .required::<GoodbyeReason>("reason", goodbye.reason)?;
            Ok(())
        }
        Body::HeadPushed(pushed) => {
            let at = at.child("body.head_pushed");
            at.id("request_id", &pushed.request_id)?;
            at.repo_key("repo_key", &pushed.repo_key)?;
            at.branch("branch", &pushed.branch)?;
            at.commit("previous_head", &pushed.previous_head)?;
            at.commit("head", &pushed.head)
        }
        Body::PermissionRequest(request) => {
            permission_request(&at.child("body.permission_request"), request)
        }
        Body::QuestionSetRequest(request) => {
            question_set_request(&at.child("body.question_set_request"), request)
        }
        Body::MemoryAssessed(assessed) => {
            memory_assessed(&at.child("body.memory_assessed"), assessed)
        }
    }
}

/// The range of a memory assessment's score, which a `MemoryAssessed`
/// threshold shares.
const MEMORY_SCORE_RANGE: std::ops::RangeInclusive<i32> = -100..=100;

/// A memory assessment report: its request and attempt ids, the store, a
/// whole memory change and provenance, the mode, a threshold within the
/// score's range, the outcome, the hard triggers as text, the definitions
/// commit and the document's sha256. Its usage is free.
fn memory_assessed(at: &At<'_>, m: &MemoryAssessed) -> Checked {
    at.id("request_id", &m.request_id)?;
    at.present("store", &m.store)?;
    memory_change(&at.child("change"), at.present("change", &m.change)?)?;
    memory_provenance(
        &at.child("provenance"),
        at.present("provenance", &m.provenance)?,
    )?;
    at.required::<MemoryApprovalMode>("mode", m.mode)?;
    if !MEMORY_SCORE_RANGE.contains(&m.threshold) {
        return Err(at.fail("threshold", Rule::OutOfRange));
    }
    for (index, trigger) in m.hard_triggers.iter().enumerate() {
        at.item("hard_triggers", index).text("", trigger)?;
    }
    at.required::<MemoryAssessmentOutcome>("outcome", m.outcome)?;
    at.commit("definitions_commit", &m.definitions_commit)?;
    at.id("attempt_id", &m.attempt_id)?;
    at.sha256("document_sha256", &m.document_sha256)
}

/// A memory change: a known kind, a path and the subject's sha256.
fn memory_change(at: &At<'_>, m: &MemoryChange) -> Checked {
    at.required::<MemoryChangeKind>("kind", m.kind)?;
    at.text("path", &m.path)?;
    at.sha256("text_sha256", &m.text_sha256)
}

/// A memory provenance: one source, a job's with its id, step and pinned
/// commit, and a person's with a login.
fn memory_provenance(at: &At<'_>, m: &MemoryProvenance) -> Checked {
    use memory_provenance::Source;
    match at.present("source", &m.source)? {
        Source::Session(_) => Ok(()),
        Source::Job(job) => {
            let at = at.child("source.job");
            at.id("job_id", &job.job_id)?;
            at.text("step", &job.step)?;
            at.commit("pin", &job.pin)
        }
        Source::Person(person) => at.child("source.person").text("login", &person.login),
    }
}

/// A question-set request: its request id and fence, the agent, and at least
/// one question. The questions' own rules are not wire rules: the plane
/// answers a breach of them with the violations, so the agent corrects them.
fn question_set_request(at: &At<'_>, m: &QuestionSetRequest) -> Checked {
    at.id("request_id", &m.request_id)?;
    at.id("job_id", &m.job_id)?;
    at.id("attempt_id", &m.attempt_id)?;
    at.non_zero("lease_epoch", m.lease_epoch)?;
    at.text("agent", &m.agent)?;
    at.non_empty("questions", &m.questions)
}

/// A permission request: its request id and fence, the agent, the command's
/// digest and trace, and one command case that matches `redacted`. A
/// redacted request carries no suggestion and no argv.
fn permission_request(at: &At<'_>, m: &PermissionRequest) -> Checked {
    use permission_request::Command;
    at.id("request_id", &m.request_id)?;
    at.id("job_id", &m.job_id)?;
    at.id("attempt_id", &m.attempt_id)?;
    at.non_zero("lease_epoch", m.lease_epoch)?;
    at.text("agent", &m.agent)?;
    at.sha256("command_sha256", &m.command_sha256)?;
    at.text("trace", &m.trace)?;
    let command = at.present("command", &m.command)?;
    let case = match command {
        Command::Commands(_) => "commands",
        Command::UnclassifiedText(_) => "unclassified_text",
        Command::RedactedText(_) => "redacted_text",
    };
    let redacted_case = matches!(command, Command::RedactedText(_));
    if m.redacted != redacted_case {
        return Err(at.child("command").fail(case, Rule::CaseMismatch));
    }
    if let Some(suggestion) = &m.suggestion {
        if redacted_case {
            return Err(at.fail("suggestion", Rule::Exclusive));
        }
        at.text("suggestion", suggestion)?;
    }
    let at = at.child("command");
    match command {
        Command::Commands(shell) => {
            let at = at.child("commands");
            at.non_empty("commands", &shell.commands)?;
            for (index, command) in shell.commands.iter().enumerate() {
                let at = at.item("commands", index);
                at.non_empty("argv", &command.argv)?;
                for (index, redirection) in command.redirections.iter().enumerate() {
                    at.item("redirections", index)
                        .required::<ShellRedirectionOperator>("operator", redirection.operator)?;
                }
            }
            Ok(())
        }
        Command::UnclassifiedText(text) => at.text("unclassified_text", text),
        Command::RedactedText(text) => at.text("redacted_text", text),
    }
}

/// An answer to a permission request: a decision, a message only on a
/// reject, and the item rule it becomes: a `prefix` rule, required, for an
/// allow similar, and an `exact` or `raw` rule for an allow or a reject, with
/// the effect the decision gives.
fn permission_answer(at: &At<'_>, m: &PermissionAnswer) -> Checked {
    let decision = at.required::<PermissionDecision>("decision", m.decision)?;
    if let Some(message) = &m.message {
        if decision != PermissionDecision::Reject {
            return Err(at.fail("message", Rule::Exclusive));
        }
        at.text("message", message)?;
    }
    let rule = match (&m.rule, decision) {
        (None, PermissionDecision::AllowSimilar) => return Err(at.fail("rule", Rule::Missing)),
        (None, _) => return Ok(()),
        (Some(rule), _) => rule,
    };
    let rule_at = at.child("rule");
    let (kind, effect) = item_rule(&rule_at, rule)?;
    let kind_fits = match decision {
        PermissionDecision::AllowSimilar => kind == ItemRuleKind::Prefix,
        _ => matches!(kind, ItemRuleKind::Exact | ItemRuleKind::Raw),
    };
    if !kind_fits {
        return Err(rule_at.fail("kind", Rule::Mismatch));
    }
    let expected = match decision {
        PermissionDecision::Reject => ItemRuleEffect::Deny,
        _ => ItemRuleEffect::Allow,
    };
    if effect != expected {
        return Err(rule_at.fail("effect", Rule::Mismatch));
    }
    Ok(())
}

/// An item rule: a known kind and effect, the target case its kind takes: a
/// matcher for `prefix` and `exact`, a sha256 digest for `raw`, and a message
/// only on a deny. Returns the kind and the effect.
fn item_rule(at: &At<'_>, m: &ItemRule) -> Result<(ItemRuleKind, ItemRuleEffect), ReceiveError> {
    use item_rule::Target;
    let kind = at.required::<ItemRuleKind>("kind", m.kind)?;
    let effect = at.required::<ItemRuleEffect>("effect", m.effect)?;
    let target = at.present("target", &m.target)?;
    let target_at = at.child("target");
    match (kind, target) {
        (ItemRuleKind::Prefix | ItemRuleKind::Exact, Target::Matcher(matcher)) => {
            target_at.text("matcher", matcher)?;
        }
        (ItemRuleKind::Raw, Target::Digest(digest)) => target_at.sha256("digest", digest)?,
        (_, Target::Matcher(_)) => return Err(target_at.fail("matcher", Rule::CaseMismatch)),
        (_, Target::Digest(_)) => return Err(target_at.fail("digest", Rule::CaseMismatch)),
    }
    if let Some(message) = &m.message {
        if effect != ItemRuleEffect::Deny {
            return Err(at.fail("message", Rule::Exclusive));
        }
        at.text("message", message)?;
    }
    Ok((kind, effect))
}

/// Each item rule of a list.
fn item_rules(at: &At<'_>, name: &str, rules: &[ItemRule]) -> Checked {
    for (index, rule) in rules.iter().enumerate() {
        item_rule(&at.item(name, index), rule)?;
    }
    Ok(())
}

fn hello(at: &At<'_>, m: &Hello) -> Checked {
    at.text("runner_version", &m.runner_version)?;
    at.id("outbox_epoch", &m.outbox_epoch)?;
    // A step kind this build does not know is kept: the plane never
    // dispatches it.
    for (index, &kind) in m.step_kinds.iter().enumerate() {
        if kind == StepKind::Unspecified as i32 {
            return Err(at.item("step_kinds", index).fail("", Rule::Unspecified));
        }
    }
    harnesses(at, &m.harnesses)?;
    probe_results(at, &m.capabilities)?;
    let entries = m.repositories.iter().map(|r| (&*r.repo_key, &*r.remote));
    repositories(at, "repositories", entries)?;
    at.required::<RunnerMode>("mode", m.mode)?;
    held_attempts(at, "held_attempts", &m.held_attempts)
}

/// A runner-sent list of stores, as `(repo_key, remote)` pairs: any length,
/// and each entry names a valid key and a remote.
fn repositories<'m>(
    at: &At<'_>,
    name: &str,
    entries: impl Iterator<Item = (&'m str, &'m str)>,
) -> Checked {
    for (index, (repo_key, remote)) in entries.enumerate() {
        let at = at.item(name, index);
        at.repo_key("repo_key", repo_key)?;
        at.text("remote", remote)?;
    }
    Ok(())
}

/// A plane-sent list of the project's repositories: never empty, and each
/// entry names a valid key, a remote and a valid work branch.
fn project_repositories(at: &At<'_>, entries: &[ProjectRepository]) -> Checked {
    at.non_empty("repositories", entries)?;
    for (index, entry) in entries.iter().enumerate() {
        let at = at.item("repositories", index);
        at.repo_key("repo_key", &entry.repo_key)?;
        at.text("remote", &entry.remote)?;
        at.branch("work_branch", &entry.work_branch)?;
    }
    Ok(())
}

fn harnesses(at: &At<'_>, harnesses: &[Harness]) -> Checked {
    for (index, harness) in harnesses.iter().enumerate() {
        at.item("harnesses", index).id("id", &harness.id)?;
    }
    Ok(())
}

fn probe_results(at: &At<'_>, results: &[ProbeResult]) -> Checked {
    for (index, result) in results.iter().enumerate() {
        probe_result(&at.item("capabilities", index), result)?;
    }
    Ok(())
}

fn probe_result(at: &At<'_>, m: &ProbeResult) -> Checked {
    at.id("id", &m.id)?;
    at.present("observed_at", &m.observed_at)?;
    match at.present("result", &m.result)? {
        probe_result::Result::Unknown(_) => Ok(()),
        probe_result::Result::Known(known) => {
            let at = at.child("result.known");
            for (key, fact) in &known.facts {
                at.key("facts", key).present("value", &fact.value)?;
            }
            Ok(())
        }
    }
}

fn held_attempts(at: &At<'_>, name: &str, held: &[HeldAttempt]) -> Checked {
    for (index, attempt) in held.iter().enumerate() {
        let at = at.item(name, index);
        at.id("attempt_id", &attempt.attempt_id)?;
        at.non_zero("lease_epoch", attempt.lease_epoch)?;
    }
    Ok(())
}

fn runner_event(at: &At<'_>, m: &RunnerEvent) -> Checked {
    use runner_event::Body;
    at.non_zero("seq", m.seq)?;
    at.present("at", &m.at)?;
    let body = at.present("body", &m.body)?;
    match body {
        Body::Record(_) | Body::Warning(_) | Body::Receipt(_) => runner_fence(at, m)?,
        _ => {
            at.id("job_id", &m.job_id)?;
            at.id("attempt_id", &m.attempt_id)?;
            at.non_zero("lease_epoch", m.lease_epoch)?;
        }
    }
    match body {
        Body::Started(_) | Body::Usage(_) => Ok(()),
        Body::Suspended(suspended) => {
            let at = at.child("body.suspended");
            at.required::<SuspendReason>("reason", suspended.reason)?;
            let found = at.present("checkpoint", &suspended.checkpoint)?;
            let checkpoint_at = at.child("checkpoint");
            checkpoint(&checkpoint_at, found)?;
            // The checkpoint is the one this attempt left.
            if found.attempt_id != m.attempt_id {
                return Err(checkpoint_at.fail("attempt_id", Rule::Mismatch));
            }
            Ok(())
        }
        Body::StartFailed(failed) => {
            at.child("body.start_failed")
                .required::<AttemptStartFailedReason>("reason", failed.reason)?;
            Ok(())
        }
        Body::Outcome(outcome) => {
            // An unknown kind is accepted, and read as failed (design §10).
            if outcome.kind == 0 {
                return Err(at.child("body.outcome").fail("kind", Rule::Unspecified));
            }
            Ok(())
        }
        Body::Progress(progress) => {
            let at = at.child("body.progress");
            match at.present("event", &progress.event)? {
                progress::Event::GateFinished(finished) => {
                    at.child("event.gate_finished")
                        .required::<GateResult>("result", finished.result)?;
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        Body::Warning(warning) => at.child("body.warning").text("message", &warning.message),
        Body::Record(record) => {
            let at = at.child("body.record");
            at.text("kind", &record.kind)?;
            at.sha256("sha256", &record.sha256)
        }
        Body::Artefact(artefact) => {
            let at = at.child("body.artefact");
            at.text("name", &artefact.name)?;
            at.non_zero("revision", artefact.revision.into())?;
            at.sha256("sha256", &artefact.sha256)
        }
        Body::Receipt(receipt) => {
            let at = at.child("body.receipt");
            at.id("directive_id", &receipt.directive_id)?;
            at.required::<DirectiveDisposition>("disposition", receipt.disposition)?;
            Ok(())
        }
        Body::Facts(facts) => {
            // Either export request will do; the OTLP content is left to the
            // receiver.
            if facts.spans.is_none() && facts.logs.is_none() {
                return Err(at.child("body.facts").fail("spans", Rule::Missing));
            }
            Ok(())
        }
        Body::StageResult(result) => {
            match stage::violations(&at.child("body.stage_result"), result)
                .into_iter()
                .next()
            {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
    }
}

/// A credential request: a target place, a location place naming a known
/// role, a whole fence when one is present, and an intention.
fn credential_request(at: &At<'_>, m: &CredentialRequest) -> Checked {
    use credential_request::Binding;
    at.id("request_id", &m.request_id)?;
    let target = at.present("target", &m.target)?;
    let target_at = at.child("target");
    let place = target_at.present("place", &target.place)?;
    match place {
        credential_target::Place::RepoKey(key) => {
            target_at.child("place").repo_key("repo_key", key)?;
        }
        credential_target::Place::MemoryStore(_) => {}
        credential_target::Place::Location(location) => {
            target_at
                .child("place.location")
                .required::<LocationRole>("role", location.role)?;
        }
    }
    if let Some(fence) = &m.fence {
        let at = at.child("fence");
        at.id("job_id", &fence.job_id)?;
        at.id("attempt_id", &fence.attempt_id)?;
        at.non_zero("lease_epoch", fence.lease_epoch)?;
    }
    match at.present("binding", &m.binding)? {
        Binding::Fetch(_) => Ok(()),
        Binding::Push(push) => {
            let at = at.child("binding.push");
            at.branch("branch", &push.branch)?;
            at.commit("commit", &push.commit)?;
            if let Some(head) = &push.expected_remote_head {
                at.commit("expected_remote_head", head)?;
            }
            at.sha256("changes_bundle_sha256", &push.changes_bundle_sha256)?;
            // Only a memory store push carries a memory change, and none is
            // required of it: the push guard refuses the credential.
            match (&push.memory_change, place) {
                (None, _) => Ok(()),
                (Some(change), credential_target::Place::MemoryStore(_)) => {
                    memory_change(&at.child("memory_change"), change)
                }
                (Some(_), _) => Err(at.fail("memory_change", Rule::Exclusive)),
            }
        }
        Binding::OpenPullRequest(open) => {
            let at = at.child("binding.open_pull_request");
            at.branch("head_branch", &open.head_branch)?;
            at.branch("base_branch", &open.base_branch)?;
            at.commit("head_commit", &open.head_commit)
        }
    }
}

/// A memory store location the plane sends, when it sends one.
fn memory_store(at: &At<'_>, m: Option<&MemoryStoreLocation>) -> Checked {
    let Some(location) = m else {
        return Ok(());
    };
    let at = at.child("memory_store");
    at.text("remote", &location.remote)?;
    at.branch("branch", &location.branch)
}

/// A project location the plane sends under `name`, when it sends one.
fn project_location(at: &At<'_>, name: &str, m: Option<&ProjectLocation>) -> Checked {
    let Some(location) = m else {
        return Ok(());
    };
    let at = at.child(name);
    at.text("remote", &location.remote)?;
    at.branch("git_ref", &location.git_ref)?;
    at.location_path("path", &location.path)
}

/// A body that may be runner-level carries the whole fence or none of it.
fn runner_fence(at: &At<'_>, m: &RunnerEvent) -> Checked {
    let set = [
        !m.job_id.is_empty(),
        !m.attempt_id.is_empty(),
        m.lease_epoch != 0,
    ];
    if set.iter().all(|&s| s) || set.iter().all(|&s| !s) {
        return Ok(());
    }
    let names = ["job_id", "attempt_id", "lease_epoch"];
    let empty = set
        .iter()
        .zip(names)
        .find_map(|(&s, name)| (!s).then_some(name))
        .unwrap_or("lease_epoch");
    Err(at.fail(empty, Rule::PartialFence))
}

/// A blob header carries the fence of the event that names the blob, or none
/// of it for a runner-level event's blob.
fn blob_fence(at: &At<'_>, attempt_id: &str, lease_epoch: u64) -> Checked {
    match (attempt_id.is_empty(), lease_epoch == 0) {
        (true, true) => Ok(()),
        (false, false) => at.id("attempt_id", attempt_id),
        (true, false) => Err(at.fail("attempt_id", Rule::PartialFence)),
        (false, true) => Err(at.fail("lease_epoch", Rule::PartialFence)),
    }
}

// Received by the runner.

fn register_response(at: &At<'_>, m: &RegisterResponse) -> Checked {
    at.id("runner_id", &m.runner_id)?;
    at.text("project", &m.project)?;
    at.text("audience", &m.audience)?;
    project_repositories(at, &m.repositories)?;
    memory_store(at, m.memory_store.as_ref())?;
    project_location(at, "definitions", m.definitions.as_ref())?;
    project_location(at, "settings", m.settings.as_ref())
}

fn authenticate_response(at: &At<'_>, m: &AuthenticateResponse) -> Checked {
    at.secret("access_token", &m.access_token)?;
    at.present("expires_at", &m.expires_at)?;
    Ok(())
}

/// An empty `missing` list is the plane holding every blob, so it is valid.
fn stat_blobs_response(at: &At<'_>, m: &StatBlobsResponse) -> Checked {
    at.sha256_each("missing", &m.missing)
}

fn put_blob_response(at: &At<'_>, m: &PutBlobResponse) -> Checked {
    at.sha256("sha256", &m.sha256)
}

fn get_blob_response(at: &At<'_>, m: &GetBlobResponse) -> Checked {
    match at.present("part", &m.part)? {
        get_blob_response::Part::Header(header) => {
            at.child("part.header").sha256("sha256", &header.sha256)
        }
        get_blob_response::Part::Chunk(_) => Ok(()),
    }
}

fn connect_response(at: &At<'_>, m: &ConnectResponse) -> Checked {
    use connect_response::Body;
    let Some(body) = &m.body else {
        return Err(at.fail("body", Rule::NoBody));
    };
    match body {
        Body::HelloAck(ack) => hello_ack(&at.child("body.hello_ack"), ack),
        Body::ClaimResult(result) => self::claim_result(&at.child("body.claim_result"), result),
        Body::HeartbeatAck(ack) => {
            let at = at.child("body.heartbeat_ack");
            for (index, lease) in ack.leases.iter().enumerate() {
                let at = at.item("leases", index);
                at.id("attempt_id", &lease.attempt_id)?;
                at.non_zero("lease_epoch", lease.lease_epoch)?;
                let _: &lease_state::State = at.present("state", &lease.state)?;
            }
            at.present("plane_time", &ack.plane_time)?;
            Ok(())
        }
        Body::Directive(directive) => self::directive(&at.child("body.directive"), directive),
        Body::CredentialResponse(response) => {
            credential_response(&at.child("body.credential_response"), response)
        }
        Body::Reauthenticated(reauthenticated) => {
            at.child("body.reauthenticated")
                .present("expires_at", &reauthenticated.expires_at)?;
            Ok(())
        }
        Body::NeedBlobs(need) => {
            let at = at.child("body.need_blobs");
            at.non_zero("seq", need.seq)?;
            at.non_empty("sha256", &need.sha256)?;
            at.sha256_each("sha256", &need.sha256)
        }
        Body::GoAway(go_away) => {
            at.child("body.go_away")
                .required::<GoAwayReason>("reason", go_away.reason)?;
            Ok(())
        }
        Body::HeadRecorded(recorded) => at
            .child("body.head_recorded")
            .id("request_id", &recorded.request_id),
        Body::MemoryAssessmentRecorded(recorded) => {
            let at = at.child("body.memory_assessment_recorded");
            at.id("request_id", &recorded.request_id)?;
            if recorded.recorded {
                at.id("record_id", &recorded.record_id)
            } else if recorded.record_id.is_empty() {
                Ok(())
            } else {
                Err(at.fail("record_id", Rule::Exclusive))
            }
        }
        Body::PermissionAcknowledgement(acknowledgement) => permission_acknowledgement(
            &at.child("body.permission_acknowledgement"),
            acknowledgement,
        ),
        Body::PermissionAnswered(answered) => {
            permission_answered(&at.child("body.permission_answered"), answered)
        }
        Body::QuestionSetAcknowledgement(acknowledgement) => question_set_acknowledgement(
            &at.child("body.question_set_acknowledgement"),
            acknowledgement,
        ),
        Body::Ack(_) | Body::Resend(_) => Ok(()),
    }
}

/// An acknowledgement of a permission request: its request id, and an
/// immediate answer or the interaction job the plane opened.
fn permission_acknowledgement(at: &At<'_>, m: &PermissionAcknowledgement) -> Checked {
    use permission_acknowledgement::Result;
    at.id("request_id", &m.request_id)?;
    match at.present("result", &m.result)? {
        Result::Answer(answer) => permission_answer(&at.child("result.answer"), answer),
        Result::JobOpened(opened) => at
            .child("result.job_opened")
            .id("interaction_id", &opened.interaction_id),
    }
}

/// A later answer to a kept worker: its request id, the asking attempt's
/// fence, and the answer.
fn permission_answered(at: &At<'_>, m: &PermissionAnswered) -> Checked {
    at.id("request_id", &m.request_id)?;
    at.id("job_id", &m.job_id)?;
    at.id("attempt_id", &m.attempt_id)?;
    at.non_zero("lease_epoch", m.lease_epoch)?;
    let answer = at.present("answer", &m.answer)?;
    permission_answer(&at.child("answer"), answer)
}

/// An acknowledgement of a question-set request: its request id, and the
/// opened set with its reference and a non-empty reference for each
/// assumption, or a refusal with a known reason, violations exactly on
/// `VIOLATIONS`, and a rule and a message on each violation.
fn question_set_acknowledgement(at: &At<'_>, m: &QuestionSetAcknowledgement) -> Checked {
    use question_set_acknowledgement::Result;
    at.id("request_id", &m.request_id)?;
    match at.present("result", &m.result)? {
        Result::Opened(opened) => {
            let at = at.child("result.opened");
            at.text("reference", &opened.reference)?;
            for (index, assumption) in opened.assumptions.iter().enumerate() {
                at.item("assumptions", index).text("", assumption)?;
            }
            Ok(())
        }
        Result::Refused(refused) => {
            let at = at.child("result.refused");
            let reason = at.required::<QuestionSetRefusal>("reason", refused.reason)?;
            match reason {
                QuestionSetRefusal::Violations => {
                    at.non_empty("violations", &refused.violations)?
                }
                _ if !refused.violations.is_empty() => {
                    return Err(at.fail("violations", Rule::Exclusive));
                }
                _ => {}
            }
            for (index, violation) in refused.violations.iter().enumerate() {
                let at = at.item("violations", index);
                at.text("rule", &violation.rule)?;
                at.text("message", &violation.message)?;
            }
            Ok(())
        }
    }
}

/// Assignments or a `result` case, never both and never neither.
fn claim_result(at: &At<'_>, m: &ClaimResult) -> Checked {
    at.id("request_id", &m.request_id)?;
    match (&m.result, m.assignments.is_empty()) {
        (Some(_), false) => return Err(at.fail("result", Rule::Exclusive)),
        (None, true) => return Err(at.fail("result", Rule::Missing)),
        _ => {}
    }
    for (index, assignment) in m.assignments.iter().enumerate() {
        self::assignment(&at.item("assignments", index), assignment)?;
    }
    match &m.result {
        None | Some(claim_result::Result::NoWork(_)) => Ok(()),
        Some(claim_result::Result::Refused(refused)) => {
            at.child("result.refused")
                .required::<ClaimRefusalReason>("reason", refused.reason)?;
            Ok(())
        }
    }
}

/// A credential, or a refusal with a known reason.
fn credential_response(at: &At<'_>, m: &CredentialResponse) -> Checked {
    use credential_response::Result;
    at.id("request_id", &m.request_id)?;
    match at.present("result", &m.result)? {
        Result::Credential(found) => credential(&at.child("result.credential"), found),
        Result::Denied(denied) => {
            at.child("result.denied")
                .required::<CredentialDenialReason>("reason", denied.reason)?;
            Ok(())
        }
    }
}

/// A credential: a token that holds a value, its expiry and any permissions.
fn credential(at: &At<'_>, m: &Credential) -> Checked {
    at.secret("token", &m.token)?;
    at.present("expires_at", &m.expires_at)?;
    for (index, permission) in m.permissions.iter().enumerate() {
        at.item("permissions", index).text("", permission)?;
    }
    Ok(())
}

/// An assignment the runner takes: the rules of [`assignment`], then a step
/// kind this build does not know is `Unsupported`, which fails only this
/// attempt (design §10).
fn assignment_alone(at: &At<'_>, m: &Assignment) -> Checked {
    assignment(at, m)?;
    if let Some(assignment::Work::Step(step)) = &m.work
        && StepKind::try_from(step.step).is_err()
    {
        return Err(at
            .child("work.step")
            .fail("step", Rule::Unsupported { raw: step.step }));
    }
    Ok(())
}

fn assignment(at: &At<'_>, m: &Assignment) -> Checked {
    match at.present("work", &m.work)? {
        assignment::Work::Stage(stage) => stage_job(&at.child("work.stage"), stage)?,
        assignment::Work::Step(step) => step_job(&at.child("work.step"), step)?,
    }
    let lease = at.present("lease", &m.lease)?;
    let lease_at = at.child("lease");
    lease_at.non_zero("epoch", lease.epoch)?;
    lease_at.present("expires_at", &lease.expires_at)?;
    at.non_zero("attempt_number", m.attempt_number.into())?;
    if m.api_key.is_some() {
        at.secret("api_key", &m.api_key)?;
    }
    match &m.checkpoint {
        Some(found) => checkpoint(&at.child("checkpoint"), found),
        None => Ok(()),
    }
}

fn stage_job(at: &At<'_>, m: &StageJob) -> Checked {
    at.id("job_id", &m.job_id)?;
    at.id("attempt_id", &m.attempt_id)?;
    at.non_zero("issue", m.issue)?;
    at.text("stage", &m.stage)?;
    at.text("harness", &m.harness)?;
    at.text("model", &m.model)?;
    at.text("base", &m.base)?;
    at.text("instructions", &m.instructions)?;
    at.required::<ArtefactKind>("artefact", m.artefact)?;
    at.non_zero("round", m.round.into())?;
    input_refs(at, &m.inputs)?;
    at.sha256("policy_sha256", &m.policy_sha256)?;
    item_rules(at, "item_rules", &m.item_rules)?;
    source_refs(at, m.sources.as_ref()).map(drop)
}

fn step_job(at: &At<'_>, m: &StepJob) -> Checked {
    at.id("job_id", &m.job_id)?;
    at.id("attempt_id", &m.attempt_id)?;
    // A step kind this build does not know passes here, so the assignments
    // beside it are kept; `Assignment::receive` refuses it as `Unsupported`.
    if m.step == StepKind::Unspecified as i32 {
        return Err(at.fail("step", Rule::Unspecified));
    }
    at.text("base", &m.base)?;
    input_refs(at, &m.inputs)?;
    source_refs(at, m.sources.as_ref())?;
    match StepKind::try_from(m.step) {
        Ok(kind) => step_parameters(at, kind, m),
        Err(_) => Ok(()),
    }
}

/// The `parameters` case a step kind takes, if any.
fn parameters_case(kind: StepKind) -> Option<&'static str> {
    match kind {
        StepKind::Push => Some("push"),
        StepKind::Gates => Some("gates"),
        StepKind::Commit => Some("commit"),
        StepKind::KeepRound => Some("keep_round"),
        StepKind::LandingFacts => Some("landing_facts"),
        StepKind::PermissionChange => Some("permission_change"),
        StepKind::Unspecified
        | StepKind::Prepare
        | StepKind::Bundle
        | StepKind::DependencyInputs
        | StepKind::TrackerEffects
        | StepKind::FileChildren => None,
    }
}

/// A known kind's parameters: its own case, or none for a kind that takes
/// none, and the case's required fields. A kind whose step reads the job's
/// head (`keep_round`, `landing_facts`) also needs `head`, a full commit id.
fn step_parameters(at: &At<'_>, kind: StepKind, m: &StepJob) -> Checked {
    use step_job::Parameters;
    let expected = parameters_case(kind);
    let Some(parameters) = m.parameters.as_ref() else {
        return match expected {
            Some(_) => Err(at.fail("parameters", Rule::Missing)),
            None => Ok(()),
        };
    };
    let case = match parameters {
        Parameters::Push(_) => "push",
        Parameters::Gates(_) => "gates",
        Parameters::Commit(_) => "commit",
        Parameters::KeepRound(_) => "keep_round",
        Parameters::LandingFacts(_) => "landing_facts",
        Parameters::PermissionChange(_) => "permission_change",
    };
    let job_at = at;
    let at = at.child("parameters");
    if expected != Some(case) {
        return Err(at.fail(case, Rule::CaseMismatch));
    }
    if matches!(
        parameters,
        Parameters::KeepRound(_) | Parameters::LandingFacts(_)
    ) {
        let head = job_at.present("head", &m.head)?;
        job_at.commit("head", head)?;
    }
    let at = at.child(case);
    match parameters {
        Parameters::Push(push) => {
            at.text("remote", &push.remote)?;
            at.branch("branch", &push.branch)?;
            at.branch("work_branch", &push.work_branch)?;
            match &push.expected_remote_head {
                Some(head) => at.commit("expected_remote_head", head),
                None => Ok(()),
            }
        }
        Parameters::Gates(gates) => {
            at.non_empty("gates", &gates.gates)?;
            for (index, gate) in gates.gates.iter().enumerate() {
                let at = at.item("gates", index);
                at.text("name", &gate.name)?;
                at.text("command", &gate.command)?;
                if let Some(timeout) = gate.timeout_seconds {
                    at.non_zero("timeout_seconds", timeout.into())?;
                }
            }
            Ok(())
        }
        Parameters::Commit(commit) => at.text("message", &commit.message),
        Parameters::KeepRound(round) => {
            let kind = at.required::<KeepRoundKind>("kind", round.kind)?;
            at.non_zero("round", round.round.into())?;
            if kind == KeepRoundKind::Gates && round.no_address {
                return Err(at.fail("no_address", Rule::Exclusive));
            }
            Ok(())
        }
        Parameters::LandingFacts(facts) => {
            at.text("remote", &facts.remote)?;
            at.non_zero("pull_request", facts.pull_request)?;
            at.non_zero("issue", facts.issue)?;
            at.text("approver", &facts.approver)?;
            at.present("approved_at", &facts.approved_at)?;
            if let Some(url) = &facts.approval_url {
                at.text("approval_url", url)?;
            }
            if let Some(id) = &facts.approval_id {
                at.text("approval_id", id)?;
            }
            Ok(())
        }
        Parameters::PermissionChange(change) => {
            at.id("authorisation_id", &change.authorisation_id)?;
            at.text("remote", &change.remote)?;
            at.branch("base_branch", &change.base_branch)?;
            at.branch("head_branch", &change.head_branch)?;
            at.text("login", &change.login)?;
            at.non_empty("files", &change.files)?;
            for (index, file) in change.files.iter().enumerate() {
                let at = at.item("files", index);
                at.text("path", &file.path)?;
                let _: &permission_change_file::Change = at.present("change", &file.change)?;
                if let Some(blob) = &file.base_blob {
                    at.commit("base_blob", blob)?;
                }
            }
            Ok(())
        }
    }
}

fn input_refs(at: &At<'_>, inputs: &[InputRef]) -> Checked {
    for (index, input) in inputs.iter().enumerate() {
        let at = at.item("inputs", index);
        at.text("path", &input.path)?;
        at.sha256("sha256", &input.sha256)?;
    }
    Ok(())
}

/// A job checkpoint, whether a plane assigns it or a runner reports it.
fn checkpoint(at: &At<'_>, m: &Checkpoint) -> Checked {
    at.id("attempt_id", &m.attempt_id)?;
    at.text("wip_ref", &m.wip_ref)?;
    at.text("wip_commit", &m.wip_commit)?;
    for (index, file) in m.files.iter().enumerate() {
        let at = at.item("files", index);
        at.text("path", &file.path)?;
        at.sha256("sha256", &file.sha256)?;
    }
    Ok(())
}

fn hello_ack(at: &At<'_>, m: &HelloAck) -> Checked {
    match at.present("result", &m.result)? {
        hello_ack::Result::Rejected(rejected) => {
            hello_rejected(&at.child("result.rejected"), rejected)
        }
        hello_ack::Result::Accepted(accepted) => {
            hello_accepted(&at.child("result.accepted"), accepted)
        }
    }
}

fn hello_rejected(at: &At<'_>, m: &HelloRejected) -> Checked {
    at.required::<HelloRejectionStatus>("status", m.status)?;
    Ok(())
}

fn hello_accepted(at: &At<'_>, m: &HelloAccepted) -> Checked {
    at.id("session_id", &m.session_id)?;
    at.present("limits", &m.limits)?;
    at.present("timings", &m.timings)?;
    project_repositories(at, &m.repositories)?;
    memory_store(at, m.memory_store.as_ref())?;
    project_location(at, "definitions", m.definitions.as_ref())?;
    project_location(at, "settings", m.settings.as_ref())?;
    for (index, attempt) in m.held_attempts.iter().enumerate() {
        let at = at.item("held_attempts", index);
        at.id("attempt_id", &attempt.attempt_id)?;
        at.non_zero("lease_epoch", attempt.lease_epoch)?;
        at.required::<PlaneAttemptState>("state", attempt.state)?;
    }
    for (index, directive) in m.pending_directives.iter().enumerate() {
        self::directive(&at.item("pending_directives", index), directive)?;
    }
    Ok(())
}

fn directive(at: &At<'_>, m: &Directive) -> Checked {
    use directive::Kind;
    at.id("directive_id", &m.directive_id)?;
    match at.present("kind", &m.kind)? {
        Kind::Cancel(cancel) => {
            let at = at.child("kind.cancel");
            at.id("attempt_id", &cancel.attempt_id)?;
            at.non_zero("lease_epoch", cancel.lease_epoch)
        }
        Kind::Interrupt(interrupt) => {
            let at = at.child("kind.interrupt");
            at.id("attempt_id", &interrupt.attempt_id)?;
            at.non_zero("lease_epoch", interrupt.lease_epoch)
        }
        Kind::Deliver(deliver) => {
            let at = at.child("kind.deliver");
            at.id("attempt_id", &deliver.attempt_id)?;
            at.non_zero("lease_epoch", deliver.lease_epoch)?;
            at.text("message", &deliver.message)
        }
        Kind::ProposeMemoryRemoval(removal) => {
            let at = at.child("kind.propose_memory_removal");
            at.present("store", &removal.store)?;
            at.text("path", &removal.path)?;
            at.sha256("text_sha256", &removal.text_sha256)?;
            at.id("record_id", &removal.record_id)
        }
        // A drain's deadline is optional: "if at all".
        Kind::Drain(_) | Kind::Upgrade(_) => Ok(()),
    }
}
