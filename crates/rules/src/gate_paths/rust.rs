//! The Rust include sites: a small lexer that skips line and nested block comments, reads
//! strings, byte strings and raw strings as tokens and tells char literals from lifetimes, and
//! the literal `include_str!` and `include_bytes!` arguments read from its tokens.

/// One token.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    /// An identifier or a keyword.
    Ident(String),
    /// A string literal's value.
    Str(String),
    /// A punctuation character.
    Punct(char),
    /// Anything else: a number, a char literal or a lifetime.
    Other,
}

/// Each literal `include_str!` or `include_bytes!` argument in `text`, with its line.
pub(super) fn scan(text: &str) -> Vec<(usize, String)> {
    let tokens = lex(text);
    let mut out = Vec::new();
    for (index, (tok, line)) in tokens.iter().enumerate() {
        let Tok::Ident(name) = tok else {
            continue;
        };
        if name != "include_str" && name != "include_bytes" {
            continue;
        }
        let at = |offset: usize| tokens.get(index + offset).map(|(tok, _)| tok);
        let (Some(Tok::Punct('!')), Some(Tok::Punct('(')), Some(Tok::Str(path))) =
            (at(1), at(2), at(3))
        else {
            continue;
        };
        let close = match at(4) {
            Some(Tok::Punct(',')) => at(5),
            other => other,
        };
        if close == Some(&Tok::Punct(')')) {
            out.push((*line, path.clone()));
        }
    }
    out
}

/// The tokens of `text`, each with its line from 1.
fn lex(text: &str) -> Vec<(Tok, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let lines = |from: usize, to: usize| chars[from..to].iter().filter(|c| **c == '\n').count();
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let start = i;
        let start_line = line;
        let tok = if c.is_whitespace() {
            i += 1;
            None
        } else if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            None
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            None
        } else if let Some(value) = raw(&chars, &mut i) {
            Some(Tok::Str(value))
        } else if c == '"' || (matches!(c, 'b' | 'c') && next == Some('"')) {
            if c != '"' {
                i += 1;
            }
            Some(Tok::Str(quoted(&chars, &mut i)))
        } else if c == '\'' || (c == 'b' && next == Some('\'')) {
            if c == 'b' {
                i += 1;
            }
            char_or_lifetime(&chars, &mut i);
            Some(Tok::Other)
        } else if c.is_alphabetic() || c == '_' {
            if c == 'r' && next == Some('#') {
                i += 2;
            }
            let from = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            Some(Tok::Ident(chars[from..i].iter().collect()))
        } else if c.is_ascii_digit() {
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            Some(Tok::Other)
        } else {
            i += 1;
            Some(Tok::Punct(c))
        };
        line += lines(start, i);
        if let Some(tok) = tok {
            tokens.push((tok, start_line));
        }
    }
    tokens
}

/// The raw string `r"…"`, `r#"…"#`, `br…` or `cr…` at `chars[*i]`, read to its end; `None`, with
/// `*i` unchanged, when none starts there.
fn raw(chars: &[char], i: &mut usize) -> Option<String> {
    let mut at = *i;
    if matches!(chars.get(at), Some('b' | 'c')) {
        at += 1;
    }
    if chars.get(at) != Some(&'r') {
        return None;
    }
    at += 1;
    let mut hashes = 0;
    while chars.get(at) == Some(&'#') {
        hashes += 1;
        at += 1;
    }
    if chars.get(at) != Some(&'"') {
        return None;
    }
    at += 1;
    let from = at;
    while at < chars.len() {
        if chars[at] == '"'
            && chars[at + 1..]
                .iter()
                .take(hashes)
                .filter(|c| **c == '#')
                .count()
                == hashes
        {
            let value = chars[from..at].iter().collect();
            *i = at + 1 + hashes;
            return Some(value);
        }
        at += 1;
    }
    *i = chars.len();
    Some(chars[from..].iter().collect())
}

/// The string `"…"` at `chars[*i]` with its escapes taken, read to its end.
fn quoted(chars: &[char], i: &mut usize) -> String {
    *i += 1;
    let mut value = String::new();
    while *i < chars.len() {
        let c = chars[*i];
        *i += 1;
        match c {
            '"' => break,
            '\\' => {
                let Some(&next) = chars.get(*i) else {
                    break;
                };
                *i += 1;
                match next {
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    'r' => value.push('\r'),
                    '0' => value.push('\0'),
                    '\n' => {
                        while chars.get(*i).is_some_and(|c| c.is_whitespace()) {
                            *i += 1;
                        }
                    }
                    other => value.push(other),
                }
            }
            other => value.push(other),
        }
    }
    value
}

/// Skips the char literal or the lifetime at the `'` at `chars[*i]`.
fn char_or_lifetime(chars: &[char], i: &mut usize) {
    *i += 1;
    match chars.get(*i) {
        Some('\\') => {
            *i += 2;
            while *i < chars.len() && chars[*i] != '\'' && chars[*i] != '\n' {
                *i += 1;
            }
            *i += 1;
        }
        Some(_) if chars.get(*i + 1) == Some(&'\'') => *i += 2,
        _ => {
            while *i < chars.len() && (chars[*i].is_alphanumeric() || chars[*i] == '_') {
                *i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_literals_and_lifetimes() {
        let tokens: Vec<Tok> = lex(r#"fn f<'a>(x: &'a str) -> char { '"' } "s""#)
            .into_iter()
            .map(|(tok, _)| tok)
            .collect();
        assert_eq!(tokens.last(), Some(&Tok::Str("s".to_owned())));
        assert!(!tokens.contains(&Tok::Str(String::new())));
    }
}
