//! Call sites, chains, control expressions, `reset`, `rounds` entries, timeout steps and a call
//! site's `check` key.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, IgnoredAny, MapAccess, Visitor};
use serde::ser::SerializeMap as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::FormError;
use super::action::{OutcomeMap, StatusMap};
use super::check::CheckSpec;
use super::refs::{InputBinding, ParamArg};
use super::reserved::CONTROL_WORDS;
use super::scalar::{Duration, NOT_NAMES, Name, Outcome};

/// The control expressions written as a bare string.
const BARE: [&str; 4] = ["do_step", "skip", "stop", "rematch"];

/// A call site: a call of an action, with its bindings, routing, guards and hooks.
#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CallSite {
    /// The action it calls.
    pub call: Name,
    /// Its name in the sequence, when it isn't the action's name.
    #[serde(default, rename = "as")]
    pub as_: Option<Name>,
    /// Its input bindings.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub with: BTreeMap<Name, InputBinding>,
    /// Its load-time values.
    #[serde(default)]
    pub params: BTreeMap<Name, ParamArg>,
    /// Its outcome map, which overrides the action's entry by entry.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outcome: OutcomeMap,
    /// Its status handlers.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub on_status: StatusMap,
    /// Its guard entries, one per restarting call site.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<RoundsEntry>,
    /// The timeout steps of a human call or an `await_event` call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timeouts: Vec<TimeoutStep>,
    /// The attempt timeout of an agent or `command` call.
    #[serde(default)]
    pub timeout: Option<Duration>,
    /// The keeper check run posted for the call.
    // Boxed, so that a call site, and every chain entry with it, grows by a pointer only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Box<CheckSpec>>,
    /// The hook run before the action.
    #[serde(default, skip_serializing_if = "Chain::is_empty")]
    pub before: Chain,
    /// The hook run after the action.
    #[serde(default, skip_serializing_if = "Chain::is_empty")]
    pub after: Chain,
}

impl CallSite {
    /// A call of `call` with nothing else, as a bare name in a chain writes it.
    pub fn bare(call: Name) -> CallSite {
        CallSite {
            call,
            as_: None,
            with: BTreeMap::new(),
            params: BTreeMap::new(),
            outcome: OutcomeMap::new(),
            on_status: StatusMap::new(),
            rounds: Vec::new(),
            timeouts: Vec::new(),
            timeout: None,
            check: None,
            before: Chain::default(),
            after: Chain::default(),
        }
    }
}

/// The keys a mapping in a call list or a chain may hold, before its form is told by them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryFields {
    #[serde(default)]
    call: Option<Name>,
    #[serde(default, rename = "as")]
    as_: Option<Name>,
    #[serde(default)]
    with: Option<BTreeMap<Name, InputBinding>>,
    #[serde(default)]
    params: Option<BTreeMap<Name, ParamArg>>,
    #[serde(default)]
    outcome: Option<OutcomeMap>,
    #[serde(default)]
    on_status: Option<StatusMap>,
    #[serde(default)]
    rounds: Option<Vec<RoundsEntry>>,
    #[serde(default)]
    timeouts: Option<Vec<TimeoutStep>>,
    #[serde(default)]
    timeout: Option<Duration>,
    #[serde(default)]
    check: Option<Box<CheckSpec>>,
    #[serde(default)]
    before: Option<Chain>,
    #[serde(default)]
    after: Option<Chain>,
    #[serde(default)]
    restart: Option<Name>,
    #[serde(default)]
    skip_to: Option<Name>,
    #[serde(default)]
    exit: Option<Outcome>,
    #[serde(default)]
    reset: Option<Reset>,
    #[serde(default)]
    parallel: Option<IgnoredAny>,
}

const ENTRY: &str = "call-list or chain entry";

impl EntryFields {
    /// The control keys present, by name.
    fn control_keys(&self) -> Vec<&'static str> {
        [
            ("restart", self.restart.is_some()),
            ("skip_to", self.skip_to.is_some()),
            ("exit", self.exit.is_some()),
            ("reset", self.reset.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, present)| present.then_some(key))
        .collect()
    }

    /// Whether any call-site key other than `call` is present.
    fn has_call_keys(&self) -> bool {
        self.as_.is_some()
            || self.with.is_some()
            || self.params.is_some()
            || self.outcome.is_some()
            || self.on_status.is_some()
            || self.rounds.is_some()
            || self.timeouts.is_some()
            || self.timeout.is_some()
            || self.check.is_some()
            || self.before.is_some()
            || self.after.is_some()
    }
}

impl TryFrom<EntryFields> for CallSite {
    type Error = FormError;

    fn try_from(fields: EntryFields) -> Result<CallSite, FormError> {
        if fields.parallel.is_some() {
            return Err(FormError::new(
                ENTRY,
                "parallel",
                "`parallel` is the reserved fork entry, which the first loader refuses",
            ));
        }
        let Some(call) = fields.call.clone() else {
            return Err(FormError::new(ENTRY, "{}", "a call site needs `call`"));
        };
        if let Some(key) = fields.control_keys().first() {
            return Err(FormError::new(
                ENTRY,
                call.to_string(),
                format!("a call site holds no control key such as `{key}`"),
            ));
        }
        if fields.timeouts.is_some() && fields.timeout.is_some() {
            return Err(FormError::new(
                ENTRY,
                call.to_string(),
                "a call site holds at most one of `timeouts` and `timeout`",
            ));
        }
        Ok(CallSite {
            call,
            as_: fields.as_,
            with: fields.with.unwrap_or_default(),
            params: fields.params.unwrap_or_default(),
            outcome: fields.outcome.unwrap_or_default(),
            on_status: fields.on_status.unwrap_or_default(),
            rounds: fields.rounds.unwrap_or_default(),
            timeouts: fields.timeouts.unwrap_or_default(),
            timeout: fields.timeout,
            check: fields.check,
            before: fields.before.unwrap_or_default(),
            after: fields.after.unwrap_or_default(),
        })
    }
}

impl<'de> Deserialize<'de> for CallSite {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CallVisitor;

        impl<'de> Visitor<'de> for CallVisitor {
            type Value = CallSite;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a call site: a mapping with `call`")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<CallSite, A::Error> {
                let fields = EntryFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                CallSite::try_from(fields).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_map(CallVisitor)
    }
}

/// `{ reset: { call, rounds } }`: zeroes the counter of the guarded `call` for the `from` call
/// site `rounds`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reset {
    /// The guarded call.
    pub call: Name,
    /// The `from` call site of the counter.
    pub rounds: Name,
}

/// One entry of a chain.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a call site is the usual chain entry, read in place by every loader phase"
)]
pub enum ChainEntry {
    /// A call site, or a bare action name with no arguments.
    Call(CallSite),
    /// `do_step`.
    DoStep,
    /// `skip`.
    Skip,
    /// `stop`.
    Stop,
    /// `rematch`.
    Rematch,
    /// `{ restart: <call> }`.
    Restart(Name),
    /// `{ skip_to: <call> }`.
    SkipTo(Name),
    /// `{ exit: <outcome> }`.
    Exit(Outcome),
    /// `{ reset: { call, rounds } }`, a state action.
    Reset(Reset),
}

impl ChainEntry {
    /// Reads a bare string: a bare control expression, or a call with no arguments.
    pub fn parse(text: &str) -> Result<ChainEntry, FormError> {
        match text {
            "do_step" => Ok(ChainEntry::DoStep),
            "skip" => Ok(ChainEntry::Skip),
            "stop" => Ok(ChainEntry::Stop),
            "rematch" => Ok(ChainEntry::Rematch),
            _ if CONTROL_WORDS.contains(&text) => Err(FormError::new(
                ENTRY,
                text,
                "this reserved word is never a bare chain entry",
            )),
            _ => Name::parse(text).map(|name| ChainEntry::Call(CallSite::bare(name))),
        }
    }

    fn from_fields(fields: EntryFields) -> Result<ChainEntry, FormError> {
        if fields.call.is_some() || fields.parallel.is_some() {
            return CallSite::try_from(fields).map(ChainEntry::Call);
        }
        let keys = fields.control_keys();
        let refuse = || {
            FormError::new(
                ENTRY,
                keys.join(", "),
                "a mapping in a chain has `call`, or exactly one of `restart`, `skip_to`, `exit` \
                 and `reset` and nothing else",
            )
        };
        if keys.len() != 1 || fields.has_call_keys() {
            return Err(refuse());
        }
        if let Some(call) = fields.restart {
            Ok(ChainEntry::Restart(call))
        } else if let Some(call) = fields.skip_to {
            Ok(ChainEntry::SkipTo(call))
        } else if let Some(outcome) = fields.exit {
            Ok(ChainEntry::Exit(outcome))
        } else if let Some(reset) = fields.reset {
            Ok(ChainEntry::Reset(reset))
        } else {
            Err(refuse())
        }
    }
}

impl<'de> Deserialize<'de> for ChainEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntryVisitor;

        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = ChainEntry;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a chain entry: a bare control expression or action name, or a mapping")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<ChainEntry, E> {
                ChainEntry::parse(value).map_err(E::custom)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<ChainEntry, A::Error> {
                let fields = EntryFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                ChainEntry::from_fields(fields).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(EntryVisitor)
    }
}

/// Writes a one-key mapping, `{ key: value }`.
pub(super) fn one_key<S: Serializer, V: Serialize + ?Sized>(
    serializer: S,
    key: &str,
    value: &V,
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(Some(1))?;
    map.serialize_entry(key, value)?;
    map.end()
}

/// Writes the entry as a definition spells it: a call site as its mapping, a bare control
/// expression as its word, and the others as their one-key mapping.
impl Serialize for ChainEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            ChainEntry::Call(site) => site.serialize(serializer),
            ChainEntry::DoStep => serializer.serialize_str("do_step"),
            ChainEntry::Skip => serializer.serialize_str("skip"),
            ChainEntry::Stop => serializer.serialize_str("stop"),
            ChainEntry::Rematch => serializer.serialize_str("rematch"),
            ChainEntry::Restart(call) => one_key(serializer, "restart", call),
            ChainEntry::SkipTo(call) => one_key(serializer, "skip_to", call),
            ChainEntry::Exit(outcome) => one_key(serializer, "exit", outcome),
            ChainEntry::Reset(reset) => one_key(serializer, "reset", reset),
        }
    }
}

impl JsonSchema for ChainEntry {
    fn schema_name() -> Cow<'static, str> {
        "ChainEntry".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let name = generator.subschema_for::<Name>();
        let call_site = generator.subschema_for::<CallSite>();
        let outcome = generator.subschema_for::<Outcome>();
        let reset = generator.subschema_for::<Reset>();
        let not_calls: Vec<&str> = NOT_NAMES
            .iter()
            .chain(CONTROL_WORDS.iter())
            .copied()
            .collect();
        let one_key = |key: &str, value: &Schema| {
            json_schema!({
                "type": "object",
                "properties": { key: value },
                "required": [key],
                "additionalProperties": false,
            })
        };
        json_schema!({
            "description": "A chain entry: a bare control expression, a bare action name, a call site, or a one-key `restart`, `skip_to`, `exit` or `reset` mapping.",
            "oneOf": [
                { "type": "string", "enum": BARE },
                { "type": "string", "pattern": Name::pattern(), "not": { "enum": not_calls } },
                call_site,
                one_key("restart", &name),
                one_key("skip_to", &name),
                one_key("exit", &outcome),
                one_key("reset", &reset),
            ],
        })
    }
}

/// A chain: the one type of every outcome-map entry, hook, `on_status` handler, `rewind`,
/// `exceeded` chain and timeout `then` chain. `[]` falls through.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Chain(pub Vec<ChainEntry>);

impl Chain {
    /// Whether it holds no entry, the `[]` that falls through.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A `rounds` guard entry on the restarted call site.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoundsEntry {
    /// The restarting call site.
    pub from: Name,
    /// The number of restarts allowed from it.
    pub max: u32,
    /// The chain run instead of the call once the bound is reached.
    pub exceeded: Chain,
}

/// One step of a human or `await_event` call's `timeouts`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimeoutStep {
    /// How long after the call's own job, an interaction or an event wait, is unblocked it fires.
    pub after: Duration,
    /// The chain it runs.
    pub then: Chain,
}
