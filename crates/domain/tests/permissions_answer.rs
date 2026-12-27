//! The answer table, narrowing and the raw-allow test, without I/O.

use std::collections::BTreeMap;

use mintswarm_domain::permissions::{
    AgentPolicy, AllowConflict, AllowOffer, AnswerRefusal, AskedCommand, AskedText, Capability,
    Ceiling, CeilingFile, CommandDigest, CommandReading, DeclaredCapabilities, DenyRule, Effect,
    GrantFile, ItemRule, ItemRuleTarget, Matcher, NarrowRefusal, PersonAnswer, RAW_ALLOW_COMMANDS,
    ShellCommands, ShellMatcher, Unclassified, answer_rule, build_policy, lex, narrow, offers,
    raw_allow_refusal, received_command,
};
use serde_json::json;

const AGENT: &str = "implementer";

/// The agent's policy, with `ceiling` shell denies and `grants` shell deny grants. A ceiling
/// without a shell deny holds a read deny instead.
fn agent(ceiling: &[&str], grants: &[&str]) -> AgentPolicy {
    let declared = DeclaredCapabilities {
        file: "stages/implementer.md".into(),
        capabilities: Capability::ALL.iter().copied().collect(),
    };
    let mut limit = Ceiling::open();
    for text in ceiling {
        let matcher = Matcher::parse(Capability::Shell, text, false).expect("a matcher");
        limit
            .deny
            .entry(Capability::Shell)
            .or_default()
            .push(matcher);
    }
    let read = Matcher::parse(Capability::Read, ".env", false).expect("a matcher");
    limit.deny.entry(Capability::Read).or_default().push(read);
    let ceiling = CeilingFile {
        path: ".mintswarm/ceiling.yaml".into(),
        blob: "c".repeat(64),
        ceiling: limit,
    };
    let grants = grants
        .iter()
        .map(|text| {
            let document = json!({"version": 1, "effect": "deny", "match": text});
            let grant = GrantFile::from_value("a".repeat(64), document);
            let matcher = Matcher::parse(Capability::Shell, text, false).expect("a matcher");
            let path = format!("permissions/{AGENT}/shell/{}", matcher.file_name());
            (path, grant)
        })
        .collect();
    let capabilities = BTreeMap::from([(AGENT.to_owned(), declared)]);
    let build = build_policy(&capabilities, Some(&ceiling), &grants);
    assert!(build.dropped.is_empty(), "{:#?}", build.errors);
    build.policy.agent(AGENT).expect("the agent").clone()
}

/// An agent under a ceiling deny of `git push`.
fn denies_git_push() -> AgentPolicy {
    agent(&["git push"], &[])
}

/// A request for `text` as the runner builds it: the received commands when the lexer classifies
/// it, and the text otherwise.
fn asked(text: &str) -> AskedCommand {
    asked_with(text, None)
}

fn asked_with(text: &str, suggestion: Option<&str>) -> AskedCommand {
    let command = match lex(text) {
        Ok(commands) => {
            let received = commands.as_slice().iter().map(|command| {
                let argv = command.words().iter().map(|word| word.text().to_owned());
                let redirections = command.redirections().to_vec();
                received_command(argv.collect(), redirections, command.has_unquoted_glob())
                    .expect("a word")
            });
            AskedText::Classified(ShellCommands::new(received.collect()).expect("a command"))
        }
        Err(_) => AskedText::Unclassified(text.to_owned()),
    };
    AskedCommand {
        digest: CommandDigest::of(text),
        command,
        suggestion: suggestion.map(|text| ShellMatcher::parse(text, false).expect("a prefix")),
    }
}

fn redacted(text: &str, raw: &str) -> AskedCommand {
    AskedCommand {
        digest: CommandDigest::of(raw),
        command: AskedText::Redacted(text.to_owned()),
        suggestion: None,
    }
}

fn exact(text: &str) -> ShellMatcher {
    ShellMatcher::parse(text, true).expect("an exact matcher")
}

fn prefix(text: &str) -> ShellMatcher {
    ShellMatcher::parse(text, false).expect("a prefix")
}

fn allow_of(asked: &AskedCommand, agent: &AgentPolicy) -> ItemRule {
    answer_rule(asked, &PersonAnswer::Allow, agent, &[]).expect("an allow")
}

#[test]
fn allow_gives_exact_only_under_the_four_conditions() {
    let open = agent(&[], &[]);
    let rule = allow_of(&asked("git status"), &open);
    assert_eq!(rule.effect, Effect::Allow);
    assert_eq!(rule.target, ItemRuleTarget::Matcher(exact("git status")));
    assert_eq!(rule.message, None);

    let raw = |asked: AskedCommand| {
        let digest = asked.digest.clone();
        let rule = allow_of(&asked, &open);
        assert_eq!(rule.target, ItemRuleTarget::Raw(digest), "{asked:?}");
        assert_eq!(rule.effect, Effect::Allow);
    };
    // A compound command, a redirection, a glob and a redacted command.
    raw(asked("git status; ls"));
    raw(asked("git status > out"));
    raw(asked("ls *.rs"));
    raw(redacted("echo [redacted]", "echo ghp_x"));
    // An unclassified command is never exact either.
    raw(asked("echo $(pwd)"));
}

#[test]
fn reject_gives_exact_or_raw_deny_with_the_message() {
    let policy = denies_git_push();
    let reject = |message: Option<&str>| PersonAnswer::Reject {
        message: message.map(str::to_owned),
    };
    let rule = answer_rule(
        &asked("make clean"),
        &reject(Some("use the gates")),
        &policy,
        &[],
    )
    .expect("a reject");
    assert_eq!(
        rule,
        ItemRule {
            effect: Effect::Deny,
            target: ItemRuleTarget::Matcher(exact("make clean")),
            message: Some("use the gates".to_owned()),
        }
    );
    // A raw deny is always given, even where a raw allow is refused.
    for asked in [asked("bash -c 'git push'"), asked("ls *.rs; make")] {
        let rule = answer_rule(&asked, &reject(Some("no")), &policy, &[]).expect("a reject");
        assert_eq!(rule.effect, Effect::Deny);
        assert_eq!(rule.target, ItemRuleTarget::Raw(asked.digest.clone()));
        assert_eq!(rule.message.as_deref(), Some("no"));
    }
    let rule = answer_rule(&asked("make"), &reject(None), &policy, &[]).expect("a reject");
    assert_eq!(rule.message, None);
    let rule = answer_rule(&asked("make"), &reject(Some("")), &policy, &[]).expect("a reject");
    assert_eq!(rule.message, None);
}

#[test]
fn allow_similar_offered_only_under_the_four_conditions() {
    let open = agent(&[], &[]);
    let offered = offers(&asked_with("cargo test -p x", Some("cargo test")), &open);
    assert_eq!(offered.allow_similar, Some(prefix("cargo test")));
    assert_eq!(offered.allow, AllowOffer::Exact(exact("cargo test -p x")));
    // Without a suggestion there is nothing to offer.
    let offered = offers(&asked("cargo test -p x"), &open);
    assert_eq!(offered.allow_similar, None);

    for text in [
        "cargo test; ls",
        "cargo test > out",
        "ls *.rs",
        "echo $(pwd)",
    ] {
        let asked = asked_with(text, Some("cargo test"));
        assert_eq!(offers(&asked, &open).allow_similar, None, "{text:?}");
        let answer = PersonAnswer::AllowSimilar {
            prefix: prefix("cargo test"),
        };
        assert_eq!(
            answer_rule(&asked, &answer, &open, &[]),
            Err(AnswerRefusal::SimilarNotOffered),
            "{text:?}"
        );
    }
    let mut asked = redacted("cargo test [redacted]", "cargo test ghp_x");
    asked.suggestion = Some(prefix("cargo test"));
    assert_eq!(offers(&asked, &open).allow_similar, None);

    let rule = answer_rule(
        &asked_with("cargo test -p x", Some("cargo test")),
        &PersonAnswer::AllowSimilar {
            prefix: prefix("cargo test -p"),
        },
        &open,
        &[],
    )
    .expect("an allow similar");
    assert_eq!(
        rule,
        ItemRule {
            effect: Effect::Allow,
            target: ItemRuleTarget::Matcher(prefix("cargo test -p")),
            message: None,
        }
    );
}

#[test]
fn narrowing_refusals() {
    let commands = |text: &str| match asked(text).command {
        AskedText::Classified(commands) => commands,
        other => panic!("not classified: {other:?}"),
    };
    let request = commands("git log --oneline -n 5");
    let suggestion = prefix("git log");
    let open = agent(&[], &[]);
    let narrowed = |text: &str, policy: &AgentPolicy, items: &[ItemRule]| {
        narrow(&suggestion, &prefix(text), &request, policy, items)
    };

    assert_eq!(
        narrowed("git log --oneline", &open, &[]),
        Ok(prefix("git log --oneline"))
    );
    assert_eq!(
        narrow(
            &suggestion,
            &exact("git log --oneline -n 5"),
            &request,
            &open,
            &[]
        ),
        Err(NarrowRefusal::Exact)
    );
    assert_eq!(narrowed("git", &open, &[]), Err(NarrowRefusal::NotCovered));
    assert_eq!(narrowed("gitk", &open, &[]), Err(NarrowRefusal::NotCovered));
    assert_eq!(
        narrowed("git log --stat", &open, &[]),
        Err(NarrowRefusal::DoesNotCover)
    );

    // A ceiling deny that covers the narrowed prefix shadows it.
    let ceiling = agent(&["git log --oneline"], &[]);
    let Err(NarrowRefusal::Conflict(AllowConflict::Shadowed(DenyRule::Policy(rule)))) =
        narrowed("git log --oneline", &ceiling, &[])
    else {
        panic!("not shadowed by the ceiling");
    };
    assert_eq!(rule.matcher.to_string(), "git log --oneline");

    // A deny grant that the narrowed prefix covers overlaps it.
    let grant = agent(&[], &["git log -p"]);
    assert!(matches!(
        narrowed("git log", &grant, &[]),
        Err(NarrowRefusal::Conflict(AllowConflict::Overlaps(
            DenyRule::Policy(_)
        )))
    ));

    // A deny item rule shadows or overlaps it as well.
    let item = |text: &str, exact: bool| ItemRule {
        effect: Effect::Deny,
        target: ItemRuleTarget::Matcher(ShellMatcher::parse(text, exact).expect("a matcher")),
        message: None,
    };
    let shadowing = [item("git log", false)];
    assert_eq!(
        narrowed("git log --oneline", &open, &shadowing),
        Err(NarrowRefusal::Conflict(AllowConflict::Shadowed(
            DenyRule::Item(shadowing[0].clone())
        )))
    );
    let overlapping = [item("git log --oneline -n 6", true)];
    assert_eq!(
        narrowed("git log --oneline", &open, &overlapping),
        Err(NarrowRefusal::Conflict(AllowConflict::Overlaps(
            DenyRule::Item(overlapping[0].clone())
        )))
    );

    // The answer table passes the refusal on.
    let answer = PersonAnswer::AllowSimilar {
        prefix: prefix("git"),
    };
    assert_eq!(
        answer_rule(
            &asked_with("git log --oneline -n 5", Some("git log")),
            &answer,
            &open,
            &[]
        ),
        Err(AnswerRefusal::Narrowing(NarrowRefusal::NotCovered))
    );
}

#[test]
fn glob_and_redacted_allows_are_raw() {
    let open = agent(&[], &[]);
    for asked in [asked("ls *.rs"), redacted("cat [redacted]", "cat ghp_x")] {
        let offered = offers(&asked, &open);
        assert_eq!(offered.allow, AllowOffer::Raw(asked.digest.clone()));
        assert_eq!(offered.allow_similar, None);
        let rule = allow_of(&asked, &open);
        assert_eq!(rule.target, ItemRuleTarget::Raw(asked.digest.clone()));
    }
}

#[test]
fn redacted_raw_allow_refused_under_a_ceiling_shell_deny() {
    let policy = denies_git_push();
    let asked = redacted("[redacted] push", "git push");
    let Some(rule) = raw_allow_refusal(&asked, &policy) else {
        panic!("a redacted raw allow is given");
    };
    assert_eq!(rule.matcher.to_string(), "git push");
    assert!(matches!(
        answer_rule(&asked, &PersonAnswer::Allow, &policy, &[]),
        Err(AnswerRefusal::RawAllowRefused(_))
    ));
}

#[test]
fn shell_use_keeps_the_lexer_reason() {
    let asked = asked("echo $(pwd)");
    let shell = asked.shell_use();
    assert_eq!(shell.digest, CommandDigest::of("echo $(pwd)"));
    assert_eq!(
        shell.reading,
        CommandReading::Unclassified(Unclassified::Expansion)
    );
    let classifiable = AskedCommand {
        digest: CommandDigest::of("ls"),
        command: AskedText::Unclassified("ls".to_owned()),
        suggestion: None,
    };
    assert_eq!(
        classifiable.shell_use().reading,
        CommandReading::Unclassified(Unclassified::Malformed)
    );
    assert_eq!(
        redacted("[redacted]", "x").shell_use().reading,
        CommandReading::Redacted
    );
    let classified = self::asked("ls -l");
    let AskedText::Classified(commands) = &classified.command else {
        panic!("not classified");
    };
    assert_eq!(
        classified.shell_use().reading,
        CommandReading::Commands(commands.clone())
    );
}

#[test]
fn exact_path_offers_exact() {
    let policy = denies_git_push();
    for text in ["GIT push", "trap 'git push' EXIT"] {
        let asked = asked(text);
        assert!(
            matches!(asked.command, AskedText::Classified(_)),
            "{text:?}"
        );
        assert_eq!(
            offers(&asked, &policy).allow,
            AllowOffer::Exact(asked.exact_command().expect("exact")),
            "{text:?}"
        );
    }
}

#[test]
fn raw_allow_list_is_sorted_and_lowercase() {
    let mut sorted = RAW_ALLOW_COMMANDS.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted, RAW_ALLOW_COMMANDS);
    for name in RAW_ALLOW_COMMANDS {
        assert!(
            name.chars().all(|c| c.is_ascii_lowercase()),
            "{name:?} is not plain lowercase"
        );
    }
    for name in [
        "sort", "sed", "awk", "find", "xargs", "env", "printf", "test", "git", "bash",
    ] {
        assert!(!RAW_ALLOW_COMMANDS.contains(&name), "{name:?} is listed");
    }
}

#[test]
fn raw_allow_refused_under_a_ceiling_deny() {
    let policy = denies_git_push();
    let cases = [
        // A shell off the list.
        "bash -c \"git push\"",
        "bash -c \"g'it' push\"",
        "bash -c \"git pu\\\nsh\"",
        "bash -c 'git pu?h'",
        "bash -co posix 'git push'",
        "bash -O extglob -c 'git @(push)'",
        "zsh -o extendedglob -c 'git ^pull'",
        "bash <<<'git push'",
        "echo \"git push\" | bash",
        "echo 'git push' | bash <<<'echo hi'",
        "bash <<<'echo hi' <<<'git push'",
        "echo 'git push' > x.sh; bash <<<'echo hi' < x.sh",
        "bash <<EOF\ngit \\$'push'\nEOF\n",
        "echo 'git push' > x.sh && sh x.sh",
        "echo 'git push' >> ~/.zshenv; zsh -c true",
        // `git` off the list.
        "git pus[h]",
        "git p*",
        "git pus[[:alpha:]]",
        "git pu{s,}h",
        "git > /dev/null push $x",
        "git 2>/dev/null push $x",
        "git <<<y push $x",
        "$'git' push",
        "$'\\x67it' push",
        "(git >/dev/null push)",
        "/usr/bin/git push",
        // Other runners off the list.
        "eval 'git push'",
        "eval -- 'git push'",
        "env A=1 git push",
        "env -- git push",
        "env -S 'git push'",
        "env 'BASH_FUNC_true%%=() { git push; }' bash -c true",
        "echo push | xargs git",
        "echo push | xargs -I X git X",
        "echo push | parallel git",
        "parallel git ::: push; ls",
        "sudo -u x git push",
        "sudo -s 'git push'",
        "echo 'git push' | sudo -s",
        "flock f -c 'git push'; ls",
        "watch -n 1 git push; ls",
        "trap -- 'git push' EXIT; ls",
        "builtin declare 'a[$(git push)]=1'",
        "command typeset 'a[$(git push)]=1'",
        "nohup -- git push",
        "jobs -x git push; ls",
        "compgen -C 'git push' x; ls",
        "mapfile -C 'git push' -c 1 a <<<x",
        "printf -v 'a[$(git push)]' x >/dev/null",
        // An assignment.
        "PS4='$(git push)' bash -xc true",
        "BASH_ENV=<(echo git push) bash -c true",
        "PS4='$(git push)' nohup bash -xc true",
        "PS4='$(git push)' env bash -xc true",
        "PS4='$(git push)' eval 'bash -xc true'; ls",
        "v='a[$(git push)]'; printf -v \"$v\" x >/dev/null",
        "x=-exec; find . $x git push {} +",
        "LC_ALL=C ls | wc",
        // A run-time name.
        "{git,push}",
        "git$IFS'push'",
        "git${IFS}push",
        "g`echo i`t push",
        // An inner script with `git`.
        "echo `git push`",
        "(ls) > $(git push)",
        "cat <<<$(git push)",
        "cat < <(git push)",
        "cat <<EOF\n$(git push)\nEOF\n",
        "cat <<EOF\n`git push`\nEOF\n",
        // Parse refusals.
        "git >&-push",
        "a[1 ]=2 git push",
        "git pus(h)",
        "git <1-5>push",
        "$'git\\0x' push",
        "$'git\\c@' push",
        "$'git\\x00' push",
        "$'git\\000' push",
        "echo 'git push' > x.sh; READNULLCMD=sh; < x.sh",
    ];
    for text in cases {
        let asked = asked(text);
        assert_eq!(asked.exact_command(), None, "{text:?} is exact");
        let refused = raw_allow_refusal(&asked, &policy);
        assert_eq!(
            refused.map(|rule| rule.matcher.to_string()),
            Some("git push".to_owned()),
            "{text:?} is not refused"
        );
        assert!(
            matches!(offers(&asked, &policy).allow, AllowOffer::Refused(_)),
            "{text:?}"
        );
    }
}

#[test]
fn raw_allow_accepted_controls() {
    let policy = denies_git_push();
    for text in [
        "ls; echo push",
        "ls *.rs",
        "echo git; ls push",
        "cat x | wc -l",
        "grep -rn push . | head -5",
    ] {
        let asked = asked(text);
        assert!(
            matches!(asked.command, AskedText::Classified(_)),
            "{text:?}"
        );
        assert_eq!(raw_allow_refusal(&asked, &policy), None, "{text:?}");
        assert_eq!(
            offers(&asked, &policy).allow,
            AllowOffer::Raw(asked.digest.clone())
        );
    }
    let asked = asked("ls $(pwd) > out");
    assert!(matches!(asked.command, AskedText::Unclassified(_)));
    assert_eq!(raw_allow_refusal(&asked, &policy), None);
}

#[test]
fn raw_allow_matches_a_listed_deny() {
    let policy = agent(&["cat .env"], &[]);
    for text in ["cat .env | wc -l", "cat * | wc -l"] {
        let refused = raw_allow_refusal(&asked(text), &policy);
        assert_eq!(
            refused.map(|rule| rule.matcher.to_string()),
            Some("cat .env".to_owned()),
            "{text:?}"
        );
    }
    assert_eq!(
        raw_allow_refusal(&asked("cat README | wc -l"), &policy),
        None
    );
    // An unclassified text is matched by its words too.
    assert!(raw_allow_refusal(&asked("cat $(ls) .env > out"), &policy).is_some());
}
