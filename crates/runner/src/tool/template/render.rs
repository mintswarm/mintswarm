//! `mintswarm-runner tool template render --definitions DIR [--packs DIR]... --template REF
//! --with NAME=FILE... [--path NAME=PATH]... [--each PATH] [--strict]`: renders one template over
//! example data and prints the text, or with `--each` the `texts` kind as JSON, an authoring aid
//! that is never a gate.
//!
//! The set is the template files of `--definitions` and of each `--packs` directory, keyed as
//! [`super::files`] describes, and `--template` is the full reference of one of its files. Each
//! `--with` binds the file it names as the input `NAME`: a `.md` file is an artefact, its
//! frontmatter the data and its body the prose; a `.yaml`, `.yml` or `.json` file is plain data.
//! A `--path` narrows the input of its name to the value at a Jinja-style value path. A
//! `NAME=VALUE` operand is split at its first `=`, so the value may hold `=` itself.
//!
//! A missing value prints `[undefined]`; under `--strict` it fails the render.
//!
//! `--each` renders the template once per element of the list its value path names, as
//! `format_template`'s `each` does with [`TemplateSet::render_each`]: the path's head names an
//! input, read after its `--path`, and each render binds `item` and `index` beside the inputs,
//! so no `--with` may take those names.
//!
//! # Output
//!
//! The rendered text goes to stdout exactly as the engine gives it, with exit 0; with `--each`,
//! stdout is the compact JSON of the `texts` kind, `{"texts":[{"index":0,"body":"…"},…]}`, and
//! one line break. Nothing goes to stdout on any failure:
//!
//! - a template that does not load is one `template render: ` line per fault, naming the
//!   template and its line, each followed by a `template render: ` line with the engine's parse
//!   message when there is one, exit 1;
//! - a render fault is one `template render: ` line with its class, template and line, and,
//!   under `--strict` only, a second with the innermost engine error when there is one, exit 1;
//!   an `--each` path that misses or names no list is a `missing_value` fault in both modes;
//! - a missing, repeated or unknown argument, a value path that does not parse, a `--path` for
//!   a name no `--with` binds, a `--with` named `item` or `index` beside `--each`, a
//!   `--template` the set does not hold, and an input or template file that cannot be read are
//!   one `template render: ` line and exit 2.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::parse_yaml;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::frontmatter;
use mintswarm_rules::template::{EACH_NAMES, Input, Missing, TemplateSet, ValuePath};

use super::files;

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool template render --definitions DIR \
                         [--packs DIR]... --template REF --with NAME=FILE... \
                         [--path NAME=PATH]... [--each PATH] [--strict]";

/// The prefix of every stderr line.
const PREFIX: &str = "template render: ";

/// The arguments of one render.
#[derive(Debug)]
struct Args {
    definitions: PathBuf,
    packs: Vec<PathBuf>,
    template: String,
    with: BTreeMap<String, PathBuf>,
    paths: BTreeMap<String, ValuePath>,
    each: Option<ValuePath>,
    strict: bool,
}

/// Runs the render on `argv`, the arguments after `tool template render` exactly as given, in
/// the working directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match render(argv, cwd, stderr) {
        Ok(Some(text)) => {
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Ok(None) => Ok(Verdict::Hit),
        Err(unusable) => {
            let _ = writeln!(stderr, "{PREFIX}{unusable}");
            Err(unusable)
        }
    }
}

/// The rendered text, or with `--each` the texts' JSON and a line break, or `None` once a load
/// or render fault is written to `stderr`.
fn render(
    argv: &[OsString],
    cwd: &Path,
    stderr: &mut impl Write,
) -> Result<Option<String>, Unusable> {
    let args = parse(argv, cwd)?;
    let mut inputs = BTreeMap::new();
    for (name, file) in &args.with {
        let mut input = read_input(file)?;
        input.path = args.paths.get(name).cloned();
        inputs.insert(name.clone(), input);
    }
    let collected = files::collect(&args.definitions, &args.packs)?;
    if !collected.files.contains_key(&args.template) {
        return Err(Unusable::new(format!(
            "the template set holds no `{}`",
            args.template
        )));
    }
    let set = match TemplateSet::load(collected.files, collected.overrides) {
        Ok(set) => set,
        Err(faults) => {
            for fault in faults {
                let _ = writeln!(stderr, "{PREFIX}{fault}");
                if let Some(error) = fault.engine_error() {
                    let _ = writeln!(stderr, "{PREFIX}{error}");
                }
            }
            return Ok(None);
        }
    };
    let missing = if args.strict {
        Missing::Fail
    } else {
        Missing::Show
    };
    let rendered = match &args.each {
        Some(each) => set
            .render_each(&args.template, &inputs, each, missing)
            .map(|texts| {
                let mut json = serde_json::to_string(&texts).expect("texts serialise as JSON");
                json.push('\n');
                json
            }),
        None => set.render(&args.template, &inputs, missing),
    };
    match rendered {
        Ok(text) => Ok(Some(text)),
        Err(fault) => {
            let _ = writeln!(stderr, "{PREFIX}{fault}");
            if args.strict
                && let Some(error) = fault.engine_error()
            {
                let _ = writeln!(stderr, "{PREFIX}{error}");
            }
            Ok(None)
        }
    }
}

/// Reads `argv` as the module doc describes, joining relative paths to `cwd`.
fn parse(argv: &[OsString], cwd: &Path) -> Result<Args, Unusable> {
    let usage = |message: String| Unusable::new(format!("{message}; {USAGE}"));
    let mut definitions = None;
    let mut template = None;
    let mut packs = Vec::new();
    let mut with = BTreeMap::new();
    let mut path_texts: Vec<(String, String)> = Vec::new();
    let mut each_text = None;
    let mut strict = false;
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].to_str().unwrap_or_default();
        if flag == "--strict" {
            if strict {
                return Err(usage("--strict given twice".to_owned()));
            }
            strict = true;
            i += 1;
            continue;
        }
        if !matches!(
            flag,
            "--definitions" | "--packs" | "--template" | "--with" | "--path" | "--each"
        ) {
            let arg = argv[i].to_string_lossy();
            return Err(usage(format!("unknown argument {arg:?}")));
        }
        let value = match argv.get(i + 1).map(|value| value.to_str()) {
            Some(Some(value)) if !value.is_empty() && !value.starts_with("--") => value,
            Some(None) => return Err(usage(format!("{flag} needs a UTF-8 value"))),
            _ => return Err(usage(format!("{flag} needs a value"))),
        };
        match flag {
            "--definitions" => once(&mut definitions, flag, cwd.join(value))?,
            "--template" => once(&mut template, flag, value.to_owned())?,
            "--each" => once(&mut each_text, flag, value.to_owned())?,
            "--packs" => packs.push(cwd.join(value)),
            "--with" => {
                let (name, file) = name_value(flag, value)?;
                if with.insert(name.to_owned(), cwd.join(file)).is_some() {
                    return Err(usage(format!("--with {name} given twice")));
                }
            }
            _ => {
                let (name, path) = name_value(flag, value)?;
                if path_texts.iter().any(|(given, _)| given == name) {
                    return Err(usage(format!("--path {name} given twice")));
                }
                path_texts.push((name.to_owned(), path.to_owned()));
            }
        }
        i += 2;
    }
    let mut missing = Vec::new();
    if definitions.is_none() {
        missing.push("--definitions");
    }
    if template.is_none() {
        missing.push("--template");
    }
    if with.is_empty() {
        missing.push("--with");
    }
    let (Some(definitions), Some(template)) = (definitions, template) else {
        return Err(usage(format!("missing {}", missing.join(", "))));
    };
    if !missing.is_empty() {
        return Err(usage(format!("missing {}", missing.join(", "))));
    }
    let mut paths = BTreeMap::new();
    for (name, text) in path_texts {
        if !with.contains_key(&name) {
            return Err(usage(format!("--path {name} names no --with input")));
        }
        let path =
            ValuePath::parse(&text).map_err(|fault| usage(format!("--path {name}: {fault}")))?;
        paths.insert(name, path);
    }
    let each = match each_text {
        Some(text) => {
            if let Some(name) = EACH_NAMES.iter().find(|name| with.contains_key(**name)) {
                return Err(usage(format!("--with {name} is reserved with --each")));
            }
            Some(ValuePath::parse(&text).map_err(|fault| usage(format!("--each: {fault}")))?)
        }
        None => None,
    };
    Ok(Args {
        definitions,
        packs,
        template,
        with,
        paths,
        each,
        strict,
    })
}

/// Sets `slot` to `value`, refusing a flag given twice.
fn once<T>(slot: &mut Option<T>, flag: &str, value: T) -> Result<(), Unusable> {
    if slot.replace(value).is_some() {
        return Err(Unusable::new(format!("{flag} given twice; {USAGE}")));
    }
    Ok(())
}

/// `value` split at its first `=` into a name and a value, both non-empty.
fn name_value<'a>(flag: &str, value: &'a str) -> Result<(&'a str, &'a str), Unusable> {
    match value.split_once('=') {
        Some((name, rest)) if !name.is_empty() && !rest.is_empty() => Ok((name, rest)),
        _ => Err(Unusable::new(format!(
            "{flag} takes NAME=VALUE with both non-empty; {USAGE}"
        ))),
    }
}

/// The input the file at `file` holds, read by its extension.
fn read_input(file: &Path) -> Result<Input, Unusable> {
    let shown = file.display();
    let extension = file.extension().and_then(|extension| extension.to_str());
    if !matches!(extension, Some("md" | "yaml" | "yml" | "json")) {
        return Err(Unusable::new(format!(
            "{shown}: an input is a .md, .yaml, .yml or .json file"
        )));
    }
    let bytes = std::fs::read(file)
        .map_err(|error| Unusable::new(format!("cannot read {shown}: {error}")))?;
    let text =
        String::from_utf8(bytes).map_err(|_| Unusable::new(format!("{shown} is not UTF-8")))?;
    let yaml = |text: &str| {
        parse_yaml(text)
            .map_err(|error| Unusable::new(format!("{shown} does not read as YAML: {error}")))
    };
    let (data, prose) = match extension {
        Some("md") => {
            let (block, body) = frontmatter::split(&text)
                .map_err(|error| Unusable::new(format!("{shown}: {error}")))?;
            (yaml(block)?, Some(body.to_owned()))
        }
        Some("json") => (
            serde_json::from_str(&text).map_err(|error| {
                Unusable::new(format!("{shown} does not read as JSON: {error}"))
            })?,
            None,
        ),
        _ => (yaml(&text)?, None),
    };
    Ok(Input {
        data,
        prose,
        path: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn name_value_splits_at_the_first_equals() {
        assert_eq!(
            name_value("--path", r#"r=map["a=b"]"#).expect("split"),
            ("r", r#"map["a=b"]"#)
        );
        for value in ["r", "=x", "r="] {
            assert!(name_value("--with", value).is_err(), "{value}");
        }
    }

    #[test]
    fn arguments_are_read() {
        let args = parse(
            &os(&[
                "--definitions",
                "d",
                "--packs",
                "p",
                "--packs",
                "/q",
                "--template",
                "@o/p/templates/a.md",
                "--with",
                "r=r.md",
                "--path",
                "r=items",
                "--strict",
            ]),
            Path::new("/work"),
        )
        .expect("arguments");
        assert_eq!(args.definitions, PathBuf::from("/work/d"));
        assert_eq!(args.packs, [PathBuf::from("/work/p"), PathBuf::from("/q")]);
        assert_eq!(args.template, "@o/p/templates/a.md");
        assert_eq!(args.with["r"], PathBuf::from("/work/r.md"));
        assert_eq!(args.paths["r"].to_string(), "items");
        assert!(args.each.is_none());
        assert!(args.strict);

        let args = parse(
            &os(&[
                "--definitions",
                "d",
                "--template",
                "t",
                "--with",
                "r=r.md",
                "--each",
                "r.items",
            ]),
            Path::new("/work"),
        )
        .expect("arguments");
        assert_eq!(
            args.each.map(|each| each.to_string()).as_deref(),
            Some("r.items")
        );
    }

    #[test]
    fn arguments_that_do_not_read_are_refused() {
        let base = ["--definitions", "d", "--template", "t", "--with", "r=r.md"];
        for extra in [
            &[][..],
            &["--with", "r=s.md"],
            &["--path", "x=items"],
            &["--path", "r=items["],
            &["--path", "r=a", "--path", "r=b"],
            &["--template", "u"],
            &["--strict", "--strict"],
            &["--each", "r.a", "--each", "r.b"],
            &["--each", "r.items["],
            &["--each"],
            &["--each", "r", "--with", "item=i.md"],
            &["--each", "r", "--with", "index=i.md"],
            &["--packs"],
            &["--other", "x"],
        ] {
            let mut argv = os(&base);
            argv.extend(os(extra));
            if extra.is_empty() {
                argv.truncate(4);
            }
            assert!(parse(&argv, Path::new("/w")).is_err(), "{extra:?}");
        }
    }
}
