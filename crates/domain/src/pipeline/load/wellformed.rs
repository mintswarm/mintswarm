//! Phase 8: well-formedness. Five rules, each reading what an earlier phase keeps:
//!
//! - **Reachability.** Every call occurrence of the occurrence walk is searched for in the flow
//!   graph that the report phase builds, from the same entries: the pipeline's first call-list
//!   site and its trigger's `limit.exceeded` chain. An action's own `outcome` or `on_status`
//!   chain counts only where its call's resolved routing picks it, so a chain that a call site
//!   overrides, and every call below it, is skipped rather than refused. A call path that no
//!   reached occurrence has, while its holder's path is reached or it has no holder, is
//!   `unreachable_call`, once per outermost path.
//! - **A way out of every human call.** A human call needs some outcome whose resolved route is
//!   unrouted, empty, or ends in anything but a `restart` onto its own call-list position, the
//!   site name of the nearest occurrence, up its holders and itself, that sits in a call list.
//!   Otherwise it is `no_way_out`, once per call path.
//! - **Sequence outputs.** Each output phase 7 records as unassigned on a sequence instance's
//!   `done` ([`FrameAssignment::unassigned_on_done`](super::FrameAssignment)) is
//!   `unassigned_sequence_output`, folded per sequence and output, at its first instance path.
//! - **Triggers.** Each pair of pipelines with an `issue` trigger, in name order, is judged by
//!   [`IssueTrigger::precedence`]: an ambiguous pair is `ambiguous_trigger`, an equal pair
//!   `duplicate_trigger`.
//! - **`pr` trigger keys.** Each `pr` trigger, in pipeline name order, takes events of one
//!   class, refusal, lifecycle or check; `check` with check events only and always with them;
//!   `action` with `requested_action` only and always with it, and only `rerun`; and, with check
//!   events, a `sender` that does not hold `keeper`. Each broken rule is one `trigger_keys`. A
//!   `check` must be the `check.name` of a call occurrence whose pipeline's trigger takes no check
//!   events, a call-list site, a chain call or a hook, in the pipeline's own call list or a called
//!   sequence's; otherwise it is `unknown_check`.
//!
//! **Limits.** The reachability search builds the report phase's flow graphs, which pay for each
//! wired call from the load's budget; past it the phase gives that one `expansion_too_large` in
//! place of its other errors. Pairs of clashing triggers grow as the pipelines by each other, so
//! they are kept only while the phase's findings have room.

use std::collections::{BTreeMap, BTreeSet};

use super::driver::Ir;
use super::limits::{Budget, Findings, Refusal, refusal_errors};
use super::report;
use super::resolve::site_name;
use super::routing::RouteSource;
use super::walk::{self, Occurrence, Slot};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile};
use crate::pipeline::action::{Action, ActionImpl};
use crate::pipeline::call::ChainEntry;
use crate::pipeline::check::CheckName;
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;
use crate::pipeline::trigger::{
    CheckAction, IssueTrigger, PrEvent, PrEventClass, PrTrigger, Precedence, Sender, Trigger,
    TriggerOn,
};

/// Phase 8: returns every error the five well-formedness rules find.
pub(super) fn well_formed(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let mut budget = std::mem::take(&mut ir.budget);
    let mut cap = std::mem::take(&mut ir.findings);
    let errors = {
        let ir = &*ir;
        let found = walk::occurrences(ir);
        match unreachable(ir, &found, &mut budget) {
            Ok(mut errors) => {
                errors.extend(no_way_out(ir, &found));
                errors.extend(sequence_outputs(ir, &found));
                errors.retain(|error| cap.admit(error));
                errors.extend(triggers(ir, &mut cap));
                errors.extend(pr_triggers(ir, &found));
                errors
            }
            Err(refusal) => refusal_errors(refusal),
        }
    };
    ir.budget = budget;
    ir.findings = cap;
    errors
}

/// Whether the occurrence `o` sits in one of its holder's own chains that the holder's resolved
/// routing does not pick.
fn shadowed(ir: &Ir, found: &[Occurrence<'_>], o: &Occurrence<'_>) -> bool {
    let Some(holder) = o.holder.map(|h| &found[h]) else {
        return false;
    };
    let routing = ir
        .routing
        .get(&holder.path, holder.site, holder.reach, holder.limit)
        .map(|call| &call.routing);
    match &o.slot {
        Slot::ActionOutcome(key) => !routing.is_some_and(|routing| {
            routing
                .outcomes
                .iter()
                .any(|(outcome, route)| match route.source {
                    RouteSource::Action => outcome.name() == key,
                    RouteSource::ActionDefault => key.as_str() == "default",
                    _ => false,
                })
        }),
        Slot::ActionStatus(status) => !routing
            .and_then(|routing| routing.statuses.get(status))
            .is_some_and(|route| {
                matches!(
                    route.source,
                    RouteSource::Action | RouteSource::ActionDefault
                )
            }),
        _ => false,
    }
}

/// An `unreachable_call` per outermost call path that no search from the entries reaches.
/// `Err` once the flow graphs pass the budget, with the refusal the first time it is given.
fn unreachable(
    ir: &Ir,
    found: &[Occurrence<'_>],
    budget: &mut Budget,
) -> Result<Vec<LoadError>, Refusal> {
    let mut skipped = vec![false; found.len()];
    for (index, o) in found.iter().enumerate() {
        skipped[index] = o.holder.is_some_and(|h| skipped[h]) || shadowed(ir, found, o);
    }
    let reached: BTreeSet<&CallPath> = report::reached(ir, found, budget)?
        .into_iter()
        .map(|o| &found[o].path)
        .collect();
    let mut seen = BTreeSet::new();
    let mut errors = Vec::new();
    for (index, o) in found.iter().enumerate() {
        if skipped[index] || reached.contains(&o.path) {
            continue;
        }
        let held_reached = o.holder.is_none_or(|h| reached.contains(&found[h].path));
        if !held_reached || !seen.insert(o.path.clone()) {
            continue;
        }
        errors.push(
            LoadError::new(
                LoadErrorCode::UnreachableCall,
                o.file.clone(),
                format!(
                    "the call of `{}` is reached by no path from the pipeline's entries",
                    o.site.call
                ),
            )
            .with_entry(o.entry.clone())
            .with_call_path(o.path.clone()),
        );
    }
    Ok(errors)
}

/// The site name of the call-list position `o` sits at: its own, or its nearest holder's that
/// sits in a call list; `None` for a call of a trigger's limit chain.
fn own_position<'a>(found: &[Occurrence<'a>], o: &Occurrence<'a>) -> Option<&'a Name> {
    let mut at = o;
    loop {
        if at.slot == Slot::CallList {
            return Some(site_name(at.site));
        }
        at = &found[at.holder?];
    }
}

/// A `no_way_out` per call path of a human call whose every outcome restarts its own position.
fn no_way_out(ir: &Ir, found: &[Occurrence<'_>]) -> Vec<LoadError> {
    let mut seen = BTreeSet::new();
    let mut errors = Vec::new();
    for o in found {
        let human = matches!(
            o.called.action(),
            Some(Action {
                impl_: ActionImpl::Human { .. },
                ..
            })
        );
        if !human {
            continue;
        }
        let Some(call) = ir.routing.get(&o.path, o.site, o.reach, o.limit) else {
            continue;
        };
        let own = own_position(found, o);
        let way_out = call.routing.outcomes.values().any(|route| {
            route.source == RouteSource::Unrouted
                || !matches!(
                    route.chain.0.last(),
                    Some(ChainEntry::Restart(target)) if Some(target) == own
                )
        });
        if way_out || !seen.insert(o.path.clone()) {
            continue;
        }
        errors.push(
            LoadError::new(
                LoadErrorCode::NoWayOut,
                o.file.clone(),
                format!(
                    "the human call of `{}` has no way out: every outcome restarts the same call",
                    o.site.call
                ),
            )
            .with_entry(o.entry.clone())
            .with_call_path(o.path.clone()),
        );
    }
    errors
}

/// An `unassigned_sequence_output` per sequence and output phase 7 records as unassigned on
/// `done`, at its first instance path, the others related, each in the file that holds its call.
fn sequence_outputs(ir: &Ir, found: &[Occurrence<'_>]) -> Vec<LoadError> {
    let sequences: BTreeMap<&CallPath, (&Name, &SourceFile)> = found
        .iter()
        .filter(|o| {
            matches!(
                o.called,
                walk::Called::Instance(Action {
                    impl_: ActionImpl::Sequence { .. },
                    ..
                })
            )
        })
        .map(|o| (&o.path, (&o.site.call, o.file)))
        .collect();
    let mut groups: BTreeMap<(&Name, &Name), Vec<(&CallPath, &SourceFile)>> = BTreeMap::new();
    for (path, frame) in &ir.assignment.frames {
        let Some(&(sequence, held_in)) = sequences.get(path) else {
            continue;
        };
        for output in &frame.unassigned_on_done {
            groups
                .entry((sequence, output))
                .or_default()
                .push((path, held_in));
        }
    }
    groups
        .into_iter()
        .filter_map(|((sequence, output), paths)| {
            let file = ir.namespace.actions.get(sequence)?.file.clone();
            let related = paths[1..]
                .iter()
                .map(|(path, held_in)| ((*held_in).clone(), (*path).clone()))
                .collect();
            Some(
                LoadError::new(
                    LoadErrorCode::UnassignedSequenceOutput,
                    file,
                    format!(
                        "the sequence `{sequence}` declares the output `{output}`, which a path to \
                         its `done` leaves unassigned"
                    ),
                )
                .with_entry(EntryRef::new(EntryCategory::Action, sequence.as_str()))
                .with_call_path(paths[0].0.clone())
                .with_related(related),
            )
        })
        .collect()
}

/// An `ambiguous_trigger` or `duplicate_trigger` per pair of pipelines whose `issue` triggers
/// clash, in name order, while `cap` has room for them.
fn triggers(ir: &Ir, cap: &mut Findings) -> Vec<LoadError> {
    let issues: Vec<(&Name, &SourceFile, &IssueTrigger)> = ir
        .namespace
        .pipelines
        .iter()
        .filter_map(|(name, defined)| match &defined.value.trigger.on {
            TriggerOn::Issue(trigger) => Some((name, &defined.file, trigger)),
            _ => None,
        })
        .collect();
    let mut errors = Vec::new();
    for (at, (first, first_file, mine)) in issues.iter().enumerate() {
        if cap.is_full() {
            break;
        }
        for (second, second_file, theirs) in &issues[at + 1..] {
            let (code, why) = match mine.precedence(theirs) {
                Precedence::Ambiguous => (
                    LoadErrorCode::AmbiguousTrigger,
                    "neither label set strictly contains the other, and they are not equal \
                     triggers",
                ),
                Precedence::Equal => (
                    LoadErrorCode::DuplicateTrigger,
                    "they have the same labels and trust",
                ),
                Precedence::Unrelated | Precedence::Wins | Precedence::Loses => continue,
            };
            if cap.is_full() {
                break;
            }
            cap.push(
                &mut errors,
                LoadError::new(
                    code,
                    (*first_file).clone(),
                    format!(
                        "the issue triggers of `{first}` and `{second}` on type `{}` clash: {why}",
                        mine.type_
                    ),
                )
                .with_entry(EntryRef::new(EntryCategory::Pipeline, first.as_str()))
                .with_call_path(CallPath(vec![(*first).clone()]))
                .with_related(vec![(
                    (*second_file).clone(),
                    CallPath(vec![(*second).clone()]),
                )]),
            );
        }
    }
    errors
}

/// Whether `trigger` is a `pr` trigger holding a check event.
fn takes_check_events(trigger: &Trigger) -> bool {
    matches!(&trigger.on, TriggerOn::Pr(pr) if pr.events.iter().any(|e| e.class() == PrEventClass::Check))
}

/// The `check.name` of every occurrence in `found` whose pipeline's trigger takes no check
/// events.
fn check_names<'a>(ir: &Ir, found: &[Occurrence<'a>]) -> BTreeSet<&'a CheckName> {
    found
        .iter()
        .filter(|o| {
            ir.namespace
                .pipelines
                .get(o.pipeline)
                .is_some_and(|defined| !takes_check_events(&defined.value.trigger))
        })
        .filter_map(|o| o.site.check.as_ref().map(|check| &check.name))
        .collect()
}

/// What is wrong with the keys of `pr`, one reason per broken rule.
fn key_problems(pr: &PrTrigger) -> Vec<String> {
    let classes: BTreeSet<PrEventClass> = pr.events.iter().map(|e| e.class()).collect();
    let checks = classes.contains(&PrEventClass::Check);
    let clicked = pr.events.contains(&PrEvent::RequestedAction);
    let mut problems = Vec::new();
    if classes.len() > 1 {
        let names: Vec<&str> = classes.iter().map(|class| class.as_str()).collect();
        problems.push(format!(
            "`events` mixes {} events, and one trigger takes one class",
            names.join(" and ")
        ));
    }
    match (checks, &pr.check) {
        (true, None) => problems.push("check events need `check`".to_owned()),
        (false, Some(_)) => problems.push("`check` stands only with check events".to_owned()),
        _ => {}
    }
    match (clicked, pr.action) {
        (true, None) => problems.push("`requested_action` needs `action`".to_owned()),
        (false, Some(_)) => {
            problems.push("`action` stands only with `requested_action`".to_owned());
        }
        _ => {}
    }
    if let Some(action @ (CheckAction::Continue | CheckAction::Accept)) = pr.action {
        problems.push(format!(
            "`action: {}` answers the review cap's human call and starts no pipeline; only \
             `rerun` does",
            action.as_str()
        ));
    }
    if checks {
        match &pr.sender {
            None => problems.push("check events need `sender`".to_owned()),
            Some(senders) if senders.contains(&Sender::Keeper) => problems.push(
                "`sender` refuses `keeper` with check events: a human clicks a check run"
                    .to_owned(),
            ),
            Some(_) => {}
        }
    }
    problems
}

/// A `trigger_keys` per broken key rule of each `pr` trigger, and an `unknown_check` per `check`
/// that no call outside the check-event pipelines carries, in pipeline name order.
fn pr_triggers(ir: &Ir, found: &[Occurrence<'_>]) -> Vec<LoadError> {
    let carried = check_names(ir, found);
    let mut errors = Vec::new();
    for (name, defined) in &ir.namespace.pipelines {
        let TriggerOn::Pr(pr) = &defined.value.trigger.on else {
            continue;
        };
        let at = |code, message: String| {
            LoadError::new(code, defined.file.clone(), message)
                .with_entry(EntryRef::new(EntryCategory::Pipeline, name.as_str()))
                .with_call_path(CallPath(vec![name.clone()]))
        };
        for problem in key_problems(pr) {
            errors.push(at(
                LoadErrorCode::TriggerKeys,
                format!("the pr trigger of `{name}`: {problem}"),
            ));
        }
        if let Some(check) = &pr.check
            && !carried.contains(check)
        {
            errors.push(at(
                LoadErrorCode::UnknownCheck,
                format!(
                    "the pr trigger of `{name}` names the check `{check}`, which no `check` key \
                     of a call outside the check-event pipelines carries"
                ),
            ));
        }
    }
    errors
}
