//! The raw-allow test: whether a person may allow a command by the digest of its raw text under
//! the agent's ceiling shell denies.
//!
//! A raw allow matches the command whatever its text runs, so under a ceiling shell deny it is
//! offered only when the test can see every command the text reaches, finds each on
//! [`RAW_ALLOW_COMMANDS`] with no assignment, and finds that no deny's words can begin one of
//! them. Everything else refuses it, and reject stays offered.

use super::parse::{Arg, Command, Redirection, Script, Word, parse};
use super::{AgentPolicy, AskedCommand, AskedText, Matcher, PolicyRule, RuleSource, ShellCommands};

/// The commands a raw allow may reach under a ceiling shell deny, sorted. A command is listed only
/// when, whatever its arguments, environment and configuration files, it starts no other process,
/// evaluates no text as code or as an expression with side effects, and reads no file that names
/// a program to run, in its GNU, BSD and macOS forms and in the builtin a default bash or zsh has.
/// What a listed command writes is not judged: each can write a file through a redirection.
#[rustfmt::skip]
pub const RAW_ALLOW_COMMANDS: &[&str] = &[
    // Prints a path's last part.
    "basename",
    // Copies files or its input to its output.
    "cat",
    // Compares two files byte by byte.
    "cmp",
    // Compares two sorted files line by line.
    "comm",
    // Prints selected fields or characters of lines.
    "cut",
    // Prints or sets the clock; its format is text, never code.
    "date",
    // Prints a path's directory part.
    "dirname",
    // Prints its arguments.
    "echo",
    // Fails, doing nothing.
    "false",
    // Searches files for a pattern; its patterns match, never run.
    "grep",
    // Prints the first lines of files.
    "head",
    // Lists directory entries.
    "ls",
    // Numbers lines.
    "nl",
    // Dumps files in octal and other forms.
    "od",
    // Prints the working directory.
    "pwd",
    // Prints a resolved path.
    "realpath",
    // Reverses the characters of each line.
    "rev",
    // Prints file status.
    "stat",
    // Prints lines in reverse order.
    "tac",
    // Prints the last lines of files.
    "tail",
    // Translates or deletes characters.
    "tr",
    // Folds repeated adjacent lines.
    "uniq",
    // Counts lines, words and bytes.
    "wc",
];

/// The ceiling shell deny that refuses a raw allow of `asked` for `agent`, or `None` when a raw
/// allow may be given. With no ceiling shell deny nothing is refused, since there is no ceiling
/// deny a raw allow could get past. The deny whose words can begin a reached command is given
/// when there is one, and the first ceiling shell deny for every other refusal.
pub fn raw_allow_refusal<'a>(
    asked: &AskedCommand,
    agent: &'a AgentPolicy,
) -> Option<&'a PolicyRule> {
    let denies: Vec<(&PolicyRule, &[String])> = agent
        .deny
        .iter()
        .filter(|rule| matches!(rule.source, RuleSource::Ceiling { .. }))
        .filter_map(|rule| match &rule.matcher {
            Matcher::Shell(matcher) => Some((rule, matcher.tokens())),
            Matcher::Path(_) => None,
        })
        .collect();
    let (first, _) = *denies.first()?;
    let reached = match &asked.command {
        AskedText::Redacted(_) => return Some(first),
        AskedText::Classified(commands) => classified(commands),
        AskedText::Unclassified(text) => match parse(text) {
            Ok(script) => {
                let mut reached = Vec::new();
                walk_script(&script, &mut reached);
                reached
            }
            Err(_) => return Some(first),
        },
    };
    for command in &reached {
        let Some(argv) = command.listed_argv() else {
            return Some(first);
        };
        if let Some((rule, _)) = denies.iter().find(|(_, words)| can_begin(words, argv)) {
            return Some(rule);
        }
    }
    None
}

/// A simple command the test reached.
struct Reached {
    has_assignment: bool,
    argv: Vec<Arg>,
}

impl Reached {
    /// The argv when the command has no assignment and a literal name on the list.
    fn listed_argv(&self) -> Option<&[Arg]> {
        let listed = match self.argv.first() {
            Some(Arg::Literal(name)) => RAW_ALLOW_COMMANDS.contains(&name.as_str()),
            _ => false,
        };
        (listed && !self.has_assignment).then_some(self.argv.as_slice())
    }
}

/// The received simple commands, as they stand. The lexer has already refused every assignment,
/// substitution, here-document and process substitution in them. The glob mark is set on every
/// word of a command that holds one, so it is ignored for the name, and then every later word
/// stands for any words.
fn classified(commands: &ShellCommands) -> Vec<Reached> {
    let reached = |command: &super::SimpleCommand| {
        let glob = command.has_unquoted_glob();
        let words = command.words();
        let rest = words.iter().skip(1).map(|word| {
            if glob {
                Arg::Any
            } else {
                Arg::Literal(word.text().to_owned())
            }
        });
        let name = words
            .iter()
            .take(1)
            .map(|word| Arg::Literal(word.text().to_owned()));
        Reached {
            has_assignment: false,
            argv: name.chain(rest).collect(),
        }
    };
    commands.as_slice().iter().map(reached).collect()
}

/// Every simple command of `script`, its inner scripts' included.
fn walk_script(script: &Script, reached: &mut Vec<Reached>) {
    for pipeline in script.pipelines() {
        for command in pipeline.commands() {
            match command {
                Command::Simple {
                    assignments,
                    words,
                    redirections,
                } => {
                    reached.push(Reached {
                        has_assignment: !assignments.is_empty(),
                        argv: words.iter().map(Word::argv).collect(),
                    });
                    for assignment in assignments {
                        walk_word(&assignment.value, reached);
                    }
                    for word in words {
                        walk_word(word, reached);
                    }
                    walk_redirections(redirections, reached);
                }
                Command::Subshell {
                    script,
                    redirections,
                }
                | Command::Group {
                    script,
                    redirections,
                } => {
                    walk_script(script, reached);
                    walk_redirections(redirections, reached);
                }
            }
        }
    }
}

fn walk_word(word: &Word, reached: &mut Vec<Reached>) {
    for script in word.inner_scripts() {
        walk_script(script, reached);
    }
}

fn walk_redirections(redirections: &[Redirection], reached: &mut Vec<Reached>) {
    for redirection in redirections {
        walk_word(&redirection.target, reached);
        if let Some(body) = &redirection.here_document {
            walk_word(body, reached);
        }
    }
}

/// Whether the deny's `words` can be the first words of `argv`: a literal must equal the deny's
/// word, and [`Arg::Any`] stands for any number of words, so it can take all the rest.
fn can_begin(words: &[String], argv: &[Arg]) -> bool {
    let mut argv = argv.iter();
    for word in words {
        match argv.next() {
            None => return false,
            Some(Arg::Any) => return true,
            Some(Arg::Literal(text)) if text != word => return false,
            Some(Arg::Literal(_)) => {}
        }
    }
    true
}
