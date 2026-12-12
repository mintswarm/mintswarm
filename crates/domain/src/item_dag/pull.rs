//! The pull rows of the work-item DAG, design §7.3 of #578: one row per pull request of a
//! project, with the facts the tracker shows, the item its head branch names, and its phase.
//!
//! - [`item_of_branch`] gives the item a head branch names.
//! - [`review_decisions`] reduces a pull request's reviews to who approves it and who requests
//!   changes, and [`phase`] derives the [`PullPhase`] from the facts, first match winning.
//! - [`PullFacts::from_reads`] builds the facts from the tracker's three pull reads, and
//!   [`PullRow::new`] the row, with its head item and phase.
//! - [`pull_diff`] compares a stored row with a fresh one, giving the write and whether
//!   `phase_since` and `ready_at` are stamped now.
//! - [`reconcile_pull_key`], [`reconcile_pull_payload`] and [`reconcile_pull_target`] name a
//!   `reconcile_pull` job's coalesce key, payload and target.
//!
//! Everything here is pure: the caller reads the tracker and the store, and writes what
//! [`pull_diff`] gives.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::{ItemKey, REPOSITORY};
use crate::ids::{IssueNumber, PrNumber, ProjectId};
use crate::names::named_enum;
use crate::time::parse_utc_seconds;
use crate::tracker::{Login, PullDetail, RequestedReviewers, Review};

/// The item a head branch names: `n` for `mintswarm/<n>-…` and `<type>/<n>-…`, where `<type>`
/// is lower-case ASCII letters.
pub fn item_of_branch(branch: &str) -> Option<u64> {
    let (prefix, rest) = branch.split_once('/')?;
    if prefix != "mintswarm"
        && (prefix.is_empty() || !prefix.bytes().all(|c| c.is_ascii_lowercase()))
    {
        return None;
    }
    let (number, _) = rest.split_once('-')?;
    if number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().filter(|n| *n > 0)
}

/// The key of a pull row: a project, a code repository in `owner/name` form and a pull request
/// number.
///
/// [`PullKey::new`] folds the repository to ASCII lower case, as [`ItemKey::new`] does.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PullKey {
    project: ProjectId,
    repository: String,
    number: PrNumber,
}

impl PullKey {
    /// The key of pull request `number` in `repository` (`owner/name`, any case) for `project`.
    pub fn new(project: ProjectId, repository: impl Into<String>, number: PrNumber) -> Self {
        let mut repository = repository.into();
        repository.make_ascii_lowercase();
        Self {
            project,
            repository,
            number,
        }
    }

    /// The project the row belongs to.
    pub fn project(&self) -> &ProjectId {
        &self.project
    }

    /// The repository, `owner/name` in ASCII lower case.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The pull request number.
    pub fn number(&self) -> &PrNumber {
        &self.number
    }
}

named_enum! {
    /// A pull request's state on the tracker. A merged pull request is `merged`, not `closed`.
    pub enum PullState {
        Open => "open",
        Closed => "closed",
        Merged => "merged",
    }
}

named_enum! {
    /// Where a pull request stands, as [`phase`] derives it from its facts.
    pub enum PullPhase {
        Merged => "merged",
        Closed => "closed",
        Draft => "draft",
        /// A review is requested from a person or a team and not yet given.
        AwaitingApproval => "awaiting_approval",
        /// A person's latest decisive review requests changes.
        ChangesRequested => "changes_requested",
        /// A person's latest decisive review approves it.
        Approved => "approved",
        /// Open and none of the above.
        Ready => "ready",
    }
}

/// A login a review is requested from, with whether it is a bot.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestedReviewer {
    pub login: Login,
    pub bot: bool,
}

/// What the tracker shows of a pull request, as a pull row keeps it. The text is untrusted,
/// read as data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullFacts {
    pub title: String,
    pub head_branch: String,
    pub head_sha: String,
    pub state: PullState,
    pub draft: bool,
    /// The logins a review is requested from, sorted by login and each once.
    pub requested_reviewers: Vec<RequestedReviewer>,
    /// The team slugs a review is requested from, sorted and each once.
    pub requested_teams: Vec<String>,
    /// The people whose latest decisive review approves, sorted ([`review_decisions`]).
    pub approved_by: Vec<Login>,
    /// The people whose latest decisive review requests changes, sorted.
    pub changes_requested_by: Vec<Login>,
    pub created_at: Option<SystemTime>,
    pub updated_at: Option<SystemTime>,
    pub merged_at: Option<SystemTime>,
    pub closed_at: Option<SystemTime>,
}

/// `YYYY-MM-DDTHH:MM:SSZ` as a [`SystemTime`].
fn utc_time(text: &str) -> Option<SystemTime> {
    parse_utc_seconds(text).map(|seconds| SystemTime::UNIX_EPOCH + Duration::from_secs(seconds))
}

/// An optional time read: `Some(None)` for none, `None` for a malformed one.
fn opt_time(text: Option<&str>) -> Option<Option<SystemTime>> {
    match text {
        None => Some(None),
        Some(text) => utc_time(text).map(Some),
    }
}

impl PullFacts {
    /// The facts of the reads of one pull request: its own fields, its reviews in the host's
    /// order, and its requested reviewers. `None` when its state is neither `open` nor `closed`,
    /// or a time is not `YYYY-MM-DDTHH:MM:SSZ`; an empty `created_at` reads as none.
    pub fn from_reads(
        pull: &PullDetail,
        reviews: &[Review],
        requested: &RequestedReviewers,
    ) -> Option<Self> {
        let state = if pull.merged {
            PullState::Merged
        } else if pull.state.eq_ignore_ascii_case("open") {
            PullState::Open
        } else if pull.state.eq_ignore_ascii_case("closed") {
            PullState::Closed
        } else {
            return None;
        };
        let created_at = opt_time(Some(pull.created_at.as_str()).filter(|text| !text.is_empty()))?;
        let mut requested_reviewers: Vec<RequestedReviewer> = requested
            .users
            .iter()
            .map(|login| RequestedReviewer {
                login: login.clone(),
                bot: requested.bots.contains(login),
            })
            .collect();
        requested_reviewers.sort();
        requested_reviewers.dedup_by(|later, earlier| later.login == earlier.login);
        let mut requested_teams = requested.teams.clone();
        requested_teams.sort();
        requested_teams.dedup();
        let (approved_by, changes_requested_by) = review_decisions(reviews);
        Some(Self {
            title: pull.title.clone(),
            head_branch: pull.branch.0.clone(),
            head_sha: pull.head.0.clone(),
            state,
            draft: pull.draft,
            requested_reviewers,
            requested_teams,
            approved_by,
            changes_requested_by,
            created_at,
            updated_at: opt_time(pull.updated_at.as_deref())?,
            merged_at: opt_time(pull.merged_at.as_deref())?,
            closed_at: opt_time(pull.closed_at.as_deref())?,
        })
    }
}

/// Who approves a pull request and who requests changes, each sorted, from its reviews in the
/// host's order.
///
/// Bot reviews are ignored. For each person, the latest of their `APPROVED`,
/// `CHANGES_REQUESTED` and `DISMISSED` reviews decides, and counts unless it is `DISMISSED`,
/// so a dismissal withdraws that person's decision as the host's own review decision does: an
/// approval followed by a dismissed change request leaves no decision, never the earlier
/// approval. This is option (a) of the analysis's question q1, which the plan adopted.
/// `COMMENTED` and `PENDING` reviews never replace a decisive one.
pub fn review_decisions(reviews: &[Review]) -> (Vec<Login>, Vec<Login>) {
    let mut latest: BTreeMap<&Login, &str> = BTreeMap::new();
    for review in reviews.iter().filter(|review| !review.author_is_bot) {
        let state = review.state.as_str();
        if matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            latest.insert(&review.author, state);
        }
    }
    let with = |wanted: &str| {
        latest
            .iter()
            .filter(|(_, state)| **state == wanted)
            .map(|(login, _)| (*login).clone())
            .collect()
    };
    (with("APPROVED"), with("CHANGES_REQUESTED"))
}

/// The phase of a pull request's facts, the first that holds:
///
/// 1. merged;
/// 2. closed;
/// 3. a draft;
/// 4. awaiting approval: a review is requested from a person (a requested reviewer that is no
///    bot) or from any team;
/// 5. changes requested, by anyone in `changes_requested_by`;
/// 6. approved, by anyone in `approved_by`;
/// 7. otherwise ready.
pub fn phase(facts: &PullFacts) -> PullPhase {
    match facts.state {
        PullState::Merged => return PullPhase::Merged,
        PullState::Closed => return PullPhase::Closed,
        PullState::Open => {}
    }
    if facts.draft {
        PullPhase::Draft
    } else if facts
        .requested_reviewers
        .iter()
        .any(|reviewer| !reviewer.bot)
        || !facts.requested_teams.is_empty()
    {
        PullPhase::AwaitingApproval
    } else if !facts.changes_requested_by.is_empty() {
        PullPhase::ChangesRequested
    } else if !facts.approved_by.is_empty() {
        PullPhase::Approved
    } else {
        PullPhase::Ready
    }
}

/// The fields of a pull row that the rules decide. The store's bookkeeping (since when the
/// phase holds, when it was first seen ready, when it was reconciled, and its version) is not
/// here: the store and `reconcile_pull` keep it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRow {
    pub key: PullKey,
    pub facts: PullFacts,
    /// The item the head branch names ([`item_of_branch`]), whether or not it has a row.
    pub head_item: Option<IssueNumber>,
    /// The full node row the pull request is linked to: the row of `head_item` in the project's
    /// tracker repository, while that row is full; `None` otherwise.
    pub item: Option<ItemKey>,
    /// [`phase`] over the facts.
    pub phase: PullPhase,
}

impl PullRow {
    /// The row of `key` with `facts`, its head item and its phase, linked to `item`.
    pub fn new(key: PullKey, facts: PullFacts, item: Option<ItemKey>) -> Self {
        let head_item = item_of_branch(&facts.head_branch).map(IssueNumber);
        let phase = phase(&facts);
        Self {
            key,
            facts,
            head_item,
            item,
            phase,
        }
    }

    /// Whether the pull request is open and not a draft.
    pub fn is_ready(&self) -> bool {
        self.facts.state == PullState::Open && !self.facts.draft
    }
}

/// What to write to a pull row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRowWrite {
    /// Nothing; the store stamps only `reconciled_at`.
    Unchanged,
    /// A new row.
    Insert(PullRow),
    /// The row, replaced whole.
    Update(PullRow),
}

/// What [`pull_diff`] gives for one pull row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullChange {
    pub row: PullRowWrite,
    /// Whether `phase_since` is stamped now: on a new row, and when the phase changed.
    pub phase_since: bool,
    /// Whether `ready_at` is stamped now: when the stored row has none and the pull request is
    /// open and not a draft.
    pub ready_at: bool,
}

/// Compares `stored`, the row the store holds (or `None`), whose `ready_at` is set when
/// `ready_seen`, with `row`, the row a fresh read makes, and gives the write and its stamps.
///
/// A row equal to the stored one whose `ready_at` needs no stamp is `Unchanged`. `ready_at` is
/// stamped once, at the first write that sees the pull request open and not a draft, and never
/// moved after.
pub fn pull_diff(stored: Option<&PullRow>, ready_seen: bool, row: PullRow) -> PullChange {
    let ready_at = !ready_seen && row.is_ready();
    match stored {
        None => PullChange {
            row: PullRowWrite::Insert(row),
            phase_since: true,
            ready_at,
        },
        Some(stored) if *stored == row && !ready_at => PullChange {
            row: PullRowWrite::Unchanged,
            phase_since: false,
            ready_at: false,
        },
        Some(stored) => PullChange {
            phase_since: stored.phase != row.phase,
            row: PullRowWrite::Update(row),
            ready_at,
        },
    }
}

/// The coalesce key of the `reconcile_pull` job of `key`:
/// `reconcile_pull:<project>:<repository>#<number>`.
pub fn reconcile_pull_key(key: &PullKey) -> String {
    format!(
        "reconcile_pull:{}:{}#{}",
        key.project().0,
        key.repository(),
        key.number().0
    )
}

/// The payload of the `reconcile_pull` job of `key`: its repository, beside the project and the
/// number its scope holds (the pull request number, in the scope's `issue`).
pub fn reconcile_pull_payload(key: &PullKey) -> serde_json::Map<String, serde_json::Value> {
    let mut payload = serde_json::Map::new();
    payload.insert(REPOSITORY.to_owned(), key.repository().into());
    payload
}

/// The key a `reconcile_pull` job of `project` and pull request `number` serves, with the
/// repository its `payload` names, or `None` when the payload names none.
pub fn reconcile_pull_target(
    project: &ProjectId,
    number: &IssueNumber,
    payload: &serde_json::Value,
) -> Option<PullKey> {
    let repository = payload.get(REPOSITORY)?.as_str()?;
    Some(PullKey::new(
        project.clone(),
        repository,
        PrNumber(number.0),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::RevId;
    use crate::vcs::BranchName;

    fn login(name: &str) -> Login {
        Login(name.to_owned())
    }

    fn key() -> PullKey {
        PullKey::new(ProjectId("p".to_owned()), "O/R", PrNumber(7))
    }

    /// Open, not a draft, on `feat/12-x`, with no review or request.
    fn facts() -> PullFacts {
        PullFacts {
            title: "A pull".to_owned(),
            head_branch: "feat/12-x".to_owned(),
            head_sha: "abc".to_owned(),
            state: PullState::Open,
            draft: false,
            requested_reviewers: Vec::new(),
            requested_teams: Vec::new(),
            approved_by: Vec::new(),
            changes_requested_by: Vec::new(),
            created_at: None,
            updated_at: None,
            merged_at: None,
            closed_at: None,
        }
    }

    fn person(name: &str) -> RequestedReviewer {
        RequestedReviewer {
            login: login(name),
            bot: false,
        }
    }

    fn review(author: &str, state: &str, bot: bool) -> Review {
        Review {
            id: 1,
            author: login(author),
            state: state.to_owned(),
            submitted_at: None,
            commit: None,
            url: String::new(),
            author_is_bot: bot,
            body: String::new(),
        }
    }

    #[test]
    fn branches_name_their_items() {
        assert_eq!(item_of_branch("mintswarm/12-x"), Some(12));
        assert_eq!(item_of_branch("feat/12-x"), Some(12));
        assert_eq!(item_of_branch("desing/frontend"), None);
        assert_eq!(item_of_branch("mintswarm/924-board"), Some(924));
        assert_eq!(item_of_branch("feat/12-runner-stream-client"), Some(12));
        assert_eq!(item_of_branch("fix/3-"), Some(3));
        for branch in [
            "master",
            "feat/x-12",
            "feat/12",
            "Feat/12-x",
            "feat1/12-x",
            "/12-x",
            "feat/-x",
            "feat/0-x",
            "feat/12a-x",
            "mintswarm-glossary/12-x",
        ] {
            assert_eq!(item_of_branch(branch), None, "{branch}");
        }
    }

    #[test]
    fn phase_first_match_wins() {
        let with = |change: &dyn Fn(&mut PullFacts)| {
            let mut facts = facts();
            change(&mut facts);
            facts
        };
        let cases: Vec<(&str, PullFacts, PullPhase)> = vec![
            (
                "merged",
                with(&|f| f.state = PullState::Merged),
                PullPhase::Merged,
            ),
            (
                "closed",
                with(&|f| f.state = PullState::Closed),
                PullPhase::Closed,
            ),
            ("draft", with(&|f| f.draft = true), PullPhase::Draft),
            (
                "a person requested",
                with(&|f| f.requested_reviewers = vec![person("alice")]),
                PullPhase::AwaitingApproval,
            ),
            (
                "a team requested",
                with(&|f| f.requested_teams = vec!["core".to_owned()]),
                PullPhase::AwaitingApproval,
            ),
            (
                "changes requested",
                with(&|f| f.changes_requested_by = vec![login("alice")]),
                PullPhase::ChangesRequested,
            ),
            (
                "approved",
                with(&|f| f.approved_by = vec![login("bob")]),
                PullPhase::Approved,
            ),
            ("ready", facts(), PullPhase::Ready),
            (
                "merged and a draft",
                with(&|f| {
                    f.state = PullState::Merged;
                    f.draft = true;
                }),
                PullPhase::Merged,
            ),
            (
                "closed with approvals",
                with(&|f| {
                    f.state = PullState::Closed;
                    f.approved_by = vec![login("bob")];
                }),
                PullPhase::Closed,
            ),
            (
                "a draft with a person requested",
                with(&|f| {
                    f.draft = true;
                    f.requested_reviewers = vec![person("alice")];
                }),
                PullPhase::Draft,
            ),
            (
                "a request with changes requested and approvals",
                with(&|f| {
                    f.requested_teams = vec!["core".to_owned()];
                    f.changes_requested_by = vec![login("alice")];
                    f.approved_by = vec![login("bob")];
                }),
                PullPhase::AwaitingApproval,
            ),
            (
                "changes requested with approvals",
                with(&|f| {
                    f.changes_requested_by = vec![login("alice")];
                    f.approved_by = vec![login("bob")];
                }),
                PullPhase::ChangesRequested,
            ),
            (
                "only a bot requested",
                with(&|f| {
                    f.requested_reviewers = vec![RequestedReviewer {
                        login: login("bee[bot]"),
                        bot: true,
                    }];
                }),
                PullPhase::Ready,
            ),
        ];
        for phase_name in PullPhase::ALL {
            assert!(
                cases.iter().any(|(_, _, phase)| phase == phase_name),
                "no case gives {phase_name}"
            );
        }
        for (what, facts, expected) in cases {
            assert_eq!(phase(&facts), expected, "{what}");
        }
    }

    #[test]
    fn latest_decisive_review_counts_and_bots_do_not() {
        let reviews = [
            review("alice", "APPROVED", false),
            review("alice", "CHANGES_REQUESTED", false),
            review("bob", "CHANGES_REQUESTED", false),
            review("bob", "DISMISSED", false),
            review("carol", "APPROVED", false),
            review("carol", "COMMENTED", false),
            review("dave", "PENDING", false),
            review("bee[bot]", "APPROVED", true),
            review("erin", "CHANGES_REQUESTED", false),
            review("erin", "APPROVED", false),
            // A change request dismissed after an approval withdraws the decision: the earlier
            // approval does not come back.
            review("frank", "APPROVED", false),
            review("frank", "DISMISSED", false),
        ];
        let (approved, changes) = review_decisions(&reviews);
        assert_eq!(approved, vec![login("carol"), login("erin")]);
        assert_eq!(changes, vec![login("alice")]);
        let frank = login("frank");
        assert!(
            !approved.contains(&frank) && !changes.contains(&frank),
            "a dismissed change request after an approval leaves no decision"
        );
    }

    fn detail() -> PullDetail {
        PullDetail {
            number: PrNumber(7),
            url: String::new(),
            title: "A pull".to_owned(),
            state: "open".to_owned(),
            draft: false,
            base: BranchName("master".to_owned()),
            branch: BranchName("feat/12-x".to_owned()),
            head: RevId("abc".to_owned()),
            head_repo: None,
            labels: Vec::new(),
            mergeable: None,
            mergeable_state: None,
            merged: false,
            merge_commit: None,
            changed_files: 0,
            author: None,
            body: String::new(),
            created_at: "2027-01-15T08:00:00Z".to_owned(),
            merged_at: None,
            merged_by: None,
            updated_at: Some("2027-01-16T08:00:00Z".to_owned()),
            closed_at: None,
        }
    }

    #[test]
    fn facts_come_from_the_reads() {
        let requested = RequestedReviewers {
            users: vec![login("zed"), login("bee[bot]"), login("zed")],
            teams: vec!["core".to_owned(), "core".to_owned()],
            bots: vec![login("bee[bot]")],
        };
        let facts = PullFacts::from_reads(&detail(), &[], &requested).expect("well formed");
        assert_eq!(facts.state, PullState::Open);
        assert_eq!(
            facts.requested_reviewers,
            vec![
                RequestedReviewer {
                    login: login("bee[bot]"),
                    bot: true,
                },
                person("zed"),
            ]
        );
        assert_eq!(facts.requested_teams, vec!["core".to_owned()]);
        assert_eq!(
            facts.updated_at,
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_086_400))
        );
        let merged = PullDetail {
            merged: true,
            state: "closed".to_owned(),
            ..detail()
        };
        let facts = PullFacts::from_reads(&merged, &[], &RequestedReviewers::default());
        assert_eq!(facts.map(|facts| facts.state), Some(PullState::Merged));
        let no_created = PullDetail {
            created_at: String::new(),
            ..detail()
        };
        let facts = PullFacts::from_reads(&no_created, &[], &RequestedReviewers::default());
        assert_eq!(facts.and_then(|facts| facts.created_at), None);
        for bad in [
            PullDetail {
                state: "locked".to_owned(),
                ..detail()
            },
            PullDetail {
                updated_at: Some("yesterday".to_owned()),
                ..detail()
            },
            PullDetail {
                created_at: "2027-01-15".to_owned(),
                ..detail()
            },
        ] {
            assert_eq!(
                PullFacts::from_reads(&bad, &[], &RequestedReviewers::default()),
                None
            );
        }
    }

    #[test]
    fn rows_name_their_head_item_and_phase() {
        let row = PullRow::new(key(), facts(), None);
        assert_eq!(row.key.repository(), "o/r");
        assert_eq!(row.head_item, Some(IssueNumber(12)));
        assert_eq!(row.phase, PullPhase::Ready);
        let other = PullRow::new(
            key(),
            PullFacts {
                head_branch: "desing/frontend".to_owned(),
                ..facts()
            },
            None,
        );
        assert_eq!(other.head_item, None);
    }

    #[test]
    fn pull_diff_stamps_phase_since_and_ready_at() {
        let draft = PullRow::new(
            key(),
            PullFacts {
                draft: true,
                ..facts()
            },
            None,
        );
        let first = pull_diff(None, false, draft.clone());
        assert_eq!(first.row, PullRowWrite::Insert(draft.clone()));
        assert!(first.phase_since && !first.ready_at, "a draft is not ready");

        let ready = PullRow::new(key(), facts(), None);
        let marked = pull_diff(Some(&draft), false, ready.clone());
        assert_eq!(marked.row, PullRowWrite::Update(ready.clone()));
        assert!(marked.phase_since && marked.ready_at, "marked ready");

        let same = pull_diff(Some(&ready), true, ready.clone());
        assert_eq!(same.row, PullRowWrite::Unchanged);
        assert!(!same.phase_since && !same.ready_at);

        let retitled = PullRow::new(
            key(),
            PullFacts {
                title: "Retitled".to_owned(),
                ..facts()
            },
            None,
        );
        let title = pull_diff(Some(&ready), true, retitled.clone());
        assert_eq!(title.row, PullRowWrite::Update(retitled));
        assert!(!title.phase_since && !title.ready_at, "a title keeps both");

        let approved = PullRow::new(
            key(),
            PullFacts {
                approved_by: vec![login("bob")],
                ..facts()
            },
            None,
        );
        let approval = pull_diff(Some(&ready), true, approved.clone());
        assert!(approval.phase_since && !approval.ready_at, "ready_at stays");

        let back = pull_diff(Some(&approved), true, draft.clone());
        assert!(back.phase_since && !back.ready_at, "a draft again keeps it");

        let first_ready = pull_diff(None, false, ready.clone());
        assert!(first_ready.phase_since && first_ready.ready_at);

        let unstamped = pull_diff(Some(&ready), false, ready.clone());
        assert_eq!(unstamped.row, PullRowWrite::Update(ready));
        assert!(!unstamped.phase_since && unstamped.ready_at);
    }

    #[test]
    fn reconcile_pull_jobs_name_their_pull() {
        let key = key();
        assert_eq!(reconcile_pull_key(&key), "reconcile_pull:p:o/r#7");
        let payload = serde_json::Value::Object(reconcile_pull_payload(&key));
        assert_eq!(
            reconcile_pull_target(key.project(), &IssueNumber(7), &payload),
            Some(key.clone())
        );
        assert_eq!(
            reconcile_pull_target(key.project(), &IssueNumber(7), &serde_json::json!({})),
            None
        );
    }
}
