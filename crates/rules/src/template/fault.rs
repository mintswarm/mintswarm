//! The faults of value paths, loading and rendering, and the classing of engine errors.
//!
//! Every `Display` is built from the fault's class or kind, set keys, lines, and binding names
//! and paths only, never from the engine's message, so no fault text quotes the render's data.

use std::collections::BTreeMap;
use std::fmt;

use minijinja::ErrorKind;

use super::Missing;

/// A value path that does not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathFault {
    /// The byte offset in the path text where parsing stops.
    pub offset: usize,
}

impl fmt::Display for PathFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the value path does not parse at offset {}", self.offset)
    }
}

impl std::error::Error for PathFault {}

/// What went wrong when a template set was loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadFaultKind {
    /// A file, or an override, does not parse.
    Syntax,
    /// An override is keyed by a reference that no file in the set holds.
    UnknownOverrideTarget,
}

/// A fault found while loading a template set.
#[derive(Debug)]
pub struct LoadFault {
    /// What went wrong.
    pub kind: LoadFaultKind,
    /// The set key of the file, or the key the override names.
    pub key: String,
    /// Whether the fault is in an override rather than in a file of the set.
    pub from_override: bool,
    /// The line of a syntax fault, when the engine gives one.
    pub line: Option<usize>,
    error: Option<minijinja::Error>,
}

impl LoadFault {
    pub(crate) fn syntax(key: &str, from_override: bool, error: minijinja::Error) -> LoadFault {
        LoadFault {
            kind: LoadFaultKind::Syntax,
            key: key.to_owned(),
            from_override,
            line: error.line(),
            error: Some(error),
        }
    }

    pub(crate) fn unknown_target(key: &str) -> LoadFault {
        LoadFault {
            kind: LoadFaultKind::UnknownOverrideTarget,
            key: key.to_owned(),
            from_override: true,
            line: None,
            error: None,
        }
    }

    /// The engine's parse error, for tools that show the author its full message; it is not
    /// part of this fault's `Display`.
    pub fn engine_error(&self) -> Option<&minijinja::Error> {
        self.error.as_ref()
    }
}

impl fmt::Display for LoadFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = if self.from_override {
            "the override of"
        } else {
            "the template"
        };
        match self.kind {
            LoadFaultKind::Syntax => {
                write!(f, "{what} `{}` does not parse", self.key)?;
                if let Some(line) = self.line {
                    write!(f, " (line {line})")?;
                }
                Ok(())
            }
            LoadFaultKind::UnknownOverrideTarget => {
                write!(f, "{what} `{}` names no file in the template set", self.key)
            }
        }
    }
}

impl std::error::Error for LoadFault {}

/// The class of a render fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultClass {
    /// A missing value under [`Missing::Fail`].
    MissingValue,
    /// An include, import or `extends` named a template the set does not hold.
    TemplateNotFound,
    /// The render ran out of fuel.
    Budget,
    /// The rendered text is longer than the limit.
    TooLong,
    /// Any other engine fault, a recursion overflow included.
    Engine,
}

impl FaultClass {
    /// The class's snake-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            FaultClass::MissingValue => "missing_value",
            FaultClass::TemplateNotFound => "template_not_found",
            FaultClass::Budget => "budget",
            FaultClass::TooLong => "too_long",
            FaultClass::Engine => "engine",
        }
    }
}

impl fmt::Display for FaultClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A fault of a render.
#[derive(Debug)]
pub struct RenderFault {
    /// The fault's class.
    pub class: FaultClass,
    /// The set key of the innermost template the fault was raised in, when it is one.
    pub template: Option<String>,
    /// The line of the innermost error, when the engine gives one.
    pub line: Option<usize>,
    /// The input name and its value path, for a binding path that misses.
    pub binding: Option<(String, String)>,
    error: Option<minijinja::Error>,
}

impl RenderFault {
    pub(crate) fn binding(input: &str, path: &str) -> RenderFault {
        RenderFault {
            class: FaultClass::MissingValue,
            template: None,
            line: None,
            binding: Some((input.to_owned(), path.to_owned())),
            error: None,
        }
    }

    pub(crate) fn too_long() -> RenderFault {
        RenderFault {
            class: FaultClass::TooLong,
            template: None,
            line: None,
            binding: None,
            error: None,
        }
    }

    /// Classes an engine error by its innermost `minijinja::Error`, and takes its template name
    /// when that is a key of the set.
    pub(crate) fn classify<V>(
        error: minijinja::Error,
        missing: Missing,
        keys: &BTreeMap<String, V>,
    ) -> RenderFault {
        let inner = innermost(&error);
        let class = match inner.kind() {
            ErrorKind::UndefinedError if missing == Missing::Fail => FaultClass::MissingValue,
            ErrorKind::TemplateNotFound => FaultClass::TemplateNotFound,
            ErrorKind::OutOfFuel => FaultClass::Budget,
            _ => FaultClass::Engine,
        };
        let template = inner
            .name()
            .filter(|name| keys.contains_key(*name))
            .map(str::to_owned);
        let line = inner.line();
        RenderFault {
            class,
            template,
            line,
            binding: None,
            error: Some(error),
        }
    }

    /// The innermost `minijinja::Error` of the fault, when it came from the engine; `None` for
    /// `too_long` and for a binding path that misses. It is not part of the fault's `Display`.
    pub fn engine_error(&self) -> Option<&minijinja::Error> {
        self.error.as_ref().map(innermost)
    }
}

impl fmt::Display for RenderFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.class)?;
        if let Some((input, path)) = &self.binding {
            write!(f, ": the input `{input}` has no value at `{path}`")?;
        }
        if let Some(template) = &self.template {
            write!(f, " in `{template}`")?;
        }
        if let Some(line) = self.line {
            write!(f, " (line {line})")?;
        }
        Ok(())
    }
}

impl std::error::Error for RenderFault {}

/// Walks `error`'s `source` chain to its innermost `minijinja::Error`.
fn innermost(error: &minijinja::Error) -> &minijinja::Error {
    let mut at = error;
    while let Some(next) =
        std::error::Error::source(at).and_then(|source| source.downcast_ref::<minijinja::Error>())
    {
        at = next;
    }
    at
}
