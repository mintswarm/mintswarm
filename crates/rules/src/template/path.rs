//! Value paths: Jinja's dot, `[n]` and quoted-key forms, parsed and resolved on raw data.

use std::collections::BTreeMap;
use std::fmt;

use super::fault::PathFault;

/// One step of a value path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// A dictionary key, from `.identifier` or a quoted key.
    Key(String),
    /// An array index, from `[n]`.
    Index(usize),
}

/// A parsed value path: a head followed by dot, `[n]` or quoted-key steps, as a binding's
/// `path:` writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValuePath {
    text: String,
    steps: Vec<Step>,
}

impl ValuePath {
    /// Parses `text`. The head is an identifier, `[n]`, `["key"]` or `['key']`; each step is
    /// `.identifier`, `[n]` or a quoted key. Inside a quoted key, `\` may only stand before the
    /// enclosing quote or before `\`. Anything else is a [`PathFault`] at the byte offset where
    /// parsing stops.
    pub fn parse(text: &str) -> Result<ValuePath, PathFault> {
        let mut parser = Parser { text, at: 0 };
        let mut steps = vec![parser.head()?];
        while parser.at < text.len() {
            steps.push(parser.step()?);
        }
        Ok(ValuePath {
            text: text.to_owned(),
            steps,
        })
    }

    /// Resolves the path on `data`. A missing key, an index past the end, or a step into a
    /// scalar or null is `None`; a null at the path's end is present.
    pub(crate) fn resolve<'a>(&self, data: &'a serde_json::Value) -> Option<&'a serde_json::Value> {
        walk(&self.steps, data)
    }

    /// Resolves the path against named `roots`: its head step names a root, and the rest
    /// resolve on that root as [`ValuePath::resolve`] does. A head that is an index, or names no
    /// root, is `None`.
    pub(crate) fn resolve_in<'a>(
        &self,
        roots: &BTreeMap<&str, &'a serde_json::Value>,
    ) -> Option<&'a serde_json::Value> {
        let (Step::Key(head), rest) = self.steps.split_first()? else {
            return None;
        };
        walk(rest, roots.get(head.as_str())?)
    }
}

/// Follows `steps` from `data`, as [`ValuePath::resolve`] describes.
fn walk<'a>(steps: &[Step], data: &'a serde_json::Value) -> Option<&'a serde_json::Value> {
    steps.iter().try_fold(data, |at, step| match (step, at) {
        (Step::Key(key), serde_json::Value::Object(map)) => map.get(key),
        (Step::Index(i), serde_json::Value::Array(items)) => items.get(*i),
        _ => None,
    })
}

impl fmt::Display for ValuePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

struct Parser<'a> {
    text: &'a str,
    at: usize,
}

impl Parser<'_> {
    fn fault(&self) -> PathFault {
        PathFault { offset: self.at }
    }

    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn head(&mut self) -> Result<Step, PathFault> {
        match self.peek() {
            Some('[') => self.bracket(),
            _ => self.ident(),
        }
    }

    fn step(&mut self) -> Result<Step, PathFault> {
        match self.peek() {
            Some('.') => {
                self.at += 1;
                self.ident()
            }
            Some('[') => self.bracket(),
            _ => Err(self.fault()),
        }
    }

    fn ident(&mut self) -> Result<Step, PathFault> {
        let start = self.at;
        match self.peek() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => self.at += 1,
            _ => return Err(self.fault()),
        }
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' {
                self.at += 1;
            } else {
                break;
            }
        }
        Ok(Step::Key(self.text[start..self.at].to_owned()))
    }

    fn bracket(&mut self) -> Result<Step, PathFault> {
        self.at += 1;
        let step = match self.peek() {
            Some(quote @ ('"' | '\'')) => {
                self.at += 1;
                self.key(quote)?
            }
            Some(c) if c.is_ascii_digit() => self.index()?,
            _ => return Err(self.fault()),
        };
        if self.peek() == Some(']') {
            self.at += 1;
            Ok(step)
        } else {
            Err(self.fault())
        }
    }

    fn index(&mut self) -> Result<Step, PathFault> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        self.text[start..self.at]
            .parse()
            .map(Step::Index)
            .map_err(|_| PathFault { offset: start })
    }

    fn key(&mut self, quote: char) -> Result<Step, PathFault> {
        let mut key = String::new();
        loop {
            match self.peek() {
                None => return Err(self.fault()),
                Some(c) if c == quote => {
                    self.at += 1;
                    return Ok(Step::Key(key));
                }
                Some('\\') => match self.text[self.at + 1..].chars().next() {
                    Some(c) if c == quote || c == '\\' => {
                        key.push(c);
                        self.at += 2;
                    }
                    _ => return Err(self.fault()),
                },
                Some(c) => {
                    key.push(c);
                    self.at += c.len_utf8();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(text: &str) -> Vec<Step> {
        ValuePath::parse(text).expect("the path parses").steps
    }

    #[test]
    fn forms_parse_into_steps() {
        assert_eq!(
            steps(r#"a.b[0]["c"]['d']"#),
            vec![
                Step::Key("a".into()),
                Step::Key("b".into()),
                Step::Index(0),
                Step::Key("c".into()),
                Step::Key("d".into()),
            ]
        );
        assert_eq!(steps(r#"["a\"\\b"]"#), vec![Step::Key(r#"a"\b"#.into())]);
        assert_eq!(steps("[3]"), vec![Step::Index(3)]);
    }
}
