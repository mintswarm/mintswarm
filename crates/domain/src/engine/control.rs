//! Control expressions at a chain's root, as `docs/architecture/pipelines.md` §6.3 and the
//! section "How a step walks" of `docs/architecture/pipeline-engine.md` state them: `skip`,
//! `skip_to`, `restart`, `exit`, `stop`, `do_step` and `rematch`.
//!
//! The root is the site of the place of the call that holds the chain; for an `exceeded` chain,
//! that is the issuing call's site. An expression that ends the run applies before any further
//! work is planned.

use super::ending::{RefusedTo, Restarted, set_state};
use super::guard::{ExceededEnd, Transfer};
use super::plan::{DeletionReason, FrameRef, Plan};
use super::record::set_validity;
use super::revision::Validity;
use super::rewind;
use super::state::{CounterKey, ReportedFact, ResultEnd};
use super::step::StepError;
use super::timeout;
use super::walk::{Item, Walk};
use crate::ids::JobId;
use crate::pipeline::StatusKey;
use crate::pipeline::call::ChainEntry;
use crate::pipeline::load::{CallPlace, PlaceChain, PlaceError, PlaceStep};

/// The built-in that raises an escalation.
const ESCALATE: &str = "escalate";

/// A control expression, where it stands.
pub(super) struct At<'e> {
    /// The frame.
    pub(super) frame: FrameRef,
    /// The call that holds the chain; for an `exceeded` chain, the issuing call.
    pub(super) holder: CallPlace,
    /// The chain.
    pub(super) chain: PlaceChain,
    /// The expression's index among the chain's entries.
    pub(super) index: usize,
    /// The chain's entries.
    pub(super) entries: &'e [ChainEntry],
}

impl At<'_> {
    /// Whether the chain belongs to an `exceeded` chain, itself or below one of its calls.
    fn in_exceeded(&self) -> bool {
        let exceeded = |chain: &PlaceChain| matches!(chain, PlaceChain::Exceeded { .. });
        exceeded(&self.chain) || self.holder.steps.iter().any(|step| exceeded(&step.chain))
    }

    /// Whether the chain is a rewind chain, itself or below one of its calls.
    fn in_rewind(&self) -> bool {
        let rewind = |chain: &PlaceChain| matches!(chain, PlaceChain::Rewind { .. });
        rewind(&self.chain) || self.holder.steps.iter().any(|step| rewind(&step.chain))
    }

    /// Whether the chain's root call site ends through its status: the chain, or one that holds
    /// it, is a status handler.
    fn by_status(&self) -> bool {
        let status = |chain: &PlaceChain| {
            matches!(
                chain,
                PlaceChain::SiteStatus(_) | PlaceChain::ActionStatus(_)
            )
        };
        status(&self.chain) || self.holder.steps.iter().any(|step| status(&step.chain))
    }

    /// The chain's resets.
    fn resets(&self) -> Vec<CounterKey> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                ChainEntry::Reset(reset) => Some(CounterKey {
                    guarded: reset.call.clone(),
                    from: reset.rounds.clone(),
                }),
                _ => None,
            })
            .collect()
    }
}

impl Walk<'_> {
    /// Applies the control expression `at` and gives what follows it.
    pub(super) fn control(&self, plan: &mut Plan, at: At<'_>) -> Result<Option<Item>, StepError> {
        let Some(entry) = at.entries.get(at.index) else {
            return Ok(None);
        };
        let in_rewind = at.in_rewind();
        if in_rewind || matches!(entry, ChainEntry::Stop | ChainEntry::Rematch) {
            // A control expression adds no path in a rewind chain: it ends that chain, as running
            // out does, and changes no frame, hold or run. In a sequence frame that a rewind
            // chain's call entered, `stop` and `rematch`, which would end the run, end that chain
            // the same way; the frame's other expressions act on that frame.
            let mut place = at.holder.clone();
            place.steps.push(PlaceStep {
                chain: at.chain.clone(),
                index: at.index,
            });
            match rewind::root(&self.view(plan), &at.frame, &place)? {
                Some((chain, _)) => {
                    self.retire(plan, &chain)?;
                    return Ok(None);
                }
                None if in_rewind => return Err(PlaceError::UnknownStep(place.steps.len()).into()),
                None => {}
            }
        }
        self.end_timed_calls(plan, &at, entry)?;
        let exceeded = at.in_exceeded();
        let frame = at.frame.clone();
        match entry {
            ChainEntry::Skip => {
                let end = if exceeded {
                    ExceededEnd::Skip
                } else {
                    self.invalidate_root(plan, &at)?;
                    ExceededEnd::CutOff
                };
                Ok(Some(self.past_root(plan, &frame, &at.holder, end)?))
            }
            ChainEntry::SkipTo(target) => {
                self.endings().clear(plan, &frame)?;
                if exceeded {
                    self.end_hold(plan, &frame, ExceededEnd::SkipTo)?;
                } else if at.by_status() {
                    self.invalidate_root(plan, &at)?;
                }
                let position = self.position(plan, &frame, target)?;
                Ok(Some(Item::Site { frame, position }))
            }
            ChainEntry::Restart(target) => self.restart(plan, &at, target).map(Some),
            ChainEntry::Exit(outcome) => {
                self.endings().clear(plan, &frame)?;
                if exceeded {
                    self.end_hold(plan, &frame, ExceededEnd::Exit)?;
                } else if at.by_status() {
                    self.invalidate_root(plan, &at)?;
                }
                Ok(Some(Item::Leave {
                    frame,
                    outcome: outcome.clone(),
                }))
            }
            ChainEntry::Stop => {
                self.end_hold(plan, &frame, ExceededEnd::Stop)?;
                match self.chain_escalation(plan, &at) {
                    Some(escalation) => {
                        self.endings().hand_over(plan, &escalation)?;
                    }
                    None => self.endings().stop(plan)?,
                }
                Ok(None)
            }
            ChainEntry::DoStep => {
                self.endings().clear(plan, &frame)?;
                let state = self.frame_state(plan, &frame)?;
                let list = self.list(plan, &frame)?;
                let next = state.end_exceeded(list, ExceededEnd::DoStep)?;
                let position = next.position as usize;
                set_state(plan, &frame, next);
                Ok(Some(Item::Site { frame, position }))
            }
            ChainEntry::Rematch => {
                self.end_hold(plan, &frame, ExceededEnd::Rematch)?;
                self.endings().rematch(plan)?;
                Ok(None)
            }
            ChainEntry::Call(_) | ChainEntry::Reset(_) => Ok(None),
        }
    }

    /// A control expression in a timeout chain ends the wait of the waiting call whose chain holds
    /// it, before it acts, however it then acts: the call's own job ends through `end_job` as
    /// `deadline`, a human call's assignment goes to its frame, and what blocks it is withdrawn. A
    /// `stop` or a `rematch` in a frame that a call of a timeout chain entered, at any depth, ends
    /// that waiting call's wait the same way, since it ends the run.
    fn end_timed_calls(
        &self,
        plan: &mut Plan,
        at: &At<'_>,
        entry: &ChainEntry,
    ) -> Result<(), StepError> {
        let mut place = at.holder.clone();
        place.steps.push(PlaceStep {
            chain: at.chain.clone(),
            index: at.index,
        });
        let mut calls: Vec<(FrameRef, CallPlace)> = timeout::timed_calls(&place)
            .into_iter()
            .map(|call| (at.frame.clone(), call))
            .collect();
        if matches!(entry, ChainEntry::Stop | ChainEntry::Rematch) {
            calls.extend(timeout::entering_timed_calls(&self.view(plan), &at.frame));
        }
        for (frame, call) in calls {
            if let Some(job) = timeout::own_job(self.state, &frame, &call) {
                self.endings()
                    .end_job(plan, &job.id, DeletionReason::Deadline)?;
            }
        }
        Ok(())
    }

    /// A `restart` of `target` issued by the call that holds the chain: ahead, control moves to
    /// the target in the next pass; cancelled, the guard's `exceeded` chain runs below the issuing
    /// call; refused, the issuing call's `failed` goes where the refusal says.
    fn restart(
        &self,
        plan: &mut Plan,
        at: &At<'_>,
        target: &crate::pipeline::Name,
    ) -> Result<Item, StepError> {
        let frame = &at.frame;
        let issuer = &at.holder;
        let transfer = Transfer {
            guarded: target.clone(),
            issuer: issuer.clone(),
            resets: at.resets(),
        };
        let has_result = self.view(plan).results().any(|result| {
            !result.late
                && result.frame == *frame
                && result.place == issuer
                && matches!(result.end, ResultEnd::Outcome(_) | ResultEnd::Status { .. })
        });
        let ran_with = if has_result {
            None
        } else {
            Some(self.rebind(plan, frame, issuer)?)
        };
        let restarted = self
            .endings()
            .restart(plan, frame, &transfer, ran_with.as_deref())?;
        Ok(match restarted {
            Restarted::Ahead => {
                let position = self.frame_state(plan, frame)?.position as usize;
                Item::Site {
                    frame: frame.clone(),
                    position,
                }
            }
            Restarted::Cancelled { guarded, rounds } => Item::Chain {
                frame: frame.clone(),
                holder: issuer.clone(),
                chain: PlaceChain::Exceeded { guarded, rounds },
                from: 0,
            },
            Restarted::Refused(RefusedTo::Handler) => Item::Status {
                frame: frame.clone(),
                place: issuer.clone(),
                status: StatusKey::Failed,
            },
            Restarted::Refused(RefusedTo::Up) => Item::Up {
                frame: frame.clone(),
                place: issuer.clone(),
                status: StatusKey::Failed,
            },
            Restarted::Refused(RefusedTo::CallList) => Item::Out {
                frame: frame.clone(),
                status: StatusKey::Failed,
            },
        })
    }

    /// The escalation that the chain's latest `escalate` call before the expression raised;
    /// `None` when the chain has no `escalate` call before it, or its result names none.
    fn chain_escalation(&self, plan: &Plan, at: &At<'_>) -> Option<JobId> {
        let latest = (0..at.index).rev().find(|index| {
            matches!(&at.entries[*index], ChainEntry::Call(site) if site.call.as_str() == ESCALATE)
        })?;
        let mut place = at.holder.clone();
        place.steps.push(PlaceStep {
            chain: at.chain.clone(),
            index: latest,
        });
        let view = self.view(plan);
        let result = view
            .results()
            .filter(|result| result.frame == at.frame && *result.place == place)
            .last()?;
        result.facts.iter().find_map(|fact| match fact {
            ReportedFact::Escalated(escalation) => Some(escalation.clone()),
            _ => None,
        })
    }

    /// Marks invalidated the valid revisions of the chain's root call site in its pass, which a
    /// `skip` or a status ends after the call has finished.
    fn invalidate_root(&self, plan: &mut Plan, at: &At<'_>) -> Result<(), StepError> {
        let FrameRef::Stored(id) = &at.frame else {
            return Ok(());
        };
        let keys: Vec<_> = self
            .view(plan)
            .revisions()
            .filter(|revision| revision.validity == Validity::Valid)
            .filter(|revision| {
                revision.key.frame == *id
                    && revision.key.place.site == at.holder.site
                    && revision.key.place.pass == at.holder.pass
            })
            .map(|revision| revision.key.clone())
            .collect();
        for key in keys {
            set_validity(plan, &key, Validity::Invalidated);
        }
        Ok(())
    }
}
