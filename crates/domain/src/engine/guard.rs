//! The rules of one frame: the guard of a backward transfer, how an `exceeded` chain's hold
//! ends, and the pass rule, as `docs/architecture/pipelines.md` §6.4 and §6.6 state them.
//!
//! Each rule takes a frame's state and the frame's call list in the compiled program, and gives
//! a new state, which a step puts into its plan unchanged. A rule refuses what the loader
//! refuses anyway with a [`GuardError`], before it changes anything, and never panics.

use std::fmt;

use super::state::{CounterKey, FrameState, Hold};
use crate::pipeline::load::{CallPlace, Counter, ProgramFrame};
use crate::pipeline::{CallSite, Name};

/// A guarded backward transfer, a `restart`, arriving at its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// The `restart` target, the guarded call site.
    pub guarded: Name,
    /// The place of the call whose chain issued it. Its `site` is the chain's root, the `from`
    /// of the guard.
    pub issuer: CallPlace,
    /// The resets of the issuing chain.
    pub resets: Vec<CounterKey>,
}

/// What the guard decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guarded {
    /// The transfer goes ahead: its resets applied, its counter raised, and the next pass
    /// started at its target.
    Ahead(FrameState),
    /// The transfer is cancelled at its counter's `max`: counters, pass and position as they
    /// were, and the resets held. The `exceeded` chain named runs instead of the call.
    Cancelled {
        /// The state, with its hold.
        state: FrameState,
        /// The guarded call site.
        guarded: Name,
        /// The index, counted from 0, of the guard's entry in the guarded site's `rounds`.
        rounds: usize,
    },
}

/// How an `exceeded` chain ends on its own frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExceededEnd {
    /// A person's `do_step`: the held resets apply and the guarded call runs once more.
    DoStep,
    /// `skip`.
    Skip,
    /// The chain falls off its end.
    FallThrough,
    /// `skip_to`.
    SkipTo,
    /// `exit`.
    Exit,
    /// `stop`.
    Stop,
    /// `rematch`.
    Rematch,
    /// A status leaves the chain.
    Status,
    /// An end from outside the chain, such as a failover or the frame's abandonment.
    CutOff,
}

/// What the rules refuse, which the loader refuses too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardError {
    /// The call list has no site of this name.
    UnknownSite(Name),
    /// The guarded call has no `rounds` entry whose `from` is the issuing chain's root.
    Unguarded {
        /// The guarded call site.
        guarded: Name,
        /// The issuing chain's root.
        from: Name,
    },
    /// The call list has no such counter.
    UnknownCounter(CounterKey),
    /// A `do_step` on a frame without a hold.
    NoHold,
    /// A reset of a counter that does not rank strictly below the counter the transfer
    /// consumes.
    ResetNotBelow {
        /// The counter reset.
        reset: CounterKey,
        /// The counter consumed.
        consumed: CounterKey,
    },
    /// A site's position that a frame's state cannot hold.
    PositionOutOfRange(usize),
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GuardError::UnknownSite(name) => write!(f, "the call list has no site `{name}`"),
            GuardError::Unguarded { guarded, from } => {
                write!(f, "`{guarded}` has no `rounds` entry from `{from}`")
            }
            GuardError::UnknownCounter(key) => write!(
                f,
                "the call list has no counter ({}, {})",
                key.guarded, key.from
            ),
            GuardError::NoHold => f.write_str("a `do_step` on a frame without a hold"),
            GuardError::ResetNotBelow { reset, consumed } => write!(
                f,
                "the reset of ({}, {}) does not rank below the consumed counter ({}, {})",
                reset.guarded, reset.from, consumed.guarded, consumed.from
            ),
            GuardError::PositionOutOfRange(index) => {
                write!(f, "the site position {index} is out of range")
            }
        }
    }
}

impl std::error::Error for GuardError {}

/// A call site's name in its call list: its `as`, else its `call`.
fn site_name(site: &CallSite) -> &Name {
    site.as_.as_ref().unwrap_or(&site.call)
}

/// The position of the site `name` in `list`, and the site.
fn site<'p>(list: &'p ProgramFrame, name: &Name) -> Result<(u32, &'p CallSite), GuardError> {
    let index = list
        .sites
        .iter()
        .position(|site| site_name(site) == name)
        .ok_or_else(|| GuardError::UnknownSite(name.clone()))?;
    let position = u32::try_from(index).map_err(|_| GuardError::PositionOutOfRange(index))?;
    Ok((position, &list.sites[index]))
}

/// The counter `key` of `list`.
fn counter<'p>(list: &'p ProgramFrame, key: &CounterKey) -> Result<&'p Counter, GuardError> {
    list.counters
        .iter()
        .find(|counter| counter.guarded == key.guarded && counter.from == key.from)
        .ok_or_else(|| GuardError::UnknownCounter(key.clone()))
}

impl FrameState {
    /// Decides the guarded backward transfer `transfer` in this frame, whose call list is
    /// `list`.
    ///
    /// A hold in place is dropped first, since a frame runs at most one `exceeded` chain and a
    /// transfer ends it. Below the counter's `max`, the resets apply, then the counter is raised
    /// and the next pass starts at the target. At `max`, the transfer is cancelled and its resets
    /// are held with the issuing call's place.
    pub fn transfer(
        &self,
        list: &ProgramFrame,
        transfer: &Transfer,
    ) -> Result<Guarded, GuardError> {
        let from = &transfer.issuer.site;
        site(list, from)?;
        let (target, guarded_site) = site(list, &transfer.guarded)?;
        let rounds = guarded_site
            .rounds
            .iter()
            .position(|entry| entry.from == *from)
            .ok_or_else(|| GuardError::Unguarded {
                guarded: transfer.guarded.clone(),
                from: from.clone(),
            })?;
        let consumed = CounterKey {
            guarded: transfer.guarded.clone(),
            from: from.clone(),
        };
        let bound = counter(list, &consumed)?;
        for reset in &transfer.resets {
            if counter(list, reset)?.rank <= bound.rank {
                return Err(GuardError::ResetNotBelow {
                    reset: reset.clone(),
                    consumed,
                });
            }
        }
        let mut state = self.clone();
        state.hold = None;
        let count = state.counters.get(&consumed);
        if count < bound.max {
            for reset in &transfer.resets {
                state.counters.set(reset.clone(), 0);
            }
            state.counters.set(consumed, count.saturating_add(1));
            return Ok(Guarded::Ahead(state.next_pass(target)));
        }
        state.hold = Some(Hold {
            issuer: transfer.issuer.clone(),
            guarded: transfer.guarded.clone(),
            rounds,
            resets: transfer.resets.clone(),
        });
        Ok(Guarded::Cancelled {
            state,
            guarded: transfer.guarded.clone(),
            rounds,
        })
    }

    /// Ends the `exceeded` chain that this frame, whose call list is `list`, runs.
    ///
    /// A person's `do_step` applies the held resets, clears the hold and starts the next pass at
    /// the guarded call, raising no counter. Every other end drops the hold and changes nothing
    /// else, so it leaves a frame without a hold as it was. Where control goes next is the
    /// step's to decide. A `restart` of another call is not an end here: it is a transfer, which
    /// drops the hold itself.
    pub fn end_exceeded(
        &self,
        list: &ProgramFrame,
        end: ExceededEnd,
    ) -> Result<FrameState, GuardError> {
        let mut state = self.clone();
        let Some(hold) = state.hold.take() else {
            return match end {
                ExceededEnd::DoStep => Err(GuardError::NoHold),
                _ => Ok(state),
            };
        };
        if end != ExceededEnd::DoStep {
            return Ok(state);
        }
        let (target, _) = site(list, &hold.guarded)?;
        for reset in &hold.resets {
            counter(list, reset)?;
        }
        for reset in hold.resets {
            state.counters.set(reset, 0);
        }
        Ok(state.next_pass(target))
    }

    /// This state with the next pass started at the site position `target`, where control
    /// moves.
    pub fn next_pass(&self, target: u32) -> FrameState {
        let mut state = self.clone();
        state.pass_targets.push(target);
        state.position = target;
        state
    }
}
