//! The CLA exchange shapes of `domain::cla` round-trip a sample through serde JSON unchanged,
//! with every optional field set and with all of them absent, and refuse an unknown key.

use mintswarm_domain::cla::{ClaCheckOutput, ClaCommitsSeen, ClaNewSignatures, PrSnapshot};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// `sample` reads as `T`, writes back to an equal value, and that value reads to an equal `T`.
fn round_trips<T>(sample: &Value)
where
    T: DeserializeOwned + Serialize + PartialEq + std::fmt::Debug,
{
    let parsed: T = serde_json::from_value(sample.clone()).expect("the sample reads");
    let written = serde_json::to_value(&parsed).expect("the shape writes");
    assert_eq!(&written, sample);
    let reparsed: T = serde_json::from_value(written).expect("the written value reads");
    assert_eq!(reparsed, parsed);
}

/// `sample` with `key` added at the JSON pointer `at` is refused as `T`.
fn refuses_unknown<T: DeserializeOwned + std::fmt::Debug>(sample: &Value, at: &str) {
    let mut sample = sample.clone();
    sample
        .pointer_mut(at)
        .and_then(Value::as_object_mut)
        .expect("the pointer names an object")
        .insert("surplus".to_owned(), json!(1));
    assert!(serde_json::from_value::<T>(sample).is_err(), "{at}");
}

fn pull_request() -> Value {
    json!({
        "number": 7,
        "url": "https://github.com/o/r/pull/7",
        "title": "Fix",
        "body": "Text\nI have read the CLA 1.0.",
        "body_sha256": "ab",
        "body_edited_at": "2026-12-07T10:00:00Z",
        "author": { "login": "alice", "id": 1, "type": "User" },
        "head": { "sha": "c2", "ref": "fix", "repository": "alice/r" },
        "base": { "ref": "master" },
        "state": "open",
        "labels": ["cla: signed"],
        "source": "fork"
    })
}

fn snapshot_full() -> Value {
    json!({
        "pull_request": pull_request(),
        "commits": [{
            "sha": "c2",
            "author": {
                "name": "Alice",
                "email": "alice@example.com",
                "account": { "login": "alice", "id": 1, "user_type": "User" }
            },
            "committer": {
                "name": "GitHub",
                "email": "noreply@github.com",
                "account": { "login": "web-flow", "id": 19864447, "user_type": "User" }
            },
            "message": "Fix\n\nCo-authored-by: Bob <bob@example.com>",
            "verified": true
        }],
        "commits_total": 1,
        "commits_truncated": false,
        "body_history": {
            "edits": [{
                "editor": "alice",
                "edited_at": "2026-12-07T09:00:00Z",
                "deleted": false,
                "text": "Text"
            }],
            "complete": true,
            "includes_created_edit": true,
            "last_edited_by": "alice",
            "last_edited_at": "2026-12-07T10:00:00Z",
            "created_at": "2026-12-07T09:00:00Z"
        },
        "comments": [{
            "id": 11,
            "url": "https://github.com/o/r/pull/7#issuecomment-11",
            "author": { "login": "bob", "id": 2, "user_type": "User" },
            "body": "I have read the CLA 1.0.",
            "sha256": "cd",
            "created_at": "2026-12-07T11:00:00Z",
            "history": {
                "edits": [],
                "complete": true,
                "includes_created_edit": false,
                "last_edited_by": "bob",
                "last_edited_at": "2026-12-07T11:30:00Z",
                "created_at": "2026-12-07T11:00:00Z"
            }
        }],
        "label_events": [{
            "kind": "labeled",
            "label": "cla: signed",
            "actor": "mintswarm-dev-keeper[bot]",
            "app": "mintswarm-dev-keeper",
            "created_at": "2026-12-07T12:00:00Z",
            "id": 21
        }]
    })
}

fn snapshot_bare() -> Value {
    let mut pull_request = pull_request();
    let object = pull_request.as_object_mut().expect("an object");
    object.remove("body_edited_at");
    object
        .get_mut("head")
        .and_then(Value::as_object_mut)
        .expect("head is an object")
        .remove("repository");
    json!({
        "pull_request": pull_request,
        "commits": [{
            "sha": "c2",
            "author": {},
            "committer": { "account": { "login": "alice", "id": 1 } },
            "message": "Fix",
            "verified": false
        }],
        "commits_total": 1,
        "commits_truncated": false,
        "body_history": {
            "edits": [{ "edited_at": "2026-12-07T09:00:00Z", "deleted": true }],
            "complete": false,
            "includes_created_edit": true,
            "created_at": "2026-12-07T09:00:00Z"
        },
        "comments": [{
            "id": 11,
            "url": "https://github.com/o/r/pull/7#issuecomment-11",
            "body": "x",
            "sha256": "cd",
            "created_at": "2026-12-07T11:00:00Z",
            "history": {
                "edits": [],
                "complete": true,
                "includes_created_edit": false,
                "created_at": "2026-12-07T11:00:00Z"
            }
        }],
        "label_events": [{
            "kind": "unlabeled",
            "label": "cla: signed",
            "created_at": "2026-12-07T12:00:00Z",
            "id": 21
        }]
    })
}

fn signatures_full() -> Value {
    json!({
        "signatures": [{
            "user_id": 2,
            "login": "bob",
            "version": "1.0",
            "source": "comment",
            "comment_id": 11,
            "url": "https://github.com/o/r/pull/7#issuecomment-11",
            "sha256": "cd",
            "editor_login": "bob",
            "edited_at": "2026-12-07T11:30:00Z"
        }]
    })
}

fn signatures_bare() -> Value {
    json!({
        "signatures": [{
            "user_id": 1,
            "login": "alice",
            "version": "1.0",
            "source": "pr_body",
            "url": "https://github.com/o/r/pull/7",
            "sha256": "ab",
            "editor_login": "alice",
            "edited_at": "2026-12-07T10:00:00Z"
        }]
    })
}

fn commits_seen() -> Value {
    json!({
        "commits": [
            { "sha": "c1", "first_seen_at": "2026-12-07T09:00:00Z" },
            { "sha": "c2", "first_seen_at": "2026-12-07T10:00:00Z" }
        ]
    })
}

fn check_output() -> Value {
    json!({
        "cla_status": {
            "version": "1.0",
            "head": "c2",
            "complete": true,
            "signers": [{
                "identity": "bob",
                "login": "bob",
                "user_id": 2,
                "roles": ["pr_author", "author"],
                "state": "signed",
                "line": "I have read the CLA 1.0.",
                "signature": {
                    "version": "1.0",
                    "source": "comment",
                    "url": "https://github.com/o/r/pull/7#issuecomment-11",
                    "sha256": "cd",
                    "edited_at": "2026-12-07T11:30:00Z"
                }
            }]
        },
        "signatures": signatures_full(),
        "commits": commits_seen()
    })
}

#[test]
fn the_pr_snapshot_round_trips() {
    round_trips::<PrSnapshot>(&snapshot_full());
    round_trips::<PrSnapshot>(&snapshot_bare());
}

#[test]
fn the_new_signatures_round_trip() {
    round_trips::<ClaNewSignatures>(&signatures_full());
    round_trips::<ClaNewSignatures>(&signatures_bare());
    round_trips::<ClaNewSignatures>(&json!({ "signatures": [] }));
}

#[test]
fn the_commits_seen_round_trip() {
    round_trips::<ClaCommitsSeen>(&commits_seen());
    round_trips::<ClaCommitsSeen>(&json!({ "commits": [] }));
}

#[test]
fn the_check_output_round_trips() {
    round_trips::<ClaCheckOutput>(&check_output());
}

#[test]
fn an_unknown_key_is_refused() {
    let snapshot = snapshot_full();
    for at in [
        "",
        "/pull_request",
        "/commits/0",
        "/commits/0/author",
        "/commits/0/author/account",
        "/body_history",
        "/body_history/edits/0",
        "/comments/0",
        "/comments/0/history",
        "/label_events/0",
    ] {
        refuses_unknown::<PrSnapshot>(&snapshot, at);
    }
    refuses_unknown::<ClaNewSignatures>(&signatures_full(), "");
    refuses_unknown::<ClaNewSignatures>(&signatures_full(), "/signatures/0");
    refuses_unknown::<ClaCommitsSeen>(&commits_seen(), "");
    refuses_unknown::<ClaCommitsSeen>(&commits_seen(), "/commits/0");
    refuses_unknown::<ClaCheckOutput>(&check_output(), "");
}

#[test]
fn a_missing_required_key_is_refused() {
    let mut snapshot = snapshot_full();
    snapshot
        .as_object_mut()
        .expect("an object")
        .remove("commits_total");
    assert!(serde_json::from_value::<PrSnapshot>(snapshot).is_err());
    let mut signatures = signatures_full();
    signatures
        .pointer_mut("/signatures/0")
        .and_then(Value::as_object_mut)
        .expect("an object")
        .remove("editor_login");
    assert!(serde_json::from_value::<ClaNewSignatures>(signatures).is_err());
}
