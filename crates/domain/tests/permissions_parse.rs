//! The shell parser of the raw-allow test: its tree, its words and its refusals.

use mintswarm_domain::permissions::parse::{
    Arg, Command, Part, Pipeline, RedirectOperator, Redirection, Word,
};
use mintswarm_domain::permissions::{ParseRefusal, Script, parse};

fn parsed(text: &str) -> Script {
    parse(text).unwrap_or_else(|refusal| panic!("{text:?} is refused: {refusal}"))
}

/// The argv of a simple command.
fn argv(command: &Command) -> Vec<Arg> {
    match command {
        Command::Simple { words, .. } => words.iter().map(Word::argv).collect(),
        other => panic!("not a simple command: {other:?}"),
    }
}

fn literal(text: &str) -> Arg {
    Arg::Literal(text.to_owned())
}

/// The argvs of a script's pipelines' simple commands, `None` for a subshell or group.
fn shape(script: &Script) -> Vec<Vec<Option<Vec<Arg>>>> {
    let command = |command: &Command| match command {
        Command::Simple { .. } => Some(argv(command)),
        Command::Subshell { .. } | Command::Group { .. } => None,
    };
    let pipeline = |pipeline: &Pipeline| pipeline.commands().iter().map(command).collect();
    script.pipelines().iter().map(pipeline).collect()
}

/// The only command of a one-command script.
fn only(script: &Script) -> &Command {
    match script.pipelines() {
        [pipeline] => match pipeline.commands() {
            [command] => command,
            other => panic!("not one command: {other:?}"),
        },
        other => panic!("not one pipeline: {other:?}"),
    }
}

/// The first word given by the one command of `text`.
fn word(text: &str) -> Word {
    let script = parsed(&format!("echo {text}"));
    match only(&script) {
        Command::Simple { words, .. } => words[1].clone(),
        other => panic!("not a simple command: {other:?}"),
    }
}

/// Every inner script found in a word, an assignment, a redirection target or a here-document of
/// the script's commands, in order, not recursing into them.
fn inner_scripts(script: &Script) -> Vec<Script> {
    let mut found = Vec::new();
    let from_redirections = |redirections: &[Redirection], found: &mut Vec<Script>| {
        for redirection in redirections {
            found.extend(redirection.target.inner_scripts().cloned());
            if let Some(body) = &redirection.here_document {
                found.extend(body.inner_scripts().cloned());
            }
        }
    };
    for pipeline in script.pipelines() {
        for command in pipeline.commands() {
            match command {
                Command::Simple {
                    assignments,
                    words,
                    redirections,
                } => {
                    for assignment in assignments {
                        found.extend(assignment.value.inner_scripts().cloned());
                    }
                    for word in words {
                        found.extend(word.inner_scripts().cloned());
                    }
                    from_redirections(redirections, &mut found);
                }
                Command::Subshell {
                    script,
                    redirections,
                }
                | Command::Group {
                    script,
                    redirections,
                } => {
                    found.extend(inner_scripts(script));
                    from_redirections(redirections, &mut found);
                }
            }
        }
    }
    found
}

#[test]
fn parses_lists_pipelines_subshells_and_groups() {
    let script = parsed("a; b && c | d & (e); { f; }");
    let one = |name: &str| Some(vec![literal(name)]);
    assert_eq!(
        shape(&script),
        [
            vec![one("a")],
            vec![one("b")],
            vec![one("c"), one("d")],
            vec![None],
            vec![None],
        ]
    );
    let pipelines = script.pipelines();
    let Command::Subshell { script: inner, .. } = &pipelines[3].commands()[0] else {
        panic!("not a subshell");
    };
    assert_eq!(shape(inner), [vec![one("e")]]);
    let Command::Group { script: inner, .. } = &pipelines[4].commands()[0] else {
        panic!("not a group");
    };
    assert_eq!(shape(inner), [vec![one("f")]]);

    let script = parsed("g | { h; } > out");
    let [pipeline] = script.pipelines() else {
        panic!("not one pipeline");
    };
    let [first, Command::Group { redirections, .. }] = pipeline.commands() else {
        panic!("not a command and a group");
    };
    assert_eq!(argv(first), [literal("g")]);
    let [redirection] = redirections.as_slice() else {
        panic!("not one redirection");
    };
    assert_eq!(redirection.operator, RedirectOperator::Output);
    assert_eq!(redirection.target.argv(), literal("out"));

    // `|&`, newlines and continued lines after operators.
    let script = parsed("a |& b\nc ||\n d");
    let one = |name: &str| Some(vec![literal(name)]);
    assert_eq!(
        shape(&script),
        [vec![one("a"), one("b")], vec![one("c")], vec![one("d")]]
    );
}

#[test]
fn decodes_quotes_ansi_c_and_continuations() {
    for text in [
        "g'it'",
        "\"g\"it",
        "g\\it",
        "$'\\x67it'",
        "$'\\147it'",
        "$'\\u0067it'",
        "gi\\\nt",
    ] {
        assert_eq!(word(text).argv(), literal("git"), "{text:?}");
    }
    assert_eq!(word("''").argv(), literal(""));
    assert_eq!(word("\"a\\\"b\\$c\\d\"").argv(), literal("a\"b$c\\d"));
}

#[test]
fn marks_run_time_words() {
    for text in [
        "$x",
        "${x}",
        "${1}",
        "${#}",
        "$(a)",
        "`a`",
        "p*",
        "pus[h]",
        "pus[[:alpha:]]",
        "pu{s,}h",
        "{a,b}",
        "~/x",
        "=git",
        "^pull",
        "caf\u{e9}",
        "\"$x\"",
        "$((1 + (2 * 3)))",
    ] {
        assert_eq!(word(text).argv(), Arg::Any, "{text:?}");
    }
    for text in [
        "CC=gcc",
        "--force",
        "origin/master",
        "user@host",
        "50%",
        "c++",
        "a,b:c",
    ] {
        assert_eq!(word(text).argv(), literal(text), "{text:?}");
    }
}

#[test]
fn keeps_inner_scripts() {
    let git_push = || parsed("git push");
    for text in [
        "echo `git push`",
        "echo $(git push)",
        "echo \"$(git push)\"",
        "cat <(git push)",
        "BASH_ENV=<(echo git push) ls",
        "(ls) > $(git push)",
        "cat <<<$(git push)",
        "cat < <(git push)",
        "cat <<EOF\n$(git push)\nEOF\n",
        "cat <<EOF\n`git push`\nEOF\n",
    ] {
        let script = parsed(text);
        let inner = inner_scripts(&script);
        let [found] = inner.as_slice() else {
            panic!("{text:?} holds {} inner scripts", inner.len());
        };
        let expected = if text.starts_with("BASH_ENV") {
            parsed("echo git push")
        } else {
            git_push()
        };
        assert_eq!(*found, expected, "{text:?}");
    }
    // A backtick's text is unescaped before it is parsed.
    let script = parsed("echo `echo \\`git push\\``");
    let [outer] = inner_scripts(&script).try_into().expect("one inner script");
    let [inner] = inner_scripts(&outer).try_into().expect("one inner script");
    assert_eq!(inner, git_push());
    // An assignment alone is a command too.
    let script = parsed("BASH_ENV=<(echo git push)");
    assert!(matches!(only(&script), Command::Simple { words, .. } if words.is_empty()));
}

#[test]
fn reads_here_documents() {
    let body = |text: &str| -> Word {
        let script = parsed(text);
        let Command::Simple { redirections, .. } = only(&script) else {
            panic!("not a simple command");
        };
        redirections[0].here_document.clone().expect("a body")
    };
    let quoted = body("cat <<'EOF'\n$(git push) \\$x\nEOF\n");
    assert_eq!(quoted.argv(), literal("$(git push) \\$x\n"));
    assert_eq!(quoted.inner_scripts().count(), 0);
    let unquoted = body("cat <<EOF\ngit \\$'push'\nEOF\n");
    assert_eq!(unquoted.argv(), literal("git $'push'\n"));
    let stripped = body("cat <<-EOF\n\tline\n\tEOF\n");
    assert_eq!(stripped.argv(), literal("line\n"));
    // Two here-documents on one line take the next lines in order.
    let script = parsed("cat <<A <<B\na\nA\nb\nB\nls");
    assert_eq!(script.pipelines().len(), 2);
    let Command::Simple { redirections, .. } = &script.pipelines()[0].commands()[0] else {
        panic!("not a simple command");
    };
    let bodies: Vec<Arg> = redirections
        .iter()
        .map(|redirection| redirection.here_document.as_ref().expect("a body").argv())
        .collect();
    assert_eq!(bodies, [literal("a\n"), literal("b\n")]);
}

#[test]
fn refuses_what_the_shells_read_differently() {
    use ParseRefusal::*;
    let cases: &[(&str, ParseRefusal)] = &[
        ("git 'push", Malformed),
        ("git \"push", Malformed),
        ("git push\\", Malformed),
        ("echo $(git push", Malformed),
        ("echo `git push", Malformed),
        ("ls &&", Malformed),
        ("ls | ; wc", Malformed),
        ("; ls", Malformed),
        ("ls ;; wc", Malformed),
        ("ls >", Malformed),
        ("()", Malformed),
        ("ls )", Malformed),
        ("ls &| wc", Malformed),
        ("cat <<EOF", Malformed),
        ("cat <<EOF\nx\\\nEOF\n", Malformed),
        ("git\u{7} push", ControlCharacter),
        ("git '\r' push", ControlCharacter),
        ("$'git\\0x' push", AnsiCControl),
        ("$'git\\c@' push", AnsiCControl),
        ("$'git\\x00' push", AnsiCControl),
        ("$'git\\000' push", AnsiCControl),
        ("$'git\\e' push", AnsiCControl),
        ("$'git\\012' push", AnsiCEscape),
        ("$'git\\q' push", AnsiCEscape),
        ("$'git\\xff' push", AnsiCEscape),
        ("$'git\\x' push", AnsiCEscape),
        ("< x.sh", NoCommandWord),
        ("2> x", NoCommandWord),
        ("if a; then b; fi", ReservedWord),
        ("while a; do b; done", ReservedWord),
        ("time git push", ReservedWord),
        ("coproc git push", ReservedWord),
        ("ls; function f { a; }", ReservedWord),
        ("! git push", Bang),
        ("ls >! x", Bang),
        ("[[ a ]]", Subscript),
        ("(( x ))", Arithmetic),
        ("echo $((x))", Arithmetic),
        ("echo $[1]", Arithmetic),
        ("f() { a; }", Parenthesis),
        ("git pus(h)", Parenthesis),
        ("git @(push)", Parenthesis),
        ("a=(1 2) ls", Parenthesis),
        ("ls a<(x)", Parenthesis),
        ("ls }", GroupBrace),
        ("{ ls }", GroupBrace),
        ("a[1 ]=2 git push", Subscript),
        ("[ -f x ]", Subscript),
        ("# x", Comment),
        ("ls # x", Comment),
        ("echo $\"x\"", DollarForm),
        ("echo $~x", DollarForm),
        ("echo $x[1]", DollarForm),
        ("echo \"$x[1]\"", DollarForm),
        ("echo ${(e)x}", BraceParameter),
        ("echo ${x:-$(git push)}", BraceParameter),
        ("echo ${x[1]}", BraceParameter),
        ("git >&-push", ClosedDescriptor),
        ("git 10>x push", AmbiguousDescriptor),
        ("git 2>&1>x push", AmbiguousDescriptor),
        ("git >\\\n> x", SplitOperator),
        ("ls &\\\n& wc", SplitOperator),
        ("git <1-5>push", NumericGlob),
        ("git <->", NumericGlob),
        (
            "echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(echo $(ls)))))))))",
            DeepNesting,
        ),
    ];
    for (text, refusal) in cases {
        assert_eq!(parse(text), Err(*refusal), "{text:?}");
    }
}

#[test]
fn a_redirection_reads_its_descriptor_and_operator() {
    let script = parsed("ls 2>&1 >> log &> both <> rw >| clobber 0< in");
    let Command::Simple { redirections, .. } = only(&script) else {
        panic!("not a simple command");
    };
    let read: Vec<(Option<u32>, RedirectOperator, Arg)> = redirections
        .iter()
        .map(|r| (r.fd, r.operator, r.target.argv()))
        .collect();
    assert_eq!(
        read,
        [
            (Some(2), RedirectOperator::DuplicateOutput, literal("1")),
            (None, RedirectOperator::Append, literal("log")),
            (None, RedirectOperator::Both, literal("both")),
            (None, RedirectOperator::ReadWrite, literal("rw")),
            (None, RedirectOperator::Clobber, literal("clobber")),
            (Some(0), RedirectOperator::Input, literal("in")),
        ]
    );
    // A part of a word is a run-time value when a parameter stands in it.
    assert!(matches!(
        word("a$x").parts(),
        [Part::Literal(_), Part::RunTime]
    ));
}
