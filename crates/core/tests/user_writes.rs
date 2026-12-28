//! A person's writes with their user token against a scripted local GitHub, with no database:
//! each of the eleven writes on its endpoint with the user token, the ids they return, the
//! targets each refuses before any request, and how a 401, a 403, a 404, a rate limit, a field
//! write's refusals on its reads and its write, and an ambiguous comment attempt end. The
//! replies to a user token's writes were not recorded, so they are modelled on the bot fixtures'
//! shapes, with the person's login as their author.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::{Duration, Instant};

use mintswarm_core::action_endpoints::endpoint;
use mintswarm_core::availability::Target;
use mintswarm_core::tracker::github::{
    InvalidTarget, USER_WRITE_RETRY, UserWrite, UserWriteError, UserWrites,
};
use mintswarm_domain::field::{FieldRef, FieldSource};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes;
use mintswarm_github::{Clock, ReviewEvent, Token};
use mintswarm_proto::auth::v1::ActionKind;

const USER_TOKEN: &str = "ghu_us3rT0kenV4lue";
const LOGIN: &str = "octocat";
const REPOSITORY: &str = "acme/widgets";
const ISSUE: u64 = 7;
const PULL: u64 = 40;
const COMMENT_ID: u64 = 7_202_074_597;
/// 2026-11-26T12:00:00Z.
const NOW: u64 = 1_795_694_400;
const COMMENTS_PATH: &str = "/repos/acme/widgets/issues/7/comments";
const VALUES_PATH: &str = "/repos/acme/widgets/issues/7/issue-field-values";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
/// The person's comment as GitHub answers its create, modelled on the bot's.
const POSTED: &str = r#"{
  "id": 9201, "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9201",
  "user": {"login": "octocat", "id": 583231, "type": "User"},
  "body": "Looks right.",
  "created_at": "2026-11-26T12:00:02Z", "updated_at": "2026-11-26T12:00:02Z"
}"#;
/// The probe's page after an ambiguous attempt: the person's landed comment, and a later bot
/// comment with the same body, which a probe by the bot's login would take.
const PROBED: &str = r#"[{
  "id": 9201, "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9201",
  "user": {"login": "octocat", "id": 583231, "type": "User"},
  "body": "Looks right.",
  "created_at": "2026-11-26T12:00:02Z", "updated_at": "2026-11-26T12:00:02Z"
}, {
  "id": 9202, "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9202",
  "user": {"login": "mintswarm-dev-keeper[bot]", "id": 359856778, "type": "Bot"},
  "body": "Looks right.",
  "created_at": "2026-11-26T12:00:05Z", "updated_at": "2026-11-26T12:00:05Z"
}]"#;
/// The person's review as GitHub answers its submission.
const REVIEWED: &str = r#"{
  "id": 3301, "user": {"login": "octocat", "id": 583231, "type": "User"},
  "body": "Reviewed.", "state": "COMMENTED", "submitted_at": "2026-11-26T12:00:03Z",
  "commit_id": "0123456789abcdef0123456789abcdef01234567",
  "html_url": "https://github.com/acme/widgets/pull/40#pullrequestreview-3301"
}"#;
const LABELS: &str = r#"[{"id": 11, "name": "mintswarm"}]"#;
/// Issue 7's field values: Effort is `M` under id 101.
const VALUES: &str = r#"[
  {"issue_field_id":101,"issue_field_name":"Effort","data_type":"single_select","value":"M",
   "single_select_option":{"id":1003,"name":"M","color":"blue"}}
]"#;
/// GitHub's answer to writing `L` to Effort under id 101.
const WRITTEN: &str = r#"[
  {"issue_field_id":101,"issue_field_name":"Effort","data_type":"single_select","value":"L",
   "single_select_option":{"id":1004,"name":"L","color":"yellow"}}
]"#;
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by personal access token"}"#;
const NOT_FOUND: &str = r#"{"message":"Not Found"}"#;
const UNAUTHORISED: &str = r#"{"message":"Bad credentials"}"#;
const REJECTED: &str = r#"{"message":"Validation Failed"}"#;

fn token() -> Token {
    Token::new(USER_TOKEN.to_owned(), u64::MAX)
}

fn login() -> Login {
    Login(LOGIN.to_owned())
}

fn writes(responder: &Responder) -> UserWrites {
    UserWrites::new(&responder.base, Clock::from_fn(|| NOW))
}

fn item() -> Target {
    Target::Item {
        repository: REPOSITORY.to_owned(),
        number: ISSUE,
        owner: None,
    }
}

fn pull() -> Target {
    Target::Pull {
        repository: REPOSITORY.to_owned(),
        number: PULL,
    }
}

fn comment() -> Target {
    Target::Comment {
        repository: REPOSITORY.to_owned(),
        number: ISSUE,
        comment: COMMENT_ID,
    }
}

fn effort() -> FieldRef {
    FieldRef {
        source: FieldSource::Field {
            name: "Effort".into(),
        },
        options: ["S", "M", "L"].map(String::from).to_vec(),
    }
}

fn set_effort() -> UserWrite {
    UserWrite::SetField {
        field: effort(),
        option: Some("L".to_owned()),
    }
}

fn review() -> UserWrite {
    UserWrite::Review {
        commit: RevId(HEAD.to_owned()),
        event: ReviewEvent::Comment,
        body: "Reviewed.".to_owned(),
        comments: Vec::new(),
    }
}

fn body(text: &str) -> String {
    text.to_owned()
}

/// One write of each kind, on a target it fits.
fn every_write() -> Vec<(UserWrite, Target)> {
    vec![
        (
            UserWrite::Comment {
                body: body("Looks right."),
            },
            item(),
        ),
        (
            UserWrite::EditComment {
                body: body("Edited."),
            },
            comment(),
        ),
        (UserWrite::React, comment()),
        (
            UserWrite::UpdateArtefact {
                number: 1,
                body: body("Version 2."),
            },
            item(),
        ),
        (
            UserWrite::AddLabel {
                label: body("mintswarm"),
            },
            item(),
        ),
        (
            UserWrite::RemoveLabel {
                label: body("mintswarm"),
            },
            pull(),
        ),
        (set_effort(), item()),
        (review(), pull()),
        (
            UserWrite::ApproveDesign {
                body: body("Looks right."),
            },
            item(),
        ),
        (
            UserWrite::ApprovePlan {
                body: body("Looks right."),
            },
            item(),
        ),
        (
            UserWrite::ApproveDecomposition {
                body: body("Looks right."),
            },
            item(),
        ),
    ]
}

/// The method and path of each request.
fn summary(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

fn assert_user_token(requests: &[Request]) {
    assert!(!requests.is_empty());
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {USER_TOKEN}").as_str()),
            "{} {}",
            request.method,
            request.path
        );
    }
}

#[test]
fn kinds_cover_every_non_admin_kind() {
    let covered: Vec<ActionKind> = every_write()
        .iter()
        .map(|(write, _)| write.kind())
        .collect();
    let non_admin: Vec<ActionKind> = (0..64)
        .filter_map(|value| ActionKind::try_from(value).ok())
        .filter(|kind| {
            endpoint(*kind)
                .is_some_and(|row| row.offered_to_person && !row.role.at_least(RepoRole::Admin))
        })
        .filter(|kind| *kind != ActionKind::SettingsWrite)
        .collect();
    assert_eq!(non_admin.len(), 11, "{non_admin:?}");
    assert_eq!(
        non_admin
            .iter()
            .map(|kind| *kind as i32)
            .collect::<Vec<_>>(),
        (1..=11).collect::<Vec<_>>()
    );
    for kind in &non_admin {
        assert!(covered.contains(kind), "no user write for {kind:?}");
    }
    assert!(!covered.contains(&ActionKind::Merge));
}

#[test]
fn check_refuses_every_mismatched_target() {
    let targets = [item(), pull(), comment()];
    for (write, fits) in every_write() {
        write.check(&fits).unwrap();
        for target in &targets {
            let allowed = match &write {
                UserWrite::EditComment { .. } | UserWrite::React => {
                    matches!(target, Target::Comment { .. })
                }
                UserWrite::Review { .. } => matches!(target, Target::Pull { .. }),
                UserWrite::Comment { .. }
                | UserWrite::AddLabel { .. }
                | UserWrite::RemoveLabel { .. } => {
                    matches!(target, Target::Item { .. } | Target::Pull { .. })
                }
                _ => matches!(target, Target::Item { .. }),
            };
            assert_eq!(
                write.check(target),
                if allowed {
                    Ok(())
                } else {
                    Err(InvalidTarget { kind: write.kind() })
                },
                "{:?} on {target:?}",
                write.kind()
            );
        }
    }
}

#[tokio::test]
async fn a_mismatched_target_sends_nothing() {
    let responder = Responder::start().await;
    let error = writes(&responder)
        .write(&token(), &login(), &item(), &UserWrite::React)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        UserWriteError::Invalid(InvalidTarget {
            kind: ActionKind::React
        })
    );
    assert!(responder.requests().is_empty());
}

/// What one write sends, the replies it gets, and the id it gives.
type Expected = (
    &'static [&'static str],
    &'static [(u16, &'static str)],
    Option<&'static str>,
);

#[tokio::test]
async fn each_write_sends_its_endpoint_with_the_user_token_and_returns_its_id() {
    let expected: [Expected; 11] = [
        (
            &["POST /repos/acme/widgets/issues/7/comments"],
            &[(201, POSTED)],
            Some("9201"),
        ),
        (
            &["PATCH /repos/acme/widgets/issues/comments/7202074597"],
            &[(200, writes::COMMENT_EDITED)],
            Some("7202074597"),
        ),
        (
            &["POST /repos/acme/widgets/issues/comments/7202074597/reactions"],
            &[(201, writes::REACTION)],
            Some("485182647"),
        ),
        (
            &["PATCH /repos/acme/widgets/issues/7/artifacts/1"],
            &[(200, writes::ARTIFACT_UPDATED)],
            Some("1"),
        ),
        (
            &["POST /repos/acme/widgets/issues/7/labels"],
            &[(200, LABELS)],
            None,
        ),
        (
            &["DELETE /repos/acme/widgets/issues/40/labels/mintswarm"],
            &[(200, "[]")],
            None,
        ),
        (
            &[
                "GET /repos/acme/widgets/issues/7/issue-field-values",
                "POST /repos/acme/widgets/issues/7/issue-field-values",
            ],
            &[(200, VALUES), (200, WRITTEN)],
            None,
        ),
        (
            &["POST /repos/acme/widgets/pulls/40/reviews"],
            &[(200, REVIEWED)],
            Some("3301"),
        ),
        (
            &["POST /repos/acme/widgets/issues/7/comments"],
            &[(201, POSTED)],
            Some("9201"),
        ),
        (
            &["POST /repos/acme/widgets/issues/7/comments"],
            &[(201, POSTED)],
            Some("9201"),
        ),
        (
            &["POST /repos/acme/widgets/issues/7/comments"],
            &[(201, POSTED)],
            Some("9201"),
        ),
    ];
    for ((write, target), (sent, replies, id)) in every_write().into_iter().zip(expected) {
        let responder = Responder::start().await;
        for (status, reply) in replies {
            responder.reply(*status, *reply);
        }
        let written = writes(&responder)
            .write(&token(), &login(), &target, &write)
            .await;
        assert_eq!(written, Ok(id.map(str::to_owned)), "{:?}", write.kind());
        let requests = responder.requests();
        assert_eq!(summary(&requests), sent, "{:?}", write.kind());
        assert_user_token(&requests);
    }
}

#[tokio::test]
async fn label_writes_use_label_writes() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS);
    responder.reply(200, "[]");
    let writes = writes(&responder);
    let label = || body("mintswarm");
    writes
        .write(
            &token(),
            &login(),
            &item(),
            &UserWrite::AddLabel { label: label() },
        )
        .await
        .unwrap();
    writes
        .write(
            &token(),
            &login(),
            &pull(),
            &UserWrite::RemoveLabel { label: label() },
        )
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            "POST /repos/acme/widgets/issues/7/labels",
            "DELETE /repos/acme/widgets/issues/40/labels/mintswarm",
        ]
    );
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(sent, serde_json::json!({ "labels": ["mintswarm"] }));
}

#[tokio::test]
async fn review_uses_review_writes() {
    let responder = Responder::start().await;
    responder.reply(200, REVIEWED);
    let written = writes(&responder)
        .write(&token(), &login(), &pull(), &review())
        .await;
    assert_eq!(written, Ok(Some("3301".to_owned())));
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        ["POST /repos/acme/widgets/pulls/40/reviews"]
    );
    let sent: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        sent,
        serde_json::json!({ "commit_id": HEAD, "body": "Reviewed.", "event": "COMMENT" })
    );
}

/// The error of a comment GitHub answers with `status` and `reply`, and the requests sent.
async fn comment_answered(status: u16, reply: &str) -> (UserWriteError, Vec<Request>) {
    let responder = Responder::start().await;
    responder.reply(status, reply);
    let error = writes(&responder)
        .write(
            &token(),
            &login(),
            &item(),
            &UserWrite::Comment {
                body: body("Looks right."),
            },
        )
        .await
        .unwrap_err();
    (error, responder.requests())
}

#[tokio::test]
async fn a_comment_s_401_403_and_404_are_classified() {
    let (error, requests) = comment_answered(401, UNAUTHORISED).await;
    assert!(
        matches!(error, UserWriteError::Unauthorised { .. }),
        "{error:?}"
    );
    assert_eq!(requests.len(), 1);
    let (error, _) = comment_answered(403, FORBIDDEN).await;
    assert!(matches!(error, UserWriteError::Refused { .. }), "{error:?}");
    let (error, _) = comment_answered(404, NOT_FOUND).await;
    assert!(matches!(error, UserWriteError::Refused { .. }), "{error:?}");
}

#[tokio::test]
async fn a_rate_limit_ends_the_call_at_once_with_its_wait() {
    let responder = Responder::start().await;
    responder.reply_with(
        429,
        &[("retry-after", "60")],
        r#"{"message":"API rate limit exceeded"}"#,
    );
    let started = Instant::now();
    let error = writes(&responder)
        .write(
            &token(),
            &login(),
            &item(),
            &UserWrite::Comment {
                body: body("Looks right."),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        error,
        UserWriteError::RateLimited {
            wait: Duration::from_secs(60)
        }
    );
    assert_eq!(responder.requests().len(), 1);
    assert!(
        started.elapsed() < USER_WRITE_RETRY.total,
        "the wait was not waited out"
    );
}

/// The error of a field write whose replies are `replies`, and the requests sent.
async fn field_answered(replies: &[(u16, &str)]) -> (UserWriteError, Vec<Request>) {
    let responder = Responder::start().await;
    for (status, reply) in replies {
        responder.reply(*status, *reply);
    }
    let error = writes(&responder)
        .write(&token(), &login(), &item(), &set_effort())
        .await
        .unwrap_err();
    (error, responder.requests())
}

fn posts(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|request| request.method == "POST")
        .count()
}

#[tokio::test]
async fn a_field_read_s_401_is_unauthorised_and_writes_nothing() {
    let (error, requests) = field_answered(&[(401, UNAUTHORISED)]).await;
    assert!(
        matches!(error, UserWriteError::Unauthorised { .. }),
        "{error:?}"
    );
    assert_eq!(summary(&requests), [format!("GET {VALUES_PATH}")]);
    assert_eq!(posts(&requests), 0);
}

#[tokio::test]
async fn a_field_read_s_403_is_refused_and_writes_nothing() {
    let (error, requests) = field_answered(&[(403, FORBIDDEN)]).await;
    assert!(matches!(error, UserWriteError::Refused { .. }), "{error:?}");
    assert_eq!(summary(&requests), [format!("GET {VALUES_PATH}")]);
}

#[tokio::test]
async fn a_field_write_s_403_is_refused() {
    let (error, requests) = field_answered(&[(200, VALUES), (403, FORBIDDEN)]).await;
    assert!(matches!(error, UserWriteError::Refused { .. }), "{error:?}");
    assert_eq!(posts(&requests), 1);
}

#[tokio::test]
async fn a_field_write_s_422_and_a_value_mismatch_are_failures() {
    let (error, _) = field_answered(&[(200, VALUES), (422, REJECTED)]).await;
    assert!(matches!(error, UserWriteError::Failed { .. }), "{error:?}");
    let (error, _) = field_answered(&[(200, VALUES), (200, VALUES)]).await;
    assert!(matches!(error, UserWriteError::Failed { .. }), "{error:?}");
}

#[tokio::test]
async fn an_ambiguous_comment_is_found_by_the_person_s_login_and_not_posted_twice() {
    let responder = Responder::start().await;
    responder.drop_connection();
    responder.reply(200, PROBED);
    let written = writes(&responder)
        .write(
            &token(),
            &login(),
            &item(),
            &UserWrite::Comment {
                body: body("Looks right."),
            },
        )
        .await;
    assert_eq!(written, Ok(Some("9201".to_owned())));
    let requests = responder.requests();
    assert_eq!(posts(&requests), 1, "{:?}", summary(&requests));
    assert!(
        requests
            .iter()
            .any(|request| request.method == "GET" && request.path.starts_with(COMMENTS_PATH)),
        "{:?}",
        summary(&requests)
    );
    assert_user_token(&requests);
}
