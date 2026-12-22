//! The place of one call in a frame of a compiled program ([`CallPlace`]), and the lookup that
//! follows one to its call ([`CompiledProgram::resolve_place`]), and what the call's references
//! read ([`CompiledProgram::read_scope`]).
//!
//! An occurrence of the program ([`ProgramCall`]) does not name a call. Calls that agree on path,
//! site, reach and limit level share one, whatever chain holds them: in
//! `x: [fix, { restart: a }]` and `y: [fix, stop]` on one call site, both calls of `fix` are one
//! occurrence, yet they go on differently. A place tells them apart by the chain and the index.
//!
//! The lookup walks the program from the frame's call site, with the chains and the reach that
//! the loader's walk uses ([`site_slots`], [`action_slots`], [`Slot::reach`]). It only follows the
//! steps it is given: whether a chain of the issuing call holds the `restart` behind an `exceeded`
//! step is not its question.

use std::fmt;

use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use super::assignment::Direction;
use super::program::{CompiledProgram, ProgramCall, ProgramFrame, ProgramFrameKey, ProgramPlace};
use super::resolve::{child_path, site_name};
use super::walk::{LimitLevel, Reach, Slot, action_slots, site_slots};
use crate::pipeline::action::{Action, ActionImpl, StatusKey};
use crate::pipeline::call::{CallSite, ChainEntry};
use crate::pipeline::refs::CallPath;
use crate::pipeline::scalar::{Name, Outcome};

/// The place of one call in a frame: the pass, the call site of the frame's call list, and one
/// step per chain between that site and the call.
///
/// It has one JSON form, with every key always written, and reads only that form, whatever its
/// spacing and key order.
///
/// An `exceeded` step stands below the call that issued the cancelled transfer, though the chain
/// belongs to the guarded call. When the transfer out of an `exceeded` chain is exhausted too,
/// there are two cases:
///
/// - the `restart` is written directly in the `exceeded` chain: no call of that chain issued it,
///   so the new step replaces that chain's step, below the same issuing call;
/// - the `restart` is issued by a call in the `exceeded` chain, from a chain of that call's own:
///   the new step is added below that call, so the place holds two `exceeded` steps.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct CallPlace {
    /// The frame's pass, counted from 1.
    pub pass: u32,
    /// The call site of the frame's call list, by its name there: its `as`, else its `call`.
    pub site: Name,
    /// The steps from that site to the call; empty for the site itself.
    pub steps: Vec<PlaceStep>,
}

/// One step of a [`CallPlace`]: a chain and the call in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PlaceStep {
    /// The chain, of the call the steps before lead to.
    pub chain: PlaceChain,
    /// The call's position among all entries of the chain, counted from 0, control expressions
    /// and resets included.
    pub index: usize,
}

/// The chain of a [`PlaceStep`]: one a call site holds, or one the called action holds itself.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceChain {
    /// The call site's outcome chain under the key that was taken, which can be `default`.
    SiteOutcome(Name),
    /// The call site's `on_status` handler of a status.
    SiteStatus(StatusKey),
    /// The call site's `before` hook.
    SiteBefore,
    /// The call site's `after` hook.
    SiteAfter {
        /// The outcome still to be dispatched once the hook ends.
        outcome: Outcome,
    },
    /// The `then` chain of the call site's `timeouts` step at an index, counted from 0.
    Timeout(usize),
    /// The `exceeded` chain that runs in place of a guarded call, issued by the call the steps
    /// before lead to.
    Exceeded {
        /// The guarded call site of the frame's call list.
        guarded: Name,
        /// The index of the entry in the guarded site's `rounds`, counted from 0. The entry's
        /// `from` is the place's `site`.
        rounds: usize,
    },
    /// The called action's own outcome chain under the key that was taken, which can be
    /// `default`.
    ActionOutcome(Name),
    /// The called action's own `on_status` handler of a status.
    ActionStatus(StatusKey),
    /// The called action's `before` hook.
    ActionBefore,
    /// The called action's `after` hook.
    ActionAfter {
        /// The outcome still to be dispatched once the hook ends.
        outcome: Outcome,
    },
    /// The called action's `rewind` chain.
    Rewind {
        /// Which run of the chain it is, counted from 1.
        run: u32,
    },
}

impl PlaceChain {
    /// The slot of the chain in its holder; the guarded call is the holder of an `exceeded` one.
    fn slot(&self) -> Slot {
        match self {
            PlaceChain::SiteOutcome(key) => Slot::SiteOutcome(key.clone()),
            PlaceChain::SiteStatus(status) => Slot::SiteStatus(*status),
            PlaceChain::SiteBefore => Slot::SiteBefore,
            PlaceChain::SiteAfter { .. } => Slot::SiteAfter,
            PlaceChain::Timeout(at) => Slot::Timeout(*at),
            PlaceChain::Exceeded { rounds, .. } => Slot::Rounds(*rounds),
            PlaceChain::ActionOutcome(key) => Slot::ActionOutcome(key.clone()),
            PlaceChain::ActionStatus(status) => Slot::ActionStatus(*status),
            PlaceChain::ActionBefore => Slot::ActionBefore,
            PlaceChain::ActionAfter { .. } => Slot::ActionAfter,
            PlaceChain::Rewind { .. } => Slot::Rewind,
        }
    }

    /// Whether `other` is the same chain, leaving out the outcome an `after` hook holds.
    fn same_chain(&self, other: &PlaceChain) -> bool {
        match (self, other) {
            (PlaceChain::SiteAfter { .. }, PlaceChain::SiteAfter { .. })
            | (PlaceChain::ActionAfter { .. }, PlaceChain::ActionAfter { .. }) => true,
            _ => self == other,
        }
    }
}

impl CallPlace {
    /// Whether `other` is the same call of the frame, perhaps in another pass: it compares the
    /// site and the steps, a `rewind` step's run included, and leaves out the pass and the outcome
    /// an `after` step holds.
    pub fn same_call(&self, other: &CallPlace) -> bool {
        self.site == other.site
            && self.steps.len() == other.steps.len()
            && self
                .steps
                .iter()
                .zip(&other.steps)
                .all(|(a, b)| a.index == b.index && a.chain.same_chain(&b.chain))
    }

    /// The place of the call that the first `steps` steps lead to: one that holds this call, or
    /// this call itself when it has no more steps.
    pub(crate) fn holder(&self, steps: usize) -> CallPlace {
        CallPlace {
            pass: self.pass,
            site: self.site.clone(),
            steps: self.steps.iter().take(steps).cloned().collect(),
        }
    }
}

/// Reads a place and refuses any JSON that the place read from it does not write: a list for a
/// mapping, and an unknown, a missing or a repeated key.
impl<'de> Deserialize<'de> for CallPlace {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            pass: u32,
            site: Name,
            steps: Vec<PlaceStep>,
        }

        let UniqueKeys(value) = UniqueKeys::deserialize(deserializer)?;
        let Fields { pass, site, steps } = Fields::deserialize(&value).map_err(D::Error::custom)?;
        let place = CallPlace { pass, site, steps };
        let written = serde_json::to_value(&place).map_err(D::Error::custom)?;
        if written != value {
            return Err(D::Error::custom(format!(
                "a call place is written as {written}, not {value}"
            )));
        }
        Ok(place)
    }
}

/// The JSON of a place: numbers, strings, lists and mappings, with no key repeated in a mapping,
/// which a [`Value`] would drop.
struct UniqueKeys(Value);

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;

        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = UniqueKeys;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a part of a call place: a count, a string, a list or a mapping")
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<UniqueKeys, E> {
                Ok(UniqueKeys(value.into()))
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<UniqueKeys, E> {
                Ok(UniqueKeys(value.into()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<UniqueKeys, A::Error> {
                let mut items = Vec::new();
                while let Some(UniqueKeys(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(UniqueKeys(Value::Array(items)))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<UniqueKeys, A::Error> {
                let mut entries = Map::new();
                while let Some((key, UniqueKeys(value))) = map.next_entry::<String, _>()? {
                    if entries.contains_key(&key) {
                        return Err(A::Error::custom(format!("the key `{key}` is repeated")));
                    }
                    entries.insert(key, value);
                }
                Ok(UniqueKeys(Value::Object(entries)))
            }
        }

        deserializer.deserialize_any(UniqueVisitor)
    }
}

/// A call a place leads to ([`CompiledProgram::resolve_place`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlacedCall<'p> {
    /// Its call path. Below an `exceeded` step it runs through the guarded call.
    pub path: CallPath,
    /// Its call site, substituted.
    pub site: &'p CallSite,
    /// Its occurrence, which it may share with other calls.
    pub occurrence: &'p ProgramCall,
    /// What the occurrence holds in the frame: its guards and its state.
    pub place: &'p ProgramPlace,
    /// The entries that follow it in its chain; empty for a site of the frame's call list.
    pub following: &'p [ChainEntry],
    /// The frame it expands to, when it calls a sequence.
    pub expands: Option<ProgramFrameKey>,
}

/// What the references of the call at a place read: the call list, whose inputs `$in.<name>`
/// names, and where the reader sits in that list ([`CompiledProgram::read_scope`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadScope {
    /// Whose call list and inputs it reads.
    pub holder: Holder,
    /// The reader's position in that list, the index of a site or the length of the list.
    pub at: usize,
    /// Whether the site at [`at`](ReadScope::at) has run before the reader.
    pub after: bool,
    /// Whether the reader stands in a `rewind` chain of the holder, which reads also what was
    /// invalidated.
    pub rewind: bool,
}

/// Whose call list and inputs a reader reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// Those of the frame it stands in.
    Frame,
    /// Those of an action whose own chain it stands in: the action of the call that the first
    /// `steps` steps of the reader's place lead to. Only a sequence has a call list.
    Call {
        /// The number of steps.
        steps: usize,
    },
}

impl ReadScope {
    /// Whether a reference to the site at the position `producer` of the list reads forward or
    /// backward, as the loader's definite-assignment check decides it.
    pub fn direction(&self, producer: usize) -> Direction {
        if producer < self.at || (producer == self.at && self.after) {
            Direction::Forward
        } else {
            Direction::Backward
        }
    }
}

/// Why a place leads to no call.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlaceError {
    /// The program has no such frame.
    UnknownFrame,
    /// The frame's call list has no site of this name.
    UnknownSite(Name),
    /// The step at this index, counted from 0, names a chain or a guard that is not there, or an
    /// entry of its chain that is no call.
    UnknownStep(usize),
    /// The program holds no occurrence in the frame for the call at this path.
    NoOccurrence(CallPath),
}

impl fmt::Display for PlaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaceError::UnknownFrame => f.write_str("the program has no such frame"),
            PlaceError::UnknownSite(site) => {
                write!(f, "the frame's call list has no site `{site}`")
            }
            PlaceError::UnknownStep(step) => {
                write!(f, "step {step} of the call place leads to no call")
            }
            PlaceError::NoOccurrence(path) => {
                write!(f, "the program has no occurrence in the frame for {path}")
            }
        }
    }
}

impl std::error::Error for PlaceError {}

/// Whether `step`, the last of its place when `last` holds, is a default rewind's: a `rewind` step
/// at index 0 below a call whose action, `own`, has no `rewind` chain, as a built-in never has.
/// Such a place stands for the built-in's own undo of what that call made, so it leads to the call
/// itself.
fn is_default_rewind(step: &PlaceStep, last: bool, own: Option<&Action>) -> bool {
    last && step.index == 0
        && matches!(step.chain, PlaceChain::Rewind { .. })
        && own.is_none_or(|action| action.rewind.0.is_empty())
}

/// The site of `frame`'s call list named `name`.
fn named<'p>(frame: &'p ProgramFrame, name: &Name) -> Option<&'p CallSite> {
    frame.sites.iter().find(|site| site_name(site) == name)
}

impl CompiledProgram {
    /// The call at `place` in the frame `key`, with its occurrence, the entries that follow it
    /// and, for a sequence, the frame it expands to. The place's pass, the outcome of an `after`
    /// step and the run of a `rewind` step are the run's, so they are not checked.
    ///
    /// A place whose last step is a `rewind` step at index 0, below a call whose action has no
    /// `rewind` chain, is that call's default rewind, and leads to the call itself: a built-in
    /// undoes what it made with no chain of the program.
    pub fn resolve_place(
        &self,
        key: &ProgramFrameKey,
        place: &CallPlace,
    ) -> Result<PlacedCall<'_>, PlaceError> {
        let frame = self.frame(key).ok_or(PlaceError::UnknownFrame)?;
        let root = |site| self.placed(key, &key.path, site, Reach::Ordinary, &[]);
        let site =
            named(frame, &place.site).ok_or_else(|| PlaceError::UnknownSite(place.site.clone()))?;
        let mut at = root(site)?;
        for (number, step) in place.steps.iter().enumerate() {
            let unknown = || PlaceError::UnknownStep(number);
            if let PlaceChain::Exceeded { guarded, rounds } = &step.chain {
                let site = named(frame, guarded).ok_or_else(unknown)?;
                let entry = site.rounds.get(*rounds).ok_or_else(unknown)?;
                if entry.from != place.site {
                    return Err(unknown());
                }
                at = root(site)?;
            }
            let slot = step.chain.slot();
            let own = at.occurrence.action.as_ref();
            if is_default_rewind(step, number + 1 == place.steps.len(), own) {
                return Ok(at);
            }
            let (_, chain) = site_slots(at.site)
                .chain(own.into_iter().flat_map(action_slots))
                .find(|(found, _)| *found == slot)
                .ok_or_else(unknown)?;
            let Some(ChainEntry::Call(site)) = chain.0.get(step.index) else {
                return Err(unknown());
            };
            let reach = slot.reach(at.occurrence.reach);
            at = self.placed(key, &at.path, site, reach, &chain.0[step.index + 1..])?;
        }
        Ok(at)
    }

    /// What the references of the call at `place` in the frame `key` read. It refuses every place
    /// that [`resolve_place`](CompiledProgram::resolve_place) refuses.
    ///
    /// The last step that changes the holder decides. A chain of a call-list site reads the
    /// frame's list from that site, with the site's own output before it in an `after` hook and an
    /// outcome chain, and an `exceeded` chain reads so whoever issued it. An action's own chain
    /// reads that action's inputs and list: from the list's start in `before`, `on_status` and
    /// `rewind`, from its end in `after` and the outcome chains. Every other chain reads as the
    /// call that holds it.
    pub fn read_scope(
        &self,
        key: &ProgramFrameKey,
        place: &CallPlace,
    ) -> Result<ReadScope, PlaceError> {
        self.resolve_place(key, place)?;
        let root = self
            .frame(key)
            .ok_or(PlaceError::UnknownFrame)?
            .sites
            .iter()
            .position(|site| site_name(site) == &place.site)
            .ok_or_else(|| PlaceError::UnknownSite(place.site.clone()))?;
        let mut scope = ReadScope {
            holder: Holder::Frame,
            at: root,
            after: false,
            rewind: false,
        };
        for (steps, step) in place.steps.iter().enumerate() {
            let own = |at, after, rewind| ReadScope {
                holder: Holder::Call { steps },
                at,
                after,
                rewind,
            };
            scope = match &step.chain {
                PlaceChain::SiteOutcome(_) | PlaceChain::SiteAfter { .. } if steps == 0 => {
                    ReadScope {
                        after: true,
                        ..scope
                    }
                }
                PlaceChain::SiteOutcome(_)
                | PlaceChain::SiteAfter { .. }
                | PlaceChain::SiteStatus(_)
                | PlaceChain::SiteBefore
                | PlaceChain::Timeout(_) => scope,
                PlaceChain::Exceeded { .. } => ReadScope {
                    holder: Holder::Frame,
                    at: root,
                    after: true,
                    rewind: false,
                },
                PlaceChain::ActionBefore | PlaceChain::ActionStatus(_) => own(0, false, false),
                PlaceChain::Rewind { .. } => own(0, false, true),
                PlaceChain::ActionOutcome(_) | PlaceChain::ActionAfter { .. } => {
                    let holder = self.resolve_place(key, &place.holder(steps))?;
                    let calls = match holder.occurrence.action.as_ref().map(|a| &a.impl_) {
                        Some(ActionImpl::Sequence { calls }) => calls.len(),
                        _ => 0,
                    };
                    own(calls, true, false)
                }
            };
        }
        Ok(scope)
    }

    /// The call of `site` below `holder` in the frame `key`.
    fn placed<'p>(
        &'p self,
        key: &ProgramFrameKey,
        holder: &CallPath,
        site: &'p CallSite,
        reach: Reach,
        following: &'p [ChainEntry],
    ) -> Result<PlacedCall<'p>, PlaceError> {
        let path = child_path(holder, site);
        let Some((occurrence, place)) = self
            .occurrence(&path, site, reach, LimitLevel::Outside)
            .and_then(|occurrence| Some((occurrence, occurrence.place_in(Some(key))?)))
        else {
            return Err(PlaceError::NoOccurrence(path));
        };
        let sequence = matches!(
            occurrence.action.as_ref().map(|action| &action.impl_),
            Some(ActionImpl::Sequence { .. })
        );
        let expands = sequence.then(|| ProgramFrameKey {
            path: path.clone(),
            call: Some(site.clone()),
        });
        Ok(PlacedCall {
            path,
            site,
            occurrence,
            place,
            following,
            expands,
        })
    }
}
