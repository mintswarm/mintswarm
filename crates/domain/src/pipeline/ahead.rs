//! Whether an agent call lies ahead of a run's active frames in its compiled program
//! ([`agent_call_ahead`]), which tells a person that no stage could take in what they sent.
//!
//! The walk reads each active frame's call list from the frame's position on. At each call it
//! meets it counts the call itself, enters the call list of a sequence call, and follows the
//! chains of its routes, hooks, timeouts and `exceeded` entries: a call in a chain counts, and a
//! `restart` or `skip_to` goes on from its target in the frame. It counts any call whose action
//! runs an agent, whatever the call does with what it is given.

use std::collections::HashSet;

use super::action::ActionImpl;
use super::call::{CallSite, Chain, ChainEntry};
use super::load::{CompiledProgram, ProgramCall, site_name};
use super::refs::CallPath;

/// An active frame of a run, as its stored row gives it: the call path of the call list it runs,
/// a pipeline's name or a sequence call's path, and its current call index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveFrame {
    /// The call path of its call list.
    pub path: CallPath,
    /// The index of its current call.
    pub position: usize,
}

/// Whether a call whose action runs an agent is reachable in `program` from any of `frames`, a
/// run's active frames; false for no frame. A path that expands more than one call list counts
/// each of them. A frame's current call does not enter the call list of a sequence that is itself
/// one of `frames`, which is walked from its own position.
pub fn agent_call_ahead(program: &CompiledProgram, frames: &[ActiveFrame]) -> bool {
    let active: HashSet<CallPath> = frames.iter().map(|frame| frame.path.clone()).collect();
    let mut walk = Walk {
        program,
        active,
        seen: HashSet::new(),
    };
    frames.iter().any(|frame| {
        let count = program.frames.get(&frame.path).map_or(0, Vec::len);
        (0..count).any(|which| walk.list(&frame.path, which, frame.position, true))
    })
}

/// One walk of a program, with the frame positions it has walked from.
struct Walk<'p> {
    program: &'p CompiledProgram,
    active: HashSet<CallPath>,
    seen: HashSet<(CallPath, usize, usize)>,
}

impl<'p> Walk<'p> {
    /// Walks call list `which` at `path` from `from` on. `current` is set for an active frame's
    /// own position, whose call does not enter an active sequence frame.
    fn list(&mut self, path: &CallPath, which: usize, from: usize, current: bool) -> bool {
        let program = self.program;
        let Some(frame) = program
            .frames
            .get(path)
            .and_then(|frames| frames.get(which))
        else {
            return false;
        };
        for at in from..frame.sites.len() {
            if !self.seen.insert((path.clone(), which, at)) {
                return false;
            }
            let entering = !(current && at == from);
            if self.call(path, which, &frame.sites[at], path, entering) {
                return true;
            }
        }
        false
    }

    /// Whether the call `site` below `holder`, in call list `which` at `frame`, or what it leads
    /// to, runs an agent. `entering` is false when a sequence it calls must not be entered.
    fn call(
        &mut self,
        frame: &CallPath,
        which: usize,
        site: &CallSite,
        holder: &CallPath,
        entering: bool,
    ) -> bool {
        let program = self.program;
        let mut path = holder.clone();
        path.0.push(site_name(site).clone());
        let occurrences: Vec<&ProgramCall> = program
            .calls
            .get(&path)
            .map(|entry| {
                entry
                    .occurrences
                    .iter()
                    .filter(|call| call.site == *site)
                    .collect()
            })
            .unwrap_or_default();
        for occurrence in &occurrences {
            match occurrence.action.as_ref().map(|action| &action.impl_) {
                Some(ActionImpl::Agent { .. }) => return true,
                Some(ActionImpl::Sequence { .. }) if entering || !self.active.contains(&path) => {
                    let count = program.frames.get(&path).map_or(0, Vec::len);
                    for inner in 0..count {
                        let expands = program.frames[&path][inner].call.as_ref() == Some(site);
                        if expands && self.list(&path, inner, 0, false) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        let mut chains: Vec<&Chain> = vec![&site.before, &site.after];
        chains.extend(site.rounds.iter().map(|entry| &entry.exceeded));
        chains.extend(site.timeouts.iter().map(|step| &step.then));
        for occurrence in &occurrences {
            let routing = &occurrence.routing;
            chains.extend(routing.outcomes.values().map(|route| &route.chain));
            chains.extend(routing.statuses.values().map(|route| &route.chain));
            if let Some(action) = &occurrence.action {
                chains.extend([&action.before, &action.after]);
            }
        }
        chains
            .into_iter()
            .any(|chain| self.chain(frame, which, chain, &path))
    }

    /// Whether `chain`, of the call at `holder` in call list `which` at `frame`, leads to an
    /// agent call.
    fn chain(&mut self, frame: &CallPath, which: usize, chain: &Chain, holder: &CallPath) -> bool {
        let program = self.program;
        for entry in &chain.0 {
            let found = match entry {
                ChainEntry::Call(site) => self.call(frame, which, site, holder, true),
                ChainEntry::Restart(target) | ChainEntry::SkipTo(target) => program
                    .frames
                    .get(frame)
                    .and_then(|frames| frames.get(which))
                    .and_then(|list| list.sites.iter().position(|s| site_name(s) == target))
                    .is_some_and(|at| self.list(frame, which, at, false)),
                _ => false,
            };
            if found {
                return true;
            }
        }
        false
    }
}
