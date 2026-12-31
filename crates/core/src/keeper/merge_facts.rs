//! The keeper merge's facts: what a merge at the recorded head landed ([`Landed`]) as plane
//! facts on the linked issue, the issue the pull request's head branch names, never on the pull
//! request's number. [`build`] gives the export requests and a JSON summary of what became of
//! each fact, for the keeper's line.
//!
//! - **Item.** [`item`] keys every fact on the linked issue's [`plane_item`], with its kind and
//!   the components its labels name. An issue `tracker.kinds` maps to no kind gets no fact.
//! - **`pr_merged`.** At the read-back's `merged_at`, with `mintswarm.pr.number` the pull
//!   request and `mintswarm.pr.authored_by` `factory`.
//! - **The landing decision.** [`decision_facts::decision`] of kind `landing_approval` over the
//!   item's stored facts, for the stages `landing`, `review` and `address`, decided on `github`
//!   at the approving review's URL and `submitted_at`, by the reviewer as a `human` actor, verdict
//!   `approved`. Its run, its `human` wait and its `confidence_fact` follow that rule, so its ids
//!   are the ones `tool fact decision` derives for the same review. It is left out, and named
//!   unrecorded, when no approving review was read, the facts read failed or no reader is set,
//!   or the review predates the request.
//! - **The root.** [`root_fact::item_root`] of an implementation issue whose pull request body
//!   closes it ([`wants_root`]), outcome `merged`, landed by the pull request, from the issue's
//!   `created_at` to the pull request's `merged_at`, with a `parent` link to the parent item's
//!   root when the issue has a parent. Any other issue's root is skipped; one whose creation
//!   time, merge time or parent read is missing is unrecorded.
//!
//! Every fact is `live` from the `plane`, timed by GitHub's stamps, so a rerun writes the same
//! bytes for the same writer.

use mintswarm_domain::facts::catalogue::{
    ActorKind, DecisionKind, DecisionVerdict, DecisionWhere, ItemOutcome, Pr, PrAuthor,
    ProvenanceSource, Stage,
};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item, LogFact, kinds};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::otlp::Export;
use mintswarm_rules::decision_facts::{self, DecisionInput, provenance};
use mintswarm_rules::root_fact;
use serde_json::{Map, Value};

use super::land::closes;
use super::merge::Landed;
use crate::facts::plane::{plane_fact, plane_item};
use crate::state_sync::queue::FactWriter;
use crate::watch::label_components;

/// The stages whose latest started run a landing decision without its request goes on.
pub const LANDING_STAGES: &[Stage] = &[Stage::Landing, Stage::Review, Stage::Address];

/// The facts of one merge and what became of each.
#[derive(Clone, Debug, PartialEq)]
pub struct MergeFacts {
    /// The export requests built, in the order `pr_merged`, the decision and its wait, the root.
    pub exports: Vec<Export>,
    /// `pr_merged`, `decision` and `root`, each `built` or `unrecorded` with its `_error`, and
    /// `root` `skipped` for an issue whose root the merge does not write; with `wait` `built`
    /// when the decision's wait span was, and `null` otherwise.
    pub summary: Value,
}

/// The linked issue of `landed` as the facts' item, keyed on `writer`'s tracker.
///
/// # Errors
///
/// The reason, when the issue has no mapped kind or the item key cannot be made.
pub fn item(writer: &FactWriter, landed: &Landed) -> Result<Item, String> {
    let kind = landed
        .kind
        .ok_or_else(|| "the issue has no mapped kind".to_owned())?;
    let components = label_components(
        writer.components.as_ref(),
        &writer.component_names,
        &landed.labels,
    );
    plane_item(&writer.tracker, landed.issue.clone(), kind, components)
        .map_err(|error| error.to_string())
}

/// Whether the merge writes the linked issue's root: an implementation issue whose pull request
/// body has the line `Closes #<issue>`.
pub fn wants_root(landed: &Landed) -> bool {
    landed.kind == Some(IssueType::Implementation) && closes(&landed.body, &landed.issue)
}

/// A GitHub time in Unix nanoseconds.
fn nanos(text: Option<&str>) -> Option<u64> {
    text.and_then(parse_utc_seconds)
        .map(|seconds| seconds.saturating_mul(1_000_000_000))
}

/// The facts of `landed`, written by `writer`, with the linked issue's `parent` number as read
/// and the item's stored `facts` as read, `None` when no reader is set, as the module doc
/// describes.
pub fn build(
    writer: &FactWriter,
    landed: &Landed,
    parent: Result<Option<IssueNumber>, String>,
    facts: Option<Result<Vec<Fact>, String>>,
) -> MergeFacts {
    let mut summary = Map::new();
    let item = match item(writer, landed) {
        Ok(item) => item,
        Err(error) => {
            for key in ["pr_merged", "decision", "root"] {
                summary.insert(key.to_owned(), "unrecorded".into());
                summary.insert(format!("{key}_error"), error.clone().into());
            }
            summary.insert("wait".to_owned(), Value::Null);
            return MergeFacts {
                exports: Vec::new(),
                summary: Value::Object(summary),
            };
        }
    };
    let mut exports = Vec::new();
    let mut record = |key: &str, built: Result<Vec<Fact>, String>, summary: &mut Map<_, _>| {
        let encoded = built.and_then(|facts| {
            facts
                .into_iter()
                .map(|fact| {
                    plane_fact(&writer.origin, item.clone(), |_, _| fact)
                        .map_err(|error| error.to_string())
                })
                .collect::<Result<Vec<_>, _>>()
        });
        match encoded {
            Ok(built) => {
                let count = built.len();
                exports.extend(built);
                summary.insert(key.to_owned(), "built".into());
                count
            }
            Err(error) => {
                summary.insert(key.to_owned(), "unrecorded".into());
                summary.insert(format!("{key}_error"), error.into());
                0
            }
        }
    };
    record("pr_merged", pr_merged(&item, landed), &mut summary);
    let decided = record("decision", decision(&item, landed, facts), &mut summary);
    summary.insert(
        "wait".to_owned(),
        if decided > 1 {
            "built".into()
        } else {
            Value::Null
        },
    );
    if wants_root(landed) {
        record("root", root(&item, landed, parent), &mut summary);
    } else {
        summary.insert("root".to_owned(), "skipped".into());
    }
    MergeFacts {
        exports,
        summary: Value::Object(summary),
    }
}

/// The `pr_merged` of `landed` on `item`.
fn pr_merged(item: &Item, landed: &Landed) -> Result<Vec<Fact>, String> {
    let time = nanos(landed.merged_at.as_deref())
        .ok_or_else(|| format!("#{} has no merged_at", landed.pr.0))?;
    Ok(vec![Fact::PrMerged(LogFact {
        item: item.clone(),
        time,
        concerns: None,
        attributes: kinds::PrMerged {
            provenance: provenance(ProvenanceSource::Plane, Vec::new()),
            pr: Pr {
                number: landed.pr.0,
                authored_by: PrAuthor::Factory,
            },
        },
    })])
}

/// The landing's `decision_taken` and its wait on `item`, over the item's stored `facts`.
fn decision(
    item: &Item,
    landed: &Landed,
    facts: Option<Result<Vec<Fact>, String>>,
) -> Result<Vec<Fact>, String> {
    let review = landed
        .review
        .as_ref()
        .ok_or_else(|| format!("no APPROVED review of #{} read", landed.pr.0))?;
    let time = nanos(review.submitted_at.as_deref())
        .ok_or_else(|| format!("the review {} has no submitted_at", review.url))?;
    let facts = facts
        .ok_or_else(|| "no item facts reader".to_owned())?
        .map_err(|error| format!("the item's facts cannot be read: {error}"))?;
    decision_facts::decision(
        &facts,
        &DecisionInput {
            kind: DecisionKind::LandingApproval,
            stages: LANDING_STAGES,
            url: Some(review.url.clone()),
            place: DecisionWhere::Github,
            request_url: None,
            time,
            actor_kind: ActorKind::Human,
            actor: review.author.0.clone(),
            verdict: DecisionVerdict::Approved,
            source: ProvenanceSource::Plane,
            item: Some(item),
        },
    )
    .map_err(|error| error.to_string())
}

/// The root of `item`, merged by `landed`, with its `parent` as read.
fn root(
    item: &Item,
    landed: &Landed,
    parent: Result<Option<IssueNumber>, String>,
) -> Result<Vec<Fact>, String> {
    let start = nanos(landed.created_at.as_deref())
        .ok_or_else(|| format!("#{} has no created_at", landed.issue.0))?;
    let end = nanos(landed.merged_at.as_deref())
        .ok_or_else(|| format!("#{} has no merged_at", landed.pr.0))?;
    let parent = parent
        .map_err(|error| format!("the parent of #{} cannot be read: {error}", landed.issue.0))?
        .map(|number| {
            let key = item.key();
            ItemKey::new(key.host(), key.owner(), key.repository(), number.0)
                .map_err(|error| format!("no parent item key: {error}"))
        })
        .transpose()?;
    Ok(vec![root_fact::item_root(
        item.clone(),
        start,
        end,
        ItemOutcome::Merged,
        Some(landed.pr.0),
        parent,
        provenance(ProvenanceSource::Plane, Vec::new()),
    )])
}
