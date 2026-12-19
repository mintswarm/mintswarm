//! What names a folder to keep it out: ignore files, exclusion lists and exclusion patterns.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use super::{before, fixed};

/// The names of the keys whose values list what to leave out.
const KEYS: &str = "(?:extend-)?excludes?|ignores?|ignorePatterns|ignorePaths|paths-ignore";

/// An exclusion key of a file that is not YAML, up to its value.
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    fixed(&format!(
        r#"(?m)(?:^|[^\w./@*-])(?:{KEYS}|globalIgnores)["']?[ \t]*[=:(][ \t]*"#
    ))
});

/// An exclusion key of YAML, up to its value. It opens its line, also behind the dash of a list
/// item, or stands in a flow mapping, behind the `{` or `,` of the group `flow`; elsewhere the
/// same word is part of a value, such as a command.
static YAML_KEY: LazyLock<Regex> = LazyLock::new(|| {
    fixed(&format!(
        r#"(?m)(?:^[ \t]*(?:-[ \t]+)*|(?P<flow>[{{,])[ \t]*)["']?(?:{KEYS})["']?[ \t]*:[ \t]*"#
    ))
});

/// What stands right before a pattern that leaves its matches out.
static BEFORE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r#"(?x)
        (?: (?:^|[\s"',\[:]) !
          | :\^
          | :\(exclude\)
          | (?:^|[\s"']) --(?:exclude|exclude-dir|ignore|ignore-pattern) (?:=|[\ \t]+|["'],[\ \t]*) ["']?
          | (?:^|\s) (?:-not|\\?!) [\ \t]+ -i?path [\ \t]+ ["']?
        ) (?:\./|/)? $"#,
    )
});

/// The line up to the `!` of a path that JavaScript imports: there it turns a bundler's loaders
/// off.
static BEFORE_IMPORTED: LazyLock<Regex> =
    LazyLock::new(|| fixed(r#"\b(?:from|import|require)[ \t]*\(?[ \t]*["']!$"#));

/// Whether the file called `name` only lists what a tool leaves out.
pub(super) fn ignore_file(name: &str) -> bool {
    (name.starts_with('.') && name.ends_with("ignore")) || name.ends_with(".dockerignore")
}

/// Whether the line up to a path, `before`, makes it a pattern of what to leave out in the file
/// called `name`. In a notebook a `!` runs a command instead.
pub(super) fn pattern(name: &str, before: &str) -> bool {
    let used =
        (name.ends_with(".ipynb") && before.ends_with('!')) || BEFORE_IMPORTED.is_match(before);
    !used && BEFORE_PATTERN.is_match(before)
}

/// The bytes of `text`, the contents of the file called `name`, that hold the values of
/// exclusion keys; none in a file that is not configuration.
pub(super) fn lists(name: &str, text: &str) -> Vec<Range<usize>> {
    let extension = name.rsplit('.').next().unwrap_or(name);
    let yaml = matches!(extension, "yaml" | "yml");
    if !yaml && !matches!(extension, "toml" | "json" | "jsonc") && !name.contains(".config.") {
        return Vec::new();
    }
    let keys: &Regex = if yaml { &YAML_KEY } else { &KEY };
    keys.captures_iter(text)
        .filter_map(|key| {
            let start = key.get(0)?.end();
            let rest = &text[start..];
            let line = rest.find('\n').unwrap_or(rest.len());
            let length = match rest.chars().next() {
                Some('[') => list_length(rest)?,
                // A string in package.json may be the command of a script with such a name.
                Some('"') if name == "package.json" => return None,
                Some(quote @ ('"' | '\'')) => rest[1..line].find(quote)? + 2,
                _ if !yaml => return None,
                _ if rest[..line].trim().is_empty() || rest.starts_with('#') => {
                    // A key that opens a list item stands after the item's dash.
                    let key_line = before(text, start);
                    let key = key_line.trim_start_matches([' ', '\t', '-']);
                    line + items_length(&rest[line..], key_line.len() - key.len())
                }
                _ => {
                    let flow = key.name("flow").is_some();
                    let ends = |c: char| {
                        c.is_whitespace()
                            || matches!(c, ';' | '&')
                            || (flow && matches!(c, ',' | '}' | ']'))
                    };
                    rest.find(ends).unwrap_or(rest.len())
                }
            };
            Some(start..start + length)
        })
        .collect()
}

/// The length of the bracketed list `text` starts with; `None` when it does not close, or holds
/// a call, whose argument may be a path that is read.
fn list_length(text: &str) -> Option<usize> {
    let mut depth = 0;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '(' if text[..at].ends_with(char::is_alphanumeric) => return None,
            '"' | '\'' => at += string_length(&text[at..]).unwrap_or(1) - 1,
            _ => {}
        }
        at += c.len_utf8();
        if depth == 0 {
            return Some(at);
        }
    }
    None
}

/// The length of the string `text` starts with, its quotes included, when it closes on its line.
pub(super) fn string_length(text: &str) -> Option<usize> {
    let quote = text.chars().next()?;
    let inner = &text[1..];
    let end = inner.find([quote, '\n'])?;
    inner[end..].starts_with(quote).then_some(end + 2)
}

/// The length of the YAML list items and comments at the start of `text`, the lines below a key
/// that stands at `column`.
fn items_length(text: &str, column: usize) -> usize {
    text.split_inclusive('\n')
        .take_while(|line| {
            let item = line.trim();
            item.is_empty()
                || item.starts_with('#')
                || (item.starts_with('-') && line.len() - line.trim_start().len() >= column)
        })
        .map(str::len)
        .sum()
}
