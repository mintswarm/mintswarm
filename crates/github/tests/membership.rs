//! How a login stands to a repository's owner against a scripted local server answering with
//! recorded-shape replies: the owner's kind from the repository, organisation membership as
//! member or external, a person's repository by owner and push role, bots with no request, a
//! refusal as an error, and the token's permissions for each owner kind.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::project::OwnerKind;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{Membership, MembershipReads, Permissions, ReadError, RetryPolicy, Token};
use serde_json::Value;
use support::Responder;

const TOKEN: &str = "ghs_m3mbersT0kenV4lue";
const REPOSITORY_ORG: &str = include_str!("fixtures/cla/repository-org.json");
const REPOSITORY_USER: &str = include_str!("fixtures/cla/repository-user.json");
const ACTIVE: &str = include_str!("fixtures/cla/org-membership-active.json");
const PENDING: &str = include_str!("fixtures/cla/org-membership-pending.json");
const PERMISSION_WRITE: &str = include_str!("fixtures/cla/permission-write.json");
const PERMISSION_ADMIN: &str = include_str!("fixtures/reads/permission.json");
const PERMISSION_NONE: &str = include_str!("fixtures/reads/permission-none.json");
const REFUSED: &str = include_str!("fixtures/writes/refused.json");

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder, owner: &str, repo: &str) -> MembershipReads {
    MembershipReads::new(&responder.base, owner, repo)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn org(responder: &Responder) -> MembershipReads {
    client(responder, "acme", "widgets")
}

fn person(responder: &Responder) -> MembershipReads {
    client(responder, "ada", "gadgets")
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// The membership of `name` on `reads`' repository, owned by a `kind`, with `reply` scripted.
async fn membership(
    responder: &Responder,
    reads: &MembershipReads,
    kind: OwnerKind,
    name: &str,
    reply: Option<(u16, &str)>,
) -> Result<Membership, ReadError> {
    if let Some((status, body)) = reply {
        responder.reply(status, body);
    }
    reads.read(&token(), kind, &login(name), Some("User")).await
}

#[test]
fn membership_permissions_follow_the_owner_kind() {
    assert_eq!(
        MembershipReads::permissions(OwnerKind::Organisation),
        Permissions::read(["members", "metadata"])
    );
    assert_eq!(
        MembershipReads::permissions(OwnerKind::Person),
        Permissions::read(["metadata"])
    );
}

#[tokio::test]
async fn owner_kind_from_repository() {
    let responder = Responder::start().await;
    responder.reply(200, REPOSITORY_ORG);
    assert_eq!(
        org(&responder).read_owner_kind(&token()).await,
        Ok(OwnerKind::Organisation)
    );
    assert_eq!(responder.requests()[0].path, "/repos/acme/widgets");

    let responder = Responder::start().await;
    responder.reply(200, REPOSITORY_USER);
    assert_eq!(
        person(&responder).read_owner_kind(&token()).await,
        Ok(OwnerKind::Person)
    );

    let responder = Responder::start().await;
    let mut enterprise: Value = serde_json::from_str(REPOSITORY_ORG).unwrap();
    enterprise["owner"]["type"] = "Enterprise".into();
    responder.reply(200, enterprise.to_string());
    let kind = org(&responder).read_owner_kind(&token()).await;
    assert!(
        matches!(kind, Err(ReadError::Unexpected { .. })),
        "{kind:?}"
    );
}

#[tokio::test]
async fn an_active_organisation_member_is_a_member() {
    let responder = Responder::start().await;
    let reads = org(&responder);
    let read = membership(
        &responder,
        &reads,
        OwnerKind::Organisation,
        "charles",
        Some((200, ACTIVE)),
    )
    .await;
    assert_eq!(read, Ok(Membership::Member));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/orgs/acme/memberships/charles");
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_pending_or_unknown_login_is_external() {
    let responder = Responder::start().await;
    let reads = org(&responder);
    let pending = membership(
        &responder,
        &reads,
        OwnerKind::Organisation,
        "grace",
        Some((200, PENDING)),
    )
    .await;
    assert_eq!(pending, Ok(Membership::External));
    let missing = membership(
        &responder,
        &reads,
        OwnerKind::Organisation,
        "mallory",
        Some((404, r#"{"message":"Not Found"}"#)),
    )
    .await;
    assert_eq!(missing, Ok(Membership::External));
}

#[tokio::test]
async fn a_refused_membership_read_is_an_error() {
    let responder = Responder::start().await;
    let reads = org(&responder);
    let read = membership(
        &responder,
        &reads,
        OwnerKind::Organisation,
        "charles",
        Some((403, REFUSED)),
    )
    .await;
    assert!(
        matches!(read, Err(ReadError::Status { status: 403, .. })),
        "{read:?}"
    );
}

#[tokio::test]
async fn a_bot_is_never_external_and_sends_nothing() {
    let responder = Responder::start().await;
    for kind in [OwnerKind::Organisation, OwnerKind::Person] {
        let reads = client(&responder, "acme", "widgets");
        for (name, user_type) in [
            ("dependabot[bot]", None),
            ("Renovate[BOT]", Some("User")),
            ("helper", Some("Bot")),
        ] {
            let read = reads.read(&token(), kind, &login(name), user_type).await;
            assert_eq!(read, Ok(Membership::Bot), "{name}");
        }
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn the_owner_of_a_person_repository_is_a_member_without_a_request() {
    let responder = Responder::start().await;
    let reads = person(&responder);
    for name in ["ada", "ADA"] {
        let read = membership(&responder, &reads, OwnerKind::Person, name, None).await;
        assert_eq!(read, Ok(Membership::Member), "{name}");
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_person_repository_reads_the_push_role() {
    let responder = Responder::start().await;
    let reads = person(&responder);
    let write = membership(
        &responder,
        &reads,
        OwnerKind::Person,
        "charles",
        Some((200, PERMISSION_WRITE)),
    )
    .await;
    assert_eq!(write, Ok(Membership::Member));
    let admin = membership(
        &responder,
        &reads,
        OwnerKind::Person,
        "babbage",
        Some((200, PERMISSION_ADMIN)),
    )
    .await;
    assert_eq!(admin, Ok(Membership::Member));
    let none = membership(
        &responder,
        &reads,
        OwnerKind::Person,
        "no-such-user-msw-0001",
        Some((404, PERMISSION_NONE)),
    )
    .await;
    assert_eq!(none, Ok(Membership::External));
    let read_only = membership(
        &responder,
        &reads,
        OwnerKind::Person,
        "grace",
        Some((200, r#"{"permission":"read","role_name":"triage"}"#)),
    )
    .await;
    assert_eq!(read_only, Ok(Membership::External));
    let paths: Vec<String> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths[0],
        "/repos/ada/gadgets/collaborators/charles/permission"
    );
}
