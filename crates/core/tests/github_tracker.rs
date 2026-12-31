//! The GitHub tracker against a scripted local server answering with JSON in the shapes of the
//! `mintswarm-github` fixtures: field ids learned, reused, forgotten and deferred, and the other
//! capabilities over their clients, the reactions, edits, permission reads and pull request
//! reads and merges replaying the recorded fixtures themselves, and the keyed comments,
//! assignments and artefact reads replaying `mintswarm-github`'s hand-written fixtures. The
//! keeper's filing runs on a shared token client that mints through the shared scripted responder.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mintswarm_core::intake::{KeeperFilers, TicketFiler, TicketFilers};
use mintswarm_core::keeper::land::{MergeTokens, TrackerToken};
use mintswarm_core::keeper::landing_success::{
    Before, LandingCheck, OnWait, RESTORED_SUMMARY, RestoreWait, SuccessPost, post_success, restore,
};
use mintswarm_core::keeper_client::{KeeperClient, KeeperError};
use mintswarm_core::mint::MintError;
use mintswarm_core::pins::github::GitHubPinHost;
use mintswarm_core::pins::{HostedRepo, PinHost};
use mintswarm_core::tracker::github::{
    GitHubClients, GitHubTracker, GitHubTrackerError, InstallationTokens,
};
use mintswarm_core::tracker::handles;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::tracker::{
    BlockersListing, CheckRunPosts, Listing, PullConversations, ReadFailure, ReadFailureKind,
};
use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldRead, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::hosting::{CODEOWNERS_PATHS, CodeOwnersFile, Host, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::source_ref::{SourceRefs, Surface};
use mintswarm_domain::tracker::{
    ArtifactReads, AssignmentReason, Assignments, CodeOwners, Collaborators, CommentEdits,
    CommentReads, Comments, Cursor, Dependency, Fields, IssueType, Issues, LabelHistory,
    LabelSetter, Links, Login, MergeOutcome, Merged, Merges, ParentIssue, Reactions, RepoRole,
    RequestedReviewers, ReviewApprovals, ReviewRequests, ReviewThread, ReviewTimeline,
    ReviewTimelineEvent, Reviews, SetBy, Statuses, SubItem, ThreadWrites,
};
use mintswarm_domain::tracker::{CloseReason, IssueState as TrackerIssueState, SubIssue};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::test_fixtures::responder::Responder as SharedResponder;
use mintswarm_github::{
    CheckRunContent, CheckRunError, CheckRunState, CheckRunWrites, Clock, CommentClient,
    CommentError, ContentLimiter, Exhausted, Failure, FieldClient, GitHubReads, GitHubRepoReads,
    IssueFilter, IssueQuery, IssueState, IssueWrites, Kinds, LabelWrites, MergeClient, MergeError,
    NOTE_MARKER, Permissions, PullWriteError, PullWrites, ReadError, RetryPolicy, ReviewWrites,
    SecretBytes, StatusClient, Token, TokenClient, TokenError, WriteError,
    plane_installation_permissions,
};
use mintswarm_rules::render::decision::refusal;
use mintswarm_rules::render::message::{Messages, Reason};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const TOKEN: &str = "ghs_tr4ckerT0kenV4lue";
const BOT: &str = "mintswarm-dev-keeper[bot]";
/// The keeper App's id, which its check run writes look their runs up by.
const APP_ID: u64 = 4242;
const ISSUE: IssueNumber = IssueNumber(7);
const VALUES_PATH: &str = "/repos/acme/widgets/issues/7/issue-field-values";
const ORG_FIELDS_PATH: &str = "/orgs/acme/issue-fields?per_page=100&page=1";
/// Issue 7's field values: Effort is `M` under id 101, Priority `P1` under id 202.
const VALUES: &str = r#"[
  {"issue_field_id":101,"issue_field_name":"Effort","data_type":"single_select","value":"M",
   "single_select_option":{"id":1003,"name":"M","color":"blue"}},
  {"issue_field_id":202,"issue_field_name":"Priority","data_type":"single_select","value":"P1",
   "single_select_option":{"id":2002,"name":"P1","color":"orange"}}
]"#;
/// GitHub's answer to writing `L` to Effort under id 101.
const WRITTEN_101: &str = r#"[
  {"issue_field_id":101,"issue_field_name":"Effort","data_type":"single_select","value":"L",
   "single_select_option":{"id":1004,"name":"L","color":"yellow"}}
]"#;
/// Issue 7's values after Effort was recreated under id 909.
const RECREATED: &str = r#"[
  {"issue_field_id":909,"issue_field_name":"Effort","data_type":"single_select","value":"M",
   "single_select_option":{"id":9003,"name":"M","color":"blue"}}
]"#;
/// GitHub's answer to writing `L` to Effort under id 909.
const WRITTEN_909: &str = r#"[
  {"issue_field_id":909,"issue_field_name":"Effort","data_type":"single_select","value":"L",
   "single_select_option":{"id":9004,"name":"L","color":"yellow"}}
]"#;
const FORBIDDEN: &str = r#"{"message":"Resource not accessible by integration"}"#;
const GRAPHQL_PATH: &str = "/graphql";
/// The repository's issue fields refused, as GitHub's GraphQL API answers a token that may not
/// read them.
const REPO_REFUSED: &str = r#"{"data":{"repository":null},"errors":[{"type":"FORBIDDEN","path":["repository"],"message":"Resource not accessible by integration"}]}"#;
const ISSUE_JSON: &str = r#"{
  "id": 3000007, "node_id": "I_kwDOAcmeWidgets7", "number": 7,
  "title": "feat(core): ingest tracker events", "body": "Ingest the events.", "state": "open",
  "html_url": "https://github.com/acme/widgets/issues/7",
  "user": {"login": "maintainer", "id": 1, "type": "User"},
  "labels": [{"id": 11, "name": "mintswarm"}],
  "type": {"id": 21, "name": "Task"},
  "status": {"id": "PS_kwDOAcmeQueued", "name": "Queued"},
  "sub_issues_summary": {"total": 0, "completed": 0, "percent_completed": 0},
  "issue_dependencies_summary": {"blocked_by": 1, "total_blocked_by": 1, "blocking": 0, "total_blocking": 0},
  "created_at": "2026-11-20T09:00:00Z", "updated_at": "2026-11-24T10:00:00Z"
}"#;
const COMMENTS_JSON: &str = r#"[{
  "id": 501, "user": {"login": "maintainer", "type": "User"}, "body": "Looks right.",
  "created_at": "2026-11-21T08:00:00Z", "updated_at": "2026-11-22T08:00:00Z",
  "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-501"
}]"#;
const STATUSES: &str = r#"{"data":{"node":{"repository":{"planningStatuses":{"nodes":[
  {"id":"PS_kwDOAcmeQueued","name":"Queued"},{"id":"PS_kwDOAcmeDone","name":"Done"}]}}}}}"#;
const SET_STATUS: &str = r#"{"data":{"setIssueStatus":{"clientMutationId":null}}}"#;
/// The fixtures `mintswarm-github` recorded against GitHub, through
/// `mintswarm_github::test_fixtures`.
const REACTION: &str = mintswarm_github::test_fixtures::writes::REACTION;
const COMMENT_EDITED: &str = mintswarm_github::test_fixtures::writes::COMMENT_EDITED;
const ARTIFACT_UPDATED: &str = mintswarm_github::test_fixtures::writes::ARTIFACT_UPDATED;
const REFUSED: &str = mintswarm_github::test_fixtures::writes::REFUSED;
const PERMISSION: &str = mintswarm_github::test_fixtures::reads::PERMISSION;
const PERMISSION_NONE: &str = mintswarm_github::test_fixtures::reads::PERMISSION_NONE;
const PARENT_NONE: &str = mintswarm_github::test_fixtures::reads::PARENT_NONE;
/// `mintswarm-github`'s hand-written fixtures of keyed records, assignees and artefacts, through
/// `mintswarm_github::test_fixtures`.
const CREATED_RECORD: &str = mintswarm_github::test_fixtures::comments::CREATED_RECORD;
const SINCE_RECORD: &str = mintswarm_github::test_fixtures::comments::SINCE_RECORD;
const ASSIGNEES_ISSUE: &str = mintswarm_github::test_fixtures::assignees::ISSUE;
const ASSIGNED_EVENTS: &str = mintswarm_github::test_fixtures::assignees::EVENTS;
const ASSIGNED: &str = mintswarm_github::test_fixtures::assignees::ASSIGNED;
const ASSIGN_DROPPED: &str = mintswarm_github::test_fixtures::assignees::ASSIGN_DROPPED;
const RELEASED: &str = mintswarm_github::test_fixtures::assignees::RELEASED;
const RELEASE_KEPT: &str = mintswarm_github::test_fixtures::assignees::RELEASE_KEPT;
const ARTIFACT: &str = mintswarm_github::test_fixtures::reads::ARTIFACT;
/// 2026-11-26T12:00:00Z, as in `crates/github/tests/comments.rs`.
const NOW: u64 = 1_795_694_400;
/// The probe's first page: comments since [`NOW`] less the probe margin.
const PROBE_PATH: &str =
    "/repos/acme/widgets/issues/7/comments?since=2026-11-26T11%3A59%3A50Z&per_page=100&page=1";
const COMMENTS_PATH: &str = "/repos/acme/widgets/issues/7/comments";
const ASSIGNEES_PATH: &str = "/repos/acme/widgets/issues/7/assignees";
/// The command comment the fixtures' records answer.
const ANSWERED: u64 = 8800;
/// The plane's own logins the assignee fixtures name: an App's bot login, and a login without
/// `[bot]`.
const OWN: [&str; 2] = ["widgets-plane[bot]", "plane-operator"];
const COMMENT_ID: u64 = 7_202_074_597;
const CREATED: &str = r#"{
  "id": 9001, "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9001",
  "user": {"login": "mintswarm-dev-keeper[bot]", "type": "Bot"},
  "body": "<!-- mintswarm: note -->\n<!-- mintswarm: blockers open=12 -->\nBlocked by #12.",
  "created_at": "2026-11-26T12:00:02Z", "updated_at": "2026-11-26T12:00:02Z"
}"#;

/// The recorded pull request fixture of `mintswarm-github`, every reply under its own key, through
/// `mintswarm_github::test_fixtures`.
const PR_400: &str = mintswarm_github::test_fixtures::pulls::PR_400;
const PR: PrNumber = PrNumber(400);
const PULL_PATH: &str = "/repos/acme/widgets/pulls/400";
/// Pull request 400's head in the fixture.
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
/// The token a merge's caller passes in, unlike the token source's [`TOKEN`].
const MERGE_TOKEN: &str = "ghs_m3rgeT0kenV4lue";
const NOT_FOUND: &str = r#"{"message":"Not Found","status":"404"}"#;

/// The permission sets the token source was asked for, in order.
type Asked = Arc<Mutex<Vec<Permissions>>>;

/// The repositories the token source was asked for, as `owner/name`, in order.
type Scoped = Arc<Mutex<Vec<String>>>;

/// A token source that hands out one fixed token and records each set of permissions asked
/// for, and the repository it was asked for.
struct FixedTokens {
    asked: Asked,
    scoped: Scoped,
}

impl InstallationTokens for FixedTokens {
    async fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        self.scoped
            .lock()
            .expect("poisoned")
            .push(format!("{owner}/{repo}"));
        self.asked
            .lock()
            .expect("poisoned")
            .push(permissions.clone());
        Ok(Token::new(TOKEN.to_owned(), u64::MAX))
    }
}

/// The recorded reply under `key` in [`PR_400`], as JSON text.
fn recorded(key: &str) -> String {
    let fixture: Value = serde_json::from_str(PR_400).unwrap();
    fixture
        .get(key)
        .unwrap_or_else(|| panic!("no recorded reply {key}"))
        .to_string()
}

/// A single attempt per request, so each request takes one scripted reply.
fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

fn tracker(responder: &Responder) -> GitHubTracker<FixedTokens> {
    recording_tracker(responder).0
}

/// A tracker over `responder`, and what its token source was asked for.
fn recording_tracker(responder: &Responder) -> (GitHubTracker<FixedTokens>, Asked) {
    let (tracker, asked, _) = tracker_with(responder, Clock::system(), single_attempt());
    (tracker, asked)
}

/// A tracker whose comment client probes at the fixed [`NOW`] and tries a create twice, with
/// millisecond waits, so a 502 on the first POST is probed before a second attempt.
fn probing_tracker(responder: &Responder) -> GitHubTracker<FixedTokens> {
    let two_attempts = RetryPolicy {
        attempts: 2,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    };
    tracker_with(responder, Clock::from_fn(|| NOW), two_attempts).0
}

/// A tracker over `responder` whose comment client times its probes by `clock` and retries
/// with `comments`; every other client makes a single attempt; with what its token source was
/// asked for, and for which repositories.
fn tracker_with(
    responder: &Responder,
    clock: Clock,
    comments: RetryPolicy,
) -> (GitHubTracker<FixedTokens>, Asked, Scoped) {
    let asked = Asked::default();
    let scoped = Scoped::default();
    let tokens = FixedTokens {
        asked: Arc::clone(&asked),
        scoped: Arc::clone(&scoped),
    };
    (
        handles::github_tracker(
            "acme",
            "widgets",
            tokens,
            clients(&responder.base, clock, comments),
            &no_sources(),
        )
        .unwrap(),
        asked,
        scoped,
    )
}

/// A tracker over the shared `responder`, whose replies can carry headers.
fn shared_tracker(responder: &SharedResponder) -> GitHubTracker<FixedTokens> {
    let tokens = FixedTokens {
        asked: Asked::default(),
        scoped: Scoped::default(),
    };
    let clients = clients(&responder.base, Clock::system(), single_attempt());
    handles::github_tracker("acme", "widgets", tokens, clients, &no_sources()).unwrap()
}

/// Scripts a rate limit on `github` that names `wait` seconds.
fn script_limit(github: &SharedResponder, wait: &str) {
    github.reply_with(
        429,
        &[("retry-after", wait)],
        r#"{"message":"API rate limit exceeded"}"#,
    );
}

/// Whether `exhausted` is a call a rate limit ended before anything was sent.
fn unsent(exhausted: &Exhausted) -> bool {
    exhausted.attempts == 0 && matches!(exhausted.last, Failure::RateLimited { wait: Some(_) })
}

/// What `call` gives, which must not wait out a pause first.
async fn at_once<T>(call: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .expect("the call waited out the pause")
}

/// The clients of a tracker on the API at `base`, as [`tracker_with`] describes them.
fn clients(base: &str, clock: Clock, comments: RetryPolicy) -> GitHubClients {
    clients_for(base, "acme", "widgets", clock, comments)
}

/// The clients of a tracker on `owner/repo`, on the API at `base`, as [`clients`] builds them.
fn clients_for(
    base: &str,
    owner: &str,
    repo: &str,
    clock: Clock,
    comments: RetryPolicy,
) -> GitHubClients {
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    GitHubClients {
        reads: GitHubReads::new(
            base,
            owner,
            repo,
            Kinds::issue_types([
                (IssueType::Implementation, "Task".to_owned()),
                (IssueType::Plan, "Epic".to_owned()),
            ]),
            vec![Login("maintainer".into())],
            Login(BOT.into()),
        )
        .unwrap()
        .with_retry(single_attempt()),
        fields: FieldClient::new(base, owner, repo)
            .unwrap()
            .with_retry(single_attempt()),
        statuses: StatusClient::new(base, owner, repo)
            .unwrap()
            .with_retry(single_attempt()),
        comments: CommentClient::new(
            base,
            owner,
            repo,
            Login(BOT.into()),
            Arc::clone(&limiter),
            clock,
        )
        .unwrap()
        .with_retry(comments),
        writes: IssueWrites::new(base, owner, repo, Arc::clone(&limiter))
            .unwrap()
            .with_retry(single_attempt()),
        merges: MergeClient::new(base, owner, repo)
            .unwrap()
            .with_retry(single_attempt()),
        pulls: PullWrites::new(base, owner, repo, Arc::clone(&limiter))
            .unwrap()
            .with_retry(single_attempt()),
        reviews: ReviewWrites::new(base, owner, repo, Arc::clone(&limiter))
            .unwrap()
            .with_retry(single_attempt()),
        checks: CheckRunWrites::new(base, owner, repo, APP_ID, limiter)
            .unwrap()
            .with_retry(single_attempt()),
    }
}

/// A token source whose every token fails with the error its function makes.
struct FailingTokens(fn() -> TokenError);

impl InstallationTokens for FailingTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Err((self.0)())
    }
}

fn effort() -> FieldRef {
    FieldRef {
        source: FieldSource::Field {
            name: "Effort".into(),
        },
        options: ["XS", "S", "M", "L"].map(String::from).to_vec(),
    }
}

fn value(field_id: u64, option_id: u64, name: &str) -> FieldRead {
    FieldRead::Value(FieldValue {
        field_id: Some(field_id),
        option_id: Some(option_id),
        name: name.into(),
    })
}

fn summary(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

fn writes(requests: &[Request]) -> Vec<String> {
    summary(
        &requests
            .iter()
            .filter(|request| ["POST", "PATCH", "PUT", "DELETE"].contains(&request.method.as_str()))
            .cloned()
            .collect::<Vec<_>>(),
    )
}

#[tokio::test]
async fn learns_the_field_id_from_a_values_read() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let tracker = tracker(&responder);
    assert_eq!(
        tracker.read_field(ISSUE, &effort()).await,
        Ok(value(101, 1003, "M"))
    );
    let requests = responder.requests();
    assert_eq!(summary(&requests), [format!("GET {VALUES_PATH}")]);
    assert!(
        requests
            .iter()
            .all(|request| !request.path.starts_with("/orgs/"))
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn reuses_the_learned_id_on_a_later_write() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    responder.reply(200, WRITTEN_101);
    let tracker = tracker(&responder);
    tracker.read_field(ISSUE, &effort()).await.unwrap();
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [format!("GET {VALUES_PATH}"), format!("POST {VALUES_PATH}")]
    );
    assert!(
        requests[1].body.contains(r#""field_id":101"#),
        "{}",
        requests[1].body
    );
    assert!(
        requests[1].body.contains(r#""value":"L""#),
        "{}",
        requests[1].body
    );
}

#[tokio::test]
async fn who_set_an_issues_labels_is_read_with_the_issue_read_token() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"data": {"repository": {"issue": {"timelineItems": {
            "pageInfo": {"hasPreviousPage": false, "startCursor": null},
            "nodes": [{
                "__typename": "LabeledEvent",
                "label": {"name": "mintswarm"},
                "actor": {"__typename": "Bot", "login": "mintswarm-dev-bee"}
            }]
        }}}}}"#,
    );
    let (tracker, asked) = recording_tracker(&responder);
    let setters = tracker
        .read_label_setters(ISSUE, &["mintswarm".to_owned()])
        .await
        .unwrap();
    assert_eq!(
        setters.get("mintswarm"),
        Some(&SetBy::Known(LabelSetter {
            login: Login("mintswarm-dev-bee[bot]".to_owned()),
            bot: true,
        }))
    );
    assert_eq!(
        asked.lock().unwrap().as_slice(),
        [GitHubTracker::<FixedTokens>::issue_read_permissions()]
    );
}

#[test]
fn reads_ask_for_read_only_sets_and_decision_writes_for_a_set_holding_the_decision_write_set() {
    for read in [
        GitHubTracker::<FixedTokens>::read_permissions(),
        GitHubTracker::<FixedTokens>::issue_read_permissions(),
        GitHubTracker::<FixedTokens>::pull_conversation_permissions(),
        GitHubRepoReads::permissions(),
    ] {
        assert!(read.is_read_only(), "{read:?}");
    }
    let write = GitHubTracker::<FixedTokens>::permissions();
    assert_eq!(Permissions::decision_write().outside(&write), None);
    assert_eq!(
        write,
        Permissions::write(["issues", "pull_requests"])
            .and(Permissions::read(["checks", "metadata", "statuses"]))
    );
    assert_eq!(
        KeeperClient::write_permissions(),
        Permissions::decision_write()
    );
}

#[test]
fn the_tracker_sets_are_the_unions_of_the_clients_each_token_serves() {
    assert_eq!(
        GitHubTracker::<FixedTokens>::permissions(),
        GitHubReads::permissions()
            .and(IssueWrites::permissions())
            .and(FieldClient::permissions())
            .and(StatusClient::permissions())
            .and(CommentClient::permissions())
    );
    assert_eq!(
        GitHubTracker::<FixedTokens>::read_permissions(),
        GitHubReads::permissions().and(GitHubRepoReads::permissions())
    );
}

#[test]
fn every_set_the_plane_s_keeper_client_is_asked_for_lies_within_the_plane_set() {
    let plane = plane_installation_permissions();
    for (what, permissions) in [
        ("tracker write", GitHubTracker::<FixedTokens>::permissions()),
        (
            "tracker read",
            GitHubTracker::<FixedTokens>::read_permissions(),
        ),
        (
            "tracker issue read",
            GitHubTracker::<FixedTokens>::issue_read_permissions(),
        ),
        (
            "tracker pull request conversation",
            GitHubTracker::<FixedTokens>::pull_conversation_permissions(),
        ),
        (
            "tracker thread",
            GitHubTracker::<FixedTokens>::thread_permissions(),
        ),
        ("merge", MergeClient::permissions()),
        ("review", ReviewWrites::permissions()),
        ("check run", CheckRunWrites::permissions()),
        ("repository read", GitHubRepoReads::permissions()),
        ("keeper write", KeeperClient::write_permissions()),
        ("labels", LabelWrites::permissions()),
        ("team members", GitHubReads::team_permissions()),
    ] {
        assert_eq!(permissions.outside(&plane), None, "{what}");
    }
}

#[tokio::test]
async fn merge_token_asks_for_merge_only_on_the_one_repository() {
    let responder = Responder::start().await;
    let (tracker, asked, scoped) = tracker_with(&responder, Clock::system(), single_attempt());
    tracker.merge_token().await.unwrap();
    assert_eq!(*asked.lock().unwrap(), vec![Permissions::merge()]);
    assert_eq!(*scoped.lock().unwrap(), vec!["acme/widgets".to_owned()]);
    let tokens = TrackerToken(&tracker);
    for _ in 0..2 {
        MergeTokens::<GitHubTracker<FixedTokens>>::merge_token(&tokens)
            .await
            .unwrap();
    }
    assert_eq!(asked.lock().unwrap().len(), 3);
    assert!(
        asked
            .lock()
            .unwrap()
            .iter()
            .all(|permissions| *permissions == Permissions::merge())
    );
    assert_eq!(scoped.lock().unwrap().len(), 3);
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_limited_merge_refuses_the_next_merge_token() {
    let github = SharedResponder::start().await;
    // The 60 s would fit a merge's total, so only the refusal keeps the next merge from waiting.
    script_limit(&github, "60");
    let tracker = shared_tracker(&github);
    tracker.merge_token().await.unwrap();
    let limited = tracker
        .merge(
            &merge_token(),
            PR,
            RevId(HEAD.into()),
            tracker.neutralise("a title", Surface::SquashTitle),
            tracker.neutralise("", Surface::SquashMessage),
        )
        .await;
    assert!(
        matches!(
            limited,
            Err(GitHubTrackerError::Merge(MergeError::Exhausted(_)))
        ),
        "{limited:?}"
    );

    let refused = |token: Result<Token, GitHubTrackerError>| {
        let error = token.unwrap_err();
        assert!(
            matches!(
                &error,
                GitHubTrackerError::Merge(MergeError::Exhausted(exhausted)) if unsent(exhausted)
            ),
            "{error:?}"
        );
        assert!(error.may_clear(), "the queue retries it");
        assert!(!GitHubTracker::<FixedTokens>::may_have_landed(&error));
    };
    refused(at_once(tracker.merge_token()).await);
    let tokens = TrackerToken(&tracker);
    refused(
        at_once(MergeTokens::<GitHubTracker<FixedTokens>>::merge_token(
            &tokens,
        ))
        .await,
    );
    refused(
        at_once(MergeTokens::<GitHubTracker<FixedTokens>>::merge_token(
            &tracker,
        ))
        .await,
    );
    assert_eq!(sent(&github), [format!("PUT {PULL_PATH}/merge")]);
}

#[tokio::test]
async fn a_rate_limit_pauses_the_next_pin_read() {
    let github = SharedResponder::start().await;
    script_limit(&github, "600");
    github.reply(200, codeowners_contents("CODEOWNERS"));
    let tokens = Arc::new(FixedTokens {
        asked: Asked::default(),
        scoped: Scoped::default(),
    });
    let host = GitHubPinHost::new(&github.base, tokens, Login(BOT.into()));
    let repo = HostedRepo {
        host: Host::Github,
        repository: "acme/widgets".to_owned(),
    };
    let head = host
        .branch_head(&repo, &BranchName("master".into()))
        .await
        .unwrap_err();
    assert!(head.is_rate_limited(), "{head:?}");
    let path = RepoPath(b"CODEOWNERS".to_vec());
    let file = at_once(host.read_file(&repo, &RevId("f".repeat(40)), &path))
        .await
        .unwrap_err();
    assert!(
        matches!(file, RepoReadError::RateLimited { .. }),
        "{file:?}"
    );
    assert_eq!(sent(&github), ["GET /repos/acme/widgets/branches/master"]);
}

#[tokio::test]
async fn a_branch_tip_is_read_with_a_contents_read_token() {
    let responder = Responder::start().await;
    let tip = "f".repeat(40);
    responder.reply(
        200,
        format!(r#"{{"name":"master","commit":{{"sha":"{tip}"}}}}"#),
    );
    let (tracker, asked) = recording_tracker(&responder);
    let head = tracker
        .branch_head(&BranchName("master".into()))
        .await
        .unwrap();
    assert_eq!(head, RevId(tip));
    assert_eq!(*asked.lock().unwrap(), vec![GitHubRepoReads::permissions()]);
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/repos/acme/widgets/branches/master");
}

#[tokio::test]
async fn a_repository_read_classes_its_token_error() {
    let responder = Responder::start().await;
    let failing = |make: fn() -> TokenError| {
        handles::github_tracker(
            "acme",
            "widgets",
            FailingTokens(make),
            clients(&responder.base, Clock::system(), single_attempt()),
            &no_sources(),
        )
        .unwrap()
    };
    let master = BranchName("master".into());
    let permanent: [fn() -> TokenError; 2] = [|| TokenError::NoPermissions, || TokenError::Client];
    for make in permanent {
        let error = failing(make).branch_head(&master).await.unwrap_err();
        assert_eq!(error, RepoReadError::Inaccessible);
    }
    let transient = failing(|| {
        TokenError::Exhausted(Exhausted {
            endpoint: "POST /app/installations/1/access_tokens".to_owned(),
            attempts: 3,
            last: Failure::Timeout,
        })
    });
    let error = transient.branch_head(&master).await.unwrap_err();
    assert!(matches!(error, RepoReadError::Transport(_)), "{error:?}");
    let error = transient
        .branch_head(&BranchName("a..b".into()))
        .await
        .unwrap_err();
    assert_eq!(error, RepoReadError::InvalidBranch);
    let path = RepoPath(b"CODEOWNERS".to_vec());
    let error = transient
        .read_file(&RevId("master".into()), &path)
        .await
        .unwrap_err();
    assert_eq!(error, RepoReadError::InvalidRev);
    let error = transient
        .read_file(&RevId("f".repeat(40)), &RepoPath(b"a/../b".to_vec()))
        .await
        .unwrap_err();
    assert_eq!(error, RepoReadError::InvalidPath);
    let error = transient
        .read_file(&RevId("f".repeat(40)), &path)
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::Transport(_)), "{error:?}");
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_field_write_asks_for_exactly_the_tracker_write_set() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    responder.reply(200, WRITTEN_101);
    let (tracker, asked) = recording_tracker(&responder);
    tracker.read_field(ISSUE, &effort()).await.unwrap();
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    let asked = asked.lock().unwrap();
    assert!(!asked.is_empty());
    assert!(
        asked
            .iter()
            .all(|permissions| *permissions == GitHubTracker::<FixedTokens>::permissions()),
        "{asked:?}"
    );
}

#[tokio::test]
async fn forgets_the_id_after_field_recreated() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    responder.reply(200, RECREATED);
    responder.reply(200, RECREATED);
    responder.reply(200, WRITTEN_909);
    let tracker = tracker(&responder);
    tracker.read_field(ISSUE, &effort()).await.unwrap();
    let error = tracker.read_field(ISSUE, &effort()).await.unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldRecreated));
    assert_eq!(
        tracker.read_field(ISSUE, &effort()).await,
        Ok(value(909, 9003, "M"))
    );
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!("GET {VALUES_PATH}"),
            format!("GET {VALUES_PATH}"),
            format!("GET {VALUES_PATH}"),
            format!("POST {VALUES_PATH}"),
        ]
    );
    assert!(
        requests[3].body.contains(r#""field_id":909"#),
        "{}",
        requests[3].body
    );
}

#[tokio::test]
async fn a_refused_catalogue_read_defers_and_writes_nothing() {
    let responder = Responder::start().await;
    for _ in 0..3 {
        responder.reply(200, "[]");
        responder.reply(200, REPO_REFUSED);
        responder.reply(403, FORBIDDEN);
    }
    let tracker = tracker(&responder);
    let error = tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    assert!(error.should_resolve_again());
    let error = tracker.read_field(ISSUE, &effort()).await.unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    // Nothing was cached: a later write goes to the catalogue again.
    let error = tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    let requests = responder.requests();
    let deferred = [
        format!("GET {VALUES_PATH}"),
        format!("POST {GRAPHQL_PATH}"),
        format!("GET {ORG_FIELDS_PATH}"),
    ];
    assert_eq!(
        summary(&requests),
        deferred.iter().cycle().take(9).cloned().collect::<Vec<_>>()
    );
    // The repository read is a GraphQL query, a POST that writes nothing.
    let written: Vec<String> = writes(&requests)
        .into_iter()
        .filter(|write| *write != format!("POST {GRAPHQL_PATH}"))
        .collect();
    assert!(written.is_empty(), "{written:?}");
}

#[tokio::test]
async fn a_catalogue_id_is_used_and_kept_when_the_issue_shows_none() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(200, REPO_REFUSED);
    responder.reply(
        200,
        r#"[{"id":202,"name":"Priority"},{"id":101,"name":"Effort"}]"#,
    );
    responder.reply(200, WRITTEN_101);
    responder.reply(200, WRITTEN_101);
    let tracker = tracker(&responder);
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    tracker
        .set_field(ISSUE, &effort(), Some("L"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!("GET {VALUES_PATH}"),
            format!("POST {GRAPHQL_PATH}"),
            format!("GET {ORG_FIELDS_PATH}"),
            format!("POST {VALUES_PATH}"),
            format!("POST {VALUES_PATH}"),
        ]
    );
    assert!(
        requests[3].body.contains(r#""field_id":101"#),
        "{}",
        requests[3].body
    );
}

#[tokio::test]
async fn a_limited_field_lookup_pauses_the_next_field_read() {
    let github = SharedResponder::start().await;
    github.reply(200, "[]");
    github.reply(200, REPO_REFUSED);
    script_limit(&github, "600");
    github.reply(200, VALUES);
    let tracker = shared_tracker(&github);
    let error = tracker.read_field(ISSUE, &effort()).await.unwrap_err();
    assert!(matches!(error, FieldError::Exhausted(_)), "{error:?}");
    let error = at_once(tracker.read_field(ISSUE, &effort()))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FieldError::Exhausted(exhausted) if unsent(exhausted)),
        "{error:?}"
    );
    assert_eq!(
        sent(&github),
        [
            format!("GET {VALUES_PATH}"),
            format!("POST {GRAPHQL_PATH}"),
            format!("GET {ORG_FIELDS_PATH}")
        ]
    );
}

#[tokio::test]
async fn a_labels_role_needs_no_id() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"number":7,"labels":[{"name":"effort:M"}]}"#);
    let field = FieldRef {
        source: FieldSource::Labels {
            label: "effort:{option}".into(),
        },
        options: ["S", "M", "L"].map(String::from).to_vec(),
    };
    let read = tracker(&responder).read_field(ISSUE, &field).await;
    assert_eq!(
        read,
        Ok(FieldRead::Value(FieldValue {
            field_id: None,
            option_id: None,
            name: "M".into(),
        }))
    );
    assert_eq!(
        summary(&responder.requests()),
        ["GET /repos/acme/widgets/issues/7"]
    );
}

#[tokio::test]
async fn unsupported_operations_send_nothing() {
    let responder = Responder::start().await;
    let tracker = tracker(&responder);
    let item = SubItem {
        title: "A child".into(),
        body: String::new(),
        labels: Vec::new(),
        issue_type: None,
    };
    let errors = [
        tracker.fetch_ready().await.map(|_| ()).unwrap_err(),
        tracker
            .create_sub_item(ISSUE, item)
            .await
            .map(|_| ())
            .unwrap_err(),
        tracker
            .link_sub_item(ISSUE, IssueNumber(8))
            .await
            .unwrap_err(),
        tracker
            .link_dependency(ISSUE, IssueNumber(8))
            .await
            .unwrap_err(),
    ];
    let operations: Vec<_> = errors
        .iter()
        .map(|error| match error {
            GitHubTrackerError::Unsupported { operation } => *operation,
            other => panic!("not unsupported: {other:?}"),
        })
        .collect();
    assert_eq!(
        operations,
        [
            "fetch_ready",
            "create_sub_item",
            "link_sub_item",
            "link_dependency"
        ]
    );
    assert!(responder.requests().is_empty());
}

/// Issue 7 as GitHub answers a type change, typed `name`, or untyped for `None`.
fn retyped(name: Option<&str>) -> String {
    let mut issue: Value = serde_json::from_str(ISSUE_JSON).unwrap();
    issue["type"] = name.map_or(
        Value::Null,
        |name| serde_json::json!({ "id": 22, "name": name }),
    );
    issue.to_string()
}

#[tokio::test]
async fn set_issue_type_patches_the_mapped_type_name_and_checks_it() {
    let responder = Responder::start().await;
    responder.reply(200, retyped(Some("Epic")));
    let (tracker, asked) = recording_tracker(&responder);
    tracker
        .set_issue_type(ISSUE, IssueType::Plan)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(summary(&requests), ["PATCH /repos/acme/widgets/issues/7"]);
    assert_eq!(
        serde_json::from_str::<Value>(&requests[0].body).unwrap(),
        serde_json::json!({ "type": "Epic" })
    );
    assert_eq!(
        *asked.lock().unwrap(),
        [GitHubTracker::<FixedTokens>::permissions()]
    );
}

#[tokio::test]
async fn set_issue_state_patches_the_state_under_the_tracker_write_token() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE_JSON);
    responder.reply(200, ISSUE_JSON);
    let (tracker, asked) = recording_tracker(&responder);
    tracker
        .set_issue_state(ISSUE, TrackerIssueState::Closed(CloseReason::Completed))
        .await
        .unwrap();
    tracker
        .set_issue_state(ISSUE, TrackerIssueState::Open)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            "PATCH /repos/acme/widgets/issues/7",
            "PATCH /repos/acme/widgets/issues/7"
        ]
    );
    assert_eq!(
        serde_json::from_str::<Value>(&requests[0].body).unwrap(),
        serde_json::json!({ "state": "closed", "state_reason": "completed" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&requests[1].body).unwrap(),
        serde_json::json!({ "state": "open" })
    );
    let write = GitHubTracker::<FixedTokens>::permissions();
    assert_eq!(*asked.lock().unwrap(), [write.clone(), write]);
}

#[tokio::test]
async fn read_sub_issues_lists_the_children_with_their_states() {
    let responder = Responder::start().await;
    let child = |number: u64, state: &str, reason: Option<&str>| {
        serde_json::json!({
            "number": number,
            "state": state,
            "state_reason": reason,
            "repository_url": "https://api.github.com/repos/acme/widgets",
        })
    };
    responder.reply(
        200,
        serde_json::json!([
            child(8, "closed", Some("completed")),
            child(9, "open", None)
        ])
        .to_string(),
    );
    let (tracker, asked) = recording_tracker(&responder);
    let read = tracker.read_sub_issues(ISSUE).await.unwrap();
    assert_eq!(
        read,
        [
            SubIssue {
                repository: "acme/widgets".to_owned(),
                number: IssueNumber(8),
                open: false,
                state_reason: Some("completed".to_owned()),
            },
            SubIssue {
                repository: "acme/widgets".to_owned(),
                number: IssueNumber(9),
                open: true,
                state_reason: None,
            },
        ]
    );
    assert_eq!(
        summary(&responder.requests()),
        ["GET /repos/acme/widgets/issues/7/sub_issues?per_page=100&page=1"]
    );
    assert_eq!(
        *asked.lock().unwrap(),
        [GitHubTracker::<FixedTokens>::permissions()]
    );
}

#[tokio::test]
async fn a_mismatched_type_reply_is_type_not_set() {
    let responder = Responder::start().await;
    responder.reply(200, retyped(Some("Task")));
    responder.reply(200, retyped(None));
    let tracker = tracker(&responder);
    for found in [Some("Task"), None] {
        let error = tracker
            .set_issue_type(ISSUE, IssueType::Plan)
            .await
            .unwrap_err();
        match error {
            GitHubTrackerError::TypeNotSet {
                expected,
                found: reported,
            } => {
                assert_eq!(expected, "Epic");
                assert_eq!(reported.as_deref(), found);
            }
            other => panic!("not a type left unset: {other:?}"),
        }
    }
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn an_unmapped_kind_sends_nothing() {
    let responder = Responder::start().await;
    let error = tracker(&responder)
        .set_issue_type(ISSUE, IssueType::Design)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            GitHubTrackerError::KindNotMapped {
                kind: IssueType::Design
            }
        ),
        "{error:?}"
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_comment_without_a_key_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let error = tracker(&responder)
        .post_comment(ISSUE, format!("{NOTE_MARKER}\nNo key here."))
        .await
        .unwrap_err();
    assert!(
        matches!(error, GitHubTrackerError::Comment(CommentError::Unmarked)),
        "{error:?}"
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_keyed_comment_is_posted_once() {
    let responder = Responder::start().await;
    responder.reply(201, CREATED);
    let body = format!("{NOTE_MARKER}\n<!-- mintswarm: blockers open=12 -->\nBlocked by #12.");
    let comment = tracker(&responder)
        .post_comment(ISSUE, body.clone())
        .await
        .unwrap();
    assert_eq!(comment.id, 9001);
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        ["POST /repos/acme/widgets/issues/7/comments"]
    );
    assert!(
        requests[0].body.contains("blockers open=12"),
        "{}",
        requests[0].body
    );
}

#[tokio::test]
async fn reads_an_issue_with_its_comments() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE_JSON);
    responder.reply(200, COMMENTS_JSON);
    let read = tracker(&responder).read_issue(ISSUE, None).await.unwrap();
    assert_eq!(read.issue.number, ISSUE);
    assert_eq!(read.issue.title, "feat(core): ingest tracker events");
    assert_eq!(read.issue.issue_type, Some(IssueType::Implementation));
    assert_eq!(read.issue.blocked_by, 1);
    assert_eq!(read.comments.len(), 1);
    assert_eq!(read.comments[0].id, 501);
    assert_eq!(read.cursor, Cursor("2026-11-22T08:00:00Z".into()));
}

#[tokio::test]
async fn reads_links_through_the_reads_client() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    responder.reply(200, r#"[{"id":1,"number":8}]"#);
    let links = tracker(&responder).read_links(ISSUE).await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].number, 8);
}

#[tokio::test]
async fn lists_issues_through_the_reads_client_with_the_first_reply_date() {
    let responder = Responder::start().await;
    responder.reply(200, format!("[{ISSUE_JSON}]"));
    let query = IssueQuery {
        state: IssueState::All,
        since: Some("2026-11-28T09:00:00Z".into()),
        labels: vec!["mintswarm".into()],
        creator: Some(Login("maintainer".into())),
    };
    let list = tracker(&responder).list_issues(&query).await.unwrap();
    assert_eq!(list.date, "2026-11-29T10:00:00Z");
    assert_eq!(list.issues.len(), 1);
    assert_eq!(list.issues[0].number, ISSUE);
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        "/repos/acme/widgets/issues?state=all&since=2026-11-28T09%3A00%3A00Z\
         &labels=mintswarm&creator=maintainer&per_page=100&page=1"
    );
}

#[tokio::test]
async fn lists_blockers_with_a_token_of_the_reads_client_alone() {
    let responder = Responder::start().await;
    let reply = r#"{"data":{"repository":{"issues":{
        "pageInfo":{"hasNextPage":false,"endCursor":null},
        "nodes":[{"number":7,"blockedBy":{"nodes":[
            {"number":9,"state":"OPEN","repository":{"nameWithOwner":"acme/other"}}]},
          "timelineItems":{"pageInfo":{"hasPreviousPage":false,"startCursor":null},"nodes":[
            {"__typename":"LabeledEvent","label":{"name":"mintswarm"},
             "actor":{"__typename":"User","login":"zmij"}}]}}]}}}}"#;
    responder.reply(200, reply);
    let (tracker, asked) = recording_tracker(&responder);
    let filter = IssueFilter::Label("mintswarm".into());
    let open = tracker.list_issue_blockers(&filter).await.unwrap();
    assert_eq!(
        open.blockers,
        [(
            ISSUE,
            vec![Dependency {
                repository: "acme/other".into(),
                number: IssueNumber(9),
                open: true,
            }]
        )]
        .into()
    );
    let zmij = SetBy::Known(LabelSetter {
        login: Login("zmij".into()),
        bot: false,
    });
    assert_eq!(open.setters[&ISSUE].get("mintswarm"), Some(&zmij));
    assert_eq!(
        *asked.lock().expect("poisoned"),
        [GitHubReads::permissions()]
    );
    assert_eq!(summary(&responder.requests()), ["POST /graphql"]);
}

#[tokio::test]
async fn each_status_call_opens_its_own_pass() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE_JSON);
    for _ in 0..2 {
        responder.reply(200, ISSUE_JSON);
        responder.reply(200, STATUSES);
        responder.reply(200, SET_STATUS);
    }
    let tracker = tracker(&responder);
    assert_eq!(
        tracker.read_status(ISSUE).await.unwrap().as_deref(),
        Some("Queued")
    );
    tracker.set_status(ISSUE, "Done".into()).await.unwrap();
    tracker.set_status(ISSUE, "Done".into()).await.unwrap();
    let set = [
        String::from("GET /repos/acme/widgets/issues/7"),
        String::from("POST /graphql"),
        String::from("POST /graphql"),
    ];
    let mut expected = vec![String::from("GET /repos/acme/widgets/issues/7")];
    expected.extend(set.iter().cycle().take(6).cloned());
    assert_eq!(summary(&responder.requests()), expected);
}

/// Asserts that `request` is `method path`, sent with the tracker's token.
fn assert_sent(request: &Request, method: &str, path: &str) {
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        (method, path)
    );
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn reacts_plus_one_to_a_comment() {
    let responder = Responder::start().await;
    responder.reply(201, REACTION);
    tracker(&responder)
        .react_plus_one(COMMENT_ID)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_sent(
        &requests[0],
        "POST",
        &format!("/repos/acme/widgets/issues/comments/{COMMENT_ID}/reactions"),
    );
    assert!(
        requests[0].body.contains(r#""content":"+1""#),
        "{}",
        requests[0].body
    );
}

#[tokio::test]
async fn edits_a_comment_and_returns_it() {
    let responder = Responder::start().await;
    responder.reply(200, COMMENT_EDITED);
    let body =
        "<!-- mintswarm: note -->\nScratch comment by mintswarm-dev-bee, edited by the keeper.";
    let comment = tracker(&responder)
        .edit_comment(COMMENT_ID, body.to_owned())
        .await
        .unwrap();
    assert_eq!(comment.id, COMMENT_ID);
    assert_eq!(comment.body, body);
    assert_eq!(comment.updated_at, "2026-11-26T19:54:10Z");
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_sent(
        &requests[0],
        "PATCH",
        &format!("/repos/acme/widgets/issues/comments/{COMMENT_ID}"),
    );
    assert!(
        requests[0].body.contains("edited by the keeper"),
        "{}",
        requests[0].body
    );
}

#[tokio::test]
async fn updates_an_artifact_by_its_number() {
    let responder = Responder::start().await;
    responder.reply(200, ARTIFACT_UPDATED);
    let body = "# Scratch artefact\n\nVersion 2, by the keeper.";
    let artifact = tracker(&responder)
        .update_artifact(ISSUE, 1, body.to_owned())
        .await
        .unwrap();
    assert_eq!(artifact.name, "Scratch artefact");
    assert_eq!(artifact.body, body);
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_sent(
        &requests[0],
        "PATCH",
        "/repos/acme/widgets/issues/7/artifacts/1",
    );
}

#[tokio::test]
async fn a_refused_write_is_kept_as_refused() {
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    responder.reply(403, REFUSED);
    responder.reply(403, REFUSED);
    let tracker = tracker(&responder);
    let errors = [
        tracker.react_plus_one(COMMENT_ID).await.unwrap_err(),
        tracker
            .edit_comment(COMMENT_ID, "Edited.".into())
            .await
            .map(|_| ())
            .unwrap_err(),
        tracker
            .update_artifact(ISSUE, 1, "Updated.".into())
            .await
            .map(|_| ())
            .unwrap_err(),
    ];
    for error in &errors {
        assert!(
            matches!(error, GitHubTrackerError::Write(WriteError::Refused { .. })),
            "{error:?}"
        );
    }
    assert_eq!(responder.requests().len(), 3);
}

#[tokio::test]
async fn reads_a_collaborator_permission() {
    let responder = Responder::start().await;
    responder.reply(200, PERMISSION);
    responder.reply(404, PERMISSION_NONE);
    let tracker = tracker(&responder);
    assert_eq!(
        tracker.read_permission(Login("zmij".into())).await.unwrap(),
        RepoRole::Admin
    );
    assert_eq!(
        tracker
            .read_permission(Login("no-such-user-msw-0001".into()))
            .await
            .unwrap(),
        RepoRole::NoAccess
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_sent(
        &requests[0],
        "GET",
        "/repos/acme/widgets/collaborators/zmij/permission",
    );
    assert_sent(
        &requests[1],
        "GET",
        "/repos/acme/widgets/collaborators/no-such-user-msw-0001/permission",
    );
}

#[tokio::test]
async fn reads_an_issue_parent() {
    let responder = Responder::start().await;
    responder.reply(404, PARENT_NONE);
    responder.reply(
        200,
        r#"{"id": 3000548, "number": 548, "title": "The parent",
            "user": {"login": "maintainer", "type": "User"}}"#,
    );
    let tracker = tracker(&responder);
    assert_eq!(tracker.read_parent(ISSUE).await.unwrap(), None);
    assert_eq!(
        tracker.read_parent(ISSUE).await.unwrap(),
        Some(ParentIssue {
            number: IssueNumber(548),
            author: Some(Login("maintainer".into())),
            author_is_bot: false,
        })
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_sent(request, "GET", "/repos/acme/widgets/issues/7/parent");
    }
}

/// Asserts that every request is a GET sent with the token source's token, without printing it.
fn assert_read_with_the_token(requests: &[Request]) {
    let bearer = format!("Bearer {TOKEN}");
    for request in requests {
        let path = request.path.as_str();
        assert!(
            request.method == "GET" || path == "/graphql",
            "{} {path}",
            request.method
        );
        assert!(
            request.header("authorization") == Some(bearer.as_str()),
            "{path} is not sent with the token source's token"
        );
    }
}

#[tokio::test]
async fn reads_a_pull_its_reviews_and_requested_reviewers() {
    let responder = Responder::start().await;
    for key in ["pull", "reviews", "review_comments", "requested_reviewers"] {
        responder.reply(200, recorded(key));
    }
    let tracker = tracker(&responder);
    let pull = tracker.read_pull(PR).await.unwrap();
    assert_eq!(pull.number, PR);
    assert_eq!(pull.head, RevId(HEAD.into()));
    assert_eq!(pull.mergeable_state.as_deref(), Some("blocked"));
    let reviews = tracker.read_reviews(PR).await.unwrap();
    let states: Vec<_> = reviews
        .iter()
        .map(|review| (review.id, review.state.as_str()))
        .collect();
    assert_eq!(
        states,
        [
            (77, "APPROVED"),
            (78, "COMMENTED"),
            (79, "CHANGES_REQUESTED")
        ]
    );
    let comments = tracker.read_review_comments(PR).await.unwrap();
    assert_eq!(comments[0].id, 901);
    assert_eq!(comments.len(), 2);
    assert_eq!(
        tracker.read_requested_reviewers(PR).await.unwrap(),
        RequestedReviewers {
            users: vec![Login("maintainer".into())],
            teams: vec!["reviewers".into()],
            bots: Vec::new(),
        }
    );
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!("GET {PULL_PATH}"),
            format!("GET {PULL_PATH}/reviews?per_page=100&page=1"),
            format!("GET {PULL_PATH}/comments?per_page=100&page=1"),
            format!("GET {PULL_PATH}/requested_reviewers"),
        ]
    );
    assert_read_with_the_token(&requests);
}

#[tokio::test]
async fn reads_review_threads_across_graphql_pages() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("threads_page_1"));
    responder.reply(200, recorded("threads_page_2"));
    let threads = tracker(&responder).read_review_threads(PR).await.unwrap();
    assert_eq!(
        threads,
        [
            ReviewThread {
                id: "PRRT_kwDOAbCdEs5AAAAB".into(),
                resolved: true,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
            ReviewThread {
                id: "PRRT_kwDOAbCdEs5AAAAC".into(),
                resolved: false,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
            ReviewThread {
                id: "PRRT_kwDOAbCdEs5AAAAD".into(),
                resolved: true,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
        ]
    );
    let requests = responder.requests();
    assert_eq!(summary(&requests), ["POST /graphql", "POST /graphql"]);
    assert_read_with_the_token(&requests);
}

#[tokio::test]
async fn reads_checks_and_statuses_at_a_commit() {
    let responder = Responder::start().await;
    for key in ["check_runs", "check_suites", "status"] {
        responder.reply(200, recorded(key));
    }
    let tracker = tracker(&responder);
    let sha = RevId(HEAD.into());
    let runs = tracker.read_check_runs(sha.clone()).await.unwrap();
    let suites = tracker.read_check_suites(sha.clone()).await.unwrap();
    let status = tracker.read_statuses(sha).await.unwrap();
    assert_eq!(
        runs.iter()
            .map(|run| (run.name.as_str(), run.conclusion.as_deref()))
            .collect::<Vec<_>>(),
        [("rust-test", Some("success")), ("rust-lint", None)]
    );
    assert_eq!(
        suites.iter().map(|suite| suite.id).collect::<Vec<_>>(),
        [2001, 2002]
    );
    assert_eq!(status.state, "failure");
    assert_eq!(status.total_count, 2);
    assert_eq!(status.statuses.len(), 2);
    let commit = format!("/repos/acme/widgets/commits/{HEAD}");
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!("GET {commit}/check-runs?filter=latest&per_page=100&page=1"),
            format!("GET {commit}/check-suites?per_page=100&page=1"),
            format!("GET {commit}/status?per_page=100&page=1"),
        ]
    );
    assert_read_with_the_token(&requests);
}

#[tokio::test]
async fn reads_changed_files() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("files_page_1"));
    let files = tracker(&responder).read_changed_files(PR).await.unwrap();
    let got: Vec<_> = files
        .iter()
        .map(|file| (file.path.as_str(), file.status.as_str()))
        .collect();
    assert_eq!(
        got,
        [
            ("crates/github/src/pulls.rs", "modified"),
            ("crates/github/src/merges.rs", "added"),
        ]
    );
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [format!("GET {PULL_PATH}/files?per_page=100&page=1")]
    );
    assert_read_with_the_token(&requests);
}

#[tokio::test]
async fn pr_reads_ask_for_the_read_permissions_only() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("pull"));
    responder.reply(200, recorded("files_page_1"));
    for _ in CODEOWNERS_PATHS {
        responder.reply(404, NOT_FOUND);
    }
    let (tracker, asked) = recording_tracker(&responder);
    tracker.read_pull(PR).await.unwrap();
    tracker.read_changed_files(PR).await.unwrap();
    tracker.read_codeowners(RevId(HEAD.into())).await.unwrap();
    let read = GitHubTracker::<FixedTokens>::read_permissions();
    let asked = asked.lock().expect("poisoned").clone();
    assert_eq!(asked, [read.clone(), read.clone(), read.clone()]);
    // No write at all.
    assert_ne!(read, GitHubTracker::<FixedTokens>::permissions());
    assert!(read.is_read_only(), "{read:?}");
    assert!(!format!("{read:?}").contains("Write"), "{read:?}");
}

#[tokio::test]
async fn the_review_timeline_is_read_with_the_read_permissions_only() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"[{"event":"review_requested","requested_reviewer":{"login":"alice"}}]"#,
    );
    let (tracker, asked) = recording_tracker(&responder);
    assert_eq!(
        tracker.read_review_timeline(PR).await.unwrap(),
        [ReviewTimelineEvent::Requested {
            login: Login("alice".into())
        }]
    );
    let asked = asked.lock().expect("poisoned").clone();
    assert_eq!(asked, [GitHubTracker::<FixedTokens>::read_permissions()]);
    assert_eq!(
        summary(&responder.requests()),
        ["GET /repos/acme/widgets/issues/400/timeline?per_page=100&page=1"]
    );
}

/// The contents API's answer for a file `name` holding `* @acme/maintainers\n`.
fn codeowners_contents(name: &str) -> String {
    format!(
        r#"{{"type":"file","encoding":"base64","size":20,"name":"{}","path":"{name}",
  "content":"KiBAYWNtZS9tYWludGFpbmVycwo=\n",
  "sha":"3f1c2a9e8b7d6c5f4e3a2b1c0d9e8f7a6b5c4d3e"}}"#,
        name.rsplit('/').next().unwrap_or(name)
    )
}

fn contents_path(file: &str) -> String {
    format!("GET /repos/acme/widgets/contents/{file}?ref={HEAD}")
}

#[tokio::test]
async fn codeowners_is_the_first_of_three_paths() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    responder.reply(200, codeowners_contents("CODEOWNERS"));
    let found = tracker(&responder)
        .read_codeowners(RevId(HEAD.into()))
        .await
        .unwrap();
    assert_eq!(
        found,
        Some(CodeOwnersFile {
            path: RepoPath(b"CODEOWNERS".to_vec()),
            text: "* @acme/maintainers\n".into(),
        })
    );
    let requests = responder.requests();
    // `docs/CODEOWNERS` is never asked for.
    assert_eq!(
        summary(&requests),
        [
            contents_path(".github/CODEOWNERS"),
            contents_path("CODEOWNERS")
        ]
    );
    assert_read_with_the_token(&requests);
}

#[tokio::test]
async fn no_codeowners_file_is_none() {
    let responder = Responder::start().await;
    for _ in CODEOWNERS_PATHS {
        responder.reply(404, NOT_FOUND);
    }
    let found = tracker(&responder)
        .read_codeowners(RevId(HEAD.into()))
        .await
        .unwrap();
    assert_eq!(found, None);
    let expected: Vec<_> = CODEOWNERS_PATHS.iter().map(|p| contents_path(p)).collect();
    assert_eq!(summary(&responder.requests()), expected);
}

#[tokio::test]
async fn codeowners_at_a_moving_ref_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let error = tracker(&responder)
        .read_codeowners(RevId("master".into()))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            GitHubTrackerError::RepoRead(RepoReadError::InvalidRev)
        ),
        "{error:?}"
    );
    assert!(responder.requests().is_empty());
}

fn merge_token() -> Token {
    Token::new(MERGE_TOKEN.to_owned(), u64::MAX)
}

/// A squash message of several commits with a trailer, as `commit_list` writes one.
const SQUASH_MESSAGE: &str = "* feat(domain): read issues\n\n* fix(domain): read pulls\n\n---------\n\nCo-authored-by: Ann <ann@example.com>";

#[tokio::test]
async fn a_pull_request_with_more_commits_than_github_lists_fails_the_read() {
    let responder = Responder::start().await;
    let commits: Value =
        serde_json::from_str(mintswarm_github::test_fixtures::cla::PULL_COMMITS).unwrap();
    let page = |from: usize, count: usize| {
        let page: Vec<Value> = (from..from + count)
            .map(|n| {
                let mut commit = commits[0].clone();
                commit["sha"] = format!("{n:040x}").into();
                commit
            })
            .collect();
        Value::Array(page).to_string()
    };
    responder.reply(200, page(0, 100));
    responder.reply(200, page(100, 100));
    responder.reply(200, page(200, 50));
    let mut pull: Value =
        serde_json::from_str(mintswarm_github::test_fixtures::cla::PULL_COMMITS_PULL).unwrap();
    pull["commits"] = 251.into();
    responder.reply(200, pull.to_string());
    let error = tracker(&responder).read_pull_commits(PR).await.unwrap_err();
    assert!(
        matches!(
            error,
            GitHubTrackerError::CommitsTruncated { pr: PR, total: 251 }
        ),
        "{error:?}"
    );
    assert!(!error.may_clear(), "a longer list never clears");
}

#[tokio::test]
async fn pull_commits_are_read_with_a_read_token() {
    let responder = Responder::start().await;
    responder.reply(200, mintswarm_github::test_fixtures::cla::PULL_COMMITS);
    responder.reply(200, mintswarm_github::test_fixtures::cla::PULL_COMMITS_PULL);
    let (tracker, asked) = recording_tracker(&responder);
    let commits = tracker.read_pull_commits(PR).await.unwrap();
    assert_eq!(
        commits
            .iter()
            .map(|commit| commit.sha.as_str())
            .collect::<Vec<_>>(),
        ["1".repeat(40), "2".repeat(40), "3".repeat(40)]
    );
    assert_eq!(
        commits[0].message,
        "feat(widgets): add the gear\n\nThe gear turns the wheel.\n\nCo-authored-by: Charles Babbage <charles@example.com>"
    );
    assert_eq!(
        summary(&responder.requests()),
        [
            format!("GET {PULL_PATH}/commits?per_page=100&page=1"),
            format!("GET {PULL_PATH}"),
        ]
    );
    assert_eq!(
        *asked.lock().expect("poisoned"),
        [GitHubTracker::<FixedTokens>::read_permissions()]
    );
}

#[tokio::test]
async fn merges_with_the_given_token_and_mints_none() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("merge_ok"));
    let (tracker, asked) = recording_tracker(&responder);
    let outcome = tracker
        .merge(
            &merge_token(),
            PR,
            RevId(HEAD.into()),
            tracker.neutralise(
                "feat(domain): GitHub REST reads (#400)",
                Surface::SquashTitle,
            ),
            tracker.neutralise(SQUASH_MESSAGE, Surface::SquashMessage),
        )
        .await
        .unwrap();
    assert_eq!(
        outcome,
        MergeOutcome::Merged(Merged {
            sha: RevId("6dcb09b5b57875f334f61aebed695e2e4193db5e".into()),
        })
    );
    let requests = responder.requests();
    assert_eq!(summary(&requests), [format!("PUT {PULL_PATH}/merge")]);
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(body["merge_method"], "squash");
    assert_eq!(body["sha"], HEAD);
    assert_eq!(
        body["commit_title"],
        "feat(domain): GitHub REST reads (#400)"
    );
    assert_eq!(body["commit_message"], SQUASH_MESSAGE);
    let authorization = requests[0].header("authorization");
    assert!(
        authorization == Some(format!("Bearer {MERGE_TOKEN}").as_str()),
        "the merge is not sent with the token passed in"
    );
    assert!(
        authorization != Some(format!("Bearer {TOKEN}").as_str()),
        "the merge is sent with the token source's token"
    );
    assert!(
        asked.lock().expect("poisoned").is_empty(),
        "the merge asked the token source"
    );
}

#[tokio::test]
async fn a_moved_head_and_a_refusal_are_outcomes() {
    let responder = Responder::start().await;
    responder.reply(409, recorded("merge_head_moved"));
    responder.reply(405, recorded("merge_not_mergeable"));
    let tracker = tracker(&responder);
    let mut outcomes = Vec::new();
    for _ in 0..2 {
        outcomes.push(
            tracker
                .merge(
                    &merge_token(),
                    PR,
                    RevId(HEAD.into()),
                    tracker.neutralise("Title", Surface::SquashTitle),
                    tracker.neutralise("", Surface::SquashMessage),
                )
                .await
                .unwrap(),
        );
    }
    assert_eq!(
        outcomes,
        [MergeOutcome::HeadMoved, MergeOutcome::NotMergeable]
    );
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn a_failed_merge_says_whether_it_may_have_landed() {
    let responder = Responder::start().await;
    responder.reply(502, r#"{"message":"Server Error"}"#);
    responder.reply(404, NOT_FOUND);
    let tracker = tracker(&responder);
    let mut landed = Vec::new();
    for _ in 0..2 {
        let error = tracker
            .merge(
                &merge_token(),
                PR,
                RevId(HEAD.into()),
                tracker.neutralise("Title", Surface::SquashTitle),
                tracker.neutralise("", Surface::SquashMessage),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, GitHubTrackerError::Merge(_)), "{error:?}");
        landed.push(GitHubTracker::<FixedTokens>::may_have_landed(&error));
    }
    assert_eq!(landed, [true, false]);
    assert!(!GitHubTracker::<FixedTokens>::may_have_landed(
        &GitHubTrackerError::Unsupported { operation: "merge" }
    ));
}

/// A fork pull request's head, which the base repository's checks are posted on.
const FORK_HEAD: &str = "fedcba9876543210fedcba9876543210fedcba98";

#[tokio::test]
async fn a_check_run_post_creates_the_run_on_the_given_commit_with_a_checks_token() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"total_count": 0, "check_runs": []}"#);
    responder.reply(
        201,
        r#"{"id": 31, "status": "completed", "conclusion": "skipped",
            "output": {"title": "Skipped", "summary": "No pipeline.", "annotations_count": 0}}"#,
    );
    let (tracker, asked) = recording_tracker(&responder);
    tracker
        .post_check_run(
            RevId(FORK_HEAD.to_owned()),
            "mintswarm/landing",
            CheckRunState::Skipped,
            &CheckRunContent::new("Skipped", "No pipeline."),
        )
        .await
        .unwrap();
    assert_eq!(
        asked.lock().expect("poisoned").clone(),
        [CheckRunWrites::permissions()]
    );
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            format!(
                "GET /repos/acme/widgets/commits/{FORK_HEAD}/check-runs?\
                 check_name=mintswarm%2Flanding&app_id={APP_ID}&filter=latest"
            ),
            "POST /repos/acme/widgets/check-runs".to_owned(),
        ]
    );
    assert_sent(&requests[1], "POST", "/repos/acme/widgets/check-runs");
    let sent: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(sent["name"], "mintswarm/landing");
    assert_eq!(sent["head_sha"], FORK_HEAD);
    assert_eq!(sent["status"], "completed");
    assert_eq!(sent["conclusion"], "skipped");
}

#[tokio::test]
async fn a_check_run_post_refused_with_422_is_for_good_and_a_500_is_not() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"total_count": 0, "check_runs": []}"#);
    responder.reply(422, r#"{"message":"Validation Failed"}"#);
    responder.reply(500, r#"{"message":"Server Error"}"#);
    let tracker = tracker(&responder);
    let mut for_good = Vec::new();
    for _ in 0..2 {
        let error = tracker
            .post_check_run(
                RevId(HEAD.to_owned()),
                "mintswarm/landing",
                CheckRunState::Skipped,
                &CheckRunContent::new("Skipped", "No pipeline."),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, GitHubTrackerError::CheckRun(_)),
            "{error:?}"
        );
        for_good.push(GitHubTracker::<FixedTokens>::refused_for_good(&error));
    }
    assert_eq!(for_good, [true, false]);
    assert!(!GitHubTracker::<FixedTokens>::refused_for_good(
        &GitHubTrackerError::Unsupported { operation: "post" }
    ));
}

// The scripted responder, as in `crates/github/tests/support/mod.rs`.

/// A request the responder received.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: String,
    pub path: String,
    /// Header names in lower case, with their values.
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A scripted reply: its status and body.
type Reply = (u16, String);

/// The `Date` every scripted reply carries.
const REPLY_DATE: &str = "Sun, 29 Nov 2026 10:00:00 GMT";

/// An HTTP/1.1 responder on a local port that serves one connection at a time, records each
/// request and answers from a script of `(status, body)` replies, one per request, each dated
/// [`REPLY_DATE`].
pub struct Responder {
    pub base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    script: Arc<Mutex<Vec<Reply>>>,
}

impl Responder {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("cannot bind the responder");
        let base = format!(
            "http://{}",
            listener.local_addr().expect("the responder has no address")
        );
        let requests = Arc::new(Mutex::new(Vec::new()));
        let script: Arc<Mutex<Vec<Reply>>> = Arc::new(Mutex::new(Vec::new()));
        let (recorded, replies) = (Arc::clone(&requests), Arc::clone(&script));
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some(request) = read_request(&mut stream).await else {
                    continue;
                };
                recorded.lock().expect("poisoned").push(request);
                let (status, body) = {
                    let mut replies = replies.lock().expect("poisoned");
                    if replies.is_empty() {
                        (500, String::from("{\"message\":\"no reply scripted\"}"))
                    } else {
                        replies.remove(0)
                    }
                };
                let response = format!(
                    "HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\n\
                     Date: {REPLY_DATE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n\
                     {body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            base,
            requests,
            script,
        }
    }

    /// Queues a reply.
    pub fn reply(&self, status: u16, body: impl Into<String>) {
        self.script
            .lock()
            .expect("poisoned")
            .push((status, body.into()));
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("poisoned").clone()
    }
}

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8(data[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let method = start.next()?.to_owned();
    let path = start.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some(Request {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// A plan approval record answering [`ANSWERED`], as the fixtures' records are: steer-marked,
/// with no note marker.
fn record() -> String {
    format!(
        "<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n\
         <!-- mintswarm: answer {ANSWERED} -->\n\n\
         **Plan approved** by `zmij` at `2026-11-26T11:59:40Z`."
    )
}

fn posts(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|request| request.method == "POST")
        .count()
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| Login((*name).to_owned())).collect()
}

#[tokio::test]
async fn a_steer_record_is_posted_once() {
    let responder = Responder::start().await;
    responder.reply(201, CREATED_RECORD);
    let comment = probing_tracker(&responder)
        .post_comment(ISSUE, record())
        .await
        .unwrap();
    assert_eq!(comment.id, 9101);
    assert_eq!(comment.body, record());
    let requests = responder.requests();
    assert_eq!(summary(&requests), [format!("POST {COMMENTS_PATH}")]);
}

#[tokio::test]
async fn a_record_whose_post_was_lost_is_found_by_the_probe() {
    let responder = Responder::start().await;
    responder.reply(502, r#"{"message":"Bad Gateway"}"#);
    responder.reply(200, SINCE_RECORD);
    let comment = probing_tracker(&responder)
        .post_comment(ISSUE, record())
        .await
        .unwrap();
    // The landed own record, not the older one or someone else's copy.
    assert_eq!(comment.id, 9102);
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [format!("POST {COMMENTS_PATH}"), format!("GET {PROBE_PATH}")]
    );
    assert_eq!(posts(&requests), 1);
}

#[tokio::test]
async fn an_answer_whose_post_was_lost_is_found_by_its_answer_line() {
    let responder = Responder::start().await;
    responder.reply(502, r#"{"message":"Bad Gateway"}"#);
    // The landed own comment carries the answer line the refusal is keyed by.
    responder.reply(200, SINCE_RECORD);
    let comment = probing_tracker(&responder)
        .post_comment(
            ISSUE,
            refusal(&Messages::builtin(), ANSWERED, &Reason::new("NoPackage"))
                .expect("the default renders")
                .text,
        )
        .await
        .unwrap();
    assert_eq!(comment.id, 9102);
    let requests = responder.requests();
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, PROBE_PATH);
    assert_eq!(posts(&requests), 1);
    assert_eq!(requests.len(), 2);
}

#[tokio::test]
async fn release_removes_only_the_own_assignments() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(200, ASSIGNED_EVENTS);
    responder.reply(200, RELEASED);
    tracker(&responder)
        .with_own_logins(logins(&OWN))
        .release(ISSUE)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            "GET /repos/acme/widgets/issues/7".to_owned(),
            "GET /repos/acme/widgets/issues/7/events?per_page=100&page=1".to_owned(),
            format!("DELETE {ASSIGNEES_PATH}"),
        ]
    );
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({ "assignees": ["alice", "erin", "grace"] })
    );
}

#[tokio::test]
async fn release_without_own_logins_removes_none() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(200, ASSIGNED_EVENTS);
    tracker(&responder).release(ISSUE).await.unwrap();
    assert!(writes(&responder.requests()).is_empty());
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn the_own_assignees_are_those_release_would_remove() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(200, ASSIGNED_EVENTS);
    let own = tracker(&responder)
        .with_own_logins(logins(&OWN))
        .own_assignees(ISSUE)
        .await
        .unwrap();
    assert_eq!(own, logins(&["alice", "erin", "grace"]));
    assert!(writes(&responder.requests()).is_empty());
}

#[tokio::test]
async fn release_named_removes_only_the_own_assignments_it_is_given() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(200, ASSIGNED_EVENTS);
    responder.reply(200, RELEASED);
    // A person assigned bob, and grace is not named.
    tracker(&responder)
        .with_own_logins(logins(&OWN))
        .release_named(ISSUE, logins(&["Erin", "bob", "alice"]))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            "GET /repos/acme/widgets/issues/7".to_owned(),
            "GET /repos/acme/widgets/issues/7/events?per_page=100&page=1".to_owned(),
            format!("DELETE {ASSIGNEES_PATH}"),
        ]
    );
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(body, serde_json::json!({ "assignees": ["alice", "erin"] }));
}

#[tokio::test]
async fn release_named_without_an_own_assignment_sends_no_write() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(200, ASSIGNED_EVENTS);
    tracker(&responder)
        .with_own_logins(logins(&OWN))
        .release_named(ISSUE, logins(&["bob", "heidi"]))
        .await
        .unwrap();
    assert_eq!(responder.requests().len(), 2);
    assert!(writes(&responder.requests()).is_empty());
}

#[tokio::test]
async fn assign_skips_a_login_already_assigned() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(201, ASSIGNED);
    tracker(&responder)
        .assign(ISSUE, logins(&["Bob", "heidi"]), AssignmentReason::Plan)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            "GET /repos/acme/widgets/issues/7".to_owned(),
            format!("POST {ASSIGNEES_PATH}"),
        ]
    );
    let body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(body, serde_json::json!({ "assignees": ["heidi"] }));
}

#[tokio::test]
async fn assign_with_every_login_assigned_sends_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    tracker(&responder)
        .assign(ISSUE, logins(&["alice", "bob"]), AssignmentReason::Plan)
        .await
        .unwrap();
    assert!(writes(&responder.requests()).is_empty());
}

#[tokio::test]
async fn an_unchanged_login_fails_the_assignment_change() {
    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(201, ASSIGN_DROPPED);
    let error = tracker(&responder)
        .assign(ISSUE, logins(&["heidi"]), AssignmentReason::Plan)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, GitHubTrackerError::AssigneesUnchanged { logins: left }
            if *left == logins(&["heidi"])),
        "{error:?}"
    );

    let responder = Responder::start().await;
    responder.reply(200, ASSIGNEES_ISSUE);
    responder.reply(200, ASSIGNED_EVENTS);
    responder.reply(200, RELEASE_KEPT);
    let error = tracker(&responder)
        .with_own_logins(logins(&OWN))
        .release(ISSUE)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, GitHubTrackerError::AssigneesUnchanged { logins: left }
            if *left == logins(&["erin"])),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_missing_artefact_reads_as_not_found() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    let error = tracker(&responder)
        .read_artifact(ISSUE, 9)
        .await
        .unwrap_err();
    assert_eq!(error.read_failure(), ReadFailureKind::NotFound, "{error:?}");
}

#[tokio::test]
async fn reads_an_artifact_by_its_number() {
    let responder = Responder::start().await;
    responder.reply(200, ARTIFACT);
    let artifact = tracker(&responder).read_artifact(ISSUE, 2).await.unwrap();
    assert_eq!(artifact.name, "plan");
    assert_eq!(artifact.body, "# Plan\n\nA GET-only client.");
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_sent(
        &requests[0],
        "GET",
        "/repos/acme/widgets/issues/7/artifacts/2",
    );
}

#[tokio::test]
async fn a_pull_request_conversation_read_asks_for_pull_requests_read_too() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE_JSON);
    responder.reply(200, COMMENTS_JSON);
    let (tracker, asked) = recording_tracker(&responder);
    tracker.read_pull_conversation(PrNumber(7)).await.unwrap();
    let conversation = GitHubTracker::<FixedTokens>::pull_conversation_permissions();
    assert_eq!(
        asked.lock().expect("poisoned").as_slice(),
        std::slice::from_ref(&conversation)
    );
    assert_eq!(
        conversation,
        Permissions::read(["issues", "metadata", "pull_requests"])
    );
    assert_ne!(conversation, Permissions::read(["issues", "metadata"]));
    assert_eq!(
        summary(&responder.requests()),
        [
            "GET /repos/acme/widgets/issues/7".to_owned(),
            "GET /repos/acme/widgets/issues/7/comments?per_page=100&page=1".to_owned(),
        ]
    );
}

#[tokio::test]
async fn issue_and_comment_reads_ask_for_issues_read_and_a_thread_write_for_the_merge_set() {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE_JSON);
    responder.reply(200, COMMENTS_JSON);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    // The thread write reads the thread first, then sends the reply and the resolve.
    responder.reply(
        200,
        r#"{"data":{"node":{"isResolved":false,"comments":{"nodes":[{"body":"**F1 · major**"}]}}}}"#,
    );
    responder.reply(
        200,
        r#"{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}"#,
    );
    let (tracker, asked) = recording_tracker(&responder);
    tracker.read_issue(ISSUE, None).await.unwrap();
    assert_eq!(tracker.read_comment(404).await.unwrap(), None);
    tracker
        .reply_and_resolve("PRRT_1".to_owned(), "Fixed.".to_owned())
        .await
        .unwrap();
    let issues = GitHubTracker::<FixedTokens>::issue_read_permissions();
    let threads = GitHubTracker::<FixedTokens>::thread_permissions();
    let asked = asked.lock().expect("poisoned").clone();
    assert_eq!(asked, [issues.clone(), issues.clone(), threads.clone()]);
    assert_eq!(issues, Permissions::read(["issues", "metadata"]));
    assert_eq!(
        threads,
        Permissions::write(["pull_requests", "contents"]).and(Permissions::read(["metadata"]))
    );
    let requests = responder.requests();
    assert_eq!(
        summary(&requests),
        [
            "GET /repos/acme/widgets/issues/7".to_owned(),
            "GET /repos/acme/widgets/issues/7/comments?per_page=100&page=1".to_owned(),
            "GET /repos/acme/widgets/issues/comments/404".to_owned(),
            "POST /graphql".to_owned(),
            "POST /graphql".to_owned(),
        ]
    );
}

#[tokio::test]
async fn an_approval_submits_approve_at_the_sha_with_a_review_token_of_its_own() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        format!(
            r#"{{"id": 77, "user": {{"login": "{BOT}", "type": "Bot"}}, "state": "APPROVED",
            "body": "Approved.", "commit_id": "{HEAD}", "submitted_at": "2026-11-26T12:00:00Z",
            "html_url": "https://github.com/acme/widgets/pull/400#pullrequestreview-77"}}"#
        ),
    );
    let (tracker, asked) = recording_tracker(&responder);
    let review = tracker
        .approve(PR, RevId(HEAD.to_owned()), "Approved.".to_owned())
        .await
        .unwrap();
    assert_eq!(review.id, 77);
    assert_eq!(review.state, "APPROVED");
    assert_eq!(review.author, Login(BOT.to_owned()));
    let asked = asked.lock().expect("poisoned").clone();
    assert_eq!(asked, [ReviewWrites::permissions()]);
    assert_eq!(
        ReviewWrites::permissions(),
        Permissions::write(["pull_requests"]).and(Permissions::read(["metadata"]))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_sent(
        &requests[0],
        "POST",
        "/repos/acme/widgets/pulls/400/reviews",
    );
    let sent: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(sent["event"], "APPROVE");
    assert_eq!(sent["commit_id"], HEAD);
    assert_eq!(sent["body"], "Approved.");
    assert!(sent.get("comments").is_none());
}

// ---------------------------------------------------------------------------------------------
// The keeper's filing over a shared token client, minting through the shared scripted responder.

/// The installation the keeper's token client finds on `acme/widgets`.
const KEEPER_INSTALLATION: u64 = 77;
/// A keeper token's expiry, well past [`NOW`].
const KEEPER_EXPIRES_AT: &str = "2027-01-15T09:00:00Z";
/// GitHub's answer to a create of issue 13, typed `Task` and carrying both labels sent.
const FILED: &str = r#"{
  "id": 5000013, "number": 13, "html_url": "https://github.com/acme/widgets/issues/13",
  "type": {"id": 21, "name": "Task"},
  "labels": [{"name": "mintswarm"}, {"name": "component:core"}]
}"#;
const LABELS_PATH: &str = "/repos/acme/widgets/issues/7/labels";
const ISSUES_PATH: &str = "/repos/acme/widgets/issues";
const ACCESS_TOKENS_PATH: &str = "/app/installations/77/access_tokens";

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("github-tracker")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).expect("the key directory is created");
        let path = dir.join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&path)
            .arg("2048")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key, and is missing");
        assert!(status.success(), "openssl genrsa failed");
        let key = std::fs::read(&path).expect("the private key reads");
        let _ = std::fs::remove_dir_all(&dir);
        key
    })
}

/// The keeper's token client on `github`, holding the test key in memory, at the fixed
/// [`NOW`], one attempt per request: no key store is read.
fn keeper_tokens(github: &SharedResponder) -> Arc<TokenClient> {
    Arc::new(
        TokenClient::with_app_key(
            github.base.clone(),
            APP_ID,
            SecretBytes::new(private_key().to_vec()),
            Clock::from_fn(|| NOW),
            mintswarm_github::Sources::from_records([]),
        )
        .unwrap()
        .with_retry(single_attempt()),
    )
}

/// The keeper on `acme/widgets` over `github`, minting with `tokens`, mapping `Implementation`
/// to `Task`, one attempt per request.
fn keeper_with(github: &SharedResponder, tokens: Arc<TokenClient>) -> KeeperClient {
    handles::keeper_client(
        "acme",
        "widgets",
        &github.base,
        single_attempt(),
        tokens,
        APP_ID,
        Login(BOT.into()),
        vec![Login(BOT.into())],
        &no_sources(),
    )
    .unwrap()
    .with_kinds(Kinds::issue_types([(
        IssueType::Implementation,
        "Task".to_owned(),
    )]))
    .unwrap()
}

/// Scripts one mint on `github`: the installation lookup, then the access token.
fn script_mint(github: &SharedResponder) {
    github.reply(200, format!(r#"{{"id": {KEEPER_INSTALLATION}}}"#));
    github.reply(
        201,
        format!(r#"{{"token": "ghs_k33perT0kenV4lue", "expires_at": "{KEEPER_EXPIRES_AT}"}}"#),
    );
}

/// A keeper over a fresh shared responder, with one mint scripted.
async fn minted_keeper() -> (SharedResponder, KeeperClient) {
    let github = SharedResponder::start().await;
    script_mint(&github);
    let keeper = keeper_with(&github, keeper_tokens(&github));
    (github, keeper)
}

fn submitted() -> SubItem {
    SubItem {
        title: "feat(core): submit a ticket".into(),
        body: "Submitted from a draft.".into(),
        labels: vec!["mintswarm".into(), "component:core".into()],
        issue_type: Some(IssueType::Implementation),
    }
}

/// The method and path of each request `github` received.
fn sent(github: &SharedResponder) -> Vec<String> {
    github
        .requests()
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

fn mint_requests() -> [String; 2] {
    [
        "GET /repos/acme/widgets/installation".to_owned(),
        format!("POST {ACCESS_TOKENS_PATH}"),
    ]
}

#[tokio::test]
async fn with_tokens_files_with_a_shared_token_client() {
    let github = SharedResponder::start().await;
    script_mint(&github);
    github.reply(201, FILED);
    github.reply(201, FILED);
    let tokens = keeper_tokens(&github);
    let first = keeper_with(&github, Arc::clone(&tokens));
    let second = keeper_with(&github, Arc::clone(&tokens));
    first.create_item(submitted()).await.unwrap();
    second.create_item(submitted()).await.unwrap();
    let [lookup, mint] = mint_requests();
    assert_eq!(
        sent(&github),
        [
            lookup,
            mint,
            format!("POST {ISSUES_PATH}"),
            format!("POST {ISSUES_PATH}")
        ],
        "one mint serves both clients"
    );
    let requests = github.requests();
    for create in &requests[2..] {
        assert_eq!(
            create.header("authorization"),
            Some("Bearer ghs_k33perT0kenV4lue")
        );
    }
}

#[tokio::test]
async fn create_item_sends_a_parentless_create_with_type_and_labels() {
    let (github, keeper) = minted_keeper().await;
    github.reply(201, FILED);
    let filed = keeper.create_item(submitted()).await.unwrap();
    assert_eq!(filed.number, IssueNumber(13));
    assert_eq!(filed.issue_type, Some(IssueType::Implementation));
    assert_eq!(filed.author, Login(BOT.into()));
    let requests = github.requests();
    let [lookup, mint] = mint_requests();
    assert_eq!(sent(&github), [lookup, mint, format!("POST {ISSUES_PATH}")]);
    let grant: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        grant["permissions"],
        serde_json::json!({"issues": "write", "pull_requests": "write", "metadata": "read"})
    );
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "title": "feat(core): submit a ticket",
            "body": "Submitted from a draft.",
            "labels": ["mintswarm", "component:core"],
            "type": "Task",
        })
    );
}

#[tokio::test]
async fn create_sub_item_links_through_the_shared_helper() {
    let (github, keeper) = minted_keeper().await;
    github.reply(201, FILED);
    github.reply(201, "{}");
    let filed = keeper.create_sub_item(ISSUE, submitted()).await.unwrap();
    assert_eq!(filed.number, IssueNumber(13));
    let requests = github.requests();
    let [lookup, mint] = mint_requests();
    assert_eq!(
        sent(&github),
        [
            lookup,
            mint,
            format!("POST {ISSUES_PATH}"),
            "POST /repos/acme/widgets/issues/7/sub_issues".to_owned()
        ]
    );
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(body["type"], "Task");
    let link: Value = serde_json::from_str(&requests[3].body).unwrap();
    assert_eq!(link, serde_json::json!({"sub_issue_id": 5_000_013}));
}

/// [`FILED`] with its `type` as `kind` and its labels as `labels`.
fn filed_with(kind: &str, labels: &str) -> String {
    let mut reply: Value = serde_json::from_str(FILED).unwrap();
    reply["type"] = serde_json::from_str(kind).unwrap();
    reply["labels"] = serde_json::from_str(labels).unwrap();
    reply.to_string()
}

const BOTH_LABELS: &str = r#"[{"name": "mintswarm"}, {"name": "component:core"}]"#;

#[tokio::test]
async fn create_item_without_the_type_is_type_not_set() {
    let (github, keeper) = minted_keeper().await;
    github.reply(201, filed_with("null", BOTH_LABELS));
    let error = keeper.create_item(submitted()).await.unwrap_err();
    assert!(
        matches!(
            &error,
            KeeperError::Tracker(GitHubTrackerError::TypeNotSet { expected, found: None })
                if expected == "Task"
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn create_item_missing_a_label_is_labels_not_set() {
    let (github, keeper) = minted_keeper().await;
    github.reply(
        201,
        filed_with(r#"{"name": "Task"}"#, r#"[{"name": "mintswarm"}]"#),
    );
    let error = keeper.create_item(submitted()).await.unwrap_err();
    assert!(
        matches!(
            &error,
            KeeperError::Tracker(GitHubTrackerError::LabelsNotSet { issue, missing })
                if *issue == IssueNumber(13) && missing == &["component:core".to_owned()]
        ),
        "{error:?}"
    );

    let (github, keeper) = minted_keeper().await;
    github.reply(
        201,
        filed_with(
            r#"{"name": "Task"}"#,
            r#"[{"name": "MintSwarm"}, {"name": "Component:Core"}]"#,
        ),
    );
    let filed = keeper.create_item(submitted()).await.unwrap();
    assert_eq!(filed.labels, ["MintSwarm", "Component:Core"]);
}

#[tokio::test]
async fn create_sub_item_without_the_type_sends_no_link() {
    let (github, keeper) = minted_keeper().await;
    github.reply(201, filed_with("null", BOTH_LABELS));
    let error = keeper
        .create_sub_item(ISSUE, submitted())
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            KeeperError::Tracker(GitHubTrackerError::TypeNotSet { .. })
        ),
        "{error:?}"
    );
    assert!(
        !sent(&github).iter().any(|line| line.contains("sub_issues")),
        "no link is sent"
    );
}

#[tokio::test]
async fn an_untyped_item_is_refused_before_any_request() {
    let github = SharedResponder::start().await;
    let keeper = keeper_with(&github, keeper_tokens(&github));
    let untyped = SubItem {
        issue_type: None,
        ..submitted()
    };
    let error = keeper.create_item(untyped).await.unwrap_err();
    assert!(
        matches!(
            error,
            KeeperError::Tracker(GitHubTrackerError::Unsupported {
                operation: "create_item without an issue type"
            })
        ),
        "{error:?}"
    );
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn a_422_create_is_refused_outright() {
    let (github, keeper) = minted_keeper().await;
    github.reply(422, r#"{"message":"Validation Failed"}"#);
    let error = keeper.create_item(submitted()).await.unwrap_err();
    assert!(
        matches!(
            error,
            KeeperError::Tracker(GitHubTrackerError::Write(WriteError::Status {
                status: 422,
                ..
            }))
        ),
        "{error:?}"
    );
    assert!(<KeeperClient as TicketFiler>::refused_outright(&error));
}

#[tokio::test]
async fn a_429_and_a_transport_failure_are_not_refused_outright() {
    let (github, keeper) = minted_keeper().await;
    github.reply(429, r#"{"message":"API rate limit exceeded"}"#);
    github.drop_connection();
    for _ in 0..2 {
        let error = keeper.create_item(submitted()).await.unwrap_err();
        assert!(
            matches!(
                error,
                KeeperError::Tracker(GitHubTrackerError::Write(WriteError::Exhausted(_)))
            ),
            "{error:?}"
        );
        assert!(!<KeeperClient as TicketFiler>::refused_outright(&error));
    }
    let [lookup, mint] = mint_requests();
    assert_eq!(
        sent(&github),
        [
            lookup,
            mint,
            format!("POST {ISSUES_PATH}"),
            format!("POST {ISSUES_PATH}")
        ],
        "no probe is sent under a single attempt"
    );
}

#[test]
fn refused_outright_holds_for_a_403_a_404_and_other_4xx_but_429() {
    let endpoint = || "POST /repos/acme/widgets/issues".to_owned();
    let status = |status| WriteError::Status {
        endpoint: endpoint(),
        status,
    };
    let refused = [
        WriteError::Refused {
            endpoint: endpoint(),
        },
        WriteError::NotFound {
            endpoint: endpoint(),
        },
        status(400),
        status(410),
        status(422),
    ];
    for write in refused {
        let error = KeeperError::Tracker(GitHubTrackerError::Write(write));
        assert!(
            <KeeperClient as TicketFiler>::refused_outright(&error),
            "{error:?}"
        );
    }
    let labels = KeeperError::Labels(status(422));
    assert!(<KeeperClient as TicketFiler>::refused_outright(&labels));
    for write in [status(429), status(500), status(502)] {
        let error = KeeperError::Tracker(GitHubTrackerError::Write(write));
        assert!(
            !<KeeperClient as TicketFiler>::refused_outright(&error),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn the_keepers_filer_login_is_its_bot() {
    let (_github, keeper) = minted_keeper().await;
    assert_eq!(TicketFiler::filer_login(&keeper), Login(BOT.into()));
}

#[test]
fn fails_for_good_holds_for_refusals_and_answers_the_plane_cannot_accept() {
    let endpoint = || "POST /repos/acme/widgets/issues".to_owned();
    let tracker = |error: GitHubTrackerError| KeeperError::Tracker(error);
    let mint = |status: u16| {
        KeeperError::Mint(MintError::Token(TokenError::Status {
            endpoint: endpoint(),
            status: status.try_into().expect("a status code"),
        }))
    };
    let read = |error: ReadError| tracker(GitHubTrackerError::Read(error));
    let exhausted = || Exhausted {
        endpoint: endpoint(),
        attempts: 3,
        last: Failure::Timeout,
    };
    let for_good = [
        tracker(GitHubTrackerError::Write(WriteError::Refused {
            endpoint: endpoint(),
        })),
        tracker(GitHubTrackerError::Write(WriteError::Status {
            endpoint: endpoint(),
            status: 422,
        })),
        mint(403),
        mint(404),
        read(ReadError::Status {
            endpoint: endpoint(),
            status: 403,
        }),
        read(ReadError::TooManyPages {
            endpoint: endpoint(),
        }),
        KeeperError::Unexpected {
            endpoint: endpoint(),
        },
        tracker(GitHubTrackerError::TypeNotSet {
            expected: "Task".to_owned(),
            found: None,
        }),
        tracker(GitHubTrackerError::LabelsNotSet {
            issue: IssueNumber(13),
            missing: vec!["component:core".to_owned()],
        }),
    ];
    for error in for_good {
        assert!(
            <KeeperClient as TicketFiler>::fails_for_good(&error),
            "{error:?}"
        );
    }
    let may_pass = [
        tracker(GitHubTrackerError::Write(WriteError::Status {
            endpoint: endpoint(),
            status: 429,
        })),
        tracker(GitHubTrackerError::Write(
            WriteError::Exhausted(exhausted()),
        )),
        mint(429),
        mint(502),
        KeeperError::Mint(MintError::Token(TokenError::Exhausted(exhausted()))),
        read(ReadError::Status {
            endpoint: endpoint(),
            status: 429,
        }),
        read(ReadError::Exhausted(exhausted())),
        read(ReadError::Transport("reset".to_owned())),
    ];
    for error in may_pass {
        assert!(
            !<KeeperClient as TicketFiler>::fails_for_good(&error),
            "{error:?}"
        );
    }
}

#[test]
fn gone_holds_for_a_write_answered_404_or_410_only() {
    let endpoint = || "PATCH /repos/acme/widgets/issues/7".to_owned();
    let write = |error: WriteError| KeeperError::Tracker(GitHubTrackerError::Write(error));
    let status = |status: u16| {
        write(WriteError::Status {
            endpoint: endpoint(),
            status,
        })
    };
    for error in [
        write(WriteError::NotFound {
            endpoint: endpoint(),
        }),
        status(410),
    ] {
        assert!(<KeeperClient as TicketFiler>::gone(&error), "{error:?}");
    }
    for error in [
        write(WriteError::Refused {
            endpoint: endpoint(),
        }),
        status(422),
        status(502),
        KeeperError::Tracker(GitHubTrackerError::Read(ReadError::NotFound {
            endpoint: endpoint(),
        })),
        KeeperError::Labels(WriteError::NotFound {
            endpoint: endpoint(),
        }),
    ] {
        assert!(!<KeeperClient as TicketFiler>::gone(&error), "{error:?}");
    }
}

#[tokio::test]
async fn add_labels_posts_only_the_given_labels_and_keeps_the_others() {
    let (github, keeper) = minted_keeper().await;
    github.reply(200, BOTH_LABELS);
    let labels = keeper
        .add_labels(ISSUE, &["component:core".to_owned()])
        .await
        .unwrap();
    assert_eq!(labels, ["mintswarm", "component:core"]);
    let requests = github.requests();
    let [lookup, mint] = mint_requests();
    assert_eq!(sent(&github), [lookup, mint, format!("POST {LABELS_PATH}")]);
    let grant: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        grant["permissions"],
        serde_json::json!({"issues": "write", "metadata": "read"}),
        "the labels permissions only"
    );
    let body: Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(body, serde_json::json!({"labels": ["component:core"]}));
}

/// No sources: every text is written as it is.
fn no_sources() -> ResolvedSources {
    ResolvedSources::fixture(SourceRefs::empty())
}

/// No sources for each project of `repositories`.
fn sources_of(repositories: &BTreeMap<ProjectId, String>) -> BTreeMap<ProjectId, ResolvedSources> {
    repositories
        .keys()
        .map(|project| (project.clone(), no_sources()))
        .collect()
}

/// Filers of the project `widgets`, tracked in `acme/widgets`, over `github`.
fn widgets_filers(github: &SharedResponder) -> KeeperFilers {
    let repositories = BTreeMap::from([(widgets(), "acme/widgets".to_owned())]);
    let sources = sources_of(&repositories);
    KeeperFilers::new(github.base.clone(), single_attempt(), repositories).with_keeper(
        keeper_tokens(github),
        APP_ID,
        Login(BOT.into()),
        Vec::new(),
        sources,
    )
}

fn widgets() -> ProjectId {
    ProjectId("widgets".to_owned())
}

/// The filer `filers` give for `widgets`, its implementation issues typed `kind`.
fn widgets_filer(filers: &KeeperFilers, kind: &str) -> Arc<KeeperClient> {
    let kinds = Kinds::issue_types([(IssueType::Implementation, kind.to_owned())]);
    filers.filer(&widgets(), kinds).unwrap().unwrap()
}

#[tokio::test]
async fn a_filer_is_kept_while_the_kinds_stay_the_same() {
    let github = SharedResponder::start().await;
    let filers = widgets_filers(&github);
    let first = widgets_filer(&filers, "Task");
    assert!(Arc::ptr_eq(&first, &widgets_filer(&filers.clone(), "Task")));
    let changed = widgets_filer(&filers, "Work");
    assert!(!Arc::ptr_eq(&first, &changed));
    assert!(Arc::ptr_eq(&changed, &widgets_filer(&filers, "Work")));
}

#[tokio::test]
async fn a_limited_create_pauses_the_next_filer_s_create() {
    let github = SharedResponder::start().await;
    script_mint(&github);
    script_limit(&github, "600");
    github.reply(201, FILED);
    let filers = widgets_filers(&github);
    let limited = widgets_filer(&filers, "Task")
        .create_item(submitted())
        .await;
    assert!(limited.is_err(), "{limited:?}");
    let error = at_once(widgets_filer(&filers, "Task").create_item(submitted()))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            KeeperError::Tracker(GitHubTrackerError::Write(WriteError::Exhausted(exhausted)))
                if unsent(exhausted)
        ),
        "{error:?}"
    );
    let [lookup, mint] = mint_requests();
    assert_eq!(sent(&github), [lookup, mint, format!("POST {ISSUES_PATH}")]);
}

#[tokio::test]
async fn a_limited_label_add_pauses_the_next_filer_s_add() {
    let github = SharedResponder::start().await;
    script_mint(&github);
    script_limit(&github, "600");
    github.reply(200, BOTH_LABELS);
    let filers = widgets_filers(&github);
    let labels = ["component:core".to_owned()];
    let limited = widgets_filer(&filers, "Task")
        .add_labels(ISSUE, &labels)
        .await;
    assert!(limited.is_err(), "{limited:?}");
    let error = at_once(widgets_filer(&filers, "Task").add_labels(ISSUE, &labels))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            KeeperError::Labels(WriteError::Exhausted(exhausted)) if unsent(exhausted)
        ),
        "{error:?}"
    );
    let [lookup, mint] = mint_requests();
    assert_eq!(sent(&github), [lookup, mint, format!("POST {LABELS_PATH}")]);
}

#[tokio::test]
async fn a_limited_label_add_pauses_the_next_label_read() {
    let (github, keeper) = minted_keeper().await;
    script_limit(&github, "600");
    github.reply(200, BOTH_LABELS);
    let limited = keeper
        .add_labels(ISSUE, &["component:core".to_owned()])
        .await;
    assert!(limited.is_err(), "{limited:?}");
    // The removal reads the labels first, and that read asks no content limiter, so only the
    // label client's own pause stops it.
    let error = at_once(keeper.remove_label(ISSUE, "component:core"))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            KeeperError::Labels(WriteError::Exhausted(exhausted)) if unsent(exhausted)
        ),
        "{error:?}"
    );
    let [lookup, mint] = mint_requests();
    assert_eq!(sent(&github), [lookup, mint, format!("POST {LABELS_PATH}")]);
}

#[tokio::test]
async fn keeper_filers_file_in_each_projects_tracked_repository() {
    let github = SharedResponder::start().await;
    let project = |name: &str| ProjectId(name.to_owned());
    let kinds = || Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]);
    let repositories = BTreeMap::from([
        (project("widgets"), "acme/widgets".to_owned()),
        (project("broken"), "nowhere".to_owned()),
    ]);
    let without = KeeperFilers::new(github.base.clone(), single_attempt(), repositories.clone());
    assert!(
        without
            .filer(&project("widgets"), kinds())
            .unwrap()
            .is_none()
    );

    let filers = without.with_keeper(
        keeper_tokens(&github),
        APP_ID,
        Login(BOT.into()),
        vec![Login("mintswarm-dev-bee[bot]".into())],
        sources_of(&repositories),
    );
    assert!(filers.filer(&project("other"), kinds()).unwrap().is_none());
    let error = filers.filer(&project("broken"), kinds()).unwrap_err();
    assert!(matches!(error, KeeperError::Client(_)), "{error:?}");

    script_mint(&github);
    github.reply(201, FILED);
    github.reply(201, FILED);
    for _ in 0..2 {
        let filer = filers.filer(&project("widgets"), kinds()).unwrap().unwrap();
        let filed = TicketFiler::create_item(&*filer, submitted())
            .await
            .unwrap();
        assert_eq!(filed.number, IssueNumber(13));
        assert_eq!(filed.author, Login(BOT.into()));
    }
    let [lookup, mint] = mint_requests();
    assert_eq!(
        sent(&github),
        [
            lookup,
            mint,
            format!("POST {ISSUES_PATH}"),
            format!("POST {ISSUES_PATH}")
        ],
        "every filer shares the keeper's one token client"
    );
    let body: Value = serde_json::from_str(&github.requests()[2].body).unwrap();
    assert_eq!(body["type"], "Task", "the filer maps kinds as it was given");
}

/// GitHub's answer to a review request naming `logins` as requested.
fn requested_answer(logins: &[&str]) -> String {
    serde_json::json!({
        "number": 400,
        "requested_reviewers": logins
            .iter()
            .map(|login| serde_json::json!({ "login": login, "type": "User" }))
            .collect::<Vec<_>>(),
        "requested_teams": [],
    })
    .to_string()
}

#[tokio::test]
async fn a_review_request_posts_the_logins_with_a_review_token_of_its_own() {
    let responder = Responder::start().await;
    responder.reply(201, requested_answer(&["Alice", "bob"]));
    responder.reply(201, requested_answer(&["Alice", "bob"]));
    let (tracker, asked) = recording_tracker(&responder);
    let logins = vec![Login("alice".to_owned()), Login("bob".to_owned())];
    // A repeated request is sent again, and GitHub's case is not the one sent.
    for _ in 0..2 {
        tracker.request_reviewers(PR, logins.clone()).await.unwrap();
    }
    let asked = asked.lock().expect("poisoned").clone();
    assert_eq!(
        asked,
        [ReviewWrites::permissions(), ReviewWrites::permissions()]
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_sent(
            request,
            "POST",
            "/repos/acme/widgets/pulls/400/requested_reviewers",
        );
        let sent: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(sent, serde_json::json!({ "reviewers": ["alice", "bob"] }));
    }
}

#[tokio::test]
async fn a_login_the_answer_leaves_out_is_not_requested() {
    let responder = Responder::start().await;
    responder.reply(201, requested_answer(&["alice"]));
    let tracker = tracker(&responder);
    let logins = vec![Login("alice".to_owned()), Login("bob".to_owned())];
    let error = tracker.request_reviewers(PR, logins).await.unwrap_err();
    assert!(
        matches!(
            &error,
            GitHubTrackerError::ReviewersNotRequested { logins }
                if logins == &[Login("bob".to_owned())]
        ),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_check_run_post_in_a_long_pause_ends_unsent_and_may_be_made_again() {
    let github = SharedResponder::start().await;
    script_limit(&github, "600");
    let tracker = shared_tracker(&github);
    // Another write of the tracker meets the limit; the next reply answers the post's lookup.
    let limited = tracker
        .post_comment(
            ISSUE,
            "<!-- mintswarm: answer 1 -->\n\nA comment.".to_owned(),
        )
        .await;
    assert!(
        matches!(
            limited,
            Err(GitHubTrackerError::Comment(CommentError::Exhausted(_)))
        ),
        "{limited:?}"
    );
    github.reply(200, r#"{"total_count": 0, "check_runs": []}"#);
    let content = CheckRunContent::new("a title".to_owned(), "a summary");
    let error = at_once(tracker.post_check_run(
        RevId("a".repeat(40)),
        "mintswarm/landing",
        CheckRunState::Success,
        &content,
    ))
    .await
    .unwrap_err();
    assert!(
        matches!(
            &error,
            GitHubTrackerError::CheckRun(CheckRunError::Write(PullWriteError::Exhausted(
                exhausted
            ))) if unsent(exhausted)
        ),
        "{error:?}"
    );
    let wait = GitHubTracker::<FixedTokens>::rate_limit_wait(&error);
    assert!(wait.is_some_and(|wait| wait > Duration::ZERO), "{wait:?}");
    assert!(!GitHubTracker::<FixedTokens>::refused_for_good(&error));
    assert!(error.may_clear());
    // The limited comment and the post's lookup; the run itself was never sent.
    let sent = sent(&github);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].starts_with("GET "), "{sent:?}");
}

#[tokio::test]
async fn a_restore_waits_when_its_second_try_meets_the_rate_limit() {
    let github = SharedResponder::start().await;
    github.reply(502, r#"{"message":"Bad gateway"}"#);
    script_limit(&github, "1");
    github.reply(200, r#"{"total_count": 0, "check_runs": []}"#);
    github.reply(
        201,
        r#"{"id": 31, "status": "completed", "conclusion": "action_required",
            "output": {"title": "T", "summary": "S", "annotations_count": 0}}"#,
    );
    let tracker = shared_tracker(&github);
    // The requests GitHub had seen when each wait was told.
    let told = Mutex::new(Vec::new());
    let on_wait = |wait: &RestoreWait| {
        let seen = github.requests().len();
        told.lock().unwrap().push((wait.secs(), seen));
    };
    let landing = restore(
        &tracker,
        &PR,
        &RevId(HEAD.to_owned()),
        Before::Absent,
        &SuccessPost::unique(),
        OnWait(&on_wait),
    )
    .await;
    assert_eq!(
        landing,
        LandingCheck::Restored(CheckRunState::ActionRequired)
    );
    assert_eq!(*told.lock().unwrap(), [(1, 2)]);
    assert_eq!(github.requests().len(), 4);
}

/// A look-up's reply listing a completed `mintswarm/landing` run.
fn listed_landing(conclusion: &str, title: &str, summary: &str) -> String {
    serde_json::json!({"total_count": 1, "check_runs": [{
        "id": 31, "name": "mintswarm/landing", "status": "completed", "conclusion": conclusion,
        "output": {"title": title, "summary": summary, "annotations_count": 0},
    }]})
    .to_string()
}

/// A look-up's reply listing the run as `post` left it.
fn listed_post(post: &SuccessPost) -> String {
    let content = post.content();
    serde_json::json!({"total_count": 1, "check_runs": [{
        "id": 31, "name": "mintswarm/landing", "status": "completed", "conclusion": "success",
        "external_id": content.external_id,
        "output": {"title": content.title, "summary": content.summary, "annotations_count": 0},
    }]})
    .to_string()
}

/// The methods of the requests `github` saw while a restore to `action_required` over `post`
/// ran, and its result.
async fn restore_on(github: &SharedResponder, post: &SuccessPost) -> (LandingCheck, Vec<String>) {
    let landing = restore(
        &shared_tracker(github),
        &PR,
        &RevId(HEAD.to_owned()),
        Before::Absent,
        post,
        OnWait(&|_| {}),
    )
    .await;
    let methods = github.requests().into_iter().map(|r| r.method).collect();
    (landing, methods)
}

#[tokio::test]
async fn a_restore_leaves_a_success_posted_while_its_update_was_limited() {
    // Someone else's texts, and another attempt's success post, which differs by its id alone.
    for theirs in [
        listed_landing("success", "Landing: yes", "Judged."),
        listed_post(&SuccessPost::unique()),
    ] {
        let github = SharedResponder::start().await;
        let post = SuccessPost::unique();
        github.reply(200, listed_post(&post));
        script_limit(&github, "1");
        github.reply(200, theirs);
        let (landing, methods) = restore_on(&github, &post).await;
        assert_eq!(landing, LandingCheck::Left);
        // The one PATCH is the limited one.
        assert_eq!(methods, ["GET", "PATCH", "GET"]);
    }
}

#[tokio::test]
async fn a_success_post_is_sent_over_another_attempts() {
    let github = SharedResponder::start().await;
    let post = SuccessPost::unique();
    github.reply(200, listed_post(&SuccessPost::unique()));
    github.reply(200, r#"{"id": 31}"#);
    post_success(&shared_tracker(&github), &RevId(HEAD.to_owned()), &post)
        .await
        .unwrap();
    let requests = github.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "PATCH");
    let sent: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        sent["external_id"].as_str(),
        post.content().external_id.as_deref()
    );
}

#[tokio::test]
async fn a_restore_that_finds_its_own_content_writes_nothing() {
    let github = SharedResponder::start().await;
    let title = "Action required";
    github.reply(
        200,
        listed_landing("action_required", title, RESTORED_SUMMARY),
    );
    let (landing, methods) = restore_on(&github, &SuccessPost::unique()).await;
    assert_eq!(
        landing,
        LandingCheck::Restored(CheckRunState::ActionRequired)
    );
    assert_eq!(methods, ["GET"]);
}

/// Every repository and permission set a source handle on `upstream/widgets` asks its token
/// source for while it reads an issue and a comment and fetches the ready list, built with
/// `public_reads` when given; and the requests the handle sends.
async fn source_handle_reads(
    public_reads: Option<(&str, &str)>,
) -> (Vec<String>, Vec<Permissions>, Vec<String>) {
    let responder = Responder::start().await;
    responder.reply(200, ISSUE_JSON);
    responder.reply(200, COMMENTS_JSON);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let asked = Asked::default();
    let scoped = Scoped::default();
    let tokens = FixedTokens {
        asked: Arc::clone(&asked),
        scoped: Arc::clone(&scoped),
    };
    let clients = clients_for(
        &responder.base,
        "upstream",
        "widgets",
        Clock::system(),
        single_attempt(),
    );
    let mut tracker =
        handles::github_tracker("upstream", "widgets", tokens, clients, &no_sources()).unwrap();
    if let Some((owner, repo)) = public_reads {
        tracker = tracker.with_public_source_reads(owner, repo);
    }
    let key = mintswarm_domain::ids::TrackerKey::new("upstream").unwrap();
    let registry = handles::TrackerHandles::new([(
        key.clone(),
        mintswarm_domain::project::TrackerRole::Source,
        Some(Arc::new(tracker)),
    )]);
    let source = registry.source(&key).expect("the source has a handle");
    source.read_issue(ISSUE, None).await.unwrap();
    assert_eq!(source.read_comment(404).await.unwrap(), None);
    assert!(source.fetch_ready().await.is_err());
    let scoped = scoped.lock().expect("poisoned").clone();
    let asked = asked.lock().expect("poisoned").clone();
    (scoped, asked, summary(&responder.requests()))
}

#[tokio::test]
async fn a_source_handle_asks_only_for_issues_and_metadata_read_on_its_own_repository() {
    let (scoped, asked, sent) = source_handle_reads(None).await;
    // One token for the issue read and one for the comment read; `fetch_ready` asks for none.
    assert_eq!(scoped, ["upstream/widgets", "upstream/widgets"]);
    let pair = Permissions::read(["issues", "metadata"]);
    assert_eq!(asked, [pair.clone(), pair]);
    assert!(
        sent.iter()
            .all(|line| line.contains("/repos/upstream/widgets/")),
        "{sent:?}"
    );
}

#[tokio::test]
async fn a_public_source_handle_mints_for_the_target_repository_and_reads_the_source() {
    let (scoped, asked, sent) = source_handle_reads(Some(("acme", "home"))).await;
    assert_eq!(scoped, ["acme/home", "acme/home"]);
    let pair = Permissions::read(["issues", "metadata"]);
    assert_eq!(asked, [pair.clone(), pair]);
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(
        sent.iter()
            .all(|line| line.contains("/repos/upstream/widgets/")),
        "{sent:?}"
    );
}
