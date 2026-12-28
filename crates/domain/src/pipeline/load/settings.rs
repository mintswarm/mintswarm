//! The `$setting.<path>` arguments of phase 4: a built-in's mode and threshold parameters read as a
//! call-site literal or a reference into the context's factory settings, and each resolved value
//! kept per call path and site.
//!
//! Phase 4's inputs include the context's settings tree,
//! [`LoadContext::settings`](super::LoadContext::settings), which `crates/config` copies from
//! `settings.yaml`. A reference's path walks its mapping keys; a path no mapping holds is absent.
//! Call-site text and values read through a path are typed apart: at the call site a mode is one
//! of the four mode names and a threshold an integer or a string of ASCII digits, the form a
//! `$param` carries, from 0 to 100; through a path a mode is a mode name and a threshold an
//! integer from 0 to 100 only.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::walk::Occurrence;
use super::{EntryRef, SourceFile};
use crate::pipeline::builtins::ParamType;
use crate::pipeline::call::CallSite;
use crate::pipeline::refs::{CallPath, ParamArg, ParamValue, SettingRef};
use crate::pipeline::scalar::Name;
use crate::records::Mode;

/// The highest threshold.
const MAX_THRESHOLD: u64 = 100;

/// A resolved argument: its value, and the reference it was read through, `None` for a literal.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Resolved<T> {
    /// The value.
    pub value: T,
    /// The `$setting.<path>` it was read through; `None` for a call-site literal.
    pub setting: Option<SettingRef>,
}

/// A call of a built-in that takes a mode or a threshold, such as `check_verdict`, with both
/// resolved: one per occurrence phase 4 walks, keyed by its call path and its site.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct VerdictCall {
    /// The pipeline whose table holds it.
    pub pipeline: Name,
    /// Its absolute call path; with `site`, the key later phases join on.
    pub path: CallPath,
    /// The call site, substituted.
    pub site: CallSite,
    /// The file that holds the call site.
    pub file: SourceFile,
    /// The pipeline or action that holds it.
    pub entry: EntryRef,
    /// The resolved mode; `None` when the site gives none.
    pub mode: Option<Resolved<Mode>>,
    /// The resolved threshold; `None` when the site gives none.
    pub threshold: Option<Resolved<u32>>,
}

impl VerdictCall {
    /// The call of the occurrence `o`, with nothing resolved yet.
    pub(super) fn new(o: &Occurrence<'_>) -> VerdictCall {
        VerdictCall {
            pipeline: o.pipeline.clone(),
            path: o.path.clone(),
            site: o.site.clone(),
            file: o.file.clone(),
            entry: o.entry.clone(),
            mode: None,
            threshold: None,
        }
    }
}

/// A resolved mode or threshold argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Argument {
    /// A mode.
    Mode(Resolved<Mode>),
    /// A threshold.
    Threshold(Resolved<u32>),
}

/// Why an argument does not resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Problem {
    /// The reference's path is absent from the settings; the path, without the prefix.
    Absent(String),
    /// The value is not of the parameter's type: why, with a hint for a renamed mode.
    WrongType(String),
}

/// The value at `reference`'s path in `settings`, walking mapping keys; `None` when absent.
pub(super) fn lookup<'s>(settings: &'s Value, reference: &SettingRef) -> Option<&'s Value> {
    reference
        .0
        .iter()
        .try_fold(settings, |value, key| value.as_object()?.get(key))
}

/// The mode named `name`, or why it is none, with the new name of a renamed mode.
fn mode_named(name: Option<&str>, shown: &str) -> Result<Mode, String> {
    if let Some(mode) = name.and_then(|name| Mode::ALL.into_iter().find(|m| m.name() == name)) {
        return Ok(mode);
    }
    let names = Mode::ALL.map(Mode::name).join(", ");
    let renamed = name.and_then(|name| Mode::RENAMED.iter().find(|(old, _)| *old == name));
    Err(match renamed {
        Some((old, new)) => format!(
            "{shown} is no mode: a mode is one of {names}; `{old}` is now {}",
            new.name()
        ),
        None => format!("{shown} is no mode: a mode is one of {names}"),
    })
}

/// The threshold `number`, or why it is none.
fn threshold_of(number: Option<u64>, shown: &str) -> Result<u32, String> {
    number
        .filter(|n| *n <= MAX_THRESHOLD)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            format!("{shown} is no threshold: a threshold is an integer from 0 to {MAX_THRESHOLD}")
        })
}

/// A string of ASCII digits read as a number; `None` for anything else.
fn digits(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The argument `arg` of a parameter typed `ty`, resolved against `settings`: call-site text as
/// a literal, a `$setting.<path>` by the value at its path. `None` when `ty` is neither a mode nor
/// a threshold, or `arg` is a `$param` phase 3 has not substituted.
pub(super) fn argument(
    settings: &Value,
    ty: ParamType,
    arg: &ParamArg,
) -> Option<Result<Argument, Problem>> {
    let resolved = match arg {
        ParamArg::Setting(reference) => {
            let Some(value) = lookup(settings, reference) else {
                return Some(Err(Problem::Absent(reference.path())));
            };
            let shown = format!("its value {value}");
            let setting = Some(reference.clone());
            match ty {
                ParamType::Mode => mode_named(value.as_str(), &shown)
                    .map(|value| Argument::Mode(Resolved { value, setting })),
                ParamType::Threshold => threshold_of(value.as_u64(), &shown)
                    .map(|value| Argument::Threshold(Resolved { value, setting })),
                ParamType::String | ParamType::Action { .. } | ParamType::Events => return None,
            }
        }
        ParamArg::Text(ParamValue::Value(text)) => {
            let shown = "it".to_owned();
            match ty {
                ParamType::Mode => mode_named(Some(text), &shown).map(|value| {
                    Argument::Mode(Resolved {
                        value,
                        setting: None,
                    })
                }),
                ParamType::Threshold => threshold_of(digits(text), &shown).map(|value| {
                    Argument::Threshold(Resolved {
                        value,
                        setting: None,
                    })
                }),
                ParamType::String | ParamType::Action { .. } | ParamType::Events => return None,
            }
        }
        ParamArg::Other(value) => {
            let shown = "it".to_owned();
            match ty {
                ParamType::Mode => mode_named(None, &shown).map(|value| {
                    Argument::Mode(Resolved {
                        value,
                        setting: None,
                    })
                }),
                ParamType::Threshold => threshold_of(value.as_u64(), &shown).map(|value| {
                    Argument::Threshold(Resolved {
                        value,
                        setting: None,
                    })
                }),
                ParamType::String | ParamType::Action { .. } | ParamType::Events => return None,
            }
        }
        ParamArg::Text(ParamValue::Param(_)) => return None,
    };
    Some(resolved.map_err(Problem::WrongType))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn setting(text: &str) -> ParamArg {
        ParamArg::Setting(SettingRef::parse(text).unwrap())
    }

    fn text(text: &str) -> ParamArg {
        ParamArg::Text(ParamValue::Value(text.to_owned()))
    }

    #[test]
    fn lookup_walks_mapping_keys_only() {
        let settings = json!({ "approval": { "plan": { "mode": "judged" } }, "list": [1] });
        let found = |path: &str| lookup(&settings, &SettingRef::parse(path).unwrap()).cloned();
        assert_eq!(found("$setting.approval.plan.mode"), Some(json!("judged")));
        assert_eq!(found("$setting.approval.plan.threshold"), None);
        assert_eq!(found("$setting.list.0"), None);
        assert_eq!(found("$setting.approval.plan.mode.deeper"), None);
    }

    #[test]
    fn literals_and_references_are_typed_apart() {
        let settings = json!({ "a": { "mode": "shadow", "threshold": 75, "text": "75" } });
        let mode = |arg| argument(&settings, ParamType::Mode, &arg).unwrap();
        let threshold = |arg| argument(&settings, ParamType::Threshold, &arg).unwrap();
        assert!(matches!(
            mode(setting("$setting.a.mode")),
            Ok(Argument::Mode(Resolved {
                value: Mode::Shadow,
                setting: Some(_)
            }))
        ));
        assert!(matches!(
            mode(text("dangerously-auto")),
            Ok(Argument::Mode(Resolved {
                value: Mode::DangerouslyAuto,
                setting: None
            }))
        ));
        assert!(matches!(
            threshold(setting("$setting.a.threshold")),
            Ok(Argument::Threshold(Resolved { value: 75, .. }))
        ));
        assert!(matches!(
            threshold(text("75")),
            Ok(Argument::Threshold(Resolved {
                value: 75,
                setting: None
            }))
        ));
        assert!(matches!(
            threshold(ParamArg::Other(json!(0))),
            Ok(Argument::Threshold(Resolved { value: 0, .. }))
        ));
        for refused in [
            threshold(setting("$setting.a.text")),
            threshold(text("101")),
            threshold(text("-1")),
            threshold(ParamArg::Other(json!(101))),
            mode(setting("$setting.a.threshold")),
            mode(text("Judged")),
        ] {
            assert!(matches!(refused, Err(Problem::WrongType(_))), "{refused:?}");
        }
        assert_eq!(
            mode(setting("$setting.a.absent")),
            Err(Problem::Absent("a.absent".to_owned()))
        );
        let Err(Problem::WrongType(why)) = mode(text("never")) else {
            panic!("`never` was taken as a mode");
        };
        assert!(why.contains("dangerously-auto"), "{why}");
        assert_eq!(argument(&settings, ParamType::String, &text("x")), None);
    }
}
