//! The shell lexer: simple commands with their redirections, and a row for each form that is
//! `Unclassified`.

#![cfg(test)]

use mintswarm_domain::permissions::{
    Redirection, RedirectionOperator, ShellCommands, SimpleCommand, Unclassified, Word, lex,
};

/// The argv of each simple command of `text`.
fn argvs(text: &str) -> Vec<Vec<String>> {
    lex(text)
        .unwrap_or_else(|reason| panic!("{text:?} is classified, not {reason}"))
        .as_slice()
        .iter()
        .map(|command| {
            let words = command.words().iter();
            words.map(|word| word.text().to_owned()).collect()
        })
        .collect()
}

/// The only simple command of `text`.
fn single(text: &str) -> SimpleCommand {
    let commands = lex(text).unwrap_or_else(|reason| panic!("{text:?} is {reason}"));
    assert_eq!(commands.as_slice().len(), 1, "{text:?}");
    commands.as_slice()[0].clone()
}

#[track_caller]
fn refused(reason: Unclassified, texts: &[&str]) {
    for text in texts {
        assert_eq!(lex(text), Err(reason), "{text:?}");
    }
}

#[track_caller]
fn reads(text: &str, expected: &[&[&str]]) {
    assert_eq!(argvs(text), expected, "{text:?}");
}

fn redirection(fd: Option<u32>, operator: RedirectionOperator, target: &str) -> Redirection {
    Redirection {
        fd,
        operator,
        target: target.to_owned(),
    }
}

#[test]
fn a_compound_command_gives_its_simple_commands_with_their_redirections() {
    reads("a && b | c > f", &[&["a"], &["b"], &["c"]]);
    let commands = lex("a && b | c > f").unwrap();
    let [a, b, c] = commands.as_slice() else {
        panic!("three commands");
    };
    assert_eq!(a.redirections(), []);
    assert_eq!(b.redirections(), []);
    assert_eq!(
        c.redirections(),
        [redirection(None, RedirectionOperator::Output, "f")]
    );
}

#[test]
fn every_listed_form_is_unclassified() {
    use Unclassified as U;

    refused(
        U::Expansion,
        &[
            "a $x",
            "a $(x)",
            "a ${x}",
            "a $((1))",
            "a \"$x\"",
            "a `x`",
            "a \"`x`\"",
            "$x",
            "a $",
            "a $'x'",
            "a \"$(x)\"",
            "a > $x",
        ],
    );
    refused(
        U::CombinedRedirection,
        &["a &> f", "a &>> f", "a |& b", "a&>f"],
    );
    refused(U::ProcessSubstitution, &["a <(b)", "a >(b)", "a 2>(b)"]);
    refused(U::EqualsExpansion, &["a =(b)"]);
    refused(
        U::HereDocument,
        &["a <<E\nx\nE", "a <<-E\nx\nE", "a <<<x", "a 0<<E\nE"],
    );
    refused(
        U::Parenthesis,
        &["(a)", "a )", "((1))", "a ((", "f() a", "a x=(1)", "a *(N)"],
    );
    refused(
        U::Brace,
        &[
            "{ a; }",
            "a }",
            "a a{b,c}",
            "a {1..3}",
            "a {} x",
            "a HEAD@{1}",
            "a {fd}>f",
            "a > {b,c}",
        ],
    );
    refused(U::DoubleBracket, &["[[ a ]]", "a [[", "a ]]", "a > [["]);
    refused(U::Bang, &["! a", "a !", "a b!c", "a >! f", "a &! b"]);
    refused(U::Tilde, &["a ~", "a ~/x", "~/x", "a > ~/x"]);
    refused(U::Comment, &["a #x", "#x", "a;#x", "a \\\n#x"]);
    refused(
        U::Assignment,
        &["A=b x", "A+=b", "A=", "A='b c' x", "'A'=b", "A[1]=b"],
    );
    refused(
        U::PathCommand,
        &["/bin/ls", "./x", "a/b", "'/bin/ls'", "a && ./b"],
    );
    refused(
        U::Malformed,
        &[
            "a 'b", "a \"b", "a \"b\\", "a \\", "", " \t", "\n\n", "a &&", "a ||", "a |", "| a",
            "&& a", "; a", "& a", "a ;; b", "a ; ; b", "a & ; b", "a && | b", "a\n&& b", "a >",
            "a > ; b", "a >\nf", "a > > f", "a >>| f", "a >>& f", "a &| b", "a > 2>f", "a < 2<f",
        ],
    );
}

#[test]
fn every_reserved_word_is_refused_in_command_position() {
    for word in [
        "case",
        "coproc",
        "declare",
        "do",
        "done",
        "elif",
        "else",
        "end",
        "esac",
        "export",
        "fi",
        "float",
        "for",
        "foreach",
        "function",
        "if",
        "in",
        "integer",
        "local",
        "nocorrect",
        "readonly",
        "repeat",
        "select",
        "then",
        "time",
        "typeset",
        "until",
        "while",
    ] {
        for text in [
            word.to_owned(),
            format!("{word} x"),
            format!("a; {word} x"),
            format!("> f {word} x"),
        ] {
            refused(Unclassified::ReservedWord, &[&text]);
        }
        reads(&format!("a {word}"), &[&["a", word]]);
    }
    reads("'if' x", &[&["if", "x"]]);
    reads("\\if x", &[&["if", "x"]]);
    reads("i\"f\" x", &[&["if", "x"]]);
    refused(Unclassified::ReservedWord, &["i\\\nf x"]);
}

#[test]
fn every_wrapper_is_refused_quoted_or_not() {
    for word in [
        "-", "builtin", "command", "doas", "env", "eval", "exec", "nice", "noglob", "nohup",
        "sudo", "timeout", "xargs",
    ] {
        for text in [
            format!("{word} x"),
            format!("'{word}' x"),
            format!("\\{word} x"),
            format!("a | {word} x"),
            format!("> f {word} x"),
        ] {
            refused(Unclassified::Wrapper, &[&text]);
        }
        reads(&format!("a {word}"), &[&["a", word]]);
    }
    refused(Unclassified::Wrapper, &["'time' x", "e\"n\"v x"]);
}

#[test]
fn wrappers_and_shells_are_refused_in_any_letter_case() {
    refused(
        Unclassified::Wrapper,
        &[
            "ENV x",
            "Sudo x",
            "'NICE' x",
            "a | TimeOut 1 x",
            "TIME x",
            "\u{17f}udo x",
            "xarg\u{17f} x",
        ],
    );
    refused(
        Unclassified::NestedShell,
        &["SH -c x", "Bash -lc x", "ZSH '-c' x", "ba\u{17f}h -c x"],
    );
    reads("SH x.sh", &[&["SH", "x.sh"]]);
    // The shells know their reserved words and options in one case only.
    reads("IF x", &[&["IF", "x"]]);
    reads("sh -C x.sh", &[&["sh", "-C", "x.sh"]]);
}

#[test]
fn a_shell_that_runs_its_argument_is_refused() {
    for shell in ["sh", "bash", "zsh", "dash"] {
        refused(
            Unclassified::NestedShell,
            &[
                &format!("{shell} -c x"),
                &format!("{shell} -lc x"),
                &format!("{shell} -ec x"),
                &format!("{shell} +c x"),
                &format!("{shell} '-c' x"),
                &format!("{shell} -o posix -c x"),
                &format!("{shell} 2>f -c x"),
            ],
        );
        reads(&format!("{shell} x.sh"), &[&[shell, "x.sh"]]);
        reads(
            &format!("{shell} --norc x.sh"),
            &[&[shell, "--norc", "x.sh"]],
        );
    }
}

#[test]
fn a_continuation_joins_lines_only_where_the_backslash_is_not_quoted() {
    reads(
        "cargo test \\\\\nrm -rf x",
        &[&["cargo", "test", "\\"], &["rm", "-rf", "x"]],
    );
    reads(
        "cargo test \\\nrm -rf x",
        &[&["cargo", "test", "rm", "-rf", "x"]],
    );
    reads("a 'b\\\nc'", &[&["a", "b\\\nc"]]);
    reads("a \"b\\\nc\"", &[&["a", "bc"]]);
    reads("a b\\\nc", &[&["a", "bc"]]);
    reads("a b\\\n#c", &[&["a", "b#c"]]);
    reads("a |\\\nb", &[&["a"], &["b"]]);
    reads("a \\\n", &[&["a"]]);
    refused(
        Unclassified::SplitOperator,
        &[
            "a &\\\n& b",
            "a |\\\n| b",
            "a >\\\n> f",
            "a >\\\n& 1",
            "a 2\\\n> f",
            "a > 2\\\n>f",
            "a >> 2\\\n>>f",
            "a < 2\\\n<f",
            "a 2>&1\\\n>f",
            "a <&0\\\n<f",
            "a <\\\n<E",
            "a &\\\n> f",
        ],
    );
    refused(
        Unclassified::AmbiguousDescriptor,
        &["a 1\\\n0> f", "a 10\\\n>f", "a > 10\\\n>f", "a >&10\\\n>f"],
    );
}

#[test]
fn every_separator_splits_commands_unless_it_is_quoted() {
    for separator in ["\n", ";", "&", "&&", "|", "||"] {
        for text in [
            format!("cargo test{separator}rm x"),
            format!("cargo test {separator} rm x"),
        ] {
            reads(&text, &[&["cargo", "test"], &["rm", "x"]]);
        }
        for quote in ['\'', '"'] {
            reads(
                &format!("cargo test{quote}{separator}{quote}rm x"),
                &[&["cargo", &format!("test{separator}rm"), "x"]],
            );
        }
    }
    for end in [";", "&", "\n", " ; ", " & \n"] {
        reads(&format!("cargo test{end}"), &[&["cargo", "test"]]);
    }
}

#[test]
fn a_newline_with_no_command_before_it_is_skipped() {
    for text in [
        "make\n\ngit push",
        "\nmake\ngit push",
        "make ;\ngit push",
        "make &\n\ngit push",
        "make &&\n\ngit push",
        "make ||\n \t\ngit push",
        "make |\ngit push",
        "make\ngit push\n\n",
    ] {
        reads(text, &[&["make"], &["git", "push"]]);
    }
}

#[test]
fn only_ascii_blanks_separate_words() {
    for space in ['\u{a0}', '\u{2003}', '\u{3000}', '\u{2028}'] {
        let word = format!("test{space}x");
        reads(&format!("cargo {word}"), &[&["cargo", &word]]);
    }
    reads("a\tb  c", &[&["a", "b", "c"]]);
    refused(
        Unclassified::ControlCharacter,
        &[
            "a \0",
            "a\r",
            "a\r\nb",
            "a '\x1b'",
            "a \"\x07\"",
            "a \\\x01",
            "a\x0bb",
            "a \x7f",
            "a \u{85}b",
        ],
    );
    reads("a '\t\n'", &[&["a", "\t\n"]]);
}

#[test]
fn quotes_are_removed_and_make_their_text_literal() {
    reads(
        r#"a '$x' \$x "\$x" '{a,b}' "a\b\\\"" '' "" x''y '~' \#"#,
        &[&[
            "a", "$x", "$x", "$x", "{a,b}", "a\\b\\\"", "", "", "xy", "~", "#",
        ]],
    );
    reads("echo 'a''b' \"it's\"", &[&["echo", "ab", "it's"]]);
    reads("'' a", &[&["", "a"]]);
}

#[test]
fn a_word_knows_whether_it_holds_an_unquoted_glob_character() {
    for text in ["ls *.rs", "ls a?", "ls [a]", "ls 'a'*", "[ -f x ]"] {
        assert!(single(text).has_unquoted_glob(), "{text:?}");
    }
    for text in [
        "ls '*.rs'",
        "ls \\*",
        "ls \"a?\" \\[a]",
        "ls > *.rs",
        "ls ]",
    ] {
        assert!(!single(text).has_unquoted_glob(), "{text:?}");
    }
    let words: Vec<bool> = single("ls a *b")
        .words()
        .iter()
        .map(Word::has_unquoted_glob)
        .collect();
    assert_eq!(words, [false, false, true]);
}

#[test]
fn text_glued_to_a_closed_descriptor_is_unclassified() {
    refused(
        Unclassified::ClosedDescriptor,
        &[
            "git >&-push",
            "git 1>&-push",
            "git <&-push",
            "git >& -push",
            "git >&-\"push\"",
            "git >&-''",
            "git >&\\\n-push",
            "git >&-\\\npush",
            "bash >&--c x",
        ],
    );
    reads("git >&-", &[&["git"]]);
    reads("git >&- push", &[&["git", "push"]]);
    reads("git >&-;a", &[&["git"], &["a"]]);
    reads("git 2>&1", &[&["git"]]);
    reads("git 2>&1 >f", &[&["git"]]);
    reads("git >&\"-\"push", &[&["git"]]);
}

#[test]
fn a_subscript_in_the_first_word_is_unclassified() {
    refused(
        Unclassified::Subscript,
        &[
            "a[1 ]=2 git push",
            "a[1;2]=2 git push",
            "a[1 2]+=3 git push",
            ">x a[1 ]=2 git push",
            "gi[t] push",
            "[\"\" x",
        ],
    );
    reads("[ -f x ]", &[&["[", "-f", "x", "]"]]);
}

#[test]
fn forms_that_bash_and_zsh_read_differently_are_unclassified() {
    use Unclassified as U;

    refused(U::EqualsExpansion, &["=ls", "echo =x", "echo ''=ls"]);
    refused(U::NoCommandWord, &["> f", "a; > f", "> f | b"]);
    refused(
        U::AmbiguousDescriptor,
        &[
            "a 10>f", "a 01<f", "a 2>&1>f", "a >&2<f", "a > 10>f", "a >&10>f",
        ],
    );
    refused(
        U::NumericGlob,
        &[
            "a <1-5>",
            "a <->",
            "a <1->",
            "a <-5>",
            "a x<1-5>y",
            "a 2<1-5>",
            "a <\\\n1-5>",
        ],
    );
    refused(
        U::Tilde,
        &[
            "a x=~/q",
            "a x=\\\n~/q",
            "a b:~/q",
            "a \"\"~/x",
            "a x=''~/q",
        ],
    );
    reads("bash x.sh", &[&["bash", "x.sh"]]);
    reads(
        "git show HEAD~1 HEAD^ a#b x=1 \"=\"~",
        &[&["git", "show", "HEAD~1", "HEAD^", "a#b", "x=1", "=~"]],
    );
}

#[test]
fn every_redirection_operator_is_recorded() {
    for &operator in RedirectionOperator::ALL {
        for (fd, digit) in [(None, ""), (Some(2), "2")] {
            for text in [
                format!("a b {digit}{operator}f"),
                format!("a {digit}{operator} f b"),
                format!("{digit}{operator}\\\nf a b"),
            ] {
                let command = single(&text);
                let words: Vec<&str> = command.words().iter().map(Word::text).collect();
                assert_eq!(words, ["a", "b"], "{text:?}");
                assert_eq!(
                    command.redirections(),
                    [redirection(fd, operator, "f")],
                    "{text:?}"
                );
            }
        }
    }
    let command = single("<i a 2>&1 b >>'o p' >&-");
    assert_eq!(command.words().len(), 2);
    assert_eq!(
        command.redirections(),
        [
            redirection(None, RedirectionOperator::Input, "i"),
            redirection(Some(2), RedirectionOperator::DuplicateOutput, "1"),
            redirection(None, RedirectionOperator::Append, "o p"),
            redirection(None, RedirectionOperator::DuplicateOutput, "-"),
        ]
    );
}

#[test]
fn only_a_single_unquoted_digit_right_before_the_operator_is_a_descriptor() {
    for (text, words) in [
        ("a 2 >f", vec!["a", "2"]),
        ("a b2>f", vec!["a", "b2"]),
        ("a '2'>f", vec!["a", "2"]),
        ("a \\2>f", vec!["a", "2"]),
        ("a ''2>f", vec!["a", "2"]),
    ] {
        let command = single(text);
        let read: Vec<&str> = command.words().iter().map(Word::text).collect();
        assert_eq!(read, words, "{text:?}");
        assert_eq!(command.redirections()[0].fd, None, "{text:?}");
    }
}

#[test]
fn rebuilt_commands_are_never_empty() {
    assert_eq!(SimpleCommand::new(Vec::new(), Vec::new()), None);
    assert_eq!(ShellCommands::new(Vec::new()), None);
    let command = SimpleCommand::new(vec![Word::new("ls", false), Word::new("*", true)], vec![]);
    let commands = ShellCommands::new(command.into_iter().collect());
    assert_eq!(commands, lex("ls *").ok());
}
