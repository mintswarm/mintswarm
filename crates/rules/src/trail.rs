//! The GitHub trail's facts: what the fact backfill's GitHub pass writes for an issue, a pull
//! request and a revert, `reconstructed` from `github`, with the ids the live writers derive.
//! The caller reads the trail, resolves each item and gives the item's journal facts; this module
//! reads each comment by its record form ([`forms`]) and builds the facts.
//!
//! - **Decisions** go through [`decision_facts::decision_with`] over the item's facts at or before
//!   the decision's time, with the trail's scores built before them, so the run, the `human` wait
//!   and the `confidence_fact` follow the live rule:
//!   - a command is a decision of its latest preceding approval package's kind, with that
//!     package's URL as the request URL, at the command's URL and time, by its author as a `human`
//!     actor; a command with no preceding package is skipped with a reason, and a pull request
//!     approval package is never such a package;
//!   - a record's own decision (an approval record, a maintainer decision, a Q&A record or a
//!     session answer) is a decision of its kind at the record's URL and time, the latest
//!     preceding package of its kind giving the request URL; one that answers a command comment
//!     of the issue adds nothing, and one whose actor the record does not show has no actor id and
//!     the gap [`decision_facts::ACTOR_UNKNOWN`];
//!   - a merged pull request from a factory branch has one `landing_approval`, from its latest
//!     `APPROVED` review by `submitted_at` as the keeper merge takes it, at that review's URL and
//!     time, for the stages [`LANDING_STAGES`], by the reviewer as a `human` actor, or by the
//!     keeper as a `delegated` one, as `judged-land.sh` records it. No other approving review
//!     gives a decision.
//! - **Interventions** go on the root: a steer is `steer`, with `steer_kind` `issue_comment` or
//!   `pr_comment` and its `steer_via`, and a person's `COMMENTED` or `CHANGES_REQUESTED` review is
//!   `human_review`, each at its URL and time, by its author as a `human` actor, or with no id
//!   for a relayed steer.
//! - **Scores** are `confidence_scored` on the item's judge-stage run that ended last at or
//!   before the record's time: `assess` for the plan judge, `assess-decomposition` for the
//!   decomposition judge and `landing` for the landing judge. A shadow record's threshold is its
//!   own `min_confidence`; a plan package's is [`Context::plan_threshold`] and a pull request
//!   package's [`Context::landing_threshold`], with the gap [`THRESHOLD_FROM_CONFIG`]. A design or
//!   decomposition package's score, and a score with no such run or threshold, are skipped with a
//!   reason.
//! - **Links**: a sub-issue event gives `link_changed` of kind `sub_issue` on the parent and a
//!   blocked-by event one of kind `blocked_by` on the blocked issue, op `added` or `removed`, at
//!   the event's time.
//! - **Pull requests** from a factory branch ([`branch::factory_issue`]) give `pr_opened` at their
//!   `created_at` and, when merged, `pr_merged` at their `merged_at`, each `authored_by`
//!   `factory`; [`reverted`] gives `pr_reverted` on the reverted pull request's item.
//! - **Regression links**: every `Regression of #N` line of an issue's body, of a trusted author's
//!   comment or of a steer-marked bot comment gives `regression_linked` of item N of the same
//!   repository, at the body's or comment's time.
//!
//! [`Seen`] is the write rule that makes a rerun write nothing: a fact whose id is already held
//! is skipped; a decision or intervention is skipped when the item's facts hold one of its kind
//! with its URL; a `link_changed` is skipped when the latest one of the item with its link kind
//! and target has the same op. A span is skipped when its span id is held, and the `human` wait
//! that follows a skipped decision is skipped with it ([`Seen::admit_all`]).

pub mod forms;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use mintswarm_domain::facts::catalogue::{
    Actor, ActorKind, DecisionKind, DecisionVerdict, DecisionWhere, InterventionKind, Judge,
    LinkKind, LinkOp, Linked, Pr, PrAuthor, Provenance, ProvenanceKind, ProvenanceSource, Stage,
    SteerKind, SteerVia,
};
use mintswarm_domain::facts::ids::{FactId, ItemKey, SpanId, SpanKind};
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanRef, kinds};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{Comment, Login, PullDetail, Review};
use mintswarm_domain::trail::{LinkEvent, LinkEventKind};

use crate::branch;
use crate::command::PackageKind;
use crate::decision_facts::{self, DecisionInput, DecisionOrigin};
use forms::{Reading, RecordDecision, Score, classify, decision_kind, is_one_of};

/// The gap of a score whose threshold was read from the config, not from the record.
pub const THRESHOLD_FROM_CONFIG: &str = "threshold_from_config";

/// The stages whose latest started run a landing decision without its request goes on, as the
/// keeper merge's.
pub const LANDING_STAGES: &[Stage] = &[Stage::Landing, Stage::Review, Stage::Address];

/// The stages whose latest started run a question round's answer without its request goes on.
pub const QUESTION_STAGES: &[Stage] =
    &[Stage::Analyse, Stage::Design, Stage::Decompose, Stage::Plan];

/// What every trail fact needs besides the trail: who counts, and the config's thresholds.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    /// The trusted authors, `tracker.ingest.trusted.authors`.
    pub trusted: &'a [Login],
    /// mintswarm's bot logins, the keeper's among them.
    pub bots: &'a [Login],
    /// The keeper's login, whose approving review is a `delegated` decision.
    pub keeper: Option<&'a Login>,
    /// `pipeline.plan.approval.min_confidence`, out of 100, for a plan package's score.
    pub plan_threshold: Option<u32>,
    /// `pipeline.landing.min_confidence`, out of 100, for a pull request package's score.
    pub landing_threshold: Option<u32>,
}

/// An issue's trail.
#[derive(Clone, Copy, Debug)]
pub struct IssueTrail<'a> {
    /// The issue's item.
    pub item: &'a Item,
    /// Its body.
    pub body: &'a str,
    /// When it was created, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub created_at: &'a str,
    /// Its comments, in the order GitHub lists them.
    pub comments: &'a [Comment],
    /// Its link events, in timeline order.
    pub links: &'a [LinkEvent],
}

/// A factory pull request's trail, on the item its branch names.
#[derive(Clone, Copy, Debug)]
pub struct PullTrail<'a> {
    /// The item of the issue its branch names.
    pub item: &'a Item,
    /// The pull request.
    pub pull: &'a PullDetail,
    /// Its reviews.
    pub reviews: &'a [Review],
    /// Its comments, in the order GitHub lists them.
    pub comments: &'a [Comment],
}

/// What a trail gave: its facts, and each thing skipped with the URL and the reason.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Built {
    /// The facts, each `reconstructed` from `github`.
    pub facts: Vec<Fact>,
    /// `(url, reason)` of each record that gives no fact.
    pub skipped: Vec<(String, String)>,
}

impl Built {
    fn skip(&mut self, url: &str, reason: impl Into<String>) {
        self.skipped.push((url.to_owned(), reason.into()));
    }
}

/// The provenance of every trail fact: `reconstructed` from `github`, with `gaps`.
pub fn provenance(gaps: Vec<String>) -> Provenance {
    Provenance {
        kind: ProvenanceKind::Reconstructed,
        source: ProvenanceSource::Github,
        gaps: (!gaps.is_empty()).then_some(gaps),
    }
}

/// A GitHub time, `YYYY-MM-DDTHH:MM:SSZ`, in Unix nanoseconds.
pub fn nanos(text: &str) -> Option<u64> {
    parse_utc_seconds(text).map(|seconds| seconds.saturating_mul(1_000_000_000))
}

/// The key of issue `number` in the same repository as `item`.
fn sibling(item: &Item, number: u64) -> Option<ItemKey> {
    let key = item.key();
    ItemKey::new(key.host(), key.owner(), key.repository(), number).ok()
}

/// The stages a decision of `kind` without its request attaches to, as its live writer's.
pub fn stages(kind: DecisionKind) -> &'static [Stage] {
    match kind {
        DecisionKind::PlanApproval => &[Stage::Plan],
        DecisionKind::DesignApproval => &[Stage::Design],
        DecisionKind::DecompositionApproval => &[Stage::Decompose],
        DecisionKind::LandingApproval => LANDING_STAGES,
        DecisionKind::QuestionRound | DecisionKind::RoundCap => QUESTION_STAGES,
    }
}

/// The stage a judge's run is.
fn judge_stage(judge: Judge) -> Stage {
    match judge {
        Judge::Plan => Stage::Assess,
        Judge::Decomposition => Stage::AssessDecomposition,
        Judge::Landing => Stage::Landing,
    }
}

/// The `confidence_scored` of `score` by `judge` at `time`, on the item's judge-stage run that
/// ended last at or before `time`; the reason when there is none.
fn scored(
    item: &Item,
    facts: &[Fact],
    judge: Judge,
    score: &Score,
    threshold: u32,
    gaps: Vec<String>,
    time: u64,
) -> Result<Fact, String> {
    let stage = judge_stage(judge);
    let run = facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::StageRun(span)
                if span.attributes.run.stage == stage
                    && span.end <= time
                    && span.item.key() == item.key() =>
            {
                Some(span)
            }
            _ => None,
        })
        .max_by_key(|span| span.end)
        .ok_or_else(|| "no judge run ended before the score".to_owned())?;
    Ok(Fact::ConfidenceScored(LogFact {
        item: item.clone(),
        time: run.end,
        concerns: Some(SpanRef {
            span: SpanKind::StageRun,
            local: run.concerns.local.clone(),
        }),
        attributes: kinds::ConfidenceScored {
            provenance: provenance(gaps),
            judge,
            value: f64::from(score.value) / 100.0,
            band: score.band,
            threshold: f64::from(threshold) / 100.0,
            hard_triggers: (!score.hard_triggers.is_empty()).then(|| score.hard_triggers.clone()),
        },
    }))
}

/// One classified comment, with its time.
struct Classified<'a> {
    comment: &'a Comment,
    reading: Reading,
    time: Option<u64>,
}

/// The facts of the comments of an issue or a pull request on `item`, `steer_kind` saying which.
fn comment_facts(
    context: &Context<'_>,
    item: &Item,
    comments: &[Comment],
    facts: &[Fact],
    steer_kind: SteerKind,
    built: &mut Built,
) {
    let classified: Vec<Classified<'_>> = comments
        .iter()
        .map(|comment| Classified {
            comment,
            reading: classify(comment, context.trusted, context.bots),
            time: nanos(&comment.created_at),
        })
        .collect();
    let commands: BTreeSet<u64> = classified
        .iter()
        .filter(|one| matches!(one.reading, Reading::Command { .. }))
        .map(|one| one.comment.id)
        .collect();

    // The scores first, so the decisions after them can name them.
    let mut scores = Vec::new();
    for one in &classified {
        let url = one.comment.url.as_str();
        let (judge, score, threshold, gaps) = match &one.reading {
            Reading::Package {
                kind,
                score: Some(score),
                ..
            } => match kind {
                PackageKind::Plan => (
                    Judge::Plan,
                    score,
                    context.plan_threshold,
                    vec![THRESHOLD_FROM_CONFIG.to_owned()],
                ),
                PackageKind::Design | PackageKind::Decomposition => {
                    built.skip(
                        url,
                        format!(
                            "the {} approval has no min_confidence in the config",
                            kind.noun()
                        ),
                    );
                    continue;
                }
            },
            Reading::LandingPackage {
                score: Some(score), ..
            } => (
                Judge::Landing,
                score,
                context.landing_threshold,
                vec![THRESHOLD_FROM_CONFIG.to_owned()],
            ),
            Reading::Score(shadow) => (
                shadow.judge,
                &shadow.score,
                shadow.score.threshold,
                Vec::new(),
            ),
            _ => continue,
        };
        let Some(threshold) = threshold else {
            built.skip(url, "no min_confidence for the score");
            continue;
        };
        let Some(time) = one.time else {
            built.skip(url, "no creation time");
            continue;
        };
        match scored(item, facts, judge, score, threshold, gaps, time) {
            Ok(fact) => scores.push(fact),
            Err(reason) => built.skip(url, reason),
        }
    }
    let known: Vec<Fact> = facts.iter().chain(scores.iter()).cloned().collect();
    built.facts.extend(scores);

    let mut latest_package: Option<(PackageKind, &str)> = None;
    let mut latest_of: BTreeMap<&'static str, &str> = BTreeMap::new();
    for one in &classified {
        let comment = one.comment;
        let url = comment.url.as_str();
        match &one.reading {
            Reading::Package { kind, url, .. } => {
                latest_package = Some((*kind, url.as_str()));
                latest_of.insert(kind.noun(), url.as_str());
            }
            Reading::Command { verdict } => {
                let Some((kind, package)) = latest_package else {
                    built.skip(url, "no approval package before the command");
                    continue;
                };
                let Some(time) = one.time else {
                    built.skip(url, "no creation time");
                    continue;
                };
                let kind = decision_kind(kind);
                decide(
                    item,
                    &known,
                    &DecisionInput {
                        kind,
                        stages: stages(kind),
                        url: Some(url.to_owned()),
                        place: DecisionWhere::Github,
                        request_url: Some(package),
                        time,
                        actor_kind: ActorKind::Human,
                        actor: comment.author.0.clone(),
                        verdict: *verdict,
                        source: ProvenanceSource::Github,
                        item: Some(item),
                    },
                    true,
                    built,
                );
            }
            Reading::Decision(decided) => {
                if decided.answers.is_some_and(|id| commands.contains(&id)) {
                    continue;
                }
                record_decision(item, &known, comment, decided, &latest_of, built);
            }
            Reading::Steer { via } => {
                let Some(time) = one.time else {
                    built.skip(url, "no creation time");
                    continue;
                };
                let actor = match via {
                    SteerVia::Account => Some(comment.author.0.clone()),
                    SteerVia::Marker => None,
                };
                built.facts.push(intervention(
                    item,
                    time,
                    InterventionKind::Steer,
                    Some((steer_kind, *via)),
                    url,
                    actor,
                ));
            }
            Reading::LandingPackage { .. }
            | Reading::Score(_)
            | Reading::AnswersCommand(_)
            | Reading::Skip
            | Reading::Neither => {}
        }
    }

    for one in &classified {
        let marked = is_one_of(&one.comment.author, context.bots)
            && one
                .comment
                .body
                .lines()
                .any(|line| line.trim() == forms::STEER_MARKER);
        if !(marked || is_one_of(&one.comment.author, context.trusted)) {
            continue;
        }
        if let Some(time) = one.time {
            regressions(item, &one.comment.body, time, built);
        }
    }
}

/// The decision a record gives, on `item`.
fn record_decision(
    item: &Item,
    facts: &[Fact],
    comment: &Comment,
    decided: &RecordDecision,
    latest_of: &BTreeMap<&'static str, &str>,
    built: &mut Built,
) {
    let url = comment.url.as_str();
    let Some(time) = nanos(&decided.at) else {
        built.skip(url, "the record's time is not YYYY-MM-DDTHH:MM:SSZ");
        return;
    };
    let package = match decided.kind {
        DecisionKind::PlanApproval => latest_of.get("plan"),
        DecisionKind::DesignApproval => latest_of.get("design"),
        DecisionKind::DecompositionApproval => latest_of.get("decomposition"),
        _ => None,
    };
    let (actor_kind, actor) = match &decided.by {
        Some(by) => (by.kind, by.login.clone()),
        None => (ActorKind::Human, String::new()),
    };
    decide(
        item,
        facts,
        &DecisionInput {
            kind: decided.kind,
            stages: stages(decided.kind),
            url: Some(url.to_owned()),
            place: decided.place,
            request_url: package.copied(),
            time,
            actor_kind,
            actor,
            verdict: decided.verdict,
            source: ProvenanceSource::Github,
            item: Some(item),
        },
        decided.by.is_some(),
        built,
    );
}

/// The facts [`decision_facts::decision_with`] builds for `input` over the item's facts at or
/// before its time, reconstructed.
fn decide(
    item: &Item,
    facts: &[Fact],
    input: &DecisionInput<'_>,
    actor_known: bool,
    built: &mut Built,
) {
    let before: Vec<Fact> = facts
        .iter()
        .filter(|fact| fact.item().key() == item.key() && fact.instant() <= input.time)
        .cloned()
        .collect();
    let origin = DecisionOrigin {
        kind: ProvenanceKind::Reconstructed,
        actor_known,
    };
    match decision_facts::decision_with(&before, input, &origin) {
        Ok(facts) => built.facts.extend(facts),
        Err(error) => built.skip(input.url.as_deref().unwrap_or_default(), error.to_string()),
    }
}

/// An `intervention` on the root of `item`.
fn intervention(
    item: &Item,
    time: u64,
    kind: InterventionKind,
    steer: Option<(SteerKind, SteerVia)>,
    url: &str,
    actor: Option<String>,
) -> Fact {
    Fact::Intervention(LogFact {
        item: item.clone(),
        time,
        concerns: None,
        attributes: kinds::Intervention {
            provenance: provenance(Vec::new()),
            actor: Actor {
                kind: ActorKind::Human,
                id: actor,
            },
            kind,
            steer_kind: steer.map(|(kind, _)| kind),
            steer_via: steer.map(|(_, via)| via),
            url: Some(url.to_owned()),
        },
    })
}

/// The `regression_linked` of each `Regression of #N` line of `text`, at `time`.
fn regressions(item: &Item, text: &str, time: u64, built: &mut Built) {
    for number in forms::regression_lines(text) {
        let Some(of) = sibling(item, number) else {
            continue;
        };
        built.facts.push(Fact::RegressionLinked(LogFact {
            item: item.clone(),
            time,
            concerns: None,
            attributes: kinds::RegressionLinked {
                provenance: provenance(Vec::new()),
                of,
            },
        }));
    }
}

/// The facts of an issue's trail, over the item's journal `facts`, as the module doc describes.
pub fn issue_facts(context: &Context<'_>, trail: &IssueTrail<'_>, facts: &[Fact]) -> Built {
    let mut built = Built::default();
    if let Some(time) = nanos(trail.created_at) {
        regressions(trail.item, trail.body, time, &mut built);
    }
    comment_facts(
        context,
        trail.item,
        trail.comments,
        facts,
        SteerKind::IssueComment,
        &mut built,
    );
    for event in trail.links {
        let (kind, op) = match event.kind {
            LinkEventKind::SubIssueAdded => (LinkKind::SubIssue, LinkOp::Added),
            LinkEventKind::SubIssueRemoved => (LinkKind::SubIssue, LinkOp::Removed),
            LinkEventKind::BlockedByAdded => (LinkKind::BlockedBy, LinkOp::Added),
            LinkEventKind::BlockedByRemoved => (LinkKind::BlockedBy, LinkOp::Removed),
        };
        let (Some(time), Some(target)) = (nanos(&event.at), link_target(trail.item, event)) else {
            continue;
        };
        built.facts.push(Fact::LinkChanged(LogFact {
            item: trail.item.clone(),
            time,
            concerns: None,
            attributes: kinds::LinkChanged {
                provenance: provenance(Vec::new()),
                linked: Linked { kind },
                target,
                op,
            },
        }));
    }
    built
}

/// The item key of the issue at the other end of `event`.
fn link_target(item: &Item, event: &LinkEvent) -> Option<ItemKey> {
    let (owner, repository) = event.other.repository.split_once('/')?;
    ItemKey::new(item.key().host(), owner, repository, event.other.number.0).ok()
}

/// The latest `APPROVED` review by `submitted_at`, a missing time reading as the earliest and the
/// first of equals winning, whose author has a login: the approver the keeper merge takes.
pub fn latest_approval(reviews: &[Review]) -> Option<&Review> {
    let mut best: Option<&Review> = None;
    for review in reviews.iter().filter(|review| review.state == "APPROVED") {
        let at = review.submitted_at.as_deref().unwrap_or_default();
        if best.is_none_or(|best| at > best.submitted_at.as_deref().unwrap_or_default()) {
            best = Some(review);
        }
    }
    best.filter(|review| !review.author.0.is_empty())
}

/// The facts of a factory pull request's trail, over the item's journal `facts`, as the module
/// doc describes; a pull request from any other branch gives none.
pub fn pull_facts(context: &Context<'_>, trail: &PullTrail<'_>, facts: &[Fact]) -> Built {
    let mut built = Built::default();
    let pull = trail.pull;
    if branch::factory_issue(&pull.branch).is_none() {
        return built;
    }
    let item = trail.item;
    let pr = Pr {
        number: pull.number.0,
        authored_by: PrAuthor::Factory,
    };
    match nanos(&pull.created_at) {
        Some(time) => built.facts.push(Fact::PrOpened(LogFact {
            item: item.clone(),
            time,
            concerns: None,
            attributes: kinds::PrOpened {
                provenance: provenance(Vec::new()),
                pr,
            },
        })),
        None => built.skip(&pull.url, "no created_at"),
    }
    let merged = pull.merged_at.as_deref().and_then(nanos);
    comment_facts(
        context,
        item,
        trail.comments,
        facts,
        SteerKind::PrComment,
        &mut built,
    );
    let known: Vec<Fact> = facts
        .iter()
        .chain(
            built
                .facts
                .iter()
                .filter(|fact| matches!(fact, Fact::ConfidenceScored(_))),
        )
        .cloned()
        .collect();
    if let Some(time) = merged {
        built.facts.push(Fact::PrMerged(LogFact {
            item: item.clone(),
            time,
            concerns: None,
            attributes: kinds::PrMerged {
                provenance: provenance(Vec::new()),
                pr,
            },
        }));
        if let Some(review) = latest_approval(trail.reviews) {
            match review.submitted_at.as_deref().and_then(nanos) {
                Some(time) => {
                    let delegated = context
                        .keeper
                        .is_some_and(|keeper| keeper.0.eq_ignore_ascii_case(&review.author.0));
                    decide(
                        item,
                        &known,
                        &DecisionInput {
                            kind: DecisionKind::LandingApproval,
                            stages: LANDING_STAGES,
                            url: Some(review.url.clone()),
                            place: DecisionWhere::Github,
                            request_url: None,
                            time,
                            actor_kind: if delegated {
                                ActorKind::Delegated
                            } else {
                                ActorKind::Human
                            },
                            actor: review.author.0.clone(),
                            verdict: DecisionVerdict::Approved,
                            source: ProvenanceSource::Github,
                            item: Some(item),
                        },
                        true,
                        &mut built,
                    );
                }
                None => built.skip(&review.url, "the approving review has no submitted_at"),
            }
        }
    }
    for review in trail.reviews {
        let person = !review.author_is_bot && !is_one_of(&review.author, context.bots);
        if !person || !matches!(review.state.as_str(), "COMMENTED" | "CHANGES_REQUESTED") {
            continue;
        }
        let Some(time) = review.submitted_at.as_deref().and_then(nanos) else {
            continue;
        };
        built.facts.push(intervention(
            item,
            time,
            InterventionKind::HumanReview,
            None,
            &review.url,
            Some(review.author.0.clone()),
        ));
    }
    built
}

/// The `pr_reverted` of pull request `reverted` on its `item`, reverted by `revert_pr` at
/// `time`.
pub fn reverted(item: &Item, reverted: u64, revert_pr: u64, time: u64) -> Fact {
    Fact::PrReverted(LogFact {
        item: item.clone(),
        time,
        concerns: None,
        attributes: kinds::PrReverted {
            provenance: provenance(Vec::new()),
            pr: Pr {
                number: reverted,
                authored_by: PrAuthor::Factory,
            },
            revert_pr,
        },
    })
}

/// The URL a decision or intervention is keyed on, with its kind's name.
fn url_key(fact: &Fact) -> Option<(ItemKey, String, String)> {
    let (kind, url) = match fact {
        Fact::DecisionTaken(log) => (
            format!("decision {:?}", log.attributes.decision.kind),
            log.attributes.decision.url.clone()?,
        ),
        Fact::Intervention(log) => (
            format!("intervention {:?}", log.attributes.kind),
            log.attributes.url.clone()?,
        ),
        _ => return None,
    };
    Some((fact.item().key().clone(), kind, url))
}

/// A link's identity: its item, kind and target.
type LinkKey = (ItemKey, LinkKind, ItemKey);

/// What the journal already holds, for the write rule the module doc describes.
#[derive(Clone, Debug, Default)]
pub struct Seen {
    ids: BTreeSet<FactId>,
    spans: BTreeSet<SpanId>,
    urls: BTreeSet<(ItemKey, String, String)>,
    links: HashMap<LinkKey, (u64, LinkOp)>,
}

impl Seen {
    /// The write rule over the journal's `facts`.
    pub fn new(facts: &[Fact]) -> Seen {
        let mut seen = Seen::default();
        for fact in facts {
            seen.hold(fact);
        }
        seen
    }

    /// Takes `fact` as held.
    fn hold(&mut self, fact: &Fact) {
        match fact.fact_id() {
            Some(id) => {
                self.ids.insert(id);
            }
            None => {
                self.spans.insert(fact.span_id());
            }
        }
        if let Some(key) = url_key(fact) {
            self.urls.insert(key);
        }
        if let Fact::LinkChanged(log) = fact {
            let key = (
                log.item.key().clone(),
                log.attributes.linked.kind,
                log.attributes.target.clone(),
            );
            let later = self
                .links
                .get(&key)
                .is_none_or(|(time, _)| log.time >= *time);
            if later {
                self.links.insert(key, (log.time, log.attributes.op));
            }
        }
    }

    /// Whether `fact` is new under the write rule; a new fact is held from then on.
    pub fn admit(&mut self, fact: &Fact) -> bool {
        let held = match fact.fact_id() {
            Some(id) => self.ids.contains(&id),
            None => self.spans.contains(&fact.span_id()),
        };
        if held {
            return false;
        }
        if url_key(fact).is_some_and(|key| self.urls.contains(&key)) {
            return false;
        }
        if let Fact::LinkChanged(log) = fact {
            let key = (
                log.item.key().clone(),
                log.attributes.linked.kind,
                log.attributes.target.clone(),
            );
            if self
                .links
                .get(&key)
                .is_some_and(|(_, op)| *op == log.attributes.op)
            {
                return false;
            }
            if let Some(id) = fact.fact_id() {
                self.ids.insert(id);
            }
            self.links.insert(key, (log.time, log.attributes.op));
            return true;
        }
        self.hold(fact);
        true
    }

    /// The facts of `built` that are new under the write rule, in order: the `human` wait span
    /// that follows a decision the rule skips is skipped with it.
    pub fn admit_all(&mut self, built: Vec<Fact>) -> Vec<Fact> {
        let mut kept = Vec::new();
        let mut skipped_decision = false;
        for fact in built {
            if matches!(fact, Fact::Wait(_)) && skipped_decision {
                skipped_decision = false;
                continue;
            }
            let admitted = self.admit(&fact);
            skipped_decision = matches!(fact, Fact::DecisionTaken(_)) && !admitted;
            if admitted {
                kept.push(fact);
            }
        }
        kept
    }
}
