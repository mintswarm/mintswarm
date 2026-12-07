//! The conversions in `mintswarm_proto::link` between the credential
//! messages and the memory store's location and their domain types: each
//! round-trips unchanged, from the wire and from the domain, and a wire
//! message with no domain value is refused with its field and rule. A granted
//! credential converts from the wire only, its expiry in RFC 3339.

#![cfg(test)]

use mintswarm_domain::ids::{AttemptId, JobId, LeaseEpoch, RepoKey, RevId};
use mintswarm_domain::plane::{
    Credential, CredentialBinding, CredentialFence, CredentialRequest, CredentialTarget, Fence,
    MemoryStoreLocation,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::check::Rule;
use mintswarm_proto::link::{FromWireError, credential_request};
use mintswarm_proto::runner::v1 as wire;

fn rev(c: char) -> RevId {
    RevId(c.to_string().repeat(40))
}

fn targets() -> [CredentialTarget; 2] {
    [
        CredentialTarget::Repo(RepoKey::new("app").expect("a repo key")),
        CredentialTarget::MemoryStore,
    ]
}

fn fences() -> [Option<CredentialFence>; 2] {
    [
        Some(CredentialFence {
            job: JobId("job-1".into()),
            fence: Fence {
                attempt: AttemptId("att-1".into()),
                lease_epoch: LeaseEpoch(3),
            },
        }),
        None,
    ]
}

/// Every intention, with a push to an existing branch and one to a new one.
fn bindings() -> [CredentialBinding; 4] {
    let push = |expected_remote_head| CredentialBinding::Push {
        branch: "mintswarm/1-change".into(),
        commit: rev('a'),
        expected_remote_head,
        changes_bundle_sha256: "3".repeat(64),
    };
    [
        CredentialBinding::Fetch,
        push(Some(rev('b'))),
        push(None),
        CredentialBinding::OpenPullRequest {
            head_branch: "mintswarm/1-change".into(),
            base_branch: "main".into(),
            head_commit: rev('a'),
        },
    ]
}

/// Every intention on both targets, with a fence and without one.
fn requests() -> Vec<CredentialRequest> {
    let mut requests = Vec::new();
    for target in targets() {
        for fence in fences() {
            for binding in bindings() {
                requests.push(CredentialRequest {
                    target: target.clone(),
                    fence: fence.clone(),
                    binding,
                });
            }
        }
    }
    requests
}

fn memory_store() -> MemoryStoreLocation {
    MemoryStoreLocation {
        remote: "https://github.com/o/memory.git".into(),
        branch: BranchName("memory".into()),
    }
}

#[test]
fn credential_requests_round_trip_from_the_domain() {
    for request in requests() {
        let sent = credential_request("cred-1", &request);
        assert_eq!(sent.request_id, "cred-1");
        let back = CredentialRequest::try_from(&sent).expect("the request converts");
        assert_eq!(back, request);
    }
}

#[test]
fn credential_requests_round_trip_from_the_wire() {
    for request in requests() {
        let sent = credential_request("cred-7", &request);
        let domain = CredentialRequest::try_from(&sent).expect("the request converts");
        assert_eq!(credential_request(&sent.request_id, &domain), sent);
    }
}

#[test]
fn the_parts_round_trip_both_ways() {
    for target in targets() {
        let sent = wire::CredentialTarget::from(&target);
        assert_eq!(CredentialTarget::try_from(&sent), Ok(target.clone()));
        let back = CredentialTarget::try_from(&sent).expect("the target converts");
        assert_eq!(wire::CredentialTarget::from(&back), sent);
    }
    for fence in fences().into_iter().flatten() {
        let sent = wire::CredentialFence::from(&fence);
        assert_eq!(CredentialFence::from(&sent), fence);
        assert_eq!(
            wire::CredentialFence::from(&CredentialFence::from(&sent)),
            sent
        );
    }
    for binding in bindings() {
        let sent = wire::credential_request::Binding::from(&binding);
        assert_eq!(CredentialBinding::from(&sent), binding);
        assert_eq!(
            wire::credential_request::Binding::from(&CredentialBinding::from(&sent)),
            sent
        );
    }
    let location = memory_store();
    let sent = wire::MemoryStoreLocation::from(&location);
    assert_eq!(MemoryStoreLocation::from(&sent), location);
    assert_eq!(
        wire::MemoryStoreLocation::from(&MemoryStoreLocation::from(&sent)),
        sent
    );
}

#[test]
fn the_memory_store_of_register_and_hello_round_trips() {
    let sent = wire::MemoryStoreLocation::from(&memory_store());
    let registered = wire::RegisterResponse {
        memory_store: Some(sent.clone()),
        ..wire::RegisterResponse::default()
    };
    let accepted = wire::HelloAccepted {
        memory_store: Some(sent),
        ..wire::HelloAccepted::default()
    };
    for carried in [registered.memory_store, accepted.memory_store] {
        let carried = carried.expect("the memory store is set");
        let domain = MemoryStoreLocation::from(&carried);
        assert_eq!(domain, memory_store());
        assert_eq!(wire::MemoryStoreLocation::from(&domain), carried);
    }
}

fn error(field: &str, rule: Rule) -> FromWireError {
    FromWireError {
        field: field.to_owned(),
        rule,
    }
}

#[test]
fn a_wire_request_without_a_domain_value_is_refused() {
    let valid = credential_request("cred-1", &requests()[0]);
    let missing_target = wire::CredentialRequest {
        target: None,
        ..valid.clone()
    };
    assert_eq!(
        CredentialRequest::try_from(&missing_target),
        Err(error("target", Rule::Missing))
    );
    let missing_place = wire::CredentialRequest {
        target: Some(wire::CredentialTarget { place: None }),
        ..valid.clone()
    };
    assert_eq!(
        CredentialRequest::try_from(&missing_place),
        Err(error("target.place", Rule::Missing))
    );
    let bad_key = wire::CredentialRequest {
        target: Some(wire::CredentialTarget {
            place: Some(wire::credential_target::Place::RepoKey("a/b".to_owned())),
        }),
        ..valid.clone()
    };
    assert_eq!(
        CredentialRequest::try_from(&bad_key),
        Err(error("target.place.repo_key", Rule::InvalidRepoKey))
    );
    let missing_intention = wire::CredentialRequest {
        binding: None,
        ..valid
    };
    let refused = CredentialRequest::try_from(&missing_intention).expect_err("refused");
    assert_eq!(refused, error("binding", Rule::Missing));
    assert!(refused.to_string().starts_with("binding: "), "{refused}");
}

fn wire_credential() -> wire::Credential {
    wire::Credential {
        token: Some(mintswarm_proto::common::v1::Secret {
            value: "fake-credential-1".into(),
        }),
        expires_at: Some(mintswarm_proto::prost_types::Timestamp {
            seconds: 1_796_000_000,
            nanos: 0,
        }),
        permissions: vec!["contents: write".into()],
    }
}

#[test]
fn a_granted_credential_converts_with_an_rfc3339_expiry() {
    let credential = Credential::try_from(&wire_credential()).expect("a full credential");
    assert_eq!(credential.token, "fake-credential-1");
    assert_eq!(credential.expires_at, "2026-11-30T00:53:20Z");
    assert_eq!(credential.permissions, vec!["contents: write".to_owned()]);
}

#[test]
fn a_credential_without_its_token_or_expiry_is_refused() {
    let mut no_token = wire_credential();
    no_token.token = None;
    let mut no_expiry = wire_credential();
    no_expiry.expires_at = None;
    for (message, field) in [(no_token, "token"), (no_expiry, "expires_at")] {
        assert_eq!(
            Credential::try_from(&message).expect_err(field),
            FromWireError {
                field: field.into(),
                rule: Rule::Missing,
            }
        );
    }
}
