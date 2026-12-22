//! The spans of one stage run, built from its [`Harvest`]: what `mintswarm-runner tool fact end`
//! writes to the journal.
//!
//! [`build`] gives, in order, one `stage_run` span, one `phase` span per declared phase, one
//! `turn` span per distinct `message.id` and one `tool_call` span per tool use, every one with
//! the ids of design §4.1 and provenance `live` from source `tool`.
//!
//! - **Stage run:** local `[run id]`, parent the item's root. Its `Run` group is the started
//!   record's, with the given run id and harness `claude`, and its queued time is the started
//!   record's time. Without a started record, the stage is `address` when the outcome's artefact
//!   is `address`, otherwise `<stage>` of the agent type `msw-<stage>`; the round is the
//!   outcome's, the trigger `pipeline`, and the gaps `start_unrecorded` and `trigger_unknown`
//!   are recorded. `gen_ai.agent.name` is the agent type, otherwise `msw-implement` for an
//!   `address` run, otherwise `msw-<stage>`. The request model is the `meta.json` model when it
//!   starts with `claude-`, otherwise the model of the first message that is not `<synthetic>`.
//!   Its tokens are the sum over its turns; its result holds the outcome's question, must-decide
//!   and assumption counts, and its outcome the outcome's status. It runs from the started
//!   record's time, otherwise the first transcript timestamp, to the last transcript timestamp.
//! - **Phase:** local `[run span hex, name, ordinal]`, parent the run, from the record that
//!   declares it to the next phase's start or the run's end.
//! - **Turn:** local `[run span hex, message id]`, parent its phase or the run, from its first to
//!   its last record. Its request model is the run's, its response model and id the message's.
//!   Input tokens are `input_tokens` plus both cache classes, as the catalogue defines input;
//!   output and the two cache classes are as given. A message without usage counts zero.
//! - **Tool call:** local `[run span hex, tool-use id]`, parent its phase or the run, from its
//!   `tool_use` record to its `tool_result` record, or to the run's end without one. Its
//!   activity comes from the activity rules; `mintswarm.tool.program` is the shell program alone
//!   and `mintswarm.mcp.server` the MCP server. No command line and no other tool input goes into
//!   any attribute.
//!
//! Every time below the run is held within the run's start and end, and no span ends before it
//! starts; a message or tool use without a timestamp starts at the run's start.

use mintswarm_domain::facts::catalogue::{
    Chat, ExecuteTool, Harness, InvokeAgent, Model, OutcomeStatus, Provenance, ProvenanceKind,
    ProvenanceSource, Run, RunOutcome, Stage, StageResult as ResultGroup, Tokens, Trigger,
};
use mintswarm_domain::facts::ids::SpanKind;
use mintswarm_domain::facts::{Fact, Item, LogFact, SpanConcerns, SpanFact, SpanRef, kinds};
use mintswarm_proto::runner::v1::{ArtefactKind, QuestionKind, StageResult, StageStatus};

use crate::activity::{Call, Rules, shell};
use crate::output::harvest::{Harvest, SYNTHETIC, Usage};

/// The gap of a run without a started record.
pub const START_UNRECORDED: &str = "start_unrecorded";

/// The gap of a run whose trigger was not recorded.
pub const TRIGGER_UNKNOWN: &str = "trigger_unknown";

/// The model provider of every Claude Code run.
pub const PROVIDER: &str = "anthropic";

/// What [`build`] needs besides the harvest.
#[derive(Clone, Debug)]
pub struct RunInputs<'a> {
    /// The run id: the subagent's agent id.
    pub run_id: String,
    /// The run's `stage_run_started` record, when one was found.
    pub started: Option<LogFact<kinds::StageRunStarted>>,
    /// The item, for a run without a started record.
    pub fallback_item: Option<Item>,
    /// `meta.json`'s `agentType`, for example `msw-implement`.
    pub agent_type: Option<String>,
    /// `meta.json`'s `model`.
    pub meta_model: Option<String>,
    /// The stage's result, from its result record.
    pub outcome: StageResult,
    /// The default and project activity rules.
    pub rules: &'a Rules,
}

/// Why a run's spans cannot be built.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildError {
    /// No started record and no fallback item.
    NoItem,
    /// No started record, and the agent type names no stage.
    NoStage,
    /// Neither `meta.json` nor any message names a model.
    NoModel,
    /// No started record and no transcript timestamp.
    NoTimes,
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            BuildError::NoItem => "no started record and no item to fall back on",
            BuildError::NoStage => "no started record and no stage in the agent type",
            BuildError::NoModel => "no model in meta.json or the transcript",
            BuildError::NoTimes => "no started record and no timestamp in the transcript",
        })
    }
}

impl std::error::Error for BuildError {}

fn live(gaps: Option<Vec<String>>) -> Provenance {
    Provenance {
        kind: ProvenanceKind::Live,
        source: ProvenanceSource::Tool,
        gaps,
    }
}

/// Whether the outcome is an address round's.
fn is_address(outcome: &StageResult) -> bool {
    outcome.artefact() == ArtefactKind::Address
}

/// The `mintswarm.outcome.status` of a stage's `status`: `unknown` for an unspecified one, which
/// no read result record holds.
fn run_outcome(status: StageStatus) -> RunOutcome {
    match status {
        StageStatus::Complete => RunOutcome::Known(OutcomeStatus::Complete),
        StageStatus::NeedsInput => RunOutcome::Known(OutcomeStatus::NeedsInput),
        StageStatus::Failed => RunOutcome::Known(OutcomeStatus::Failed),
        StageStatus::Unspecified => RunOutcome::Unknown,
    }
}

/// The stage of `agent type` `msw-<stage>`.
fn stage_of(agent_type: Option<&str>) -> Option<Stage> {
    let name = agent_type?.strip_prefix("msw-")?;
    serde_json::from_value(serde_json::Value::from(name)).ok()
}

/// The stage as its agents spell it.
fn stage_name(stage: Stage) -> String {
    serde_json::to_value(stage)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A message's tokens as the catalogue counts them.
fn tokens(usage: Option<Usage>) -> Tokens {
    let usage = usage.unwrap_or_default();
    Tokens {
        input: usage.input + usage.cache_read + usage.cache_creation,
        output: usage.output,
        cache_read: usage.cache_read,
        cache_creation: usage.cache_creation,
    }
}

/// The request model: `meta.json`'s when it starts with `claude-`, otherwise the first message's
/// that is not `<synthetic>`.
fn request_model(harvest: &Harvest, meta_model: Option<&str>) -> Option<String> {
    if let Some(model) = meta_model.filter(|m| m.starts_with("claude-")) {
        return Some(model.to_owned());
    }
    harvest
        .messages
        .iter()
        .filter_map(|m| m.model.as_deref())
        .find(|m| *m != SYNTHETIC)
        .map(str::to_owned)
}

fn count(outcome: &StageResult, kind: QuestionKind) -> u32 {
    let n = outcome
        .questions
        .iter()
        .filter(|q| q.kind() == kind)
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The stage run's spans, in the order and by the rules of the module docs.
pub fn build(harvest: &Harvest, inputs: &RunInputs<'_>) -> Result<Vec<Fact>, BuildError> {
    let outcome = &inputs.outcome;
    let (item, run, queued_at, gaps, started_at) = match &inputs.started {
        Some(started) => (
            started.item.clone(),
            Run {
                harness: Harness::Claude,
                id: inputs.run_id.clone(),
                ..started.attributes.run.clone()
            },
            Some(started.time),
            None,
            Some(started.time),
        ),
        None => {
            let item = inputs.fallback_item.clone().ok_or(BuildError::NoItem)?;
            let stage = if is_address(outcome) {
                Stage::Address
            } else {
                stage_of(inputs.agent_type.as_deref()).ok_or(BuildError::NoStage)?
            };
            let run = Run {
                stage,
                harness: Harness::Claude,
                effort: None,
                round: outcome.round,
                id: inputs.run_id.clone(),
                trigger: Trigger::Pipeline,
            };
            let gaps = vec![START_UNRECORDED.to_owned(), TRIGGER_UNKNOWN.to_owned()];
            (item, run, None, Some(gaps), None)
        }
    };
    let start = started_at.or(harvest.first).ok_or(BuildError::NoTimes)?;
    let end = harvest.last.unwrap_or(start).max(start);
    let model = Model {
        provider: PROVIDER.to_owned(),
        request_model: request_model(harvest, inputs.meta_model.as_deref())
            .ok_or(BuildError::NoModel)?,
    };
    let agent = match &inputs.agent_type {
        Some(agent) => agent.clone(),
        None if run.stage == Stage::Address => "msw-implement".to_owned(),
        None => format!("msw-{}", stage_name(run.stage)),
    };

    let run_ref = SpanRef {
        span: SpanKind::StageRun,
        local: vec![inputs.run_id.clone()],
    };
    let run_hex = run_ref.span_id(item.key()).to_string();
    let phase_refs: Vec<SpanRef> = harvest
        .phases
        .iter()
        .map(|p| SpanRef {
            span: SpanKind::Phase,
            local: vec![run_hex.clone(), p.name.clone(), p.ordinal.to_string()],
        })
        .collect();
    let parent = |phase: Option<usize>| match phase {
        Some(index) => phase_refs[index].clone(),
        None => run_ref.clone(),
    };
    let clamp = |time: u64| time.clamp(start, end);

    let mut turns = Vec::with_capacity(harvest.messages.len());
    let mut total = Tokens::default();
    for message in &harvest.messages {
        let counted = tokens(message.usage);
        total.input += counted.input;
        total.output += counted.output;
        total.cache_read += counted.cache_read;
        total.cache_creation += counted.cache_creation;
        let turn_start = message.start.map_or(start, clamp);
        turns.push(Fact::Turn(SpanFact {
            item: item.clone(),
            start: turn_start,
            end: message.end.map_or(turn_start, clamp).max(turn_start),
            concerns: SpanConcerns {
                local: vec![run_hex.clone(), message.id.clone()],
                parent: Some(parent(message.phase)),
            },
            links: Vec::new(),
            attributes: kinds::Turn {
                provenance: live(None),
                model: model.clone(),
                tokens: counted,
                operation: Chat::Chat,
                response_model: message.model.clone(),
                response_id: message.id.clone(),
            },
        }));
    }

    let mut facts = Vec::with_capacity(1 + phase_refs.len() + turns.len());
    facts.push(Fact::StageRun(SpanFact {
        item: item.clone(),
        start,
        end,
        concerns: SpanConcerns {
            local: run_ref.local.clone(),
            parent: None,
        },
        links: Vec::new(),
        attributes: kinds::StageRun {
            provenance: live(gaps),
            run,
            model: model.clone(),
            tokens: total,
            result: ResultGroup {
                questions: Some(u32::try_from(outcome.questions.len()).unwrap_or(u32::MAX)),
                must_decide: Some(count(outcome, QuestionKind::MustDecide)),
                assumptions: Some(count(outcome, QuestionKind::Assumption)),
                ..ResultGroup::default()
            },
            operation: InvokeAgent::InvokeAgent,
            agent,
            queued_at,
            outcome: run_outcome(outcome.status()),
        },
    }));
    for (index, (phase, concerns)) in harvest.phases.iter().zip(&phase_refs).enumerate() {
        let phase_start = phase.start.map_or(start, clamp);
        let next = harvest.phases[index + 1..]
            .iter()
            .find_map(|p| p.start)
            .map_or(end, clamp);
        facts.push(Fact::Phase(SpanFact {
            item: item.clone(),
            start: phase_start,
            end: next.max(phase_start),
            concerns: SpanConcerns {
                local: concerns.local.clone(),
                parent: Some(run_ref.clone()),
            },
            links: Vec::new(),
            attributes: kinds::Phase {
                provenance: live(None),
                name: phase.name.clone(),
            },
        }));
    }
    facts.extend(turns);
    for tool in &harvest.tool_uses {
        let call = Call::from_harness(Harness::Claude, &tool.name, tool.command.as_deref());
        let classified = inputs.rules.classify(Harness::Claude, &call);
        let (program, mcp_server) = match &call {
            Call::Shell(command) => (shell::normalise(command).ok().map(|n| n.program), None),
            Call::Mcp { server, .. } => (None, Some(server.clone())),
            Call::Tool(_) => (None, None),
        };
        let call_start = tool.start.map_or(start, clamp);
        facts.push(Fact::ToolCall(SpanFact {
            item: item.clone(),
            start: call_start,
            end: tool.end.map_or(end, clamp).max(call_start),
            concerns: SpanConcerns {
                local: vec![run_hex.clone(), tool.id.clone()],
                parent: Some(parent(tool.phase)),
            },
            links: Vec::new(),
            attributes: kinds::ToolCall {
                provenance: live(None),
                operation: ExecuteTool::ExecuteTool,
                tool: tool.name.clone(),
                call_id: tool.id.clone(),
                activity: classified.activity,
                activity_source: classified.source,
                program,
                mcp_server,
            },
        }));
    }
    Ok(facts)
}
