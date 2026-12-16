//! Shell matchers: what allows and denies match, how matcher text is read, the canonical form
//! and cover.

#![cfg(test)]

use mintswarm_domain::permissions::{BadMatcher, ShellCommands, ShellMatcher, lex};

fn prefix(text: &str) -> ShellMatcher {
    ShellMatcher::parse(text, false).unwrap_or_else(|reason| panic!("{text:?}: {reason}"))
}

fn exact(text: &str) -> ShellMatcher {
    ShellMatcher::parse(text, true).unwrap_or_else(|reason| panic!("{text:?}: {reason}"))
}

fn commands(text: &str) -> ShellCommands {
    lex(text).unwrap_or_else(|reason| panic!("{text:?}: {reason}"))
}

fn allows(matcher: &ShellMatcher, text: &str) -> bool {
    matcher.allows(&commands(text))
}

fn denies(matcher: &ShellMatcher, text: &str) -> bool {
    matcher.denies(&commands(text))
}

#[test]
fn a_prefix_matches_the_commands_that_start_with_its_tokens() {
    let matcher = prefix("git push");
    for text in ["git push", "git push origin", "g'it' \\push", "git push;"] {
        assert!(allows(&matcher, text), "{text:?}");
        assert!(denies(&matcher, text), "{text:?}");
    }
    for text in ["git -C . push", "git", "git pushx", "echo git push"] {
        assert!(!allows(&matcher, text), "{text:?}");
        assert!(!denies(&matcher, text), "{text:?}");
    }
}

#[test]
fn an_exact_matcher_matches_only_an_equal_argv() {
    let matcher = exact("git push");
    assert!(allows(&matcher, "git  push"));
    assert!(denies(&matcher, "git push"));
    for text in ["git push origin", "git", "git push ''"] {
        assert!(!allows(&matcher, text), "{text:?}");
        assert!(!denies(&matcher, text), "{text:?}");
    }
}

#[test]
fn an_unclassified_command_gives_nothing_to_match() {
    for text in [
        "git push $x",
        "git push $(x)",
        "sudo git push",
        "(git push)",
    ] {
        assert!(lex(text).is_err(), "{text:?}");
    }
}

#[test]
fn an_allow_refuses_an_unquoted_glob_word_and_a_deny_ignores_it() {
    assert!(!allows(&prefix("ls"), "ls *.rs"));
    assert!(!allows(&exact("ls '*.rs'"), "ls *.rs"));
    assert!(!denies(&exact("ls '*.rs'"), "ls *.rs"));
    assert!(allows(&exact("ls '*.rs'"), "ls '*.rs'"));
    assert!(denies(&prefix("ls"), "ls *.rs"));
}

#[test]
fn an_allow_needs_exactly_one_command_without_redirections() {
    let matcher = prefix("cargo test");
    for text in [
        "cargo test > out",
        "cargo test 2>&1",
        "cargo test >&-",
        "cargo test && rm x",
        "cargo test; rm x",
        "cargo test\nrm x",
        "cargo test || rm x",
        "cargo test & rm x",
        "cargo test | rm",
        "rm x && cargo test",
        "cargo test && cargo test",
        "cargo test \\\\\nrm -rf x",
    ] {
        assert!(!allows(&matcher, text), "{text:?}");
    }
    for text in ["cargo test &", "cargo test\n", "cargo test \\\n --lib"] {
        assert!(allows(&matcher, text), "{text:?}");
    }
    assert!(!allows(&exact("cargo test"), "cargo test \\\nrm -rf x"));
}

#[test]
fn a_deny_matches_any_command_whatever_its_redirections_and_later_words() {
    let matcher = prefix("git push");
    for text in [
        "make && git push",
        "make\n\ngit push",
        "\ngit push",
        "make ;\ngit push",
        "make &\n\ngit push",
        "make &&\n\ngit push",
        "git push | tee x",
        "git push 2>&1",
        "git push origin *",
        ">f git push",
        "git >&- push",
    ] {
        assert!(denies(&matcher, text), "{text:?}");
    }
    for text in ["gi? push", "git pus[h]", "echo 'git push'", "git; push"] {
        assert!(!denies(&matcher, text), "{text:?}");
    }
    assert!(denies(&exact("git push"), "git push 2>&1"));
    assert!(!denies(&exact("git push"), "git push *"));
}

#[test]
fn matcher_text_that_is_not_literal_tokens_is_refused() {
    use BadMatcher as B;

    for (text, reason) in [
        ("ls *.rs", B::Glob),
        ("ls a?", B::Glob),
        ("ls [a]", B::Glob),
        ("a; b", B::Operator),
        ("a & b", B::Operator),
        ("a | b", B::Operator),
        ("a > f", B::Operator),
        ("a < f", B::Operator),
        ("a\nb", B::Operator),
        ("a (b)", B::Operator),
        ("a )", B::Operator),
        ("a {b", B::Operator),
        ("a b}", B::Operator),
        ("a !b", B::Operator),
        ("a $x", B::Expansion),
        ("a \"$x\"", B::Expansion),
        ("a `x`", B::Expansion),
        ("a \"`x`\"", B::Expansion),
        ("a \\\nb", B::Continuation),
        ("a \"\\\nb\"", B::Continuation),
        ("a \\\n", B::Continuation),
        ("a 'b", B::Unfinished),
        ("a \"b", B::Unfinished),
        ("a \\", B::Unfinished),
        ("a \r", B::ControlCharacter),
        ("a '\0'", B::ControlCharacter),
        ("", B::Empty),
        (" \t", B::Empty),
    ] {
        for exact in [false, true] {
            assert_eq!(ShellMatcher::parse(text, exact), Err(reason), "{text:?}");
        }
    }
    assert_eq!(
        prefix("a '*;$x{}!\n\t' \\* \"(\\$\"").tokens(),
        ["a", "*;$x{}!\n\t", "*", "($"]
    );
}

#[test]
fn a_matcher_may_name_what_the_lexer_refuses() {
    for (text, tokens, command) in [
        ("sudo", vec!["sudo"], "sudo make"),
        ("env", vec!["env"], "env make"),
        ("bash -c", vec!["bash", "-c"], "bash -c make"),
        ("/usr/bin/git", vec!["/usr/bin/git"], "/usr/bin/git push"),
        ("if x", vec!["if", "x"], "if x"),
        ("echo =x", vec!["echo", "=x"], "echo =x"),
        ("cat ~/x #y", vec!["cat", "~/x", "#y"], "cat ~/x"),
    ] {
        let matcher = prefix(text);
        assert_eq!(matcher.tokens(), tokens, "{text:?}");
        assert!(lex(command).is_err(), "{command:?}");
        assert!(!allows(&matcher, "make"));
        assert!(!denies(&matcher, "make && make"));
    }
}

#[test]
fn every_classified_argv_makes_an_exact_matcher() {
    for text in [
        "echo '=x'",
        "'if' x",
        "echo '~' '#a' '' 'a\nb'",
        "a 'it'\\''s'",
    ] {
        let commands = commands(text);
        let words = commands.as_slice()[0].words();
        let argv = words.iter().map(|word| word.text().to_owned()).collect();
        let matcher = ShellMatcher::from_tokens(argv, true).unwrap();
        assert!(matcher.allows(&commands), "{text:?}");
        assert_eq!(exact(&matcher.to_string()), matcher, "{text:?}");
    }
    assert_eq!(
        ShellMatcher::from_tokens(Vec::new(), true),
        Err(BadMatcher::Empty)
    );
    assert_eq!(
        ShellMatcher::from_tokens(vec!["a\r".to_owned()], false),
        Err(BadMatcher::ControlCharacter)
    );
}

#[test]
fn canonical_tokens_are_bare_or_single_quoted() {
    for (text, canonical) in [
        ("git  \t push", "git push"),
        ("\"a\" 'b'", "a b"),
        ("azAZ09_@%+=:,./-", "azAZ09_@%+=:,./-"),
        ("'a b'", "'a b'"),
        ("\"\"", "''"),
        ("it\\'s", r"'it'\''s'"),
        ("a~b", "'a~b'"),
        ("a#b", "'a#b'"),
        ("a^b", "'a^b'"),
        ("é", "'é'"),
        ("'*'", "'*'"),
        ("if", "if"),
        ("=x", "=x"),
        ("sudo", "sudo"),
        ("-c", "-c"),
        ("/bin/ls", "/bin/ls"),
        ("'a\nb'", "'a\nb'"),
    ] {
        let matcher = prefix(text);
        assert_eq!(matcher.to_string(), canonical, "{text:?}");
        assert_eq!(prefix(canonical), matcher, "{text:?}");
    }
}

#[test]
fn a_prefix_covers_longer_prefixes_and_exact_matchers() {
    let git = prefix("git");
    let push = prefix("git push");
    let exact_push = exact("git push");
    assert!(git.covers(&push) && !push.covers(&git));
    assert!(git.covers(&exact_push) && push.covers(&exact_push) && push.covers(&push));
    assert!(!exact_push.covers(&push) && exact_push.covers(&exact_push));
    assert!(!exact("git").covers(&exact_push));
    assert!(!push.covers(&prefix("git pushx")) && !push.covers(&prefix("git pull")));

    assert!(git.overlaps(&push) && push.overlaps(&git) && push.overlaps(&exact_push));
    assert!(!push.overlaps(&prefix("git pull")) && !exact("git").overlaps(&push));
}

#[test]
fn what_a_covered_matcher_matches_its_cover_matches() {
    let texts = ["git", "git push", "git push origin", "ls", "ls '*'", "''"];
    let matchers: Vec<ShellMatcher> = texts
        .iter()
        .flat_map(|text| [prefix(text), exact(text)])
        .collect();
    let samples: Vec<ShellCommands> = texts
        .iter()
        .flat_map(|text| {
            [
                (*text).to_owned(),
                format!("{text} x"),
                format!("{text} *"),
                format!("{text} >f"),
                format!("make && {text}"),
            ]
        })
        .map(|text| commands(&text))
        .collect();
    let mut covered = 0;
    for wide in &matchers {
        for narrow in matchers.iter().filter(|narrow| wide.covers(narrow)) {
            covered += 1;
            for sample in &samples {
                assert!(!narrow.allows(sample) || wide.allows(sample));
                assert!(!narrow.denies(sample) || wide.denies(sample));
            }
        }
    }
    assert!(covered > matchers.len());
}
