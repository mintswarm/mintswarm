//! Jinja templates over data that cannot turn into markup, a mention or a marker.
//!
//! A [`TemplateSet`] holds in-memory sources keyed by their full reference, with overrides
//! applied, and renders one of them over named [`Input`]s with `minijinja`, once with
//! [`TemplateSet::render`] or once per element of a list with [`TemplateSet::render_each`]:
//!
//! - every data string and map key is escaped on entry with a fixed table of numeric
//!   entities, so the formatter prints values as they are and template text unchanged;
//! - an array, a dictionary or an artefact printed whole prints as its compact JSON with
//!   sorted keys, escaped once;
//! - the `raw`, `prose` and `code` filters decode a value, give an artefact's body, and
//!   write a value in a fenced block;
//! - a missing value prints `[undefined]` under [`Missing::Show`] and fails under
//!   [`Missing::Fail`]. The engine does not tell a missing value apart from the value of an
//!   inline `if` with no `else` whose test is false, so under `Show` that prints `[undefined]`
//!   too; templates write `{{ x if c else "" }}`. Under `Fail` it prints empty text;
//! - faults are classed by the innermost engine error and never quote the data.
//!
//! [`decode`] undoes the escaping table in one pass, for a caller that sends rendered text
//! somewhere that takes it decoded.
//!
//! Includes, imports and `extends` resolve inside the set: a name starting with `@` is a full
//! reference; any other name is the path inside its pack for a pack file (or an override of
//! one), and the local reference for a project file.

mod fault;
mod path;
mod print;
mod value;

use std::borrow::Cow;
use std::collections::BTreeMap;

use minijinja::syntax::SyntaxConfig;
use minijinja::{AutoEscape, Environment, UndefinedBehavior, Value};
use mintswarm_domain::data_kinds::{IndexedText, TextsData};

pub use fault::{FaultClass, LoadFault, LoadFaultKind, PathFault, RenderFault};
pub use path::ValuePath;
pub use value::decode;

/// What a missing value does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Missing {
    /// It prints `[undefined]`. So does an inline `if` with no `else` whose test is false,
    /// which the engine cannot tell apart from a missing value; templates write `else ""`.
    #[default]
    Show,
    /// The render fails with `missing_value`.
    Fail,
}

/// One input: an artefact (its fields, plus an optional prose body) or plain data, optionally
/// narrowed by its binding's path.
#[derive(Clone, Debug)]
pub struct Input {
    /// The input's data, or an artefact's fields.
    pub data: serde_json::Value,
    /// An artefact's prose body.
    pub prose: Option<String>,
    /// The binding's value path, which narrows the input to plain data inside it.
    pub path: Option<ValuePath>,
}

/// The fuel each render may spend.
const FUEL: u64 = 1_000_000;

/// The names `each` binds for each element, `item` and then `index`; no input may take them
/// beside `each`.
pub const EACH_NAMES: [&str; 2] = ["item", "index"];

/// The longest rendered text, in characters: GitHub's comment limit less the marker reserve.
const MAX_CHARS: usize = 65_279;

/// A loaded set of templates keyed by their full reference, with overrides applied.
#[derive(Clone, Debug)]
pub struct TemplateSet {
    sources: BTreeMap<String, String>,
}

impl TemplateSet {
    /// Loads `files`, keyed by their full reference, and `overrides`, keyed by the reference of
    /// the file each replaces. Line endings are normalised to LF. Every fault is returned,
    /// sorted by key: an override of a key the files do not hold, and a source that does not
    /// parse, with its line.
    pub fn load(
        files: BTreeMap<String, String>,
        overrides: BTreeMap<String, String>,
    ) -> Result<TemplateSet, Vec<LoadFault>> {
        let mut faults = Vec::new();
        let mut sources: BTreeMap<String, String> = files
            .into_iter()
            .map(|(key, source)| (key, normalise(&source)))
            .collect();
        let mut overridden = Vec::new();
        for (key, source) in overrides {
            match sources.get_mut(&key) {
                Some(target) => {
                    *target = normalise(&source);
                    overridden.push(key);
                }
                None => faults.push(LoadFault::unknown_target(&key)),
            }
        }
        let mut env = Environment::new();
        env.set_syntax(syntax());
        for (key, source) in &sources {
            if let Err(error) = env.template_from_named_str(key, source) {
                faults.push(LoadFault::syntax(key, overridden.contains(key), error));
            }
        }
        if faults.is_empty() {
            Ok(TemplateSet { sources })
        } else {
            faults.sort_by(|a, b| a.key.cmp(&b.key));
            Err(faults)
        }
    }

    /// Renders `name` with each input bound to its name. Binding paths resolve on the raw
    /// data first: a miss binds the name as undefined under [`Missing::Show`] and fails with
    /// `missing_value` before the template runs under [`Missing::Fail`]. The same set and
    /// inputs give the same bytes.
    pub fn render(
        &self,
        name: &str,
        inputs: &BTreeMap<String, Input>,
        missing: Missing,
    ) -> Result<String, RenderFault> {
        let context = context(inputs, missing)?;
        let env = self.environment(missing)?;
        self.render_in(&env, name, context, missing)
    }

    /// Renders `name` once per element of the list `each` names, binding the inputs as
    /// [`TemplateSet::render`] does, plus `item`, the element, and `index`, its zero-based
    /// position, as a native integer. The texts come out in element order, each limited and
    /// fuelled as one render; an empty list gives no texts.
    ///
    /// An input named in [`EACH_NAMES`] is an `engine` fault. The `each` path's head names an
    /// input, and the path resolves on that input's raw data after its binding path narrows it
    /// (an artefact's fields when it has none); a path that misses or names no list is a
    /// `missing_value` fault under either mode. An index past `u32::MAX` is `too_long`.
    pub fn render_each(
        &self,
        name: &str,
        inputs: &BTreeMap<String, Input>,
        each: &ValuePath,
        missing: Missing,
    ) -> Result<TextsData, RenderFault> {
        if let Some(reserved) = inputs
            .keys()
            .find(|input| EACH_NAMES.contains(&input.as_str()))
        {
            return Err(RenderFault::each_reserved(reserved));
        }
        let context = context(inputs, missing)?;
        let roots: BTreeMap<&str, &serde_json::Value> = inputs
            .iter()
            .filter_map(|(input_name, input)| {
                let data = match &input.path {
                    Some(path) => path.resolve(&input.data)?,
                    None => &input.data,
                };
                Some((input_name.as_str(), data))
            })
            .collect();
        let Some(serde_json::Value::Array(items)) = each.resolve_in(&roots) else {
            return Err(RenderFault::each_path(&each.to_string()));
        };
        let env = self.environment(missing)?;
        let mut texts = Vec::with_capacity(items.len());
        for (position, item) in items.iter().enumerate() {
            let index = u32::try_from(position).map_err(|_| RenderFault::too_long())?;
            let mut context = context.clone();
            context.insert(EACH_NAMES[0].to_owned(), value::convert(item));
            context.insert(EACH_NAMES[1].to_owned(), Value::from(index));
            let body = self.render_in(&env, name, context, missing)?;
            texts.push(IndexedText { index, body });
        }
        Ok(TextsData { texts })
    }

    /// The environment every render of the set runs in, with each source added.
    fn environment(&self, missing: Missing) -> Result<Environment<'_>, RenderFault> {
        let mut env = Environment::new();
        env.set_syntax(syntax());
        env.set_auto_escape_callback(|_| AutoEscape::None);
        env.set_undefined_behavior(match missing {
            Missing::Show => UndefinedBehavior::Chainable,
            Missing::Fail => UndefinedBehavior::Strict,
        });
        env.set_fuel(Some(FUEL));
        env.set_path_join_callback(join);
        print::install(&mut env, missing);
        for (key, source) in &self.sources {
            if let Err(error) = env.add_template(key, source) {
                return Err(RenderFault::classify(error, missing, &self.sources));
            }
        }
        Ok(env)
    }

    /// Renders `name` in `env` over `context`, refusing a text longer than the limit.
    fn render_in(
        &self,
        env: &Environment<'_>,
        name: &str,
        context: BTreeMap<String, Value>,
        missing: Missing,
    ) -> Result<String, RenderFault> {
        let text = env
            .get_template(name)
            .and_then(|template| template.render(Value::from(context)))
            .map_err(|error| RenderFault::classify(error, missing, &self.sources))?;
        if text.chars().count() > MAX_CHARS {
            return Err(RenderFault::too_long());
        }
        Ok(text)
    }
}

/// Each input bound to its name, its binding path resolved on the raw data first: a miss is
/// undefined under [`Missing::Show`] and a `missing_value` fault under [`Missing::Fail`].
fn context(
    inputs: &BTreeMap<String, Input>,
    missing: Missing,
) -> Result<BTreeMap<String, Value>, RenderFault> {
    let mut context = BTreeMap::new();
    for (input_name, input) in inputs {
        let value = match &input.path {
            Some(path) => match path.resolve(&input.data) {
                Some(data) => value::convert(data),
                None if missing == Missing::Fail => {
                    return Err(RenderFault::binding(input_name, &path.to_string()));
                }
                None => Value::UNDEFINED,
            },
            None => match &input.prose {
                Some(prose) => value::Artefact::value(&input.data, prose),
                None => value::convert(&input.data),
            },
        };
        context.insert(input_name.clone(), value);
    }
    Ok(context)
}

/// The syntax every template uses.
fn syntax() -> SyntaxConfig {
    SyntaxConfig::builder()
        .trim_blocks(true)
        .lstrip_blocks(true)
        .keep_trailing_newline(true)
        .build()
        .expect("the default delimiters are valid")
}

/// `source` with CRLF line endings normalised to LF.
fn normalise(source: &str) -> String {
    source.replace("\r\n", "\n")
}

/// Resolves the name an include, import or `extends` writes in `parent`: a name starting with
/// `@` is a full reference; otherwise it is the path inside `parent`'s pack when `parent` is a
/// pack file `@owner/pack/…`, and the local reference when it is a project file.
fn join<'s>(name: &'s str, parent: &'s str) -> Cow<'s, str> {
    if name.starts_with('@') {
        return Cow::Borrowed(name);
    }
    match pack_prefix(parent) {
        Some(prefix) => Cow::Owned(format!("{prefix}{name}")),
        None => Cow::Borrowed(name),
    }
}

/// The `@owner/pack/` prefix of a pack reference.
fn pack_prefix(reference: &str) -> Option<&str> {
    if !reference.starts_with('@') {
        return None;
    }
    let owner_end = reference.find('/')?;
    let pack_end = owner_end + 1 + reference[owner_end + 1..].find('/')?;
    Some(&reference[..=pack_end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_resolve_by_origin() {
        assert_eq!(
            join("templates/partials/b.md", "@o/p/templates/a.md"),
            "@o/p/templates/partials/b.md"
        );
        assert_eq!(
            join(
                "pipelines/templates/partials/b.md",
                "pipelines/templates/a.md"
            ),
            "pipelines/templates/partials/b.md"
        );
        assert_eq!(
            join("@q/r/templates/c.md", "pipelines/templates/a.md"),
            "@q/r/templates/c.md"
        );
        assert_eq!(
            join("@q/r/templates/c.md", "@o/p/templates/a.md"),
            "@q/r/templates/c.md"
        );
    }
}
