//! The dependency tools' boundary: only the dependency transport, `src/tool/dependencies/
//! transport.rs`, may build an HTTP client, and no module of the tree runs a process or reads a
//! path under the dogfood tree.
//!
//! The scan reads `src/tool/dependencies.rs` and every `.rs` file under `src/tool/dependencies/`.
//! Its needle checks run on each file's raw text, comments included. Its path rules run on a
//! comment-free copy, made by a small lexer that copies literals unchanged and fails closed on
//! an unterminated literal or comment, with all whitespace next to every `::` removed. Every
//! path root must come from an allowlist, so any crate a later module adds, an HTTP client crate
//! or `mintswarm_github` among them, fails there, as do `std::fs`, `std::path`, `std::env` and
//! `std::process`. The scan takes a crate's name in code to be its manifest key, renamed or not:
//! a segment naming any dependency key, in any case, outside the file's crate allowlist fails,
//! and the allowed crates may not rename their package, in the crate's manifest or in the
//! workspace entry they inherit. A dependency that sets its own `[lib] name` is out of the
//! scan's reach. Only the transport may name `reqwest` and `tokio`; its own test module is
//! exempt from the path rules and the needles, because its child-process test needs the
//! process, environment and network modules.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::{Path, PathBuf};

/// The std modules every scanned file may name.
const STD_MODULES: [&str; 16] = [
    "borrow",
    "cmp",
    "collections",
    "convert",
    "error",
    "fmt",
    "iter",
    "mem",
    "ops",
    "option",
    "result",
    "str",
    "string",
    "sync",
    "time",
    "vec",
];

/// The further std modules the transport may name: the test-only DNS override's address and the
/// system clock's sleep.
const TRANSPORT_STD_MODULES: [&str; 2] = ["net", "thread"];

/// The path roots every scanned file may name, beside the std modules and the primitive types.
const BASE_ROOTS: [&str; 11] = [
    "crate",
    "super",
    "self",
    "std",
    "core",
    "alloc",
    "serde",
    "serde_json",
    "thiserror",
    "transport",
    "advisories",
];

/// The primitive types whose associated items any scanned file may name.
const PRIMITIVES: [&str; 8] = ["char", "u8", "u16", "u32", "u64", "usize", "i64", "f64"];

/// The further crates the transport may name.
const TRANSPORT_CRATES: [&str; 2] = ["reqwest", "tokio"];

/// The crates every scanned file may name that are also dependency keys of the manifest. Any
/// other key, even one that matches an allowed root such as a std module or a sibling module,
/// is a violation wherever a segment names it.
const BASE_CRATES: [&str; 3] = ["serde", "serde_json", "thiserror"];

/// The text no scanned file but the transport's tests may hold: a process, the dogfood tree, or
/// source pulled in from outside the tree.
const NEEDLES: [&str; 7] = [
    "dogfood",
    "process::",
    "Command",
    "include_str",
    "include_bytes",
    "include!",
    "#[path",
];

/// The calls the transport may not make: client-level headers, cookies, proxies, user agents
/// and credentials, and any header set outside `request_headers`.
const TRANSPORT_FORBIDDEN: [&str; 9] = [
    ".default_headers(",
    ".cookie_store(",
    ".cookie_provider(",
    ".proxy(",
    "Proxy::",
    ".user_agent(",
    ".basic_auth(",
    ".bearer_auth(",
    ".header(",
];

/// The calls the transport makes exactly once.
const TRANSPORT_ONCE: [&str; 3] = [".no_proxy()", "Policy::none()", ".headers(request_headers("];

/// Which scanned file a text is, by the rules that apply to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `dependencies.rs`, whose parent is `crate::tool`.
    Root,
    /// `dependencies/transport.rs`.
    Transport,
    /// `dependencies/transport/tests/mod.rs`.
    TransportTests,
    /// Any other file of the tree.
    Other,
}

/// One broken rule.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Violation {
    /// The lexer could not finish: an unterminated literal or comment.
    Unterminated,
    /// A path root outside the file's allowlist.
    Root(String),
    /// A std module outside the file's allowlist.
    StdModule(String),
    /// A segment that names one of the crate's dependencies, in any case, outside the file's
    /// allowlist.
    Dependency(String),
    /// A `crate::` path outside `crate::tool::dependencies::`.
    CratePath,
    /// A `super::super` chain.
    SuperSuper,
    /// A use group member that starts with `super`.
    SuperInGroup,
    /// A `super::` path in `dependencies.rs`.
    SuperInRoot,
    /// A `use` or `extern crate` rename other than `as _`.
    Rename(String),
    /// A single-segment `use` or `extern crate` of a root outside the allowlist.
    SingleSegment(String),
    /// A public `use` or `type` in the transport that names `reqwest` or `tokio`.
    Reexport,
    /// A `::` not preceded by an identifier or a closing generic.
    LeadingColons,
    /// A needle in the raw text.
    Needle(&'static str),
    /// A call the transport may not make.
    Forbidden(&'static str),
    /// A call the transport makes exactly once, made another number of times.
    Count(&'static str, usize),
}

/// Whether `c` can be part of an identifier.
fn ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `text` with every comment removed, a block comment leaving one space, and literals copied
/// unchanged; `None` when a literal or a block comment is unterminated.
fn strip_comments(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let after_ident = i > 0 && ident(chars[i - 1]);
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0;
            loop {
                if i >= chars.len() {
                    return None;
                }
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
            out.push(' ');
        } else if let Some(end) = (!after_ident).then(|| raw_string(&chars, i)).flatten() {
            out.extend(&chars[i..end?]);
            i = end?;
        } else if c == '"' || (!after_ident && matches!(c, 'b' | 'c') && next == Some('"')) {
            let start = i;
            i += if c == '"' { 1 } else { 2 };
            loop {
                match chars.get(i) {
                    None => return None,
                    Some('\\') => i += 2,
                    Some('"') => break,
                    Some(_) => i += 1,
                }
            }
            i += 1;
            out.extend(&chars[start..i]);
        } else if c == '\'' || (!after_ident && c == 'b' && next == Some('\'')) {
            let start = i;
            let quote = if c == 'b' { i + 1 } else { i };
            if chars.get(quote + 1) == Some(&'\\') {
                i = quote + 3;
                loop {
                    match chars.get(i) {
                        None => return None,
                        Some('\'') => break,
                        Some(_) => i += 1,
                    }
                }
                i += 1;
            } else if chars.get(quote + 2) == Some(&'\'') {
                i = quote + 3;
            } else if c == 'b' {
                out.push(c);
                i += 1;
                continue;
            } else {
                i += 1;
                while i < chars.len() && ident(chars[i]) {
                    i += 1;
                }
            }
            out.extend(&chars[start..i]);
        } else {
            out.push(c);
            i += 1;
        }
    }
    Some(out)
}

/// When a raw string starts at `at`: `Some(Some(end))` past its closing quote, or `Some(None)`
/// when it is unterminated. `None` when no raw string starts there, as in the raw identifier
/// `r#type`.
fn raw_string(chars: &[char], at: usize) -> Option<Option<usize>> {
    let mut i = at;
    if matches!(chars[i], 'b' | 'c') {
        i += 1;
    }
    if chars.get(i) != Some(&'r') {
        return None;
    }
    i += 1;
    let mut hashes = 0;
    while chars.get(i) == Some(&'#') {
        hashes += 1;
        i += 1;
    }
    if chars.get(i) != Some(&'"') {
        return None;
    }
    i += 1;
    while i < chars.len() {
        if chars[i] == '"' && (1..=hashes).all(|k| chars.get(i + k) == Some(&'#')) {
            return Some(Some(i + 1 + hashes));
        }
        i += 1;
    }
    Some(None)
}

/// `text` with all whitespace next to every `::` removed.
fn join_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("::") {
        out.push_str(&rest[..at]);
        out.truncate(out.trim_end().len());
        out.push_str("::");
        rest = rest[at + 2..].trim_start();
    }
    out.push_str(rest);
    out
}

/// The identifiers of `text` that are followed by `::`, each with its start and the two
/// characters before it, nearest first.
fn segments(text: &str) -> Vec<(usize, [Option<char>; 2], String)> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !ident(chars[i].1) {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && ident(chars[i].1) {
            i += 1;
        }
        let begin = chars[start].0;
        let end = chars.get(i).map_or(text.len(), |(at, _)| *at);
        if text[end..].starts_with("::") {
            let before = |back: usize| start.checked_sub(back).map(|at| chars[at].1);
            found.push((begin, [before(1), before(2)], text[begin..end].to_owned()));
        }
    }
    found
}

/// The `use` and `extern crate` items of `text`, each without its keyword and `;`.
fn use_items(text: &str) -> Vec<&str> {
    let mut items = Vec::new();
    for keyword in ["use", "extern crate"] {
        let mut from = 0;
        while let Some(found) = text[from..].find(keyword) {
            let at = from + found;
            from = at + keyword.len();
            let before = text[..at].chars().next_back();
            let after = text[from..].chars().next();
            if before.is_some_and(ident) || !after.is_some_and(char::is_whitespace) {
                continue;
            }
            let end = text[from..].find(';').map_or(text.len(), |end| from + end);
            items.push(text[from..end].trim());
        }
    }
    items
}

/// Whether a segment with the two characters `before` it, nearest first, starts a path: it is
/// not preceded by an identifier character, by a `::` or by a single `.` (a method or a field).
/// A single `:` (a type ascription or a bound) and a `..` (a range or a struct update) start one.
fn starts_path(before: [Option<char>; 2]) -> bool {
    match before {
        [Some(c), _] if ident(c) => false,
        [Some(':'), second] => second != Some(':'),
        [Some('.'), second] => second == Some('.'),
        _ => true,
    }
}

/// Every rule `text`, a file of kind `kind`, breaks. `dependencies` are the crate's dependency
/// keys, with `-` mapped to `_`: a segment equal to one in any case that the file's allowlist
/// does not hold is a violation, so a crate cannot hide behind an upper-case key.
fn violations(text: &str, kind: Kind, dependencies: &[String]) -> Vec<Violation> {
    let mut found = Vec::new();
    if kind == Kind::Transport {
        for needle in TRANSPORT_FORBIDDEN {
            if text.contains(needle) {
                found.push(Violation::Forbidden(needle));
            }
        }
        for needle in TRANSPORT_ONCE {
            let count = text.matches(needle).count();
            if count != 1 {
                found.push(Violation::Count(needle, count));
            }
        }
    }
    if kind == Kind::TransportTests {
        return found;
    }
    for needle in NEEDLES {
        if text.contains(needle) {
            found.push(Violation::Needle(needle));
        }
    }
    let Some(code) = strip_comments(text) else {
        found.push(Violation::Unterminated);
        return found;
    };
    let code = join_paths(&code);
    let transport = kind == Kind::Transport;
    let std_module = |name: &str| {
        STD_MODULES.contains(&name) || (transport && TRANSPORT_STD_MODULES.contains(&name))
    };
    let root = |name: &str| {
        BASE_ROOTS.contains(&name)
            || PRIMITIVES.contains(&name)
            || std_module(name)
            || (transport && TRANSPORT_CRATES.contains(&name))
    };
    let allowed_crate =
        |name: &str| BASE_CRATES.contains(&name) || (transport && TRANSPORT_CRATES.contains(&name));
    for (at, before, name) in segments(&code) {
        let lower = name.to_lowercase();
        if dependencies.contains(&lower) && !allowed_crate(&name) {
            found.push(Violation::Dependency(name.clone()));
        }
        let first = starts_path(before) && name.starts_with(|c: char| c.is_lowercase() || c == '_');
        if !first {
            continue;
        }
        if !root(&name) {
            found.push(Violation::Root(name.clone()));
        }
        let rest = &code[at + name.len() + 2..];
        if ["std", "core", "alloc"].contains(&name.as_str()) {
            let second: String = rest.chars().take_while(|c| ident(*c)).collect();
            if !second.is_empty() && !std_module(&second) {
                found.push(Violation::StdModule(second));
            }
        }
        if name == "crate" && !rest.starts_with("tool::dependencies::") {
            found.push(Violation::CratePath);
        }
        if name == "super" {
            let previous = code[..at].trim_end().chars().next_back();
            if matches!(previous, Some('{' | ',')) {
                found.push(Violation::SuperInGroup);
            }
            if kind == Kind::Root {
                found.push(Violation::SuperInRoot);
            }
        }
    }
    if code.contains("super::super") {
        found.push(Violation::SuperSuper);
    }
    let chars: Vec<char> = code.chars().collect();
    for (index, window) in chars.windows(2).enumerate() {
        if window != [':', ':'] || (index > 0 && chars[index - 1] == ':') {
            continue;
        }
        if chars.get(index + 2) == Some(&':') {
            // A run of three or more, such as `x: ::std` once its whitespace is gone.
            found.push(Violation::LeadingColons);
            continue;
        }
        let before = index.checked_sub(1).map(|at| chars[at]);
        let arrow = index >= 2 && matches!(chars[index - 2], '-' | '=');
        let fine = match before {
            Some('>') => !arrow,
            Some(c) => ident(c),
            None => false,
        };
        if !fine {
            found.push(Violation::LeadingColons);
        }
    }
    for item in use_items(&code) {
        let words: Vec<&str> = item.split(|c: char| !ident(c)).collect();
        for pair in words.windows(2) {
            if pair[0] == "as" && pair[1] != "_" && !pair[1].is_empty() {
                found.push(Violation::Rename(pair[1].to_owned()));
            }
        }
        if !item.contains("::") && !item.contains('{') {
            let name: String = item.chars().take_while(|c| ident(*c)).collect();
            if !root(&name) {
                found.push(Violation::SingleSegment(name));
            }
        }
    }
    if transport {
        for keyword in ["pub use", "pub type"] {
            reexports(&code, keyword, &mut found);
        }
        for (at, _) in code.match_indices("pub(") {
            if let Some(close) = code[at..].find(')') {
                let tail = code[at + close + 1..].trim_start();
                if tail.starts_with("use ") || tail.starts_with("type ") {
                    let end = tail.find(';').unwrap_or(tail.len());
                    if TRANSPORT_CRATES
                        .iter()
                        .any(|name| tail[..end].contains(name))
                    {
                        found.push(Violation::Reexport);
                    }
                }
            }
        }
    }
    found
}

/// Record a [`Violation::Reexport`] for each `keyword` item of `code` that names `reqwest` or
/// `tokio`.
fn reexports(code: &str, keyword: &str, found: &mut Vec<Violation>) {
    for (at, _) in code.match_indices(keyword) {
        let end = code[at..].find(';').map_or(code.len(), |end| at + end);
        if TRANSPORT_CRATES
            .iter()
            .any(|name| code[at..end].contains(name))
        {
            found.push(Violation::Reexport);
        }
    }
}

/// Every file under `dir`, recursively.
fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The kind of the file at `relative`, a path under `src/tool/`.
fn kind_of(relative: &Path) -> Kind {
    if relative == Path::new("dependencies.rs") {
        Kind::Root
    } else if relative == Path::new("dependencies/transport.rs") {
        Kind::Transport
    } else if relative == Path::new("dependencies/transport/tests/mod.rs") {
        Kind::TransportTests
    } else {
        Kind::Other
    }
}

/// One entry of a manifest's dependency table.
struct Entry {
    /// The key, with `-` mapped to `_` and lower-cased.
    key: String,
    /// Whether it renames its package with `package = …`.
    renamed: bool,
    /// Whether it inherits the workspace's entry with `workspace = true`.
    inherited: bool,
    /// Whether it is an entry of `[workspace.dependencies]`.
    workspace: bool,
}

/// The entries of every dependency table of the manifest `text`: `[dependencies]`,
/// `[dev-dependencies]` and `[build-dependencies]`, the `[target.*]` ones and
/// `[workspace.dependencies]`.
fn dependency_entries(text: &str) -> Vec<Entry> {
    let manifest: toml::Table = text.parse().unwrap();
    let mut tables = Vec::new();
    let mut scopes = vec![&manifest];
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        scopes.extend(targets.values().filter_map(toml::Value::as_table));
    }
    for scope in scopes {
        for name in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(table) = scope.get(name).and_then(toml::Value::as_table) {
                tables.push((table, false));
            }
        }
    }
    if let Some(table) = manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        tables.push((table, true));
    }
    let mut entries = Vec::new();
    for (table, workspace) in tables {
        entries.extend(table.iter().map(|(key, value)| Entry {
            key: key.replace('-', "_").to_lowercase(),
            renamed: value.get("package").is_some(),
            inherited: value.get("workspace").and_then(toml::Value::as_bool) == Some(true),
            workspace,
        }));
    }
    entries
}

/// The keys of the entries of the manifest `text` that `keep` keeps, sorted and without
/// duplicates.
fn keys_where(text: &str, keep: impl Fn(&Entry) -> bool) -> Vec<String> {
    let mut keys: Vec<String> = dependency_entries(text)
        .into_iter()
        .filter(|entry| keep(entry))
        .map(|entry| entry.key)
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

/// The crate's own dependency keys in the manifest `text`, `[workspace.dependencies]` aside.
fn dependency_keys(text: &str) -> Vec<String> {
    keys_where(text, |entry| !entry.workspace)
}

/// The keys of the manifest `text` that rename their package, in any table.
fn renamed_keys(text: &str) -> Vec<String> {
    keys_where(text, |entry| entry.renamed)
}

/// The crate's own keys in the manifest `text` that inherit the workspace's entry.
fn inherited_keys(text: &str) -> Vec<String> {
    keys_where(text, |entry| !entry.workspace && entry.inherited)
}

/// The dependency keys the samples are checked against.
fn sample_dependencies() -> Vec<String> {
    [
        "http",
        "reqwest",
        "tokio",
        "mintswarm_github",
        "serde_json",
        "transport",
        "fmt",
    ]
    .iter()
    .map(|key| (*key).to_owned())
    .collect()
}

#[test]
fn only_the_transport_builds_a_client() {
    // gate-inputs: none
    let tool = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("tool");
    // gate-inputs: none
    let mut paths = vec![tool.join("dependencies.rs")];
    // gate-inputs: none
    files(&tool.join("dependencies"), &mut paths);
    paths.retain(|path| path.extension().is_some_and(|ext| ext == "rs"));
    let relative: Vec<PathBuf> = paths
        .iter()
        .map(|path| path.strip_prefix(&tool).unwrap().to_path_buf())
        .collect();
    for expected in ["dependencies/transport.rs", "dependencies/advisories.rs"] {
        assert!(
            relative.iter().any(|path| path == Path::new(expected)),
            "{relative:?}"
        );
    }
    // gate-inputs: none
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = std::fs::read_to_string(manifest).unwrap();
    let dependencies = dependency_keys(&manifest);
    assert!(
        dependencies.iter().any(|key| key == "reqwest"),
        "{dependencies:?}"
    );
    // gate-inputs: Cargo.toml
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let root = std::fs::read_to_string(root).unwrap();
    assert!(
        !inherited_keys(&manifest).is_empty() && root.contains("[workspace.dependencies]"),
        "the root manifest is the workspace's"
    );
    let renamed = renamed_keys(&manifest);
    let inherited = inherited_keys(&manifest);
    let renamed_in_workspace = renamed_keys(&root);
    for name in BASE_CRATES.iter().chain(&TRANSPORT_CRATES) {
        let name = (*name).to_owned();
        assert!(!renamed.contains(&name), "{name} renames its package");
        assert!(
            !(inherited.contains(&name) && renamed_in_workspace.contains(&name)),
            "{name} inherits a workspace entry that renames its package"
        );
    }
    for (path, relative) in paths.iter().zip(&relative) {
        let text = std::fs::read_to_string(path).unwrap();
        let found = violations(&text, kind_of(relative), &dependencies);
        assert!(found.is_empty(), "{}: {found:?}", relative.display());
    }
}

#[test]
fn the_scanner_rejects_what_leaves_the_boundary() {
    let rejected: Vec<(&str, Kind, Violation)> = vec![
        (
            "use mintswarm_github::Client;",
            Kind::Other,
            Violation::Root("mintswarm_github".to_owned()),
        ),
        (
            "use std::{process::Command};",
            Kind::Other,
            Violation::Root("process".to_owned()),
        ),
        (
            "::reqwest::Client::new()",
            Kind::Other,
            Violation::LeadingColons,
        ),
        (
            "fn f() -> ::reqwest::Client { todo() }",
            Kind::Other,
            Violation::LeadingColons,
        ),
        (
            "let r = ..reqwest::Client::new();",
            Kind::Other,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let r = 0..reqwest::Client::new();",
            Kind::Other,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let c:reqwest::Client=Default::default();",
            Kind::Other,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "use Http::Client; let c = Http::Client::new();",
            Kind::Other,
            Violation::Dependency("Http".to_owned()),
        ),
        (
            "let c = Transport::Client::new();",
            Kind::Other,
            Violation::Dependency("Transport".to_owned()),
        ),
        (
            "let c = fmt::Client::new();",
            Kind::Other,
            Violation::Dependency("fmt".to_owned()),
        ),
        (
            "let P: ::std::path::PathBuf = x;",
            Kind::Other,
            Violation::LeadingColons,
        ),
        (
            "use tokio::{net::TcpSocket};",
            Kind::Other,
            Violation::Root("tokio".to_owned()),
        ),
        (
            "let p = std::path::Path::new(\"x\");",
            Kind::Other,
            Violation::StdModule("path".to_owned()),
        ),
        (
            "crate::tool::msw_vcs::run()",
            Kind::Other,
            Violation::CratePath,
        ),
        (
            "Path::new(\".mintswarm\").join(\"dogfood\")",
            Kind::Other,
            Violation::Needle("dogfood"),
        ),
        (
            "super::super::tracker::reads()",
            Kind::Other,
            Violation::SuperSuper,
        ),
        (
            "super::\n    super::tracker::reads()",
            Kind::Other,
            Violation::SuperSuper,
        ),
        (
            "super::/**/super::tracker::reads()",
            Kind::Other,
            Violation::SuperSuper,
        ),
        (
            "fn f(x: &'static str) {} super::/**/super::tracker::reads()",
            Kind::Other,
            Violation::SuperSuper,
        ),
        (
            "let r#type = 1; super::/**/super::tracker::reads()",
            Kind::Other,
            Violation::SuperSuper,
        ),
        (
            "use super::{super::tracker::reads};",
            Kind::Other,
            Violation::SuperInGroup,
        ),
        (
            "use super::{// x\n super::tracker::reads};",
            Kind::Other,
            Violation::SuperInGroup,
        ),
        (
            "super::tracker::reads()",
            Kind::Root,
            Violation::SuperInRoot,
        ),
        (
            "use reqwest as transport;",
            Kind::Other,
            Violation::Rename("transport".to_owned()),
        ),
        (
            "use reqwest;",
            Kind::Other,
            Violation::SingleSegment("reqwest".to_owned()),
        ),
        (
            "extern crate mintswarm_github;",
            Kind::Other,
            Violation::SingleSegment("mintswarm_github".to_owned()),
        ),
        (
            "include!(\"../tracker.rs\");",
            Kind::Other,
            Violation::Needle("include!"),
        ),
        (
            "#[path = \"../tracker.rs\"] mod tracker;",
            Kind::Other,
            Violation::Needle("#[path"),
        ),
        (
            "pub type Client = reqwest::Client;",
            Kind::Transport,
            Violation::Reexport,
        ),
        (
            "pub(crate) use tokio::runtime::Runtime;",
            Kind::Transport,
            Violation::Reexport,
        ),
        (
            "ClientBuilder::new().default_headers(h)",
            Kind::Transport,
            Violation::Forbidden(".default_headers("),
        ),
        (
            "let s = \"never closed;",
            Kind::Other,
            Violation::Unterminated,
        ),
        (
            "/* never closed /* */",
            Kind::Other,
            Violation::Unterminated,
        ),
    ];
    for (sample, kind, expected) in rejected {
        let found = violations(sample, kind, &sample_dependencies());
        assert!(found.contains(&expected), "{sample:?}: {found:?}");
        if expected != Violation::Unterminated {
            assert!(!found.contains(&Violation::Unterminated), "{sample:?}");
        }
    }
}

#[test]
fn dependency_keys_cover_every_table() {
    let manifest = r#"
[package]
name = "sample"

[dependencies]
plain-dep = "1"

[dev-dependencies]
Dev_Dep = "1"

[build-dependencies]
build-dep = "1"

[target.'cfg(unix)'.dependencies]
unix-dep = "1"

[target.'cfg(windows)'.dev-dependencies]
WinDev = "1"

[target.x86_64-unknown-linux-gnu.build-dependencies]
linux-build = "1"
"#;
    assert_eq!(
        dependency_keys(manifest),
        vec![
            "build_dep",
            "dev_dep",
            "linux_build",
            "plain_dep",
            "unix_dep",
            "windev"
        ]
    );
}

#[test]
fn renamed_keys_are_found_in_every_table() {
    let manifest = r#"
[dependencies]
serde = { package = "other", version = "1" }
plain = "1"
[target.'cfg(unix)'.dev-dependencies]
Tokio = { package = "tokio-fork", version = "1" }
[workspace.dependencies]
thiserror = { package = "error-fork", version = "1" }
reqwest = { version = "1" }
"#;
    assert_eq!(renamed_keys(manifest), vec!["serde", "thiserror", "tokio"]);
    let member = r#"
[dependencies]
thiserror = { workspace = true }
plain = "1"
"#;
    assert_eq!(inherited_keys(member), vec!["thiserror"]);
    assert_eq!(dependency_keys(manifest), vec!["plain", "serde", "tokio"]);
}

#[test]
fn the_scanner_passes_what_stays_inside() {
    let passed = [
        "use std::collections::BTreeMap;\nuse serde_json::Value;\n\
         use super::transport::Transport;\n\
         fn f(x: Vec<u8>) -> Vec<u8> { x.into_iter().collect::<Vec<_>>() }",
        "let u = \"https://api.osv.dev/v1/querybatch\"; super::transport::Method::Get",
        "let a = '\"'; let b = '/'; let c = super::transport::QUERYBATCH;",
        "fn f<T:fmt::Debug>(t: T) { let r = 0..u8::MAX; let s = x.y.collect::<Vec<_>>(); }",
        "fn f<'a>(x: &'a str) -> &'static str { 'outer: loop { break 'outer; } \
         let r#type = br#\"/*\"#; \"\" }",
    ];
    // The rejection samples' keys without `transport` and `fmt`, which these samples name as
    // the sibling module and the std module they are.
    let keys: Vec<String> = sample_dependencies()
        .into_iter()
        .filter(|key| key != "transport" && key != "fmt")
        .collect();
    for sample in passed {
        let found = violations(sample, Kind::Other, &keys);
        assert!(found.is_empty(), "{sample:?}: {found:?}");
    }
}
