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
//! `required_when` that names no input of its action is `unknown_required_when`. The calls of a
//! trigger's limit chain, and the routing chains, hooks and timeouts below them, read a frame that
//! holds nothing, so their placeholders that name a call site's output are `unknown_reference`;
//! each called action's own chains read its own frame, as elsewhere. Their cross-run refs are
//! judged with the others. A placeholder of a human action's `prompt` that names no input of the
//! action, or names a call site's output, is `unknown_reference`, once per definition.
//!
//! A cross-run ref is judged in each candidate origin of phase 4 that reaches its provider: an
//! `open_draft_pr` call for `origin_run`, a `rematch` for `previous_run`. A trigger's limit chain
//! runs outside any run, so it never reaches. With no candidate left the ref is `cross_run_ref`.
//! At each reaching point, the ref's path is followed down the frames that hold the point while
//! it names the call site holding the next frame and segments remain after it, and the rest is
//! judged in the deepest such frame, at the state before that call site when the point lies in
//! its frame, and at the point's own state otherwise. A candidate in which the ref may be
//! unassigned is `cross_run_unassigned`, naming that origin.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::driver::Ir;
use super::expand::ExpandedCall;
use super::origins::Origins;
use super::resolve::{child_path, site_name};
use super::routing::RouteSource;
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
    /// those of the frames called from the call list included.
    pub produced: BTreeSet<(CallPath, Name)>,
    /// The sequence's declared outputs whose `from` is in `produced`.
    pub declared: BTreeSet<Name>,
}

/// An artefact reference read by a binding.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// An output: its producer's absolute call path and its name.
type Output = (CallPath, Name);

/// The dataflow state at one point of a frame.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct State {
    /// Current on every path.
    must: BTreeSet<Output>,
    /// Current on some path.
    may: BTreeSet<Output>,
    /// Produced on some path, in any pass.
    produced: BTreeSet<Output>,
}

impl State {
    /// Joins `other` into `self`; whether `self` changed.
    fn join(&mut self, other: &State) -> bool {
        let before = (self.must.len(), self.may.len(), self.produced.len());
        self.must.retain(|output| other.must.contains(output));
        self.may.extend(other.may.iter().cloned());
        self.produced.extend(other.produced.iter().cloned());
        before != (self.must.len(), self.may.len(), self.produced.len())
    }

    /// Adds `other`'s current and produced outputs to the may-sets, leaving the must-set.
    fn absorb(&mut self, other: &State) {
        self.may.extend(other.may.iter().cloned());
        self.produced.extend(other.produced.iter().cloned());
    }

    /// The state with `outputs` added.
    fn with(&self, outputs: &State) -> State {
        let mut state = self.clone();
        state.must.extend(outputs.must.iter().cloned());
        state.may.extend(outputs.may.iter().cloned());
        state.produced.extend(outputs.produced.iter().cloned());
        state
    }

    /// The state with every current output below `frame` under one of `sites` removed.
    fn without(&self, frame: &CallPath, sites: &BTreeSet<&Name>) -> State {
        let under = |(path, _): &Output| {
            path.0.len() > frame.0.len()
                && path.0.starts_with(&frame.0)
                && sites.contains(&path.0[frame.0.len()])
        };
        let mut state = self.clone();
        state.must.retain(|output| !under(output));
        state.may.retain(|output| !under(output));
        state
    }
}

/// Joins `state` into `slot`; whether the slot changed.
fn join_into(slot: &mut Option<State>, state: &State) -> bool {
    match slot {
        Some(current) => current.join(state),
        None => {
            *slot = Some(state.clone());
            true
        }
    }
}

/// The two provider points a frame may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reaching {
    OpenDraftPr = 0,
    Rematch = 1,
}

/// A point of a frame that reaches a provider point: the state there, and the frame it lies in
/// when it lies in a frame the call there calls.
#[derive(Debug, Clone)]
struct Point {
    state: State,
    child: Option<usize>,
}

/// One analysed frame instance.
#[derive(Debug, Clone)]
struct Analysed {
    path: CallPath,
    exits: BTreeMap<Outcome, State>,
    points: [Vec<Point>; 2],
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

/// The analysis of one frame in progress.
struct FrameCx<'a> {
    path: CallPath,
    calls: &'a [CallSite],
    inputs: Option<&'a BTreeMap<Name, InputDecl>>,
    sites: Vec<Option<&'a ExpandedCall>>,
    checking: bool,
    gotos: Vec<(usize, State)>,
    exits: BTreeMap<Outcome, State>,
    reads: Vec<BindingRead>,
    points: [Vec<Point>; 2],
    restarts: Vec<(usize, usize)>,
    abandoned: State,
}

/// Phase 7: fills `ir.assignment`, and returns every error the assignment checks find.
pub(super) fn assignment(ir: &mut Ir, _: &LoadContext) -> Vec<LoadError> {
    let (table, errors) = {
        let ir = &*ir;
        let mut analyser = Analyser {
            ir,
            frames: Vec::new(),
            memo: HashMap::new(),
            errors: Vec::new(),
            cross: Vec::new(),
            table: AssignmentTable::default(),
        };
        analyser.required_when();
        analyser.prompts();
        let mut roots = BTreeMap::new();
        for (name, defined) in &ir.namespace.pipelines {
            let root = CallPath(vec![name.clone()]);
            let sites = defined
                .value
                .calls
                .iter()
                .map(|site| ir.table.rows.get(&child_path(&root, site)))
                .collect();
            let id = analyser.frame(root, &defined.value.calls, None, None, sites);
            roots.insert(name.clone(), id);
            if let Some(held) = ir.table.held.get(name) {
                analyser.limit_sequences(held);
            }
            if let Some(limit) = &defined.value.trigger.limit {
                let held = ir.table.held.get(name).map_or(&[][..], Vec::as_slice);
                analyser.limit_bindings(name, &defined.file, &limit.exceeded, held);
            }
        }
        analyser.cross_run(&roots);
        (analyser.table, analyser.errors)
    };
    ir.assignment = table;
    errors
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

/// The analyser: the IR, every frame analysed so far, and what it found.
struct Analyser<'a> {
    ir: &'a Ir,
    frames: Vec<Analysed>,
    memo: HashMap<usize, usize>,
    errors: Vec<LoadError>,
    cross: Vec<CrossRead>,
    table: AssignmentTable,
}

impl<'a> Analyser<'a> {
    /// Adds `error` unless an equal one is there.
    fn error(&mut self, error: LoadError) {
        if !self.errors.contains(&error) {
            self.errors.push(error);
        }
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
        file: &SourceFile,
        chain: &'a Chain,
        held: &'a [ExpandedCall],
    ) {
        let root = CallPath(vec![name.clone()]);
        let entry = EntryRef::new(EntryCategory::Pipeline, name.as_str());
        let empty = State::default();
        let mut fx = FrameCx {
            path: root.clone(),
            calls: &[],
            inputs: None,
            sites: Vec::new(),
            checking: true,
            gotos: Vec::new(),
            exits: BTreeMap::new(),
            reads: Vec::new(),
            points: [Vec::new(), Vec::new()],
            restarts: Vec::new(),
            abandoned: State::default(),
        };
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
            let path = child_path(&root, site);
            let expanded = find(held, &path, site);
            let callee = self.callee(site, expanded);
            self.invoke(&mut fx, &cx, site, &path, expanded, callee, false);
        }
    }

    /// Analyses the frames of the sequences a trigger's limit chain calls, at any depth.
    fn limit_sequences(&mut self, held: &'a [ExpandedCall]) {
        for call in held {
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
        let rows = &self.ir.table.rows;
        let sites = calls
            .iter()
            .map(|site| {
                let path = child_path(&call.path, site);
                rows.get(&path).or_else(|| find(&call.held, &path, site))
            })
            .collect();
        let id = self.frame(
            call.path.clone(),
            calls,
            Some(&action.inputs),
            Some(&action.outputs),
            sites,
        );
        self.memo.insert(key, id);
        Some(id)
    }

    /// Analyses the frame at `path` over `calls`, to a fixed point and then once more checking,
    /// and records it in the table; its id.
    fn frame(
        &mut self,
        path: CallPath,
        calls: &'a [CallSite],
        inputs: Option<&'a BTreeMap<Name, InputDecl>>,
        outputs: Option<&'a BTreeMap<Name, OutputDecl>>,
        sites: Vec<Option<&'a ExpandedCall>>,
    ) -> usize {
        let count = calls.len();
        let mut fx = FrameCx {
            path,
            calls,
            inputs,
            sites,
            checking: false,
            gotos: Vec::new(),
            exits: BTreeMap::new(),
            reads: Vec::new(),
            points: [Vec::new(), Vec::new()],
            restarts: Vec::new(),
            abandoned: State::default(),
        };
        let mut entries: Vec<Option<State>> = vec![None; count];
        if count > 0 {
            entries[0] = Some(State::default());
        }
        let mut work: BTreeSet<usize> = (0..count.min(1)).collect();
        while let Some(index) = work.pop_first() {
            let Some(entry) = entries[index].clone() else {
                continue;
            };
            fx.gotos.clear();
            self.position(&mut fx, index, &entry);
            for (target, state) in std::mem::take(&mut fx.gotos) {
                if target < count && join_into(&mut entries[target], &state) {
                    work.insert(target);
                }
            }
        }
        fx.checking = true;
        let done = Outcome::parse("done").expect("`done` is an outcome");
        if count == 0 {
            fx.exits.insert(done.clone(), State::default());
        }
        for (index, entry) in entries.iter().enumerate() {
            let Some(entry) = entry else {
                continue;
            };
            fx.abandoned.absorb(entry);
            fx.gotos.clear();
            self.position(&mut fx, index, entry);
            for (target, state) in std::mem::take(&mut fx.gotos) {
                if target >= count {
                    let mut slot = fx.exits.remove(&done);
                    join_into(&mut slot, &state);
                    fx.exits.insert(
                        done.clone(),
                        slot.expect("a slot a state was joined into holds a state"),
                    );
                }
            }
        }
        let exits = fx
            .exits
            .iter()
            .map(|(outcome, state)| {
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
                (outcome.clone(), set)
            })
            .collect();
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

    /// Runs the call-list position `index` of `fx` from the state `entry`.
    fn position(&mut self, fx: &mut FrameCx<'a>, index: usize, entry: &State) {
        let calls = fx.calls;
        let site = &calls[index];
        let Some(expanded) = fx.sites[index] else {
            fx.gotos.push((index + 1, entry.clone()));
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
        for state in self.invoke(fx, &cx, site, &expanded.path, Some(expanded), callee, true) {
            fx.gotos.push((index + 1, state));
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
            let output = (path.clone(), name);
            if required {
                outputs.must.insert(output.clone());
            }
            outputs.may.insert(output.clone());
            outputs.produced.insert(output);
        };
        match callee {
            Callee::Builtin(signature) => {
                for output in signature.outputs {
                    add(output.name, !output.optional);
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

    /// Runs the call `site` at `path` in the context `cx`, as a call-list position when `root`
    /// is true and as a chain call otherwise: its hooks, its bindings, its execution, its own
    /// chains and its routing. The states of its outcome chains that fall through.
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
    ) -> Vec<State> {
        let place = Place {
            file: expanded.map_or(cx.place.file, |call| &call.file),
            entry: expanded.map_or(cx.place.entry, |call| &call.entry),
            prefix: path,
            held: expanded.map_or(cx.place.held, |call| &call.held),
        };
        let at = Cx { place, ..*cx };
        self.bindings(fx, &at, site, path, callee);
        let routing = self
            .ir
            .routing
            .entries(path, site)
            .next()
            .map(|call| &call.routing);
        let instance = match callee {
            Callee::Instance(action) => Some(action),
            _ => None,
        };
        let child = match (expanded, instance) {
            (Some(call), Some(action)) => self.sequence(call, action),
            _ => None,
        };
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
            return Vec::new();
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
            return Vec::new();
        }
        if matches!(callee, Callee::Builtin(signature) if signature.name == "open_draft_pr") {
            self.point(fx, Reaching::OpenDraftPr, cx.flow, None);
        }
        let Some(routing) = routing else {
            return vec![cx.flow.clone()];
        };
        let produced: Vec<(&Outcome, State)> = routing
            .outcomes
            .keys()
            .filter_map(|outcome| {
                let outputs = match (child, root) {
                    (Some(child), _) => {
                        let exit = self.frames[child].exits.get(outcome)?;
                        if root {
                            sequence_outputs(path, instance, exit)
                        } else {
                            State::default()
                        }
                    }
                    (None, true) => self.outputs(site, path, callee, cx),
                    (None, false) => State::default(),
                };
                Some((outcome, cx.flow.with(&outputs)))
            })
            .collect();
        if root && fx.checking {
            for (_, state) in &produced {
                fx.abandoned.absorb(state);
            }
        }
        let Some((_, first)) = produced.first() else {
            return Vec::new();
        };
        let mut after = first.clone();
        for (_, state) in &produced[1..] {
            after.join(state);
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
            return Vec::new();
        }
        if !self.chain(fx, &after_cx, &site.after) {
            return Vec::new();
        }
        let mut through = Vec::new();
        for (outcome, state) in &produced {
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
            if falls {
                through.push(state.clone());
            }
        }
        through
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
        let exits = child.map(|child| &self.frames[child].exits);
        let joined = || {
            let mut slot: Option<State> = None;
            for state in exits.into_iter().flat_map(BTreeMap::values) {
                join_into(&mut slot, state);
            }
            slot.unwrap_or_default()
        };
        let (state, anchor) = match which {
            Own::Before => (
                State::default(),
                Anchor {
                    index: 0,
                    after: false,
                },
            ),
            Own::After => (
                joined(),
                Anchor {
                    index: calls.len(),
                    after: true,
                },
            ),
            Own::Outcome(outcome) => (
                exits
                    .and_then(|exits| exits.get(outcome))
                    .cloned()
                    .unwrap_or_default(),
                Anchor {
                    index: calls.len(),
                    after: true,
                },
            ),
            Own::Status | Own::Rewind => {
                let state = child
                    .map(|child| self.frames[child].abandoned.clone())
                    .unwrap_or_default();
                (
                    state,
                    Anchor {
                        index: 0,
                        after: false,
                    },
                )
            }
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
        let gotos = fx.gotos.len();
        let exits = fx.exits.clone();
        let points = fx.points.clone();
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
        fx.gotos.truncate(gotos);
        fx.exits = exits;
        fx.points = points;
    }

    /// Runs `chain` in `cx`; whether it falls through.
    fn chain(&mut self, fx: &mut FrameCx<'a>, cx: &Cx<'_, 'a>, chain: &'a Chain) -> bool {
        for link in &chain.0 {
            match link {
                ChainEntry::Call(site) => {
                    let path = child_path(cx.place.prefix, site);
                    let expanded = find(cx.place.held, &path, site);
                    let callee = self.callee(site, expanded);
                    if self
                        .invoke(fx, cx, site, &path, expanded, callee, false)
                        .is_empty()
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
            ChainEntry::Skip if cx.guarded.is_some() => fx.gotos.push((root + 1, cx.flow.clone())),
            ChainEntry::Skip => {
                if let Some(site) = fx.calls.get(root) {
                    let sites = BTreeSet::from([site_name(site)]);
                    fx.gotos.push((root + 1, cx.flow.without(&fx.path, &sites)));
                }
            }
            ChainEntry::SkipTo(target) => {
                if let Some(target) = position(fx.calls, target) {
                    fx.gotos.push((target, cx.flow.clone()));
                }
            }
            ChainEntry::Restart(target) => {
                if let Some(target) = position(fx.calls, target) {
                    self.restart(fx, cx, target);
                }
            }
            ChainEntry::DoStep => {
                if let Some(guarded) = cx.guarded {
                    backward(fx, guarded, cx.flow);
                }
            }
            ChainEntry::Exit(outcome) => {
                if fx.checking {
                    let mut slot = fx.exits.remove(outcome);
                    join_into(&mut slot, cx.flow);
                    fx.exits.insert(
                        outcome.clone(),
                        slot.expect("a slot a state was joined into holds a state"),
                    );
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
        backward(fx, target, cx.flow);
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
        fx.restarts.push((target, root));
        if self.chain(fx, &exceeded, &rounds.exceeded) {
            fx.gotos.push((root + 1, cx.flow.clone()));
        }
        fx.restarts.pop();
    }

    /// Records a point of `fx` reaching `reaching`, while checking.
    fn point(
        &mut self,
        fx: &mut FrameCx<'a>,
        reaching: Reaching,
        state: &State,
        child: Option<usize>,
    ) {
        if fx.checking {
            fx.points[reaching as usize].push(Point {
                state: state.clone(),
                child,
            });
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
        if !fx.reads.contains(&recorded) {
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
                let mut path = vec![origin.clone()];
                path.extend(reference.path.0.iter().cloned());
                let path = CallPath(path);
                if self.judge(roots[origin], reaching, &path, &reference.output) {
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
    fn judge(&self, id: usize, reaching: Reaching, path: &CallPath, output: &Name) -> bool {
        let wanted = (path.clone(), output.clone());
        self.frames[id].points[reaching as usize]
            .iter()
            .all(|point| match point.child {
                Some(child)
                    if path.0.len() > self.frames[child].path.0.len()
                        && path.0.starts_with(&self.frames[child].path.0) =>
                {
                    self.judge(child, reaching, path, output)
                }
                _ => point.state.must.contains(&wanted),
            })
    }
}

/// A backward transfer to `target` carrying `flow` with every current output at or below the
/// target removed.
fn backward(fx: &mut FrameCx<'_>, target: usize, flow: &State) {
    let stale: BTreeSet<&Name> = fx.calls[target..].iter().map(site_name).collect();
    let state = flow.without(&fx.path, &stale);
    fx.gotos.push((target, state));
}

/// Whether the input `name` of `inputs` is required; `None` when there is no such input.
fn read_input(inputs: Option<&BTreeMap<Name, InputDecl>>, name: &Name) -> Option<bool> {
    inputs?.get(name).map(|decl| !decl.optional)
}

/// The outputs of a sequence call at `path` on an exit whose state is `exit`: every output
/// assigned there, and each declared output of `instance` whose `from` is.
fn sequence_outputs(path: &CallPath, instance: Option<&Action>, exit: &State) -> State {
    let mut outputs = exit.clone();
    for (name, decl) in instance.into_iter().flat_map(|action| &action.outputs) {
        let Some(from) = &decl.from else {
            continue;
        };
        let source = (below(path, &from.call), from.output.clone());
        let output = (path.clone(), name.clone());
        if exit.must.contains(&source) {
            outputs.must.insert(output.clone());
        }
        if exit.may.contains(&source) {
            outputs.may.insert(output.clone());
            outputs.produced.insert(output);
        }
    }
    outputs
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
