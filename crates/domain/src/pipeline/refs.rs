//! The reference forms: artefact references, sequence inputs, `$param.` references, `$setting.`
//! references, call paths, cross-run refs, pack and local file references, and the input bindings
//! built from them.

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::FormError;
use super::call::one_key;
use super::interpolation::Interpolated;
use super::scalar::{Name, name_core};
use crate::tenets::names::{Chars, Grammar, Part};

/// A name inside a composite form, with the composite's own form in the refusal.
fn name_in(form: &'static str, whole: &str, part: &str) -> Result<Name, FormError> {
    Name::parse(part).map_err(|e| FormError::new(form, whole, e.to_string()))
}

/// `<call>:<output>`: the output `output` of the call site `call` in the same sequence.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ArtefactRef {
    /// The call site: its `as:`, else its action name.
    pub call: Name,
    /// The output.
    pub output: Name,
}

impl ArtefactRef {
    /// Parses an artefact reference.
    pub fn parse(text: &str) -> Result<ArtefactRef, FormError> {
        const FORM: &str = "artefact reference";
        let Some((call, output)) = text.split_once(':') else {
            return Err(FormError::new(FORM, text, "it must be `<call>:<output>`"));
        };
        Ok(ArtefactRef {
            call: name_in(FORM, text, call)?,
            output: name_in(FORM, text, output)?,
        })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let n = name_core();
        format!("^{n}:{n}$")
    }
}

impl fmt::Display for ArtefactRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.call, self.output)
    }
}

string_form!(
    ArtefactRef,
    "An artefact reference, `<call>:<output>`, read in the current sequence."
);

/// `$in.<name>`: a sequence's own input, or, inside an action's own fields, that action's input.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SequenceInput(pub Name);

impl SequenceInput {
    const PREFIX: &str = "$in.";

    /// Parses a sequence input.
    pub fn parse(text: &str) -> Result<SequenceInput, FormError> {
        const FORM: &str = "sequence input";
        match text.strip_prefix(Self::PREFIX) {
            Some(name) => Ok(SequenceInput(name_in(FORM, text, name)?)),
            None => Err(FormError::new(FORM, text, "it must start with `$in.`")),
        }
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^\\$in\\.{}$", name_core())
    }
}

impl fmt::Display for SequenceInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", Self::PREFIX, self.0)
    }
}

string_form!(SequenceInput, "A sequence input, `$in.<name>`.");

/// `$param.<name>`: a load-time parameter, substituted before any check.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ParamRef(pub Name);

impl ParamRef {
    const PREFIX: &str = "$param.";

    /// Parses a parameter reference.
    pub fn parse(text: &str) -> Result<ParamRef, FormError> {
        const FORM: &str = "parameter reference";
        match text.strip_prefix(Self::PREFIX) {
            Some(name) => Ok(ParamRef(name_in(FORM, text, name)?)),
            None => Err(FormError::new(FORM, text, "it must start with `$param.`")),
        }
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^\\$param\\.{}$", name_core())
    }
}

impl fmt::Display for ParamRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", Self::PREFIX, self.0)
    }
}

string_form!(
    ParamRef,
    "A load-time parameter reference, `$param.<name>`."
);

/// `$setting.<path>`: a path in the factory settings, given as a built-in call-site argument and
/// resolved against the settings. The path is one or more `.`-separated mapping keys, each of
/// ASCII letters, digits, `_` and `-`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SettingRef(pub Vec<String>);

impl SettingRef {
    const PREFIX: &str = "$setting.";

    /// Parses a setting reference.
    pub fn parse(text: &str) -> Result<SettingRef, FormError> {
        const FORM: &str = "setting reference";
        let Some(path) = text.strip_prefix(Self::PREFIX) else {
            return Err(FormError::new(FORM, text, "it must start with `$setting.`"));
        };
        let keys: Vec<String> = path.split('.').map(str::to_owned).collect();
        let valid = |key: &String| {
            !key.is_empty()
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        };
        if !keys.iter().all(valid) {
            return Err(FormError::new(
                FORM,
                text,
                "its path is one or more `.`-separated keys of ASCII letters, digits, `_` and `-`",
            ));
        }
        Ok(SettingRef(keys))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        "^\\$setting\\.[A-Za-z0-9_-]+(\\.[A-Za-z0-9_-]+)*$".to_owned()
    }

    /// The path below the settings root, its keys joined by `.`.
    pub fn path(&self) -> String {
        self.0.join(".")
    }
}

impl fmt::Display for SettingRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", Self::PREFIX, self.path())
    }
}

string_form!(
    SettingRef,
    "A setting reference, `$setting.<path>`: `.`-separated keys of the factory settings."
);

/// Call-site names joined by `/`, read from the origin pipeline's root.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CallPath(pub Vec<Name>);

impl CallPath {
    /// Parses a call path of one or more segments.
    pub fn parse(text: &str) -> Result<CallPath, FormError> {
        text.split('/')
            .map(|segment| name_in("call path", text, segment))
            .collect::<Result<_, _>>()
            .map(CallPath)
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let n = name_core();
        format!("^{n}(/{n})*$")
    }
}

impl fmt::Display for CallPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("/")?;
            }
            write!(f, "{segment}")?;
        }
        Ok(())
    }
}

string_form!(CallPath, "A call path: call-site names joined by `/`.");

/// `<call path>:<output>`: an output in another run, under a `ref` beside `provided`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CrossRunRef {
    /// The call site's path.
    pub path: CallPath,
    /// The output.
    pub output: Name,
}

impl CrossRunRef {
    /// Parses a cross-run ref; the last `:` comes before the output.
    pub fn parse(text: &str) -> Result<CrossRunRef, FormError> {
        const FORM: &str = "cross-run ref";
        let Some((path, output)) = text.rsplit_once(':') else {
            return Err(FormError::new(
                FORM,
                text,
                "it must be `<call path>:<output>`",
            ));
        };
        let path = CallPath::parse(path).map_err(|e| FormError::new(FORM, text, e.to_string()))?;
        Ok(CrossRunRef {
            path,
            output: name_in(FORM, text, output)?,
        })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let n = name_core();
        format!("^{n}(/{n})*:{n}$")
    }
}

impl fmt::Display for CrossRunRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.path, self.output)
    }
}

string_form!(
    CrossRunRef,
    "A cross-run ref, `<call path>:<output>`, read in the origin run."
);

/// A pack reference's owner and pack word: `[a-z0-9][a-z0-9._-]*`.
pub(super) const PACK_WORD: Grammar = Grammar(&[Part::Word {
    first: Chars::alnum(""),
    rest: Chars::alnum("._-"),
}]);

/// One path segment: anything but `/` and `\`, and never `.` or `..`.
pub(super) const SEGMENT: &str = r"([^/\\.][^/\\]*|\.[^/\\.][^/\\]*|\.\.[^/\\]+)";

/// The first segment of a local reference, which also never starts with `@`.
const FIRST_LOCAL_SEGMENT: &str = r"([^/\\.@][^/\\]*|\.[^/\\.][^/\\]*|\.\.[^/\\]+)";

/// Checks a relative path: one or more non-empty `/` segments, none of them `.` or `..`, with no
/// backslash.
pub(super) fn check_path(form: &'static str, whole: &str, path: &str) -> Result<(), FormError> {
    if path.contains('\\') {
        return Err(FormError::new(form, whole, "a path holds no `\\`"));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(FormError::new(
                form,
                whole,
                "a path's segments are non-empty and never `.` or `..`",
            ));
        }
    }
    Ok(())
}

/// `@<owner>/<pack>/<path>`: a file inside an imported pipeline pack.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackRef {
    /// The pack's owner.
    pub owner: String,
    /// The pack.
    pub pack: String,
    /// The path inside the pack.
    pub path: String,
}

impl PackRef {
    /// Parses a pack reference.
    pub fn parse(text: &str) -> Result<PackRef, FormError> {
        const FORM: &str = "pack reference";
        let Some(rest) = text.strip_prefix('@') else {
            return Err(FormError::new(FORM, text, "it must start with `@`"));
        };
        let mut parts = rest.splitn(3, '/');
        let (Some(owner), Some(pack), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(FormError::new(
                FORM,
                text,
                "it must be `@<owner>/<pack>/<path>`",
            ));
        };
        if !PACK_WORD.matches(owner) || !PACK_WORD.matches(pack) {
            return Err(FormError::new(
                FORM,
                text,
                format!("the owner and the pack must match {}", PACK_WORD.pattern()),
            ));
        }
        check_path(FORM, text, path)?;
        Ok(PackRef {
            owner: owner.to_owned(),
            pack: pack.to_owned(),
            path: path.to_owned(),
        })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let word = PACK_WORD.pattern();
        let word = word.trim_start_matches('^').trim_end_matches('$');
        format!("^@{word}/{word}/{SEGMENT}(/{SEGMENT})*$")
    }
}

impl fmt::Display for PackRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}/{}/{}", self.owner, self.pack, self.path)
    }
}

string_form!(PackRef, "A pack reference, `@<owner>/<pack>/<path>`.");

/// A path relative to the definitions location, which never starts with `@`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LocalRef(String);

impl LocalRef {
    /// Parses a local reference.
    pub fn parse(text: &str) -> Result<LocalRef, FormError> {
        const FORM: &str = "local reference";
        if text.starts_with('@') {
            return Err(FormError::new(FORM, text, "it never starts with `@`"));
        }
        check_path(FORM, text, text)?;
        Ok(LocalRef(text.to_owned()))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^{FIRST_LOCAL_SEGMENT}(/{SEGMENT})*$")
    }

    /// The path as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LocalRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(
    LocalRef,
    "A local reference: a path relative to the definitions location, never starting with `@`."
);

/// A file position's value: a pack reference when it starts with `@`, else a local reference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum FileRef {
    /// `@<owner>/<pack>/<path>`.
    Pack(PackRef),
    /// A path relative to the definitions location.
    Local(LocalRef),
}

impl FileRef {
    /// Parses a file reference by its first character.
    pub fn parse(text: &str) -> Result<FileRef, FormError> {
        if text.starts_with('@') {
            PackRef::parse(text).map(FileRef::Pack)
        } else {
            LocalRef::parse(text).map(FileRef::Local)
        }
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let pack = PackRef::pattern();
        let local = LocalRef::pattern();
        let unanchor = |p: &str| p.trim_start_matches('^').trim_end_matches('$').to_owned();
        format!("^({}|{})$", unanchor(&pack), unanchor(&local))
    }
}

impl fmt::Display for FileRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FileRef::Pack(pack) => write!(f, "{pack}"),
            FileRef::Local(local) => write!(f, "{local}"),
        }
    }
}

string_form!(
    FileRef,
    "A file reference: a pack reference when it starts with `@`, else a local reference."
);

/// A load-time value: a `$param.<name>` reference, or any other string, an action name included.
/// A string starting with `$` must be a parameter reference.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum ParamValue {
    /// `$param.<name>`, substituted at load.
    Param(ParamRef),
    /// The value itself.
    Value(String),
}

impl ParamValue {
    /// Parses a load-time value.
    pub fn parse(text: &str) -> Result<ParamValue, FormError> {
        if text.starts_with('$') {
            ParamRef::parse(text).map(ParamValue::Param)
        } else {
            Ok(ParamValue::Value(text.to_owned()))
        }
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^([^$][\\s\\S]*|\\$param\\.{})?$", name_core())
    }
}

impl fmt::Display for ParamValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParamValue::Param(param) => write!(f, "{param}"),
            ParamValue::Value(value) => f.write_str(value),
        }
    }
}

string_form!(
    ParamValue,
    "A load-time value: a string or an action name, or `$param.<name>`."
);

/// A call site's load-time value as written: a `$setting.<path>` reference, any other string read
/// as a [`ParamValue`], or any other value, kept as written so that phase 3 can admit it where a
/// built-in takes an integer threshold or a list of event names, as `await_event`'s `events`, and
/// refuse it elsewhere at its call path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamArg {
    /// A string: `$param.<name>`, or the value itself.
    Text(ParamValue),
    /// `$setting.<path>`, which only a built-in's mode or threshold parameter takes.
    Setting(SettingRef),
    /// Any value that is not a string, which phase 3 admits only as a non-negative integer at a
    /// built-in's threshold parameter, or as a list of strings at a built-in's event list
    /// parameter, as `await_event`'s `events`.
    Other(serde_json::Value),
}

impl<'de> Deserialize<'de> for ParamArg {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::String(text) if text.starts_with("$setting") => {
                SettingRef::parse(&text)
                    .map(ParamArg::Setting)
                    .map_err(de::Error::custom)
            }
            serde_json::Value::String(text) => ParamValue::parse(&text)
                .map(ParamArg::Text)
                .map_err(de::Error::custom),
            other => Ok(ParamArg::Other(other)),
        }
    }
}

impl Serialize for ParamArg {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            ParamArg::Text(value) => value.serialize(serializer),
            ParamArg::Setting(reference) => reference.serialize(serializer),
            ParamArg::Other(value) => value.serialize(serializer),
        }
    }
}

impl JsonSchema for ParamArg {
    fn schema_name() -> Cow<'static, str> {
        "ParamArg".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "A call site's load-time value as written: a load-time value, a `$setting.<path>` reference, or any other value. Phase 3 refuses any value that is not a string, except an integer at a built-in threshold parameter and a list of event names at a built-in event list parameter, as `await_event`'s `events`.",
            "anyOf": [
                generator.subschema_for::<ParamValue>(),
                generator.subschema_for::<SettingRef>(),
                { "not": { "type": "string" } },
            ],
        })
    }
}

/// `{ provided: <name> }`, optionally with `ref: <call path>:<output>` for `origin_run` and
/// `previous_run`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    /// The provider, from the closed list the loader checks.
    pub provided: Name,
    /// The output in the other run.
    #[serde(default, rename = "ref")]
    pub reference: Option<CrossRunRef>,
}

/// An input binding under `with`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputBinding {
    /// `<call>:<output>`.
    Artefact(ArtefactRef),
    /// `$in.<name>`.
    Input(SequenceInput),
    /// `$param.<name>`.
    Param(ParamRef),
    /// `{ provided: <name> }`, with an optional `ref`.
    Provider(Provider),
    /// `{ template: "<text>" }`, a composed text.
    Template(Interpolated),
}

/// A binding mapping as written, before its form is told by its keys.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BindingFields {
    #[serde(default)]
    provided: Option<Name>,
    #[serde(default, rename = "ref")]
    reference: Option<String>,
    #[serde(default)]
    template: Option<Interpolated>,
}

impl InputBinding {
    /// Reads a string binding by its prefix.
    pub fn parse(text: &str) -> Result<InputBinding, FormError> {
        if text.starts_with(SequenceInput::PREFIX) {
            SequenceInput::parse(text).map(InputBinding::Input)
        } else if text.starts_with(ParamRef::PREFIX) {
            ParamRef::parse(text).map(InputBinding::Param)
        } else {
            ArtefactRef::parse(text).map(InputBinding::Artefact)
        }
    }

    fn from_fields(fields: BindingFields) -> Result<InputBinding, FormError> {
        const FORM: &str = "input binding";
        match fields {
            BindingFields {
                provided: Some(provided),
                reference,
                template: None,
            } => {
                let reference = reference
                    .map(|r| {
                        CrossRunRef::parse(&r).map_err(|e| FormError::new(FORM, r, e.to_string()))
                    })
                    .transpose()?;
                Ok(InputBinding::Provider(Provider {
                    provided,
                    reference,
                }))
            }
            BindingFields {
                provided: Some(provided),
                template: Some(_),
                ..
            } => Err(FormError::new(
                FORM,
                provided.to_string(),
                "a provider binding holds no `template`",
            )),
            BindingFields {
                provided: None,
                reference: Some(reference),
                ..
            } => Err(FormError::new(
                FORM,
                reference,
                "`ref` without `provided` is the planned `{ ref, path }` binding of \
                 `format_template` (#1441), which isn't accepted yet",
            )),
            BindingFields {
                provided: None,
                reference: None,
                template: Some(template),
            } => Ok(InputBinding::Template(template)),
            BindingFields {
                provided: None,
                reference: None,
                template: None,
            } => Err(FormError::new(
                FORM,
                "{}",
                "a binding mapping needs `provided` or `template`",
            )),
        }
    }
}

impl<'de> Deserialize<'de> for InputBinding {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BindingVisitor;

        impl<'de> Visitor<'de> for BindingVisitor {
            type Value = InputBinding;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "an input binding: a reference string, or a provider or template mapping",
                )
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<InputBinding, E> {
                InputBinding::parse(value).map_err(E::custom)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<InputBinding, A::Error> {
                let fields =
                    BindingFields::deserialize(de::value::MapAccessDeserializer::new(map))?;
                InputBinding::from_fields(fields).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(BindingVisitor)
    }
}

/// Writes the binding as a definition spells it: a reference as its string, a provider as
/// `{ provided, ref }` and a template as `{ template }`.
impl Serialize for InputBinding {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            InputBinding::Artefact(reference) => reference.serialize(serializer),
            InputBinding::Input(input) => input.serialize(serializer),
            InputBinding::Param(param) => param.serialize(serializer),
            InputBinding::Provider(provider) => provider.serialize(serializer),
            InputBinding::Template(template) => one_key(serializer, "template", template),
        }
    }
}

impl JsonSchema for InputBinding {
    fn schema_name() -> Cow<'static, str> {
        "InputBinding".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "description": "An input binding: `<call>:<output>`, `$in.<name>`, `$param.<name>`, `{ provided, ref }` or `{ template }`.",
            "oneOf": [
                generator.subschema_for::<ArtefactRef>(),
                generator.subschema_for::<SequenceInput>(),
                generator.subschema_for::<ParamRef>(),
                generator.subschema_for::<Provider>(),
                {
                    "type": "object",
                    "properties": { "template": generator.subschema_for::<Interpolated>() },
                    "required": ["template"],
                    "additionalProperties": false,
                },
            ],
        })
    }
}
