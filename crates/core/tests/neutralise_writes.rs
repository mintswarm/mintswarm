//! Every text the registry's write-capable clients write passes the neutraliser, on the shared
//! scripted responder, with the source `upstream/widgets`:
//!
//! - the blocker note, posted through the tracker, goes out as `neutralise` of its body on the
//!   comment surface, with a key line the neutraliser leaves alone, so a repeat posts nothing and
//!   another set of source blockers posts again;
//! - each text write of the tracker and the keeper's client sends what `neutralise` gives for
//!   its surface when the text names the source;
//! - a squash merge sends its title and message as the tracker's `neutralise` gives them on the
//!   squash surfaces;
//! - on a fork of the source, a bare `#N` reaches the tracker unchanged;
//! - a text with no source reference reaches the tracker byte-identical.
//! - an issue body rewrite's 404 reads as not found, and its rate limit keeps GitHub's wait.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use mintswarm_core::keeper_client::KeeperClient;
use mintswarm_core::state_sync::report::{self, Report};
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind};
use mintswarm_core::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use mintswarm_core::tracker::handles;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::tracker::{ReadFailure, ReadFailureKind, attempt_failure};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::source_ref::{RepoLocator, SourceRefs, SourceRepo, Surface, neutralise};
use mintswarm_domain::tracker::{
    Comment, CommentEdits, Comments, Dependency, IssueBodies, IssueType, Issues, Login, Merges,
    ReviewApprovals, SubItem, ThreadWrites,
};
use mintswarm_github::test_fixtures::pulls::PR_400;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes::{ARTIFACT_UPDATED, COMMENT_EDITED};
use mintswarm_github::{
    CheckRunWrites, Clock, CommentClient, ContentLimiter, FieldClient, GitHubReads, IssueWrites,
    Kinds, MergeClient, NOTE_MARKER, Permissions, PullWrites, RetryPolicy, ReviewWrites,
    SecretBytes, StatusClient, Token, TokenClient, TokenError,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::Value;

const BOT: &str = "mintswarm-dev-keeper[bot]";
const APP_ID: u64 = 4242;
const ISSUE: IssueNumber = IssueNumber(7);
const SOURCE: &str = "upstream/widgets";
/// The tracking repository, which is no fork of the source.
const LANDING: &str = "acme/widgets";
/// The tracking repository that is a fork of the source.
const FORK: &str = "octo/widgets";
const NOW: u64 = 1_795_694_400;
const KEEPER_INSTALLATION: u64 = 77;
const KEEPER_EXPIRES_AT: &str = "2027-01-15T09:00:00Z";
/// A key line every comment body carries, so the tracker keys it.
const KEY: &str = "<!-- mintswarm: neutralise test -->";
/// A text naming the source by reference and by URL.
const SOURCED: &str = "See upstream/widgets#3 and https://github.com/upstream/widgets/issues/4.";
/// A text with bare numbers only.
const BARE: &str = "see #12 and GH-7";
/// A text with no source reference: CRLF, trailing spaces, non-ASCII, another repository's
/// reference and a code span.
const PLAIN: &str = "Line one\r\nTrailing spaces   \nNon-ASCII: café — ünïcode\nSee other/repo#5 and `cargo test`.\n";

/// The project's sources: `upstream/widgets`, forked by [`FORK`].
fn sources() -> SourceRefs {
    SourceRefs::new(vec![SourceRepo {
        locator: locator(SOURCE),
        forks: vec![locator(FORK)],
    }])
}

fn locator(text: &str) -> RepoLocator {
    RepoLocator::parse(text).unwrap()
}

/// `text` as `neutralise` writes it on `surface` of `landing`.
fn neutralised(text: &str, surface: Surface, landing: &str) -> String {
    neutralise(text, surface, &locator(landing), &sources()).into_string()
}

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

/// One token for every call, minted for nothing.
struct FixedTokens;

impl InstallationTokens for FixedTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Ok(Token::new("ghs_n3utr4liseT0kenV4lue".to_owned(), u64::MAX))
    }
}

/// The clients of `owner/repo` over `base`, one attempt per request.
fn clients(base: &str, owner: &str, repo: &str) -> GitHubClients {
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    GitHubClients {
        reads: GitHubReads::new(
            base,
            owner,
            repo,
            Kinds::issue_types([]),
            Vec::new(),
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
        .with_retry(single_attempt()),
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

/// The registry's tracker on `landing` over `github`, with the project's sources.
fn tracker(github: &Responder, landing: &str) -> GitHubTracker<FixedTokens> {
    let (owner, repo) = landing.split_once('/').unwrap();
    handles::github_tracker(
        owner,
        repo,
        FixedTokens,
        clients(&github.base, owner, repo),
        &ResolvedSources::fixture(sources()),
    )
    .unwrap()
}

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("neutralise-writes")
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

/// The registry's keeper client on `landing` over `github`, with the project's sources, its
/// one mint scripted.
fn keeper(github: &Responder, landing: &str) -> KeeperClient {
    let (owner, repo) = landing.split_once('/').unwrap();
    github.reply(200, format!(r#"{{"id": {KEEPER_INSTALLATION}}}"#));
    github.reply(
        201,
        format!(r#"{{"token": "ghs_k33perT0kenV4lue", "expires_at": "{KEEPER_EXPIRES_AT}"}}"#),
    );
    let tokens = Arc::new(
        TokenClient::with_app_key(
            github.base.clone(),
            APP_ID,
            SecretBytes::new(private_key().to_vec()),
            Clock::from_fn(|| NOW),
            mintswarm_github::Sources::from_records([]),
        )
        .unwrap()
        .with_retry(single_attempt()),
    );
    handles::keeper_client(
        owner,
        repo,
        &github.base,
        single_attempt(),
        tokens,
        APP_ID,
        Login(BOT.into()),
        vec![Login(BOT.into())],
        &ResolvedSources::fixture(sources()),
    )
    .unwrap()
    .with_kinds(Kinds::issue_types([(
        IssueType::Implementation,
        "Task".to_owned(),
    )]))
    .unwrap()
}

/// A comment GitHub answers a post with, by the keeper.
fn created(landing: &str) -> String {
    serde_json::json!({
        "id": 9001,
        "html_url": format!("https://github.com/{landing}/issues/7#issuecomment-9001"),
        "user": {"login": BOT, "type": "Bot"},
        "body": "posted",
        "created_at": "2026-11-26T12:00:02Z",
        "updated_at": "2026-11-26T12:00:02Z",
    })
    .to_string()
}

fn paths(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

/// The string at `field` of a JSON request body.
fn field(request: &Request, field: &str) -> String {
    let body: Value = serde_json::from_str(&request.body).unwrap();
    body[field]
        .as_str()
        .unwrap_or_else(|| panic!("no {field} in {}", request.body))
        .to_owned()
}

/// Every string in a JSON request body, however deep.
fn strings(request: &Request) -> Vec<String> {
    fn walk(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(text) => out.push(text.clone()),
            Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            Value::Object(map) => map.values().for_each(|item| walk(item, out)),
            _ => {}
        }
    }
    let body: Value = serde_json::from_str(&request.body).unwrap();
    let mut out = Vec::new();
    walk(&body, &mut out);
    out
}

/// A comment body keyed by [`KEY`] around `text`.
fn keyed(text: &str) -> String {
    format!("{KEY}\n{text}")
}

fn blocker(repository: &str, number: u64) -> Dependency {
    Dependency {
        repository: repository.to_owned(),
        number: IssueNumber(number),
        open: true,
    }
}

fn added(repository: &str, number: u64) -> BlockerChange {
    BlockerChange {
        blocker: IssueNumber(number),
        repository: repository.to_owned(),
        change: BlockerChangeKind::Added,
    }
}

#[tokio::test]
async fn the_blocker_note_is_neutralised_and_its_key_survives() {
    let github = Responder::start().await;
    let tracker = tracker(&github, LANDING);
    let refs = sources();
    let bot = Login(BOT.to_owned());
    let open = [blocker(SOURCE, 5)];
    let changes = [added(SOURCE, 5)];
    let note = Report {
        repository: LANDING,
        changes: &changes,
        open: &open,
        unreadable: 0,
        value: "blocked",
        sources: &refs,
    };
    github.reply(201, created(LANDING));
    assert!(
        report::post_if_changed(&tracker, ISSUE, &bot, &[], &note)
            .await
            .unwrap()
    );
    let requests = github.requests();
    let posted = field(&requests[0], "body");
    assert_ne!(posted, note.body());
    assert_eq!(
        posted,
        neutralised(&note.body(), Surface::CommentText, LANDING)
    );
    assert!(
        posted
            .lines()
            .any(|line| line == "<!-- mintswarm: blockers open=upstream/widgets:5 unreadable=0 -->"),
        "{posted}"
    );

    // The posted note, read back, shows the same set: nothing more is sent.
    let standing = Comment {
        id: 9001,
        author: bot.clone(),
        author_is_bot: true,
        body: posted.clone(),
        created_at: "2026-11-26T12:00:02Z".to_owned(),
        updated_at: "2026-11-26T12:00:02Z".to_owned(),
        url: String::new(),
    };
    assert!(
        !report::post_if_changed(
            &tracker,
            ISSUE,
            &bot,
            std::slice::from_ref(&standing),
            &note
        )
        .await
        .unwrap()
    );
    assert_eq!(github.requests().len(), 1);

    // Another source blocker set posts a new note, with another key.
    let other = [blocker(SOURCE, 7)];
    let changes = [added(SOURCE, 7)];
    let next = Report {
        open: &other,
        changes: &changes,
        ..note
    };
    assert_ne!(next.key(), note.key());
    github.reply(201, created(LANDING));
    assert!(
        report::post_if_changed(&tracker, ISSUE, &bot, &[standing], &next)
            .await
            .unwrap()
    );
    assert_eq!(github.requests().len(), 2);
}

#[test]
fn a_key_naming_no_source_is_spelt_as_before() {
    let open = [blocker("other/repo", 2), blocker(LANDING, 12)];
    let expected = "<!-- mintswarm: blockers open=#12,other/repo#2 unreadable=0 -->";
    assert_eq!(report::key(&open, 0, LANDING, &sources()), expected);
    assert_eq!(
        report::key(&open, 0, LANDING, &SourceRefs::empty()),
        expected
    );
    let body = format!("{NOTE_MARKER}\n{expected}\n");
    assert_eq!(neutralised(&body, Surface::CommentText, LANDING), body);
}

/// Runs every text write of the tracker on `landing` with `text`, and gives what each sent,
/// with the surface it was written on: the comment, its edit, the artefact update, the issue
/// body rewrite, the thread reply and the approving review.
async fn tracker_writes(landing: &str, text: &str) -> Vec<(&'static str, Surface, String, String)> {
    let github = Responder::start().await;
    let tracker = tracker(&github, landing);
    let mut written = Vec::new();

    github.reply(201, created(landing));
    tracker.post_comment(ISSUE, keyed(text)).await.unwrap();
    let request = github.requests().pop().unwrap();
    written.push((
        "comment",
        Surface::CommentText,
        keyed(text),
        field(&request, "body"),
    ));

    github.reply(200, COMMENT_EDITED);
    tracker.edit_comment(501, text.to_owned()).await.unwrap();
    let request = github.requests().pop().unwrap();
    written.push((
        "comment edit",
        Surface::CommentText,
        text.to_owned(),
        field(&request, "body"),
    ));

    github.reply(200, ARTIFACT_UPDATED);
    tracker
        .update_artifact(ISSUE, 1, text.to_owned())
        .await
        .unwrap();
    let request = github.requests().pop().unwrap();
    written.push((
        "artefact update",
        Surface::Artefact,
        text.to_owned(),
        field(&request, "body"),
    ));

    github.reply(200, r#"{"title": "An issue", "body": "The body."}"#);
    tracker
        .rewrite_issue_body(ISSUE, text.to_owned())
        .await
        .unwrap();
    let request = github.requests().pop().unwrap();
    written.push((
        "issue body rewrite",
        Surface::IssueText,
        text.to_owned(),
        field(&request, "body"),
    ));

    github.reply(
        200,
        r#"{"data":{"node":{"isResolved":false,"comments":{"nodes":[{"body":"**F1 · major**"}]}}}}"#,
    );
    github.reply(
        200,
        r#"{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}"#,
    );
    // The reply is sent whatever the resolve answers; only the request matters here.
    let _ = tracker
        .reply_and_resolve("PRRT_1".to_owned(), text.to_owned())
        .await;
    let replies: Vec<String> = github
        .requests()
        .iter()
        .filter(|request| request.path == "/graphql")
        .flat_map(strings)
        .collect();
    let reply = replies
        .iter()
        .find(|sent| sent.contains("Line one") || sent.contains("see #") || sent.contains("See "))
        .cloned()
        .unwrap_or_else(|| panic!("no thread reply in {replies:?}"));
    written.push(("thread reply", Surface::CommentText, text.to_owned(), reply));

    github.reply(
        200,
        format!(
            r#"{{"id": 77, "user": {{"login": "{BOT}", "type": "Bot"}}, "state": "APPROVED",
            "body": "Approved.", "commit_id": "{head}", "submitted_at": "2026-11-26T12:00:00Z",
            "html_url": "https://github.com/{landing}/pull/400#pullrequestreview-77"}}"#,
            head = "a".repeat(40),
        ),
    );
    tracker
        .approve(PrNumber(400), RevId("a".repeat(40)), text.to_owned())
        .await
        .unwrap();
    let request = github.requests().pop().unwrap();
    written.push((
        "approving review",
        Surface::CommentText,
        text.to_owned(),
        field(&request, "body"),
    ));
    written
}

/// Runs every text write of the keeper's client on `landing` with `text`, and gives what each
/// sent, with the surface it was written on: the comment, the keyed pull request comment's edit,
/// and the sub-item's title and body.
async fn keeper_writes(landing: &str, text: &str) -> Vec<(&'static str, Surface, String, String)> {
    let mut written = Vec::new();

    let github = Responder::start().await;
    let client = keeper(&github, landing);
    github.reply(201, created(landing));
    client.post_comment(ISSUE, text).await.unwrap();
    let request = github.requests().pop().unwrap();
    written.push((
        "keeper comment",
        Surface::CommentText,
        text.to_owned(),
        field(&request, "body"),
    ));

    let github = Responder::start().await;
    let client = keeper(&github, landing);
    let marker = "<!-- mintswarm: pr-note -->";
    github.reply(
        200,
        serde_json::json!({
            "id": 3000007, "number": 7, "title": "A pull request", "body": "", "state": "open",
            "html_url": format!("https://github.com/{landing}/issues/7"),
            "user": {"login": "maintainer", "id": 1, "type": "User"},
            "labels": [],
            "created_at": "2026-11-20T09:00:00Z", "updated_at": "2026-11-24T10:00:00Z",
        })
        .to_string(),
    );
    github.reply(
        200,
        serde_json::json!([{
            "id": 501, "user": {"login": BOT, "type": "Bot"},
            "body": format!("{marker}\nThe old note."),
            "created_at": "2026-11-21T08:00:00Z", "updated_at": "2026-11-21T08:00:00Z",
            "html_url": format!("https://github.com/{landing}/issues/7#issuecomment-501"),
        }])
        .to_string(),
    );
    github.reply(200, COMMENT_EDITED);
    client
        .post_pr_comment(ISSUE, text, Some("pr-note"), false)
        .await
        .unwrap();
    let requests = github.requests();
    let edit = requests
        .iter()
        .find(|request| request.method == "PATCH")
        .unwrap_or_else(|| panic!("no edit in {:?}", paths(&requests)));
    written.push((
        "keyed pull request comment",
        Surface::CommentText,
        format!("{marker}\n{text}"),
        field(edit, "body"),
    ));

    let github = Responder::start().await;
    let client = keeper(&github, landing);
    github.reply(
        201,
        r#"{
  "id": 5000013, "number": 13, "html_url": "https://github.com/acme/widgets/issues/13",
  "type": {"id": 21, "name": "Task"},
  "labels": [{"name": "mintswarm"}]
}"#,
    );
    github.reply(201, "{}");
    let filed = client
        .create_sub_item(
            ISSUE,
            SubItem {
                title: text.lines().next().unwrap_or_default().to_owned(),
                body: text.to_owned(),
                labels: vec!["mintswarm".into()],
                issue_type: Some(IssueType::Implementation),
            },
        )
        .await
        .unwrap();
    let requests = github.requests();
    let create = requests
        .iter()
        .find(|request| request.method == "POST" && request.path.ends_with("/issues"))
        .unwrap_or_else(|| panic!("no create in {:?}", paths(&requests)));
    let title = text.lines().next().unwrap_or_default().to_owned();
    assert_eq!(filed.title, field(create, "title"));
    assert_eq!(filed.body, field(create, "body"));
    written.push((
        "sub-item title",
        Surface::IssueText,
        title,
        field(create, "title"),
    ));
    written.push((
        "sub-item body",
        Surface::IssueText,
        text.to_owned(),
        field(create, "body"),
    ));
    written
}

#[tokio::test]
async fn every_text_write_sends_the_neutralised_text() {
    let mut writes = tracker_writes(LANDING, SOURCED).await;
    writes.extend(keeper_writes(LANDING, SOURCED).await);
    assert_eq!(writes.len(), 10);
    for (what, surface, raw, sent) in writes {
        assert_ne!(sent, raw, "{what}: the source references went out");
        assert_eq!(sent, neutralised(&raw, surface, LANDING), "{what}");
    }
}

#[tokio::test]
async fn on_a_fork_a_bare_number_reaches_the_tracker_unchanged() {
    let mut writes = tracker_writes(FORK, BARE).await;
    writes.extend(keeper_writes(FORK, BARE).await);
    for (what, _, raw, sent) in writes {
        assert_eq!(sent, raw, "{what}");
    }
}

#[tokio::test]
async fn a_text_with_no_source_reference_is_sent_byte_identical() {
    let mut writes = tracker_writes(LANDING, PLAIN).await;
    writes.extend(keeper_writes(LANDING, PLAIN).await);
    for (what, _, raw, sent) in writes {
        assert_eq!(sent.as_bytes(), raw.as_bytes(), "{what}");
    }
}

/// Squash-merges pull request 400 through the tracker on `landing`, with `title` and `message`
/// neutralised by the tracker, and gives the `commit_title` and `commit_message` the PUT sent.
async fn squash_merge(landing: &str, title: &str, message: &str) -> (String, String) {
    let github = Responder::start().await;
    let tracker = tracker(&github, landing);
    let pr_400: Value = serde_json::from_str(PR_400).unwrap();
    github.reply(200, pr_400["merge_ok"].to_string());
    tracker
        .merge(
            &Token::new("ghs_m3rgeT0kenV4lue".to_owned(), u64::MAX),
            PrNumber(400),
            RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
            tracker.neutralise(title, Surface::SquashTitle),
            tracker.neutralise(message, Surface::SquashMessage),
        )
        .await
        .unwrap();
    let request = github.requests().pop().unwrap();
    assert_eq!(request.method, "PUT", "{}", request.path);
    (
        field(&request, "commit_title"),
        field(&request, "commit_message"),
    )
}

#[tokio::test]
async fn a_squash_merge_sends_its_title_and_message_neutralised() {
    let title = format!("feat(core): {SOURCED} (#400)");
    let (sent_title, sent_message) = squash_merge(LANDING, &title, SOURCED).await;
    assert_ne!(sent_title, title, "the source references went out");
    assert_eq!(
        sent_title,
        neutralised(&title, Surface::SquashTitle, LANDING)
    );
    assert_ne!(sent_message, SOURCED, "the source references went out");
    assert_eq!(
        sent_message,
        neutralised(SOURCED, Surface::SquashMessage, LANDING)
    );

    let title = "feat(core): no source (#400)";
    let (sent_title, sent_message) = squash_merge(LANDING, title, PLAIN).await;
    assert_eq!(sent_title.as_bytes(), title.as_bytes());
    assert_eq!(sent_message.as_bytes(), PLAIN.as_bytes());
}

#[tokio::test]
async fn a_body_rewrite_of_an_issue_github_does_not_have_is_not_found() {
    let github = Responder::start().await;
    let tracker = tracker(&github, LANDING);
    github.reply(404, r#"{"message":"Not Found"}"#);
    let error = tracker
        .rewrite_issue_body(ISSUE, SOURCED.to_owned())
        .await
        .unwrap_err();
    assert_eq!(error.read_failure(), ReadFailureKind::NotFound, "{error:?}");
    assert!(!error.may_clear(), "{error:?}");
    let request = github.requests().pop().unwrap();
    assert_eq!(request.method, "PATCH");
}

#[tokio::test]
async fn a_rate_limited_body_rewrite_keeps_githubs_wait() {
    let github = Responder::start().await;
    let tracker = tracker(&github, LANDING);
    github.reply_with(
        429,
        &[("retry-after", "60")],
        r#"{"message":"API rate limit exceeded"}"#,
    );
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        tracker.rewrite_issue_body(ISSUE, SOURCED.to_owned()),
    )
    .await
    .expect("the rewrite does not wait out the limit")
    .unwrap_err();
    let ReadFailureKind::RateLimited { retry_after } = error.read_failure() else {
        panic!("not a rate limit: {error:?}");
    };
    assert!(retry_after.is_some(), "{error:?}");
    let failure = attempt_failure(&error);
    assert_eq!(failure.outcome, AttemptOutcomeKind::Throttled, "{error:?}");
    assert_eq!(failure.retry_after, retry_after);
}
