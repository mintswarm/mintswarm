//! The generator of the domain [`ArtefactKind`](super::ArtefactKind): Rust source from the values
//! of the proto `ArtefactKind` and their `artefact_class`, `artefact_data`,
//! `artefact_without_frontmatter` and `artefact_data_only` options.
//!
//! `build.rs` reads the proto and includes this file by `#[path]`; the crate compiles it only for
//! its tests, which feed it made-up value lists. It works on plain data, so it needs no
//! descriptor types.

use std::fmt::Write as _;

/// The prefix every `ArtefactKind` value name carries.
pub const PREFIX: &str = "ARTEFACT_KIND_";

/// The `ArtefactClass` number of an approvable kind.
pub const APPROVABLE: i32 = 1;

/// The `ArtefactClass` number of an evidence kind.
pub const EVIDENCE: i32 = 2;

/// One nonzero proto value with its options, as `build.rs` reads them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Value {
    /// The value's name, for example `ARTEFACT_KIND_PLAN`.
    pub name: String,
    /// Its `artefact_class` number, if the option is set.
    pub class: Option<i32>,
    /// Its `artefact_data` option, the full name of its data message, if set.
    pub data: Option<String>,
    /// Whether its `artefact_without_frontmatter` option is set and true.
    pub without_frontmatter: bool,
    /// Whether its `artefact_data_only` option is set and true: its document is its data
    /// message alone.
    pub data_only: bool,
}

/// One kind, as the generated enum holds it.
struct Kind {
    variant: String,
    serde: String,
    approvable: bool,
    data: Option<String>,
    without_frontmatter: bool,
    data_only: bool,
}

/// Whether `name` is a full proto message name: identifiers joined by single dots.
fn is_full_name(name: &str) -> bool {
    name.split('.').all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Reads one value: its name and its options.
fn kind(value: &Value) -> Result<Kind, String> {
    let name = value.name.as_str();
    let class = value.class;
    let rest = name
        .strip_prefix(PREFIX)
        .ok_or_else(|| format!("{name}: the name does not start with {PREFIX}"))?;
    let words: Vec<&str> = rest.split('_').collect();
    let well_formed = words.iter().all(|word| {
        word.starts_with(|c: char| c.is_ascii_uppercase())
            && word
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    });
    if !well_formed {
        return Err(format!(
            "{name}: the name after {PREFIX} is not upper-case words joined by single underscores"
        ));
    }
    let approvable = match class {
        Some(APPROVABLE) => true,
        Some(EVIDENCE) => false,
        Some(0) => return Err(format!("{name}: the artefact_class option is unspecified")),
        Some(other) => return Err(format!("{name}: the artefact_class {other} is unknown")),
        None => return Err(format!("{name}: the artefact_class option is missing")),
    };
    if value.data_only {
        if value.without_frontmatter {
            return Err(format!(
                "{name}: artefact_data_only and artefact_without_frontmatter are both set"
            ));
        }
        if value.data.is_none() {
            return Err(format!(
                "{name}: artefact_data_only is set without artefact_data"
            ));
        }
    }
    if let Some(data) = &value.data {
        if value.without_frontmatter {
            return Err(format!(
                "{name}: artefact_data and artefact_without_frontmatter are both set"
            ));
        }
        if !is_full_name(data) {
            return Err(format!(
                "{name}: the artefact_data `{data}` is not a full message name"
            ));
        }
    }
    let variant = words
        .iter()
        .map(|word| {
            let mut chars = word.chars();
            let first = chars.next().map(String::from).unwrap_or_default();
            first + &chars.as_str().to_ascii_lowercase()
        })
        .collect();
    Ok(Kind {
        variant,
        serde: rest.to_ascii_lowercase(),
        approvable,
        data: value.data.clone(),
        without_frontmatter: value.without_frontmatter,
        data_only: value.data_only,
    })
}

/// The Rust source of the domain `ArtefactKind`, from the nonzero values of the proto enum in
/// their order, each with its options.
///
/// The name after [`PREFIX`] in lower case is the serde name, and its CamelCase form the
/// variant: `ARTEFACT_KIND_FOO_BAR` gives `FooBar` and `foo_bar`. [`APPROVABLE`] marks an
/// approvable kind and [`EVIDENCE`] an evidence one. A value's `artefact_data` becomes its
/// `data_message`, `artefact_without_frontmatter` makes its `has_frontmatter` false, and
/// `artefact_data_only` makes its `is_data_only` true. A value without the prefix, without the
/// class option, with it unspecified or with an unknown number, with a data name that is not a
/// full message name, with both frontmatter options set, or with `artefact_data_only` set without
/// `artefact_data` or together with `artefact_without_frontmatter` is an error naming the
/// value.
pub fn generate(values: &[Value]) -> Result<String, String> {
    let kinds = values.iter().map(kind).collect::<Result<Vec<_>, _>>()?;
    if kinds.is_empty() {
        return Err("ArtefactKind has no value besides the unspecified one".to_owned());
    }

    // Writing to a String cannot fail, so every `writeln!` result is ignored.
    let mut out = String::new();
    out.push_str(
        "/// The closed kind of a document the pipeline writes for a work item, generated by\n\
         /// `build.rs` from `ArtefactKind` in `api/proto/mintswarm/runner/v1/artefact.proto`.\n\
         ///\n\
         /// Its serde name is the proto value's name after `ARTEFACT_KIND_`, in lower case.\n\
         #[derive(\n    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, \
         ::serde::Serialize, ::serde::Deserialize,\n)]\n\
         pub enum ArtefactKind {\n",
    );
    for kind in &kinds {
        let class = if kind.approvable {
            "approvable"
        } else {
            "evidence"
        };
        let _ = writeln!(out, "    /// `{}`: {class}.", kind.serde);
        let _ = writeln!(out, "    #[serde(rename = \"{}\")]", kind.serde);
        let _ = writeln!(out, "    {},", kind.variant);
    }
    out.push_str("}\n\nimpl ArtefactKind {\n");

    let _ = writeln!(
        out,
        "    /// Every kind, in the order of the proto values.\n    \
         pub const ALL: [Self; {}] = [",
        kinds.len()
    );
    for kind in &kinds {
        let _ = writeln!(out, "        Self::{},", kind.variant);
    }
    out.push_str("    ];\n\n");

    out.push_str(
        "    /// The serde name: the proto value's name after `ARTEFACT_KIND_`, in lower case.\n    \
         pub const fn as_str(self) -> &'static str {\n        match self {\n",
    );
    for kind in &kinds {
        let _ = writeln!(
            out,
            "            Self::{} => \"{}\",",
            kind.variant, kind.serde
        );
    }
    out.push_str("        }\n    }\n\n");

    let approvable: Vec<String> = kinds
        .iter()
        .filter(|kind| kind.approvable)
        .map(|kind| format!("Self::{}", kind.variant))
        .collect();
    let body = if approvable.is_empty() {
        "let _ = self;\n        false".to_owned()
    } else {
        format!("matches!(self, {})", approvable.join(" | "))
    };
    let _ = writeln!(
        out,
        "    /// Whether a person approves an artefact of this kind: its `artefact_class` is\n    \
         /// `ARTEFACT_CLASS_APPROVABLE`.\n    \
         pub const fn is_approvable(self) -> bool {{\n        {body}\n    }}\n"
    );
    out.push_str(
        "    /// Whether an artefact of this kind is evidence: its `artefact_class` is\n    \
         /// `ARTEFACT_CLASS_EVIDENCE`.\n    \
         pub const fn is_evidence(self) -> bool {\n        !self.is_approvable()\n    }\n\n",
    );

    out.push_str(
        "    /// The full proto name of the message whose fields are this kind's frontmatter data\n    \
         /// keys: its `artefact_data` option. `None` for a kind with the header keys only, and\n    \
         /// for a kind without frontmatter.\n    \
         pub const fn data_message(self) -> Option<&'static str> {\n        match self {\n",
    );
    for kind in &kinds {
        let data = kind
            .data
            .as_ref()
            .map_or_else(|| "None".to_owned(), |data| format!("Some(\"{data}\")"));
        let _ = writeln!(out, "            Self::{} => {data},", kind.variant);
    }
    out.push_str("        }\n    }\n\n");

    let without: Vec<String> = kinds
        .iter()
        .filter(|kind| kind.without_frontmatter)
        .map(|kind| format!("Self::{}", kind.variant))
        .collect();
    let body = if without.is_empty() {
        "let _ = self;\n        true".to_owned()
    } else {
        format!("!matches!(self, {})", without.join(" | "))
    };
    let _ = writeln!(
        out,
        "    /// Whether a document of this kind opens with frontmatter: its\n    \
         /// `artefact_without_frontmatter` option is not set.\n    \
         pub const fn has_frontmatter(self) -> bool {{\n        {body}\n    }}\n"
    );

    let data_only: Vec<String> = kinds
        .iter()
        .filter(|kind| kind.data_only)
        .map(|kind| format!("Self::{}", kind.variant))
        .collect();
    let body = if data_only.is_empty() {
        "let _ = self;\n        false".to_owned()
    } else {
        format!("matches!(self, {})", data_only.join(" | "))
    };
    let _ = writeln!(
        out,
        "    /// Whether a document of this kind is its data message alone, with no stage-result\n    \
         /// header: its `artefact_data_only` option is set. No stage returns such a kind.\n    \
         pub const fn is_data_only(self) -> bool {{\n        {body}\n    }}\n}}"
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{APPROVABLE, EVIDENCE, Value, generate};

    fn values(list: &[(&str, Option<i32>)]) -> Vec<Value> {
        list.iter()
            .map(|(name, class)| Value {
                name: (*name).to_owned(),
                class: *class,
                ..Value::default()
            })
            .collect()
    }

    /// An evidence value named `name` with the two frontmatter options.
    fn with_options(name: &str, data: Option<&str>, without_frontmatter: bool) -> Value {
        Value {
            name: name.to_owned(),
            class: Some(EVIDENCE),
            data: data.map(str::to_owned),
            without_frontmatter,
            data_only: false,
        }
    }

    /// An evidence value named `name` with the data-only option and the two frontmatter options.
    fn data_only(name: &str, data: Option<&str>, without_frontmatter: bool) -> Value {
        Value {
            data_only: true,
            ..with_options(name, data, without_frontmatter)
        }
    }

    #[test]
    fn a_value_without_the_option_fails() {
        let error = generate(&values(&[
            ("ARTEFACT_KIND_FOO", Some(APPROVABLE)),
            ("ARTEFACT_KIND_BAR", None),
        ]))
        .expect_err("a missing option fails");
        assert!(error.starts_with("ARTEFACT_KIND_BAR:"), "{error}");
    }

    #[test]
    fn a_value_with_the_option_unspecified_fails() {
        let error = generate(&values(&[("ARTEFACT_KIND_FOO", Some(0))]))
            .expect_err("an unspecified option fails");
        assert!(error.starts_with("ARTEFACT_KIND_FOO:"), "{error}");
    }

    #[test]
    fn an_unknown_class_fails() {
        let error = generate(&values(&[("ARTEFACT_KIND_FOO", Some(3))]))
            .expect_err("an unknown class fails");
        assert!(error.starts_with("ARTEFACT_KIND_FOO:"), "{error}");
    }

    #[test]
    fn a_name_without_the_prefix_fails() {
        let error = generate(&values(&[("KIND_FOO", Some(EVIDENCE))]))
            .expect_err("a name without the prefix fails");
        assert!(error.starts_with("KIND_FOO:"), "{error}");
    }

    #[test]
    fn a_malformed_name_fails() {
        for name in [
            "ARTEFACT_KIND_",
            "ARTEFACT_KIND_FOO__BAR",
            "ARTEFACT_KIND_foo",
        ] {
            let error =
                generate(&values(&[(name, Some(EVIDENCE))])).expect_err("a malformed name fails");
            assert!(error.starts_with(&format!("{name}:")), "{error}");
        }
    }

    #[test]
    fn no_values_fail() {
        assert!(generate(&[]).is_err());
    }

    #[test]
    fn words_give_the_variant_and_the_serde_name() {
        let source = generate(&values(&[("ARTEFACT_KIND_FOO_BAR", Some(EVIDENCE))]))
            .expect("a valid list generates");
        assert!(source.contains("    #[serde(rename = \"foo_bar\")]\n    FooBar,\n"));
        assert!(source.contains("Self::FooBar => \"foo_bar\","));
    }

    #[test]
    fn is_approvable_matches_the_options() {
        let source = generate(&values(&[
            ("ARTEFACT_KIND_ONE", Some(APPROVABLE)),
            ("ARTEFACT_KIND_TWO", Some(EVIDENCE)),
            ("ARTEFACT_KIND_THREE", Some(APPROVABLE)),
        ]))
        .expect("a valid list generates");
        assert!(source.contains("matches!(self, Self::One | Self::Three)"));
        assert!(source.contains("pub const ALL: [Self; 3] = [\n        Self::One,\n        Self::Two,\n        Self::Three,\n    ];"));
    }

    #[test]
    fn only_evidence_is_never_approvable() {
        let source = generate(&values(&[("ARTEFACT_KIND_ONE", Some(EVIDENCE))]))
            .expect("a valid list generates");
        assert!(source.contains("let _ = self;\n        false"));
    }

    #[test]
    fn data_message_follows_the_options() {
        let source = generate(&[
            with_options("ARTEFACT_KIND_ONE", Some("test.v1.OneData"), false),
            with_options("ARTEFACT_KIND_TWO", None, false),
        ])
        .expect("a valid list generates");
        assert!(source.contains("            Self::One => Some(\"test.v1.OneData\"),\n"));
        assert!(source.contains("            Self::Two => None,\n"));
    }

    #[test]
    fn has_frontmatter_follows_the_options() {
        let source = generate(&[
            with_options("ARTEFACT_KIND_ONE", None, false),
            with_options("ARTEFACT_KIND_TWO", None, true),
            with_options("ARTEFACT_KIND_THREE", None, true),
        ])
        .expect("a valid list generates");
        assert!(source.contains("!matches!(self, Self::Two | Self::Three)"));

        let all = generate(&[with_options("ARTEFACT_KIND_ONE", None, false)])
            .expect("a valid list generates");
        assert!(all.contains("let _ = self;\n        true"));
    }

    #[test]
    fn both_frontmatter_options_fail() {
        let error = generate(&[with_options(
            "ARTEFACT_KIND_ONE",
            Some("test.v1.OneData"),
            true,
        )])
        .expect_err("both options fail");
        assert!(error.starts_with("ARTEFACT_KIND_ONE:"), "{error}");
    }

    #[test]
    fn a_malformed_data_name_fails() {
        for data in [
            "",
            "test..OneData",
            "test.v1.",
            "1test.OneData",
            "test.v1.One-Data",
        ] {
            let error = generate(&[with_options("ARTEFACT_KIND_ONE", Some(data), false)])
                .expect_err("a malformed data name fails");
            assert!(error.starts_with("ARTEFACT_KIND_ONE:"), "{data}: {error}");
        }
    }

    #[test]
    fn data_only_without_data_fails() {
        let error = generate(&[data_only("ARTEFACT_KIND_ONE", None, false)])
            .expect_err("the data-only option without data fails");
        assert!(error.starts_with("ARTEFACT_KIND_ONE:"), "{error}");
        assert!(error.contains("without artefact_data"), "{error}");
    }

    #[test]
    fn data_only_without_frontmatter_fails() {
        for data in [Some("test.v1.OneData"), None] {
            let error = generate(&[data_only("ARTEFACT_KIND_ONE", data, true)])
                .expect_err("the data-only option without frontmatter fails");
            assert!(error.starts_with("ARTEFACT_KIND_ONE:"), "{error}");
            assert!(
                error.contains("artefact_data_only and artefact_without_frontmatter"),
                "{error}"
            );
        }
    }

    #[test]
    fn is_data_only_follows_the_option() {
        let source = generate(&[
            data_only("ARTEFACT_KIND_ONE", Some("test.v1.OneData"), false),
            with_options("ARTEFACT_KIND_TWO", Some("test.v1.TwoData"), false),
            data_only("ARTEFACT_KIND_THREE", Some("test.v1.ThreeData"), false),
        ])
        .expect("a valid list generates");
        assert!(source.contains(
            "pub const fn is_data_only(self) -> bool {\n        matches!(self, Self::One | Self::Three)\n    }"
        ));

        let none = generate(&[with_options("ARTEFACT_KIND_ONE", None, false)])
            .expect("a valid list generates");
        assert!(none.contains(
            "pub const fn is_data_only(self) -> bool {\n        let _ = self;\n        false\n    }"
        ));
    }
}
