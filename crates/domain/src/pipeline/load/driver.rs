//! The phase driver and the intermediate representation the checks annotate.

use std::collections::BTreeMap;
use std::fmt;

use super::assignment::AssignmentTable;
use super::expand::{self, CallTable};
use super::kind_schemas::KindSchema;
use super::limits::{Budget, Findings};
use super::program::ProgramFile;
use super::report::LoadReport;
use super::routing::RoutingTable;
use super::settings::VerdictCall;
use super::termination::LoopTable;
use super::{
    EntryRef, LoadContext, LoadError, LoadFailure, LoadInput, SourceFile, assignment, capabilities,
    parse, report, resolve, routing, security, termination, typecheck, wellformed,
};
use crate::pipeline::action::Action;
use crate::pipeline::agent::{Agent, CustomKind};
use crate::pipeline::builtins::PROVIDER_TABLE;
use crate::pipeline::document::{Import, PackManifest, PackWord, Pipeline};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;

/// A phase number, as `pipelines.md`'s "The `check` tool" numbers the phases. A check may be
/// added under any number; the report phase always runs last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Phase(pub u32);

impl Phase {
    /// Phase 1: parse every document entry by entry.
    pub const PARSE: Phase = Phase(1);
    /// Phase 2: refuse reserved names, merge the namespace, resolve names, files and imports, and
    /// compile the kind schemas.
    pub const RESOLVE: Phase = Phase(2);
    /// Phase 3: check load-time values, refuse sequence-nesting cycles and expand call paths.
    pub const EXPAND: Phase = Phase(3);
    /// Phase 4: type-check bindings, providers, cross-run refs, calls, outcomes and `who`, and
    /// check outcome fields, evidence declarations and human actions' `approves` lists.
    pub const TYPECHECK: Phase = Phase(4);
    /// Phase 5: check routing and resolve each call occurrence's routing.
    pub const ROUTING: Phase = Phase(5);
    /// Phase 6: check guards, counter rank, the shape of `exceeded` chains and the invocation
    /// graph, and record each call list's counters and ranks.
    pub const TERMINATION: Phase = Phase(6);
    /// Phase 7: check definite assignment and revision position, cross-run refs in each candidate
    /// origin included, and record each frame instance's per-exit assigned sets.
    pub const ASSIGNMENT: Phase = Phase(7);
    /// Phase 8: check reachability, a way out of every human call, the sequences' declared
    /// outputs on `done` and the issue triggers' precedence.
    pub const WELL_FORMED: Phase = Phase(8);
    /// Phase 9: check that no credential-bearing provider reaches a `command` action, and that no
    /// agent declares a capability outside the project's ceiling.
    pub const SECURITY: Phase = Phase(9);
    /// Phase 10: the report, always last.
    pub const REPORT: Phase = Phase(10);
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A check: it reads and annotates the IR, and returns every error it finds.
pub type Check = Box<dyn Fn(&mut Ir, &LoadContext) -> Vec<LoadError> + Send + Sync>;

/// The phase driver: numbered phases, each a list of checks run in the order they were added.
pub struct Driver {
    phases: BTreeMap<Phase, Vec<Check>>,
}

impl Driver {
    /// A driver with phases 1 to 10, every one empty.
    pub fn new() -> Driver {
        Driver {
            phases: (1..=Phase::REPORT.0)
                .map(|number| (Phase(number), Vec::new()))
                .collect(),
        }
    }

    /// The standard driver: the checks of phases 1 to 9 and the report registered.
    pub fn standard() -> Driver {
        Driver::through(Phase::REPORT)
    }

    /// A driver with the standard checks of phases 1 to 9 and the report up to `last`, `last`
    /// included, and the later phases empty. Phase 9 reads the [`PROVIDER_TABLE`] and the context's
    /// ceiling.
    pub fn through(last: Phase) -> Driver {
        let standard: [(Phase, fn() -> Check); 11] = [
            (Phase::PARSE, || Box::new(parse::parse)),
            (Phase::RESOLVE, || Box::new(resolve::resolve)),
            (Phase::EXPAND, || Box::new(expand::expand)),
            (Phase::TYPECHECK, || Box::new(typecheck::typecheck)),
            (Phase::ROUTING, || Box::new(routing::routing)),
            (Phase::TERMINATION, || Box::new(termination::termination)),
            (Phase::ASSIGNMENT, || Box::new(assignment::assignment)),
            (Phase::WELL_FORMED, || Box::new(wellformed::well_formed)),
            (Phase::SECURITY, || {
                security::credentials_under_command(&PROVIDER_TABLE)
            }),
            (Phase::SECURITY, || {
                Box::new(capabilities::within_the_ceiling)
            }),
            (Phase::REPORT, || Box::new(report::report)),
        ];
        let mut driver = Driver::new();
        for (phase, check) in standard {
            if phase <= last {
                driver.add_check(phase, check());
            }
        }
        driver
    }

    /// The driver with every check of `phase` removed, the phase kept empty.
    pub fn without(mut self, phase: Phase) -> Driver {
        if let Some(checks) = self.phases.get_mut(&phase) {
            checks.clear();
        }
        self
    }

    /// Adds `check` to the end of `phase`, creating the phase if it is new.
    pub fn add_check(&mut self, phase: Phase, check: Check) {
        self.phases.entry(phase).or_default().push(check);
    }

    /// Runs the phases in number order, the report phase last, running every check of a phase,
    /// and stops after the first phase whose checks returned errors, with all of them, up to the
    /// text one phase keeps ([`super::MAX_FINDINGS_TEXT`]). A phase whose checks returned none
    /// while the load's budget is spent stops it too, with one `expansion_too_large`.
    pub fn run(&self, input: LoadInput, context: &LoadContext) -> Result<Ir, LoadFailure> {
        let mut ir = Ir::new(input);
        let ordered = self
            .phases
            .iter()
            .filter(|(phase, _)| **phase != Phase::REPORT)
            .chain(self.phases.get_key_value(&Phase::REPORT));
        for (phase, checks) in ordered {
            ir.findings = Findings::default();
            let mut kept = Findings::default();
            let mut errors: Vec<LoadError> = Vec::new();
            for check in checks {
                for error in check(&mut ir, context) {
                    kept.push(&mut errors, error);
                }
            }
            if errors.is_empty() {
                errors.extend(ir.budget.unreported(phase.0));
            }
            if !errors.is_empty() {
                return Err(LoadFailure {
                    phase: *phase,
                    errors,
                });
            }
        }
        Ok(ir)
    }
}

impl Default for Driver {
    fn default() -> Driver {
        Driver::new()
    }
}

impl fmt::Debug for Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(
                self.phases
                    .iter()
                    .map(|(phase, checks)| (phase.0, checks.len())),
            )
            .finish()
    }
}

/// The intermediate representation: the input, and what each phase has added to it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Ir {
    /// The loader's input.
    pub input: LoadInput,
    /// Every parsed document, the project's first, then each given pack's.
    pub documents: Vec<ParsedDocument>,
    /// Every given pack whose `pack.yaml` parsed, in input order, two versions of a pack and
    /// identical inputs included.
    pub packs: Vec<GivenPack>,
    /// The merged namespace of the project and its imported packs.
    pub namespace: Namespace,
    /// Every resolved call, from call sites and from action-valued parameters.
    pub calls: Vec<ResolvedCall>,
    /// The call-path table, every `$param.<name>` substituted.
    pub table: CallTable,
    /// Every call of a built-in that takes a mode or a threshold, with both resolved, one per
    /// occurrence phase 4 walks.
    pub verdicts: Vec<VerdictCall>,
    /// Every call occurrence's resolved routing, by call path.
    pub routing: RoutingTable,
    /// Every call list's loop counters, ranked, and its guarded backward transfers.
    pub loops: LoopTable,
    /// Every frame instance's per-exit assigned sets, reaching points and reads.
    pub assignment: AssignmentTable,
    /// Each pipeline's load report, by pipeline name; filled by the report phase.
    pub reports: BTreeMap<Name, LoadReport>,
    /// Every file the merged namespace references and its listing serves, by the reference as
    /// the namespace writes it; filled by phase 2.
    pub files: BTreeMap<String, ProgramFile>,
    /// Each namespace kind whose `frontmatter.schema` compiled, by kind name, with the schema
    /// file and its parsed value; filled by phase 2.
    pub schemas: BTreeMap<Name, KindSchema>,
    /// What the load has spent of its budget, phases 2 to 10 together.
    pub(crate) budget: Budget,
    /// The text of the errors the running phase has kept.
    pub(crate) findings: Findings,
}

impl Ir {
    /// The IR of `input`, with nothing added yet.
    pub fn new(input: LoadInput) -> Ir {
        Ir {
            input,
            documents: Vec::new(),
            packs: Vec::new(),
            namespace: Namespace::default(),
            calls: Vec::new(),
            table: CallTable::default(),
            verdicts: Vec::new(),
            routing: RoutingTable::default(),
            loops: LoopTable::default(),
            assignment: AssignmentTable::default(),
            reports: BTreeMap::new(),
            files: BTreeMap::new(),
            schemas: BTreeMap::new(),
            budget: Budget::default(),
            findings: Findings::default(),
        }
    }
}

/// A given pipeline pack whose `pack.yaml` parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GivenPack {
    /// Its owner.
    pub owner: PackWord,
    /// Its `pack.yaml`.
    pub file: SourceFile,
    /// Its parsed `pack.yaml`.
    pub manifest: PackManifest,
    /// Its index in [`LoadInput::packs`].
    pub input: usize,
}

/// A document parsed entry by entry.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParsedDocument {
    /// Its file.
    pub file: SourceFile,
    /// The index in [`LoadInput::packs`] of the pack it belongs to; `None` for a project
    /// document.
    pub pack: Option<usize>,
    /// Its agents.
    pub agents: BTreeMap<Name, Agent>,
    /// Its custom kinds.
    pub kinds: BTreeMap<Name, CustomKind>,
    /// Its actions.
    pub actions: BTreeMap<Name, Action>,
    /// Its pipelines.
    pub pipelines: BTreeMap<Name, Pipeline>,
    /// Its imports.
    pub imports: Vec<Import>,
}

impl ParsedDocument {
    /// An empty document of `file`.
    pub(super) fn empty(file: SourceFile, pack: Option<usize>) -> ParsedDocument {
        ParsedDocument {
            file,
            pack,
            agents: BTreeMap::new(),
            kinds: BTreeMap::new(),
            actions: BTreeMap::new(),
            pipelines: BTreeMap::new(),
            imports: Vec::new(),
        }
    }
}

/// An entry of the namespace: the file that defines it, and its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defined<T> {
    /// The file that defines it.
    pub file: SourceFile,
    /// Its definition.
    pub value: T,
}

/// The namespace: one map per category, a project entry replacing a pack entry of its name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Namespace {
    /// The agents.
    pub agents: BTreeMap<Name, Defined<Agent>>,
    /// The custom kinds.
    pub kinds: BTreeMap<Name, Defined<CustomKind>>,
    /// The actions.
    pub actions: BTreeMap<Name, Defined<Action>>,
    /// The pipelines.
    pub pipelines: BTreeMap<Name, Defined<Pipeline>>,
}

/// What a call resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Target {
    /// A namespace action, defined in this file.
    Defined(SourceFile),
    /// A built-in action.
    Builtin,
}

/// A call resolved: where it is written and what it calls.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedCall {
    /// The file that holds the call.
    pub file: SourceFile,
    /// The pipeline or action that holds it.
    pub entry: EntryRef,
    /// The call path of its call site, from the holding entry's name.
    pub call_path: CallPath,
    /// The action it calls.
    pub call: Name,
    /// What that resolved to.
    pub target: Target,
}

#[cfg(test)]
mod tests {
    use super::super::{LoadErrorCode, MAX_WORK};
    use super::*;

    #[test]
    fn a_phase_that_spends_the_budget_without_reporting_it_fails_the_load() {
        let ran_after = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut driver = Driver::new();
        driver.add_check(
            Phase::TYPECHECK,
            Box::new(|ir: &mut Ir, _: &LoadContext| {
                assert!(!ir.budget.spend(MAX_WORK + 1));
                Vec::new()
            }),
        );
        let flag = ran_after.clone();
        driver.add_check(
            Phase::ROUTING,
            Box::new(move |_: &mut Ir, _: &LoadContext| {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
                Vec::new()
            }),
        );
        let failure = driver
            .run(LoadInput::default(), &LoadContext::default())
            .expect_err("a spent budget fails the load");
        assert_eq!(failure.phase, Phase::TYPECHECK);
        assert_eq!(failure.errors.len(), 1);
        assert_eq!(failure.errors[0].code, LoadErrorCode::ExpansionTooLarge);
        assert!(!ran_after.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn a_reported_refusal_is_not_given_twice() {
        let mut driver = Driver::new();
        driver.add_check(
            Phase::TYPECHECK,
            Box::new(|ir: &mut Ir, _: &LoadContext| {
                assert!(!ir.budget.spend(MAX_WORK + 1));
                let file = SourceFile::project("pipelines/a.yaml");
                let path = CallPath(Vec::new());
                ir.budget
                    .refusal(
                        super::super::limits::Work::CheckingTypes,
                        &file,
                        None,
                        &path,
                    )
                    .into_iter()
                    .collect()
            }),
        );
        let failure = driver
            .run(LoadInput::default(), &LoadContext::default())
            .expect_err("the refusal fails the load");
        assert_eq!(failure.errors.len(), 1);
        assert_eq!(
            failure.errors[0].file,
            SourceFile::project("pipelines/a.yaml")
        );
    }
}
