//! The dependency tools' boundary: only the dependency transport, `src/tool/dependencies/
//! transport.rs`, may build an HTTP client, and no module of the tree names a process itself or
//! a path under the dogfood tree; `new_packages.rs` reads git only through the runner's git
//! store, directly or through the project setup helpers.
//!
//! The scan reads `src/tool/dependencies.rs` and every `.rs` file under `src/tool/dependencies/`.
//! Its needle checks run on each file's raw text, comments included. Its path rules run on a
//! comment-free copy, made by a small lexer that copies literals unchanged and fails closed on
//! an unterminated literal or comment, with all whitespace next to every `::` removed. A file
//! that starts with a byte order mark, or with `#!` not followed at once by `[`, fails. Every
//! path root must come from an allowlist, so any crate a later module adds, an HTTP client crate
//! or `mintswarm_github` among them, fails there, as do `std::fs`, `std::path`, `std::env` and
//! `std::process`. The scan takes a crate's name in code to be its manifest key, renamed or not:
//! a segment naming any dependency key, in any case, outside the file's crate allowlist fails,
//! and the allowed crates may not rename their package in the crate's manifest. The scan reads
//! only the crate's own manifest: a rename in the root `[workspace.dependencies]` entry that an
//! allowed crate inherits is out of its reach, and the dependency review sees it as a change to
//! the root `Cargo.toml`. So is a dependency that sets its own `[lib] name`. `new_packages.rs`,
//! which reads lockfiles from git and writes a report, has its own further allowlist of crates, std
//! modules and runner modules (the argument parser, the atomic writer and the project setup
//! helpers), none of them an HTTP client, and so do `archive.rs` and its tests,
//! and so do the prefetch sources (`prefetch.rs`, `prefetch/registry.rs` and `prefetch/select.rs`),
//! whose needles run on their raw text as every other file's do, and their tests; of `std::os`,
//! these name only `std::os::unix::fs`. The screen sources (`screen.rs`, `screen/record.rs`,
//! `screen/review.rs`, `screen/plan.rs` and `screen/registry.rs`), whose needles run on their raw
//! text, have an allowlist of their own: the rules', the domain's and the config's crates, TOML
//! for `Cargo.lock`, the file system, I/O, path and argument std modules, the argument parser, and
//! no `std::os`; their tests (`screen/tests/mod.rs` and `screen/plan/tests/mod.rs`) add
//! `tempfile` and `std::os::unix::fs`. The archive tests'
//! own scan names processes and the dogfood tree as string data, so their needles run on their
//! comment- and string-free copy; so do the prefetch and screen tests', whose strings hold sample
//! text, with no include exempt. Exactly one
//! `include_str!("../../archive.rs")` is exempt, and only when the lexed text, strings kept, holds
//! it once as code; `dependencies.rs` may name the dogfood tree in its doc. Only the transport may
//! name `reqwest` and `tokio`; its own test module is exempt from the path rules and the needles,
//! because its child-process test needs the process, environment and network modules.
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

/// The further crates `new_packages.rs` may name: the config, the domain's VCS types, the rules'
/// exit and JSON helpers, and TOML for the lockfiles. None is an HTTP client.
const NEW_PACKAGES_CRATES: [&str; 4] = [
    "mintswarm_config",
    "mintswarm_domain",
    "mintswarm_rules",
    "toml",
];

/// The further std modules `new_packages.rs` may name, for its report file and its arguments.
const NEW_PACKAGES_STD_MODULES: [&str; 4] = ["ffi", "fs", "io", "path"];

/// The further runner modules `new_packages.rs` may name: its argument parser, the atomic
/// writer and the project setup helpers, which load the project config through the git store.
const NEW_PACKAGES_MODULES: [&str; 3] = ["plan_args", "atomic_write", "project_setup"];

/// The further crates `archive.rs` may name: base64 and the digests for integrity, Unicode case
/// and normalisation for path collisions, and gzip for the archives. None is an HTTP client.
const ARCHIVE_CRATES: [&str; 5] = [
    "base64",
    "sha2",
    "unicase",
    "unicode_normalization",
    "flate2",
];

/// The further names `archive.rs` may use as a path root: the base64 module it imports.
const ARCHIVE_MODULES: [&str; 1] = ["alphabet"];

/// The types `archive.rs` names whose names equal one of its crates' keys in another case.
const ARCHIVE_TYPES: [&str; 1] = ["UniCase"];

/// The one source read `archive/tests/mod.rs` may make: the module it tests.
const ARCHIVE_TESTS_INCLUDE: &str = "include_str!(\"../../archive.rs\")";

/// The further crates `archive/tests/mod.rs` may name, to build and digest its sample archives.
const ARCHIVE_TESTS_CRATES: [&str; 3] = ["base64", "flate2", "sha2"];

/// The further std module the archive reader and its tests may name, for their readers and
/// writers.
const ARCHIVE_STD_MODULES: [&str; 1] = ["io"];

/// The further crates the prefetch sources may name: the rules' exit and JSON helpers, TOML for
/// `Cargo.toml`, the digests for the copied files and the combining marks for Python's word
/// characters. None is an HTTP client.
const PREFETCH_CRATES: [&str; 4] = ["mintswarm_rules", "toml", "sha2", "unicode_normalization"];

/// The further std modules the prefetch sources and their tests may name, for the output
/// directory and the arguments.
const PREFETCH_STD_MODULES: [&str; 4] = ["ffi", "fs", "io", "path"];

/// The std paths, after `std::`, the prefetch sources and their tests may name beside their std
/// modules: the Unix file modes and symlinks, and nothing else of `std::os`, whose `unix::net`
/// holds sockets.
const PREFETCH_STD_PATHS: [&str; 1] = ["os::unix::fs"];

/// The further runner modules the prefetch sources may name: the argument parser and the atomic
/// writer.
const PREFETCH_MODULES: [&str; 2] = ["plan_args", "atomic_write"];

/// The `crate::` paths outside `crate::tool::dependencies::` that the prefetch sources may name.
const PREFETCH_CRATE_PATHS: [&str; 2] = ["tool::atomic_write", "tool::plan_args::"];

/// The further crates the prefetch tests may name, for their temporary directories and their
/// sample archives.
const PREFETCH_TESTS_CRATES: [&str; 4] = ["tempfile", "flate2", "sha2", "base64"];

/// The further crates the screen sources may name: the rules' exit helpers and footprint reader,
/// the domain's calendar dates, the config's YAML reader for `pnpm-lock.yaml` and TOML for
/// `Cargo.lock`. None is an HTTP client.
const SCREEN_CRATES: [&str; 4] = [
    "mintswarm_rules",
    "mintswarm_domain",
    "mintswarm_config",
    "toml",
];

/// The further std modules the screen sources and their tests may name, for the output directory,
/// the metadata files and the arguments.
const SCREEN_STD_MODULES: [&str; 4] = ["ffi", "fs", "io", "path"];

/// The further names the screen sources may use as a path root: the argument parser and the
/// screen's own four modules.
const SCREEN_MODULES: [&str; 5] = ["plan_args", "record", "review", "plan", "registry"];

/// The `crate::` paths outside `crate::tool::dependencies::` that the screen sources may name.
const SCREEN_CRATE_PATHS: [&str; 1] = ["tool::plan_args::"];

/// The further crate the screen tests may name beside the screen sources' crates, for their
/// temporary directories.
const SCREEN_TESTS_CRATES: [&str; 1] = ["tempfile"];

/// The std paths, after `std::`, the screen tests may name beside their std modules: the Unix
/// symlinks and file modes, and nothing else of `std::os`.
const SCREEN_TESTS_STD_PATHS: [&str; 1] = ["os::unix::fs"];

/// The `crate::` paths outside `crate::tool::dependencies::` that `new_packages.rs` may name:
/// the git store, the atomic writer, the argument parser and the project setup helpers, none of
/// which builds an HTTP client or runs a process other than git.
const NEW_PACKAGES_CRATE_PATHS: [&str; 4] = [
    "exec::git::",
    "tool::atomic_write",
    "tool::plan_args::",
    "tool::project_setup::",
];

/// The text no scanned file but the transport's tests may hold: a process, the dogfood tree, or
/// source pulled in from outside the tree. The archive tests are checked on their comment- and
/// string-free copy, so only their comments and string data are lifted, and one
/// `include_str!("../../archive.rs")`, of the module they test, is exempt when it appears once
/// as code.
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
    /// `dependencies/new_packages.rs`, which reads lockfiles from git and writes its report, and
    /// has an allowlist of its own for that.
    NewPackages,
    /// `dependencies/archive.rs`, the streaming tarball reader, with an allowlist of its own for
    /// its decoding, digest and decompression crates.
    Archive,
    /// `dependencies/prefetch.rs`, `dependencies/prefetch/registry.rs` and
    /// `dependencies/prefetch/select.rs`, the prefetch tool, with an allowlist of their own for
    /// the output directory, `Cargo.toml` and the scanners. Their needles run on the raw text.
    Prefetch,
    /// `dependencies/prefetch/tests/mod.rs`, whose strings hold sample Rust and JS text. Its
    /// needles and path rules run on its comment- and string-free copy, with no include exempt,
    /// so the same text written as code still fails.
    PrefetchTests,
    /// `dependencies/screen.rs`, `dependencies/screen/record.rs`,
    /// `dependencies/screen/review.rs`, `dependencies/screen/plan.rs` and
    /// `dependencies/screen/registry.rs`, the screen tool, with an allowlist of their own for the
    /// output directory, the metadata files, the plan's footprint, the lockfiles, the calendar
    /// dates and the arguments. Their needles run on the raw text.
    Screen,
    /// `dependencies/screen/tests/mod.rs` and `dependencies/screen/plan/tests/mod.rs`, whose
    /// strings hold sample registry metadata. Their needles and path rules run on their comment-
    /// and string-free copy, with no include exempt.
    ScreenTests,
    /// `dependencies/archive/tests/mod.rs`, whose own scan of `archive.rs` names processes, the
    /// file system and the dogfood tree as data. Its needles and path rules run on its comment-
    /// and string-free copy, so they lift only what its comments and string literals hold, and
    /// exactly one `include_str!("../../archive.rs")` is exempt, decided on its lexed text with
    /// strings kept, where it must appear once as code; every other `include_str!`,
    /// `include!`, `include_bytes!`, `#[path`, `Command`, `process::` or `dogfood` in its code
    /// still fails.
    ArchiveTests,
    /// Any other file of the tree.
    Other,
}

/// One broken rule.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Violation {
    /// The lexer could not finish: an unterminated literal or comment.
    Unterminated,
    /// The text starts with `#!` not followed at once by `[`: a shebang line, which rustc skips
    /// but the lexer would read as code, or anything the scan does not try to tell from one.
    Shebang,
    /// The text starts with a byte order mark, which the scan does not read past.
    Bom,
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
    lex_code(text, true, None).map(|(code, _)| code)
}

/// `text` as [`strip_comments`] gives it, but with every string literal, raw or not, left as
/// `""`, so the text a test names as data is not read as paths.
fn strip_comments_and_strings(text: &str) -> Option<String> {
    lex_code(text, false, None).map(|(code, _)| code)
}

/// The archive tests' text with comments removed and strings kept, and with
/// [`ARCHIVE_TESTS_INCLUDE`] replaced by a space when it appears exactly once as code: starting
/// a token, after no identifier character, `#` or `'`, and outside every literal and comment.
/// Otherwise nothing is replaced, so the include fails the needles. `None` when a literal or a
/// block comment is unterminated.
fn exempt_archive_include(text: &str) -> Option<String> {
    let (exempted, count) = lex_code(text, true, Some(ARCHIVE_TESTS_INCLUDE))?;
    if count == 1 {
        Some(exempted)
    } else {
        strip_comments(text)
    }
}

/// Whether a non-empty `exempt` starts a code token at `chars[at]`: it follows no identifier
/// character, `#` or `'`.
fn exempt_starts(chars: &[char], at: usize, exempt: &[char]) -> bool {
    let before = at.checked_sub(1).map(|back| chars[back]);
    let token_start = !before.is_some_and(|c| ident(c) || c == '#' || c == '\'');
    !exempt.is_empty() && token_start && chars[at..].starts_with(exempt)
}

/// `text` with every comment removed, a block comment leaving one space, and string literals
/// copied when `strings` is set or left as `""` when not. Each occurrence of `exempt` that
/// starts a code token is replaced by a space, and the count of them is returned beside the
/// text. `None` when a literal or a block comment is unterminated.
fn lex_code(text: &str, strings: bool, exempt: Option<&str>) -> Option<(String, usize)> {
    let exempt: Vec<char> = exempt
        .map(|exempt| exempt.chars().collect())
        .unwrap_or_default();
    let mut exempted = 0;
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
            if strings {
                out.extend(&chars[i..end?]);
            } else {
                out.push_str("\"\"");
            }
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
            if strings {
                out.extend(&chars[start..i]);
            } else {
                out.push_str("\"\"");
            }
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
        } else if exempt_starts(&chars, i, &exempt) {
            out.push(' ');
            i += exempt.len();
            exempted += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    Some((out, exempted))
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
    if text.starts_with('\u{feff}') {
        found.push(Violation::Bom);
    }
    if text.starts_with("#!") && !text.starts_with("#![") {
        found.push(Violation::Shebang);
    }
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
    // The archive tests read the module they test once, in exactly this form. The exemption is
    // decided on the lexed text, strings kept, where the include must appear exactly once as
    // code; it is replaced there by a space, and only then are the strings blanked.
    let lexed = if kind == Kind::ArchiveTests {
        exempt_archive_include(text).and_then(|code| strip_comments_and_strings(&code))
    } else if matches!(kind, Kind::PrefetchTests | Kind::ScreenTests) {
        strip_comments_and_strings(text)
    } else {
        strip_comments(text)
    };
    let Some(code) = lexed else {
        found.push(Violation::Unterminated);
        return found;
    };
    for needle in NEEDLES {
        // `dependencies.rs` names the scripts its tools port in its doc, so its `dogfood` needle
        // runs on the comment-free copy; the archive, prefetch and screen tests' needles run on
        // the comment- and string-free copy.
        let checked = if matches!(
            kind,
            Kind::ArchiveTests | Kind::PrefetchTests | Kind::ScreenTests
        ) || (kind == Kind::Root && needle == "dogfood")
        {
            &code
        } else {
            text
        };
        if checked.contains(needle) {
            found.push(Violation::Needle(needle));
        }
    }
    let code = join_paths(&code);
    let transport = kind == Kind::Transport;
    let new_packages = kind == Kind::NewPackages;
    let archive = kind == Kind::Archive;
    let archive_tests = kind == Kind::ArchiveTests;
    let prefetch = kind == Kind::Prefetch;
    let prefetch_tests = kind == Kind::PrefetchTests;
    let screen = kind == Kind::Screen;
    let screen_tests = kind == Kind::ScreenTests;
    let std_module = |name: &str| {
        STD_MODULES.contains(&name)
            || (transport && TRANSPORT_STD_MODULES.contains(&name))
            || (new_packages && NEW_PACKAGES_STD_MODULES.contains(&name))
            || ((archive || archive_tests) && ARCHIVE_STD_MODULES.contains(&name))
            || ((prefetch || prefetch_tests) && PREFETCH_STD_MODULES.contains(&name))
            || ((screen || screen_tests) && SCREEN_STD_MODULES.contains(&name))
    };
    let allowed_crate = |name: &str| {
        BASE_CRATES.contains(&name)
            || (transport && TRANSPORT_CRATES.contains(&name))
            || (new_packages && NEW_PACKAGES_CRATES.contains(&name))
            || (archive && ARCHIVE_CRATES.contains(&name))
            || (archive_tests && ARCHIVE_TESTS_CRATES.contains(&name))
            || (prefetch && PREFETCH_CRATES.contains(&name))
            || (prefetch_tests && PREFETCH_TESTS_CRATES.contains(&name))
            || ((screen || screen_tests) && SCREEN_CRATES.contains(&name))
            || (screen_tests && SCREEN_TESTS_CRATES.contains(&name))
    };
    let root = |name: &str| {
        BASE_ROOTS.contains(&name)
            || PRIMITIVES.contains(&name)
            || std_module(name)
            || allowed_crate(name)
            || (new_packages && NEW_PACKAGES_MODULES.contains(&name))
            || (archive && ARCHIVE_MODULES.contains(&name))
            || (prefetch && PREFETCH_MODULES.contains(&name))
            || (screen && SCREEN_MODULES.contains(&name))
    };
    for (at, before, name) in segments(&code) {
        let lower = name.to_lowercase();
        let allowed_type = archive && ARCHIVE_TYPES.contains(&name.as_str());
        if dependencies.contains(&lower) && !allowed_crate(&name) && !allowed_type {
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
            // A std path allowed whole, ending at a segment boundary.
            let whole = |paths: &[&str]| {
                paths.iter().any(|path| {
                    rest.strip_prefix(path)
                        .is_some_and(|tail| !tail.starts_with(ident))
                })
            };
            let std_path = ((prefetch || prefetch_tests) && whole(&PREFETCH_STD_PATHS))
                || (screen_tests && whole(&SCREEN_TESTS_STD_PATHS));
            if !second.is_empty() && !std_module(&second) && !std_path {
                found.push(Violation::StdModule(second));
            }
        }
        let crate_path = rest.starts_with("tool::dependencies::")
            || (new_packages
                && NEW_PACKAGES_CRATE_PATHS
                    .iter()
                    .any(|path| rest.starts_with(path)))
            || (prefetch
                && PREFETCH_CRATE_PATHS
                    .iter()
                    .any(|path| rest.starts_with(path)))
            || (screen && SCREEN_CRATE_PATHS.iter().any(|path| rest.starts_with(path)));
        if name == "crate" && !crate_path {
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
    } else if relative == Path::new("dependencies/new_packages.rs") {
        Kind::NewPackages
    } else if relative == Path::new("dependencies/archive.rs") {
        Kind::Archive
    } else if relative == Path::new("dependencies/archive/tests/mod.rs") {
        Kind::ArchiveTests
    } else if [
        "dependencies/prefetch.rs",
        "dependencies/prefetch/registry.rs",
        "dependencies/prefetch/select.rs",
    ]
    .iter()
    .any(|path| relative == Path::new(path))
    {
        Kind::Prefetch
    } else if relative == Path::new("dependencies/prefetch/tests/mod.rs") {
        Kind::PrefetchTests
    } else if [
        "dependencies/screen.rs",
        "dependencies/screen/record.rs",
        "dependencies/screen/review.rs",
        "dependencies/screen/plan.rs",
        "dependencies/screen/registry.rs",
    ]
    .iter()
    .any(|path| relative == Path::new(path))
    {
        Kind::Screen
    } else if [
        "dependencies/screen/tests/mod.rs",
        "dependencies/screen/plan/tests/mod.rs",
    ]
    .iter()
    .any(|path| relative == Path::new(path))
    {
        Kind::ScreenTests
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
}

/// The entries of every dependency table of the manifest `text`: `[dependencies]`,
/// `[dev-dependencies]` and `[build-dependencies]`, the `[target.*]` ones included.
fn dependency_entries(text: &str) -> Vec<Entry> {
    let manifest: toml::Table = text.parse().unwrap();
    let mut scopes = vec![&manifest];
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        scopes.extend(targets.values().filter_map(toml::Value::as_table));
    }
    let mut entries = Vec::new();
    for scope in scopes {
        for name in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(table) = scope.get(name).and_then(toml::Value::as_table) {
                entries.extend(table.iter().map(|(key, value)| Entry {
                    key: key.replace('-', "_").to_lowercase(),
                    renamed: value.get("package").is_some(),
                }));
            }
        }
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

/// The dependency keys of the manifest `text`.
fn dependency_keys(text: &str) -> Vec<String> {
    keys_where(text, |_| true)
}

/// The keys of the manifest `text` that rename their package.
fn renamed_keys(text: &str) -> Vec<String> {
    keys_where(text, |entry| entry.renamed)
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
    for expected in [
        "dependencies/transport.rs",
        "dependencies/advisories.rs",
        "dependencies/new_packages.rs",
        "dependencies/archive.rs",
        "dependencies/archive/members.rs",
        "dependencies/archive/tests/mod.rs",
        "dependencies/prefetch.rs",
        "dependencies/prefetch/registry.rs",
        "dependencies/prefetch/select.rs",
        "dependencies/prefetch/tests/mod.rs",
        "dependencies/screen.rs",
        "dependencies/screen/record.rs",
        "dependencies/screen/review.rs",
        "dependencies/screen/tests/mod.rs",
        "dependencies/screen/plan.rs",
        "dependencies/screen/registry.rs",
        "dependencies/screen/plan/tests/mod.rs",
    ] {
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
    let renamed = renamed_keys(&manifest);
    for name in BASE_CRATES
        .iter()
        .chain(&TRANSPORT_CRATES)
        .chain(&NEW_PACKAGES_CRATES)
        .chain(&ARCHIVE_CRATES)
        .chain(&ARCHIVE_TESTS_CRATES)
        .chain(&PREFETCH_CRATES)
        .chain(&PREFETCH_TESTS_CRATES)
        .chain(&SCREEN_CRATES)
        .chain(&SCREEN_TESTS_CRATES)
    {
        let name = (*name).to_owned();
        assert!(!renamed.contains(&name), "{name} renames its package");
    }
    let mut failures = Vec::new();
    for (path, relative) in paths.iter().zip(&relative) {
        let text = std::fs::read_to_string(path).unwrap();
        let found = violations(&text, kind_of(relative), &dependencies);
        if !found.is_empty() {
            failures.push(format!("{}: {found:?}", relative.display()));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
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
            "use reqwest::Client;",
            Kind::NewPackages,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "use mintswarm_github::Client;",
            Kind::NewPackages,
            Violation::Root("mintswarm_github".to_owned()),
        ),
        (
            "let p = std::net::TcpStream::connect(a);",
            Kind::NewPackages,
            Violation::StdModule("net".to_owned()),
        ),
        (
            "crate::tool::tracker::reads()",
            Kind::NewPackages,
            Violation::CratePath,
        ),
        (
            "let x = \"dogfood\";",
            Kind::Root,
            Violation::Needle("dogfood"),
        ),
        (
            "use reqwest::Client;",
            Kind::Archive,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let f = std::fs::read(p);",
            Kind::Archive,
            Violation::StdModule("fs".to_owned()),
        ),
        (
            "let c = std::process::Command::new(\"x\");",
            Kind::Archive,
            Violation::Needle("Command"),
        ),
        (
            "use tar::Archive; use reqwest::Client;",
            Kind::ArchiveTests,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "use tar::Archive;",
            Kind::ArchiveTests,
            Violation::Root("tar".to_owned()),
        ),
        (
            "include!(\"../tracker.rs\");",
            Kind::ArchiveTests,
            Violation::Needle("include!"),
        ),
        (
            "#[path = \"../tracker.rs\"] mod x;",
            Kind::ArchiveTests,
            Violation::Needle("#[path"),
        ),
        (
            "let a = include_bytes!(\"../x\");",
            Kind::ArchiveTests,
            Violation::Needle("include_bytes"),
        ),
        (
            "let a = include_str!(\"../../archive.rs\"); \
             let b = include_str!(\"../../archive.rs\");",
            Kind::ArchiveTests,
            Violation::Needle("include_str"),
        ),
        (
            "macro_rules! keep { (/ $a:tt $b:tt $c:tt / $($rest:tt)*) => { $($rest)* }; } \
             keep! { /include_str!(\"../../archive.rs\")/ include!(\"../../../exec/client.rs\"); }",
            Kind::ArchiveTests,
            Violation::Needle("include!"),
        ),
        (
            "macro_rules! keep { (/ $a:tt $b:tt $c:tt * $($rest:tt)*) => { $($rest)* }; } \
             keep! { /include_str!(\"../../archive.rs\")* include!(\"../../../exec/client.rs\"); }",
            Kind::ArchiveTests,
            Violation::Needle("include!"),
        ),
        (
            "macro_rules! keep { ($a:tt $b:tt $c:tt $d:tt $($rest:tt)*) => { $($rest)* }; } \
             keep! { r#include_str!(\"../../archive.rs\")\"x\" \
             include!(\"../../../exec/client.rs\"); const _: &str = \"#\"; } // \"",
            Kind::ArchiveTests,
            Violation::Needle("include!"),
        ),
        (
            "macro_rules! keep { ($a:tt $b:tt $c:tt $d:tt $($rest:tt)*) => { $($rest)* }; } \
             fn f() -> char { keep! { 'include_str!(\"../../archive.rs\")'\"' \
             include!(\"../../../exec/client.rs\"); '\"' } }",
            Kind::ArchiveTests,
            Violation::Needle("include!"),
        ),
        (
            "macro_rules! keep { ($a:tt $b:tt $c:tt $d:tt $($rest:tt)*) => { $($rest)* }; } \
             fn f() -> u8 { keep! { 'include_str!(\"../../archive.rs\")'\"' \
             Command::new(\"sh\"); b'\"' } }",
            Kind::ArchiveTests,
            Violation::Needle("Command"),
        ),
        (
            "let s = r#\"include_str!(\"../../archive.rs\")\"#; include!(\"x.rs\");",
            Kind::ArchiveTests,
            Violation::Needle("include!"),
        ),
        (
            "#!/x \"\nlet c = Command::new(\"sh\");\n// \"",
            Kind::ArchiveTests,
            Violation::Shebang,
        ),
        (
            "#!/usr/bin/env rust\nuse std::fmt;",
            Kind::Other,
            Violation::Shebang,
        ),
        (
            "#! /* an inner attribute after a comment */\n[allow(dead_code)]\nuse std::fmt;",
            Kind::Other,
            Violation::Shebang,
        ),
        (
            "#! /** x */ [ \"\nlet c = Command::new(\"sh\");\n// \"",
            Kind::ArchiveTests,
            Violation::Shebang,
        ),
        (
            "\u{feff}#!/x \"\nlet c = Command::new(\"sh\");\n// \"",
            Kind::ArchiveTests,
            Violation::Bom,
        ),
        (
            "#!\u{a0}[ \"\nlet c = Command::new(\"sh\");\n// \"",
            Kind::ArchiveTests,
            Violation::Shebang,
        ),
        (
            "let a = include_str!(\"../../transport.rs\");",
            Kind::ArchiveTests,
            Violation::Needle("include_str"),
        ),
        (
            "let c = Command::new(\"git\");",
            Kind::ArchiveTests,
            Violation::Needle("Command"),
        ),
        (
            "let s = std::process::id();",
            Kind::ArchiveTests,
            Violation::StdModule("process".to_owned()),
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
            "let c = reqwest::Client::new();",
            Kind::Prefetch,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let c = std::process::Command::new(\"yq\");",
            Kind::Prefetch,
            Violation::Needle("Command"),
        ),
        (
            "let c = std::process::Command::new(\"yq\");",
            Kind::Prefetch,
            Violation::StdModule("process".to_owned()),
        ),
        (
            "let v = std::env::var(\"X\");",
            Kind::Prefetch,
            Violation::StdModule("env".to_owned()),
        ),
        (
            "let s = std::net::TcpStream::connect(a);",
            Kind::Prefetch,
            Violation::StdModule("net".to_owned()),
        ),
        (
            "let p = \"../../dogfood/x.py\";",
            Kind::Prefetch,
            Violation::Needle("dogfood"),
        ),
        (
            "/// Reads `include_str!(\"x\")`.\nfn f() {}",
            Kind::Prefetch,
            Violation::Needle("include_str"),
        ),
        (
            "crate::tool::tracker::reads()",
            Kind::Prefetch,
            Violation::CratePath,
        ),
        (
            "let s = std::os::unix::net::UnixStream::connect(p);",
            Kind::Prefetch,
            Violation::StdModule("os".to_owned()),
        ),
        (
            "use std::os::unix::{fs::PermissionsExt, net::UnixStream};",
            Kind::Prefetch,
            Violation::StdModule("os".to_owned()),
        ),
        (
            "let p = std::os::unix::fsx::f();",
            Kind::Prefetch,
            Violation::StdModule("os".to_owned()),
        ),
        (
            "let l = std::os::unix::net::UnixListener::bind(p);",
            Kind::PrefetchTests,
            Violation::StdModule("os".to_owned()),
        ),
        (
            "let l = std::net::TcpListener::bind(a);",
            Kind::PrefetchTests,
            Violation::StdModule("net".to_owned()),
        ),
        (
            "let c = Command::new(\"sh\");",
            Kind::PrefetchTests,
            Violation::Needle("Command"),
        ),
        (
            "include!(\"x.rs\");",
            Kind::PrefetchTests,
            Violation::Needle("include!"),
        ),
        (
            "use reqwest::Client;",
            Kind::PrefetchTests,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let c = reqwest::Client::new();",
            Kind::Screen,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "use reqwest::blocking::get;",
            Kind::Screen,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let c = std::process::Command::new(\"python3\");",
            Kind::Screen,
            Violation::Needle("Command"),
        ),
        (
            "let c = std::process::Command::new(\"python3\");",
            Kind::Screen,
            Violation::StdModule("process".to_owned()),
        ),
        (
            "let v = std::env::var(\"SSL_CERT_FILE\");",
            Kind::Screen,
            Violation::StdModule("env".to_owned()),
        ),
        (
            "let s = std::net::TcpStream::connect(a);",
            Kind::Screen,
            Violation::StdModule("net".to_owned()),
        ),
        (
            "let p = \"../../dogfood/dependencies/screen.py\";",
            Kind::Screen,
            Violation::Needle("dogfood"),
        ),
        (
            "let names = crate::popular_names::embedded();",
            Kind::Screen,
            Violation::CratePath,
        ),
        (
            "crate::tool::atomic_write::write(p, b)",
            Kind::Screen,
            Violation::CratePath,
        ),
        (
            "std::os::unix::fs::symlink(a, b)",
            Kind::Screen,
            Violation::StdModule("os".to_owned()),
        ),
        (
            "let n = prefetch::load(p, s);",
            Kind::Screen,
            Violation::Root("prefetch".to_owned()),
        ),
        (
            "use reqwest::Client;",
            Kind::ScreenTests,
            Violation::Root("reqwest".to_owned()),
        ),
        (
            "let c = Command::new(\"sh\");",
            Kind::ScreenTests,
            Violation::Needle("Command"),
        ),
        (
            "let s = std::os::unix::net::UnixStream::connect(p);",
            Kind::ScreenTests,
            Violation::StdModule("os".to_owned()),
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
"#;
    assert_eq!(renamed_keys(manifest), vec!["serde", "tokio"]);
}

#[test]
fn the_scanner_passes_what_stays_inside() {
    let passed = [
        "use std::collections::BTreeMap;\nuse serde_json::Value;\n\
         use super::transport::Transport;\n\
         fn f(x: Vec<u8>) -> Vec<u8> { x.into_iter().collect::<Vec<_>>() }",
        "let u = \"https://api.osv.dev/v1/querybatch\"; super::transport::Method::Get",
        "let a = '\"'; let b = '/'; let c = super::transport::QUERYBATCH;",
        "#![allow(dead_code)]\nuse std::fmt;",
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
    let data = "let needles = [\"std::process\", \"Command\", \
                concat!(\".mintswarm\", \"/dogfood\")]; use flate2::Compression; \
                let sources = [include_str!(\"../../archive.rs\")];";
    let found = violations(data, Kind::ArchiveTests, &sample_dependencies());
    assert!(found.is_empty(), "{found:?}");
    let prefetch = "use std::os::unix::fs::PermissionsExt;\n\
                    use crate::tool::atomic_write;\n\
                    use crate::tool::plan_args::{self, Spec};\n\
                    fn f(t: &str) -> Option<toml::Value> { toml::from_str(t).ok() }\n\
                    fn g(c: char) -> bool { unicode_normalization::char::is_combining_mark(c) }\n\
                    fn h(p: &std::path::Path) -> std::io::Result<()> { \
                    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644)) }";
    let found = violations(prefetch, Kind::Prefetch, &sample_dependencies());
    assert!(found.is_empty(), "{found:?}");
    let prefetch_tests = "let samples = [\"include!(\\\"x.rs\\\")\", \
                          \"#[path = \\\"y.rs\\\"] mod y;\"]; \
                          let dir = tempfile::tempdir().unwrap(); use flate2::Compression; \
                          std::os::unix::fs::symlink(a, b).unwrap();";
    let found = violations(prefetch_tests, Kind::PrefetchTests, &sample_dependencies());
    assert!(found.is_empty(), "{found:?}");
    let screen = "use crate::tool::plan_args::{self, Spec};\n\
                  use mintswarm_domain::time::days_from_civil;\n\
                  use mintswarm_rules::exit::Outcome;\n\
                  fn f(p: &std::path::Path) -> std::io::Result<std::fs::Metadata> { \
                  std::fs::symlink_metadata(p) }\n\
                  fn g(a: &[std::ffi::OsString]) { let _ = plan_args::parse(a, &SPEC); }\n\
                  fn h(t: &str) -> Option<toml::Table> { t.parse().ok() }\n\
                  fn i(t: &str) -> bool { mintswarm_config::parse_yaml(t).is_ok() }";
    let found = violations(screen, Kind::Screen, &sample_dependencies());
    assert!(found.is_empty(), "{found:?}");
    let screen_tests = "let samples = [\"Command::new(\\\"sh\\\")\", \"dogfood\"]; \
                        let dir = tempfile::tempdir().unwrap(); \
                        std::os::unix::fs::symlink(a, b).unwrap(); \
                        let today = mintswarm_domain::time::days_from_civil(2026, 12, 1);";
    let found = violations(screen_tests, Kind::ScreenTests, &sample_dependencies());
    assert!(found.is_empty(), "{found:?}");
}
