//! The plane's listed write paths refuse a source tracker and send nothing: an [`Evaluator`]
//! whose tracker key names a source, over the keeper tracker [`keeper_tracker`] builds on a
//! scripted local API, gives [`TrackingError::Refused`] naming the key for a state-sync cause
//! (the evaluation and its blocker report), an approvals cause (the records, field and status
//! writes, and the approver's assignment) and a pull request's cause, and the API is never
//! asked anything, not even for a token. It needs no database, no key and no network beyond
//! loopback.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use mintswarm_config::{
    ActionTable, BLOCKED, NONE, QUEUED, REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode,
    Trust, TrustPermission,
};
use mintswarm_core::approvals::trigger::ApprovalCause;
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::queue::{Entry, Evaluator};
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::tracker::github::InstallationTokens;
use mintswarm_core::tracker::handles::{TrackerHandles, TrackingError};
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::watch::{AdmissionSettings, ProjectActions};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, RevId, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::source_ref::SourceRefs;
use mintswarm_domain::tracker::{IssueType, Kinds, Login};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Permissions, Token, TokenError};
use mintswarm_server::state_sync::keeper_tracker;

const REPOSITORY: &str = "up/widgets";
const SOURCE: &str = "upstream";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const MAINTAINER: &str = "maintainer";

/// A token source that counts its asks and gives a token for each.
#[derive(Default)]
struct CountingTokens {
    asks: Mutex<usize>,
}

impl InstallationTokens for CountingTokens {
    async fn token(&self, _: &str, _: &str, _: &Permissions) -> Result<Token, TokenError> {
        *self.asks.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Ok(Token::new("ghs_source".to_owned(), u64::MAX))
    }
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
        kinds: Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]),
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

#[tokio::test]
async fn every_listed_path_refuses_a_source_tracker_and_sends_nothing() {
    let server = Responder::start().await;
    let tokens = Arc::new(CountingTokens::default());
    let tracker = keeper_tracker(
        &server.base,
        Arc::clone(&tokens),
        7,
        &Login(KEEPER.to_owned()),
        &[Login(BEE.to_owned())],
        REPOSITORY,
        &admission(),
        &ResolvedSources::fixture(SourceRefs::empty()),
    )
    .expect("the tracker is built");
    let key = TrackerKey::new(SOURCE).expect("a tracker key");
    let handles = Arc::new(TrackerHandles::new([(
        key.clone(),
        TrackerRole::Source,
        Some(Arc::new(tracker)),
    )]));
    let evaluator = Evaluator::new(
        handles,
        key.clone(),
        Arc::new(MemoryBlobs::new()),
        settings(),
    )
    .with_approvals()
    .with_work_branch(BranchName("main".to_owned()))
    .with_keeper(
        BranchName("main".to_owned()),
        vec!["gates".to_owned()],
        vec![Login(BEE.to_owned())],
    );
    let blocker_added = Entry {
        fan_out: true,
        ..Entry::triggered(vec![BlockerChange {
            blocker: IssueNumber(12),
            repository: REPOSITORY.to_owned(),
            change: BlockerChangeKind::Added,
        }])
    };
    for (case, entry) in [
        ("a state-sync evaluation and report", blocker_added),
        ("a swept state-sync evaluation", Entry::of(Cause::Sweep)),
        (
            "the approvals writes and the approver",
            Entry::approvals(ApprovalCause::Triggered),
        ),
        ("the sweep's state-sync and approvals", Entry::swept()),
        ("a pull request's keeper evaluation", Entry::pull()),
    ] {
        match evaluator.run(IssueNumber(7), &entry).await {
            Err(TrackingError::Refused(refused)) => {
                assert_eq!(refused.key(), &key, "{case}");
                assert!(refused.to_string().contains(SOURCE), "{case}: {refused}");
            }
            other => panic!("{case}: expected a refusal, got {other:?}"),
        }
    }
    assert!(server.requests().is_empty(), "no request reached the API");
    assert_eq!(
        *tokens.asks.lock().unwrap_or_else(PoisonError::into_inner),
        0,
        "no token was asked for"
    );
}
