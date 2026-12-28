//! Phase 7: definite assignment and revision position. Every frame instance of the call-path
//! table is analysed over phase 5's resolved routing, its per-exit assigned sets are kept in the
//! assignment table ([`AssignmentTable`]), and every cross-run ref is judged in each candidate
//! origin that reaches its provider.
//!
//! A frame instance is a pipeline's call list, or a sequence instance's call list at its absolute
//! call path, a row or a held call alike. Its analysis is a forward dataflow over the call-list
//! positions, run to a fixed point, whose state holds three sets of outputs, each output an
//! absolute call path and an output name:
//!
//! - the outputs current on every path (the must-set, intersected at joins);
//! - the outputs current on some path (the may-set, joined by union);
//! - the outputs produced on some path at all, whatever their pass, which backward references
//!   read.
//!
//! A call-list position runs in the hook order of `pipelines.md` §6.2: the call site's `before`,
//! the action's `before`, the execution, the action's `after`, the call site's `after`, then
//! outcome dispatch. Its outputs join the state for its `after` hooks and its outcome chains;
//! its `before` hooks, its `on_status` handlers and its timeout chains see the state without
//! them. Required outputs join every set, optional ones the may-sets only, and an output
//! `required_when: <input>` is required only when the call site's binding of that input is
//! present on every path. A sequence call's outputs on an outcome are its callee's assigned set
//! at that exit, the declared outputs whose `from` is assigned there included. A chain's calls
//! read the state of their root and add nothing to it. A control expression acts at its chain's
//! root:
//!
//! - `skip`, in an ordinary chain, resumes after the root with the root's outputs absent; in an
//!   `exceeded` chain, and in the chains of the calls made from it, it accepts the loop and
//!   resumes after the issuing call with the state as it stands;
//! - `skip_to` jumps forward with the state, `exit` feeds the frame's assigned set for its outcome,
//!   and `stop` and `rematch` end the path;
//! - a `restart` is a backward transfer to its target, and, where the target has a `rounds` entry
//!   `from` the root, its `exceeded` chain runs with the issuing state; a `do_step` there is a
//!   backward transfer to the guarded call, and a fall-through is a forward move;
//! - a backward transfer carries its state with every current output at or below its target
//!   removed, which is §6.6's staleness: a forward reference to such an output is unassigned
//!   until its producer runs again.
//!
//! An `on_status` handler that ends in no control expression passes the status up, and so does
//! an uncaught status, so neither path goes on. A timeout chain that ends in no control expression
//! lets the wait go on. An `open_draft_pr` call reaches once both `before` hooks have fallen
//! through. An action instance's `rewind` chain runs as an own chain: its frame can be abandoned
//! at any position, so it reads with an empty must-set and every reference backward, at the outputs
//! current or produced at any position's entry or after any position's call, and its control
//! expressions and reaching points add nothing to the frame. An action's own `on_status` reads the
//! same state.
//!
//! A binding reads the frame its chain reads. A reference to an output of an earlier position,
//! or of the reader's root from its `after` hooks, its outcome chains or an `exceeded` chain
//! issued from it, is a forward reference: a required input needs it in the must-set
//! (`unassigned_input`), an optional input in the may-set (`unproduced_input`). Any other
//! reference is a backward reference, loop-carried feedback: it binds only an optional input
//! (`unassigned_input`), and needs the output produced at all on some path to the reader
//! (`unproduced_input`). A `$in.<name>` of an optional input binds only an optional input, and a
//! provider is present. Each placeholder of a template binding is read as a binding of the input
//! the template binds, and a placeholder that names nothing is `unknown_reference`. An output's
//! `required_when` that names no input of its action is `unknown_required_when`. An
//! `await_event` call produces its optional `refusal` only when an event it names carries one
//! (`builtins::may_produce`). The calls of a trigger's limit chain, and the routing chains, hooks
//! and timeouts below them, read a frame that holds nothing, so their placeholders that name a
//! call site's output are `unknown_reference`; each called action's own chains read its own
//! frame, as elsewhere. Their cross-run refs are judged with the others. A placeholder of a
//! human action's `prompt` that names no input of the action, or names a call site's output, is
//! `unknown_reference`, once per definition.
//!
//! A cross-run ref is judged in each candidate origin of phase 4 that reaches its provider: an
//! `open_draft_pr` call for `origin_run`, a `rematch` for `previous_run`. A trigger's limit chain
//! runs outside any run, so it never reaches. With no candidate left the ref is `cross_run_ref`.
//! At each reaching point, the ref's path is followed down the frames that hold the point while
//! it names the call site holding the next frame and segments remain after it, and the rest is
//! judged in the deepest such frame, at the state before that call site when the point lies in
//! its frame, and at the point's own state otherwise. A candidate in which the ref may be
//! unassigned is `cross_run_unassigned`, naming that origin.
//!
//! One call can be followed several times: once per outcome whose route reaches it, once per
//! restart that runs an `exceeded` chain holding it, and again in each pass of a frame's fixed
//! point. So what the analysis follows and copies pays from the load's budget before it is made:
//! each followed call its steps (the call, each of its outcomes, timeout steps, `rounds` entries,
//! checked bindings and placeholders and declared outputs) and the bytes of its cross-run refs,
//! before its bindings are checked; each followed restart a step; each state copied or joined a
//! unit and a unit per four outputs it holds, which [`State`] takes no copy without; each entry
//! of a chain walked a unit; each exit of
//! a sequence's frame paired with each declared output a step; and each cross-run ref a step per
//! candidate origin it is judged in and per frame visited for it. Past the budget the phase gives
//! one `expansion_too_large` at the innermost followed call, or at the sequence's path. Calls and
//! restarts open at the same time stay within [`MAX_CALL_DEPTH`]; past it the phase gives one
//! `nested_too_deep`, so a chain of guards that restart one another is refused as nested calls
//! are. Outputs are shared between the sets that hold them, and each frame keeps one joined state
//! per target position and per child frame its reaching points lie in, so the analysis repeats no
//! copy of its own.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use super::driver::Ir;
use super::expand::ExpandedCall;
use super::limits::{Budget, Findings, MAX_CALL_DEPTH, OUTPUTS_PER_UNIT, STEP, Work, size};
use super::origins::Origins;
use super::resolve::{child_path, site_name};
use super::routing::{RouteSource, Routing};
use super::{EntryCategory, EntryRef, LoadContext, LoadError, LoadErrorCode, SourceFile, walk};
use crate::pipeline::action::{Action, ActionImpl, InputDecl, OutputDecl};
use crate::pipeline::builtins::{self, BuiltinSignature, Inputs};
use crate::pipeline::call::{CallSite, Chain, ChainEntry};
use crate::pipeline::interpolation::{PlaceholderRef, Segment};
use crate::pipeline::refs::{
    ArtefactRef, CallPath, CrossRunRef, InputBinding, ParamArg, ParamValue,
};
use crate::pipeline::scalar::{Name, Outcome};

/// The assignment table: every analysed frame instance's assigned sets and reads, by its
/// absolute call path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct AssignmentTable {
    /// Each frame instance, by its absolute call path: a pipeline's name, or a sequence call's
    /// path. Held instances of one sequence at one path, such as two chain calls of it under one
    /// root, share an entry that joins them: an exit's sets hold what every instance reaching
    /// that exit assigns, and the reads and reaching flags are those of any.
    pub frames: BTreeMap<CallPath, FrameAssignment>,
}

/// One frame instance's analysis.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FrameAssignment {
    /// The assigned set at each exit outcome some path reaches, `done` included.
    pub exits: BTreeMap<Outcome, ExitSet>,
    /// Whether some path of the frame, or of a frame it calls, reaches an `open_draft_pr` call.
    pub reaches_open_draft_pr: bool,
    /// Whether some path of the frame, or of a frame it calls, reaches a `rematch`.
    pub reaches_rematch: bool,
    /// Every artefact reference a binding or a template placeholder of the frame reads.
    pub reads: Vec<BindingRead>,
    /// The sequence's declared outputs that some instance at this path requires, at its call
    /// site, but leaves unassigned on some path to `done`: a required output, or one whose
    /// `required_when` input the call site binds, whose `from` is not assigned there, or which
    /// has no `from`. Empty for a pipeline, and for an instance that never reaches `done`.
    pub unassigned_on_done: BTreeSet<Name>,
}

impl FrameAssignment {
    /// Joins `other`, another instance at the same call path, into `self`: an exit's assigned
    /// sets are intersected where both reach it and kept where one does, the reaching flags are
    /// joined, and the reads and the outputs left unassigned on `done` are merged.
    fn join(&mut self, other: FrameAssignment) {
        for (outcome, set) in other.exits {
            match self.exits.get_mut(&outcome) {
                Some(mine) => {
                    mine.produced.retain(|output| set.produced.contains(output));
                    mine.declared.retain(|name| set.declared.contains(name));
                }
                None => {
                    self.exits.insert(outcome, set);
                }
            }
        }
        self.reaches_open_draft_pr |= other.reaches_open_draft_pr;
        self.reaches_rematch |= other.reaches_rematch;
        self.unassigned_on_done.extend(other.unassigned_on_done);
        for read in other.reads {
            if !self.reads.contains(&read) {
                self.reads.push(read);
            }
        }
    }
}

/// The outputs assigned on every path to one exit of a frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExitSet {
    /// Every output current on every path to the exit, by its producer's absolute call path,
    /// those of the frames called from the call list included. Each output is shared with every
    /// other set that holds it.
    pub produced: BTreeSet<Arc<(CallPath, Name)>>,
    /// The sequence's declared outputs whose `from` is in `produced`.
    pub declared: BTreeSet<Name>,
}

/// An artefact reference read by a binding.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct BindingRead {
    /// The call that binds it.
    pub reader: CallPath,
    /// The input it binds.
    pub input: Name,
    /// The reference.
    pub reference: ArtefactRef,
    /// Its revision position.
    pub direction: Direction,
}

/// Where a reference's producer runs relative to its reader in the reader's pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// The producer runs first: the reference reads a current revision.
    Forward,
    /// The reader runs first: loop-carried feedback, the latest valid revision.
    Backward,
}

/// An output: its producer's absolute call path and its name, shared by every set that holds it.
type Output = Arc<(CallPath, Name)>;

/// The dataflow state at one point of a frame. It is never cloned: every copy goes through
/// [`State::copy`] and the other methods that pay from the budget first.
#[derive(Debug, Default, PartialEq, Eq)]
struct State {
    /// Current on every path.
    must: BTreeSet<Output>,
    /// Current on some path.
    may: BTreeSet<Output>,
    /// Produced on some path, in any pass.
    produced: BTreeSet<Output>,
}

impl State {
    /// The units a copy of the state pays: one, and one per four outputs it holds.
    fn price(&self) -> u64 {
        let outputs = (self.must.len() + self.may.len() + self.produced.len()) as u64;
        1 + outputs / OUTPUTS_PER_UNIT
    }

    /// A copy of the state; `None` when the budget refuses it.
    fn copy(&self, budget: &mut Budget) -> Option<State> {
        budget.spend(self.price()).then(|| State {
            must: self.must.clone(),
            may: self.may.clone(),
            produced: self.produced.clone(),
        })
    }

    /// Joins `other` into `self`; whether `self` changed, `None` when the budget refuses it.
    fn join(&mut self, other: &State, budget: &mut Budget) -> Option<bool> {
        if !budget.spend(other.price()) {
            return None;
        }
        if self == other {
            return Some(false);
        }
        let before = (self.must.len(), self.may.len(), self.produced.len());
        self.must.retain(|output| other.must.contains(output));
        self.may.extend(other.may.iter().cloned());
        self.produced.extend(other.produced.iter().cloned());
        Some(before != (self.must.len(), self.may.len(), self.produced.len()))
    }

    /// Adds `other`'s current and produced outputs to the may-sets, leaving the must-set;
    /// `false` when the budget refuses it.
    fn absorb(&mut self, other: &State, budget: &mut Budget) -> bool {
        if !budget.spend(other.price()) {
            return false;
        }
        self.may.extend(other.may.iter().cloned());
        self.produced.extend(other.produced.iter().cloned());
        true
    }

    /// The state with `outputs` added; `None` when the budget refuses it.
    fn with(&self, outputs: &State, budget: &mut Budget) -> Option<State> {
        let mut state = self.copy(budget)?;
        if !budget.spend(outputs.price()) {
            return None;
        }
        state.must.extend(outputs.must.iter().cloned());
        state.may.extend(outputs.may.iter().cloned());
        state.produced.extend(outputs.produced.iter().cloned());
        Some(state)
    }

    /// The state with every current output below `frame` under one of `sites` removed; `None`
    /// when the budget refuses it.
    fn without(
        &self,
        frame: &CallPath,
        sites: &BTreeSet<&Name>,
        budget: &mut Budget,
    ) -> Option<State> {
        let under = |output: &Output| {
            let (path, _) = &**output;
            path.0.len() > frame.0.len()
                && path.0.starts_with(&frame.0)
                && sites.contains(&path.0[frame.0.len()])
        };
        let mut state = self.copy(budget)?;
        state.must.retain(|output| !under(output));
        state.may.retain(|output| !under(output));
        Some(state)
    }
}

/// Joins `state` into `slot`; whether the slot changed, `None` when the budget refuses it.
fn join_into(slot: &mut Option<State>, state: &State, budget: &mut Budget) -> Option<bool> {
    match slot {
        Some(current) => current.join(state, budget),
        None => {
            *slot = Some(state.copy(budget)?);
            Some(true)
        }
    }
}

/// Joins `state` into the entry `key` of `map`; whether it changed, `None` when the budget
/// refuses it.
fn join_at<K: Ord>(
    map: &mut BTreeMap<K, State>,
    key: K,
    state: &State,
    budget: &mut Budget,
) -> Option<bool> {
    match map.get_mut(&key) {
        Some(current) => current.join(state, budget),
        None => {
            map.insert(key, state.copy(budget)?);
            Some(true)
        }
    }
}

/// The two provider points a frame may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reaching {
    OpenDraftPr = 0,
    Rematch = 1,
}

/// The points of a frame that reach one provider point: for each child frame a point lies in,
/// `None` for a point of the frame itself, the outputs current on every such point, intersected.
type Points = BTreeMap<Option<usize>, BTreeSet<Output>>;

/// One analysed frame instance.
#[derive(Debug)]
struct Analysed {
    path: CallPath,
    exits: BTreeMap<Outcome, State>,
    points: [Points; 2],
    /// Every output current or produced at some state the frame can be abandoned at: a
    /// position's entry, or the state after its call. Its must-set is empty.
    abandoned: State,
}

/// Where a reader sits in the call list its references read: the root's index, and whether the
/// root's own outputs are produced there.
#[derive(Debug, Clone, Copy)]
struct Anchor {
    index: usize,
    after: bool,
}

/// The frame a chain's references read: its path, call list and inputs, the state there, and
/// where the reader sits.
#[derive(Debug, Clone, Copy)]
struct Reading<'c, 'a> {
    path: &'c CallPath,
    calls: &'a [CallSite],
    inputs: Option<&'a BTreeMap<Name, InputDecl>>,
    state: &'c State,
    anchor: Anchor,
}

/// Where a chain is written: the file and entry that hold it, its holder's path, and the held
/// calls its namespace calls are found in.
#[derive(Debug, Clone, Copy)]
struct Place<'c, 'a> {
    file: &'c SourceFile,
    entry: &'c EntryRef,
    prefix: &'c CallPath,
    held: &'a [ExpandedCall],
}

/// A chain's context: the root position its control expressions act at, the guarded call of the
/// `exceeded` chain it is in, the frame it reads, the state its control expressions carry, and
/// where it is written.
#[derive(Debug, Clone, Copy)]
struct Cx<'c, 'a> {
    root: usize,
    guarded: Option<usize>,
    read: Reading<'c, 'a>,
    flow: &'c State,
    place: Place<'c, 'a>,
}

/// Which of an action's own chains runs.
#[derive(Debug, Clone, Copy)]
enum Own<'o> {
    Before,
    After,
    Outcome(&'o Outcome),
    Status,
    Rewind,
}

/// What a call calls.
#[derive(Debug, Clone, Copy)]
enum Callee<'a> {
    Builtin(&'static BuiltinSignature),
    Instance(&'a Action),
    Definition(&'a Action),
    Unknown,
}

/// A cross-run ref read by a binding, judged once every pipeline is analysed.
#[derive(Debug, Clone)]
struct CrossRead {
    file: SourceFile,
    entry: EntryRef,
    reader: CallPath,
    input: Name,
    provider: Name,
    reference: CrossRunRef,
}

/// The analysis of one frame in progress: among the rest, the file and entry that hold its call
/// site, the one state joined so far at each target position, and the reads with a set of them.
struct FrameCx<'a> {
    path: CallPath,
    file: &'a SourceFile,
    entry: EntryRef,
    calls: &'a [CallSite],
    inputs: Option<&'a BTreeMap<Name, InputDecl>>,
    sites: Vec<Option<&'a ExpandedCall>>,
    checking: bool,
    gotos: BTreeMap<usize, State>,
    exits: BTreeMap<Outcome, State>,
    reads: Vec<BindingRead>,
    seen_reads: HashSet<BindingRead>,
    points: [Points; 2],
    restarts: Vec<(usize, usize)>,
    abandoned: State,
}

impl<'a> FrameCx<'a> {
    /// The analysis of the frame at `path` over `calls`, its call site written in `entry` of
    /// `file`, with nothing found yet.
    fn new(
        path: CallPath,
        file: &'a SourceFile,
        entry: EntryRef,
        calls: &'a [CallSite],
        inputs: Option<&'a BTreeMap<Name, InputDecl>>,
        sites: Vec<Option<&'a ExpandedCall>>,
    ) -> FrameCx<'a> {
        FrameCx {
            path,
            file,
            entry,
            calls,
            inputs,
            sites,
            checking: false,
            gotos: BTreeMap::new(),
            exits: BTreeMap::new(),
            reads: Vec::new(),
            seen_reads: HashSet::new(),
            points: [BTreeMap::new(), BTreeMap::new()],
            restarts: Vec::new(),
            abandoned: State::default(),
        }
    }
}

/// Phase 7: fills `ir.assignment`, and returns every error the assignment checks find.
pub(super) fn assignment(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let budget = std::mem::take(&mut ir.budget);
    let cap = std::mem::take(&mut ir.findings);
    let (table, errors, budget, cap, limit) = {
        let ir = &*ir;
        let mut analyser = Analyser {
            ir,
            frames: Vec::new(),
            memo: HashMap::new(),
            errors: Vec::new(),
            seen: HashSet::new(),
            cross: Vec::new(),
            table: AssignmentTable::default(),
            budget,
            cap,
            limit: None,
            halted: false,
            open: 0,
        };
        analyser.required_when();
        analyser.prompts();
        let mut roots = BTreeMap::new();
        for (name, defined) in &ir.namespace.pipelines {
            if analyser.halted {
                break;
            }
            let root = CallPath(vec![name.clone()]);
            let sites = defined
                .value
                .calls
                .iter()
                .map(|site| ir.table.rows.get(&child_path(&root, site)))
                .collect();
            let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
            let fx = FrameCx::new(
                root,
                &defined.file,
                entry,
                &defined.value.calls,
                None,
                sites,
            );
            let id = analyser.frame(fx, None);
            roots.insert(name.clone(), id);
            if let Some(held) = ir.table.held.get(name) {
                analyser.limit_sequences(held);
            }
            if let Some(limit) = &defined.value.trigger.limit {
                let held = ir.table.held.get(name).map_or(&[][..], Vec::as_slice);
                analyser.limit_bindings(name, &defined.file, &limit.exceeded, held);
            }
        }
        if !analyser.halted {
            analyser.cross_run(&roots);
        }
        let limit = analyser.limit.take();
        let halted = analyser.halted;
        (
            analyser.table,
            (!halted).then_some(analyser.errors),
            analyser.budget,
            analyser.cap,
            limit,
        )
    };
    ir.budget = budget;
    ir.findings = cap;
    match errors {
        Some(errors) => {
            ir.assignment = table;
            errors
        }
        None => limit.into_iter().collect(),
    }
}

/// The index in `calls` of the call site named `name`.
fn position(calls: &[CallSite], name: &Name) -> Option<usize> {
    calls.iter().position(|site| site_name(site) == name)
}

/// `path`, then `name`.
fn below(path: &CallPath, name: &Name) -> CallPath {
    let mut path = path.clone();
    path.0.push(name.clone());
    path
}

/// The held call of `held` at `path` with the call site `site`.
fn find<'a>(
    held: &'a [ExpandedCall],
    path: &CallPath,
    site: &CallSite,
) -> Option<&'a ExpandedCall> {
    held.iter()
        .find(|call| call.path == *path && call.site == *site)
}

/// The literal text of a call site's value for `param`, when it gives one.
fn literal<'s>(site: &'s CallSite, param: &str) -> Option<&'s str> {
    site.params
        .iter()
        .find(|(name, _)| name.as_str() == param)
        .and_then(|(_, value)| match value {
            ParamArg::Text(ParamValue::Value(text)) => Some(text.as_str()),
            _ => None,
        })
}

/// The analyser: the IR, every frame analysed so far, what it found, what the load has spent,
/// the calls and restarts open, and the limit passed, after which it returns at once.
struct Analyser<'a> {
    ir: &'a Ir,
    frames: Vec<Analysed>,
    memo: HashMap<usize, usize>,
    errors: Vec<LoadError>,
    /// The errors found, to look them up.
    seen: HashSet<LoadError>,
    cross: Vec<CrossRead>,
    table: AssignmentTable,
    budget: Budget,
    cap: Findings,
    /// The `expansion_too_large` or `nested_too_deep` that stopped the analysis.
    limit: Option<LoadError>,
    halted: bool,
    /// The calls and restarts open.
    open: usize,
}

impl<'a> Analyser<'a> {
    /// Adds `error` unless an equal one is there, while the phase's findings have room.
    fn error(&mut self, error: LoadError) {
        if self.seen.contains(&error) || !self.cap.admit(&error) {
            return;
        }
        self.seen.insert(error.clone());
        self.errors.push(error);
    }

    /// Stops the analysis at `path`, written in `entry` of `file`: with `expansion_too_large`
    /// when the budget is spent, else with `nested_too_deep`; the first stop is kept.
    fn halt(&mut self, file: &SourceFile, entry: &EntryRef, path: &CallPath) {
        if self.halted {
            return;
        }
        self.halted = true;
        self.limit = if self.budget.is_spent() {
            self.budget
                .refusal(Work::CheckingAssignment, file, Some(entry), path)
        } else {
            Some(
                LoadError::new(
                    LoadErrorCode::NestedTooDeep,
                    file.clone(),
                    format!(
                        "more than {MAX_CALL_DEPTH} calls and restarts are open at once while \
                         checking assignment"
                    ),
                )
                .with_entry(entry.clone())
                .with_call_path(path.clone()),
            )
        };
    }

    /// Pays `units`, or stops the analysis at `path` of `entry` in `file`; whether they fit.
    fn spend(&mut self, units: u64, file: &SourceFile, entry: &EntryRef, path: &CallPath) -> bool {
        if self.halted {
            return false;
        }
        if self.budget.spend(units) {
            return true;
        }
        self.halt(file, entry, path);
        false
    }

    /// Opens a call or a restart at `path`, or stops the analysis when more than
    /// [`MAX_CALL_DEPTH`] would be open; whether it opened.
    fn enter(&mut self, file: &SourceFile, entry: &EntryRef, path: &CallPath) -> bool {
        if self.halted {
            return false;
        }
        if self.open >= MAX_CALL_DEPTH {
            self.halt(file, entry, path);
            return false;
        }
        self.open += 1;
        true
    }

    /// Refuses, once per definition, an output whose `required_when` names no input of its
    /// action.
    fn required_when(&mut self) {
        let ir = self.ir;
        for (name, defined) in &ir.namespace.actions {
            for (output, decl) in &defined.value.outputs {
                let Some(input) = &decl.required_when else {
                    continue;
                };
                if defined.value.inputs.contains_key(input) {
                    continue;
                }
                self.error(
                    LoadError::new(
                        LoadErrorCode::UnknownRequiredWhen,
                        defined.file.clone(),
                        format!(
                            "the output `{output}` of `{name}` is `required_when: {input}`, but \
                             `{name}` declares no input `{input}`"
                        ),
                    )
                    .with_entry(EntryRef::new(EntryCategory::Action, name.as_str())),
                );
            }
        }
    }

    /// Refuses, once per definition, a placeholder of a human action's `prompt` that names
    /// nothing its frame holds: an input the action does not declare, or an artefact reference,
    /// since an action's own frame holds no call list.
    fn prompts(&mut self) {
        let ir = self.ir;
        for (name, defined) in &ir.namespace.actions {
            let ActionImpl::Human { prompt, .. } = &defined.value.impl_ else {
                continue;
            };
            for segment in &prompt.0 {
                let named = match segment {
                    Segment::Placeholder(PlaceholderRef::Input(input)) => {
                        if defined.value.inputs.contains_key(&input.0) {
                            continue;
                        }
                        format!("`{{{input}}}` names no input of `{name}`")
                    }
                    Segment::Placeholder(PlaceholderRef::Artefact(reference)) => format!(
                        "`{{{reference}}}` names a call site's output, but a prompt reads only \
                         `{name}`'s inputs"
                    ),
                    Segment::Placeholder(PlaceholderRef::Param(_)) | Segment::Text(_) => continue,
                };
                self.error(
                    LoadError::new(
                        LoadErrorCode::UnknownReference,
                        defined.file.clone(),
                        format!("the prompt's placeholder {named}"),
                    )
                    .with_entry(EntryRef::new(EntryCategory::Action, name.as_str())),
                );
            }
        }
    }

    /// Runs the calls of the pipeline `name`'s limit chain `chain` in a frame that holds
    /// nothing, with their routing chains, hooks, timeouts and their instances' own chains, on a
    /// throwaway frame whose paths and reaching points are discarded: their cross-run refs are
    /// judged with the others, and their placeholders that name a call site's output are
    /// refused.
    fn limit_bindings(
        &mut self,
        name: &Name,
        file: &'a SourceFile,
        chain: &'a Chain,
        held: &'a [ExpandedCall],
    ) {
        let root = CallPath(vec![name.clone()]);
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        let empty = State::default();
        let mut fx = FrameCx::new(root.clone(), file, entry.clone(), &[], None, Vec::new());
        fx.checking = true;
        let cx = Cx {
            root: 0,
            guarded: None,
            read: Reading {
                path: &root,
                calls: &[],
                inputs: None,
                state: &empty,
                anchor: Anchor {
                    index: 0,
                    after: false,
                },
            },
            flow: &empty,
            place: Place {
                file,
                entry: &entry,
                prefix: &root,
                held,
            },
        };
        for link in &chain.0 {
            let ChainEntry::Call(site) = link else {
                continue;
            };
            if self.halted {
                return;
            }
            let path = child_path(&root, site);
            let expanded = find(held, &path, site);
            let callee = self.callee(site, expanded);
            self.invoke(&mut fx, &cx, site, &path, expanded, callee, false);
        }
    }

    /// Analyses the frames of the sequences a trigger's limit chain calls, at any depth.
    fn limit_sequences(&mut self, held: &'a [ExpandedCall]) {
        for call in held {
            if self.halted {
                return;
            }
            if let Some(action) = &call.action {
                self.sequence(call, action);
            }
            self.limit_sequences(&call.held);
        }
    }

    /// What `site` calls, `expanded` being its expanded call when it has one.
    fn callee(&self, site: &CallSite, expanded: Option<&'a ExpandedCall>) -> Callee<'a> {
        if let Some(action) = expanded.and_then(|call| call.action.as_ref()) {
            return Callee::Instance(action);
        }
        if let Some(defined) = self.ir.namespace.actions.get(&site.call) {
            return Callee::Definition(&defined.value);
        }
        match builtins::signature(site.call.as_str()) {
            Some(signature) => Callee::Builtin(signature),
            None => Callee::Unknown,
        }
    }

    /// The frame id of `call`, analysing it the first time; `None` unless `action`, its
    /// instance, is a sequence.
    fn sequence(&mut self, call: &'a ExpandedCall, action: &'a Action) -> Option<usize> {
        let ActionImpl::Sequence { calls } = &action.impl_ else {
            return None;
        };
        let key = std::ptr::from_ref(call) as usize;
        if let Some(id) = self.memo.get(&key) {
            return Some(*id);
        }
        let sites = calls
            .iter()
            .map(|site| walk::list_site(self.ir, call, &child_path(&call.path, site), site))
            .collect();
        let fx = FrameCx::new(
            call.path.clone(),
            &call.file,
            call.entry.clone(),
            calls,
            Some(&action.inputs),
            sites,
        );
        let id = self.frame(fx, Some(&action.outputs));
        self.memo.insert(key, id);
        Some(id)
    }

    /// Analyses the frame of `fx`, to a fixed point and then once more checking, and records it
    /// in the table; its id. Each exit paired with each of the sequence's declared `outputs`
    /// pays a step.
    fn frame(
        &mut self,
        mut fx: FrameCx<'a>,
        outputs: Option<&'a BTreeMap<Name, OutputDecl>>,
    ) -> usize {
        let count = fx.calls.len();
        let mut entries: Vec<Option<State>> = (0..count).map(|_| None).collect();
        if count > 0 {
            entries[0] = Some(State::default());
        }
        let mut work: BTreeSet<usize> = (0..count.min(1)).collect();
        while let Some(index) = work.pop_first() {
            if self.halted {
                break;
            }
            let Some(entry) = entries[index].take() else {
                continue;
            };
            fx.gotos.clear();
            self.position(&mut fx, index, &entry);
            entries[index] = Some(entry);
            for (target, state) in std::mem::take(&mut fx.gotos) {
                if target >= count {
                    continue;
                }
                match join_into(&mut entries[target], &state, &mut self.budget) {
                    Some(true) => {
                        work.insert(target);
                    }
                    Some(false) => {}
                    None => self.halt(fx.file, &fx.entry, &fx.path),
                }
            }
        }
        fx.checking = true;
        let done = Outcome::parse("done").expect("`done` is an outcome");
        if count == 0 {
            fx.exits.insert(done.clone(), State::default());
        }
        for (index, entry) in entries.iter().enumerate() {
            if self.halted {
                break;
            }
            let Some(entry) = entry else {
                continue;
            };
            if !fx.abandoned.absorb(entry, &mut self.budget) {
                self.halt(fx.file, &fx.entry, &fx.path);
                break;
            }
            fx.gotos.clear();
            self.position(&mut fx, index, entry);
            for (target, state) in std::mem::take(&mut fx.gotos) {
                if target >= count
                    && join_at(&mut fx.exits, done.clone(), &state, &mut self.budget).is_none()
                {
                    self.halt(fx.file, &fx.entry, &fx.path);
                }
            }
        }
        let declared_count = outputs.map_or(0, BTreeMap::len) as u64;
        let pairs = STEP
            .saturating_mul(fx.exits.len() as u64)
            .saturating_mul(declared_count);
        if !self.halted {
            self.spend(pairs, fx.file, &fx.entry, &fx.path.clone());
        }
        if self.halted {
            self.frames.push(Analysed {
                path: fx.path,
                exits: BTreeMap::new(),
                points: [BTreeMap::new(), BTreeMap::new()],
                abandoned: State::default(),
            });
            return self.frames.len() - 1;
        }
        let mut exits = BTreeMap::new();
        for (outcome, state) in &fx.exits {
            if !self.budget.spend(state.price()) {
                self.halt(fx.file, &fx.entry, &fx.path);
                break;
            }
            let declared = outputs
                .into_iter()
                .flatten()
                .filter(|(_, decl)| {
                    decl.from.as_ref().is_some_and(|from| {
                        state
                            .must
                            .contains(&(below(&fx.path, &from.call), from.output.clone()))
                    })
                })
                .map(|(name, _)| name.clone())
                .collect();
            let set = ExitSet {
                produced: state.must.clone(),
                declared,
            };
            exits.insert(outcome.clone(), set);
        }
        let assignment = FrameAssignment {
            exits,
            reaches_open_draft_pr: !fx.points[Reaching::OpenDraftPr as usize].is_empty(),
            reaches_rematch: !fx.points[Reaching::Rematch as usize].is_empty(),
            reads: fx.reads,
            unassigned_on_done: BTreeSet::new(),
        };
        match self.table.frames.get_mut(&fx.path) {
            Some(shared) => shared.join(assignment),
            None => {
                self.table.frames.insert(fx.path.clone(), assignment);
            }
        }
        self.frames.push(Analysed {
            path: fx.path,
            exits: fx.exits,
            points: fx.points,
            abandoned: fx.abandoned,
        });
        self.frames.len() - 1
    }

    /// Joins `state` into the one state at `target` of `fx`, or stops the analysis at `at`, the
    /// call that transfers there or the frame, when the budget refuses it.
    fn goto(
        &mut self,
        fx: &mut FrameCx<'a>,
        target: usize,
        state: &State,
        at: Option<Place<'_, 'a>>,
    ) {
        if self.halted {
            return;
        }
        if join_at(&mut fx.gotos, target, state, &mut self.budget).is_none() {
            match at {
                Some(place) => self.halt(place.file, place.entry, place.prefix),
                None => self.halt(fx.file, &fx.entry, &fx.path.clone()),
            }
        }
    }

    /// Runs the call-list position `index` of `fx` from the state `entry`.
    fn position(&mut self, fx: &mut FrameCx<'a>, index: usize, entry: &State) {
        let calls = fx.calls;
        let site = &calls[index];
        let Some(expanded) = fx.sites[index] else {
            self.goto(fx, index + 1, entry, None);
            return;
        };
        let frame = fx.path.clone();
        let callee = self.callee(site, Some(expanded));
        let cx = Cx {
            root: index,
            guarded: None,
            read: Reading {
                path: &frame,
                calls,
                inputs: fx.inputs,
                state: entry,
                anchor: Anchor {
                    index,
                    after: false,
                },
            },
            flow: entry,
            place: Place {
                file: &expanded.file,
                entry: &expanded.entry,
                prefix: &frame,
                held: &expanded.held,
            },
        };
        if let Some(state) =
            self.invoke(fx, &cx, site, &expanded.path, Some(expanded), callee, true)
        {
            let at = Place {
                prefix: &expanded.path,
                ..cx.place
            };
            self.goto(fx, index + 1, &state, Some(at));
        }
    }

    /// The outputs of the call-list call `site` at `path`, calling the non-sequence `callee`,
    /// from `entry`: `required_when` resolved against the call site's bindings there.
    fn outputs(
        &self,
        site: &CallSite,
        path: &CallPath,
        callee: Callee<'a>,
        cx: &Cx<'_, 'a>,
    ) -> State {
        let mut outputs = State::default();
        let mut add = |name: &str, required: bool| {
            let Ok(name) = Name::parse(name) else {
                return;
            };
            let output = Arc::new((path.clone(), name));
            if required {
                outputs.must.insert(output.clone());
            }
            outputs.may.insert(output.clone());
            outputs.produced.insert(output);
        };
        match callee {
            Callee::Builtin(signature) => {
                for output in signature.outputs {
                    if builtins::may_produce(signature, output, &site.params) {
                        add(output.name, !output.optional);
                    }
                }
            }
            Callee::Instance(action) | Callee::Definition(action) => {
                for (name, decl) in &action.outputs {
                    let required = !decl.optional
                        && decl
                            .required_when
                            .as_ref()
                            .is_none_or(|input| self.bound(site, input, cx));
                    add(name.as_str(), required);
                }
            }
            Callee::Unknown => {}
        }
        outputs
    }

    /// Whether `site` binds `input` to a source present on every path to it.
    fn bound(&self, site: &CallSite, input: &Name, cx: &Cx<'_, 'a>) -> bool {
        match site.with.get(input) {
            Some(InputBinding::Artefact(reference)) => {
                let read = &cx.read;
                position(read.calls, &reference.call).is_some_and(|at| {
                    at < read.anchor.index
                        && read.state.must.contains(&(
                            below(read.path, &reference.call),
                            reference.output.clone(),
                        ))
                })
            }
            Some(InputBinding::Input(reference)) => {
                read_input(cx.read.inputs, &reference.0) == Some(true)
            }
            Some(InputBinding::Provider(_) | InputBinding::Template(_)) => true,
            Some(InputBinding::Param(_)) | None => false,
        }
    }

    /// Records in the table entry of the sequence instance `child`, called at `site` in `cx`,
    /// each declared output of `action` that the call requires but that some path to the
    /// instance's `done` leaves unassigned; nothing when no path reaches `done`.
    fn unassigned_on_done(
        &mut self,
        child: usize,
        site: &CallSite,
        action: &'a Action,
        cx: &Cx<'_, 'a>,
    ) {
        let done = Outcome::parse("done").expect("`done` is an outcome");
        let frame = &self.frames[child];
        let Some(exit) = frame.exits.get(&done) else {
            return;
        };
        let missing: BTreeSet<Name> = action
            .outputs
            .iter()
            .filter(|(_, decl)| {
                !decl.optional
                    && decl
                        .required_when
                        .as_ref()
                        .is_none_or(|input| self.bound(site, input, cx))
            })
            .filter(|(_, decl)| {
                decl.from.as_ref().is_none_or(|from| {
                    !exit
                        .must
                        .contains(&(below(&frame.path, &from.call), from.output.clone()))
                })
            })
            .map(|(name, _)| name.clone())
            .collect();
        if missing.is_empty() {
            return;
        }
        let path = frame.path.clone();
        self.table
            .frames
            .entry(path)
            .or_default()
            .unassigned_on_done
            .extend(missing);
    }

    /// The steps a followed call pays: the call, each of its outcomes, its timeout steps and
    /// `rounds` entries, and each output it declares; and, when its bindings are `checking`,
    /// each binding and placeholder and the bytes of each cross-run ref it binds.
    fn call_units(
        &self,
        site: &CallSite,
        routing: Option<&Routing>,
        callee: Callee<'a>,
        checking: bool,
    ) -> u64 {
        let outcomes = routing.map_or(0, |routing| routing.outcomes.len());
        let mut checked = 0usize;
        let mut cross: u64 = 0;
        for binding in site.with.values().filter(|_| checking) {
            checked += 1;
            match binding {
                InputBinding::Template(template) => {
                    checked += template
                        .0
                        .iter()
                        .filter(|segment| matches!(segment, Segment::Placeholder(_)))
                        .count();
                }
                InputBinding::Provider(provider) => {
                    if let Some(reference) = &provider.reference {
                        cross = cross.saturating_add(size(reference));
                    }
                }
                _ => {}
            }
        }
        let declared = match callee {
            Callee::Builtin(signature) => signature.outputs.len(),
            Callee::Instance(action) | Callee::Definition(action) => action.outputs.len(),
            Callee::Unknown => 0,
        };
        let steps = 1 + outcomes + site.timeouts.len() + site.rounds.len() + checked + declared;
        STEP.saturating_mul(steps as u64).saturating_add(cross)
    }

    /// Runs the call `site` at `path` in the context `cx`, as a call-list position when `root`
    /// is true and as a chain call otherwise: its hooks, its bindings, its execution, its own
    /// chains and its routing. The states of its outcome chains that fall through, joined;
    /// `None` when none does, and once the analysis stopped. The call pays its steps before its
    /// bindings are checked, and opens one level of [`MAX_CALL_DEPTH`] while it runs.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one part of the call's context the analysis reads"
    )]
    fn invoke(
        &mut self,
        fx: &mut FrameCx<'a>,
        cx: &Cx<'_, 'a>,
        site: &'a CallSite,
        path: &CallPath,
        expanded: Option<&'a ExpandedCall>,
        callee: Callee<'a>,
        root: bool,
    ) -> Option<State> {
        let place = Place {
            file: expanded.map_or(cx.place.file, |call| &call.file),
            entry: expanded.map_or(cx.place.entry, |call| &call.entry),
            prefix: path,
            held: expanded.map_or(cx.place.held, |call| &call.held),
        };
        let routing = self
            .ir
            .routing
            .entries(path, site)
            .next()
            .map(|call| &call.routing);
        let units = self.call_units(site, routing, callee, fx.checking);
        if !self.spend(units, place.file, place.entry, path) {
            return None;
        }
        if !self.enter(place.file, place.entry, path) {
            return None;
        }
        let through = self.run(fx, cx, place, site, path, expanded, callee, routing, root);
        self.open -= 1;
        if self.halted { None } else { through }
    }

    /// The body of [`Analyser::invoke`], once the call is paid for and open.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one part of the call's context the analysis reads"
    )]
    fn run(
        &mut self,
        fx: &mut FrameCx<'a>,
        cx: &Cx<'_, 'a>,
        place: Place<'_, 'a>,
        site: &'a CallSite,
        path: &CallPath,
        expanded: Option<&'a ExpandedCall>,
        callee: Callee<'a>,
        routing: Option<&'a Routing>,
        root: bool,
    ) -> Option<State> {
        let at = Cx { place, ..*cx };
        self.bindings(fx, &at, site, path, callee);
        let instance = match callee {
            Callee::Instance(action) => Some(action),
            _ => None,
        };
        let child = match (expanded, instance) {
            (Some(call), Some(action)) => self.sequence(call, action),
            _ => None,
        };
        if self.halted {
            return None;
        }
        if let (Some(child), Some(action), true) = (child, instance, fx.checking) {
            self.unassigned_on_done(child, site, action, cx);
        }
        if let Some(child) = child {
            for reaching in [Reaching::OpenDraftPr, Reaching::Rematch] {
                if !self.frames[child].points[reaching as usize].is_empty() {
                    self.point(fx, reaching, cx.flow, Some(child));
                }
            }
        }
        if let Some(routing) = routing {
            for route in routing.statuses.values() {
                match route.source {
                    RouteSource::Unrouted => {}
                    RouteSource::Site | RouteSource::SiteDefault => {
                        self.chain(fx, &at, &route.chain);
                    }
                    RouteSource::Action | RouteSource::ActionDefault => {
                        self.own(
                            fx,
                            &at,
                            path,
                            expanded,
                            instance,
                            child,
                            Own::Status,
                            cx.flow,
                            &route.chain,
                        );
                    }
                }
            }
        }
        if let Some(action) = instance {
            self.rewind(fx, &at, path, expanded, child, action);
        }
        for step in &site.timeouts {
            self.chain(fx, &at, &step.then);
        }
        if !self.chain(fx, &at, &site.before) {
            return None;
        }
        if let Some(action) = instance
            && !self.own(
                fx,
                &at,
                path,
                expanded,
                instance,
                child,
                Own::Before,
                cx.flow,
                &action.before,
            )
        {
            return None;
        }
        if matches!(callee, Callee::Builtin(signature) if signature.name == "open_draft_pr") {
            self.point(fx, Reaching::OpenDraftPr, cx.flow, None);
        }
        let Some(routing) = routing else {
            return self.copy(cx.flow, at.place.file, at.place.entry, path);
        };
        // A call's own outputs are built once and shared by all of its outcomes.
        let own_outputs = match (child, root) {
            (None, true) => Some(self.outputs(site, path, callee, cx)),
            _ => None,
        };
        let declared = declared_outputs(path, instance);
        let empty = State::default();
        let mut produced: Vec<(&Outcome, State)> = Vec::new();
        for outcome in routing.outcomes.keys() {
            let outputs = match (child, root) {
                (Some(child), _) => {
                    let Some(exit) = self.frames[child].exits.get(outcome) else {
                        continue;
                    };
                    if root {
                        let Some(outputs) = sequence_outputs(&declared, exit, &mut self.budget)
                        else {
                            self.halt(at.place.file, at.place.entry, path);
                            return None;
                        };
                        outputs
                    } else {
                        State::default()
                    }
                }
                (None, true) => {
                    let outputs = own_outputs.as_ref().unwrap_or(&empty);
                    let Some(state) = cx.flow.with(outputs, &mut self.budget) else {
                        self.halt(at.place.file, at.place.entry, path);
                        return None;
                    };
                    produced.push((outcome, state));
                    continue;
                }
                (None, false) => State::default(),
            };
            let Some(state) = cx.flow.with(&outputs, &mut self.budget) else {
                self.halt(at.place.file, at.place.entry, path);
                return None;
            };
            produced.push((outcome, state));
        }
        if root && fx.checking {
            for (_, state) in &produced {
                if !fx.abandoned.absorb(state, &mut self.budget) {
                    self.halt(at.place.file, at.place.entry, path);
                    return None;
                }
            }
        }
        let (_, first) = produced.first()?;
        let mut after = self.copy(first, at.place.file, at.place.entry, path)?;
        for (_, state) in &produced[1..] {
            if after.join(state, &mut self.budget).is_none() {
                self.halt(at.place.file, at.place.entry, path);
                return None;
            }
        }
        let anchor = if root {
            Anchor {
                index: cx.root,
                after: true,
            }
        } else {
            cx.read.anchor
        };
        let after_cx = Cx {
            read: Reading {
                state: &after,
                anchor,
                ..cx.read
            },
            flow: &after,
            ..at
        };
        if let Some(action) = instance
            && !self.own(
                fx,
                &after_cx,
                path,
                expanded,
                instance,
                child,
                Own::After,
                &after,
                &action.after,
            )
        {
            return None;
        }
        if !self.chain(fx, &after_cx, &site.after) {
            return None;
        }
        let mut through: Option<State> = None;
        for (outcome, state) in &produced {
            if self.halted {
                return None;
            }
            let route = &routing.outcomes[*outcome];
            let outcome_cx = Cx {
                read: Reading {
                    state,
                    anchor,
                    ..cx.read
                },
                flow: state,
                ..at
            };
            let falls = match route.source {
                RouteSource::Unrouted => true,
                RouteSource::Site | RouteSource::SiteDefault => {
                    self.chain(fx, &outcome_cx, &route.chain)
                }
                RouteSource::Action | RouteSource::ActionDefault => self.own(
                    fx,
                    &outcome_cx,
                    path,
                    expanded,
                    instance,
                    child,
                    Own::Outcome(outcome),
                    state,
                    &route.chain,
                ),
            };
            if falls && join_into(&mut through, state, &mut self.budget).is_none() {
                self.halt(at.place.file, at.place.entry, path);
                return None;
            }
        }
        through
    }

    /// A copy of `state`, or the analysis stopped at `path` of `entry` in `file` when the budget
    /// refuses it.
    fn copy(
        &mut self,
        state: &State,
        file: &SourceFile,
        entry: &EntryRef,
        path: &CallPath,
    ) -> Option<State> {
        let copy = state.copy(&mut self.budget);
        if copy.is_none() {
            self.halt(file, entry, path);
        }
        copy
    }

    /// Runs one of an action instance's own chains, `chain`, at `path`: its references read the
    /// instance's inputs and, for a sequence, its call list at the state `which` gives, and its
    /// control expressions act at `cx`'s root carrying `flow`. Whether it falls through.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one part of the own chain's context the analysis reads"
    )]
    fn own(
        &mut self,
        fx: &mut FrameCx<'a>,
        cx: &Cx<'_, 'a>,
        path: &CallPath,
        expanded: Option<&'a ExpandedCall>,
        instance: Option<&'a Action>,
        child: Option<usize>,
        which: Own<'_>,
        flow: &State,
        chain: &'a Chain,
    ) -> bool {
        let (Some(action), Some(call)) = (instance, expanded) else {
            return true;
        };
        let calls: &'a [CallSite] = match &action.impl_ {
            ActionImpl::Sequence { calls } => calls,
            _ => &[],
        };
        let budget = &mut self.budget;
        let exits = child.map(|child| &self.frames[child].exits);
        let state = match which {
            Own::Before => Some(State::default()),
            Own::After => {
                let mut slot: Option<State> = None;
                let mut paid = true;
                for state in exits.into_iter().flat_map(BTreeMap::values) {
                    paid &= join_into(&mut slot, state, budget).is_some();
                }
                paid.then(|| slot.unwrap_or_default())
            }
            Own::Outcome(outcome) => match exits.and_then(|exits| exits.get(outcome)) {
                Some(exit) => exit.copy(budget),
                None => Some(State::default()),
            },
            Own::Status | Own::Rewind => match child {
                Some(child) => self.frames[child].abandoned.copy(budget),
                None => Some(State::default()),
            },
        };
        let anchor = match which {
            Own::Before | Own::Status | Own::Rewind => Anchor {
                index: 0,
                after: false,
            },
            Own::After | Own::Outcome(_) => Anchor {
                index: calls.len(),
                after: true,
            },
        };
        let Some(state) = state else {
            self.halt(cx.place.file, cx.place.entry, path);
            return false;
        };
        let defined = &self.ir.namespace.actions[&call.site.call];
        let entry = EntryRef::new(EntryCategory::Action, call.site.call.as_str());
        let own_cx = Cx {
            root: cx.root,
            guarded: cx.guarded,
            read: Reading {
                path,
                calls,
                inputs: Some(&action.inputs),
                state: &state,
                anchor,
            },
            flow,
            place: Place {
                file: &defined.file,
                entry: &entry,
                prefix: path,
                held: &call.held,
            },
        };
        self.chain(fx, &own_cx, chain)
    }

    /// Runs the `rewind` chain of `action`, the instance at `path`, as an own chain. Its frame
    /// can be abandoned at any position, so it reads with no must-set and every reference
    /// backward; its control expressions and reaching points add nothing to `fx`.
    fn rewind(
        &mut self,
        fx: &mut FrameCx<'a>,
        cx: &Cx<'_, 'a>,
        path: &CallPath,
        expanded: Option<&'a ExpandedCall>,
        child: Option<usize>,
        action: &'a Action,
    ) {
        if action.rewind.0.is_empty() {
            return;
        }
        let gotos = std::mem::take(&mut fx.gotos);
        let exits = std::mem::take(&mut fx.exits);
        let points = std::mem::take(&mut fx.points);
        let flow = cx.flow;
        let instance = Some(action);
        self.own(
            fx,
            cx,
            path,
            expanded,
            instance,
            child,
            Own::Rewind,
            flow,
            &action.rewind,
        );
        fx.gotos = gotos;
        fx.exits = exits;
        fx.points = points;
    }

    /// Runs `chain` in `cx`; whether it falls through.
    fn chain(&mut self, fx: &mut FrameCx<'a>, cx: &Cx<'_, 'a>, chain: &'a Chain) -> bool {
        for link in &chain.0 {
            if !self.spend(1, cx.place.file, cx.place.entry, cx.place.prefix) {
                return false;
            }
            match link {
                ChainEntry::Call(site) => {
                    let path = child_path(cx.place.prefix, site);
                    let expanded = find(cx.place.held, &path, site);
                    let callee = self.callee(site, expanded);
                    if self
                        .invoke(fx, cx, site, &path, expanded, callee, false)
                        .is_none()
                    {
                        return false;
                    }
                }
                ChainEntry::Reset(_) => {}
                control => {
                    self.control(fx, cx, control);
                    return false;
                }
            }
        }
        true
    }

    /// Acts on the control expression `control` at `cx`'s root.
    fn control(&mut self, fx: &mut FrameCx<'a>, cx: &Cx<'_, 'a>, control: &'a ChainEntry) {
        let root = cx.root;
        match control {
            ChainEntry::Skip if cx.guarded.is_some() => {
                self.goto(fx, root + 1, cx.flow, Some(cx.place));
            }
            ChainEntry::Skip => {
                if let Some(site) = fx.calls.get(root) {
                    let sites = BTreeSet::from([site_name(site)]);
                    match cx.flow.without(&fx.path, &sites, &mut self.budget) {
                        Some(state) => self.goto(fx, root + 1, &state, Some(cx.place)),
                        None => self.halt(cx.place.file, cx.place.entry, cx.place.prefix),
                    }
                }
            }
            ChainEntry::SkipTo(target) => {
                if let Some(target) = position(fx.calls, target) {
                    self.goto(fx, target, cx.flow, Some(cx.place));
                }
            }
            ChainEntry::Restart(target) => {
                if let Some(target) = position(fx.calls, target) {
                    self.restart(fx, cx, target);
                }
            }
            ChainEntry::DoStep => {
                if let Some(guarded) = cx.guarded {
                    self.backward(fx, cx, guarded);
                }
            }
            ChainEntry::Exit(outcome) => {
                if fx.checking
                    && join_at(&mut fx.exits, outcome.clone(), cx.flow, &mut self.budget).is_none()
                {
                    self.halt(cx.place.file, cx.place.entry, cx.place.prefix);
                }
            }
            ChainEntry::Rematch => self.point(fx, Reaching::Rematch, cx.flow, None),
            ChainEntry::Stop | ChainEntry::Call(_) | ChainEntry::Reset(_) => {}
        }
    }

    /// A `restart` of `target` from `cx`'s root: the backward transfer, and the guard's
    /// `exceeded` chain run with the issuing state.
    fn restart(&mut self, fx: &mut FrameCx<'a>, cx: &Cx<'_, 'a>, target: usize) {
        let root = cx.root;
        if fx.restarts.contains(&(target, root)) {
            return;
        }
        let (file, entry, at) = (cx.place.file, cx.place.entry, cx.place.prefix);
        if !self.spend(STEP, file, entry, at) {
            return;
        }
        self.backward(fx, cx, target);
        let calls = fx.calls;
        let from = site_name(&calls[root]);
        let Some(rounds) = calls[target]
            .rounds
            .iter()
            .find(|rounds| rounds.from == *from)
        else {
            return;
        };
        let Some(guarded) = fx.sites[target] else {
            return;
        };
        let frame = fx.path.clone();
        let exceeded = Cx {
            root,
            guarded: Some(target),
            read: Reading {
                path: &frame,
                calls,
                inputs: fx.inputs,
                state: cx.flow,
                anchor: Anchor {
                    index: root,
                    after: true,
                },
            },
            flow: cx.flow,
            place: Place {
                file: &guarded.file,
                entry: &guarded.entry,
                prefix: &guarded.path,
                held: &guarded.held,
            },
        };
        if !self.enter(file, entry, at) {
            return;
        }
        fx.restarts.push((target, root));
        if self.chain(fx, &exceeded, &rounds.exceeded) {
            self.goto(fx, root + 1, cx.flow, Some(cx.place));
        }
        fx.restarts.pop();
        self.open -= 1;
    }

    /// A backward transfer of `fx` to `target` carrying `cx`'s flow with every current output
    /// at or below the target removed.
    fn backward(&mut self, fx: &mut FrameCx<'a>, cx: &Cx<'_, 'a>, target: usize) {
        let stale: BTreeSet<&Name> = fx.calls[target..].iter().map(site_name).collect();
        match cx.flow.without(&fx.path, &stale, &mut self.budget) {
            Some(state) => self.goto(fx, target, &state, Some(cx.place)),
            None => self.halt(cx.place.file, cx.place.entry, cx.place.prefix),
        }
    }

    /// Records a point of `fx` reaching `reaching` at `state`, in the frame `child` when it lies
    /// there, while checking: its must-set intersected with the others of that child.
    fn point(
        &mut self,
        fx: &mut FrameCx<'a>,
        reaching: Reaching,
        state: &State,
        child: Option<usize>,
    ) {
        if !fx.checking || self.halted {
            return;
        }
        if !self.budget.spend(state.price()) {
            self.halt(fx.file, &fx.entry, &fx.path.clone());
            return;
        }
        let points = &mut fx.points[reaching as usize];
        match points.get_mut(&child) {
            Some(must) => must.retain(|output| state.must.contains(output)),
            None => {
                points.insert(child, state.must.clone());
            }
        }
    }

    /// Whether the input `input` of what `site` calls is required; `None` when it declares no
    /// such input.
    fn required(&self, site: &CallSite, callee: Callee<'a>, input: &Name) -> Option<bool> {
        match callee {
            Callee::Instance(action) | Callee::Definition(action) => {
                action.inputs.get(input).map(|decl| !decl.optional)
            }
            Callee::Builtin(signature) => match signature.inputs {
                Inputs::Fixed(inputs) => inputs
                    .iter()
                    .find(|sig| sig.name == input.as_str())
                    .map(|sig| !sig.optional),
                Inputs::OfParam(param) => {
                    let named = Name::parse(literal(site, param)?).ok()?;
                    let defined = self.ir.namespace.actions.get(&named)?;
                    defined.value.inputs.get(input).map(|decl| !decl.optional)
                }
            },
            Callee::Unknown => None,
        }
    }

    /// Checks each binding of `site` at `path` against the frame `cx` reads, while checking.
    fn bindings(
        &mut self,
        fx: &mut FrameCx<'a>,
        cx: &Cx<'_, 'a>,
        site: &'a CallSite,
        path: &CallPath,
        callee: Callee<'a>,
    ) {
        if !fx.checking {
            return;
        }
        for (input, binding) in &site.with {
            let Some(required) = self.required(site, callee, input) else {
                continue;
            };
            let reader = Reader {
                file: cx.place.file,
                entry: cx.place.entry,
                path,
                call: &site.call,
                input,
                required,
            };
            match binding {
                InputBinding::Artefact(reference) => {
                    self.reference(fx, cx, &reader, reference, None);
                }
                InputBinding::Input(name) => self.sequence_input(cx, &reader, &name.0, None),
                InputBinding::Provider(provider) => {
                    if let Some(reference) = &provider.reference
                        && matches!(provider.provided.as_str(), "origin_run" | "previous_run")
                    {
                        self.cross.push(CrossRead {
                            file: cx.place.file.clone(),
                            entry: cx.place.entry.clone(),
                            reader: path.clone(),
                            input: input.clone(),
                            provider: provider.provided.clone(),
                            reference: reference.clone(),
                        });
                    }
                }
                InputBinding::Template(template) => {
                    for segment in &template.0 {
                        match segment {
                            Segment::Placeholder(PlaceholderRef::Artefact(reference)) => {
                                self.reference(fx, cx, &reader, reference, Some("placeholder"));
                            }
                            Segment::Placeholder(PlaceholderRef::Input(name)) => {
                                self.sequence_input(cx, &reader, &name.0, Some("placeholder"));
                            }
                            Segment::Placeholder(PlaceholderRef::Param(_)) | Segment::Text(_) => {}
                        }
                    }
                }
                InputBinding::Param(_) => {}
            }
        }
    }

    /// Checks `$in.<name>` read by `reader`: an optional input binds only an optional input.
    /// In a placeholder (`what`), an input that the frame does not declare is refused.
    fn sequence_input(
        &mut self,
        cx: &Cx<'_, 'a>,
        reader: &Reader<'_>,
        name: &Name,
        what: Option<&str>,
    ) {
        let text = format!("$in.{name}");
        match read_input(cx.read.inputs, name) {
            None => {
                if let Some(what) = what {
                    self.error(reader.error(
                        LoadErrorCode::UnknownReference,
                        format!(
                            "the {what} `{{{text}}}` of the input `{}` of `{}` names no input of \
                             the enclosing action",
                            reader.input, reader.call
                        ),
                    ));
                }
            }
            Some(false) if reader.required => self.error(reader.error(
                LoadErrorCode::UnassignedInput,
                format!(
                    "the required input `{}` of `{}` reads `{text}`, an optional input that may \
                     be absent; bind it only to an optional input",
                    reader.input, reader.call
                ),
            )),
            Some(_) => {}
        }
    }

    /// Checks the artefact reference `reference` read by `reader` in the frame `cx` reads, and
    /// records the read. In a placeholder (`what`), a reference that names nothing is refused.
    fn reference(
        &mut self,
        fx: &mut FrameCx<'a>,
        cx: &Cx<'_, 'a>,
        reader: &Reader<'_>,
        reference: &ArtefactRef,
        what: Option<&str>,
    ) {
        let read = &cx.read;
        let at = position(read.calls, &reference.call);
        let declared = at.is_some_and(|at| self.declares(&read.calls[at].call, &reference.output));
        let Some(at) = at.filter(|_| declared) else {
            if let Some(what) = what {
                self.error(reader.error(
                    LoadErrorCode::UnknownReference,
                    format!(
                        "the {what} `{{{reference}}}` of the input `{}` of `{}` names no output \
                         of a call site of the enclosing call list",
                        reader.input, reader.call
                    ),
                ));
            }
            return;
        };
        let forward = at < read.anchor.index || (at == read.anchor.index && read.anchor.after);
        let direction = if forward {
            Direction::Forward
        } else {
            Direction::Backward
        };
        let recorded = BindingRead {
            reader: reader.path.clone(),
            input: reader.input.clone(),
            reference: reference.clone(),
            direction,
        };
        if !fx.seen_reads.contains(&recorded) {
            fx.seen_reads.insert(recorded.clone());
            fx.reads.push(recorded);
        }
        let output = (below(read.path, &reference.call), reference.output.clone());
        let (input, call, path) = (reader.input, reader.call, reader.path);
        let refusal = match (forward, reader.required) {
            (true, true) if !read.state.must.contains(&output) => Some((
                LoadErrorCode::UnassignedInput,
                format!(
                    "the required input `{input}` of `{call}` reads `{reference}`, which may be \
                     unassigned on some path to `{path}`"
                ),
            )),
            (true, false) if !read.state.may.contains(&output) => Some((
                LoadErrorCode::UnproducedInput,
                format!(
                    "the optional input `{input}` of `{call}` reads `{reference}`, which no path \
                     to `{path}` produces"
                ),
            )),
            (false, true) => Some((
                LoadErrorCode::UnassignedInput,
                format!(
                    "the required input `{input}` of `{call}` reads `{reference}`, a backward \
                     reference that is absent on the first pass to `{path}`; bind it only to an \
                     optional input"
                ),
            )),
            (false, false) if !read.state.produced.contains(&output) => Some((
                LoadErrorCode::UnproducedInput,
                format!(
                    "the optional input `{input}` of `{call}` reads `{reference}`, a backward \
                     reference that no path produces before a pass returns to `{path}`"
                ),
            )),
            _ => None,
        };
        if let Some((code, message)) = refusal {
            self.error(reader.error(code, message));
        }
    }

    /// Whether the action `call` names declares the output `output`.
    fn declares(&self, call: &Name, output: &Name) -> bool {
        match self.ir.namespace.actions.get(call) {
            Some(defined) => defined.value.outputs.contains_key(output),
            None => builtins::signature(call.as_str()).is_some_and(|signature| {
                signature
                    .outputs
                    .iter()
                    .any(|sig| sig.name == output.as_str())
            }),
        }
    }

    /// Judges every cross-run ref in the candidate origins that reach its provider.
    fn cross_run(&mut self, roots: &BTreeMap<Name, usize>) {
        let ir = self.ir;
        let origins = Origins::new(ir, &walk::occurrences(ir));
        for read in std::mem::take(&mut self.cross) {
            let reaching = match read.provider.as_str() {
                "origin_run" => Reaching::OpenDraftPr,
                _ => Reaching::Rematch,
            };
            let candidates: Vec<&Name> = origins
                .candidates(read.provider.as_str())
                .iter()
                .filter(|origin| {
                    roots
                        .get(*origin)
                        .is_some_and(|id| !self.frames[*id].points[reaching as usize].is_empty())
                })
                .collect();
            let error = |code, message: String| {
                LoadError::new(code, read.file.clone(), message)
                    .with_entry(read.entry.clone())
                    .with_call_path(read.reader.clone())
            };
            let (provider, reference) = (&read.provider, &read.reference);
            if candidates.is_empty() {
                let point = match reaching {
                    Reaching::OpenDraftPr => "an `open_draft_pr` call",
                    Reaching::Rematch => "a `rematch`",
                };
                self.error(error(
                    LoadErrorCode::CrossRunRef,
                    format!(
                        "no candidate origin of `{provider}` reaches {point}, so `{reference}` \
                         names nothing"
                    ),
                ));
                continue;
            }
            for origin in candidates {
                if !self.spend(STEP, &read.file, &read.entry, &read.reader) {
                    return;
                }
                let mut path = vec![origin.clone()];
                path.extend(reference.path.0.iter().cloned());
                let path = CallPath(path);
                let mut visited = HashSet::new();
                let judged = self.judge(
                    roots[origin],
                    reaching,
                    &path,
                    &reference.output,
                    &mut visited,
                );
                if self.budget.is_spent() {
                    self.halt(&read.file, &read.entry, &read.reader);
                    return;
                }
                if judged {
                    continue;
                }
                let file = ir.namespace.pipelines[origin].file.clone();
                let point = match reaching {
                    Reaching::OpenDraftPr => "its `open_draft_pr` call",
                    Reaching::Rematch => "its `rematch`",
                };
                self.error(
                    error(
                        LoadErrorCode::CrossRunUnassigned,
                        format!(
                            "the input `{}` reads `{reference}` from `{provider}`, which may be \
                             unassigned on some path of the candidate origin `{origin}` to {point}",
                            read.input
                        ),
                    )
                    .with_related(vec![(file, CallPath(vec![origin.clone()]))]),
                );
            }
        }
    }

    /// Whether the output `output` of `path` is assigned at every point of the frame `id` that
    /// reaches `reaching`, descending into the frames that hold a point while `path` names them.
    /// Each frame is entered once per judged ref (`visited`), each visit paying a step; `false`
    /// once the budget is spent.
    fn judge(
        &mut self,
        id: usize,
        reaching: Reaching,
        path: &CallPath,
        output: &Name,
        visited: &mut HashSet<usize>,
    ) -> bool {
        if !visited.insert(id) {
            return true;
        }
        if !self.budget.spend(STEP) {
            return false;
        }
        let wanted = (path.clone(), output.clone());
        let points: Vec<(Option<usize>, bool)> = self.frames[id].points[reaching as usize]
            .iter()
            .map(|(child, must)| (*child, must.contains(&wanted)))
            .collect();
        for (child, assigned) in points {
            let holds = match child {
                Some(child)
                    if path.0.len() > self.frames[child].path.0.len()
                        && path.0.starts_with(&self.frames[child].path.0) =>
                {
                    self.judge(child, reaching, path, output, visited)
                }
                _ => assigned,
            };
            if !holds {
                return false;
            }
        }
        true
    }
}

/// Whether the input `name` of `inputs` is required; `None` when there is no such input.
fn read_input(inputs: Option<&BTreeMap<Name, InputDecl>>, name: &Name) -> Option<bool> {
    inputs?.get(name).map(|decl| !decl.optional)
}

/// The declared outputs of the sequence `instance` called at `path`, each with the output of its
/// call list it is taken `from`; built once per call and shared by all of its outcomes.
fn declared_outputs(path: &CallPath, instance: Option<&Action>) -> Vec<(Output, (CallPath, Name))> {
    instance
        .into_iter()
        .flat_map(|action| &action.outputs)
        .filter_map(|(name, decl)| {
            let from = decl.from.as_ref()?;
            let source = (below(path, &from.call), from.output.clone());
            Some((Arc::new((path.clone(), name.clone())), source))
        })
        .collect()
}

/// The outputs of a sequence call on an exit whose state is `exit`: every output assigned there,
/// and each `declared` output whose `from` is; `None` when the budget refuses the copy.
fn sequence_outputs(
    declared: &[(Output, (CallPath, Name))],
    exit: &State,
    budget: &mut Budget,
) -> Option<State> {
    let mut outputs = exit.copy(budget)?;
    for (output, source) in declared {
        if exit.must.contains(source) {
            outputs.must.insert(Arc::clone(output));
        }
        if exit.may.contains(source) {
            outputs.may.insert(Arc::clone(output));
            outputs.produced.insert(Arc::clone(output));
        }
    }
    Some(outputs)
}

/// A reader of a binding: where it is, the call, the input and whether it is required.
struct Reader<'r> {
    file: &'r SourceFile,
    entry: &'r EntryRef,
    path: &'r CallPath,
    call: &'r Name,
    input: &'r Name,
    required: bool,
}

impl Reader<'_> {
    /// An error of `code` at the reader.
    fn error(&self, code: LoadErrorCode, message: String) -> LoadError {
        LoadError::new(code, self.file.clone(), message)
            .with_entry(self.entry.clone())
            .with_call_path(self.path.clone())
    }
}
