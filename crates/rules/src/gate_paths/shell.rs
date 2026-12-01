//! The shell load sites: `source P` and `. P`, and `bash P` and `python3 P` after any options and
//! their arguments (none at `-c`, or `-m` for `python3`), at a command position, with `P` a
//! literal path. A command position is a line's first word or the word after a separator word, or
//! after a word ending in `;`. And the lines of a script that climb, for a script a crate test
//! runs.

use mintswarm_config::shlex_split;

use super::{Found, from_dirs, parent, resolve};

/// The words after which a command starts.
const SEPARATORS: [&str; 7] = [";", "&&", "||", "|", "then", "do", "else"];

/// The loads `text`, the shell script at `script`, names, with `dirs` the gate's working
/// directories. A path is taken from the script's directory first.
pub(super) fn scan(script: &str, text: &str, dirs: &[String]) -> Vec<Found> {
    let here = parent(script);
    let mut out = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let Ok(words) = shlex_split(uncommented(line)) else {
            continue;
        };
        // A word ending in `;` ends its command, as `true;` does in `if true; then`.
        let words: Vec<(&str, bool)> = words
            .iter()
            .map(|word| match word.strip_suffix(';') {
                Some(rest) if !rest.is_empty() => (rest, true),
                _ => (word.as_str(), false),
            })
            .collect();
        let mut command = true;
        for (at, &(word, ends)) in words.iter().enumerate() {
            if SEPARATORS.contains(&word) {
                command = true;
                continue;
            }
            let start = command;
            command = ends;
            if !start {
                continue;
            }
            let path = match word {
                "source" | "." => words.get(at + 1).map(|&(word, _)| word),
                "bash" | "python3" => interpreted(word, &words[at + 1..]),
                _ => None,
            };
            let Some(path) = path.filter(|path| literal(path)) else {
                continue;
            };
            let mut candidates: Vec<String> = resolve(here, path).into_iter().collect();
            candidates.extend(from_dirs(dirs, path));
            out.push(Found {
                line: index + 1,
                candidates,
                dirs: false,
            });
        }
    }
    out
}

/// The lines of the shell script `text` with a word outside comments that has a `..` part.
pub(super) fn escapes(text: &str) -> Vec<usize> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| {
            shlex_split(uncommented(line)).is_ok_and(|words| {
                words
                    .iter()
                    .any(|word| word.split('/').any(|part| part == ".."))
            })
        })
        .map(|(index, _)| index + 1)
        .collect()
}

/// The script `bash` or `python3` (`interpreter`) runs, given the words after it: the first word
/// that is not an option, past the argument of an option that takes one. `-c` (and `-m` for
/// `python3`) runs no script file, so it gives none.
fn interpreted<'a>(interpreter: &str, words: &[(&'a str, bool)]) -> Option<&'a str> {
    let (takes_argument, no_script): (&[&str], &[&str]) = match interpreter {
        "bash" => (&["-o", "+o", "-O", "+O"], &["-c"]),
        _ => (&["-W", "-X"], &["-c", "-m"]),
    };
    let mut words = words.iter().map(|&(word, _)| word);
    while let Some(word) = words.next() {
        if no_script.contains(&word) {
            return None;
        }
        if takes_argument.contains(&word) {
            words.next();
            continue;
        }
        if !word.starts_with(['-', '+']) {
            return Some(word);
        }
    }
    None
}

/// Whether `path` is a literal: no expansion and no glob.
fn literal(path: &str) -> bool {
    !path.is_empty() && !path.contains(['$', '`', '*', '?', '['])
}

/// `line` up to a `#` that starts a word outside quotes.
fn uncommented(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut previous = ' ';
    for (at, c) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if let Some(open) = quote {
            if c == open {
                quote = None;
            } else if c == '\\' && open == '"' {
                escaped = true;
            }
        } else if c == '\\' {
            escaped = true;
        } else if c == '\'' || c == '"' {
            quote = Some(c);
        } else if c == '#' && previous.is_whitespace() {
            return &line[..at];
        }
        previous = c;
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_start_words_outside_quotes() {
        assert_eq!(uncommented("a b # c"), "a b ");
        assert_eq!(uncommented("# c"), "");
        assert_eq!(uncommented("a#b 'x # y' \"#\""), "a#b 'x # y' \"#\"");
    }
}
