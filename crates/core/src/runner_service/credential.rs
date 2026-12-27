//! The credential handler: a runner's request for a credential for a target and an intention,
//! answered from the project record with a bee installation token narrowed to the intention, or
//! with the reason it is refused, and the push check a fenced push to a code repository or a
//! location goes through.

use std::future::Future;
use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_github::{Permissions, TokenClient, Workflows};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::credential_target::Place;
use mintswarm_proto::runner::v1::{
    Credential, CredentialDenialReason, CredentialFence, CredentialRequest, CredentialResponse,
    Denied, LocationRole, PushBinding, credential_response,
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

/// Keeps [`PushCheck`] implemented only in this crate's `runner_service`: by
/// [`BundleBinding`](super::BundleBinding), and by the development service's
/// [`Unchecked`](super::development::Unchecked).
pub(super) mod sealed {
    /// The supertrait no type outside `runner_service` can implement.
    pub trait Sealed {}
}

/// Whether a fenced push to a code repository or a location changes `.github/workflows/`, or
/// why it is refused. It is sealed: [`BundleBinding`](super::BundleBinding) is the authenticated check,
/// and the development service's [`Unchecked`](super::development::Unchecked), which only that
/// service can build, reads nothing.
///
/// A generic caller goes through the public paths:
///
/// ```
/// use mintswarm_core::runner_service::credential::{PushCheck, Refusal};
/// use mintswarm_domain::ids::ProjectId;
/// use mintswarm_github::Workflows;
/// use mintswarm_proto::runner::v1::{CredentialFence, PushBinding};
///
/// async fn ask<P: PushCheck>(
///     pushes: &P,
///     project: &ProjectId,
///     fence: &CredentialFence,
///     push: &PushBinding,
/// ) -> Result<Workflows, Refusal> {
///     pushes.workflows(project, fence, push, "acme", "widgets").await
/// }
/// ```
///
/// and no type outside `runner_service` can implement it, every method written out:
///
/// ```compile_fail,E0277
/// use std::future::Future;
///
/// use mintswarm_core::runner_service::credential::{PushCheck, Refusal};
/// use mintswarm_domain::ids::ProjectId;
/// use mintswarm_github::Workflows;
/// use mintswarm_proto::runner::v1::{CredentialFence, PushBinding};
///
/// struct Skip;
///
/// impl PushCheck for Skip {
///     fn workflows(
///         &self,
///         _project: &ProjectId,
///         _fence: &CredentialFence,
///         _push: &PushBinding,
///         _owner: &str,
///         _name: &str,
///     ) -> impl Future<Output = Result<Workflows, Refusal>> + Send {
///         async { Ok(Workflows::Changed) }
///     }
/// }
/// ```
pub trait PushCheck: sealed::Sealed + Send + Sync {
    /// Whether the push `push` under `fence`, to the code repository or location repository
    /// `owner/name` of project `project`, changes `.github/workflows/`, or why it is refused.
    fn workflows(
        &self,
        project: &ProjectId,
        fence: &CredentialFence,
        push: &PushBinding,
        owner: &str,
        name: &str,
    ) -> impl Future<Output = Result<Workflows, Refusal>> + Send;
}

/// The answer to the credential request `request`, under its own `request_id`, for the project
/// `record`, minted with `tokens`, a fenced push to a code repository or a location checked by
/// `pushes`. The stream's receive check has already refused a request without a target, a place
/// or an intention, with a malformed repo key, or with a location naming no known role. The
/// rules apply in this order:
///
/// 1. A `repo_key` the record does not name, a location naming no known role, or a request with
///    no place or no intention, is refused with `UNKNOWN_TARGET`; a `repo_key` the record names
///    resolves to that code repository's host, repository and installation, as the memory store
///    resolves to its own and the definitions or settings location to its own, whether or not
///    its repository is a code repository. A settings target always resolves, since the record
///    always names a settings location, and a location's installation is always among the
///    record's installations, since the record refuses one that is not.
/// 2. A target that names no installation, or one that is not among the record's
///    installations on the target's host, is refused with `NO_INSTALLATION`.
/// 3. An installation whose role is not `bee` (`keeper`, `sign-in` or none) is refused with
///    `POLICY`.
/// 4. A push to a code repository or a location with a fence goes through `pushes`, once the
///    plane has a bee token client (rule 6), and `pushes` answers whether it changes
///    `.github/workflows/` or refuses it with its reason. A push without a fence, every push to the memory store, a
///    fetch and an open pull request never reach it, and are found to change nothing.
/// 5. Otherwise a token is minted from that installation for the target's repository only,
///    with [`Permissions::for_binding`] of the intention and that finding, so only a push found
///    to change `.github/workflows/` gets `workflows: write`.
/// 6. No token client, or a mint that failed before GitHub was reached
///    ([`MintError::before_request`]), is refused with `UNAVAILABLE`; any other failed mint
///    with `HOST_REFUSED`.
/// 7. A granted credential carries the token, its expiry and the permissions GitHub granted.
///
/// The request's fence is still trusted: the stale-fence refusal belongs to the authenticated
/// credential service. A fenced push to a code repository or a location goes through the push
/// check, which in development mode reads no bundle. One `credential` span records the target,
/// the intention and the outcome, `granted` or the refusal's reason, and nothing else; no token,
/// request or reply is logged.
pub async fn answer<P: PushCheck>(
    record: &ProjectRecord,
    request: &CredentialRequest,
    tokens: &BeeTokens,
    pushes: &P,
) -> CredentialResponse {
    let place = request
        .target
        .as_ref()
        .and_then(|target| target.place.as_ref());
    let span = tracing::info_span!(
        "credential",
        target = %target_name(place),
        intention = intention_name(request.binding.as_ref()),
        outcome = tracing::field::Empty,
    );
    let result = resolve_and_mint(
        record,
        place,
        request.fence.as_ref(),
        request.binding.as_ref(),
        tokens,
        pushes,
    )
    .instrument(span.clone())
    .await;
    let outcome = match &result {
        Ok(_) => "granted",
        Err((reason, _)) => reason_name(*reason),
    };
    span.record("outcome", outcome);
    CredentialResponse {
        request_id: request.request_id.clone(),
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
pub type Refusal = (CredentialDenialReason, String);

/// The credential the rules of [`answer`] grant for `place`, `fence` and `binding`, or why they
/// refuse it.
async fn resolve_and_mint<P: PushCheck>(
    record: &ProjectRecord,
    place: Option<&Place>,
    fence: Option<&CredentialFence>,
    binding: Option<&Binding>,
    tokens: &BeeTokens,
    pushes: &P,
) -> Result<Credential, Refusal> {
    let refuse = |reason, detail: &str| Err((reason, detail.to_owned()));
    let (Some(place), Some(binding)) = (place, binding) else {
        return refuse(
            CredentialDenialReason::UnknownTarget,
            "the request names no target place or no intention",
        );
    };
    let (host, repository, installation_id) = match place {
        Place::RepoKey(key) => {
            let Some(repo) = record
                .repositories()
                .iter()
                .find(|repo| repo.repo_key.as_str() == key)
            else {
                return refuse(
                    CredentialDenialReason::UnknownTarget,
                    "the project names no repository with that repo_key",
                );
            };
            (
                repo.host,
                repo.repository.as_str(),
                repo.installation_id.as_ref(),
            )
        }
        Place::MemoryStore(_) => {
            let store = record.memories();
            (
                store.host,
                store.repository.as_str(),
                store.installation_id.as_ref(),
            )
        }
        Place::Location(target) => {
            let location = match LocationRole::try_from(target.role) {
                Ok(LocationRole::Definitions) => record.definitions(),
                Ok(LocationRole::Settings) => record.settings(),
                Ok(LocationRole::Unspecified) | Err(_) => {
                    return refuse(
                        CredentialDenialReason::UnknownTarget,
                        "the location target names no known role",
                    );
                }
            };
            (
                location.host,
                location.repository.as_str(),
                location.installation_id.as_ref(),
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
    let workflows = match (place, fence, binding) {
        (Place::RepoKey(_) | Place::Location(_), Some(fence), Binding::Push(push)) => {
            pushes
                .workflows(record.id(), fence, push, owner, name)
                .await?
        }
        _ => Workflows::Unchanged,
    };
    let permissions = Permissions::for_binding(binding, workflows);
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

/// The target as the span names it: `memory_store`, `repo_key:<key>`, `location:definitions`,
/// `location:settings`, `location:unknown` for a location naming no known role, or `none` when
/// the request names no place.
fn target_name(place: Option<&Place>) -> String {
    match place {
        Some(Place::RepoKey(key)) => format!("repo_key:{key}"),
        Some(Place::MemoryStore(_)) => "memory_store".to_owned(),
        Some(Place::Location(target)) => match LocationRole::try_from(target.role) {
            Ok(LocationRole::Definitions) => "location:definitions".to_owned(),
            Ok(LocationRole::Settings) => "location:settings".to_owned(),
            Ok(LocationRole::Unspecified) | Err(_) => "location:unknown".to_owned(),
        },
        None => "none".to_owned(),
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

/// The intention as the span names it, or `none` when the request names none.
fn intention_name(binding: Option<&Binding>) -> &'static str {
    match binding {
        Some(Binding::Fetch(_)) => "fetch",
        Some(Binding::Push(_)) => "push",
        Some(Binding::OpenPullRequest(_)) => "open_pull_request",
        None => "none",
    }
}
