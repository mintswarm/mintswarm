//! The formatter, the compact JSON writer, and the `raw`, `prose` and `code` filters.

use minijinja::value::{Rest, ValueKind};
use minijinja::{Error, ErrorKind, Output, State, Value};

use super::Missing;
use super::value::{Artefact, decode, escape};

/// What an undefined value prints under [`Missing::Show`].
pub(crate) const UNDEFINED: &str = "[undefined]";

fn undefined_error() -> Error {
    Error::new(ErrorKind::UndefinedError, "a missing value was used")
}

fn write_failed(_: std::fmt::Error) -> Error {
    Error::new(ErrorKind::WriteFailure, "the output could not be written")
}

/// The formatter: the safe mark is ignored, an undefined value prints `[undefined]` under
/// `Show` and empty text under `Fail`, an array, dictionary or artefact prints as its escaped
/// compact JSON, and any other value prints as the engine displays it.
pub(crate) fn format(missing: Missing, out: &mut Output<'_>, value: &Value) -> Result<(), Error> {
    if value.is_undefined() {
        return match missing {
            Missing::Show => out.write_str(UNDEFINED).map_err(write_failed),
            // Under `Strict` the engine refuses every missing value printed directly before
            // the formatter runs, and lets through only its silent undefined: the value of an
            // inline `if` with no `else` whose test is false. Jinja prints that as empty text,
            // and no data is missing, so it prints nothing here.
            Missing::Fail => Ok(()),
        };
    }
    if is_structure(value) {
        let json = compact_json(value, missing)?;
        out.write_str(&escape(&json)).map_err(write_failed)
    } else {
        write!(out, "{value}").map_err(write_failed)
    }
}

/// Whether `value` prints as JSON: an array, a dictionary or an artefact.
fn is_structure(value: &Value) -> bool {
    value.downcast_object_ref::<Artefact>().is_some()
        || matches!(value.kind(), ValueKind::Seq | ValueKind::Map)
}

/// Writes `value` as compact JSON with sorted keys, from the decoded strings.
pub(crate) fn compact_json(value: &Value, missing: Missing) -> Result<String, Error> {
    let mut out = String::new();
    write_json(&mut out, value, missing)?;
    Ok(out)
}

fn quote(out: &mut String, text: &str) {
    out.push_str(&serde_json::Value::from(decode(text)).to_string());
}

fn write_json(out: &mut String, value: &Value, missing: Missing) -> Result<(), Error> {
    if let Some(artefact) = value.downcast_object_ref::<Artefact>() {
        return write_json(out, &artefact.fields, missing);
    }
    match value.kind() {
        ValueKind::Undefined => match missing {
            Missing::Show => out.push_str("null"),
            Missing::Fail => return Err(undefined_error()),
        },
        ValueKind::None => out.push_str("null"),
        ValueKind::Bool => out.push_str(if value.is_true() { "true" } else { "false" }),
        ValueKind::Number => {
            if value.is_integer() {
                out.push_str(&value.to_string());
            } else {
                let number = f64::try_from(value.clone())
                    .ok()
                    .and_then(serde_json::Number::from_f64);
                match number {
                    Some(n) => out.push_str(&n.to_string()),
                    None => out.push_str("null"),
                }
            }
        }
        ValueKind::String => quote(out, value.as_str().unwrap_or_default()),
        ValueKind::Seq | ValueKind::Iterable => {
            out.push('[');
            for (i, item) in value.try_iter()?.enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, &item, missing)?;
            }
            out.push(']');
        }
        ValueKind::Map => {
            let mut entries = Vec::new();
            for key in value.try_iter()? {
                let item = value.get_item(&key)?;
                let name = match key.as_str() {
                    Some(text) => decode(text),
                    None => key.to_string(),
                };
                entries.push((name, item));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            out.push('{');
            for (i, (name, item)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::Value::from(name.as_str()).to_string());
                out.push(':');
                write_json(out, item, missing)?;
            }
            out.push('}');
        }
        _ => {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "a value of this kind cannot be written as JSON",
            ));
        }
    }
    Ok(())
}

/// The text `raw` and `code` take from a defined value: a string decoded, an array, a
/// dictionary or an artefact as its compact JSON, any other value as the engine displays it.
fn raw_text(value: &Value, missing: Missing) -> Result<String, Error> {
    if is_structure(value) {
        compact_json(value, missing)
    } else if let Some(text) = value.as_str() {
        Ok(decode(text))
    } else {
        Ok(value.to_string())
    }
}

/// `raw`: the value with the escaping decoded.
pub(crate) fn raw(missing: Missing, value: Value) -> Result<Value, Error> {
    if value.is_undefined() {
        return pass_missing(missing, value);
    }
    if is_structure(&value) || value.as_str().is_some() {
        raw_text(&value, missing).map(Value::from)
    } else {
        Ok(value)
    }
}

/// `prose`: an artefact's escaped body.
pub(crate) fn prose(missing: Missing, value: Value) -> Result<Value, Error> {
    if value.is_undefined() {
        return pass_missing(missing, value);
    }
    match value.downcast_object_ref::<Artefact>() {
        Some(artefact) => Ok(Value::from(artefact.prose.as_str())),
        None => Err(Error::new(
            ErrorKind::InvalidOperation,
            "prose applies only to an artefact input",
        )),
    }
}

/// `code` and `code(lang)`: the value in a fenced block whose fence is longer than any
/// backtick run in it, preceded by a line break.
pub(crate) fn code(missing: Missing, value: Value, args: Rest<Value>) -> Result<Value, Error> {
    if args.len() > 1 {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "code takes at most one language",
        ));
    }
    let lang = match args.first() {
        None => String::new(),
        Some(lang) if lang.is_none() => String::new(),
        Some(lang) if lang.is_undefined() => match missing {
            Missing::Show => String::new(),
            Missing::Fail => return Err(undefined_error()),
        },
        Some(lang) => one_line(&match lang.as_str() {
            Some(text) => text.to_owned(),
            None => lang.to_string(),
        }),
    };
    if value.is_undefined() {
        return pass_missing(missing, value);
    }
    let text = raw_text(&value, missing)?;
    let text = text.strip_suffix('\n').unwrap_or(&text);
    let fence = "`".repeat(fence_len(text));
    Ok(Value::from(format!("\n{fence}{lang}\n{text}\n{fence}\n")))
}

/// A missing value passed through a filter: unchanged under `Show`, refused under `Fail`.
fn pass_missing(missing: Missing, value: Value) -> Result<Value, Error> {
    match missing {
        Missing::Show => Ok(value),
        Missing::Fail => Err(undefined_error()),
    }
}

/// `text` with each `\r\n`, `\n` or `\r` written as one space.
fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

/// The fence length for `text`: one more than its longest backtick run, at least three.
fn fence_len(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    (longest + 1).max(3)
}

/// Registers the formatter and the module's filters on `env`.
pub(crate) fn install(env: &mut minijinja::Environment<'_>, missing: Missing) {
    env.set_formatter(
        move |out: &mut Output<'_>, _: &mut State<'_, '_>, value: &Value| {
            format(missing, out, value)
        },
    );
    env.add_filter("raw", move |value: Value| raw(missing, value));
    env.add_filter("prose", move |value: Value| prose(missing, value));
    env.add_filter("code", move |value: Value, args: Rest<Value>| {
        code(missing, value, args)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_is_longer_than_any_run() {
        assert_eq!(fence_len("plain"), 3);
        assert_eq!(fence_len("a ``` b"), 4);
        assert_eq!(fence_len("`````"), 6);
    }

    #[test]
    fn line_breaks_become_spaces() {
        assert_eq!(one_line("a\r\nb\nc\rd"), "a b c d");
    }
}
