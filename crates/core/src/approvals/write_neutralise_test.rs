//! The approvals writes over a registry-built [`GitHubTracker`] with the source
//! `upstream/widgets`: each request differs from what the same write sends with no source, and
//! equals `neutralise` of it on its surface.

use std::sync::Arc;

use mintswarm_config::{ActionTable, StateOption, StateSettings, StatusMode, Trust};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::records::{Decision, Json};
use mintswarm_domain::source_ref::{RepoLocator, SourceRefs, SourceRepo, Surface, neutralise};
use mintswarm_domain::tracker::{Comment, Login};
use mintswarm_github::test_fixtures::reads::ARTIFACT;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes::{ARTIFACT_UPDATED, COMMENT_EDITED};
use mintswarm_github::{
    CheckRunWrites, Clock, CommentClient, ContentLimiter, FieldClient, GitHubReads, IssueWrites,
    Kinds, MergeClient, Permissions, PullWrites, RetryPolicy, ReviewWrites, StatusClient, Token,
    TokenError,
};
use mintswarm_rules::command::{BindingEntry, Hint, PackageKind};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::render::decision::{PENDING_DECISION, Ruling};
use serde_json::Value;

use super::judge::{Binding, Verdict};
use super::write::{Decided, Effects, StoreRefusal, answer, plan_steps, post_record, set_back};
use crate::state_sync::Settings;
use crate::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use crate::tracker::handles;
use crate::tracker::sources::ResolvedSources;

const BOT: &str = "mintswarm-dev-keeper[bot]";
const REPO: &str = "acme/widgets";
const SOURCE: &str = "upstream/widgets";
const ISSUE: u64 = 7;
const SHA: &str = "3f81d490fecff0e6614b0e887b18b80cca52a9c51b6ddbb8557d4d416fabc909";
const PACKAGE: u64 = 10;
const SHADOW: u64 = 9;
const DECISION_ARTIFACT: u64 = 3;
const SOURCE_URL: &str = "https://github.com/upstream/widgets/issues/3";

fn locator(text: &str) -> RepoLocator {
    RepoLocator::parse(text).unwrap()
}

fn sources() -> SourceRefs {
    SourceRefs::new(vec![SourceRepo {
        locator: locator(SOURCE),
        forks: Vec::new(),
    }])
}

/// `text` as `neutralise` writes it on `surface` of [`REPO`].
fn neutralised(text: &str, surface: Surface) -> String {
    neutralise(text, surface, &locator(REPO), &sources()).into_string()
}

/// One token for every call.
struct FixedTokens;

impl InstallationTokens for FixedTokens {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Ok(Token::new("ghs_appr0valsT0kenV4lue".to_owned(), u64::MAX))
    }
}

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

/// The registry's tracker on [`REPO`] over `github`, with `refs` as the project's sources.
fn tracker(github: &Responder, refs: SourceRefs) -> GitHubTracker<FixedTokens> {
    let (owner, repo) = REPO.split_once('/').unwrap();
    let base = github.base.as_str();
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    let clients = GitHubClients {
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
        checks: CheckRunWrites::new(base, owner, repo, 4242, limiter)
            .unwrap()
            .with_retry(single_attempt()),
    };
    handles::github_tracker(
        owner,
        repo,
        FixedTokens,
        clients,
        &ResolvedSources::fixture(refs),
    )
    .unwrap()
}

fn settings() -> Settings {
    Settings {
        repository: REPO.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: Trust::default().into(),
        state: StateSettings {
            source: FieldSource::Field {
                name: "msw-state".to_owned(),
            },
            status: StatusMode::IssueStatus,
            options: vec![StateOption {
                name: "awaiting approval".to_owned(),
                status: None,
            }],
        },
        actions: ActionTable::default(),
        commands_since: None,
        sources: Default::default(),
    }
}

fn comment_url(id: u64) -> String {
    format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{id}")
}

fn comment(id: u64, body: &str) -> Comment {
    Comment {
        id,
        author: Login(BOT.to_owned()),
        author_is_bot: true,
        body: body.to_owned(),
        created_at: "2026-11-24T10:00:00Z".to_owned(),
        updated_at: "2026-11-24T10:00:00Z".to_owned(),
        url: comment_url(id),
    }
}

/// The plan package, whose Mode line links the shadow record and the decision artefact.
fn package() -> Comment {
    let body = format!(
        "{}\n{}\n- **Mode `shadow`:** decision **human**, `judged_decision` **auto** \
         ([decision](https://github.com/{REPO}/issues/{ISSUE}/artifacts/{DECISION_ARTIFACT}), \
         [shadow record]({})).\n",
        PackageKind::Plan.marker(),
        PackageKind::Plan.digest_line(SHA),
        comment_url(SHADOW),
    );
    comment(PACKAGE, &body)
}

/// The shadow record, its decision pending, naming the source.
fn shadow() -> Comment {
    comment(
        SHADOW,
        &format!("## Shadow record\n\nSee upstream/widgets#3.\n\n{PENDING_DECISION}\n"),
    )
}

/// The decision artefact as read, in the disk form, naming the source by URL.
fn decision_body() -> String {
    json::to_file_text(
        &Json::Object(vec![
            (
                "tool".to_owned(),
                Json::String("mintswarm-approval-decision".to_owned()),
            ),
            ("version".to_owned(), Json::Int(3)),
            ("decision".to_owned(), Json::String("human".to_owned())),
            (
                "reasons".to_owned(),
                Json::Array(vec![Json::String(format!("See {SOURCE_URL}."))]),
            ),
        ]),
        Style::DISK,
    )
}

fn binding() -> Binding {
    Binding {
        kind: PackageKind::Plan,
        package_url: comment_url(PACKAGE),
        package_id: PACKAGE,
        sha256: SHA.to_owned(),
        entries: vec![BindingEntry {
            kind: ArtefactKind::Plan,
            sha256: SHA.to_owned(),
            number: 2,
        }],
    }
}

/// The body of each `POST` or `PATCH` request, in order.
fn bodies(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .filter(|request| request.method == "POST" || request.method == "PATCH")
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            body["body"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// Runs `write` over a tracker with the source and one with none, and gives the bodies each
/// sent.
async fn both<F, Fut>(write: F) -> (Vec<String>, Vec<String>)
where
    F: Fn(GitHubTracker<FixedTokens>, Responder) -> Fut,
    Fut: Future<Output = Vec<Request>>,
{
    let github = Responder::start().await;
    let raw = bodies(&write(tracker(&github, SourceRefs::empty()), github).await);
    let github = Responder::start().await;
    let sent = bodies(&write(tracker(&github, sources()), github).await);
    (raw, sent)
}

/// Each body `sent` differs from its `raw` twin and equals `neutralise` of it on `surface`.
fn check(what: &str, surfaces: &[Surface], (raw, sent): (Vec<String>, Vec<String>)) {
    assert_eq!(raw.len(), surfaces.len(), "{what}: {raw:?}");
    assert_eq!(sent.len(), surfaces.len(), "{what}: {sent:?}");
    for ((raw, sent), surface) in raw.iter().zip(&sent).zip(surfaces) {
        assert_ne!(sent, raw, "{what}: the source references went out");
        assert_eq!(*sent, neutralised(raw, *surface), "{what}");
    }
}

fn created() -> String {
    serde_json::json!({
        "id": 9001,
        "html_url": comment_url(9001),
        "user": {"login": BOT, "type": "Bot"},
        "body": "posted",
        "created_at": "2026-11-26T12:00:02Z",
        "updated_at": "2026-11-26T12:00:02Z",
    })
    .to_string()
}

#[tokio::test]
async fn the_record_is_neutralised() {
    let mut entry = binding();
    entry.entries.push(BindingEntry {
        kind: ArtefactKind::Decision,
        sha256: SHA.to_owned(),
        number: DECISION_ARTIFACT,
    });
    let sent = both(|tracker, github| {
        let entry = entry.clone();
        async move {
            github.reply(201, created());
            post_record(
                &tracker,
                &IssueNumber(ISSUE),
                Some(11),
                &Login("maintainer".to_owned()),
                "2026-11-24T10:05:00Z",
                Ruling::Approved,
                &entry,
                "As upstream/widgets#3 asks.",
                &mut Effects::default(),
            )
            .await
            .unwrap();
            github.requests()
        }
    })
    .await;
    check("record", &[Surface::CommentText], sent);
}

#[tokio::test]
async fn the_hint_answer_is_neutralised() {
    let sent = both(|tracker, github| async move {
        github.reply(201, created());
        let verdict = Verdict::Hint {
            hint: Hint::NotACommand("upstream/widgets#3".to_owned()),
            context: Some(PackageKind::Plan),
        };
        answer(
            &tracker,
            &IssueNumber(ISSUE),
            11,
            &verdict,
            &mut Effects::default(),
        )
        .await
        .unwrap();
        github.requests()
    })
    .await;
    check("answer", &[Surface::CommentText], sent);
}

#[tokio::test]
async fn the_set_back_answer_is_neutralised() {
    let sent = both(|tracker, github| async move {
        github.reply(201, created());
        let reason = StoreRefusal::StoreRefused {
            kind: "plan".to_owned(),
            number: 2,
            refusal: format!("the store refused {SOURCE_URL}"),
        }
        .named();
        let package = package();
        // Only the answer matters here; the value read that follows is not scripted.
        let _ = set_back(
            &tracker,
            &settings(),
            &IssueNumber(ISSUE),
            &[],
            Some(&package),
            &reason,
            &mut Effects::default(),
        )
        .await;
        github.requests()
    })
    .await;
    check("set-back", &[Surface::CommentText], sent);
}

#[tokio::test]
async fn the_shadow_edit_and_the_decision_artefact_are_neutralised() {
    let sent = both(|tracker, github| async move {
        let mut read: Value = serde_json::from_str(ARTIFACT).unwrap();
        read["artifact"]["number"] = DECISION_ARTIFACT.into();
        read["artifact"]["type"] = "json".into();
        read["artifact"]["body"] = decision_body().into();
        github.reply(200, COMMENT_EDITED);
        github.reply(200, read.to_string());
        github.reply(200, ARTIFACT_UPDATED);
        let package = package();
        let comments = [shadow(), package.clone()];
        let decided = Decided {
            kind: PackageKind::Plan,
            ruling: Ruling::Approved,
            package: &package,
            command_id: Some(11),
            approver: Some((
                Login("maintainer".to_owned()),
                "2026-11-24T10:05:00Z".to_owned(),
            )),
            record_url: comment_url(12),
            decision: Some(DECISION_ARTIFACT),
            delegated: false,
        };
        let mut effects = Effects::default();
        plan_steps(
            &tracker,
            &settings(),
            &IssueNumber(ISSUE),
            &comments,
            &decided,
            &mut effects,
        )
        .await
        .unwrap();
        assert_eq!(effects.wrote, ["shadow", "artifact"], "{effects:?}");
        github.requests()
    })
    .await;
    check(
        "shadow and artefact",
        &[Surface::CommentText, Surface::Artefact],
        sent,
    );
}

#[test]
fn the_judged_decision_reads_from_the_package() {
    assert_eq!(
        mintswarm_rules::render::approval::judged_decision(&package().body),
        Some(Decision::Auto)
    );
}
