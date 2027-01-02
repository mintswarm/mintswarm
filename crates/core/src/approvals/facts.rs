//! The approvals' plane facts: what one approvals evaluation decided and wrote, as plane facts on
//! the evaluated issue. [`build`] gives the export requests and a JSON summary of what became of
//! each fact, the approvals line's `facts`.
//!
//! - **Item.** Every fact goes on the issue's [`plane_item`], with its kind and the components its
//!   labels name, as the keeper merge keys its facts ([`crate::keeper::merge_facts::item`]). An
//!   issue `tracker.kinds` maps to no kind gets no fact.
//! - **The decision.** [`decision_facts::decision`] of kind `plan_approval`, `design_approval` or
//!   `decomposition_approval` over the item's stored facts, for the stage `plan`, `design` or
//!   `decompose`, decided on `github` at the command comment's URL and `created_at`, or at a
//!   label record's own URL and `created_at`, by the command's author or the label's sender as a
//!   `human` actor, with the verdict `approved`, `changes_requested` or `rejected`, and the
//!   package's URL as the request URL. Its run, its `human` wait and its `confidence_fact` follow
//!   that rule, so its ids are the ones `tool fact decision` derives for the same record. It is
//!   unrecorded when the facts read failed, no reader is set, or the command predates the
//!   request.
//! - **The root.** For an approved decomposition only, [`root_fact::item_root`] with outcome
//!   `decomposed`, from the issue's `created_at` to the decision's time, with no `landed_by`, and
//!   a `parent` link to the parent item's root when the issue has a parent; any other decision's
//!   root is skipped.
//! - **A recovered decision.** The completion pass takes a record posted earlier again, with
//!   the command's URL and `created_at`, or a label record's own, and the stable line's
//!   approver. Its decision, wait and root are built only when the item's stored facts hold no
//!   `decision_taken` with the decision's id, which is deterministic, or with its kind and URL;
//!   otherwise the summary names the decision `stored`, and the root `stored` only when the
//!   item's facts hold its `decomposed` root, which is built otherwise. When the item's facts or,
//!   for an approved decomposition, its parent cannot be read, neither is built and both are
//!   `unrecorded` with the read's error, for the next evaluation to try.
//! - **`state_changed`.** One per `msw-state` write of the approvals that changed the value, cause
//!   `approval` and no delivery, from the value read again to the value written, at the plane's
//!   clock after the write. A write for a record decided under a policy gets none.
//!
//! Every fact is `live` from the `plane`.

use mintswarm_domain::facts::catalogue::{
    ActorKind, DecisionKind, DecisionVerdict, DecisionWhere, ItemOutcome, ProvenanceSource, Stage,
    StateCause,
};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{IssueType, Login};
use mintswarm_proto::otlp::Export;
use mintswarm_rules::command::PackageKind;
use mintswarm_rules::decision_facts::{self, DecisionInput, provenance};
use mintswarm_rules::render::decision::Ruling;
use mintswarm_rules::root_fact;
use serde_json::{Map, Value};

use super::write::StateWrite;
use crate::facts::plane::{plane_fact, plane_item};
use crate::state_sync::queue::{FactWriter, state_changed_fact};
use crate::watch::label_components;

/// A fresh decision whose record the evaluation posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fresh {
    /// What was decided.
    pub(crate) kind: PackageKind,
    /// How.
    pub(crate) ruling: Ruling,
    /// The command comment's URL, or a label record's own.
    pub(crate) url: String,
    /// When, in RFC 3339: the command comment's `created_at`, or a label record's own.
    pub(crate) time: String,
    /// The command's author, or the label's sender.
    pub(crate) actor: Login,
    /// The package comment's URL, the request the decision answers.
    pub(crate) package_url: String,
    /// Whether the completion pass took the decision again from a record posted earlier, which
    /// a crash or a lapsed lease may have left without its facts: they are built only when the
    /// item's stored facts hold no `decision_taken` with the decision's id.
    pub(crate) recovered: bool,
}

/// The issue the facts go on, as the evaluation read it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Subject<'a> {
    /// Its number.
    pub(crate) issue: &'a IssueNumber,
    /// Its kind, as `tracker.kinds` maps its type.
    pub(crate) kind: Option<IssueType>,
    /// Its labels.
    pub(crate) labels: &'a [String],
    /// When it was created, as the tracker stamps it.
    pub(crate) created_at: Option<&'a str>,
}

/// The facts of one evaluation and what became of each.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ApprovalFacts {
    /// The export requests built, in the order: the decision and its wait, the root, each
    /// `state_changed`.
    pub(crate) exports: Vec<Export>,
    /// The line's `facts`, as [`build`] describes it.
    pub(crate) summary: Value,
}

/// The issue of `subject` as the facts' item, keyed on `writer`'s tracker.
///
/// # Errors
///
/// The reason, when the issue has no mapped kind or the item key cannot be made.
pub(crate) fn item(writer: &FactWriter, subject: &Subject<'_>) -> Result<Item, String> {
    let kind = subject
        .kind
        .ok_or_else(|| "the issue has no mapped kind".to_owned())?;
    let components = label_components(
        writer.components.as_ref(),
        &writer.component_names,
        subject.labels,
    );
    plane_item(&writer.tracker, subject.issue.clone(), kind, components)
        .map_err(|error| error.to_string())
}

/// The decision kind of a package of `kind`.
fn decision_kind(kind: PackageKind) -> DecisionKind {
    match kind {
        PackageKind::Plan => DecisionKind::PlanApproval,
        PackageKind::Design => DecisionKind::DesignApproval,
        PackageKind::Decomposition => DecisionKind::DecompositionApproval,
    }
}

/// The stages whose latest started run a decision on a package of `kind` without its request
/// goes on.
pub(crate) fn stages(kind: PackageKind) -> &'static [Stage] {
    match kind {
        PackageKind::Plan => &[Stage::Plan],
        PackageKind::Design => &[Stage::Design],
        PackageKind::Decomposition => &[Stage::Decompose],
    }
}

/// The fact verdict of `ruling`.
fn verdict(ruling: Ruling) -> DecisionVerdict {
    match ruling {
        Ruling::Approved => DecisionVerdict::Approved,
        Ruling::ChangesRequested => DecisionVerdict::ChangesRequested,
        Ruling::Rejected => DecisionVerdict::Rejected,
    }
}

/// A GitHub time in Unix nanoseconds.
fn nanos(text: Option<&str>) -> Option<u64> {
    text.and_then(parse_utc_seconds)
        .map(|seconds| seconds.saturating_mul(1_000_000_000))
}

/// The facts of one evaluation, written by `writer`, on `subject`:
///
/// - `fresh`, the decision whose record was posted, if any, with the item's stored `facts` as
///   read (`None` when no reader is set or none was read) and the issue's `parent` as read (only
///   read for an approved decomposition);
/// - `transitions`, the `msw-state` writes that changed the value.
///
/// The summary has `decision` (`built`, `unrecorded` with `decision_error`, `stored` for a
/// recovered decision already in the item's facts, or `null` with no fresh decision), `wait`
/// (`built` or `null`), `root` (`built`, `unrecorded` with `root_error`, `skipped` for any
/// decision but an approved decomposition, `stored` beside its stored decision, or `null` with no
/// fresh decision),
/// `state_changed`, the number built, and `state_changed_errors` when any could not be built.
pub(crate) fn build(
    writer: &FactWriter,
    subject: &Subject<'_>,
    fresh: Option<&Fresh>,
    facts: Option<Result<Vec<Fact>, String>>,
    parent: Result<Option<IssueNumber>, String>,
    transitions: &[StateWrite],
) -> ApprovalFacts {
    let mut summary = Map::new();
    let mut exports = Vec::new();
    let item = item(writer, subject);
    match (fresh, &item) {
        (None, _) => {
            summary.insert("decision".to_owned(), Value::Null);
            summary.insert("wait".to_owned(), Value::Null);
            summary.insert("root".to_owned(), Value::Null);
        }
        (Some(_), Err(error)) => {
            for key in ["decision", "root"] {
                summary.insert(key.to_owned(), "unrecorded".into());
                summary.insert(format!("{key}_error"), error.clone().into());
            }
            summary.insert("wait".to_owned(), Value::Null);
        }
        (Some(fresh), Ok(item)) => {
            let mut record = |key: &str, built: Result<Vec<Fact>, String>| {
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
            if fresh.recovered
                && let Err(error) = facts
                    .clone()
                    .unwrap_or_else(|| Err("no item facts reader".to_owned()))
            {
                // Without the item's facts a recovered decision cannot be told from one stored
                // already: nothing is built, and the next evaluation tries again.
                let error = format!("the item's facts cannot be read: {error}");
                summary.insert("decision".to_owned(), "unrecorded".into());
                summary.insert("decision_error".to_owned(), error.clone().into());
                if wants_root(fresh) {
                    summary.insert("root".to_owned(), "unrecorded".into());
                    summary.insert("root_error".to_owned(), error.into());
                } else {
                    summary.insert("root".to_owned(), "skipped".into());
                }
                summary.insert("wait".to_owned(), Value::Null);
                return state_changes(writer, subject, transitions, summary, exports);
            }
            if fresh.recovered
                && wants_root(fresh)
                && let Err(error) = &parent
            {
                // A recovered decomposition's decision and root go together: without the parent
                // neither is built, and the next evaluation tries again.
                let error = format!("the parent of #{} cannot be read: {error}", subject.issue.0);
                for key in ["decision", "root"] {
                    summary.insert(key.to_owned(), "unrecorded".into());
                    summary.insert(format!("{key}_error"), error.clone().into());
                }
                summary.insert("wait".to_owned(), Value::Null);
                return state_changes(writer, subject, transitions, summary, exports);
            }
            let built = decision(item, fresh, facts.clone());
            if fresh.recovered && already_stored(&built, facts.as_ref()) {
                if wants_root(fresh) && !root_stored(facts.as_ref()) {
                    record("root", root(item, subject, fresh, parent));
                } else {
                    let root = if wants_root(fresh) {
                        "stored"
                    } else {
                        "skipped"
                    };
                    summary.insert("root".to_owned(), root.into());
                }
                summary.insert("decision".to_owned(), "stored".into());
                summary.insert("wait".to_owned(), Value::Null);
                return state_changes(writer, subject, transitions, summary, exports);
            }
            let decided = record("decision", built);
            let wait = if decided > 1 {
                "built".into()
            } else {
                Value::Null
            };
            if wants_root(fresh) {
                record("root", root(item, subject, fresh, parent));
            } else {
                summary.insert("root".to_owned(), "skipped".into());
            }
            summary.insert("wait".to_owned(), wait);
        }
    }
    state_changes(writer, subject, transitions, summary, exports)
}

/// Whether the item's stored `facts` hold its `decomposed` root.
fn root_stored(facts: Option<&Result<Vec<Fact>, String>>) -> bool {
    let Some(Ok(stored)) = facts else {
        return false;
    };
    stored.iter().any(|fact| {
        matches!(fact, Fact::ItemRoot(root) if root.attributes.outcome == ItemOutcome::Decomposed)
    })
}

/// Whether the `decision_taken` among `built` is in the item's stored `facts` already: one with
/// its fact id, or, so that a decision attributed to another run when it was recorded still
/// counts, one with its decision kind and URL.
fn already_stored(
    built: &Result<Vec<Fact>, String>,
    facts: Option<&Result<Vec<Fact>, String>>,
) -> bool {
    let (Ok(built), Some(Ok(stored))) = (built, facts) else {
        return false;
    };
    built.iter().any(|fact| {
        let Fact::DecisionTaken(taken) = fact else {
            return false;
        };
        let decision = &taken.attributes.decision;
        stored.iter().any(|other| {
            other.fact_id().is_some() && other.fact_id() == fact.fact_id()
                || matches!(other, Fact::DecisionTaken(stored)
                    if stored.attributes.decision.kind == decision.kind
                        && stored.attributes.decision.url.is_some()
                        && stored.attributes.decision.url == decision.url)
        })
    })
}

/// `summary` and `exports` with the `state_changed` of each of `transitions` not delegated.
fn state_changes(
    writer: &FactWriter,
    subject: &Subject<'_>,
    transitions: &[StateWrite],
    mut summary: Map<String, Value>,
    mut exports: Vec<Export>,
) -> ApprovalFacts {
    let mut built = 0_u64;
    let mut errors = Vec::new();
    for transition in transitions.iter().filter(|write| !write.delegated) {
        match state_changed_fact(
            writer,
            subject.issue,
            subject.kind,
            subject.labels,
            &transition.from,
            &transition.to,
            transition.at,
            StateCause::Approval,
            None,
        ) {
            Ok(export) => {
                exports.push(export);
                built += 1;
            }
            Err(error) => errors.push(Value::from(error)),
        }
    }
    summary.insert("state_changed".to_owned(), built.into());
    if !errors.is_empty() {
        summary.insert("state_changed_errors".to_owned(), errors.into());
    }
    ApprovalFacts {
        exports,
        summary: Value::Object(summary),
    }
}

/// Whether `fresh` writes the item's root: an approved decomposition.
pub(crate) fn wants_root(fresh: &Fresh) -> bool {
    (fresh.kind, fresh.ruling) == (PackageKind::Decomposition, Ruling::Approved)
}

/// The `decision_taken` of `fresh` and its wait on `item`, over the item's stored `facts`.
fn decision(
    item: &Item,
    fresh: &Fresh,
    facts: Option<Result<Vec<Fact>, String>>,
) -> Result<Vec<Fact>, String> {
    let time = nanos(Some(&fresh.time))
        .ok_or_else(|| format!("the decision's time {:?} does not read", fresh.time))?;
    let facts = facts
        .ok_or_else(|| "no item facts reader".to_owned())?
        .map_err(|error| format!("the item's facts cannot be read: {error}"))?;
    decision_facts::decision(
        &facts,
        &DecisionInput {
            kind: decision_kind(fresh.kind),
            stages: stages(fresh.kind),
            url: Some(fresh.url.clone()),
            place: DecisionWhere::Github,
            request_url: Some(&fresh.package_url),
            time,
            actor_kind: ActorKind::Human,
            actor: fresh.actor.0.clone(),
            verdict: verdict(fresh.ruling),
            source: ProvenanceSource::Plane,
            item: Some(item),
        },
    )
    .map_err(|error| error.to_string())
}

/// The `decomposed` root of `item`, ending at `fresh`'s time, with its `parent` as read.
fn root(
    item: &Item,
    subject: &Subject<'_>,
    fresh: &Fresh,
    parent: Result<Option<IssueNumber>, String>,
) -> Result<Vec<Fact>, String> {
    let start = nanos(subject.created_at)
        .ok_or_else(|| format!("#{} has no created_at", subject.issue.0))?;
    let end = nanos(Some(&fresh.time))
        .ok_or_else(|| format!("the decision's time {:?} does not read", fresh.time))?;
    let parent = parent
        .map_err(|error| format!("the parent of #{} cannot be read: {error}", subject.issue.0))?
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
        ItemOutcome::Decomposed,
        None,
        parent,
        provenance(ProvenanceSource::Plane, Vec::new()),
    )])
}
