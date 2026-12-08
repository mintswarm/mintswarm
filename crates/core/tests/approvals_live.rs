//! The approval path against real GitHub: `evaluate` on the GitHub tracker, over a scratch issue
//! `.mintswarm/dogfood/github/approval-live-check.sh` files and brings to every precondition the
//! judge checks, into a `PgBlobs` on a database the pg harness creates.
//!
//! Compiled only with both `live-github` and `pg-tests`, so no gate builds or runs it; the script
//! runs it, with its environment:
//!
//! - `MSW_LIVE_REPO`: the repository, `owner/name`;
//! - `MSW_LIVE_ISSUE`: the scratch issue;
//! - `MSW_LIVE_KEEPER_TOKEN`: a keeper installation token, every tracker call's;
//! - `MSW_LIVE_KEEPER` and `MSW_LIVE_BEE`: the keeper's and the bee's logins;
//! - `MSW_LIVE_CONFIG`: the `.mintswarm/config.yaml` whose `tracker.ingest`, `tracker.state`,
//!   `tracker.actions` and `tracker.kinds` the settings are built from.
//!
//! It prints one `live: ` line per check, which the script puts in its summary.

#![cfg(all(test, feature = "live-github", feature = "pg-tests"))]

use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::load_repo_config;
use mintswarm_core::approvals::evaluate::evaluate;
use mintswarm_core::approvals::trigger::ApprovalCause;
use mintswarm_core::blob::PgBlobs;
use mintswarm_core::migrations;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{ArtifactReads, Comment, Issues, Login};
use mintswarm_github::{
    Clock, CommentClient, ContentLimiter, FieldClient, GITHUB_API, GitHubReads, IssueWrites,
    MergeClient, Permissions, StatusClient, Token, TokenError,
};
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{self, BindingEntry, PackageRead};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{self, Bound, Marker};
use serde_json::Value;
use tokio_postgres::NoTls;

/// The test's environment, as the script sets it.
struct Live {
    owner: String,
    name: String,
    issue: u64,
    token: String,
    keeper: Login,
    bee: Login,
    config: String,
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set; run approval-live-check.sh"))
}

fn live() -> Live {
    let repo = var("MSW_LIVE_REPO");
    let (owner, name) = repo.split_once('/').expect("MSW_LIVE_REPO is owner/name");
    Live {
        owner: owner.to_owned(),
        name: name.to_owned(),
        issue: var("MSW_LIVE_ISSUE")
            .parse()
            .expect("MSW_LIVE_ISSUE is a number"),
        token: var("MSW_LIVE_KEEPER_TOKEN"),
        keeper: Login(var("MSW_LIVE_KEEPER")),
        bee: Login(var("MSW_LIVE_BEE")),
        config: std::fs::read_to_string(var("MSW_LIVE_CONFIG")).expect("the config reads"),
    }
}

/// The keeper token, handed out for every permission set: the script minted it with all the
/// tracker's calls need.
struct KeeperToken(String);

impl InstallationTokens for KeeperToken {
    async fn token(
        &self,
        _owner: &str,
        _repo: &str,
        _permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        Ok(Token::new(self.0.clone(), u64::MAX))
    }
}

/// The settings and the tracker the plane would build for the scratch issue's repository.
fn plane(live: &Live) -> (Settings, GitHubTracker<KeeperToken>) {
    let config = load_repo_config(&live.config).expect("the config loads");
    let settings = Settings {
        repository: format!("{}/{}", live.owner, live.name),
        bot: live.keeper.clone(),
        peer_logins: vec![live.bee.clone()],
        trust: config.trust().clone(),
        state: config
            .state()
            .cloned()
            .expect("the config has tracker.state"),
        actions: config.actions().clone(),
    };
    let (owner, name) = (live.owner.as_str(), live.name.as_str());
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    let clients = GitHubClients {
        reads: GitHubReads::new(
            GITHUB_API,
            owner,
            name,
            config.kinds().clone(),
            Vec::new(),
            live.keeper.clone(),
        )
        .expect("the reads client builds"),
        fields: FieldClient::new(GITHUB_API, owner, name).expect("the fields client builds"),
        statuses: StatusClient::new(GITHUB_API, owner, name).expect("the status client builds"),
        comments: CommentClient::new(
            GITHUB_API,
            owner,
            name,
            live.keeper.clone(),
            Arc::clone(&limiter),
            clock,
        )
        .expect("the comment client builds"),
        writes: IssueWrites::new(GITHUB_API, owner, name, limiter)
            .expect("the writes client builds"),
        merges: MergeClient::new(GITHUB_API, owner, name).expect("the merge client builds"),
    };
    let tracker = GitHubTracker::new(
        GITHUB_API,
        owner,
        name,
        KeeperToken(live.token.clone()),
        clients,
    )
    .with_own_logins(vec![live.keeper.clone(), live.bee.clone()]);
    (settings, tracker)
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// Every comment on the issue, as GitHub serves them now.
async fn comments<T: Issues>(tracker: &T, issue: u64) -> Vec<Comment> {
    tracker
        .read_issue(IssueNumber(issue), None)
        .await
        .map_err(|_| "the issue reads")
        .expect("the issue reads")
        .comments
}

/// The latest package comment by the bee: its body and its binding list.
fn package(comments: &[Comment], bee: &Login) -> (String, Vec<BindingEntry>) {
    let body = comments
        .iter()
        .rev()
        .find(|c| {
            c.author == *bee
                && matches!(command::package(&c.body), Some(PackageRead::Current { .. }))
        })
        .map(|c| c.body.clone())
        .expect("the bee posted a package");
    let entries = command::bindings(&body).expect("the package's list reads");
    (body, entries)
}

fn sha256_of(text: &str) -> String {
    digest(text.as_bytes())
}

#[tokio::test]
async fn the_plane_binds_and_records_a_live_approval() {
    let live = live();
    let (settings, tracker) = plane(&live);
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    let blobs = PgBlobs::new(pool_on(&db));
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);

    let before = comments(&tracker, live.issue).await;
    let (_, entries) = package(&before, &live.bee);

    let line = evaluate(
        &tracker,
        &blobs,
        &settings,
        IssueNumber(live.issue),
        ApprovalCause::Triggered,
        None,
    )
    .await;
    println!("live: first evaluation {line}");
    assert_eq!(line["outcome"], "judged", "{line}");
    assert_eq!(line["retry"], false, "{line}");

    // One record, by the keeper, whose entries are the package's binding lines.
    let after = comments(&tracker, live.issue).await;
    let new: Vec<&Comment> = after
        .iter()
        .filter(|c| !before.iter().any(|b| b.id == c.id))
        .collect();
    let records: Vec<&&Comment> = new
        .iter()
        .filter(|c| c.author == live.keeper && decision::bound(&c.body).is_some())
        .collect();
    assert_eq!(records.len(), 1, "one record is posted: {new:?}");
    let record = records[0];
    assert_eq!(
        decision::bound(&record.body),
        Some(Bound::Listed(entries.clone())),
        "the record's entries are the package's"
    );
    assert!(matches!(
        decision::read(&record.body),
        Some(Marker::Answer(_))
    ));
    println!("live: record {}", record.url);
    println!("live: record entries equal the package's binding lines: ok");

    // Each blob row is the canonical body GitHub served, under its entry's sha256.
    for entry in &entries {
        let served = tracker
            .read_artifact(IssueNumber(live.issue), entry.number)
            .await
            .map_err(|_| "the artefact reads")
            .expect("the artefact reads");
        let body = if entry.kind.as_str() == "decision" {
            None
        } else {
            Some(served.body.clone())
        };
        let row = admin
            .query_opt(
                "SELECT content FROM mintswarm.blobs WHERE sha256 = $1",
                &[&entry.sha256],
            )
            .await
            .expect("the blobs table reads")
            .map(|row| row.get::<_, Vec<u8>>(0));
        // The decision artefact was edited after the record; its stored row is the bytes as
        // bound, which the read-back below checks instead.
        if let Some(body) = body {
            assert_eq!(
                row.as_deref(),
                Some(canonical(&body).as_bytes()),
                "{} {}",
                entry.kind.as_str(),
                entry.number
            );
            println!(
                "live: {} {}: served raw sha256 {}, canonical {}, listed {}",
                entry.kind.as_str(),
                entry.number,
                sha256_of(&body),
                sha256_of(&canonical(&body)),
                entry.sha256
            );
        } else {
            let row = row.expect("the decision artefact's row is stored");
            assert_eq!(digest(&row), entry.sha256);
            println!(
                "live: decision {}: stored row hashes to the listed {}",
                entry.number, entry.sha256
            );
        }
    }

    // The decision artefact, read back, is the bound JSON with the maintainer's object naming
    // the record.
    let decision_entry = entries
        .iter()
        .find(|e| e.kind.as_str() == "decision")
        .expect("the package binds a decision artefact");
    let served = tracker
        .read_artifact(IssueNumber(live.issue), decision_entry.number)
        .await
        .map_err(|_| "the decision artefact reads")
        .expect("the decision artefact reads");
    let mut json: Value =
        serde_json::from_str(&served.body).expect("the decision artefact is JSON");
    let maintainer = json
        .as_object_mut()
        .and_then(|o| o.remove("maintainer"))
        .expect("the decision artefact has the maintainer's object");
    assert_eq!(maintainer["ruling"], "approved");
    assert_eq!(maintainer["record"], record.url.as_str());
    let row = admin
        .query_one(
            "SELECT content FROM mintswarm.blobs WHERE sha256 = $1",
            &[&decision_entry.sha256],
        )
        .await
        .expect("the bound decision is stored");
    let bound: Value =
        serde_json::from_slice(&row.get::<_, Vec<u8>>(0)).expect("the bound decision is JSON");
    assert_eq!(json, bound, "the edit added only the maintainer's object");
    println!("live: decision artefact holds the bound JSON and the maintainer's object: ok");

    // A second evaluation posts nothing and writes nothing.
    let again = evaluate(
        &tracker,
        &blobs,
        &settings,
        IssueNumber(live.issue),
        ApprovalCause::Triggered,
        None,
    )
    .await;
    println!("live: second evaluation {again}");
    let last = comments(&tracker, live.issue).await;
    assert_eq!(
        last.len(),
        after.len(),
        "the second evaluation posts nothing"
    );
    assert_eq!(
        again["wrote"].as_array().map(Vec::len).unwrap_or(0),
        0,
        "{again}"
    );
    let reread = tracker
        .read_artifact(IssueNumber(live.issue), decision_entry.number)
        .await
        .map_err(|_| "the decision artefact reads")
        .expect("the decision artefact reads");
    assert_eq!(
        reread.body, served.body,
        "the second evaluation writes no artefact"
    );
    println!("live: second evaluation wrote nothing: ok");
}
