//! Ports of Python's `shlex` splitting, with one state machine and one set of errors:
//!
//! - [`shlex_split`], Python's `shlex.split`: the config schema checks that every
//!   `pipeline.gates.run` and formatter command splits with it;
//! - [`shell_words`], `shell_words` of the plan floor's `floor.py`, which also puts shell
//!   punctuation in words of its own: the gate paths rule and the readiness check read the words
//!   of gate commands with it.
//!
//! Their errors are worded here, never in Python's text.

/// Why a command does not split as Python's `shlex.split` splits it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitError {
    /// A quote is not closed.
    NoClosingQuotation,
    /// A backslash ends the text.
    NoEscapedCharacter,
}

impl std::fmt::Display for SplitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SplitError::NoClosingQuotation => "a quote is not closed",
            SplitError::NoEscapedCharacter => "a backslash ends the command",
        })
    }
}

/// Python's `shlex.split(text)`: POSIX mode, comments off, whitespace splitting.
///
/// Whitespace is space, tab, carriage return and newline. Outside quotes a backslash takes the
/// next character as it is; inside double quotes it does so only before `"` or `\`, and is kept
/// otherwise; inside single quotes it is an ordinary character. An empty quoted string is a word.
pub fn shlex_split(text: &str) -> Result<Vec<String>, SplitError> {
    split(text, false)
}

/// The words of `text` as Python's `shlex.shlex(text, posix=True, punctuation_chars=True)`
/// gives them with `whitespace_split = True` and `commenters = ""`: [`shlex_split`]'s words, with
/// every run of the shell punctuation `();<>|&` outside quotes a word of its own, which also ends
/// the word before it. An escaped or quoted punctuation character is a plain character of its
/// word, so `\)` alone gives the word `)` and `'a;b'` the word `a;b`.
pub fn shell_words(text: &str) -> Result<Vec<String>, SplitError> {
    split(text, true)
}

/// The shell punctuation [`shell_words`] puts in words of its own.
fn is_punctuation(c: char) -> bool {
    matches!(c, '(' | ')' | ';' | '<' | '>' | '|' | '&')
}

/// Whether `word` is made only of the shell punctuation `();<>|&` that [`shell_words`] puts in
/// words of its own, as `floor.py`'s `gate_words` tests a word; an empty word counts, as there.
pub fn is_shell_punctuation(word: &str) -> bool {
    word.chars().all(is_punctuation)
}

/// The state machine of both splitters; `punctuation` makes runs of [`is_punctuation`]
/// characters words of their own.
fn split(text: &str, punctuation: bool) -> Result<Vec<String>, SplitError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum State {
        Between,
        Word,
        Punctuation,
        Quote(char),
        Escape(Option<char>),
    }
    let mut words = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut state = State::Between;
    for c in text.chars() {
        let space = matches!(c, ' ' | '\t' | '\r' | '\n');
        let punct = punctuation && is_punctuation(c);
        // A punctuation character ends a word, and any other character ends a run of
        // punctuation; the character then starts the next word.
        let ends = match state {
            State::Word => punct,
            State::Punctuation => !space && !punct,
            _ => false,
        };
        if ends {
            words.push(std::mem::take(&mut token));
            quoted = false;
            state = State::Between;
        }
        match state {
            State::Between | State::Word | State::Punctuation => {
                if space {
                    if state != State::Between {
                        words.push(std::mem::take(&mut token));
                        quoted = false;
                    }
                    state = State::Between;
                } else if punct {
                    token.push(c);
                    state = State::Punctuation;
                } else if c == '\\' {
                    state = State::Escape(None);
                } else if c == '\'' || c == '"' {
                    quoted = true;
                    state = State::Quote(c);
                } else {
                    token.push(c);
                    state = State::Word;
                }
            }
            State::Quote(quote) => {
                if c == quote {
                    state = State::Word;
                } else if c == '\\' && quote == '"' {
                    state = State::Escape(Some(quote));
                } else {
                    token.push(c);
                }
            }
            State::Escape(within) => {
                if let Some(quote) = within
                    && c != quote
                    && c != '\\'
                {
                    token.push('\\');
                }
                token.push(c);
                state = within.map_or(State::Word, State::Quote);
            }
        }
    }
    match state {
        State::Quote(_) => Err(SplitError::NoClosingQuotation),
        State::Escape(_) => Err(SplitError::NoEscapedCharacter),
        State::Word | State::Punctuation => {
            words.push(token);
            Ok(words)
        }
        State::Between => {
            if quoted || !token.is_empty() {
                words.push(token);
            }
            Ok(words)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(text: &str) -> Vec<String> {
        shlex_split(text).unwrap_or_default()
    }

    #[test]
    fn splits_as_posix_shlex() {
        assert_eq!(split("a  b\tc"), ["a", "b", "c"]);
        assert_eq!(split("a'b c'd"), ["ab cd"]);
        assert_eq!(split(r#""a\"b\\c\d""#), [r#"a"b\c\d"#]);
        assert_eq!(split(r"a\ b \x"), ["a b", "x"]);
        assert_eq!(split(r"'a\b'"), [r"a\b"]);
        assert_eq!(split("'' x"), ["", "x"]);
        assert_eq!(split("a # b"), ["a", "#", "b"]);
        assert_eq!(split("x && y"), ["x", "&&", "y"]);
        assert_eq!(shlex_split("'a"), Err(SplitError::NoClosingQuotation));
        assert_eq!(shlex_split("a\\"), Err(SplitError::NoEscapedCharacter));
    }

    #[test]
    fn finds_unclosed_quotes_and_escapes() {
        assert!(shlex_split("cd ./web && bash x.sh").is_ok());
        assert!(shlex_split(r#"echo "a \" b" 'c\'"#).is_ok());
        assert_eq!(shlex_split("echo 'a"), Err(SplitError::NoClosingQuotation));
        assert_eq!(shlex_split("echo \"a"), Err(SplitError::NoClosingQuotation));
        assert_eq!(shlex_split("echo a\\"), Err(SplitError::NoEscapedCharacter));
        assert_eq!(
            shlex_split("echo \"a\\"),
            Err(SplitError::NoEscapedCharacter)
        );
    }

    fn words(text: &str) -> Vec<String> {
        shell_words(text).unwrap_or_default()
    }

    /// The expected words are what Python's `shlex.shlex(text, posix=True,
    /// punctuation_chars=True)` gives with `whitespace_split = True` and `commenters = ""`.
    #[test]
    fn splits_shell_punctuation_as_python_does() {
        assert_eq!(
            words(r"(cd web && find . \) && node run.mjs)"),
            [
                "(", "cd", "web", "&&", "find", ".", ")", "&&", "node", "run.mjs", ")"
            ]
        );
        assert_eq!(
            words("(cd web && case $X in a) node run.mjs;; esac)"),
            [
                "(", "cd", "web", "&&", "case", "$X", "in", "a", ")", "node", "run.mjs", ";;",
                "esac", ")"
            ]
        );
        assert_eq!(words("cat '(&)'"), ["cat", "(&)"]);
        assert_eq!(words("bash 'tools/x.sh;y'"), ["bash", "tools/x.sh;y"]);
        assert_eq!(words("true >>tools/x.txt"), ["true", ">>", "tools/x.txt"]);
        assert_eq!(words("cargo build;true"), ["cargo", "build", ";", "true"]);
        assert_eq!(words(r#"a"b"(c"#), ["ab", "(", "c"]);
        assert_eq!(words("x 2>&1"), ["x", "2", ">&", "1"]);
    }

    #[test]
    fn punctuation_words_are_made_only_of_shell_punctuation() {
        for word in [";", ";;", ")&&", ">>", ">&", "(", ""] {
            assert!(is_shell_punctuation(word), "{word:?}");
        }
        for word in ["a;", "x", "2", "(&)x", "#"] {
            assert!(!is_shell_punctuation(word), "{word:?}");
        }
    }

    #[test]
    fn shell_words_fail_as_shlex_split_does() {
        assert_eq!(shell_words("echo 'a"), Err(SplitError::NoClosingQuotation));
        assert_eq!(shell_words("a\\"), Err(SplitError::NoEscapedCharacter));
    }

    #[test]
    fn errors_display_in_the_ports_words() {
        assert_eq!(
            SplitError::NoClosingQuotation.to_string(),
            "a quote is not closed"
        );
        assert_eq!(
            SplitError::NoEscapedCharacter.to_string(),
            "a backslash ends the command"
        );
    }
}
