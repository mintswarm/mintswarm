//! The walk of one step: a work list of what is still to do, each item named by a frame and a
//! place, popped one at a time until the plan reaches a wait. Each item calls the landed rules,
//! and where to go on is read from the place alone, so a state read back mid-frame goes on as
//! before.

use super::bind::{Binding, bind};
use super::ending::{Endings, in_rewind, set_state};
use super::guard::{ExceededEnd, GuardError};
use super::invocation::{Advanced, Invocations};
use super::plan::{
    EdgeEnd, FrameRef, JobRef, NewFrame, PayloadChange, PayloadUpdate, Plan, PlannedResult,
    PlannedWork,
};
use super::record::record_copies;
use super::revision::RevisionRef;
use super::rewind::{self, Chain};
use super::state::{EnteredBy, FrameState, Owner, PreviousRun, ResultEnd, RunState};
use super::step::{StepError, is_human_action};
use super::subject::{Subject, is_await_event};
use super::timeout;
use super::view::ResourceRef;
use super::view::{RunView, ViewError};
use crate::ids::{FrameId, JobId};
use crate::pipeline::builtins::Executor;
use crate::pipeline::call::ChainEntry;
use crate::pipeline::load::{
    CallPlace, CompiledProgram, PlaceChain, PlaceError, PlaceStep, PlacedCall, ProgramFrame,
    RouteSource, site_name,
};
use crate::pipeline::{Name, Outcome, StatusKey};

/// The routing key of a `default` route.
const DEFAULT: &str = "default";

/// The outcome of a call list that falls off its end.
const DONE: &str = "done";

/// What one step reads.
#[derive(Debug, Clone, Copy)]
pub(super) struct Walk<'a> {
    /// The run's compiled program.
    pub(super) program: &'a CompiledProgram,
    /// Its stored state.
    pub(super) state: &'a RunState,
    /// The opening run; `None` when there is none.
    pub(super) opening: Option<&'a PreviousRun>,
    /// The run's pull request, which an `await_event` call waits on; `None` when it has none.
    pub(super) subject: Option<&'a Subject>,
    /// The job whose end the step handles; `None` when it handles none.
    pub(super) finished: Option<&'a JobId>,
}

/// One thing the walk still has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Item {
    /// What an invocation rule gave.
    Advanced(Advanced),
    /// Go on after the call at `place`, whose invocation and routing have ended.
    After {
        /// The call's frame.
        frame: FrameRef,
        /// The call's place.
        place: CallPlace,
    },
    /// Run the entries of `chain` of the call at `holder` from the index `from` on.
    Chain {
        /// The frame.
        frame: FrameRef,
        /// The call that holds the chain; for an `exceeded` chain, the issuing call.
        holder: CallPlace,
        /// The chain.
        chain: PlaceChain,
        /// The first entry to run.
        from: usize,
    },
    /// Route the recorded status of the call at `place`: its handler, else up.
    Status {
        /// The call's frame.
        frame: FrameRef,
        /// The call's place.
        place: CallPlace,
        /// The status.
        status: StatusKey,
    },
    /// The status of the call at `place` passes up: a hook's to its holder's batch, any other
    /// call's out of the call list.
    Up {
        /// The call's frame.
        frame: FrameRef,
        /// The call's place.
        place: CallPlace,
        /// The status.
        status: StatusKey,
    },
    /// The status leaves the call list of `frame`.
    Out {
        /// The frame.
        frame: FrameRef,
        /// The status.
        status: StatusKey,
    },
    /// Control moves to the site at `position` of `frame`, in its current pass; past the last
    /// site the frame leaves with `done`.
    Site {
        /// The frame.
        frame: FrameRef,
        /// The site's index, counted from 0.
        position: usize,
    },
    /// `frame` leaves with `outcome`.
    Leave {
        /// The frame.
        frame: FrameRef,
        /// The outcome.
        outcome: Outcome,
    },
    /// A status leaves the rewind chain `chain`, which has failed.
    Failed(Failed),
}

/// A rewind chain that a status has left: the step's end phase escalates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Failed {
    /// The chain.
    pub(super) chain: Chain,
    /// The status.
    pub(super) status: StatusKey,
}

impl<'a> Walk<'a> {
    /// The invocation rules over this run.
    pub(super) fn invocations(&self) -> Invocations<'a> {
        Invocations {
            program: self.program,
            state: self.state,
            opening: self.opening,
            subject: self.subject,
            finished: self.finished,
        }
    }

    /// The ending rules over this run.
    pub(super) fn endings(&self) -> Endings<'a> {
        Endings {
            program: self.program,
            state: self.state,
            finished: self.finished,
        }
    }

    pub(super) fn view<'p>(&self, plan: &'p Plan) -> RunView<'p>
    where
        'a: 'p,
    {
        RunView {
            program: self.program,
            state: self.state,
            plan,
            opening: self.opening,
        }
    }

    /// The call at `place` in `frame`.
    pub(super) fn placed(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<PlacedCall<'a>, StepError> {
        let key = self.view(plan).program_key(frame)?;
        Ok(self.program.resolve_place(&key, place)?)
    }

    /// Whether the call at `place` in `frame` calls a human action.
    pub(super) fn is_human(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<bool, StepError> {
        let placed = self.placed(plan, frame, place)?;
        Ok(is_human_action(placed.occurrence.action.as_ref()))
    }

    /// Whether the call at `place` in `frame` is a waiting call, whose own job waits for something
    /// outside the run: a human call, or an `await_event` call.
    pub(super) fn is_waiting(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<bool, StepError> {
        let placed = self.placed(plan, frame, place)?;
        Ok(is_human_action(placed.occurrence.action.as_ref()) || is_await_event(&placed))
    }

    /// The call list of `frame`.
    pub(super) fn list(
        &self,
        plan: &Plan,
        frame: &FrameRef,
    ) -> Result<&'a ProgramFrame, StepError> {
        let key = self.view(plan).program_key(frame)?;
        Ok(self.program.frame(&key).ok_or(PlaceError::UnknownFrame)?)
    }

    /// The state of `frame` as the plan has it so far.
    pub(super) fn frame_state(
        &self,
        plan: &Plan,
        frame: &FrameRef,
    ) -> Result<FrameState, StepError> {
        let view = self.view(plan);
        let seen = view
            .frame(frame)
            .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
        Ok(seen.state.clone())
    }

    /// The index of the site `site` in the call list of `frame`.
    pub(super) fn position(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        site: &Name,
    ) -> Result<usize, StepError> {
        self.view(plan)
            .position(frame, site)?
            .ok_or_else(|| GuardError::UnknownSite(site.clone()).into())
    }

    /// Ends the `exceeded` chain that `frame` runs with `end`, when it runs one.
    pub(super) fn end_hold(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        end: ExceededEnd,
    ) -> Result<(), StepError> {
        let state = self.frame_state(plan, frame)?;
        if state.hold.is_none() {
            return Ok(());
        }
        let list = self.list(plan, frame)?;
        set_state(plan, frame, state.end_exceeded(list, end)?);
        Ok(())
    }

    /// What the call at `place` in `frame` reads when it is bound again; nothing when its binding
    /// fails.
    pub(super) fn rebind(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Vec<RevisionRef>, StepError> {
        Ok(match bind(&self.view(plan), frame, place)? {
            Binding::Bound(bound) => bound.read(),
            Binding::Failed(_) => Vec::new(),
        })
    }

    /// Runs the work list from `first` until the plan reaches a wait, and gives the rewind chain
    /// that a status has left, if one has.
    pub(super) fn run(&self, plan: &mut Plan, first: Item) -> Result<Option<Failed>, StepError> {
        let mut next = Some(first);
        while let Some(item) = next {
            if let Item::Failed(failed) = item {
                return Ok(Some(failed));
            }
            next = self.item(plan, item)?;
        }
        Ok(None)
    }

    fn item(&self, plan: &mut Plan, item: Item) -> Result<Option<Item>, StepError> {
        match item {
            Item::Advanced(advanced) => self.advanced(plan, advanced),
            Item::After { frame, place } => self.after(plan, frame, place).map(Some),
            Item::Chain {
                frame,
                holder,
                chain,
                from,
            } => self.chain(plan, frame, holder, chain, from),
            Item::Status {
                frame,
                place,
                status,
            } => self.status(plan, frame, place, status).map(Some),
            Item::Up {
                frame,
                place,
                status,
            } => self.up(plan, frame, place, status).map(Some),
            Item::Out { frame, status } => self.out(plan, frame, status),
            Item::Site { frame, position } => self.site(plan, frame, position),
            Item::Leave { frame, outcome } => self.leave(plan, frame, outcome),
            Item::Failed(failed) => Ok(Some(Item::Failed(failed))),
        }
    }

    fn advanced(&self, plan: &mut Plan, advanced: Advanced) -> Result<Option<Item>, StepError> {
        Ok(match advanced {
            Advanced::Goes | Advanced::Kept => None,
            Advanced::Enter { frame, place } => Some(self.enter(plan, frame, place)?),
            Advanced::Outcome {
                frame,
                place,
                outcome,
            } => Some(self.dispatch(plan, frame, place, &outcome)?),
            Advanced::Status {
                frame,
                place,
                status,
            } => Some(Item::Status {
                frame,
                place,
                status,
            }),
        })
    }

    /// Enters the frame of the sequence call at `place` in `frame`: control at its first site,
    /// in pass 1, with every counter at zero.
    fn enter(&self, plan: &mut Plan, frame: FrameRef, place: CallPlace) -> Result<Item, StepError> {
        let path = self.placed(plan, &frame, &place)?.path;
        let index = plan.frames.len();
        plan.frames.push(NewFrame {
            path,
            entered_by: Some(EnteredBy {
                parent: frame,
                place,
            }),
            state: FrameState::entered(),
        });
        Ok(Item::Site {
            frame: FrameRef::New(index),
            position: 0,
        })
    }

    /// Dispatches `outcome` at the call at `place`: the resolved route's chain, or, unrouted or
    /// empty, on after the call.
    fn dispatch(
        &self,
        plan: &Plan,
        frame: FrameRef,
        place: CallPlace,
        outcome: &Outcome,
    ) -> Result<Item, StepError> {
        let placed = self.placed(plan, &frame, &place)?;
        let Some(route) = placed.occurrence.routing.outcomes.get(outcome) else {
            return Ok(Item::After { frame, place });
        };
        let default = || Name::parse(DEFAULT).expect("`default` is a name");
        let chain = match route.source {
            RouteSource::Site => PlaceChain::SiteOutcome(outcome.name().clone()),
            RouteSource::SiteDefault => PlaceChain::SiteOutcome(default()),
            RouteSource::Action => PlaceChain::ActionOutcome(outcome.name().clone()),
            RouteSource::ActionDefault => PlaceChain::ActionOutcome(default()),
            RouteSource::Unrouted => return Ok(Item::After { frame, place }),
        };
        if route.chain.0.is_empty() {
            return Ok(Item::After { frame, place });
        }
        Ok(Item::Chain {
            frame,
            holder: place,
            chain,
            from: 0,
        })
    }

    /// Routes the recorded `status` of the call at `place`: its handler when its routing catches
    /// it, else up.
    fn status(
        &self,
        plan: &Plan,
        frame: FrameRef,
        place: CallPlace,
        status: StatusKey,
    ) -> Result<Item, StepError> {
        let placed = self.placed(plan, &frame, &place)?;
        let chain = match placed.occurrence.routing.statuses.get(&status) {
            Some(route) => match route.source {
                RouteSource::Site | RouteSource::SiteDefault => PlaceChain::SiteStatus(status),
                RouteSource::Action | RouteSource::ActionDefault => {
                    PlaceChain::ActionStatus(status)
                }
                RouteSource::Unrouted => {
                    return Ok(Item::Up {
                        frame,
                        place,
                        status,
                    });
                }
            },
            None => {
                return Ok(Item::Up {
                    frame,
                    place,
                    status,
                });
            }
        };
        Ok(Item::Chain {
            frame,
            holder: place,
            chain,
            from: 0,
        })
    }

    /// The status of the call at `place` passes up: a hook's ends its holder's batch and becomes
    /// the holder's status, a rewind chain's call's leaves the chain, which has then failed, and
    /// any other call's leaves the call list that holds it.
    fn up(
        &self,
        plan: &mut Plan,
        frame: FrameRef,
        place: CallPlace,
        status: StatusKey,
    ) -> Result<Item, StepError> {
        Ok(match hook_holder(&place) {
            Some(holder) => Item::Advanced(self.or_give_up(plan, Advanced::Goes, |plan| {
                Ok(self
                    .invocations()
                    .fail_batch(plan, &frame, &holder, status)?)
            })?),
            None if in_rewind(&place) => {
                let unknown = || PlaceError::UnknownStep(place.steps.len());
                let (chain, _) =
                    rewind::root(&self.view(plan), &frame, &place)?.ok_or_else(unknown)?;
                Item::Failed(Failed { chain, status })
            }
            None => {
                self.mark_timed_out(plan, &frame, &place);
                Item::Out { frame, status }
            }
        })
    }

    /// A status leaves the call list from the call at `place` in `frame`: when that call stands in
    /// a timeout chain, the waiting call whose chain it is is marked timed out, once, so that
    /// whatever deletes it, in this plan or a later one, deletes it as `deadline`.
    fn mark_timed_out(&self, plan: &mut Plan, frame: &FrameRef, place: &CallPlace) {
        for call in timeout::timed_calls(place) {
            let Some(job) = timeout::own_job(self.state, frame, &call) else {
                continue;
            };
            let gone = plan.deletions.iter().any(|gone| gone.job == job.id);
            if !gone && !timeout::timed_out(job, plan) {
                plan.payloads.push(PayloadUpdate {
                    job: job.id.clone(),
                    change: PayloadChange::TimedOut,
                });
            }
        }
    }

    /// `status` leaves the call list of `frame`. The frame's hold ends, and the frame stays
    /// active until a control expression takes effect. At the root nothing catches it, and the
    /// run ends as `[escalate, stop]` would. Otherwise the sequence call that entered the frame
    /// is bound again and gets the status, which its routing then takes.
    fn out(
        &self,
        plan: &mut Plan,
        frame: FrameRef,
        status: StatusKey,
    ) -> Result<Option<Item>, StepError> {
        self.end_hold(plan, &frame, ExceededEnd::Status)?;
        let entered = {
            let view = self.view(plan);
            let seen = view
                .frame(&frame)
                .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
            seen.entered_by
                .map(|(parent, place)| (parent, place.clone()))
        };
        let Some((parent, place)) = entered else {
            self.endings().escalate_uncaught(plan, status)?;
            return Ok(None);
        };
        let read = self.rebind(plan, &parent, &place)?;
        let path = self.placed(plan, &parent, &place)?.path;
        plan.results.push(PlannedResult {
            frame: parent.clone(),
            place: place.clone(),
            path,
            end: ResultEnd::Status {
                status,
                cause: None,
            },
            read,
            produced: Vec::new(),
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        });
        Ok(Some(Item::Status {
            frame: parent,
            place,
            status,
        }))
    }

    /// Goes on after the call at `place`: at a site, to the next site; at a hook, with its
    /// batch; in any other chain, with the chain's next entry.
    fn after(&self, plan: &mut Plan, frame: FrameRef, place: CallPlace) -> Result<Item, StepError> {
        let Some(last) = place.steps.last() else {
            let position = self.position(plan, &frame, &place.site)?;
            return Ok(Item::Site {
                frame,
                position: position + 1,
            });
        };
        if is_hook(&last.chain) {
            let advanced = self.or_give_up(plan, Advanced::Goes, |plan| {
                Ok(self.invocations().go_on(plan, &frame, &place)?)
            })?;
            return Ok(Item::Advanced(advanced));
        }
        Ok(Item::Chain {
            frame,
            holder: place.holder(place.steps.len() - 1),
            chain: last.chain.clone(),
            from: last.index + 1,
        })
    }

    /// Runs the entries of `chain` of the call at `holder` from `from` on: a call is planned and
    /// waited for, a `reset` is kept for the chain's `restart`, and a control expression acts at
    /// the chain's root. A chain that runs out goes on as its kind says.
    fn chain(
        &self,
        plan: &mut Plan,
        frame: FrameRef,
        holder: CallPlace,
        chain: PlaceChain,
        from: usize,
    ) -> Result<Option<Item>, StepError> {
        let entries = self.chain_entries(plan, &frame, &holder, &chain)?;
        for (index, entry) in entries.iter().enumerate().skip(from) {
            match entry {
                ChainEntry::Call(_) => {
                    let mut place = holder.clone();
                    place.steps.push(PlaceStep {
                        chain: chain.clone(),
                        index,
                    });
                    let advanced = self.plan_call_or_give_up(plan, &frame, &place)?;
                    return Ok(Some(Item::Advanced(advanced)));
                }
                ChainEntry::Reset(_) => {}
                _ => {
                    let at = super::control::At {
                        frame,
                        holder,
                        chain,
                        index,
                        entries,
                    };
                    return self.control(plan, at);
                }
            }
        }
        Ok(match chain {
            PlaceChain::SiteOutcome(_) | PlaceChain::ActionOutcome(_) => Some(Item::After {
                frame,
                place: holder,
            }),
            PlaceChain::SiteStatus(status) | PlaceChain::ActionStatus(status) => Some(Item::Up {
                frame,
                place: holder,
                status,
            }),
            PlaceChain::Exceeded { .. } => {
                Some(self.past_root(plan, &frame, &holder, ExceededEnd::FallThrough)?)
            }
            PlaceChain::Rewind { .. } => {
                let chain = rewind::chain_at(&self.view(plan), &frame, holder)?;
                self.retire(plan, &chain)?;
                None
            }
            // The step runs no hook chain itself, and timeout chains are their own steps'.
            PlaceChain::SiteBefore
            | PlaceChain::SiteAfter { .. }
            | PlaceChain::ActionBefore
            | PlaceChain::ActionAfter { .. }
            | PlaceChain::Timeout(_) => None,
        })
    }

    /// The rewind chain `chain` has ended: the resources it undoes are retired, their rows to be
    /// deleted. A resource that the same plan records has no row yet, and stays.
    pub(super) fn retire(&self, plan: &mut Plan, chain: &Chain) -> Result<(), StepError> {
        let resources = rewind::resources(&self.view(plan), chain)?;
        for resource in resources {
            if let ResourceRef::Stored(id) = resource
                && !plan.retired.contains(&id)
            {
                plan.retired.push(id);
            }
        }
        Ok(())
    }

    /// Control moves past the root of a chain of the call at `holder` in `frame`: the frame's own
    /// call jobs end, the `exceeded` chain it runs ends with `end`, and control moves to the site
    /// after the root.
    pub(super) fn past_root(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        holder: &CallPlace,
        end: ExceededEnd,
    ) -> Result<Item, StepError> {
        self.endings().clear(plan, frame)?;
        self.end_hold(plan, frame, end)?;
        let position = self.position(plan, frame, &holder.site)?;
        Ok(Item::Site {
            frame: frame.clone(),
            position: position + 1,
        })
    }

    /// The entries of `chain` of the call at `holder` in `frame`; for an `exceeded` chain, those
    /// of the guarded site's `rounds` entry.
    fn chain_entries(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        holder: &CallPlace,
        chain: &PlaceChain,
    ) -> Result<&'a [ChainEntry], StepError> {
        let unknown = || StepError::from(PlaceError::UnknownStep(holder.steps.len()));
        if let PlaceChain::Exceeded { guarded, rounds } = chain {
            let list = self.list(plan, frame)?;
            let site = list
                .sites
                .iter()
                .find(|site| site_name(site) == guarded)
                .ok_or_else(|| GuardError::UnknownSite(guarded.clone()))?;
            let entry = site.rounds.get(*rounds).ok_or_else(unknown)?;
            return Ok(&entry.exceeded.0);
        }
        let placed = self.placed(plan, frame, holder)?;
        let site = placed.site;
        let action = placed.occurrence.action.as_ref();
        let found = match chain {
            PlaceChain::SiteOutcome(key) => site.outcome.get(key),
            PlaceChain::SiteStatus(status) => site.on_status.get(status),
            PlaceChain::SiteBefore => Some(&site.before),
            PlaceChain::SiteAfter { .. } => Some(&site.after),
            PlaceChain::Timeout(at) => site.timeouts.get(*at).map(|step| &step.then),
            PlaceChain::ActionOutcome(key) => action.and_then(|action| action.outcome.get(key)),
            PlaceChain::ActionStatus(status) => {
                action.and_then(|action| action.on_status.get(status))
            }
            PlaceChain::ActionBefore => action.map(|action| &action.before),
            PlaceChain::ActionAfter { .. } => action.map(|action| &action.after),
            PlaceChain::Rewind { .. } => action.map(|action| &action.rewind),
            PlaceChain::Exceeded { .. } => None,
        };
        found.map(|chain| &chain.0[..]).ok_or_else(unknown)
    }

    /// Moves control to the site at `position` of `frame` and plans it; past the last site, the
    /// frame leaves with `done`.
    fn site(
        &self,
        plan: &mut Plan,
        frame: FrameRef,
        position: usize,
    ) -> Result<Option<Item>, StepError> {
        let mut state = self.frame_state(plan, &frame)?;
        let list = self.list(plan, &frame)?;
        let at = u32::try_from(position).map_err(|_| GuardError::PositionOutOfRange(position))?;
        if state.position != at {
            state.position = at;
            set_state(plan, &frame, state.clone());
        }
        let Some(site) = list.sites.get(position) else {
            let outcome = Outcome::parse(DONE).expect("`done` is an outcome");
            return Ok(Some(Item::Leave { frame, outcome }));
        };
        let place = CallPlace {
            pass: state.pass(),
            site: site_name(site).clone(),
            steps: Vec::new(),
        };
        let advanced = self.plan_call_or_give_up(plan, &frame, &place)?;
        Ok(Some(Item::Advanced(advanced)))
    }

    /// Plans the call at `place` in `frame` as [`Invocations::plan_call`] does, under
    /// [`Walk::or_give_up`].
    fn plan_call_or_give_up(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Advanced, StepError> {
        self.or_give_up(plan, Advanced::Goes, |plan| {
            Ok(self.invocations().plan_call(plan, frame, place)?)
        })
    }

    /// Applies `rule`, an invocation rule that may plan call jobs, to the plan. Once the run has
    /// given up its worktree, as its closing value marks it, the rule runs on a draft first: when
    /// the jobs it planned include one of a rewind chain that runs on the runner, a bound job,
    /// every job it planned is dropped with its edges, what an interaction among them owns goes
    /// to that job's frame, the chain is given up ([`super::cancel::give_up_chain`]), with the
    /// frames its calls entered, the one the walk stands in among them, and `given_up` is given.
    /// Whatever else the rule did, such as recording the finished job's result, stays. A default
    /// rewind's job runs on the plane, and no rule plans it.
    pub(super) fn or_give_up<T>(
        &self,
        plan: &mut Plan,
        given_up: T,
        rule: impl FnOnce(&mut Plan) -> Result<T, StepError>,
    ) -> Result<T, StepError> {
        let lost = self
            .endings()
            .closing_value(plan)
            .is_some_and(|closing| closing.worktree_lost);
        if !lost {
            return rule(plan);
        }
        let first = plan.jobs.len();
        let mut draft = plan.clone();
        let done = rule(&mut draft)?;
        let mut bound = None;
        {
            let view = self.view(&draft);
            for job in &draft.jobs[first..] {
                if let PlannedWork::Call {
                    frame,
                    place,
                    executor: Executor::Runner,
                    ..
                } = &job.work
                    && let Some((chain, _)) = rewind::root(&view, frame, place)?
                {
                    bound = Some(chain);
                    break;
                }
            }
        }
        let Some(chain) = bound else {
            *plan = draft;
            return Ok(done);
        };
        drop_jobs_from(&mut draft, first);
        *plan = draft;
        super::cancel::give_up_chain(plan, self, &chain)?;
        Ok(given_up)
    }

    /// `frame` leaves with `outcome`. A root frame's exit ends the run. A sequence's frame, in
    /// the order of contract 1: the sequence call is bound again, its declared outputs are copied
    /// into the parent, its result is recorded at the place that entered the frame, the frame
    /// leaves, and the parent goes on from that place with the outcome.
    fn leave(
        &self,
        plan: &mut Plan,
        frame: FrameRef,
        outcome: Outcome,
    ) -> Result<Option<Item>, StepError> {
        let entered = {
            let view = self.view(plan);
            let seen = view
                .frame(&frame)
                .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
            seen.entered_by
                .map(|(parent, place)| (parent, place.clone()))
        };
        let Some((parent, place)) = entered else {
            self.endings().exit_root(plan, &outcome)?;
            return Ok(None);
        };
        let read = self.rebind(plan, &parent, &place)?;
        let produced = match &frame {
            FrameRef::Stored(id) => record_copies(self.program, self.state, plan, id)?,
            // A frame the plan enters has no revision, so nothing to copy.
            FrameRef::New(_) => Vec::new(),
        };
        let path = self.placed(plan, &parent, &place)?.path;
        plan.results.push(PlannedResult {
            frame: parent.clone(),
            place: place.clone(),
            path,
            end: ResultEnd::Outcome(outcome.clone()),
            read,
            produced,
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        });
        self.endings().leave(plan, &frame)?;
        let advanced = self.or_give_up(plan, Advanced::Goes, |plan| {
            Ok(self
                .invocations()
                .ended_with(plan, &parent, &place, &outcome)?)
        })?;
        Ok(Some(Item::Advanced(advanced)))
    }
}

/// Drops the jobs that `plan` inserts from the index `first` on, with every edge into or out of
/// them. What an interaction among them owns goes to that job's frame, as when an interaction
/// ends, or to the work item when the frame is one the plan enters.
fn drop_jobs_from(plan: &mut Plan, first: usize) {
    let dropped = |job: &JobRef| matches!(job, JobRef::New(index) if *index >= first);
    let named = |end: &EdgeEnd| matches!(end, EdgeEnd::Job(job) if dropped(job));
    plan.edges
        .retain(|edge| !named(&edge.blocked) && !named(&edge.blocker));
    let frames: Vec<Option<FrameId>> = plan.jobs[first..]
        .iter()
        .map(|job| match &job.work {
            PlannedWork::Call {
                frame: FrameRef::Stored(frame),
                ..
            } => Some(frame.clone()),
            _ => None,
        })
        .collect();
    let rehome = |owner: &mut Owner<FrameId, JobRef>| {
        if let Owner::Interaction(JobRef::New(index)) = owner
            && *index >= first
        {
            *owner = match frames.get(*index - first).cloned().flatten() {
                Some(frame) => Owner::Frame(frame),
                None => Owner::WorkItem,
            };
        }
    };
    for resource in &mut plan.resources {
        rehome(&mut resource.owner);
    }
    for (_, owner) in &mut plan.moved {
        rehome(owner);
    }
    plan.jobs.truncate(first);
}

/// Whether `chain` is a hook's.
fn is_hook(chain: &PlaceChain) -> bool {
    matches!(
        chain,
        PlaceChain::SiteBefore
            | PlaceChain::SiteAfter { .. }
            | PlaceChain::ActionBefore
            | PlaceChain::ActionAfter { .. }
    )
}

/// The holder of the hook at `place`; `None` when it is no hook.
pub(super) fn hook_holder(place: &CallPlace) -> Option<CallPlace> {
    let last = place.steps.last()?;
    is_hook(&last.chain).then(|| place.holder(place.steps.len() - 1))
}
