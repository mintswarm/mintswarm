//! The names the tenet format uses: slugs, identifiers, namespaces, pack names and tenet ids.
//!
//! Each name is a [`Grammar`] of literal separators and words, and that one definition gives
//! both the `pattern` a schema states and the matcher deserialisation runs, so the two can't
//! disagree. A name type refuses, when deserialised, any string its grammar doesn't match.

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

/// The characters a word may use at one position.
#[derive(Debug, Clone, Copy)]
pub struct Chars {
    lower: bool,
    digit: bool,
    extra: &'static str,
}

impl Chars {
    /// Lower-case ASCII letters only.
    pub const LOWER: Chars = Chars {
        lower: true,
        digit: false,
        extra: "",
    };

    /// Lower-case ASCII letters and digits, plus `extra`.
    pub const fn alnum(extra: &'static str) -> Chars {
        Chars {
            lower: true,
            digit: true,
            extra,
        }
    }

    fn contains(self, c: char) -> bool {
        (self.lower && c.is_ascii_lowercase())
            || (self.digit && c.is_ascii_digit())
            || self.extra.contains(c)
    }

    /// The character class, with `-` last so it stays literal.
    fn class(self) -> String {
        let mut class = String::from("[");
        if self.lower {
            class.push_str("a-z");
        }
        if self.digit {
            class.push_str("0-9");
        }
        class.extend(self.extra.chars().filter(|&c| c != '-'));
        if self.extra.contains('-') {
            class.push('-');
        }
        class.push(']');
        class
    }
}

/// One part of a [`Grammar`].
#[derive(Debug, Clone, Copy)]
pub enum Part {
    /// Exactly this text.
    Literal(&'static str),
    /// One character from `first`, then any number from `rest`.
    Word {
        /// The first character.
        first: Chars,
        /// The characters after it.
        rest: Chars,
    },
}

/// A name's grammar: its parts in order, matching the whole string.
#[derive(Debug, Clone, Copy)]
pub struct Grammar(pub &'static [Part]);

impl Grammar {
    /// The regular expression for a schema's `pattern`, anchored at both ends.
    pub fn pattern(&self) -> String {
        let mut pattern = String::from("^");
        for part in self.0 {
            match part {
                Part::Literal(text) => {
                    for c in text.chars() {
                        if ".+*?()[]{}|^$\\".contains(c) {
                            pattern.push('\\');
                        }
                        pattern.push(c);
                    }
                }
                Part::Word { first, rest } => {
                    pattern.push_str(&first.class());
                    pattern.push_str(&rest.class());
                    pattern.push('*');
                }
            }
        }
        pattern.push('$');
        pattern
    }

    /// Whether `text` matches the whole grammar. A word takes as many characters as it can,
    /// which is exact here: no word's characters include the literal that follows it.
    pub fn matches(&self, text: &str) -> bool {
        let mut rest = text;
        for part in self.0 {
            match part {
                Part::Literal(literal) => match rest.strip_prefix(literal) {
                    Some(after) => rest = after,
                    None => return false,
                },
                Part::Word { first, rest: tail } => {
                    let mut chars = rest.char_indices();
                    match chars.next() {
                        Some((_, c)) if first.contains(c) => {}
                        _ => return false,
                    }
                    let end = chars
                        .find(|&(_, c)| !tail.contains(c))
                        .map_or(rest.len(), |(i, _)| i);
                    rest = &rest[end..];
                }
            }
        }
        rest.is_empty()
    }
}

const SLUG_WORD: Part = Part::Word {
    first: Chars::LOWER,
    rest: Chars::alnum("-"),
};
const ORG_WORD: Part = Part::Word {
    first: Chars::alnum(""),
    rest: Chars::alnum("-"),
};
const REPO_WORD: Part = Part::Word {
    first: Chars::alnum(""),
    rest: Chars::alnum("._-"),
};

/// `[a-z][a-z0-9-]*`: a pack, tenet, tool, gate or choice name.
pub const SLUG: Grammar = Grammar(&[SLUG_WORD]);
/// `[a-z][a-z0-9_]*`: a parameter or target-system dimension name.
pub const IDENT: Grammar = Grammar(&[Part::Word {
    first: Chars::LOWER,
    rest: Chars::alnum("_"),
}]);
/// `[a-z0-9][a-z0-9._+-]*`: a target-system value, such as `ts` or `c++`.
pub const SYSTEM_VALUE: Grammar = Grammar(&[Part::Word {
    first: Chars::alnum(""),
    rest: Chars::alnum("._+#-"),
}]);
/// `[a-z0-9][a-z0-9._-]*`: a domain, such as `payments`.
pub const DOMAIN: Grammar = Grammar(&[Part::Word {
    first: Chars::alnum(""),
    rest: Chars::alnum("._-"),
}]);
/// `@<org>/<repo>`: the namespace of every id a repository exports.
pub const NAMESPACE: Grammar =
    Grammar(&[Part::Literal("@"), ORG_WORD, Part::Literal("/"), REPO_WORD]);
/// `@<org>/<repo>:<pack>`: a pack's name.
pub const PACK_NAME: Grammar = Grammar(&[
    Part::Literal("@"),
    ORG_WORD,
    Part::Literal("/"),
    REPO_WORD,
    Part::Literal(":"),
    SLUG_WORD,
]);
/// `@<org>/<repo>:<pack>/<slug>`: a tenet's canonical id.
pub const TENET_ID: Grammar = Grammar(&[
    Part::Literal("@"),
    ORG_WORD,
    Part::Literal("/"),
    REPO_WORD,
    Part::Literal(":"),
    SLUG_WORD,
    Part::Literal("/"),
    SLUG_WORD,
]);

/// A string a name's grammar refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameError {
    /// The name type, such as `slug`.
    pub kind: &'static str,
    /// The refused string.
    pub value: String,
    /// The grammar's pattern.
    pub pattern: String,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a {}: it must match {}",
            self.value, self.kind, self.pattern
        )
    }
}

impl std::error::Error for NameError {}

macro_rules! name_type {
    ($(#[doc = $doc:literal])* $name:ident, $kind:literal, $grammar:expr) => {
        $(#[doc = $doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// The name as written.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = NameError;

            fn try_from(value: String) -> Result<Self, NameError> {
                if $grammar.matches(&value) {
                    Ok($name(value))
                } else {
                    Err(NameError {
                        kind: $kind,
                        value,
                        pattern: $grammar.pattern(),
                    })
                }
            }
        }

        impl TryFrom<&str> for $name {
            type Error = NameError;

            fn try_from(value: &str) -> Result<Self, NameError> {
                $name::try_from(value.to_owned())
            }
        }

        impl From<$name> for String {
            fn from(name: $name) -> String {
                name.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl JsonSchema for $name {
            fn schema_name() -> Cow<'static, str> {
                stringify!($name).into()
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                json_schema!({
                    "type": "string",
                    "pattern": $grammar.pattern(),
                    "description": concat!($($doc),*).trim(),
                })
            }
        }
    };
}

name_type!(
    /// A pack, tenet, tool, gate or choice name: lower-case letters, digits and `-`, starting with a letter.
    Slug, "slug", SLUG
);
name_type!(
    /// A parameter or target-system dimension name: lower-case letters, digits and `_`, starting with a letter.
    Ident, "identifier", IDENT
);
name_type!(
    /// A target-system value, such as `typescript`, `backend` or `react`.
    SystemValue, "target-system value", SYSTEM_VALUE
);
name_type!(
    /// A domain, such as `payments` or `automotive`.
    Domain, "domain", DOMAIN
);
name_type!(
    /// `@<org>/<repo>`, the part of every id a repository exports before the pack name.
    Namespace, "namespace", NAMESPACE
);
name_type!(
    /// `@<org>/<repo>:<pack>`, a pack's name.
    PackName, "pack name", PACK_NAME
);
name_type!(
    /// `@<org>/<repo>:<pack>/<slug>`, a tenet's canonical id.
    TenetId, "tenet id", TENET_ID
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_read_as_written() {
        assert_eq!(SLUG.pattern(), "^[a-z][a-z0-9-]*$");
        assert_eq!(IDENT.pattern(), "^[a-z][a-z0-9_]*$");
        assert_eq!(SYSTEM_VALUE.pattern(), "^[a-z0-9][a-z0-9._+#-]*$");
        assert_eq!(
            TENET_ID.pattern(),
            "^@[a-z0-9][a-z0-9-]*/[a-z0-9][a-z0-9._-]*:[a-z][a-z0-9-]*/[a-z][a-z0-9-]*$"
        );
    }

    #[test]
    fn matchers_accept_and_refuse() {
        assert!(SLUG.matches("no-unwrap-outside-tests"));
        assert!(!SLUG.matches("1st") && !SLUG.matches("") && !SLUG.matches("No"));
        assert!(IDENT.matches("max_width") && !IDENT.matches("max-width"));
        assert!(SYSTEM_VALUE.matches("c++") && SYSTEM_VALUE.matches("c#"));
        assert!(NAMESPACE.matches("@mintswarm/tenets") && !NAMESPACE.matches("@mintswarm"));
        assert!(PACK_NAME.matches("@acme-co/my.packs_2:misra-c"));
        assert!(
            !PACK_NAME.matches("@mintswarm/tenets") && !PACK_NAME.matches("mintswarm/tenets:rust")
        );
        assert!(TENET_ID.matches("@mintswarm/tenets:rust/no-unwrap-outside-tests"));
        assert!(
            !TENET_ID.matches("@mintswarm/tenets:rust")
                && !TENET_ID.matches("@mintswarm/tenets:rust/x/y")
        );
    }

    #[test]
    fn names_deserialise_only_when_they_match() {
        let ok: Slug = serde_json::from_value("rust".into()).expect("a slug");
        assert_eq!(ok.as_str(), "rust");
        assert!(serde_json::from_value::<Slug>("Rust".into()).is_err());
        assert!(serde_json::from_value::<TenetId>("@x/y:z".into()).is_err());
    }
}
