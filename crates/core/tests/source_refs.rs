//! The sources resolver: each source gets exactly the project's code repositories whose GitHub
//! parent is that source, in any case; a project without a source reads nothing; a failed read
//! is an error; and the token-minting parents read `parent.full_name` on the scripted responder
//! with a `metadata: read` token.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use mintswarm_core::testing::project::record;
use mintswarm_core::tracker::github::InstallationTokens;
use mintswarm_core::tracker::sources::{
    RecordSources, RepositoryParents, ResolvedSources, SourcesError, TokenParents, resolve,
};
use mintswarm_domain::source_ref::RepoLocator;
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Permissions, ReadError, RetryPolicy, Token, TokenError};

/// Parents by repository, lowercased; every read is recorded.
#[derive(Default)]
struct Parents {
    parents: BTreeMap<String, Option<String>>,
    fail: Option<String>,
    read: Mutex<Vec<String>>,
}

impl Parents {
    fn with(entries: &[(&str, Option<&str>)]) -> Self {
        Self {
            parents: entries
                .iter()
                .map(|(code, parent)| (code.to_ascii_lowercase(), parent.map(str::to_owned)))
                .collect(),
            ..Self::default()
        }
    }

    fn reads(&self) -> Vec<String> {
        self.read.lock().unwrap().clone()
    }
}

impl RepositoryParents for Parents {
    async fn parent(&self, repository: &RepoLocator) -> Result<Option<String>, SourcesError> {
        let name = repository.to_string();
        self.read.lock().unwrap().push(name.clone());
        if self.fail.as_deref() == Some(name.as_str()) {
            return Err(SourcesError::Read {
                repository: name,
                source: ReadError::NotFound {
                    endpoint: "GET /repos/x/y".to_owned(),
                },
            });
        }
        Ok(self
            .parents
            .get(&name.to_ascii_lowercase())
            .cloned()
            .flatten())
    }
}

fn forks_of(resolved: &ResolvedSources) -> Vec<(String, Vec<String>)> {
    resolved
        .refs()
        .sources()
        .iter()
        .map(|source| {
            (
                source.locator.to_string(),
                source.forks.iter().map(ToString::to_string).collect(),
            )
        })
        .collect()
}

#[tokio::test]
async fn each_source_gets_exactly_its_own_forks_in_any_case() {
    let sources = RecordSources::new(
        vec!["upstream/widgets".to_owned(), "Other/Gadgets".to_owned()],
        vec![
            "octo/widgets".to_owned(),
            "octo/gadgets".to_owned(),
            "octo/plain".to_owned(),
            "octo/elsewhere".to_owned(),
        ],
    );
    let parents = Parents::with(&[
        ("octo/widgets", Some("Upstream/Widgets")),
        ("octo/gadgets", Some("other/gadgets")),
        ("octo/plain", None),
        ("octo/elsewhere", Some("someone/widgets")),
    ]);
    let resolved = resolve(&sources, &parents).await.unwrap();
    assert_eq!(
        forks_of(&resolved),
        vec![
            (
                "upstream/widgets".to_owned(),
                vec!["octo/widgets".to_owned()]
            ),
            ("Other/Gadgets".to_owned(), vec!["octo/gadgets".to_owned()]),
        ]
    );
    assert_eq!(parents.reads().len(), 4);
}

#[tokio::test]
async fn a_project_without_a_source_reads_nothing() {
    let record = record("widgets", &[("octo/code", "main")], "octo/widgets");
    let sources = RecordSources::of_record(&record);
    assert!(sources.sources().is_empty());
    assert_eq!(sources.code(), ["octo/code".to_owned()]);
    let parents = Parents::with(&[("octo/code", Some("upstream/code"))]);
    let resolved = resolve(&sources, &parents).await.unwrap();
    assert!(resolved.refs().sources().is_empty());
    assert!(parents.reads().is_empty());
}

#[tokio::test]
async fn a_failed_parent_read_is_an_error() {
    let sources = RecordSources::new(
        vec!["upstream/widgets".to_owned()],
        vec!["octo/widgets".to_owned(), "octo/broken".to_owned()],
    );
    let parents = Parents {
        fail: Some("octo/broken".to_owned()),
        ..Parents::with(&[("octo/widgets", Some("upstream/widgets"))])
    };
    let error = resolve(&sources, &parents).await.unwrap_err();
    assert!(matches!(error, SourcesError::Read { .. }), "{error:?}");
}

#[tokio::test]
async fn a_locator_that_is_not_owner_name_is_an_error() {
    let sources = RecordSources::new(vec!["upstream".to_owned()], Vec::new());
    let error = resolve(&sources, &Parents::default()).await.unwrap_err();
    assert!(matches!(error, SourcesError::Locator { .. }), "{error:?}");
}

#[test]
fn store_sources_are_added_once() {
    let sources = RecordSources::new(vec!["upstream/widgets".to_owned()], Vec::new())
        .with_sources(["Upstream/Widgets".to_owned(), "other/gadgets".to_owned()]);
    assert_eq!(
        sources.sources(),
        ["upstream/widgets".to_owned(), "other/gadgets".to_owned()]
    );
}

/// One token for every repository; every ask is recorded.
#[derive(Default)]
struct OneToken {
    asked: Mutex<Vec<(String, Permissions)>>,
}

impl InstallationTokens for OneToken {
    async fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> Result<Token, TokenError> {
        self.asked
            .lock()
            .unwrap()
            .push((format!("{owner}/{repo}"), permissions.clone()));
        Ok(Token::new("ghs_s0urceT0kenV4lue".to_owned(), 0))
    }
}

#[tokio::test]
async fn token_parents_read_the_parent_with_a_metadata_token() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        r#"{"id":1,"full_name":"octo/widgets","fork":true,"parent":{"id":2,"full_name":"upstream/widgets"}}"#,
    );
    responder.reply(200, r#"{"id":3,"full_name":"octo/plain","fork":false}"#);
    let tokens = Arc::new(OneToken::default());
    let parents = TokenParents::new(
        Arc::clone(&tokens),
        &responder.base,
        RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        },
        Login("keeper[bot]".to_owned()),
    );
    let sources = RecordSources::new(
        vec!["upstream/widgets".to_owned()],
        vec!["octo/widgets".to_owned(), "octo/plain".to_owned()],
    );
    let resolved = resolve(&sources, &parents).await.unwrap();
    assert_eq!(
        forks_of(&resolved),
        vec![(
            "upstream/widgets".to_owned(),
            vec!["octo/widgets".to_owned()]
        )]
    );
    let paths: Vec<String> = responder
        .requests()
        .into_iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(paths, ["GET /repos/octo/widgets", "GET /repos/octo/plain"]);
    let asked = tokens.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    for (_, permissions) in &asked {
        assert_eq!(permissions, &Permissions::read(["metadata"]));
    }
    assert_eq!(asked[0].0, "octo/widgets");
}
