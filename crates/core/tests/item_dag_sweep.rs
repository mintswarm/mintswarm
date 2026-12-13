//! The sweep's listings with and without a checkpoint, under each trust, and its keys
//! and payloads. The sweep and its commit as jobs are in `item_dag_sweep_pg.rs` and
//! `state_sync_jobs_pg.rs`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{Trust, TrustMatch};
use mintswarm_core::item_dag::sweep::{
    SWEEP_INTERVAL, commit_payload, commit_since, last_commit, queries, sweep_key,
};
use mintswarm_domain::ids::{JobId, ProjectId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::{IssueQuery, IssueState};
use serde_json::json;

const MAINTAINER: &str = "maintainer";
const LABEL: &str = "mintswarm";
const OLD: &str = "2026-11-20T08:00:00Z";

fn trust() -> Trust {
    Trust {
        labels: vec![LABEL.to_owned()],
        authors: vec![Login(MAINTAINER.to_owned())],
        r#match: TrustMatch::Any,
    }
}

fn query(state: IssueState, since: Option<&str>, by: By) -> IssueQuery {
    let (labels, creator) = match by {
        By::Label => (vec![LABEL.to_owned()], None),
        By::Author => (Vec::new(), Some(Login(MAINTAINER.to_owned()))),
    };
    IssueQuery {
        state,
        since: since.map(str::to_owned),
        labels,
        creator,
    }
}

#[derive(Clone, Copy)]
enum By {
    Label,
    Author,
}

#[test]
fn a_sweep_without_a_checkpoint_lists_all_with_no_since() {
    assert_eq!(
        queries(&trust(), None),
        vec![
            query(IssueState::All, None, By::Label),
            query(IssueState::All, None, By::Author),
        ]
    );
}

#[test]
fn a_sweep_with_a_checkpoint_lists_open_then_all_since_it() {
    assert_eq!(
        queries(&trust(), Some(OLD)),
        vec![
            query(IssueState::Open, None, By::Label),
            query(IssueState::Open, None, By::Author),
            query(IssueState::All, Some(OLD), By::Label),
            query(IssueState::All, Some(OLD), By::Author),
        ]
    );
}

#[test]
fn under_match_all_only_the_labels_are_listed() {
    let all = Trust {
        r#match: TrustMatch::All,
        ..trust()
    };
    assert_eq!(
        queries(&all, None),
        vec![query(IssueState::All, None, By::Label)]
    );
}

#[test]
fn an_empty_trust_lists_nothing() {
    let empty = Trust {
        labels: Vec::new(),
        authors: Vec::new(),
        r#match: TrustMatch::Any,
    };
    assert!(queries(&empty, Some(OLD)).is_empty());
    let authors_only = Trust {
        labels: Vec::new(),
        authors: vec![Login(MAINTAINER.to_owned())],
        r#match: TrustMatch::All,
    };
    assert!(queries(&authors_only, None).is_empty());
}

#[test]
fn the_sweep_key_and_payloads() {
    assert_eq!(sweep_key(&ProjectId("p-1".into())), "sweep:p-1");
    assert_eq!(SWEEP_INTERVAL, Duration::from_secs(3600));
    let payload = commit_payload(OLD);
    assert_eq!(payload, json!({ "since": OLD }));
    assert_eq!(commit_since(&payload), Some(OLD));
    assert_eq!(commit_since(&json!({})), None);
    assert_eq!(
        last_commit(&json!({ "commit": "17" })),
        Some(JobId("17".into()))
    );
    assert_eq!(last_commit(&json!({})), None);
}
