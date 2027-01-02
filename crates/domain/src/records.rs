//! The records the pipeline's tools write, field for field and in the Python tools' key order.
//!
//! Every struct rejects unknown fields. A key the Python always writes, even as `null`, is always
//! serialised; a key it only sometimes writes is skipped when absent.

use std::fmt;

use schemars::JsonSchema;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq, Serializer};
use serde::{Deserialize, Serialize};

use crate::assessment::{SafetyVerdict, SteerVerdict};
use crate::ids::{IssueNumber, PrNumber, RevId};
use crate::review::Severity;

/// The kinds of trusted record, as design §12 lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Floor,
    Decision,
    Round,
    Facts,
    LandingFloor,
    LandingDecision,
    Bundle,
    Packages,
    Prefetch,
    Ctrf,
    MergeReady,
}

/// A JSON value that keeps its object keys in order and its integers apart from its floats.
///
/// Used where a record embeds a value the Python leaves open, and to compare records by structure.
/// An integer is an `Int` when it fits in `i64`, and a `UInt` only above `i64::MAX`, so each
/// integer has one form.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Null => serializer.serialize_unit(),
            Json::Bool(b) => serializer.serialize_bool(*b),
            Json::Int(i) => serializer.serialize_i64(*i),
            Json::UInt(u) => serializer.serialize_u64(*u),
            Json::Float(f) => serializer.serialize_f64(*f),
            Json::String(s) => serializer.serialize_str(s),
            Json::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Json::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Json;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Json, E> {
        Ok(Json::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Json, D::Error> {
        Json::deserialize(d)
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<Json, E> {
        Ok(Json::Bool(b))
    }

    fn visit_i64<E: de::Error>(self, i: i64) -> Result<Json, E> {
        Ok(Json::Int(i))
    }

    fn visit_u64<E: de::Error>(self, u: u64) -> Result<Json, E> {
        Ok(i64::try_from(u).map_or(Json::UInt(u), Json::Int))
    }

    fn visit_f64<E: de::Error>(self, f: f64) -> Result<Json, E> {
        Ok(Json::Float(f))
    }

    fn visit_str<E: de::Error>(self, s: &str) -> Result<Json, E> {
        Ok(Json::String(s.to_owned()))
    }

    fn visit_string<E: de::Error>(self, s: String) -> Result<Json, E> {
        Ok(Json::String(s))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(Json::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
        let mut entries = Vec::new();
        while let Some(entry) = map.next_entry()? {
            entries.push(entry);
        }
        Ok(Json::Object(entries))
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Json, D::Error> {
        deserializer.deserialize_any(JsonVisitor)
    }
}

/// A file bound by its sha256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bound {
    pub path: String,
    pub sha256: String,
}

/// A ref as given, and the commit it resolved to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseRef {
    #[serde(rename = "ref")]
    pub reference: String,
    pub commit: RevId,
}

/// The result of a floor rule, and of a floor as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Hit,
    Clean,
}

/// One floor rule's result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleResult {
    pub rule: String,
    pub result: Verdict,
    pub reasons: Vec<String>,
}

/// The review cap of each review stage: how many review rounds the stage may run before the owner
/// is asked to continue or to accept.
///
/// It has no default: whoever needs the caps reads them from the config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ReviewCaps {
    /// `pipeline.plan-review.max_rounds`.
    pub plan: u32,
    /// `pipeline.design-review.max_rounds`.
    pub design: u32,
    /// `pipeline.decomposition-review.max_rounds`.
    pub decomposition: u32,
    /// `pipeline.review.max_rounds`.
    pub code: u32,
}

/// `pipeline.clear`: the lowest finding severity that must be cleared before a reviewed item is
/// ready. The order is the rank, heaviest first, as [`Severity`]'s is.
///
/// Absent means major; whoever needs it reads it from the config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewClear {
    /// Only blockers.
    Blocker,
    /// Blockers and majors; the default.
    Major,
    /// Everything but nits.
    Minor,
    /// Every finding.
    Nit,
}

impl ReviewClear {
    /// Whether a finding of `severity` must be cleared: it is at or above this threshold, by rank.
    pub fn must_clear(self, severity: Severity) -> bool {
        let lowest = match self {
            Self::Blocker => Severity::Blocker,
            Self::Major => Severity::Major,
            Self::Minor => Severity::Minor,
            Self::Nit => Severity::Nit,
        };
        severity <= lowest
    }
}

/// An approval mode, as `pipeline.plan.approval.mode` and `pipeline.landing.mode` name it.
///
/// It has no default: whoever needs a mode reads it from the config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// A person decides; no floor, assessment or decision runs.
    Human,
    /// The floor, the assessment and the decision run and are recorded, while a person decides.
    Shadow,
    /// The floor and the assessment decide, within their limits.
    Judged,
    /// The floor runs and the assessment does not: a clean floor approves without a person.
    DangerouslyAuto,
}

impl Mode {
    /// Every mode, in the order the config's error lists them.
    pub const ALL: [Mode; 4] = [
        Mode::Human,
        Mode::Shadow,
        Mode::Judged,
        Mode::DangerouslyAuto,
    ];

    /// The old mode names, each with the mode that replaced it, which a refusal names.
    pub const RENAMED: [(&'static str, Mode); 2] =
        [("always", Mode::Human), ("never", Mode::DangerouslyAuto)];

    /// The mode's name, as the config and the records write it.
    pub const fn name(self) -> &'static str {
        match self {
            Mode::Human => "human",
            Mode::Shadow => "shadow",
            Mode::Judged => "judged",
            Mode::DangerouslyAuto => "dangerously-auto",
        }
    }
}

/// The memory pipeline's approval mode, as `approval.memory.mode` names it, which takes only
/// these two: memories are assessed and recorded while served to no agent, or judged and served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryMode {
    /// The assessment and the decision run and are recorded, and no memory is served.
    Shadow,
    /// The assessment and the decision decide, and the memories they approve are served.
    Judged,
}

impl MemoryMode {
    /// Every memory mode, in the order the config's error lists them.
    pub const ALL: [MemoryMode; 2] = [MemoryMode::Shadow, MemoryMode::Judged];

    /// The mode's name, as the config and the records write it.
    pub const fn name(self) -> &'static str {
        match self {
            MemoryMode::Shadow => "shadow",
            MemoryMode::Judged => "judged",
        }
    }
}

impl From<MemoryMode> for Mode {
    fn from(mode: MemoryMode) -> Self {
        match mode {
            MemoryMode::Shadow => Mode::Shadow,
            MemoryMode::Judged => Mode::Judged,
        }
    }
}

/// The plan floor's verdict, `plan-approval/floor.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorRecord {
    pub tool: String,
    pub version: u32,
    pub plan: Bound,
    pub issue_document: Option<Bound>,
    pub analysis: Option<Bound>,
    pub screen: Option<Bound>,
    /// The issue's components, in the issue's order.
    pub components: Vec<String>,
    pub base: BaseRef,
    pub config: String,
    pub mode: Mode,
    pub verdict: Verdict,
    pub rules: Vec<RuleResult>,
    pub not_evaluated: Vec<String>,
}

impl FloorRecord {
    pub const TOOL: &'static str = "mintswarm-plan-floor";
    pub const VERSION: u32 = 5;
}

/// Whether an approval goes ahead on its own or waits for a human.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Auto,
    Human,
}

/// Whether a decision layer's input could be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayerStatus {
    Usable,
    Unusable,
    /// The layer did not run: the judgement under `dangerously-auto`.
    NotRun,
}

/// An assessment's confidence band.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Band {
    Safe,
    LikelySafe,
    NeedsReview,
    Uncertain,
    Blocked,
}

/// What a plan decision decides about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub issue: IssueNumber,
    /// The issue's components, in the issue's order.
    pub components: Vec<String>,
    pub plan: Bound,
    pub base: BaseRef,
}

/// The floor verdict as the decision read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorLayer {
    pub status: LayerStatus,
    pub problems: Vec<String>,
    pub path: String,
    pub sha256: Option<String>,
    pub verdict: Option<Verdict>,
    pub rules: Vec<RuleResult>,
    pub not_evaluated: Vec<String>,
}

/// The assess harness and model the base config names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedJudge {
    pub harness: Option<String>,
    pub model: Option<String>,
}

/// A doubt an assessment raises.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Doubt {
    pub statement: String,
    pub consequence: String,
    pub resolution: String,
}

/// The assessment as the decision read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgementLayer {
    pub status: LayerStatus,
    pub problems: Vec<String>,
    pub stage: String,
    pub path: String,
    pub sha256: Option<String>,
    /// The assessment artefact's number on the issue, where it was published; `None` when no
    /// assessment ran (`not-run`).
    pub artefact: Option<u64>,
    pub harness: String,
    pub model: String,
    pub expected: ExpectedJudge,
    pub as_configured: bool,
    pub confidence: Option<u32>,
    pub band: Option<Band>,
    pub hard_triggers: Vec<String>,
    pub doubts: Vec<Doubt>,
    pub reasons: Vec<String>,
}

/// The two layers of a plan decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layers {
    pub floor: FloorLayer,
    pub judgement: JudgementLayer,
}

/// The plan approval decision, `plan-approval/decision.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRecord {
    pub tool: String,
    pub version: u32,
    pub approval: String,
    pub subject: Subject,
    pub mode: Mode,
    pub min_confidence: u32,
    pub layers: Layers,
    pub judged_decision: Decision,
    pub decision: Decision,
    pub reasons: Vec<String>,
    /// The maintainer's decision, which the plane appends as the last key once the package is
    /// decided; never written by `decision.py`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintainer: Option<MaintainerDecision>,
}

/// How a decision went.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ruling {
    /// The package is approved.
    Approved,
    /// Changes are requested to the package's item: it goes back to its stage.
    #[serde(rename = "changes_requested")]
    ChangesRequested,
    /// The package is rejected.
    Rejected,
}

impl Ruling {
    /// Every ruling.
    pub const ALL: [Ruling; 3] = [Ruling::Approved, Ruling::ChangesRequested, Ruling::Rejected];

    /// The ruling as a word: `approved`, `changes_requested` or `rejected`, as the marker and the
    /// shadow line write it and the record serialises it.
    pub const fn word(self) -> &'static str {
        match self {
            Ruling::Approved => "approved",
            Ruling::ChangesRequested => "changes_requested",
            Ruling::Rejected => "rejected",
        }
    }
}

/// The maintainer's decision on a plan package, in its `Plan approval decision` record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaintainerDecision {
    /// How the maintainer decided.
    pub ruling: Ruling,
    /// The login of the command's author.
    pub approver: String,
    /// When, in RFC 3339: the command comment's `created_at`.
    pub time: String,
    /// Whether the ruling agrees with the record's `judged_decision`: an approval with `auto`, a
    /// rejection with `human`; a changes request agrees with neither.
    pub agrees: bool,
    /// The decision record comment's URL.
    pub record: String,
}

impl DecisionRecord {
    pub const TOOL: &'static str = "mintswarm-approval-decision";
    pub const VERSION: u32 = 5;
}

/// The kind of a kept round.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoundKind {
    Gates,
    Review,
}

/// A file of a kept round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundFile {
    pub name: String,
    pub sha256: String,
}

/// A kept gates or review round, `landing/keep-round.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundRecord {
    pub tool: String,
    pub version: u32,
    pub kind: RoundKind,
    pub round: u32,
    pub head: RevId,
    pub kept_at: String,
    pub files: Vec<RoundFile>,
}

impl RoundRecord {
    pub const TOOL: &'static str = "mintswarm-keep-round";
    pub const VERSION: u32 = 2;
}

/// Where a check comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckSource {
    CheckRun,
    Status,
}

/// A check run or commit status on the PR's head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub conclusion: Option<String>,
    pub source: CheckSource,
    pub app: Option<String>,
}

/// A gates round's verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GateVerdict {
    Passed,
    Failed,
}

/// A kept gates round as the facts read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateRound {
    pub round: u32,
    pub commit: RevId,
    pub current: bool,
    pub verdict: GateVerdict,
    /// Names of the failed tests; `null` for a test with no string name.
    pub failed_tests: Vec<Option<String>>,
    pub reason: Option<String>,
    pub files: Vec<RoundFile>,
}

/// A review round's verdict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Pass,
    ChangesRequired,
}

/// Review findings counted by severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingCounts {
    pub blocker: u32,
    pub major: u32,
    pub minor: u32,
    pub nit: u32,
}

/// A kept review round as the facts read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRound {
    pub round: u32,
    pub commit: RevId,
    pub current: bool,
    pub verdict: ReviewVerdict,
    pub findings: FindingCounts,
    pub files: Vec<RoundFile>,
}

/// Where a steer was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SteerKind {
    IssueComment,
    PrComment,
    Review,
    ReviewComment,
}

/// Why an item counts as a steer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SteerVia {
    Account,
    Marker,
}

/// Whether a flag is off, for leaving it out of a record.
fn is_false(flag: &bool) -> bool {
    !*flag
}

/// A steer given after the approval. Facts captured before `body` and the keys after it were
/// added hold none of them, and an absent one is left out again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Steer {
    pub kind: SteerKind,
    pub author: String,
    pub time: String,
    pub edited_at: Option<String>,
    pub url: String,
    pub via: SteerVia,
    /// What was written, GitHub's `null` as the empty string; `None` in facts without bodies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Whether the steer is a trusted person's: the keeper's with the marker, a trusted author's
    /// of the config, or that of someone who can write to the repository.
    #[serde(default, skip_serializing_if = "is_false")]
    pub trusted: bool,
    /// The file an inline comment is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The line an inline comment is on, the original one when the head no longer has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    /// The diff an inline comment was made on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_hunk: Option<String>,
    /// A review's state, such as `CHANGES_REQUESTED`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// A record file bound by its sha256, with the record as read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundRecord {
    pub path: String,
    pub sha256: String,
    pub record: Json,
}

/// An assessment bound by its sha256, with its envelope's figures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssessmentRef {
    pub path: String,
    pub sha256: String,
    pub confidence: Option<u32>,
    pub band: Option<Band>,
}

/// The plan approval the landing facts start from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub approver: String,
    pub approved_at: String,
    pub approval_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<BoundRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kickoff_floor: Option<BoundRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assessment: Option<AssessmentRef>,
}

/// The landing facts, `landing/collect-facts.py`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactsRecord {
    pub tool: String,
    pub version: u32,
    pub pr: PrNumber,
    pub issue: IssueNumber,
    pub head: RevId,
    pub base: RevId,
    pub fetched_at: String,
    pub checks: Vec<Check>,
    pub gate_rounds: Vec<GateRound>,
    pub review_rounds: Vec<ReviewRound>,
    pub steers: Vec<Steer>,
    pub review_requests: Vec<String>,
    pub approval: Approval,
}

impl FactsRecord {
    pub const TOOL: &'static str = "mintswarm-landing-facts";
    /// The version; the optional keys of a [`Steer`] need no new one, since facts without bodies
    /// give a landing decision no steer to settle.
    pub const VERSION: u32 = 3;
}

/// The facts file a landing floor read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactsBound {
    pub path: String,
    pub sha256: String,
    pub checks: Vec<Check>,
}

/// The landing floor's verdict, `landing/floor.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingFloorRecord {
    pub tool: String,
    pub version: u32,
    pub plan: Bound,
    pub facts: FactsBound,
    /// The issue's components, in the issue's order.
    pub components: Vec<String>,
    pub base: BaseRef,
    pub head: BaseRef,
    pub merge_base: RevId,
    pub config: String,
    pub mode: Mode,
    pub verdict: Verdict,
    pub rules: Vec<RuleResult>,
    pub not_evaluated: Vec<String>,
    /// The diff's overruns of the plan's line limits, total then production; a doubt for the
    /// landing decision, never a rule hit. Empty when `footprint` is a hit.
    pub evidence: Vec<String>,
}

impl LandingFloorRecord {
    pub const TOOL: &'static str = "mintswarm-landing-floor";
    pub const VERSION: u32 = 4;
}

/// The config a landing decision read: its path and the base commit it was read at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigRef {
    pub path: String,
    pub commit: RevId,
}

/// What a landing decision decides about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingSubject {
    pub pr: PrNumber,
    /// The facts' issue, `None` when the facts are unusable.
    pub issue: Option<IssueNumber>,
    /// The issue's components, in the issue's order.
    pub components: Vec<String>,
    pub plan: Bound,
    pub base: BaseRef,
    pub head: BaseRef,
    pub config: ConfigRef,
}

/// The landing floor's verdict as the landing decision read it: held to its bindings, never
/// recomputed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingFloorLayer {
    pub status: LayerStatus,
    pub problems: Vec<String>,
    pub path: String,
    pub sha256: Option<String>,
    pub verdict: Option<Verdict>,
    pub rules: Vec<RuleResult>,
    pub not_evaluated: Vec<String>,
    /// The verdict's line-limit evidence; never a hit.
    pub evidence: Vec<String>,
}

/// The landing document as the landing decision read it; `not-run` under `dangerously-auto`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingJudgementLayer {
    pub status: LayerStatus,
    pub problems: Vec<String>,
    pub stage: String,
    pub path: String,
    pub sha256: Option<String>,
    pub confidence: Option<u32>,
    pub band: Option<Band>,
    pub hard_triggers: Vec<String>,
    pub doubts: Vec<Doubt>,
    pub reasons: Vec<String>,
    /// The document's safety verdicts, when the layer is usable; left out of the record when
    /// there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub safety_verdicts: Vec<SafetyVerdict>,
    /// The document's steer verdicts, whenever its frontmatter reads, even when the layer is
    /// unusable; left out of the record when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steer_verdicts: Vec<SteerVerdict>,
}

/// The two layers of a landing decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingLayers {
    pub floor: LandingFloorLayer,
    pub judgement: LandingJudgementLayer,
}

/// The facts file a landing decision read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactsInput {
    pub path: String,
    /// `None` when the file is missing or cannot be read.
    pub sha256: Option<String>,
}

/// The plan approval's reference as the facts give it: a string or an integer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ApprovalRef {
    Int(i64),
    UInt(u64),
    Text(String),
}

/// A kickoff record the facts bind, as an input of the landing decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KickoffRecord {
    /// `decision`, `kickoff_floor` or `assessment`.
    pub kind: String,
    pub path: Option<String>,
    pub sha256: Option<String>,
}

/// The plan approval the facts record, an input that no branch of the landing decision reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalInputs {
    pub approver: Option<String>,
    pub approved_at: Option<String>,
    pub approval_ref: Option<ApprovalRef>,
    pub kickoff_records: Vec<KickoffRecord>,
}

/// A steer the landing judge was given, bound to its text by its sha256.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgedSteer {
    pub url: String,
    pub author: String,
    pub time: String,
    pub edited_at: Option<String>,
    /// Whether the steer is a trusted person's, as the facts say.
    pub trusted: bool,
    /// A review's state, as the judge read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// The sha256 of the steer's text.
    pub sha256: String,
}

/// The inputs of a landing decision beside its layers. It decides on none but the steers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingInputs {
    pub facts: FactsInput,
    pub approval: ApprovalInputs,
    /// The steers given after the plan's approval; left out of the record when there are none or
    /// the facts do not hold the text of each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steers: Vec<JudgedSteer>,
}

/// One stage's agent: the harness, model and effort the base config names, and the model that
/// ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentEntry {
    pub harness: Option<String>,
    /// The model that ran: the stated one when given, else the configured one.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub configured_model: Option<String>,
    /// Whether the caller stated the model that ran.
    pub model_given: bool,
    /// Whether a stated model is not the configured one.
    pub model_differs: bool,
}

/// The agents of the stages a change went through.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingAgents {
    pub implement: AgentEntry,
    pub review: AgentEntry,
    pub landing: AgentEntry,
}

/// The landing decision, `landing/decision.py`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandingDecisionRecord {
    pub tool: String,
    pub version: u32,
    pub approval: String,
    pub subject: LandingSubject,
    pub mode: Mode,
    pub min_confidence: u32,
    pub layers: LandingLayers,
    pub would_be: Decision,
    pub effective: Decision,
    pub reasons: Vec<String>,
    /// Always false: nothing merges on the decision yet.
    pub acts: bool,
    pub inputs: LandingInputs,
    pub agents: LandingAgents,
}

impl LandingDecisionRecord {
    pub const TOOL: &'static str = "mintswarm-landing-decision";
    /// The version; the judgement layer's `safety_verdicts` and `steer_verdicts` and the inputs'
    /// `steers` need no new one, since a record without a key reads as giving none and the keeper
    /// then refuses a change that needs one.
    pub const VERSION: u32 = 5;
}
