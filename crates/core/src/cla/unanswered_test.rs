//! The CLA store against a database that does not answer: its connect and each of its calls end
//! within the limit and close the connection, and a write whose commit got no answer may have
//! happened.

use std::num::NonZeroU64;
use std::time::{Duration, Instant};

use mintswarm_domain::cla::{ClaCommitSeen, ClaCommitsSeen, ClaNewSignature, ClaNewSignatures};
use mintswarm_domain::data_kinds::{ClaSignatureRecord, ClaSignatureSource, ClaSignaturesData};
use mintswarm_domain::tracker::Login;

use super::{ClaProject, ClaStore, ClaStoreError};
use crate::limited::AnswerLimit;
use crate::migrations;
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, silent_server};

/// The answer limit of the tests against a silent server.
const LIMIT: Duration = Duration::from_millis(200);

/// What only the signature insert holds.
const SIGNATURE_INSERT: &str = "INSERT INTO mintswarm.cla_signature";

/// What only the evidence update holds.
const EVIDENCE_UPDATE: &str = "SET evidence_url";

fn project() -> ClaProject {
    ClaProject {
        project_id: "acme".to_owned(),
        repository: "acme/widgets".to_owned(),
    }
}

fn signatures() -> ClaNewSignatures {
    ClaNewSignatures {
        signatures: vec![ClaNewSignature {
            user_id: NonZeroU64::new(7).expect("a non-zero id"),
            login: Login("signer".to_owned()),
            version: "1".to_owned(),
            source: ClaSignatureSource::PrBody,
            comment_id: None,
            url: "https://github.com/acme/widgets/pull/1".to_owned(),
            sha256: "0".repeat(64),
            editor_login: Login("signer".to_owned()),
            edited_at: "2026-12-01T10:00:00Z".to_owned(),
        }],
    }
}

fn commits() -> ClaCommitsSeen {
    ClaCommitsSeen {
        commits: vec![ClaCommitSeen {
            sha: "a".repeat(40),
            first_seen_at: "2026-12-01T10:00:00Z".to_owned(),
        }],
    }
}

fn recorded() -> ClaSignaturesData {
    ClaSignaturesData {
        signatures: vec![ClaSignatureRecord {
            login: Login("signer".to_owned()),
            user_id: NonZeroU64::new(7).expect("a non-zero id"),
            version: "1".to_owned(),
            source: ClaSignatureSource::PrBody,
            url: "https://github.com/acme/widgets/pull/1".to_owned(),
            sha256: "0".repeat(64),
            edited_at: "2026-12-01T10:00:00Z".to_owned(),
            recorded_at: "2026-12-01T10:00:00Z".to_owned(),
        }],
    }
}

/// Whether `error` is a missing answer to something that was not a commit.
fn unanswered(error: &ClaStoreError) -> bool {
    matches!(error, ClaStoreError::Unanswered(_)) && !error.may_have_committed()
}

#[tokio::test]
async fn a_connect_with_no_greeting_ends_within_the_limit() {
    let server = silent_server(b"").await;
    bounded(async {
        let started = Instant::now();
        let connected = ClaStore::connect_within(server.config(), AnswerLimit::new(LIMIT)).await;
        let Err(error) = connected else {
            panic!("the server never greets");
        };
        assert!(unanswered(&error), "{error:?}");
        assert!(started.elapsed() < LIMIT * 3, "{:?}", started.elapsed());
        let heard = server.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn every_call_that_gets_no_answer_ends_within_the_limit() {
    let server = silent_server(GREETING).await;
    bounded(async {
        for call in 0..5 {
            let mut store = ClaStore::connect_within(server.config(), AnswerLimit::new(LIMIT))
                .await
                .expect("the server greets");
            let started = Instant::now();
            let error = match call {
                0 => store.project_of("acme/widgets").await.err(),
                1 => store
                    .record(&project(), 1, &signatures(), &commits())
                    .await
                    .err(),
                2 => store.signatures(&project()).await.err(),
                3 => store.commits(&project(), 1).await.err(),
                _ => store
                    .mark_evidence(&project(), &recorded(), "https://example.com")
                    .await
                    .err(),
            }
            .expect("the server never answers");
            assert!(unanswered(&error), "call {call}: {error:?}");
            assert!(
                started.elapsed() < LIMIT * 3,
                "call {call}: {:?}",
                started.elapsed()
            );
        }
        let heard = server.heard_closed(5).await;
        assert_eq!(heard.closed, 5, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn a_write_whose_commit_got_no_answer_may_have_happened() {
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated")
        .0;
    for arming in [SIGNATURE_INSERT, EVIDENCE_UPDATE] {
        let relay = Relay::start(db.config(), arming, "COMMIT", Last::Passed).await;
        bounded(async {
            let limit = AnswerLimit::new(Duration::from_secs(30)).with_silence(relay.silence());
            let mut store = ClaStore::connect_within(relay.config(), limit)
                .await
                .expect("the relay accepts connections");
            let written = if arming == SIGNATURE_INSERT {
                store
                    .record(&project(), 1, &signatures(), &commits())
                    .await
                    .map(drop)
            } else {
                store
                    .mark_evidence(&project(), &recorded(), "https://example.com")
                    .await
            };
            let Err(error) = written else {
                panic!("{arming}: the commit has no answer");
            };
            assert!(error.may_have_committed(), "{arming}: {error:?}");
            let started = Instant::now();
            let later = store.project_of("acme/widgets").await;
            assert!(
                matches!(&later, Err(error) if unanswered(error)),
                "{arming}: {later:?}"
            );
            assert!(started.elapsed() < Duration::from_secs(1), "fails at once");
            let heard = relay.heard().await;
            assert_eq!(heard.closed, 1, "{arming}: {heard:?}");
        })
        .await;
    }
}
