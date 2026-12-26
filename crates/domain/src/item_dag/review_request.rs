//! The review request rule: which review request jobs a pull request opens and how its open ones
//! end, from what `reconcile_pull` read (design §5.4 of #926).
//!
//! A review request job mirrors GitHub's request for one person's or one team's review of a pull
//! request. A person is named by their login in ASCII lower case, and a team by
//! `<owner>/<slug>`, the repository's owner and the team's slug in lower case, so a login and a
//! team with the same text never share a name ([`Reviewer`]). The job's coalesce key is
//! `review_request:<repository>#<number>:<reviewer>` ([`review_request_key`]).
//!
//! The job's record keeps, as its subject, the reviewer and the ids of the reviews known when it
//! opened ([`ReviewRequestSubject`]): a person's own reviews, or every review of the pull request
//! for a team. Once the host no longer lists the request, the last review in host order that is
//! not among those ids, submitted, approving, requesting changes or commenting, and written by
//! the person or a member of the team who is not a bot, ends the job as observed with its
//! [`Verdict`]. Without one, the job is withdrawn.
//!
//! A pull request that is closed, merged, a draft or no longer found opens nothing and withdraws
//! every open job. [`review_request_diff`] applies the rule; [`teams_to_read`] names the teams
//! whose members it needs. A team job that would end but whose members were not read stays
//! open, and the diff names its team as unread, so the rest is written all the same.
//!
//! Everything here is pure: the caller reads the tracker and the store, and writes what
//! [`review_request_diff`] gives.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::item_dag::pull::{PullFacts, PullKey, PullState};
use crate::tracker::{Login, Review};

/// The reason of a job whose request the host no longer lists and that no new review ends.
pub const REMOVED: &str = "the review request was removed";
/// The reason of the jobs of a closed pull request.
pub const CLOSED: &str = "the pull request was closed";
/// The reason of the jobs of a merged pull request.
pub const MERGED: &str = "the pull request was merged";
/// The reason of the jobs of a pull request that is a draft.
pub const DRAFT: &str = "the pull request is a draft";
/// The reason of the jobs of a pull request the tracker no longer finds.
pub const GONE: &str = "the tracker no longer finds the pull request";

/// Who a review is requested from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reviewer {
    /// A person, by their login in ASCII lower case.
    Person(String),
    /// A team, as `<owner>/<slug>` in ASCII lower case.
    Team(String),
}

impl Reviewer {
    /// The person `login`, in any case.
    pub fn person(login: &str) -> Self {
        Self::Person(login.to_ascii_lowercase())
    }

    /// The team `slug` of `owner`, each in any case.
    pub fn team(owner: &str, slug: &str) -> Self {
        Self::Team(format!("{owner}/{slug}").to_ascii_lowercase())
    }

    /// The reviewer's name: the login, or `<owner>/<slug>` for a team.
    pub fn name(&self) -> &str {
        match self {
            Self::Person(name) | Self::Team(name) => name,
        }
    }

    /// The reviewer [`Reviewer::name`] gives `name`: a team when it holds a slash, a person
    /// otherwise; `None` for a blank name or a team without its owner or slug.
    pub fn parse(name: &str) -> Option<Self> {
        if name.trim().is_empty() {
            return None;
        }
        match name.split_once('/') {
            None => Some(Self::person(name)),
            Some((owner, slug)) if !owner.is_empty() && !slug.is_empty() && !slug.contains('/') => {
                Some(Self::team(owner, slug))
            }
            Some(_) => None,
        }
    }

    /// A team's slug; `None` for a person.
    pub fn slug(&self) -> Option<&str> {
        match self {
            Self::Person(_) => None,
            Self::Team(name) => name.split_once('/').map(|(_, slug)| slug),
        }
    }
}

/// The coalesce key of `reviewer`'s review request job on the pull request `pull`:
/// `review_request:<repository>#<number>:<reviewer>`, the repository in lower case.
pub fn review_request_key(pull: &PullKey, reviewer: &Reviewer) -> String {
    format!(
        "review_request:{}#{}:{}",
        pull.repository(),
        pull.number().0,
        reviewer.name()
    )
}

/// The subject of a review request's record: the reviewer, and the ids of the reviews known when
/// the job opened, which never give its verdict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRequestSubject {
    pub reviewer: Reviewer,
    pub known_reviews: Vec<u64>,
}

impl ReviewRequestSubject {
    /// The subject as a record keeps it: `{"reviewer": <name>, "known_reviews": [ids]}`.
    pub fn to_json(&self) -> Value {
        json!({
            "reviewer": self.reviewer.name(),
            "known_reviews": self.known_reviews,
        })
    }

    /// The subject [`ReviewRequestSubject::to_json`] gives `value`; `None` for anything else.
    pub fn from_json(value: &Value) -> Option<Self> {
        let reviewer = Reviewer::parse(value.get("reviewer")?.as_str()?)?;
        let known_reviews = value
            .get("known_reviews")?
            .as_array()?
            .iter()
            .map(Value::as_u64)
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            reviewer,
            known_reviews,
        })
    }
}

/// An open review request job `job`, with the subject of its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRequest<J> {
    pub job: J,
    pub subject: ReviewRequestSubject,
}

/// What the review that ends a request says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
}

impl Verdict {
    /// The verdict of a review in the host's `state`: `APPROVED`, `CHANGES_REQUESTED` or
    /// `COMMENTED`; `None` for any other, such as `DISMISSED` or `PENDING`.
    pub fn of_state(state: &str) -> Option<Self> {
        match state {
            "APPROVED" => Some(Self::Approved),
            "CHANGES_REQUESTED" => Some(Self::ChangesRequested),
            "COMMENTED" => Some(Self::Commented),
            _ => None,
        }
    }

    /// The outcome name the record's ending keeps: `approved`, `changes_requested` or
    /// `commented`.
    pub fn outcome(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Commented => "commented",
        }
    }
}

/// How an open review request job ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestEnding {
    /// A review not known at opening gives the verdict.
    Observed { verdict: Verdict, review: Review },
    /// Nothing gives a verdict, for `reason`.
    Withdrawn { reason: &'static str },
}

/// A review request job to open: its coalesce key and the subject of its record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewRequest {
    pub key: String,
    pub subject: ReviewRequestSubject,
}

/// What [`review_request_diff`] gives: the jobs to open, in the order the host lists their
/// reviewers, people first, the open jobs to end, in the order given, and the teams whose jobs
/// would end but stay open, since their members were not given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewRequestDiff<J> {
    pub open: Vec<NewRequest>,
    pub endings: Vec<(J, RequestEnding)>,
    pub unread: Vec<Reviewer>,
}

/// The repository's owner, from its `owner/name`.
fn owner(pull: &PullKey) -> &str {
    pull.repository()
        .split_once('/')
        .map_or(pull.repository(), |(owner, _)| owner)
}

/// The reviewers `facts` requests, people that are not bots first, then teams, each once.
fn requested(pull: &PullKey, facts: &PullFacts) -> Vec<Reviewer> {
    let mut seen = BTreeSet::new();
    let people = facts
        .requested_reviewers
        .iter()
        .filter(|reviewer| !reviewer.bot)
        .map(|reviewer| Reviewer::person(&reviewer.login.0));
    let teams = facts
        .requested_teams
        .iter()
        .map(|slug| Reviewer::team(owner(pull), slug));
    people
        .chain(teams)
        .filter(|reviewer| seen.insert(reviewer.clone()))
        .collect()
}

/// The reason every open job ends without a verdict when `facts` (`None` for a pull request the
/// tracker no longer finds) is not open for review; `None` when it is.
fn closed_reason(facts: Option<&PullFacts>) -> Option<&'static str> {
    match facts {
        None => Some(GONE),
        Some(facts) => match facts.state {
            PullState::Merged => Some(MERGED),
            PullState::Closed => Some(CLOSED),
            PullState::Open if facts.draft => Some(DRAFT),
            PullState::Open => None,
        },
    }
}

/// The teams of the jobs among `open` that end, whose members [`review_request_diff`] needs:
/// those whose request `facts` no longer lists, on a pull request open for review. None for a
/// pull request that is not, or that the tracker no longer finds (`None`).
pub fn teams_to_read<J>(
    pull: &PullKey,
    facts: Option<&PullFacts>,
    open: &[OpenRequest<J>],
) -> Vec<Reviewer> {
    let (Some(facts), None) = (facts, closed_reason(facts)) else {
        return Vec::new();
    };
    let requested = requested(pull, facts);
    let mut teams = Vec::new();
    for request in open {
        let reviewer = &request.subject.reviewer;
        if matches!(reviewer, Reviewer::Team(_))
            && !requested.contains(reviewer)
            && !teams.contains(reviewer)
        {
            teams.push(reviewer.clone());
        }
    }
    teams
}

/// Whether `review` was written by `reviewer`: the person, or a member of the team among
/// `members`, compared ignoring ASCII case, and never by a bot.
fn written_by(review: &Review, reviewer: &Reviewer, members: &[Login]) -> bool {
    if review.author_is_bot {
        return false;
    }
    match reviewer {
        Reviewer::Person(login) => review.author.0.eq_ignore_ascii_case(login),
        Reviewer::Team(_) => members
            .iter()
            .any(|member| member.0.eq_ignore_ascii_case(&review.author.0)),
    }
}

/// How the open job of `subject`, whose request the host no longer lists, ends, given the pull
/// request's `reviews` in host order and the team's `members`.
fn ending(subject: &ReviewRequestSubject, reviews: &[Review], members: &[Login]) -> RequestEnding {
    reviews
        .iter()
        .rev()
        .filter(|review| !subject.known_reviews.contains(&review.id))
        .filter(|review| review.submitted_at.is_some())
        .filter(|review| written_by(review, &subject.reviewer, members))
        .filter_map(|review| Verdict::of_state(&review.state).map(|verdict| (verdict, review)))
        .next()
        .map_or(
            RequestEnding::Withdrawn { reason: REMOVED },
            |(verdict, review)| RequestEnding::Observed {
                verdict,
                review: review.clone(),
            },
        )
}

/// The review request jobs the pull request `pull` opens and the endings of its `open` ones, from
/// its `facts` (`None` when the tracker no longer finds it), its `reviews` in host order and the
/// `members` of the teams [`teams_to_read`] named, by [`Reviewer::name`].
///
/// On a pull request open for review, each requested person who is not a bot, and each
/// requested team, without an open job gets one, whose subject knows the person's own reviews,
/// or every review for a team. Each open job whose reviewer is no longer requested ends as the
/// module documentation says. A pull request that is closed, merged, a draft or gone opens
/// nothing and withdraws every open job. A team job that would end without its members given
/// stays open, and its team is listed in [`ReviewRequestDiff::unread`].
pub fn review_request_diff<J>(
    pull: &PullKey,
    facts: Option<&PullFacts>,
    reviews: &[Review],
    open: Vec<OpenRequest<J>>,
    members: &BTreeMap<String, Vec<Login>>,
) -> ReviewRequestDiff<J> {
    let (Some(facts), None) = (facts, closed_reason(facts)) else {
        let reason = closed_reason(facts).unwrap_or(GONE);
        return ReviewRequestDiff {
            open: Vec::new(),
            endings: open
                .into_iter()
                .map(|request| (request.job, RequestEnding::Withdrawn { reason }))
                .collect(),
            unread: Vec::new(),
        };
    };
    let requested = requested(pull, facts);
    let opened: BTreeSet<Reviewer> = open
        .iter()
        .map(|request| request.subject.reviewer.clone())
        .collect();
    let new = requested
        .iter()
        .filter(|reviewer| !opened.contains(*reviewer))
        .map(|reviewer| NewRequest {
            key: review_request_key(pull, reviewer),
            subject: ReviewRequestSubject {
                reviewer: reviewer.clone(),
                known_reviews: reviews
                    .iter()
                    .filter(|review| match reviewer {
                        Reviewer::Person(login) => review.author.0.eq_ignore_ascii_case(login),
                        Reviewer::Team(_) => true,
                    })
                    .map(|review| review.id)
                    .collect(),
            },
        })
        .collect();
    let mut endings = Vec::new();
    let mut unread = Vec::new();
    for request in open {
        let reviewer = &request.subject.reviewer;
        if requested.contains(reviewer) {
            continue;
        }
        let members = match reviewer {
            Reviewer::Person(_) => &[][..],
            Reviewer::Team(name) => match members.get(name) {
                Some(members) => members.as_slice(),
                None => {
                    if !unread.contains(reviewer) {
                        unread.push(reviewer.clone());
                    }
                    continue;
                }
            },
        };
        let ending = ending(&request.subject, reviews, members);
        endings.push((request.job, ending));
    }
    ReviewRequestDiff {
        open: new,
        endings,
        unread,
    }
}
