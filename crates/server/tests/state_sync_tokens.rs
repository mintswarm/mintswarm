//! State-sync's writes in `serve` mint a decision-write token: two `evaluate`s over the keeper
//! tracker [`keeper_tracker`] builds, on a scripted local API, with a token source that records
//! every set of permissions asked for. A queued issue with an open blocker gets the `blocked`
//! value and its status, an active issue that gains a blocker gets the blocker note, and a
//! decomposed parent whose only child is completed is closed and gets `done`. It needs no
//! database, no key and no network beyond loopback.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_config::{
    ActionTable, BLOCKED, DONE, NONE, QUEUED, REQUIRED_OPTIONS, StateOption, StateSettings,
    StatusMode, Trust, TrustPermission,
};
use mintswarm_core::state_sync::evaluate::evaluate;
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::state_sync::{Outcome, Settings};
use mintswarm_core::tracker::github::{GitHubTracker, InstallationTokens};
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::watch::{AdmissionSettings, ProjectActions};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::source_ref::SourceRefs;
use mintswarm_domain::tracker::{IssueType, Kinds, Login};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Permissions, Token, TokenError};
use mintswarm_server::state_sync::keeper_tracker;

const REPOSITORY: &str = "acme/widgets";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const MAINTAINER: &str = "maintainer";
/// The token the source gives for the tracker's write set, which holds the decision-write set.
const DECISION: &str = "ghs_decision";
/// The token the source gives for any other set.
const OTHER: &str = "ghs_other";

/// Each ask: the owner, the repository and the permissions.
type Asks = Arc<Mutex<Vec<(String, String, Permissions)>>>;

/// A token source that records each ask and gives [`DECISION`] for the tracker's write set and
/// [`OTHER`] for any other.
struct RecordingTokens {
    asks: Asks,
}

impl InstallationTokens for RecordingTokens {
    async fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        self.asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((owner.to_owned(), repo.to_owned(), permissions.clone()));
        let token = if *permissions == GitHubTracker::<RecordingTokens>::permissions() {
            DECISION
        } else {
            OTHER
        };
        Ok(Token::new(token.to_owned(), u64::MAX))
    }
}

/// Issue 7, queued under the status `Todo`, by the maintainer, with one blocker.
const ISSUE: &str = r#"{
  "id": 3000007, "node_id": "I_kwDOAcmeWidgets7", "number": 7,
  "title": "feat(core): ingest tracker events", "body": "Ingest the events.", "state": "open",
  "html_url": "https://github.com/acme/widgets/issues/7",
  "user": {"login": "maintainer", "id": 1, "type": "User"},
  "labels": [{"id": 11, "name": "mintswarm"}],
  "type": {"id": 21, "name": "Task"},
  "status": {"id": "PS_kwDOAcmeTodo", "name": "Todo"},
  "sub_issues_summary": {"total": 0, "completed": 0, "percent_completed": 0},
  "issue_dependencies_summary": {"blocked_by": 1, "total_blocked_by": 1, "blocking": 0, "total_blocking": 0},
  "created_at": "2026-11-20T09:00:00Z", "updated_at": "2026-11-24T10:00:00Z"
}"#;

/// Issue 7 as a decomposed parent: a plan by the maintainer, in `In progress`, with one
/// sub-issue and no blocker.
const PARENT: &str = r#"{
  "id": 3000007, "node_id": "I_kwDOAcmeWidgets7", "number": 7,
  "title": "feat(core): ingest tracker events", "body": "Ingest the events.", "state": "open",
  "html_url": "https://github.com/acme/widgets/issues/7",
  "user": {"login": "maintainer", "id": 1, "type": "User"},
  "labels": [{"id": 11, "name": "mintswarm"}],
  "type": {"id": 22, "name": "Plan"},
  "status": {"id": "PS_kwDOAcmeProgress", "name": "In progress"},
  "sub_issues_summary": {"total": 1, "completed": 1, "percent_completed": 100},
  "issue_dependencies_summary": {"blocked_by": 0, "total_blocked_by": 0, "blocking": 0, "total_blocking": 0},
  "created_at": "2026-11-20T09:00:00Z", "updated_at": "2026-11-24T10:00:00Z"
}"#;

/// Issue 7's only sub-issue, issue 8, closed as completed.
const SUB_ISSUES: &str = r#"[{
  "id": 3000008, "number": 8, "state": "closed", "state_reason": "completed", "title": "Child",
  "repository_url": "https://api.github.com/repos/acme/widgets",
  "html_url": "https://github.com/acme/widgets/issues/8"
}]"#;

/// GitHub's answer to writing `done` to `msw-state` under the id 301.
const DONE_VALUES: &str = r#"[
  {"issue_field_id":301,"issue_field_name":"msw-state","data_type":"single_select","value":"done",
   "single_select_option":{"id":3013,"name":"done","color":"purple"}}
]"#;

/// The label event that shows who set issue 7's trusted label: the maintainer.
const SETTERS: &str = r#"{"data":{"repository":{"issue":{"timelineItems":{
  "pageInfo":{"hasPreviousPage":false,"startCursor":null},
  "nodes":[{"__typename":"LabeledEvent","label":{"name":"mintswarm"},
    "actor":{"__typename":"User","login":"maintainer"}}]}}}}}"#;

/// Issue 7's blocker, issue 12, open.
const BLOCKERS: &str = r#"[{
  "id": 3000012, "number": 12, "state": "open", "title": "Blocker",
  "repository_url": "https://api.github.com/repos/acme/widgets",
  "html_url": "https://github.com/acme/widgets/issues/12"
}]"#;

/// Issue 7's field values: `msw-state` is `queued` under the id 301.
const QUEUED_VALUES: &str = r#"[
  {"issue_field_id":301,"issue_field_name":"msw-state","data_type":"single_select","value":"queued",
   "single_select_option":{"id":3002,"name":"queued","color":"gray"}}
]"#;

/// GitHub's answer to writing `blocked` to `msw-state` under the id 301.
const BLOCKED_VALUES: &str = r#"[
  {"issue_field_id":301,"issue_field_name":"msw-state","data_type":"single_select","value":"blocked",
   "single_select_option":{"id":3003,"name":"blocked","color":"red"}}
]"#;

/// The repository's planning statuses.
const STATUSES: &str = r#"{"data":{"node":{"repository":{"planningStatuses":{"nodes":[
  {"id":"PS_kwDOAcmeTodo","name":"Todo"},{"id":"PS_kwDOAcmeBlocked","name":"Blocked"},
  {"id":"PS_kwDOAcmeProgress","name":"In progress"},{"id":"PS_kwDOAcmeDone","name":"Done"}]}}}}}"#;

/// GitHub's answer to setting an issue's status.
const SET_STATUS: &str = r#"{"data":{"setIssueStatus":{"clientMutationId":null}}}"#;

/// The keeper's blocker note, as created.
const NOTE: &str = r#"{
  "id": 9001, "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9001",
  "user": {"login": "mintswarm-dev-keeper[bot]", "type": "Bot"},
  "body": "<!-- mintswarm: note -->\n<!-- mintswarm: blockers open=12 -->\nBlocked by #12.",
  "created_at": "2026-11-26T12:00:02Z", "updated_at": "2026-11-26T12:00:02Z"
}"#;

/// Issue 7's field values: `msw-state` is `implementing` under the id 301.
const IMPLEMENTING_VALUES: &str = r#"[
  {"issue_field_id":301,"issue_field_name":"msw-state","data_type":"single_select","value":"implementing",
   "single_select_option":{"id":3009,"name":"implementing","color":"green"}}
]"#;

/// The replies to the active issue 7's evaluation, which reports its new blocker, in the order
/// it makes its requests.
fn active_script() -> Vec<(u16, &'static str)> {
    vec![
        (200, ISSUE),
        (200, "[]"),
        (200, SETTERS),
        (200, BLOCKERS),
        (200, IMPLEMENTING_VALUES),
        (201, NOTE),
    ]
}

/// The replies to the decomposed parent 7's evaluation, which closes it, then writes `done` and
/// its status, in the order it makes its requests.
fn parent_script() -> Vec<(u16, &'static str)> {
    vec![
        (200, PARENT),
        (200, "[]"),
        (200, SETTERS),
        (200, "[]"),
        (200, IMPLEMENTING_VALUES),
        (200, SUB_ISSUES),
        (200, IMPLEMENTING_VALUES),
        (200, PARENT),
        (200, DONE_VALUES),
        (200, PARENT),
        (200, PARENT),
        (200, STATUSES),
        (200, SET_STATUS),
    ]
}

/// The replies to the queued issue 7's evaluation, which writes `blocked` and its status, in the
/// order it makes its requests.
fn queued_script() -> Vec<(u16, &'static str)> {
    vec![
        (200, ISSUE),
        (200, "[]"),
        (200, SETTERS),
        (200, BLOCKERS),
        (200, QUEUED_VALUES),
        (200, QUEUED_VALUES),
        (200, BLOCKED_VALUES),
        (200, ISSUE),
        (200, ISSUE),
        (200, STATUSES),
        (200, SET_STATUS),
    ]
}

fn state() -> StateSettings {
    StateSettings {
        source: FieldSource::Field {
            name: "msw-state".to_owned(),
        },
        status: StatusMode::IssueStatus,
        options: REQUIRED_OPTIONS
            .iter()
            .map(|name| StateOption {
                name: (*name).to_owned(),
                status: match *name {
                    n if n == NONE => None,
                    n if n == QUEUED => Some("Todo".to_owned()),
                    n if n == BLOCKED => Some("Blocked".to_owned()),
                    n if n == DONE => Some("Done".to_owned()),
                    _ => Some("In progress".to_owned()),
                },
            })
            .collect(),
    }
}

fn trust() -> Trust {
    Trust {
        labels: vec!["mintswarm".to_owned()],
        authors: vec![Login(MAINTAINER.to_owned())],
        ..Trust::default()
    }
}

fn admission() -> AdmissionSettings {
    AdmissionSettings {
        trust: trust(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([
            (IssueType::Implementation, "Task".to_owned()),
            (IssueType::Plan, "Plan".to_owned()),
        ]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(60),
        state: Some(state()),
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        short_title: None,
    }
}

fn settings() -> Settings {
    Settings {
        repository: REPOSITORY.to_owned(),
        bot: Login(KEEPER.to_owned()),
        peer_logins: vec![Login(BEE.to_owned())],
        trust: trust().into(),
        state: state(),
        actions: ActionTable::default(),
        commands_since: None,
        sources: Default::default(),
    }
}

/// One evaluation of issue 7 for `cause` over the keeper tracker on a responder scripted with
/// `script`: its outcome, the requests made, and the token asks.
async fn evaluated(
    script: Vec<(u16, &'static str)>,
    cause: &Cause,
) -> (
    Outcome,
    Vec<mintswarm_github::test_fixtures::responder::Request>,
    Vec<(String, String, Permissions)>,
) {
    let server = Responder::start().await;
    for (status, body) in script {
        server.reply(status, body);
    }
    let asks = Asks::default();
    let tracker = keeper_tracker(
        &server.base,
        Arc::new(RecordingTokens {
            asks: Arc::clone(&asks),
        }),
        7,
        &Login(KEEPER.to_owned()),
        &[Login(BEE.to_owned())],
        REPOSITORY,
        &admission(),
        &ResolvedSources::fixture(SourceRefs::empty()),
    )
    .expect("the tracker is built");
    let evaluation = evaluate(&tracker, &settings(), IssueNumber(7), cause, false, false).await;
    let asks = asks.lock().unwrap_or_else(PoisonError::into_inner).clone();
    (evaluation.outcome, server.requests(), asks)
}

#[tokio::test]
async fn state_sync_writes_with_the_tracker_write_token_only() {
    let blocker_added = Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(12),
            repository: REPOSITORY.to_owned(),
            change: BlockerChangeKind::Added,
        }],
    };
    for (case, script, cause) in [
        (
            "a queued issue with an open blocker",
            queued_script(),
            Cause::Sweep,
        ),
        (
            "an active issue gaining a blocker",
            active_script(),
            blocker_added,
        ),
        (
            "a decomposed parent whose only child is completed",
            parent_script(),
            Cause::Sweep,
        ),
    ] {
        let (outcome, requests, asks) = evaluated(script, &cause).await;
        assert_eq!(outcome, Outcome::Written, "{case}");
        let writes: Vec<_> = requests.iter().filter(|request| writes(request)).collect();
        assert!(!writes.is_empty(), "{case}: a write was made");
        for request in writes {
            assert_eq!(
                request.header("authorization"),
                Some(format!("Bearer {DECISION}").as_str()),
                "{case}: {} {}",
                request.method,
                request.path
            );
        }
        assert!(!asks.is_empty(), "{case}");
        for (owner, repo, permissions) in &asks {
            assert_eq!(format!("{owner}/{repo}"), REPOSITORY, "{case}");
            assert!(
                permissions.is_read_only()
                    || *permissions == GitHubTracker::<RecordingTokens>::permissions(),
                "{case}: {permissions:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_decomposed_parent_is_closed_before_its_done_write() {
    let (outcome, requests, _) = evaluated(parent_script(), &Cause::Sweep).await;
    assert_eq!(outcome, Outcome::Written);
    let writes: Vec<_> = requests.iter().filter(|request| writes(request)).collect();
    assert_eq!(writes[0].method, "PATCH");
    assert_eq!(writes[0].path, "/repos/acme/widgets/issues/7");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&writes[0].body).unwrap(),
        serde_json::json!({ "state": "closed", "state_reason": "completed" })
    );
    assert!(
        writes[1].path.ends_with("/issue-field-values"),
        "{} {}",
        writes[1].method,
        writes[1].path
    );
}

/// Whether `request` writes: a REST call other than a `GET`, or a GraphQL mutation.
fn writes(request: &mintswarm_github::test_fixtures::responder::Request) -> bool {
    if request.path == "/graphql" {
        let body: serde_json::Value =
            serde_json::from_str(&request.body).expect("a GraphQL body is JSON");
        body["query"]
            .as_str()
            .is_some_and(|query| query.trim_start().starts_with("mutation"))
    } else {
        request.method != "GET"
    }
}
