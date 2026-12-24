//! The extension traits, reached through `mintswarm_core::ext`: a stub login provider that begins
//! a login in each of auth.v1's cases, the single-tenant tenancy, and the Postgres SecretStore
//! as a `SecretStore`.

#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_core::ext::{
    AuthError, AuthProvider, PgSecretStore, SecretStore, SingleTenant, Tenancy, VerifiedSubject,
};
use mintswarm_domain::ids::{ProjectId, ProviderId};
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, CompleteLoginRequest, CredentialsExpected, DeviceChallenge, Redirect,
    begin_login_response::Start, complete_login_request::Credentials,
};
use mintswarm_proto::common::v1::Secret;

/// A provider that begins every login with `start`, and accepts the token `token`.
struct Stub {
    id: ProviderId,
    start: Start,
    token: &'static str,
}

impl AuthProvider for Stub {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    async fn begin(&self, _request: &BeginLoginRequest) -> Result<Start, AuthError> {
        Ok(self.start.clone())
    }

    async fn complete(&self, request: &CompleteLoginRequest) -> Result<VerifiedSubject, AuthError> {
        match &request.credentials {
            Some(Credentials::Token(token)) if token.value == self.token => Ok(VerifiedSubject {
                subject: String::from("ci-token"),
                display_name: String::from("CI"),
                expires_at: Some(expiry()),
            }),
            Some(Credentials::Token(_)) => Err(AuthError::WrongCredentials),
            _ => Err(AuthError::Refused(String::from("only tokens"))),
        }
    }
}

/// The expiry of the stub's token.
fn expiry() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_900_000_000)
}

fn stub(start: Start) -> Stub {
    Stub {
        id: ProviderId(String::from("token")),
        start,
        token: "t0ken",
    }
}

fn starts() -> Vec<Start> {
    vec![
        Start::Redirect(Redirect {
            url: String::from("https://github.com/login/oauth/authorize"),
        }),
        Start::Device(DeviceChallenge {
            user_code: String::from("ABCD-1234"),
            verification_url: String::from("https://github.com/login/device"),
            ..DeviceChallenge::default()
        }),
        Start::Credentials(CredentialsExpected {}),
    ]
}

/// Takes any provider through the trait.
async fn begin_with(provider: &impl AuthProvider) -> Result<Start, AuthError> {
    provider.begin(&BeginLoginRequest::default()).await
}

#[tokio::test]
async fn a_provider_begins_a_login_in_each_case() {
    for start in starts() {
        let provider = stub(start.clone());
        assert_eq!(provider.id(), &ProviderId(String::from("token")));
        assert_eq!(begin_with(&provider).await, Ok(start));
    }
}

#[tokio::test]
async fn a_provider_completes_a_login_with_the_subject_it_verified() {
    let provider = stub(Start::Credentials(CredentialsExpected {}));
    let request = |token: &str| CompleteLoginRequest {
        credentials: Some(Credentials::Token(Secret {
            value: token.to_owned(),
        })),
        ..CompleteLoginRequest::default()
    };
    assert_eq!(
        provider.complete(&request("t0ken")).await,
        Ok(VerifiedSubject {
            subject: String::from("ci-token"),
            display_name: String::from("CI"),
            expires_at: Some(expiry()),
        })
    );
    let wrong = provider
        .complete(&request("wrong"))
        .await
        .expect_err("a wrong token is refused");
    assert_eq!(wrong, AuthError::WrongCredentials);
    assert!(!format!("{wrong} {wrong:?}").contains("wrong"), "{wrong:?}");
}

#[test]
fn a_single_tenant_gives_one_tenant_for_every_project() {
    let tenancy = SingleTenant::new();
    let ours = tenancy.tenant_of(&ProjectId(String::from("mintswarm")));
    let theirs = tenancy.tenant_of(&ProjectId(String::from("another")));
    assert_eq!(ours, theirs);
    assert_eq!(ours.0, SingleTenant::TENANT);
}

#[test]
fn the_postgres_store_is_a_secret_store() {
    fn store<S: SecretStore>() {}
    store::<PgSecretStore>();
}
