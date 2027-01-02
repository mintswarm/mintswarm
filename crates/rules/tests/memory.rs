//! A memory's layout and its output check, in process: the path for each scope, the file written
//! and parsed back, the files that do not parse, and one test for each rule of the check's table,
//! with the refusals that never quote what matched and the clean memories that pass.
//!
//! Every secret-shaped fixture is built at run time from pieces, so no token, key id or key block
//! sits in the source.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::memory::{Created, Memory, Provenance, Scope};
use mintswarm_rules::memory::check::{Reason, Refusal, check, rules};
use mintswarm_rules::memory::{
    MemoryParseError, parse, path_for, scope_path_matches, slug_from_title, write,
};

/// `2026-12-07T10:00:00Z`.
const CREATED: u64 = 1_796_637_600;

fn scopes() -> [Scope; 3] {
    [
        Scope::Project,
        Scope::Stage("plan".to_owned()),
        Scope::Component("runner".to_owned()),
    ]
}

fn provenances() -> [Provenance; 2] {
    [
        Provenance::Session,
        Provenance::Job {
            job: "j-42".to_owned(),
            step: "implement".to_owned(),
            pin: "0123abcd".to_owned(),
        },
    ]
}

/// A memory of `scope` that breaks no rule.
fn clean_memory(scope: Scope) -> Memory {
    Memory {
        title: "Run the runner's tests with nextest".to_owned(),
        applies_when: Some("a stage runs the runner's tests".to_owned()),
        scope,
        paths: vec!["crates/runner/tests/memory.rs".to_owned()],
        evidence: Some("cargo test and/or nextest; see https://nexte.st/docs/x".to_owned()),
        provenance: Provenance::Session,
        created: Created::from_unix_seconds(CREATED).expect("a four-digit year"),
        body: "Use `cargo nextest run -p mintswarm-runner`.\n".to_owned(),
    }
}

/// The path a memory of `scope` is checked at.
fn path_of(memory: &Memory) -> String {
    path_for(&memory.scope, "use-nextest")
}

/// The check of `memory` at its own path.
fn check_at_own_path(memory: &Memory) -> Result<(), Refusal> {
    check(memory, &path_of(memory))
}

fn refused(memory: &Memory, reason: Reason, rule: &str) {
    let refusal = check_at_own_path(memory).expect_err(rule);
    assert_eq!((refusal.reason, refusal.rule), (reason, rule), "{memory:?}");
}

fn dashes() -> String {
    "-".repeat(5)
}

/// A GitHub token with `prefix`, built at run time.
fn make_github_token(prefix: &str) -> String {
    format!("{prefix}{}", "Ab3".repeat(12))
}

/// The prefixes of GitHub tokens, each built from two pieces.
fn github_prefixes() -> Vec<String> {
    [
        ("gh", "p_"),
        ("gh", "o_"),
        ("gh", "u_"),
        ("gh", "s_"),
        ("gh", "r_"),
        ("github", "_pat_"),
    ]
    .iter()
    .map(|(head, tail)| format!("{head}{tail}"))
    .collect()
}

/// A PEM block opening line with `label`, built at run time.
fn pem_line(label: &str) -> String {
    let d = dashes();
    format!("{d}BEGIN {label}{d}")
}

fn private_label(kind: &str) -> String {
    let words = [kind, "PRIVATE", "KEY"];
    words
        .iter()
        .filter(|word| !word.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

/// An AWS access key id with `prefix`, built at run time.
fn make_aws_key_id(prefix: &str) -> String {
    format!("{prefix}{}", "Q7".repeat(8))
}

fn aws_prefixes() -> [String; 2] {
    [format!("AK{}", "IA"), format!("AS{}", "IA")]
}

/// The places the secret rules scan, each putting `text` into a clean memory.
type Place = (&'static str, fn(&str) -> Memory);

fn places() -> Vec<Place> {
    vec![
        ("title", |text| {
            let mut m = clean_memory(Scope::Project);
            m.title = format!("Token {text} in the title");
            m
        }),
        ("applies_when", |text| {
            let mut m = clean_memory(Scope::Project);
            m.applies_when = Some(format!("a stage reads {text}"));
            m
        }),
        ("body", |text| {
            let mut m = clean_memory(Scope::Project);
            m.body = format!("The token is {text}.\n");
            m
        }),
        ("paths", |text| {
            let mut m = clean_memory(Scope::Project);
            m.paths.push(format!("crates/{text}.rs"));
            m
        }),
        ("evidence", |text| {
            let mut m = clean_memory(Scope::Project);
            m.evidence = Some(format!("seen as {text}"));
            m
        }),
        ("stage", |text| clean_memory(Scope::Stage(text.to_owned()))),
        ("component", |text| {
            clean_memory(Scope::Component(text.to_owned()))
        }),
    ]
}

/// A refusal's two forms hold neither `fixture` nor its part after `prefix_len` bytes.
fn quotes_nothing(refusal: &Refusal, fixture: &str, prefix_len: usize) {
    let shown = format!("{refusal} {refusal:?}");
    assert!(!shown.contains(fixture), "{shown}");
    assert!(!shown.contains(&fixture[prefix_len..]), "{shown}");
}

#[test]
fn path_for_each_scope() {
    let expected = [
        "memories/project/use-nextest.md",
        "memories/stage/plan/use-nextest.md",
        "memories/component/runner/use-nextest.md",
    ];
    for (scope, expected) in scopes().iter().zip(expected) {
        assert_eq!(path_for(scope, "use-nextest"), expected);
        assert!(scope_path_matches(scope, expected));
    }
}

#[test]
fn slug_from_title_keeps_letters_and_digits() {
    assert_eq!(
        slug_from_title("  Run the Runner's tests, with nextest 0.9! "),
        "run-the-runner-s-tests-with-nextest-0-9"
    );
    assert_eq!(slug_from_title("—…"), "memory");
    let long = slug_from_title(&"ab ".repeat(40));
    assert!(long.len() <= 60 && !long.ends_with('-'), "{long}");
}

#[test]
fn round_trip_every_field() {
    for scope in scopes() {
        for provenance in provenances() {
            let mut memory = clean_memory(scope.clone());
            memory.provenance = provenance.clone();
            assert_eq!(parse(&write(&memory)).unwrap(), memory);

            memory.paths.clear();
            memory.evidence = None;
            memory.applies_when = None;
            assert_eq!(parse(&write(&memory)).unwrap(), memory);

            memory.title = "A \"quoted\" title: with # and ünïcödé, \\ and a\ttab".to_owned();
            memory.evidence = Some("it's: \"so\" # not a comment\u{7f}\u{85}\u{2028}".to_owned());
            memory.paths = vec!["a b.md".to_owned(), "true".to_owned(), "12".to_owned()];
            memory.body = "---\nnot front matter\n---\n".to_owned();
            assert_eq!(parse(&write(&memory)).unwrap(), memory);
        }
    }
}

#[test]
fn written_file_shape() {
    let mut memory = clean_memory(Scope::Component("runner".to_owned()));
    memory.provenance = provenances()[1].clone();
    let text = write(&memory);
    assert_eq!(
        text,
        "---\n\
         title: \"Run the runner's tests with nextest\"\n\
         applies_when: \"a stage runs the runner's tests\"\n\
         scope:\n  component: \"runner\"\n\
         paths:\n  - \"crates/runner/tests/memory.rs\"\n\
         evidence: \"cargo test and/or nextest; see https://nexte.st/docs/x\"\n\
         provenance:\n  job: \"j-42\"\n  step: \"implement\"\n  pin: \"0123abcd\"\n\
         created: \"2026-12-07T10:00:00Z\"\n\
         ---\n\
         Use `cargo nextest run -p mintswarm-runner`.\n"
    );
}

#[test]
fn created_not_utc_does_not_parse() {
    let text = write(&clean_memory(Scope::Project));
    for created in [
        "2026-12-07",
        "2026-12-07T10:00:00+01:00",
        "2026-12-07T10:00:00.5Z",
        "2026-13-01T00:00:00Z",
        "yesterday",
    ] {
        let bad = text.replace("2026-12-07T10:00:00Z", created);
        assert_eq!(
            parse(&bad),
            Err(MemoryParseError::Invalid {
                key: "created",
                expected: "an RFC 3339 UTC time such as 2026-12-07T10:00:00Z",
            }),
            "{created}"
        );
    }
    let unquoted = text.replace("\"2026-12-07T10:00:00Z\"", "2026-12-07T10:00:00Z");
    assert_eq!(parse(&unquoted).unwrap().created.unix_seconds(), CREATED);
    assert_eq!(Created::from_unix_seconds(253_402_300_800), None);
}

#[test]
fn malformed_files_do_not_parse() {
    let text = write(&clean_memory(Scope::Project));
    assert_eq!(parse("title: x\n"), Err(MemoryParseError::NoOpening));
    assert_eq!(
        parse(&text.replace('\n', "\r\n")),
        Err(MemoryParseError::NoOpening)
    );
    let open = text.replacen("---\nUse", "Use", 1);
    assert_eq!(parse(&open), Err(MemoryParseError::NoClosing));
    let unknown = text.replacen("title:", "owner: \"x\"\ntitle:", 1);
    assert_eq!(
        parse(&unknown),
        Err(MemoryParseError::UnknownKey("owner".to_owned()))
    );
    let untyped = text.replacen(
        "title: \"Run the runner's tests with nextest\"",
        "title: 12",
        1,
    );
    assert!(matches!(
        parse(&untyped),
        Err(MemoryParseError::Invalid { key: "title", .. })
    ));
    let no_title = text.replacen("title: \"Run the runner's tests with nextest\"\n", "", 1);
    assert_eq!(parse(&no_title), Err(MemoryParseError::Missing("title")));
    let bad_scope = text.replacen("scope: \"project\"", "scope: \"global\"", 1);
    assert!(matches!(
        parse(&bad_scope),
        Err(MemoryParseError::Invalid { key: "scope", .. })
    ));
    let bad_provenance = text.replacen("provenance: \"session\"", "provenance: \"someone\"", 1);
    assert!(matches!(
        parse(&bad_provenance),
        Err(MemoryParseError::Invalid {
            key: "provenance",
            ..
        })
    ));
}

#[test]
fn title_empty() {
    for title in ["", "  \n"] {
        let mut memory = clean_memory(Scope::Project);
        memory.title = title.to_owned();
        refused(&memory, Reason::Format, "title-empty");
    }
}

#[test]
fn body_empty() {
    for body in ["", " \n\n"] {
        let mut memory = clean_memory(Scope::Project);
        memory.body = body.to_owned();
        refused(&memory, Reason::Format, "body-empty");
    }
}

#[test]
fn applies_when_missing() {
    for applies_when in [None, Some(""), Some("  ")] {
        let mut memory = clean_memory(Scope::Project);
        memory.applies_when = applies_when.map(str::to_owned);
        refused(&memory, Reason::Format, "applies-when-missing");
    }
    let text = write(&clean_memory(Scope::Project)).replacen(
        "applies_when: \"a stage runs the runner's tests\"\n",
        "",
        1,
    );
    let memory = parse(&text).unwrap();
    assert_eq!(memory.applies_when, None);
    refused(&memory, Reason::Format, "applies-when-missing");
}

#[test]
fn applies_when_multiline() {
    for applies_when in ["a\nb", "a\r\nb", "a\rb"] {
        let mut memory = clean_memory(Scope::Project);
        memory.applies_when = Some(applies_when.to_owned());
        refused(&memory, Reason::Format, "applies-when-multiline");
    }
}

#[test]
fn scope_name() {
    for name in ["", ".hidden", "a/b", "a\0b"] {
        for scope in [
            Scope::Stage(name.to_owned()),
            Scope::Component(name.to_owned()),
        ] {
            refused(&clean_memory(scope), Reason::Scope, "scope-name");
        }
    }
}

#[test]
fn scope_path() {
    let cases = [
        (Scope::Stage("plan".to_owned()), "memories/project/x.md"),
        (Scope::Project, "memories/stage/plan/x.md"),
        (
            Scope::Component("runner".to_owned()),
            "memories/component/domain/x.md",
        ),
        (Scope::Project, "memories/project/x"),
        (Scope::Project, "memories/project/a/x.md"),
        (Scope::Project, "memories/project/.x.md"),
        (Scope::Project, "memories/project/.md"),
    ];
    for (scope, path) in cases {
        let refusal = check(&clean_memory(scope), path).expect_err(path);
        assert_eq!(
            (refusal.reason, refusal.rule),
            (Reason::Scope, "scope-path")
        );
    }
}

#[test]
fn github_token() {
    let prefixes = github_prefixes();
    assert_eq!(prefixes.len(), 6);
    for prefix in &prefixes {
        let token = make_github_token(prefix);
        for (place, put) in places() {
            let memory = put(&token);
            let refusal = check_at_own_path(&memory).expect_err(place);
            assert_eq!(
                (refusal.reason, refusal.rule),
                (Reason::Secret, "github-token"),
                "{place}"
            );
            quotes_nothing(&refusal, &token, prefix.len());
        }
        let mut bare = clean_memory(Scope::Project);
        bare.body = format!("Tokens start with {prefix} and go on.\n");
        assert_eq!(check_at_own_path(&bare), Ok(()), "{prefix}");
    }
}

#[test]
fn private_key() {
    for kind in ["RSA", "EC", "OPENSSH", ""] {
        let line = pem_line(&private_label(kind));
        let mut memory = clean_memory(Scope::Project);
        memory.body = format!("{line}\nMIIB\n");
        refused(&memory, Reason::Secret, "private-key");
        quotes_nothing(&check_at_own_path(&memory).unwrap_err(), &line, 11);
    }
    let mut public = clean_memory(Scope::Project);
    public.body = format!("{}\nMIIB\n", pem_line("PUBLIC KEY"));
    assert_eq!(check_at_own_path(&public), Ok(()));
}

#[test]
fn aws_key_id() {
    for prefix in aws_prefixes() {
        let key = make_aws_key_id(&prefix);
        let mut memory = clean_memory(Scope::Project);
        memory.body = format!("The key {key} leaked.\n");
        refused(&memory, Reason::Secret, "aws-key-id");
        quotes_nothing(&check_at_own_path(&memory).unwrap_err(), &key, 4);
        refused(
            &clean_memory(Scope::Component(key.clone())),
            Reason::Secret,
            "aws-key-id",
        );
        let mut longer = clean_memory(Scope::Project);
        longer.body = format!("{key}X is longer.\n");
        assert_eq!(check_at_own_path(&longer), Ok(()));
    }
}

#[test]
fn absolute_path() {
    let in_body = [
        "/Users/someone/x",
        "~/.config/x",
        "C:\\Users\\x",
        "D:/work",
        "/etc/hosts",
        "/tmp",
        "/dev/sda",
        "/dev/null/x",
        "/dev/nullx",
        "/dev/null.d/x",
        "HOME:/Users/x",
        "cmd 2>/home/x/log",
        "cmd >/home/x/log",
        "x;/home/x",
        "{/home/x}",
        "a|/home/x",
        "!/home/x",
        "//home/x",
        "\\\\Users\\\\x",
        "file:///Users/x",
        "file://localhost/Users/x",
        "FILE://host/x",
        "“/Users/x”",
        "see\u{a0}/Users/x",
        "—/home/x",
        "→/etc/hosts",
        "«/opt/x»",
        "*/Users/x*",
        "**/Users/x**",
        "**/tests",
        "\\\\server\\share",
        "/usr/bin/env python3",
        "/bin/sh -c",
        "see (/docs/a)",
        "`/opt/x`",
    ];
    for text in in_body {
        let mut memory = clean_memory(Scope::Project);
        memory.body = format!("{text}\n");
        refused(&memory, Reason::Secret, "absolute-path");
    }
    for entry in ["/etc/hosts", "/dev/sda", "\\server\\x", "~", "C:\\x"] {
        let mut memory = clean_memory(Scope::Project);
        memory.paths = vec![entry.to_owned()];
        refused(&memory, Reason::Secret, "absolute-path");
    }
    let mut evidence = clean_memory(Scope::Project);
    evidence.evidence = Some("found in /home/someone/x".to_owned());
    refused(&evidence, Reason::Secret, "absolute-path");

    for text in [
        "crates/runner/src/lib.rs",
        "and/or",
        "https://github.com/mintswarm/mintswarm/issues/694",
        "2026/12/07",
        "a lone / slash",
        "cmd > /dev/null",
        "`/dev/null`, (/dev/null) and \"/dev/null\"",
        "cmd 2>/dev/null",
        "redirect it to /dev/null.",
        "/dev/null; then",
        "/dev/null: the sink!",
        "./relative/x and ../up/x",
        "crates/**/tests and src/**/mod.rs",
        "<details>x</details> and <my-tag>y</my-tag>",
        "café/menu",
        "the regex `\\\\d+` and `\\\\n`",
        "profile://host/x",
    ] {
        let mut memory = clean_memory(Scope::Project);
        memory.body = format!("{text}\n");
        memory.paths = vec!["crates/runner/src/lib.rs".to_owned()];
        assert_eq!(check_at_own_path(&memory), Ok(()), "{text}");
    }
    let mut null_entry = clean_memory(Scope::Project);
    null_entry.paths = vec!["/dev/null".to_owned()];
    assert_eq!(check_at_own_path(&null_entry), Ok(()));
}

#[test]
fn refusal_never_quotes_match() {
    let mut fixtures: Vec<(String, usize)> = github_prefixes()
        .iter()
        .map(|prefix| (make_github_token(prefix), prefix.len()))
        .collect();
    fixtures.extend(
        aws_prefixes()
            .iter()
            .map(|prefix| (make_aws_key_id(prefix), 4)),
    );
    fixtures.push((pem_line(&private_label("RSA")), 11));
    fixtures.push(("/Users/someone/x".to_owned(), 1));
    for (fixture, prefix_len) in fixtures {
        let mut memory = clean_memory(Scope::Project);
        memory.body = format!("{fixture}\n");
        let refusal = check_at_own_path(&memory).expect_err(&fixture[..prefix_len]);
        assert_eq!(refusal.reason, Reason::Secret);
        quotes_nothing(&refusal, &fixture, prefix_len);
        assert_eq!(refusal.to_string(), format!("secret: {}", refusal.rule));
    }
}

#[test]
fn clean_memory_passes() {
    for scope in scopes() {
        for provenance in provenances() {
            for evidence in [None, Some("cargo test and/or nextest".to_owned())] {
                let mut memory = clean_memory(scope.clone());
                memory.provenance = provenance.clone();
                memory.evidence = evidence;
                assert_eq!(check_at_own_path(&memory), Ok(()), "{memory:?}");
            }
        }
    }
}

#[test]
fn rule_table() {
    let tested: BTreeSet<&str> = [
        ("title-empty", Reason::Format),
        ("body-empty", Reason::Format),
        ("applies-when-missing", Reason::Format),
        ("applies-when-multiline", Reason::Format),
        ("scope-name", Reason::Scope),
        ("scope-path", Reason::Scope),
        ("github-token", Reason::Secret),
        ("private-key", Reason::Secret),
        ("aws-key-id", Reason::Secret),
        ("absolute-path", Reason::Secret),
        ("internal-host", Reason::Secret),
    ]
    .iter()
    .zip(rules())
    .map(|(expected, row)| {
        assert_eq!(*expected, row);
        row.0
    })
    .collect();
    assert_eq!(rules().count(), 11);
    assert_eq!(tested.len(), 11);
    assert_eq!(Reason::Format.as_str(), "format");
    assert_eq!(Reason::Scope.as_str(), "scope");
    assert_eq!(Reason::Secret.as_str(), "secret");
}
