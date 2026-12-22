//! The loader's fixed limits, which keep one load of a project's definitions inside bounded
//! memory, time and stack whatever the definitions hold.
//!
//! - **Calls and depth.** The expansion of phase 3 copies an action's definition under every call
//!   that reaches it, so the number of copies grows as the calls one action makes of the next, to
//!   the power of the number of actions chained that way. [`Tally`] counts every call the
//!   expansion makes, built-ins included, over all pipelines of one load, and refuses more than
//!   [`MAX_CALLS`], or one nested deeper than [`MAX_CALL_DEPTH`]: `too_many_calls` and
//!   `nested_too_deep`.
//! - **The load budget.** Later phases follow calls by outcomes, restarts and routes, and copy
//!   what they find, so a load inside both limits can still multiply. Every copy that can
//!   multiply pays from one [`Budget`] of [`MAX_WORK`] units for the whole load, phases 2 to 10,
//!   before it is made; past it the load is refused with `expansion_too_large` at the place being
//!   worked on.
//! - **Written nesting.** Phase 1 and the YAML reader recurse over what is written, before the
//!   expansion counts anything, so phase 1 refuses an entry that nests more than
//!   [`MAX_ENTRY_NESTING`] mappings and lists ([`nesting_past_the_limit`]).
//! - **Findings.** A phase keeps errors until their text passes [`MAX_FINDINGS_TEXT`]
//!   ([`Findings`]), so a list of errors that grows as a product of what is written stays bounded;
//!   a refused load stays refused whatever the length of its list.

use std::io;

use serde::Serialize;
use serde_json::Value;

use super::{EntryRef, LoadError, LoadErrorCode, SourceFile};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::Name;

/// The most calls one load may expand to, built-in calls included, over all its pipelines. It
/// bounds the copies phase 3 makes and every later walk over them; the live definitions use about
/// a tenth of it.
pub const MAX_CALLS: usize = 2_000;

/// The deepest a call may nest below its pipeline, counting each enclosing call, and the most
/// calls and restarts phase 7 may hold open at once. It bounds the stack of every recursion over
/// expanded calls, and keeps the compiled program under the 128 levels its JSON reader takes:
/// 24 calls nested through `timeouts`, the deepest form at 4 levels a call, nest 101 levels.
pub const MAX_CALL_DEPTH: usize = 24;

/// The units one load may spend on what it follows and copies, phases 2 to 10 together
/// ([`Budget`]).
pub const MAX_WORK: u64 = 10_000_000;

/// The bytes of text a phase's errors may hold together before it drops further ones
/// ([`Findings`]).
pub const MAX_FINDINGS_TEXT: usize = 10_000_000;

/// The most mappings and lists one entry of a definitions document may nest, as written. Phase 1
/// and serde recurse over what is written before the expansion counts anything, so this bounds
/// their stack. 24 calls nested through `timeouts` need 101 levels of their document, so they fit;
/// an entry at this limit stays under the 128 levels the program's JSON reader takes.
pub const MAX_ENTRY_NESTING: usize = 110;

/// The most characters of a document's path. The path is copied with every definition and call of
/// the document.
pub const MAX_DOCUMENT_PATH: usize = 1_000;

/// The units of one step: a definition of the namespace, a resolved name, a use of a parameter, a
/// kept `restart`, a followed or wired call, each of its outcomes, timeout steps and `rounds`
/// entries, a followed restart, a checked binding or placeholder, a declared output, a cross-run
/// ref judged in one candidate pipeline, a frame visited for it, and an exit paired with a
/// declared output.
pub(super) const STEP: u64 = 100;

/// The units of one byte of a kind's schema file, paid once for each kind that names the file. An
/// object of one key is 5 to 7 bytes of text and about 640 bytes in memory, and several copies
/// exist while one schema is checked.
pub(super) const SCHEMA_BYTE: u64 = 16;

/// The units of one pattern of a schema file, and of each `(` and backreference in it, paid once
/// for each kind that names the file. Each payment covers at most two automata the schema library
/// may build, each of at most [`crate::pipeline::schema::MAX_PATTERN_SIZE`] bytes.
pub(super) const PATTERN_PART: u64 = 200_000;

/// The units of one entry of phase 9's walk over assessments, or of each input bound for it when
/// there are more.
pub(super) const ASSESSMENT_ENTRY: u64 = 1_000;

/// The bytes phase 5 counts for a route besides its outcome and its chain.
pub(super) const ROUTE_BYTES: u64 = 30;

/// The outputs of a phase 7 state that one unit pays for, beyond the unit of the state itself.
pub(super) const OUTPUTS_PER_UNIT: u64 = 4;

/// The bytes [`Findings`] counts for each error and each related place, besides their texts.
pub(super) const FINDING_TEXT: usize = 100;

/// The length of `value`'s JSON, as the compiled program writes it, counted without keeping it.
pub(super) fn size<T: Serialize + ?Sized>(value: &T) -> u64 {
    struct Counter(u64);
    impl io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len() as u64);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    // A value that does not serialise is not copied either, so it counts what was written.
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// What the loader was doing where the budget ended, as the refusal names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    /// Phase 2.
    Resolving,
    /// Phase 3.
    Expanding,
    /// Phase 4.
    CheckingTypes,
    /// Phase 5.
    ResolvingRoutes,
    /// Phase 6.
    FollowingNames,
    /// Phase 7.
    CheckingAssignment,
    /// Phases 8 and 10.
    BuildingTheFlow,
    /// Phase 9.
    CheckingCredentials,
}

impl Work {
    fn as_str(self) -> &'static str {
        match self {
            Work::Resolving => "resolving names",
            Work::Expanding => "expanding",
            Work::CheckingTypes => "checking types",
            Work::ResolvingRoutes => "resolving routes",
            Work::FollowingNames => "following action names",
            Work::CheckingAssignment => "checking assignment",
            Work::BuildingTheFlow => "building the flow graph",
            Work::CheckingCredentials => "checking credentials and capabilities",
        }
    }
}

/// The count of calls phase 3 expands, over all pipelines of one load, and the first limit it
/// passed.
#[derive(Debug, Default)]
pub(super) struct Tally {
    calls: usize,
    stopped: bool,
    error: Option<LoadError>,
}

impl Tally {
    /// Counts the call at `path`, `depth` calls below its pipeline, written in `entry` of `file`.
    /// `false` once a limit is passed, at this call or before; the first one passed is kept.
    pub(super) fn enter(
        &mut self,
        file: &SourceFile,
        entry: &EntryRef,
        path: &CallPath,
        depth: usize,
    ) -> bool {
        if self.stopped {
            return false;
        }
        self.calls += 1;
        let (code, message) = if self.calls > MAX_CALLS {
            (
                LoadErrorCode::TooManyCalls,
                format!(
                    "the definitions expand to more than {MAX_CALLS} calls, built-in calls \
                     included, over all pipelines"
                ),
            )
        } else if depth > MAX_CALL_DEPTH {
            (
                LoadErrorCode::NestedTooDeep,
                format!("calls nest more than {MAX_CALL_DEPTH} deep below their pipeline"),
            )
        } else {
            return true;
        };
        self.stopped = true;
        self.error = Some(
            LoadError::new(code, file.clone(), message)
                .with_entry(entry.clone())
                .with_call_path(path.clone()),
        );
        false
    }

    /// Whether a limit was passed.
    pub(super) fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// The limit passed, when one was.
    pub(super) fn into_error(self) -> Option<LoadError> {
        self.error
    }
}

/// What a check that passed the budget or a limit returns in place of its result: the error the
/// first time it is given, `None` once it was. Boxed, so that the `Result` carrying it stays
/// small.
pub(super) type Refusal = Option<Box<LoadError>>;

/// The errors of `refusal`: its one error, or none.
pub(super) fn refusal_errors(refusal: Refusal) -> Vec<LoadError> {
    refusal.into_iter().map(|error| *error).collect()
}

/// The units one load has spent from [`MAX_WORK`]. Once a payment does not fit, it and every
/// later one are refused, and the refusal is given once.
#[derive(Debug, Clone, Default)]
pub(crate) struct Budget {
    spent: u64,
    refused: bool,
    reported: bool,
}

impl Budget {
    /// Pays `units`; `false`, paying nothing, when they do not fit, or a payment before did not.
    pub(super) fn spend(&mut self, units: u64) -> bool {
        if self.refused {
            return false;
        }
        match self.spent.checked_add(units) {
            Some(spent) if spent <= MAX_WORK => {
                self.spent = spent;
                true
            }
            _ => {
                self.refused = true;
                false
            }
        }
    }

    /// Whether a payment was refused.
    pub(super) fn is_spent(&self) -> bool {
        self.refused
    }

    /// The units spent so far.
    #[cfg(test)]
    pub(super) fn spent(&self) -> u64 {
        self.spent
    }

    /// [`Budget::refusal`], boxed as a check returns it.
    pub(super) fn refused(
        &mut self,
        work: Work,
        file: &SourceFile,
        entry: Option<&EntryRef>,
        path: &CallPath,
    ) -> Refusal {
        self.refusal(work, file, entry, path).map(Box::new)
    }

    /// The `expansion_too_large` error at `file`, `entry` and `path`, the first time it is asked
    /// after a refused payment; `None` before one, and after it was given.
    pub(super) fn refusal(
        &mut self,
        work: Work,
        file: &SourceFile,
        entry: Option<&EntryRef>,
        path: &CallPath,
    ) -> Option<LoadError> {
        if !self.refused || self.reported {
            return None;
        }
        self.reported = true;
        let error = LoadError::new(
            LoadErrorCode::ExpansionTooLarge,
            file.clone(),
            format!(
                "the definitions take more than the {MAX_WORK} units one load may spend, here \
                 while {}",
                work.as_str()
            ),
        )
        .with_call_path(path.clone());
        Some(match entry {
            Some(entry) => error.with_entry(entry.clone()),
            None => error,
        })
    }
}

impl Budget {
    /// The `expansion_too_large` error the driver gives in `phase` when the budget is spent and
    /// the phase's checks returned no error: a check that stopped at a refused payment without
    /// reporting it never lets the load pass on work it did not finish. `None` while every
    /// payment fitted.
    pub(super) fn unreported(&self, phase: u32) -> Option<LoadError> {
        self.refused.then(|| {
            LoadError::new(
                LoadErrorCode::ExpansionTooLarge,
                SourceFile::project(""),
                format!(
                    "the definitions take more than the {MAX_WORK} units one load may spend, \
                     here in phase {phase}"
                ),
            )
        })
    }
}

/// The text a phase's errors have kept, counted against [`MAX_FINDINGS_TEXT`]. The first error is
/// always kept.
#[derive(Debug, Clone, Default)]
pub(crate) struct Findings {
    text: usize,
    kept: usize,
    full: bool,
}

impl Findings {
    /// Counts `text` bytes of a related place or a listed path, and [`FINDING_TEXT`] more;
    /// `false`, counting nothing, once they pass the limit, also while the first error is built.
    pub(super) fn room(&mut self, text: usize) -> bool {
        if self.full {
            return false;
        }
        let text = self.text.saturating_add(text).saturating_add(FINDING_TEXT);
        if text > MAX_FINDINGS_TEXT {
            self.full = true;
            return false;
        }
        self.text = text;
        true
    }

    /// Whether `error` is kept: its texts and [`FINDING_TEXT`] for it and for each related place
    /// are counted, and it is kept while they fit, the first error always.
    pub(super) fn admit(&mut self, error: &LoadError) -> bool {
        if self.full && self.kept > 0 {
            return false;
        }
        let mut text = error.message.len() + error.file.path.len();
        if let Some(entry) = &error.entry {
            text += entry.name.len();
        }
        text += path_len(&error.call_path);
        if let Some(reference) = &error.reference {
            text += reference.pointer.len() + reference.value.len();
        }
        for (file, path) in &error.related {
            text += file.path.len() + path_len(path) + FINDING_TEXT;
        }
        let total = self.text.saturating_add(text).saturating_add(FINDING_TEXT);
        if total > MAX_FINDINGS_TEXT && self.kept > 0 {
            self.full = true;
            return false;
        }
        self.text = total;
        self.kept += 1;
        true
    }

    /// Pushes `error` onto `errors` when [`Findings::admit`] keeps it.
    pub(super) fn push(&mut self, errors: &mut Vec<LoadError>, error: LoadError) {
        if self.admit(&error) {
            errors.push(error);
        }
    }

    /// Whether errors were dropped.
    pub(super) fn is_full(&self) -> bool {
        self.full
    }
}

/// The length of `path` as written.
pub(super) fn path_len(path: &CallPath) -> usize {
    path.0.iter().map(|name| name.as_str().len() + 1).sum()
}

/// The call path of the first place in the entry `value`, named `entry`, that nests more than
/// [`MAX_ENTRY_NESTING`] mappings and lists, the entry's value counting as one: the entry's name,
/// then the `as`, else `call`, name of each enclosing mapping, names that do not parse left out.
/// `None` when it nests no deeper.
pub(super) fn nesting_past_the_limit(entry: &str, value: &Value) -> Option<CallPath> {
    let mut path: Vec<Name> = Name::parse(entry).into_iter().collect();
    deeper(value, 1, &mut path).then_some(CallPath(path))
}

/// Whether `value`, at `level`, nests past the limit; `path` holds the names down to it then.
fn deeper(value: &Value, level: usize, path: &mut Vec<Name>) -> bool {
    let children: Box<dyn Iterator<Item = &Value>> = match value {
        Value::Array(items) => Box::new(items.iter()),
        Value::Object(map) => Box::new(map.values()),
        _ => return false,
    };
    if level > MAX_ENTRY_NESTING {
        return true;
    }
    let name = value.as_object().and_then(|map| {
        map.get("as")
            .or_else(|| map.get("call"))
            .and_then(Value::as_str)
            .and_then(|name| Name::parse(name).ok())
    });
    let named = name.is_some();
    path.extend(name);
    for child in children {
        if deeper(child, level + 1, path) {
            return true;
        }
    }
    if named {
        path.pop();
    }
    false
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::pipeline::call::{Chain, ChainEntry};
    use crate::pipeline::load::EntryCategory;

    fn place() -> (SourceFile, EntryRef, CallPath) {
        (
            SourceFile::project("pipelines/a.yaml"),
            EntryRef::new(EntryCategory::Pipeline, "p"),
            CallPath::parse("p/a").unwrap(),
        )
    }

    #[test]
    fn the_size_of_a_chain_is_the_length_of_its_json() {
        let chain: Chain = serde_json::from_value(json!([
            { "call": "a", "after": [{ "call": "b", "after": ["stop"] }] },
            { "reset": { "call": "c", "rounds": "r" } },
            "stop",
        ]))
        .unwrap();
        assert!(matches!(chain.0[0], ChainEntry::Call(_)));
        let written = serde_json::to_string(&chain).unwrap();
        assert_eq!(size(&chain), written.len() as u64);
    }

    #[test]
    fn a_budget_refuses_every_payment_after_the_first_refused_one_and_reports_once() {
        let (file, entry, path) = place();
        let mut budget = Budget::default();
        assert!(budget.spend(MAX_WORK - 10));
        assert!(
            budget
                .refusal(Work::Expanding, &file, Some(&entry), &path)
                .is_none()
        );
        assert!(!budget.spend(11));
        assert!(budget.is_spent());
        assert!(
            !budget.spend(1),
            "a payment that would have fitted is refused too"
        );
        assert_eq!(budget.spent(), MAX_WORK - 10);
        let error = budget
            .refusal(Work::Expanding, &file, Some(&entry), &path)
            .expect("the first refusal is given");
        assert_eq!(error.code, LoadErrorCode::ExpansionTooLarge);
        assert_eq!(error.call_path, path);
        assert!(
            budget
                .refusal(Work::Expanding, &file, Some(&entry), &path)
                .is_none()
        );
    }

    #[test]
    fn the_tally_keeps_the_first_limit_passed() {
        let (file, entry, path) = place();
        let mut tally = Tally::default();
        assert!(tally.enter(&file, &entry, &path, MAX_CALL_DEPTH));
        assert!(!tally.enter(&file, &entry, &path, MAX_CALL_DEPTH + 1));
        assert!(!tally.enter(&file, &entry, &path, 1));
        let error = tally.into_error().unwrap();
        assert_eq!(error.code, LoadErrorCode::NestedTooDeep);
        let mut tally = Tally::default();
        for _ in 0..MAX_CALLS {
            assert!(tally.enter(&file, &entry, &path, 1));
        }
        assert!(!tally.enter(&file, &entry, &path, 1));
        assert_eq!(
            tally.into_error().unwrap().code,
            LoadErrorCode::TooManyCalls
        );
    }

    #[test]
    fn findings_stop_at_the_cap_and_keep_the_first() {
        let (file, ..) = place();
        let long = LoadError::new(
            LoadErrorCode::DuplicateName,
            file.clone(),
            "x".repeat(MAX_FINDINGS_TEXT),
        );
        let mut findings = Findings::default();
        let mut errors = Vec::new();
        findings.push(&mut errors, long.clone());
        findings.push(&mut errors, long);
        assert_eq!(errors.len(), 1);
        assert!(findings.is_full());
    }

    #[test]
    fn the_places_of_the_first_error_are_bounded_and_it_is_kept() {
        let (file, ..) = place();
        let mut findings = Findings::default();
        let places = (0..).take_while(|_| findings.room(1_000_000)).count();
        assert_eq!(places, MAX_FINDINGS_TEXT / (1_000_000 + FINDING_TEXT));
        assert!(!findings.room(1));
        let mut errors = Vec::new();
        findings.push(
            &mut errors,
            LoadError::new(LoadErrorCode::SequenceCycle, file, "a cycle"),
        );
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn nesting_is_counted_with_the_names_above() {
        let mut value = json!({ "call": "leaf" });
        for _ in 0..MAX_ENTRY_NESTING / 2 - 1 {
            value = json!({ "call": "hook", "after": [value] });
        }
        // 55 mappings and 54 lists: 109 levels.
        assert_eq!(nesting_past_the_limit("p", &value), None);
        let deeper = json!({ "as": "top", "after": [value] });
        let path = nesting_past_the_limit("p", &deeper).expect("111 levels");
        assert_eq!(path.0.len(), 1 + 1 + MAX_ENTRY_NESTING / 2 - 1);
        assert_eq!(path.0[1].as_str(), "top");
    }
}
