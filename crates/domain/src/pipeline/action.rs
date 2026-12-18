//! Actions: the kind-tagged `impl` block, parameter, input and output declarations, outcome and
//! status maps, hooks and the lifecycle `state`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::FormError;
use super::call::{CallSite, Chain};
use super::interpolation::Interpolated;
use super::refs::{ArtefactRef, FileRef, ParamValue, Provider};
use super::scalar::{ExitCodes, Name, Outcome};
use crate::projection::LifecycleState;

/// An outcome map: each outcome's chain; `default` routes every outcome not listed.
pub type OutcomeMap = BTreeMap<Name, Chain>;

/// The statuses `on_status` catches.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum StatusKey {
    /// `failed`.
    Failed,
    /// `cannot_proceed`.
    CannotProceed,
}

/// An `on_status` map: each caught status's handler chain.
pub type StatusMap = BTreeMap<StatusKey, Chain>;

/// An action definition, an entry under `actions`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Action {
    /// The kind-tagged block that says how it runs.
    #[serde(rename = "impl")]
    pub impl_: ActionImpl,
    /// Its inputs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<Name, InputDecl>,
    /// Its outputs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<Name, OutputDecl>,
    /// The outcomes it returns.
    #[serde(default)]
    pub outcomes: Vec<Outcome>,
    /// Which of its outcomes are review evidence, and for which subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<EvidenceDecl>,
    /// Its load-time parameters.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<Name, ParamDecl>,
    /// Its own outcome map.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outcome: OutcomeMap,
    /// Its own status handlers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub on_status: StatusMap,
    /// The hook run before its kind's execution.
    #[serde(default, skip_serializing_if = "Chain::is_empty")]
    pub before: Chain,
    /// The hook run after its kind's execution.
    #[serde(default, skip_serializing_if = "Chain::is_empty")]
    pub after: Chain,
    /// The chain that undoes its effect when its owner is abandoned.
    #[serde(default, skip_serializing_if = "Chain::is_empty")]
    pub rewind: Chain,
    /// Its lifecycle state; on a sequence, the state of its call sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<WorkState>,
}

/// The `impl` block, internally tagged on `kind`. `builtin` is not a kind a document defines.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionImpl {
    /// Runs an agent.
    Agent {
        /// The agent it runs.
        agent: Name,
        /// Fragments appended after the agent's own; empty when absent.
        #[serde(default)]
        fragments: Vec<FileRef>,
    },
    /// Runs a command and maps its exit code to an outcome.
    Command {
        /// The command line, never empty.
        #[serde(deserialize_with = "non_empty")]
        #[schemars(length(min = 1))]
        argv: Vec<String>,
        /// Each exit code's outcome.
        exit_codes: ExitCodes,
    },
    /// Waits for a person.
    Human {
        /// Who may answer.
        who: Who,
        /// What the person is asked.
        prompt: Interpolated,
        /// The outcomes that approve; none when absent.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        approves: Vec<Outcome>,
    },
    /// Runs a call list.
    Sequence {
        /// The call list.
        calls: Vec<CallSite>,
    },
}

fn non_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let argv = Vec::<String>::deserialize(deserializer)?;
    if argv.is_empty() {
        return Err(de::Error::custom(FormError::new(
            "command line",
            "[]",
            "`argv` is never empty",
        )));
    }
    Ok(argv)
}

/// An action's `evidence`: a result ending in one of the `pass` outcomes is review evidence for
/// the revision of `subject` it judged.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EvidenceDecl {
    /// What the result judged: one of the action's inputs, or a provider.
    pub subject: EvidenceSubject,
    /// The outcomes that pass, never empty.
    #[serde(deserialize_with = "non_empty_pass")]
    #[schemars(length(min = 1))]
    pub pass: Vec<Outcome>,
}

fn non_empty_pass<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Outcome>, D::Error> {
    let pass = Vec::<Outcome>::deserialize(deserializer)?;
    if pass.is_empty() {
        return Err(de::Error::custom(FormError::new(
            "evidence pass list",
            "[]",
            "`pass` names at least one outcome",
        )));
    }
    Ok(pass)
}

/// An evidence `subject`: a string names one of the action's inputs, and a mapping is a provider
/// `{ provided: <name> }`. Whether the input or provider exists is the loader's question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceSubject {
    /// One of the action's inputs.
    Input(Name),
    /// A provider.
    Provider(Provider),
}

impl<'de> Deserialize<'de> for EvidenceSubject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct SubjectVisitor;

        impl<'de> Visitor<'de> for SubjectVisitor {
            type Value = EvidenceSubject;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an evidence subject: an input name or `{ provided: <name> }`")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<EvidenceSubject, E> {
                Name::parse(value)
                    .map(EvidenceSubject::Input)
                    .map_err(E::custom)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<EvidenceSubject, A::Error> {
                Provider::deserialize(de::value::MapAccessDeserializer::new(map))
                    .map(EvidenceSubject::Provider)
            }
        }

        deserializer.deserialize_any(SubjectVisitor)
    }
}

/// Writes an input as its name and a provider as its mapping.
impl Serialize for EvidenceSubject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            EvidenceSubject::Input(name) => name.serialize(serializer),
            EvidenceSubject::Provider(provider) => provider.serialize(serializer),
        }
    }
}

impl JsonSchema for EvidenceSubject {
    fn schema_name() -> Cow<'static, str> {
        "EvidenceSubject".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "An evidence subject: an input name, or a provider `{ provided: <name> }`.",
            "oneOf": [generator.subschema_for::<Name>(), generator.subschema_for::<Provider>()],
        })
    }
}

/// A human action's `who`: the `tracker.actions` entry whose holders may answer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Who {
    /// The tracker action, or a `$param.<name>` standing for it.
    pub action: ParamValue,
}

/// A load-time parameter declaration, internally tagged on `type`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParamDecl {
    /// A scalar string.
    String {},
    /// An action name whose outputs include each declared output with its kind.
    Action {
        /// The outputs the action must have, each with its kind.
        outputs: BTreeMap<Name, Name>,
    },
}

/// A kind, or a list of kinds any of which the input takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kinds {
    /// One kind.
    One(Name),
    /// Any of these kinds.
    Any(Vec<Name>),
}

struct KindsVisitor;

impl<'de> Visitor<'de> for KindsVisitor {
    type Value = Kinds;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a kind or a list of kinds")
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Kinds, E> {
        Name::parse(value).map(Kinds::One).map_err(E::custom)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Kinds, A::Error> {
        let kinds = Vec::<Name>::deserialize(de::value::SeqAccessDeserializer::new(seq))?;
        if kinds.is_empty() {
            return Err(de::Error::custom(FormError::new(
                "kind list",
                "[]",
                "a kind list names at least one kind",
            )));
        }
        Ok(Kinds::Any(kinds))
    }
}

impl<'de> Deserialize<'de> for Kinds {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(KindsVisitor)
    }
}

/// Writes one kind as its name and a kind list as a list.
impl Serialize for Kinds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Kinds::One(kind) => kind.serialize(serializer),
            Kinds::Any(kinds) => kinds.serialize(serializer),
        }
    }
}

impl JsonSchema for Kinds {
    fn schema_name() -> Cow<'static, str> {
        "Kinds".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        json_schema!({
            "description": "A kind, or a list of kinds.",
            "oneOf": [name.clone(), { "type": "array", "items": name, "minItems": 1 }],
        })
    }
}

/// An input declaration: a kind, a kind list, or `{ kind, optional }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDecl {
    /// The kind or kinds it takes.
    pub kind: Kinds,
    /// Whether it may be absent.
    pub optional: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputFields {
    kind: Kinds,
    #[serde(default)]
    optional: bool,
}

impl<'de> Deserialize<'de> for InputDecl {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct InputVisitor;

        impl<'de> Visitor<'de> for InputVisitor {
            type Value = InputDecl;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an input declaration: a kind, a kind list or `{ kind, optional }`")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<InputDecl, E> {
                KindsVisitor.visit_str(value).map(|kind| InputDecl {
                    kind,
                    optional: false,
                })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<InputDecl, A::Error> {
                KindsVisitor.visit_seq(seq).map(|kind| InputDecl {
                    kind,
                    optional: false,
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<InputDecl, A::Error> {
                let fields = InputFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(InputDecl {
                    kind: fields.kind,
                    optional: fields.optional,
                })
            }
        }

        deserializer.deserialize_any(InputVisitor)
    }
}

/// Writes the declaration as `{ kind, optional }`.
impl Serialize for InputDecl {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("kind", &self.kind)?;
        map.serialize_entry("optional", &self.optional)?;
        map.end()
    }
}

impl JsonSchema for InputDecl {
    fn schema_name() -> Cow<'static, str> {
        "InputDecl".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        let kinds = generator.subschema_for::<Kinds>();
        json_schema!({
            "description": "An input declaration: a kind, a kind list, or `{ kind, optional }`.",
            "oneOf": [
                name.clone(),
                { "type": "array", "items": name, "minItems": 1 },
                {
                    "type": "object",
                    "properties": { "kind": kinds, "optional": { "type": "boolean" } },
                    "required": ["kind"],
                    "additionalProperties": false,
                },
            ],
        })
    }
}

/// An output declaration: a kind, or `{ kind, optional | required_when, from }`. `from` is legal
/// only on a sequence's outputs, which the loader checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDecl {
    /// Its kind.
    pub kind: Name,
    /// Whether it may be absent.
    pub optional: bool,
    /// The input whose binding at run time makes it required; otherwise it is optional.
    pub required_when: Option<Name>,
    /// The call-site output a sequence's output is taken from.
    pub from: Option<ArtefactRef>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputFields {
    kind: Name,
    #[serde(default)]
    optional: Option<bool>,
    #[serde(default)]
    required_when: Option<Name>,
    #[serde(default)]
    from: Option<ArtefactRef>,
}

impl<'de> Deserialize<'de> for OutputDecl {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OutputVisitor;

        impl<'de> Visitor<'de> for OutputVisitor {
            type Value = OutputDecl;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "an output declaration: a kind or `{ kind, optional | required_when, from }`",
                )
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<OutputDecl, E> {
                Ok(OutputDecl {
                    kind: Name::parse(value).map_err(E::custom)?,
                    optional: false,
                    required_when: None,
                    from: None,
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<OutputDecl, A::Error> {
                let fields = OutputFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                if fields.optional.is_some() && fields.required_when.is_some() {
                    return Err(de::Error::custom(FormError::new(
                        "output declaration",
                        fields.kind.to_string(),
                        "it holds at most one of `optional` and `required_when`",
                    )));
                }
                Ok(OutputDecl {
                    kind: fields.kind,
                    optional: fields.optional.unwrap_or(false),
                    required_when: fields.required_when,
                    from: fields.from,
                })
            }
        }

        deserializer.deserialize_any(OutputVisitor)
    }
}

/// Writes the declaration as `{ kind, optional | required_when, from }`, with `optional` only when
/// it is set and the others only when given.
impl Serialize for OutputDecl {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("kind", &self.kind)?;
        if self.optional {
            map.serialize_entry("optional", &true)?;
        }
        if let Some(input) = &self.required_when {
            map.serialize_entry("required_when", input)?;
        }
        if let Some(from) = &self.from {
            map.serialize_entry("from", from)?;
        }
        map.end()
    }
}

impl JsonSchema for OutputDecl {
    fn schema_name() -> Cow<'static, str> {
        "OutputDecl".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        let reference = generator.subschema_for::<ArtefactRef>();
        json_schema!({
            "description": "An output declaration: a kind, or `{ kind, optional | required_when, from }`.",
            "oneOf": [
                name.clone(),
                {
                    "type": "object",
                    "properties": {
                        "kind": name.clone(),
                        "optional": { "type": "boolean" },
                        "required_when": name,
                        "from": reference,
                    },
                    "required": ["kind"],
                    "not": { "required": ["optional", "required_when"] },
                    "additionalProperties": false,
                },
            ],
        })
    }
}

/// An action's `state`: one of the six work states. The derived states (`none`, `queued`,
/// `blocked` and `done`) are refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct WorkState(LifecycleState);

impl WorkState {
    /// The six states a definition may declare.
    pub const STATES: [LifecycleState; 6] = [
        LifecycleState::Planning,
        LifecycleState::AwaitingApproval,
        LifecycleState::Implementing,
        LifecycleState::InReview,
        LifecycleState::AwaitingMerge,
        LifecycleState::Escalated,
    ];

    /// The work state, refusing a derived one.
    pub fn new(state: LifecycleState) -> Result<WorkState, FormError> {
        if Self::STATES.contains(&state) {
            Ok(WorkState(state))
        } else {
            Err(FormError::new(
                "work state",
                state.as_str(),
                "it is a derived state, which a definition never declares",
            ))
        }
    }

    /// The lifecycle state.
    pub fn state(self) -> LifecycleState {
        self.0
    }
}

impl<'de> Deserialize<'de> for WorkState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        WorkState::new(LifecycleState::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

impl JsonSchema for WorkState {
    fn schema_name() -> Cow<'static, str> {
        "WorkState".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let names: Vec<&str> = Self::STATES.iter().map(|state| state.as_str()).collect();
        json_schema!({
            "type": "string",
            "enum": names,
            "description": "One of the six work states an action or a sequence may declare.",
        })
    }
}
