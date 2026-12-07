//! The credential handler: a runner's request for a credential for a target and an intention,
//! answered from the project record with a bee installation token narrowed to the intention, or
//! with the reason it is refused.

use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::plane::{CredentialBinding, CredentialRequest, CredentialTarget};
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_github::{Permissions, TokenClient};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::runner::v1::{
    Credential, CredentialDenialReason, CredentialResponse, Denied, credential_response,
};
use tracing::Instrument as _;

use crate::mint::MintError;

/// The bee's token client, or why the plane has none.
#[derive(Debug)]
pub enum BeeTokens {
    /// The client every credential is minted with.
    Ready(Box<TokenClient>),
    /// No client could be built, for this reason: every credential request is refused with
    /// `UNAVAILABLE`.
    Unavailable(MintError),
}

impl From<Result<TokenClient, MintError>> for BeeTokens {
    fn from(built: Result<TokenClient, MintError>) -> Self {
        match built {
            Ok(client) => Self::Ready(Box::new(client)),
            Err(error) => Self::Unavailable(error),
        }
    }
}

/// The answer to the credential request `request`, numbered `request_id` on its stream, for the
/// project `record`, minted with `tokens`. The rules apply in this order:
///
/// 1. A `repo_key` the record does not name is refused with `UNKNOWN_TARGET`.
/// 2. Every `repo_key` the record names is refused with `POLICY`: minting for code repositories
///    is not served yet, and a later authenticated server lifts this refusal alone.
/// 3. A target that names no installation, or one that is not among the record's
///    installations on the target's host, is refused with `NO_INSTALLATION`.
/// 4. An installation whose role is not `bee` (`keeper`, `sign-in` or none) is refused with
///    `POLICY`.
/// 5. Otherwise a token is minted from that installation for the target's repository only,
///    with [`Permissions::for_binding`] of the intention.
/// 6. No token client, or a mint that failed before GitHub was reached
///    ([`MintError::before_request`]), is refused with `UNAVAILABLE`; any other failed mint
///    with `HOST_REFUSED`.
/// 7. A granted credential carries the token, its expiry and the permissions GitHub granted.
///
/// The request's fence and the bundle of a push are trusted and not checked. One `credential`
/// span records the target, the intention and the outcome, `granted` or the refusal's reason,
/// and nothing else; no token, request or reply is logged.
pub async fn answer(
    record: &ProjectRecord,
    request_id: &str,
    request: &CredentialRequest,
    tokens: &BeeTokens,
) -> CredentialResponse {
    let span = tracing::info_span!(
        "credential",
        target = %target_name(&request.target),
        intention = intention_name(&request.binding),
        outcome = tracing::field::Empty,
    );
    let result = resolve_and_mint(record, request, tokens)
        .instrument(span.clone())
        .await;
    let outcome = match &result {
        Ok(_) => "granted",
        Err((reason, _)) => reason_name(*reason),
    };
    span.record("outcome", outcome);
    CredentialResponse {
        request_id: request_id.to_owned(),
        result: Some(match result {
            Ok(credential) => credential_response::Result::Credential(credential),
            Err((reason, detail)) => credential_response::Result::Denied(Denied {
                reason: reason.into(),
                detail,
            }),
        }),
    }
}

/// A refusal's reason and its explanation.
type Refusal = (CredentialDenialReason, String);

/// The credential the rules of [`answer`] grant, or why they refuse it.
async fn resolve_and_mint(
    record: &ProjectRecord,
    request: &CredentialRequest,
    tokens: &BeeTokens,
) -> Result<Credential, Refusal> {
    let refuse = |reason, detail: &str| Err((reason, detail.to_owned()));
    let (host, repository, installation_id) = match &request.target {
        CredentialTarget::Repo(key) => {
            if record
                .repositories()
                .iter()
                .any(|repo| &repo.repo_key == key)
            {
                return refuse(
                    CredentialDenialReason::Policy,
                    "credentials for a code repository are not minted by this plane",
                );
            }
            return refuse(
                CredentialDenialReason::UnknownTarget,
                "the project names no repository with that repo_key",
            );
        }
        CredentialTarget::MemoryStore => {
            let store = record.memories();
            (
                store.host,
                store.repository.as_str(),
                store.installation_id.as_ref(),
            )
        }
    };
    let Some(installation_id) = installation_id else {
        return refuse(
            CredentialDenialReason::NoInstallation,
            "the target names no installation",
        );
    };
    let Some(installation) = record
        .installations()
        .iter()
        .find(|installation| installation.host == host && &installation.id == installation_id)
    else {
        return refuse(
            CredentialDenialReason::NoInstallation,
            "the target's installation is not among the project's installations",
        );
    };
    if installation.role != Some(AppRole::Bee) {
        return refuse(
            CredentialDenialReason::Policy,
            "the target's installation does not have the bee role",
        );
    }
    let client = match tokens {
        BeeTokens::Ready(client) => client,
        BeeTokens::Unavailable(error) => {
            return Err((
                CredentialDenialReason::Unavailable,
                format!("the plane cannot mint bee tokens: {error}"),
            ));
        }
    };
    let (owner, name) = repository.split_once('/').unwrap_or((repository, ""));
    let permissions = Permissions::for_binding(&request.binding);
    let token = client
        .token_for_installation(&installation.id, owner, name, &permissions)
        .await
        .map_err(|error| {
            let error = MintError::from(error);
            let reason = if error.before_request() {
                CredentialDenialReason::Unavailable
            } else {
                CredentialDenialReason::HostRefused
            };
            (reason, error.to_string())
        })?;
    Ok(Credential {
        token: Some(Secret {
            value: token.expose().to_owned(),
        }),
        expires_at: Some((UNIX_EPOCH + Duration::from_secs(token.expires_at())).into()),
        permissions: token.permissions().to_vec(),
    })
}

/// The target as the span names it: `memory_store`, or `repo_key:<key>`.
fn target_name(target: &CredentialTarget) -> String {
    match target {
        CredentialTarget::Repo(key) => format!("repo_key:{}", key.as_str()),
        CredentialTarget::MemoryStore => "memory_store".to_owned(),
    }
}

/// A refusal's reason as the span names it, such as `policy`.
fn reason_name(reason: CredentialDenialReason) -> &'static str {
    match reason {
        CredentialDenialReason::Unspecified => "unspecified",
        CredentialDenialReason::StaleFence => "stale_fence",
        CredentialDenialReason::NotBound => "not_bound",
        CredentialDenialReason::Policy => "policy",
        CredentialDenialReason::Unavailable => "unavailable",
        CredentialDenialReason::UnknownTarget => "unknown_target",
        CredentialDenialReason::IntentionNotAllowed => "intention_not_allowed",
        CredentialDenialReason::NoInstallation => "no_installation",
        CredentialDenialReason::HostRefused => "host_refused",
    }
}

/// The intention as the span names it.
fn intention_name(binding: &CredentialBinding) -> &'static str {
    match binding {
        CredentialBinding::Fetch => "fetch",
        CredentialBinding::Push { .. } => "push",
        CredentialBinding::OpenPullRequest { .. } => "open_pull_request",
    }
}
