//! Path globs: what they match, what is refused, the canonical form and inclusion.

#![cfg(test)]

use mintswarm_domain::permissions::{BadMatcher, PathGlob, WorktreePath};

fn glob(text: &str) -> PathGlob {
    PathGlob::parse(text).unwrap_or_else(|reason| panic!("{text:?}: {reason}"))
}

fn matches(text: &str, path: &str) -> bool {
    let path = WorktreePath::parse(path).unwrap_or_else(|| panic!("{path:?} is normalised"));
    glob(text).matches(&path)
}

#[test]
fn globs_match_whole_paths() {
    for (text, matched, unmatched) in [
        (
            "src/**",
            vec!["src", "src/a", "src/a/b.rs", "src/.env"],
            vec!["", "srcs", "a/src", "a/src/b"],
        ),
        (
            "**/.env",
            vec![".env", "a/.env", "a/b/.env"],
            vec!["env", "a.env", ".env/a", ".envrc"],
        ),
        ("**", vec!["", "a", ".a/b"], vec![]),
        ("*", vec!["a", ".a"], vec!["", "a/b"]),
        (
            "a/**/b",
            vec!["a/b", "a/x/b", "a/x/y/b"],
            vec!["a", "ab", "a/xb"],
        ),
        ("a?c", vec!["abc", "a.c", "aéc"], vec!["ac", "a/c", "abbc"]),
        (
            "src/*.rs",
            vec!["src/a.rs", "src/.rs"],
            vec!["src/a/b.rs", "src/a.rs/b", "src/a.rsx"],
        ),
        (
            "**/a/**",
            vec!["a", "x/a", "a/x", "a/a"],
            vec!["", "x", "xa/y"],
        ),
        ("a/b", vec!["a/b"], vec!["a", "a/b/c", "A/b"]),
        ("*a*b", vec!["ab", "xaxb", "aab"], vec!["ba", "abx"]),
    ] {
        for path in matched {
            assert!(matches(text, path), "{text:?} matches {path:?}");
        }
        for path in unmatched {
            assert!(!matches(text, path), "{text:?} does not match {path:?}");
        }
    }
}

#[test]
fn text_outside_the_glob_language_is_refused() {
    use BadMatcher as B;

    for (text, reason) in [
        ("src/[a]", B::Class),
        ("src/{a,b}", B::Braces),
        ("../x", B::DotSegment),
        ("a/../b", B::DotSegment),
        ("a/..", B::DotSegment),
        ("./a", B::DotSegment),
        ("/etc", B::AbsolutePath),
        ("/", B::AbsolutePath),
        ("", B::Empty),
        ("a//b", B::EmptySegment),
        ("a/", B::EmptySegment),
        ("a**", B::PartialDoubleStar),
        ("***", B::PartialDoubleStar),
        ("a/**.rs", B::PartialDoubleStar),
        ("a\\*", B::Backslash),
        ("a\0b", B::ControlCharacter),
        ("src/**\r", B::ControlCharacter),
        ("a\nb", B::ControlCharacter),
        ("a\tb", B::ControlCharacter),
    ] {
        assert_eq!(PathGlob::parse(text), Err(reason), "{text:?}");
    }
}

#[test]
fn only_normalised_relative_paths_are_worktree_paths() {
    for path in ["./.env", "a//b", "a/../b", "/a", "a/", "/", ".", ".."] {
        assert_eq!(WorktreePath::parse(path), None, "{path:?}");
    }
    for path in ["", ".env", "a/b", "a/...", " "] {
        let read = WorktreePath::parse(path).map(|path| path.as_str().to_owned());
        assert_eq!(read.as_deref(), Some(path));
    }
}

#[test]
fn repeated_double_stars_collapse() {
    for (text, canonical) in [
        ("a/**/**/b", "a/**/b"),
        ("**/**", "**"),
        ("**/**/**/a/**", "**/a/**"),
        ("a/*/b", "a/*/b"),
    ] {
        assert_eq!(glob(text).to_string(), canonical);
        assert_eq!(glob(text), glob(canonical));
    }
}

#[test]
fn inclusion_is_decided_on_the_languages() {
    for (wide, narrow, back) in [
        ("src/**", "src/a/*.rs", false),
        ("src/**", "src", false),
        ("**", "*", false),
        ("*", "?*", true),
        ("*", "a", false),
        ("**/.env", "a/.env", false),
        ("**", "**/*", false),
        ("**/a/**", "a/**/a", false),
        ("*a*", "*ab", false),
        ("a/**/b", "a/b", false),
        ("?*?", "*??", true),
        ("**/*", "*/**", true),
    ] {
        assert!(glob(wide).covers(&glob(narrow)), "{wide:?} over {narrow:?}");
        assert_eq!(
            glob(narrow).covers(&glob(wide)),
            back,
            "{narrow:?} over {wide:?}"
        );
    }
    for (one, other) in [("a*", "*a"), ("src/*", "src/*/x"), ("a", "b"), ("?", "??")] {
        assert!(!glob(one).covers(&glob(other)), "{one:?} over {other:?}");
        assert!(!glob(other).covers(&glob(one)), "{other:?} over {one:?}");
    }
}

#[test]
fn inclusion_agrees_with_the_paths_the_globs_match() {
    let globs = [
        "**", "*", "?", "a", "b", "a/**", "**/a", "**/a/**", "*/a", "a/*", "*/*", "**/*", "a*",
        "*a", "?a", "a?", "*a*", "a/**/b", "a/*/b", "*b/**", "??", "?*",
    ]
    .map(glob);
    // Every path of up to three segments of up to two characters from `a`, `b` and `x`.
    let mut segments: Vec<String> = ["a", "b", "x"].map(str::to_owned).to_vec();
    for first in ["a", "b", "x"] {
        segments.extend(["a", "b", "x"].map(|second| format!("{first}{second}")));
    }
    let mut paths = vec![String::new()];
    let mut last = segments.clone();
    for _ in 0..3 {
        paths.extend(last.iter().cloned());
        last = last
            .iter()
            .flat_map(|path| {
                segments
                    .iter()
                    .map(move |segment| format!("{path}/{segment}"))
            })
            .collect();
    }
    let paths: Vec<WorktreePath> = paths
        .iter()
        .filter_map(|path| WorktreePath::parse(path))
        .collect();
    let matched: Vec<Vec<bool>> = globs
        .iter()
        .map(|glob| paths.iter().map(|path| glob.matches(path)).collect())
        .collect();
    for (wide, wide_matched) in globs.iter().zip(&matched) {
        for (narrow, narrow_matched) in globs.iter().zip(&matched) {
            let included = wide_matched
                .iter()
                .zip(narrow_matched)
                .all(|(wide, narrow)| *wide || !narrow);
            assert_eq!(wide.covers(narrow), included, "{wide} over {narrow}");
        }
    }
}

#[test]
fn inclusion_past_the_state_limit_is_not_covered() {
    let pair = |marks: usize| {
        let marks = "?".repeat(marks);
        (glob(&format!("*a{marks}")), glob(&format!("*aa{marks}")))
    };
    let (wide, narrow) = pair(4);
    assert!(wide.covers(&narrow));
    let (wide, narrow) = pair(30);
    assert!(!wide.covers(&narrow), "only the limit answers so");
    assert!(wide.covers(&wide.clone()));
}
