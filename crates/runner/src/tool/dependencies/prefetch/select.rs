//! Which files of a package are copied, and whether the copied build or install code may run a
//! file that was not copied.
//!
//! A crate's build script and proc-macro sources are found from its `Cargo.toml`, parsed with
//! `toml`; an npm package's install scripts from its `package.json`. The partial-code checks are
//! hand-written scanners that keep the semantics of the regular expressions of `prefetch.py`:
//! `\s` is Python's `str.isspace()` set and a word character for `\b` is Python's `isalnum()` or
//! `_`. Fail safe: a check that cannot tell says `partial`.
//!
//! The include macros are matched as the identifier `include` followed by an empty, `_str` or
//! `_bytes` remainder and then `!`, and an attribute as the separate tokens `#`, an optional `!`
//! and `[`, so this file never spells them whole.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{COPY_CAP, Copied, Ecosystem, PackageError};
use crate::tool::dependencies::archive::{Archive, ArchiveError};

/// The npm install scripts, in the order they run.
const INSTALL_SCRIPTS: [&str; 3] = ["preinstall", "install", "postinstall"];
/// The suffixes a JS module path may resolve with.
const JS_EXTENSIONS: [&str; 8] = [
    "",
    ".js",
    ".cjs",
    ".mjs",
    ".json",
    "/index.js",
    "/index.cjs",
    "/index.json",
];
/// The words that load code indirectly in JS.
const JS_INDIRECT: [&str; 6] = [
    "eval",
    "Function",
    "createRequire",
    "_load",
    "child_process",
    "vm",
];
/// The most units a JS string literal may hold.
const JS_STRING_UNITS: usize = 512;

/// The files to copy of a package and what was found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Selection {
    /// The archive paths to copy, in first-seen order without duplicates.
    pub(super) selected: Vec<String>,
    /// The build or install code found.
    pub(super) found: Vec<String>,
    /// Whether the manifest could not be read far enough to tell.
    pub(super) undetermined: bool,
    /// The crate's root files: its build script and its proc-macro root.
    pub(super) roots: HashSet<String>,
}

/// `paths` without duplicates, in first-seen order.
fn unique(paths: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// A manifest path as an archive path: `./` prefixes dropped; `""` when it is not a plain
/// relative path.
pub(super) fn tidy(path: &str) -> String {
    let mut path = path;
    while let Some(rest) = path.strip_prefix("./") {
        path = rest;
    }
    let plain = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."));
    if plain {
        path.to_owned()
    } else {
        String::new()
    }
}

/// [`tidy`] of a TOML value: `""` for anything but a string.
fn tidy_toml(value: Option<&toml::Value>) -> String {
    value
        .and_then(toml::Value::as_str)
        .map(tidy)
        .unwrap_or_default()
}

/// `(proc-macro, undetermined)` for a `[lib]` table: `proc-macro` or `proc_macro` true, or a
/// `crate-type` or `crate_type` list with `proc-macro`.
fn is_proc_macro(lib: Option<&toml::Value>) -> (bool, bool) {
    let Some(lib) = lib else {
        return (false, false);
    };
    let Some(lib) = lib.as_table() else {
        return (false, true);
    };
    let (mut flag, mut undetermined) = (false, false);
    for key in ["proc-macro", "proc_macro"] {
        match lib.get(key) {
            None | Some(toml::Value::Boolean(false)) => {}
            Some(toml::Value::Boolean(true)) => flag = true,
            Some(_) => undetermined = true,
        }
    }
    for key in ["crate-type", "crate_type"] {
        match lib.get(key) {
            None => {}
            Some(toml::Value::Array(kinds)) if kinds.iter().all(toml::Value::is_str) => {
                flag = flag || kinds.iter().any(|kind| kind.as_str() == Some("proc-macro"));
            }
            Some(_) => undetermined = true,
        }
    }
    (flag, undetermined)
}

/// The manifest at `path` when it is at most [`COPY_CAP`] bytes and UTF-8 text, else `None`.
fn manifest_text<'a>(archive: &'a Archive, path: &str) -> Result<Option<&'a str>, ArchiveError> {
    if archive.size(path).is_none_or(|size| size > COPY_CAP) {
        return Ok(None);
    }
    Ok(std::str::from_utf8(archive.read(path)?).ok())
}

/// The selection of a crate.
pub(super) fn crate_selection(archive: &Archive) -> Result<Selection, PackageError> {
    if !archive.has("Cargo.toml")? {
        return Err(PackageError::failed("the archive has no Cargo.toml"));
    }
    let mut selected = vec!["Cargo.toml".to_owned()];
    let mut found = Vec::new();
    let mut undetermined = false;
    let manifest = manifest_text(archive, "Cargo.toml")?
        .and_then(|text| toml::from_str::<toml::Table>(text).ok());
    let manifest = manifest.unwrap_or_else(|| {
        undetermined = true;
        toml::Table::new()
    });
    let package = manifest.get("package").and_then(toml::Value::as_table);
    let script = match package.and_then(|package| package.get("build")) {
        Some(toml::Value::Boolean(false)) => String::new(),
        None | Some(toml::Value::Boolean(true)) => {
            if archive.has("build.rs")? {
                "build.rs".to_owned()
            } else {
                String::new()
            }
        }
        other => {
            let script = tidy_toml(other);
            if !script.is_empty() && archive.has(&script)? {
                script
            } else {
                undetermined = true;
                String::new()
            }
        }
    };
    let mut roots = HashSet::new();
    if !script.is_empty() {
        roots.insert(script.clone());
        found.push(if script == "build.rs" {
            "build.rs".to_owned()
        } else {
            format!("build={script}")
        });
        selected.push(script);
        selected.extend(archive.rust_under("build")?.into_iter().map(str::to_owned));
    }
    let lib = manifest.get("lib");
    let (proc_macro, unknown) = is_proc_macro(lib);
    undetermined = undetermined || unknown;
    if proc_macro {
        found.push("proc-macro".to_owned());
        let root = match lib
            .and_then(toml::Value::as_table)
            .and_then(|lib| lib.get("path"))
        {
            Some(path) => tidy_toml(Some(path)),
            None => "src/lib.rs".to_owned(),
        };
        if !root.is_empty() && archive.has(&root)? {
            let dir = root.rsplit_once('/').map_or("", |(dir, _)| dir);
            let under = archive.rust_under(dir)?;
            roots.insert(root.clone());
            selected.push(root);
            selected.extend(under.into_iter().map(str::to_owned));
        } else {
            undetermined = true;
        }
    }
    Ok(Selection {
        selected: unique(selected),
        found,
        undetermined,
        roots,
    })
}

/// The selection of an npm package; its roots are always empty.
pub(super) fn npm_selection(archive: &Archive) -> Result<Selection, PackageError> {
    if !archive.has("package.json")? {
        return Err(PackageError::failed("the archive has no package.json"));
    }
    let mut selected = vec!["package.json".to_owned()];
    let mut found = Vec::new();
    let mut undetermined = false;
    let manifest = manifest_text(archive, "package.json")?
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let manifest = match manifest {
        Some(Value::Object(map)) => map,
        _ => {
            undetermined = true;
            serde_json::Map::new()
        }
    };
    let empty = serde_json::Map::new();
    let scripts = match manifest.get("scripts") {
        None => &empty,
        Some(Value::Object(scripts)) => scripts,
        Some(_) => {
            undetermined = true;
            &empty
        }
    };
    for hook in INSTALL_SCRIPTS {
        let script = match scripts.get(hook) {
            None | Some(Value::Null) => continue,
            Some(script) => script,
        };
        found.push(hook.to_owned());
        let mut named = Vec::new();
        for token in script.as_str().unwrap_or_default().split(script_separator) {
            let path = tidy(token);
            if !path.is_empty() && archive.has(&path)? {
                named.push(path);
            }
        }
        if named.is_empty() {
            undetermined = true;
        }
        selected.extend(named);
    }
    if archive.has("binding.gyp")? {
        found.push("binding.gyp".to_owned());
        selected.push("binding.gyp".to_owned());
    }
    Ok(Selection {
        selected: unique(selected),
        found,
        undetermined,
        roots: HashSet::new(),
    })
}

/// Whether `c` separates the tokens of an install script: `[\s;&|()<>'"`=]`.
fn script_separator(c: char) -> bool {
    py_space(c) || ";&|()<>'\"`=".contains(c)
}

/// The `build_time` of a package: `undetermined` wins; otherwise `partial` when something was
/// found and [`partial`] holds; otherwise the found list, or `none` when it is empty.
pub(super) fn build_time(
    ecosystem: Ecosystem,
    archive: &Archive,
    copied: &[Copied],
    selection: &Selection,
) -> Result<Value, PackageError> {
    if selection.undetermined {
        return Ok(Value::from("undetermined"));
    }
    if !selection.found.is_empty() && partial(ecosystem, archive, copied, &selection.roots)? {
        return Ok(Value::from("partial"));
    }
    if selection.found.is_empty() {
        Ok(Value::from("none"))
    } else {
        Ok(Value::from(selection.found.clone()))
    }
}

/// Whether the copied build or install code references files that were not copied.
fn partial(
    ecosystem: Ecosystem,
    archive: &Archive,
    copied: &[Copied],
    roots: &HashSet<String>,
) -> Result<bool, ArchiveError> {
    let paths: HashSet<&str> = copied.iter().map(|(path, _)| path.as_str()).collect();
    for (path, data) in copied {
        let text = String::from_utf8_lossy(data);
        match ecosystem {
            Ecosystem::Cargo => {
                if path.ends_with(".rs") && rust_partial(path, &text, &paths, roots) {
                    return Ok(true);
                }
            }
            Ecosystem::Npm => {
                if path == "binding.gyp" {
                    return Ok(true);
                }
                if path != "package.json" {
                    let script = [".js", ".cjs", ".mjs"]
                        .iter()
                        .any(|suffix| path.ends_with(suffix));
                    if !script || js_partial(path, &text, &paths, archive)? {
                        return Ok(true);
                    }
                }
            }
        }
    }
    Ok(false)
}

/// Whether `c` is whitespace as Python's `str.isspace()` reads it: Rust's whitespace and the
/// separators U+001C to U+001F.
pub(super) fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Whether `c` is a word character as Python's `\w` reads it: `_`, or `isalnum()`. Rust's
/// alphanumerics also hold the combining marks and the enclosed letters through the
/// `Other_Alphabetic` property, which Python's `isalpha()` leaves out.
pub(super) fn py_word(c: char) -> bool {
    c == '_'
        || (c.is_alphanumeric()
            && !unicode_normalization::char::is_combining_mark(c)
            && !matches!(
                c,
                '\u{24b6}'..='\u{24e9}'
                    | '\u{1f130}'..='\u{1f149}'
                    | '\u{1f150}'..='\u{1f169}'
                    | '\u{1f170}'..='\u{1f189}'
            ))
}

/// Whether there is a word boundary before `chars[at]`, as Python's `\b` reads it.
fn boundary(chars: &[char], at: usize) -> bool {
    let before = at.checked_sub(1).is_some_and(|back| py_word(chars[back]));
    let after = chars.get(at).is_some_and(|c| py_word(*c));
    before != after
}

/// Whether `word` starts at `chars[at]`.
fn starts(chars: &[char], at: usize, word: &str) -> bool {
    let mut i = at;
    for c in word.chars() {
        if chars.get(i) != Some(&c) {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `word` stands at `chars[at]` with a word boundary before it and after it.
fn whole_word(chars: &[char], at: usize, word: &str) -> bool {
    boundary(chars, at) && starts(chars, at, word) && boundary(chars, at + word.chars().count())
}

/// The position of `needle` in `chars` at or after `from`.
fn find(chars: &[char], from: usize, needle: &str) -> Option<usize> {
    (from..chars.len()).find(|at| starts(chars, *at, needle))
}

/// The position past Python's `\s*` at `at`.
fn skip_space(chars: &[char], mut at: usize) -> usize {
    while chars.get(at).is_some_and(|c| py_space(*c)) {
        at += 1;
    }
    at
}

/// The end of a Rust char literal at `chars[at]`, a `'`, when one starts there:
/// `'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\}|[^\n])|[^\\'\n])'`.
fn rust_char(chars: &[char], at: usize) -> Option<usize> {
    let closes = |end: usize| (chars.get(end) == Some(&'\'')).then_some(end + 1);
    let hex = |i: usize| chars.get(i).is_some_and(char::is_ascii_hexdigit);
    match chars.get(at + 1)? {
        '\\' => {
            let escape = at + 2;
            if chars.get(escape) == Some(&'x')
                && hex(escape + 1)
                && hex(escape + 2)
                && let Some(end) = closes(escape + 3)
            {
                return Some(end);
            }
            if chars.get(escape) == Some(&'u') && chars.get(escape + 1) == Some(&'{') {
                let digits = (escape + 2..).take_while(|i| hex(*i)).take(7).count();
                if (1..=6).contains(&digits)
                    && chars.get(escape + 2 + digits) == Some(&'}')
                    && let Some(end) = closes(escape + 3 + digits)
                {
                    return Some(end);
                }
            }
            match chars.get(escape) {
                Some(c) if *c != '\n' => closes(escape + 1),
                _ => None,
            }
        }
        '\'' | '\n' => None,
        _ => closes(at + 2),
    }
}

/// The end of a Rust string literal at `chars[at]`, a `"`: `"(?:\\.|[^"\\])*"` with `.` taking
/// any character.
fn rust_string(chars: &[char], at: usize) -> Option<usize> {
    let mut i = at + 1;
    loop {
        match chars.get(i)? {
            '\\' => {
                chars.get(i + 1)?;
                i += 2;
            }
            '"' => return Some(i + 1),
            _ => i += 1,
        }
    }
}

/// The hashes and the end of a raw string's opening, `b?r#*"`, at `chars[at]`, when one starts
/// there after a word boundary.
fn raw_opening(chars: &[char], at: usize) -> Option<(usize, usize)> {
    if !boundary(chars, at) {
        return None;
    }
    let mut i = at;
    if chars.get(i) == Some(&'b') {
        i += 1;
    }
    if chars.get(i) != Some(&'r') {
        return None;
    }
    i += 1;
    let hashes = (i..).take_while(|j| chars.get(*j) == Some(&'#')).count();
    i += hashes;
    (chars.get(i) == Some(&'"')).then_some((hashes, i + 1))
}

/// `text` with comments, line and nested block, replaced by a space and string and char
/// literals by empty ones, so nothing hides in either; `None` when a comment or literal does
/// not end.
pub(super) fn strip_rust(text: &str) -> Option<Vec<char>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if starts(&chars, at, "//") {
            at = find(&chars, at, "\n").unwrap_or(chars.len());
            out.push(' ');
        } else if starts(&chars, at, "/*") {
            let mut depth = 1;
            let mut i = at + 2;
            while depth > 0 {
                let closing = find(&chars, i, "*/")?;
                match find(&chars, i, "/*") {
                    Some(opening) if opening < closing => {
                        depth += 1;
                        i = opening + 2;
                    }
                    _ => {
                        depth -= 1;
                        i = closing + 2;
                    }
                }
            }
            at = i;
            out.push(' ');
        } else if let Some((hashes, end)) = raw_opening(&chars, at) {
            let closing: String = std::iter::once('"')
                .chain(std::iter::repeat_n('#', hashes))
                .collect();
            let found = find(&chars, end, &closing)?;
            at = found + 1 + hashes;
            out.extend(['"', '"']);
        } else if c == '"' {
            at = rust_string(&chars, at)?;
            out.extend(['"', '"']);
        } else if c == '\'' {
            match rust_char(&chars, at) {
                Some(end) => {
                    at = end;
                    out.extend(['\'', ' ', '\'']);
                }
                None => {
                    at += 1;
                    out.push('\'');
                }
            }
        } else {
            out.push(c);
            at += 1;
        }
    }
    Some(out)
}

/// The closing bracket of an opening one.
fn closing_of(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

/// The text inside the bracket group opening at or after `start`, or `None` when there is none
/// or it never closes.
pub(super) fn bracketed(chars: &[char], start: usize) -> Option<&[char]> {
    let open = (start..chars.len()).find(|at| closing_of(chars[*at]).is_some())?;
    let mut stack = vec![closing_of(chars[open])?];
    for at in open + 1..chars.len() {
        let c = chars[at];
        if let Some(close) = closing_of(c) {
            stack.push(close);
        } else if matches!(c, ')' | ']' | '}') {
            if stack.pop() != Some(c) {
                return None;
            }
            if stack.is_empty() {
                return Some(&chars[open + 1..at]);
            }
        }
    }
    None
}

/// Whether an include macro starts at `chars[at]`: `\binclude(?:_str|_bytes)?\s*!`.
fn include_at(chars: &[char], at: usize) -> bool {
    if !boundary(chars, at) || !starts(chars, at, "include") {
        return false;
    }
    let mut i = at + "include".len();
    for remainder in ["_str", "_bytes"] {
        if starts(chars, i, remainder) {
            i += remainder.len();
            break;
        }
    }
    chars.get(skip_space(chars, i)) == Some(&'!')
}

/// The position of `[` when an attribute opens at `chars[at]`: `#\s*!?\s*\[`.
fn attribute_at(chars: &[char], at: usize) -> Option<usize> {
    if chars.get(at) != Some(&'#') {
        return None;
    }
    let mut i = skip_space(chars, at + 1);
    if chars.get(i) == Some(&'!') {
        i = skip_space(chars, i + 1);
    }
    (chars.get(i) == Some(&'[')).then_some(i)
}

/// Whether `chars` holds `\bpath\s*=`.
fn path_key(chars: &[char]) -> bool {
    (0..chars.len()).any(|at| {
        boundary(chars, at)
            && starts(chars, at, "path")
            && chars.get(skip_space(chars, at + 4)) == Some(&'=')
    })
}

/// Whether `chars` holds `\bmod\b`.
fn has_mod(chars: &[char]) -> bool {
    (0..chars.len()).any(|at| whole_word(chars, at, "mod"))
}

/// The module name and the closing `;` or `{` of a declaration at `chars[at]`:
/// `mod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\s*([;{])`.
fn mod_declaration(chars: &[char], at: usize) -> Option<(String, char)> {
    if !starts(chars, at, "mod") {
        return None;
    }
    let mut i = at + 3;
    let spaced = skip_space(chars, i);
    if spaced == i {
        return None;
    }
    i = spaced;
    if starts(chars, i, "r#") {
        i += 2;
    }
    let first = *chars.get(i)?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let end = (i..)
        .find(|j| {
            !chars
                .get(*j)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        })
        .unwrap_or(chars.len());
    let name: String = chars[i..end].iter().collect();
    match chars.get(skip_space(chars, end)) {
        Some(c @ (';' | '{')) => Some((name, *c)),
        _ => None,
    }
}

/// `parts` joined as `posixpath.join` joins plain relative names.
fn join(parts: &[&str]) -> String {
    let mut out = String::new();
    for part in parts {
        if part.starts_with('/') {
            out = (*part).to_owned();
        } else if out.is_empty() || out.ends_with('/') {
            out.push_str(part);
        } else {
            out.push('/');
            out.push_str(part);
        }
    }
    out
}

/// Whether Rust file `path` may run code that was not copied. Fail safe: after comments and
/// literals are stripped, an include macro, a `path` key in any attribute, a `macro_rules!` body
/// with `mod`, a `mod` not of the form `mod <ident>;` or `mod <ident> {`, unbalanced braces, or
/// a `mod <ident>;` whose file was not copied.
pub(super) fn rust_partial(
    path: &str,
    text: &str,
    copied: &HashSet<&str>,
    roots: &HashSet<String>,
) -> bool {
    let Some(code) = strip_rust(text) else {
        return true;
    };
    if (0..code.len()).any(|at| include_at(&code, at)) {
        return true;
    }
    for at in 0..code.len() {
        if let Some(open) = attribute_at(&code, at) {
            match bracketed(&code, open) {
                Some(inside) if !path_key(inside) => {}
                _ => return true,
            }
        }
    }
    for at in 0..code.len() {
        if boundary(&code, at) && starts(&code, at, "macro_rules") {
            let after = skip_space(&code, at + "macro_rules".len());
            if code.get(after) == Some(&'!') {
                match bracketed(&code, after + 1) {
                    Some(body) if !has_mod(body) => {}
                    _ => return true,
                }
            }
        }
    }
    let (directory, file) = path.rsplit_once('/').unwrap_or(("", path));
    let stem = file.strip_suffix(".rs").unwrap_or(file);
    let base = if roots.contains(path) || matches!(stem, "mod" | "lib" | "main") {
        directory.to_owned()
    } else {
        join(&[directory, stem])
    };
    let mut stack: Vec<Option<String>> = Vec::new();
    let mut pending: Option<String> = None;
    let mut at = 0;
    while at < code.len() {
        match code[at] {
            '{' => {
                stack.push(pending.take());
                at += 1;
            }
            '}' => {
                if stack.pop().is_none() {
                    return true;
                }
                at += 1;
            }
            _ if whole_word(&code, at, "mod") => {
                let Some((module, end)) = mod_declaration(&code, at) else {
                    return true;
                };
                at += 3;
                if end == '{' {
                    pending = Some(module);
                    continue;
                }
                let mut parts: Vec<&str> = vec![&base];
                parts.extend(stack.iter().flatten().map(String::as_str));
                let at_dir = join(&parts);
                let file = join(&[&at_dir, &format!("{module}.rs")]);
                let nested = join(&[&at_dir, &module, "mod.rs"]);
                if !copied.contains(file.as_str()) && !copied.contains(nested.as_str()) {
                    return true;
                }
            }
            _ => at += 1,
        }
    }
    !stack.is_empty()
}

/// `path` normalised as Python's `posixpath.normpath` normalises it.
pub(super) fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let slashes = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else {
        usize::from(path.starts_with('/'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part != ".." || (slashes == 0 && parts.is_empty()) || parts.last() == Some(&"..") {
            parts.push(part);
        } else if !parts.is_empty() {
            parts.pop();
        }
    }
    let joined = format!("{}{}", "/".repeat(slashes), parts.join("/"));
    if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

/// The string literals of JS `text`, as Python's `findall` of
/// `(['"`])((?:\\.|(?!\1).){1,512}?)\1` gives them, `.` taking anything but a newline.
///
/// At a quote, each unit is tried as an escape first, a backslash and the next character, then
/// as one character that is not the quote; after each unit the literal tries to close first.
/// When the scan fails, it backtracks to the latest escape and takes its backslash as plain
/// content. Failed states are remembered, so the search stays linear in the literal's span
/// times its unit bound.
pub(super) fn js_strings(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let quote = chars[at];
        if matches!(quote, '\'' | '"' | '`') {
            let mut failed = HashSet::new();
            if let Some(end) = js_literal(&chars, quote, at + 1, 0, &mut failed) {
                found.push(chars[at + 1..end].iter().collect());
                at = end + 1;
                continue;
            }
        }
        at += 1;
    }
    found
}

/// The position of the closing `quote` of a literal whose content has `units` units up to
/// `at`, or `None`; `failed` holds the states known to fail.
fn js_literal(
    chars: &[char],
    quote: char,
    at: usize,
    units: usize,
    failed: &mut HashSet<(usize, usize)>,
) -> Option<usize> {
    if units >= 1 && chars.get(at) == Some(&quote) {
        return Some(at);
    }
    if units >= JS_STRING_UNITS || failed.contains(&(at, units)) {
        return None;
    }
    let c = *chars.get(at)?;
    let escaped = c == '\\' && chars.get(at + 1).is_some_and(|next| *next != '\n');
    if escaped && let Some(end) = js_literal(chars, quote, at + 2, units + 1, failed) {
        return Some(end);
    }
    if c != quote
        && c != '\n'
        && let Some(end) = js_literal(chars, quote, at + 1, units + 1, failed)
    {
        return Some(end);
    }
    failed.insert((at, units));
    None
}

/// Whether a loader at `chars[at]` is a call with one string literal:
/// `(?:require|import)\(\s*(['"])[^'"\\\n]*\1\s*\)`.
fn js_load(chars: &[char], at: usize) -> bool {
    let Some(word) = ["require", "import"]
        .into_iter()
        .find(|word| starts(chars, at, word))
    else {
        return false;
    };
    let mut i = at + word.len();
    if chars.get(i) != Some(&'(') {
        return false;
    }
    i = skip_space(chars, i + 1);
    let Some(quote) = chars.get(i).copied().filter(|c| matches!(c, '\'' | '"')) else {
        return false;
    };
    i += 1;
    while chars
        .get(i)
        .is_some_and(|c| !matches!(c, '\'' | '"' | '\\' | '\n'))
    {
        i += 1;
    }
    if chars.get(i) != Some(&quote) {
        return false;
    }
    i = skip_space(chars, i + 1);
    chars.get(i) == Some(&')')
}

/// Whether install script `path` may run a file that was not copied. Fail safe: a `require` or
/// `import` not immediately followed by `(` and one string literal, an indirect loader (`eval`,
/// `Function`, `createRequire`, `vm`, `child_process`, `_load`), or a string literal that
/// resolves, from its directory or the package root, to an archive file that was not copied.
pub(super) fn js_partial(
    path: &str,
    text: &str,
    copied: &HashSet<&str>,
    archive: &Archive,
) -> Result<bool, ArchiveError> {
    let chars: Vec<char> = text.chars().collect();
    for at in 0..chars.len() {
        if JS_INDIRECT.iter().any(|word| whole_word(&chars, at, word)) {
            return Ok(true);
        }
    }
    for at in 0..chars.len() {
        let loader = ["require", "import"]
            .iter()
            .any(|word| whole_word(&chars, at, word));
        if loader && !js_load(&chars, at) {
            return Ok(true);
        }
    }
    let directory = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let starts_relative = |literal: &str| literal.starts_with("./") || literal.starts_with("../");
    let mut bases = vec![directory];
    if !directory.is_empty() {
        bases.push("");
    }
    // Memoised archive lookups: the same candidate recurs across literals.
    let mut known: HashMap<String, bool> = HashMap::new();
    for literal in js_strings(text) {
        for base in &bases {
            let joined = normpath(&join(&[base, &literal]));
            if joined.starts_with("../") || joined == ".." {
                if starts_relative(&literal) {
                    return Ok(true);
                }
                continue;
            }
            for suffix in JS_EXTENSIONS {
                let candidate = tidy(&format!("{joined}{suffix}"));
                if candidate.is_empty() || copied.contains(candidate.as_str()) {
                    continue;
                }
                let present = match known.get(&candidate) {
                    Some(present) => *present,
                    None => {
                        let present = archive.has(&candidate)?;
                        known.insert(candidate, present);
                        present
                    }
                };
                if present {
                    return Ok(true);
                }
            }
            let resolved = JS_EXTENSIONS
                .iter()
                .any(|suffix| copied.contains(tidy(&format!("{joined}{suffix}")).as_str()));
            if starts_relative(&literal) && !resolved {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
