//! The installation tracker's field id resolution against a scripted local server, as the
//! shared resolution the user-token field write also uses leaves it: the order (the learned id,
//! then the issue's values, then the repository's issue fields, then the organisation's list),
//! what is learned, and the deferral log, which names the operator's step once per deferred call
//! and only for a field neither the repository nor the organisation's list gives. Log lines are caught by a subscriber of the test's own.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::fmt::{Debug, Write as _};
use std::sync::{Arc, Mutex};

use mintswarm_core::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRef, FieldSource};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Fields, IssueType, Login};
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{
    CheckRunWrites, Clock, CommentClient, ContentLimiter, FieldClient, GitHubReads, IssueWrites,
    Kinds, MergeClient, Permissions, PullWrites, RetryPolicy, ReviewWrites, StatusClient, Token,
    TokenError,
};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

const ISSUE: IssueNumber = IssueNumber(7);
const VALUES_PATH: &str = "/repos/acme/widgets/issues/7/issue-field-values";
const ORG_FIELDS_PATH: &str = "/orgs/acme/issue-fields?per_page=100&page=1";
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by integration"}"#;
const GRAPHQL_PATH: &str = "/graphql";
/// The repository's issue fields refused, as GitHub's GraphQL API answers a token that may not
/// read them.
const REPO_REFUSED: &str = r#"{"data":{"repository":null},"errors":[{"type":"FORBIDDEN","path":["repository"],"message":"Resource not accessible by integration"}]}"#;
/// Issue 7's field values: Effort is `M` under id 101.
const VALUES: &str = r#"[
  {"issue_field_id":101,"issue_field_name":"Effort","data_type":"single_select","value":"M",
   "single_select_option":{"id":1003,"name":"M","color":"blue"}}
]"#;
/// GitHub's answer to writing `L` to Effort under id 101.
const WRITTEN_101: &str = r#"[
  {"issue_field_id":101,"issue_field_name":"Effort","data_type":"single_select","value":"L",
   "single_select_option":{"id":1004,"name":"L","color":"yellow"}}
]"#;
/// The deferral log's operator step, as the tracker names it.
const STEP: &str = "set the field on one issue by hand";

struct FixedTokens;

impl InstallationTokens for FixedTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Ok(Token::new("ghs_f1eldT0kenV4lue".to_owned(), u64::MAX))
    }
}

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

fn tracker(responder: &Responder) -> GitHubTracker<FixedTokens> {
    let base = &responder.base;
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    let bot = || Login("mintswarm-dev-keeper[bot]".into());
    let clients = GitHubClients {
        reads: GitHubReads::new(
            base,
            "acme",
            "widgets",
            Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]),
            Vec::new(),
            bot(),
        )
        .unwrap()
        .with_retry(single_attempt()),
        fields: FieldClient::new(base, "acme", "widgets")
            .unwrap()
            .with_retry(single_attempt()),
        statuses: StatusClient::new(base, "acme", "widgets")
            .unwrap()
            .with_retry(single_attempt()),
        comments: CommentClient::new(base, "acme", "widgets", bot(), Arc::clone(&limiter), clock)
            .unwrap()
            .with_retry(single_attempt()),
        writes: IssueWrites::new(base, "acme", "widgets", Arc::clone(&limiter))
            .unwrap()
            .with_retry(single_attempt()),
        merges: MergeClient::new(base, "acme", "widgets")
            .unwrap()
            .with_retry(single_attempt()),
        pulls: PullWrites::new(base, "acme", "widgets", Arc::clone(&limiter))
            .unwrap()
            .with_retry(single_attempt()),
        reviews: ReviewWrites::new(base, "acme", "widgets", Arc::clone(&limiter))
            .unwrap()
            .with_retry(single_attempt()),
        checks: CheckRunWrites::new(base, "acme", "widgets", 4242, limiter)
            .unwrap()
            .with_retry(single_attempt()),
    };
    mintswarm_core::tracker::handles::github_tracker(
        "acme",
        "widgets",
        FixedTokens,
        clients,
        &mintswarm_core::tracker::sources::ResolvedSources::fixture(
            mintswarm_domain::source_ref::SourceRefs::empty(),
        ),
    )
    .expect("a tracker")
}

fn effort() -> FieldRef {
    FieldRef {
        source: FieldSource::Field {
            name: "Effort".into(),
        },
        options: ["S", "M", "L"].map(String::from).to_vec(),
    }
}

fn summary(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

/// A subscriber that keeps each event's fields as one line of `name=value` pairs.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    /// The lines that name the deferral's operator step.
    fn deferrals(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(STEP))
            .cloned()
            .collect()
    }
}

struct LineVisitor(String);

impl Visit for LineVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl Subscriber for Lines {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut visitor = LineVisitor(String::new());
        event.record(&mut visitor);
        self.0.lock().unwrap().push(visitor.0);
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

#[tokio::test]
async fn a_refused_organisation_read_logs_the_deferral_once_per_call() {
    let lines = Lines::default();
    let _guard = tracing::subscriber::set_default(lines.clone());
    let responder = Responder::start().await;
    for _ in 0..2 {
        responder.reply(200, "[]");
        responder.reply(200, REPO_REFUSED);
        responder.reply(403, FORBIDDEN);
    }
    let tracker = tracker(&responder);
    for _ in 0..2 {
        let error = tracker
            .set_field(ISSUE, &effort(), Some("L"))
            .await
            .unwrap_err();
        assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    }
    let deferrals = lines.deferrals();
    assert_eq!(deferrals.len(), 2, "{deferrals:?}");
    for line in &deferrals {
        assert!(line.contains("field=\"Effort\""), "{line}");
        assert!(line.contains("issue=7"), "{line}");
    }
    assert_eq!(
        summary(&responder.requests()),
        [
            format!("GET {VALUES_PATH}"),
            format!("POST {GRAPHQL_PATH}"),
            format!("GET {ORG_FIELDS_PATH}"),
            format!("GET {VALUES_PATH}"),
            format!("POST {GRAPHQL_PATH}"),
            format!("GET {ORG_FIELDS_PATH}"),
        ]
    );
}

#[tokio::test]
async fn an_organisation_list_without_the_field_logs_the_deferral() {
    let lines = Lines::default();
    let _guard = tracing::subscriber::set_default(lines.clone());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, r#"[{"id":202,"name":"Priority"}]"#);
    let error = tracker(&responder)
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    assert_eq!(lines.deferrals().len(), 1);
}

#[tokio::test]
async fn a_failed_organisation_read_is_no_deferral() {
    let lines = Lines::default();
    let _guard = tracing::subscriber::set_default(lines.clone());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(200, REPO_REFUSED);
    responder.reply(502, "");
    let error = tracker(&responder)
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap_err();
    assert!(
        !matches!(error, FieldError::Field(FieldFinding::FieldMissing)),
        "{error:?}"
    );
    assert!(lines.deferrals().is_empty(), "{:?}", lines.deferrals());
}

#[tokio::test]
async fn the_issue_values_come_before_the_organisation_and_their_id_is_learned() {
    let lines = Lines::default();
    let _guard = tracing::subscriber::set_default(lines.clone());
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    responder.reply(200, WRITTEN_101);
    responder.reply(200, WRITTEN_101);
    let tracker = tracker(&responder);
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    // The learned id is used before any read: the second write reads neither the issue's
    // values nor the organisation's list.
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!("GET {VALUES_PATH}"),
            format!("POST {VALUES_PATH}"),
            format!("POST {VALUES_PATH}"),
        ]
    );
    for write in &requests[1..] {
        assert!(write.body.contains(r#""field_id":101"#), "{}", write.body);
    }
    assert!(lines.deferrals().is_empty());
}

#[tokio::test]
async fn a_user_account_s_field_id_comes_from_the_repository() {
    let lines = Lines::default();
    let _guard = tracing::subscriber::set_default(lines.clone());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    // The repository's issue fields in the shape of GitHub's GraphQL schema: a connection over
    // the field union, each field's id in `fullDatabaseId` as a BigInt string.
    responder.reply(
        200,
        r#"{"data":{"repository":{"issueFields":{
             "pageInfo":{"hasNextPage":false,"endCursor":null},
             "nodes":[{"__typename":"IssueFieldSingleSelect","fullDatabaseId":"101",
                       "name":"Effort","options":[{"databaseId":1004,"name":"L"}]}]}}}}"#,
    );
    responder.reply(200, WRITTEN_101);
    tracker(&responder)
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!("GET {VALUES_PATH}"),
            format!("POST {GRAPHQL_PATH}"),
            format!("POST {VALUES_PATH}"),
        ]
    );
    assert!(
        requests[2].body.contains(r#""field_id":101"#),
        "{}",
        requests[2].body
    );
    assert!(!requests.iter().any(|r| r.path.starts_with("/orgs/")));
    assert!(lines.deferrals().is_empty());
}

#[tokio::test]
async fn a_user_account_with_neither_source_defers() {
    let lines = Lines::default();
    let _guard = tracing::subscriber::set_default(lines.clone());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(200, REPO_REFUSED);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let error = tracker(&responder)
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    let deferrals = lines.deferrals();
    assert_eq!(deferrals.len(), 1, "{deferrals:?}");
    assert!(deferrals[0].contains("repository"), "{}", deferrals[0]);
    assert!(deferrals[0].contains("organisation"), "{}", deferrals[0]);
}
