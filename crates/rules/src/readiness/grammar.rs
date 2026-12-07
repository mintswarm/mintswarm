//! The gate-command reader: a small allow-list grammar over a gate command's raw text, not a
//! model of bash's lexer, so what is read is what bash reads.
//!
//! A command outside the grammar gives a [`CommandError`]. The grammar:
//!
//! - Characters: only ASCII letters and digits, space, newline and `._/:=+,@%-`, which make
//!   words, and `;`, `|`, `&` and `>`, which make operators and redirections. Nothing is quoted,
//!   escaped, expanded, substituted, grouped or commented out.
//! - Splitting: on spaces and newlines, then each piece on `&&`, `||`, `;` and `|`, tried in that
//!   order. A newline or an operator ends a simple command; `&&`, `||` and `|` must not end the
//!   command. `>/dev/null`, `2>/dev/null`, `2>&1` and `>&2` are dropped, and any other piece
//!   holding `>` or `&` is unreadable.
//! - A simple command is any of [`RESERVED`], then the command word and its arguments. No option
//!   of any program is modelled: the [`PREFIXES`], a command word holding `=` or starting with
//!   `+`, and a builtin outside [`ALLOWED_BUILTINS`] are unreadable.
//! - cd is readable only as `cd ./DIR` (or `cd .`) in a command joined by `&&` alone, and DIR,
//!   from the directory the cds before it lead to, must be the root or a tracked directory.
//! - An interpreter of [`INTERPRETERS`] is readable only as `INTERPRETER SCRIPT [ARGUMENTS...]`.
//!
//! [`script_problem`] then says why a readable simple command runs code that no tracked regular
//! file it names holds: a wrapper, `find -exec`, a task runner, an interpreter the reader does not
//! model, an untracked script or command path, with the `node_modules/.bin` relaxation of
//! [`locked_binary`]. make runs tracked code only in the form [`make_problem`] reads.

use std::collections::BTreeSet;
use std::fmt;

use crate::py::repr_str;

/// The interpreters the reader knows; the word right after each is its script.
pub const INTERPRETERS: [&str; 11] = [
    "bash", "sh", "zsh", "dash", "python", "python3", "node", "perl", "ruby", "source", ".",
];

/// The prefixes that take options and then run another word, which the reader does not read.
pub const PREFIXES: [&str; 4] = ["env", "exec", "time", "command"];

/// The interpreters the reader does not model, separated by spaces.
pub const UNMODELLED: &str = concat!(
    "awk gawk mawk nawk ksh mksh ash fish csh tcsh busybox pypy pypy3 python2 nodejs deno bun ",
    "php lua luajit tclsh wish Rscript osascript expect pwsh ts-node tsx"
);

/// The names whose versioned forms, such as `python3.12`, are interpreters the reader does not
/// model: a name, a digit, then digits and dots.
pub const VERSIONED: [&str; 11] = [
    "python", "pypy", "perl", "ruby", "node", "php", "lua", "bash", "zsh", "ksh", "tclsh",
];

/// The wrappers that run another command, separated by spaces.
pub const WRAPPERS: &str = concat!(
    "timeout nice nohup stdbuf xargs sudo doas su setsid flock watch parallel chroot ionice ",
    "taskset caffeinate unbuffer script nsenter unshare npx bunx"
);

/// The `find` actions that run another command.
pub const FIND_EXEC: [&str; 4] = ["-exec", "-execdir", "-ok", "-okdir"];

/// The makes, task runners that run tracked code only in the form [`make_problem`] reads.
pub const MAKES: [&str; 2] = ["make", "gmake"];

/// The task runners, which run what an untracked recipe says.
pub const TASK_RUNNERS: [&str; 9] = [
    "make", "gmake", "just", "yarn", "pnpm", "rake", "tox", "nox", "invoke",
];

/// The programs whose subcommands, separated by spaces, run what an untracked recipe says.
pub const SUBCOMMAND_RUNNERS: [(&str, &str); 8] = [
    ("npm", "run run-script exec x test t start restart stop"),
    ("bun", "run x"),
    ("uv", "run"),
    ("poetry", "run"),
    ("pdm", "run"),
    ("hatch", "run"),
    ("pipenv", "run"),
    ("bundle", "exec"),
];

/// The characters of a word, besides ASCII letters and digits.
pub const WORD_PUNCTUATION: &str = "._/:=+,@%-";

/// The characters of operators and redirections, besides space and newline.
pub const OPERATOR_CHARACTERS: &str = ";|&>";

/// The operators, tried in this order so that `||` is never read as two `|`.
pub const OPERATORS: [&str; 4] = ["&&", "||", ";", "|"];

/// The redirections, dropped from a simple command.
pub const REDIRECTIONS: [&str; 4] = [">/dev/null", "2>/dev/null", "2>&1", ">&2"];

/// The builtins a command may run, which evaluate nothing whatever their arguments.
pub const ALLOWED_BUILTINS: [&str; 9] = [
    ":", "true", "false", "echo", "test", "pwd", "exit", "shift", "wait",
];

/// The reserved words that may start a simple command.
pub const RESERVED: [&str; 9] = [
    "if", "then", "else", "elif", "fi", "do", "done", "while", "until",
];

/// cd, read on its own terms.
pub const CD: &str = "cd";

/// The lockfiles that pin a `node_modules/.bin` binary.
pub const LOCKFILES: [&str; 2] = ["pnpm-lock.yaml", "package-lock.json"];

/// Tools a tracked script run by a gate needs that no gate names as a command word, so
/// gate-tools checks them too.
pub const SCRIPT_TOOLS: [(&str, &[&str]); 2] = [
    (".mintswarm/dogfood/web-install.sh", &["pnpm"]),
    ("Makefile", &["cargo", "cargo-sweep", "cargo-nextest"]),
];

/// Every bash builtin and keyword; outside [`ALLOWED_BUILTINS`], and apart from the prefixes,
/// `source` and `.`, unreadable.
pub const BUILTINS: [&str; 85] = [
    ":",
    ".",
    "[",
    "[[",
    "]]",
    "((",
    "))",
    "alias",
    "bg",
    "bind",
    "break",
    "builtin",
    "caller",
    "case",
    "cd",
    "command",
    "compgen",
    "complete",
    "compopt",
    "continue",
    "coproc",
    "declare",
    "dirs",
    "disown",
    "do",
    "done",
    "echo",
    "elif",
    "else",
    "enable",
    "esac",
    "eval",
    "exec",
    "exit",
    "export",
    "false",
    "fc",
    "fg",
    "fi",
    "for",
    "function",
    "getopts",
    "hash",
    "help",
    "history",
    "if",
    "in",
    "jobs",
    "kill",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "printf",
    "pushd",
    "pwd",
    "read",
    "readarray",
    "readonly",
    "return",
    "select",
    "set",
    "shift",
    "shopt",
    "source",
    "suspend",
    "test",
    "then",
    "time",
    "times",
    "trap",
    "true",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "until",
    "wait",
    "while",
    "{",
    "}",
    "!",
];

/// A gate command the reader cannot read, with why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandError(String);

impl CommandError {
    fn new(message: impl Into<String>) -> Self {
        CommandError(message.into())
    }

    /// Why the command cannot be read, worded to follow `gate <name>: `.
    pub fn message(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CommandError {}

/// Whether `word` is one of the space-separated `words`.
pub fn listed(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|listed| listed == word)
}

/// Whether `word` is a bash builtin or keyword.
pub fn is_builtin(word: &str) -> bool {
    BUILTINS.contains(&word)
}

fn is_word_character(c: char) -> bool {
    c.is_ascii_alphanumeric() || WORD_PUNCTUATION.contains(c)
}

fn is_command_character(c: char) -> bool {
    is_word_character(c) || c == ' ' || c == '\n' || OPERATOR_CHARACTERS.contains(c)
}

fn is_word(piece: &str) -> bool {
    !piece.is_empty() && piece.chars().all(is_word_character)
}

/// One piece of a chunk split on the operators.
enum Piece<'a> {
    Text(&'a str),
    Operator(&'static str),
}

/// `chunk` split on [`OPERATORS`], scanning left to right and trying them in order at each
/// position; the text between them is kept, empty text included.
fn split_operators(chunk: &str) -> Vec<Piece<'_>> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while at < chunk.len() {
        match OPERATORS.iter().find(|op| chunk[at..].starts_with(**op)) {
            Some(op) => {
                pieces.push(Piece::Text(&chunk[start..at]));
                pieces.push(Piece::Operator(op));
                at += op.len();
                start = at;
            }
            None => at += chunk[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    pieces.push(Piece::Text(&chunk[start..]));
    pieces
}

/// The simple commands of a gate command, each a list of words.
pub fn simple_commands(command: &str) -> Result<Vec<Vec<String>>, CommandError> {
    if let Some(c) = command.chars().find(|c| !is_command_character(*c)) {
        return Err(CommandError::new(format!(
            "it holds {}, which the check does not read",
            repr_str(&c.to_string())
        )));
    }
    let mut commands = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut pending: Option<&str> = None;
    for line in command.split('\n') {
        for chunk in line.split(' ') {
            for piece in split_operators(chunk) {
                match piece {
                    Piece::Operator(op) => {
                        if current.is_empty() {
                            return Err(CommandError::new(format!(
                                "it has {} without a command before it, which the check does not read",
                                repr_str(op)
                            )));
                        }
                        commands.push(std::mem::take(&mut current));
                        pending = Some(op);
                    }
                    Piece::Text(text) if text.is_empty() || REDIRECTIONS.contains(&text) => {}
                    Piece::Text(text) if is_word(text) => {
                        current.push(text.to_owned());
                        pending = None;
                    }
                    Piece::Text(text) => {
                        return Err(CommandError::new(format!(
                            "it holds {}, which the check does not read",
                            repr_str(text)
                        )));
                    }
                }
            }
        }
        if !current.is_empty() {
            commands.push(std::mem::take(&mut current));
        }
    }
    if let Some(op) = pending.filter(|op| matches!(*op, "&&" | "||" | "|")) {
        return Err(CommandError::new(format!(
            "it ends with {}, which the check does not read",
            repr_str(op)
        )));
    }
    Ok(commands)
}

/// The words from the command word on, empty when there is none.
pub fn command_word(words: &[String]) -> Result<Vec<String>, CommandError> {
    let start = words
        .iter()
        .position(|word| !RESERVED.contains(&word.as_str()))
        .unwrap_or(words.len());
    let rest = &words[start..];
    let Some(first) = rest.first() else {
        return Ok(Vec::new());
    };
    let first = first.as_str();
    if first.contains('=') {
        return Err(CommandError::new(format!(
            "its command word {first} holds =, which the check does not read"
        )));
    }
    if first.starts_with('+') {
        return Err(CommandError::new(format!(
            "its command word {first} starts with +, which the check does not read"
        )));
    }
    if PREFIXES.contains(&first) {
        return Err(CommandError::new(format!(
            "it runs {first}, a prefix the check does not read"
        )));
    }
    if INTERPRETERS.contains(&first) {
        let Some(script) = rest.get(1) else {
            return Err(CommandError::new(format!(
                "{first} is given no script, which the check does not read"
            )));
        };
        if script.starts_with(['-', '+']) {
            return Err(CommandError::new(format!(
                "{first} is given {script} before its script, an option the check does not read"
            )));
        }
    } else if is_builtin(first) && !ALLOWED_BUILTINS.contains(&first) && first != CD {
        return Err(CommandError::new(format!(
            "it runs {first}, a builtin the check does not read"
        )));
    }
    Ok(rest.to_vec())
}

fn not_and_alone() -> CommandError {
    CommandError::new(
        "it runs cd in a command not joined by && alone, which the check does not read",
    )
}

/// The arguments of each cd in a command that runs cd, which must be a pure `&&` chain.
pub fn cd_chain(command: &str) -> Result<Vec<String>, CommandError> {
    if command.contains('\n') {
        return Err(not_and_alone());
    }
    let mut simple: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for chunk in command.split(' ') {
        if chunk.is_empty() {
            continue;
        }
        if chunk == "&&" {
            simple.push(std::mem::take(&mut current));
            continue;
        }
        if split_operators(chunk)
            .iter()
            .any(|piece| matches!(piece, Piece::Operator(_)))
        {
            return Err(not_and_alone());
        }
        current.push(chunk);
    }
    simple.push(current);
    let mut arguments = Vec::new();
    for chunks in simple {
        let words: Vec<&str> = chunks
            .iter()
            .copied()
            .filter(|chunk| !REDIRECTIONS.contains(chunk))
            .collect();
        match words.first() {
            Some(first) if RESERVED.contains(first) => {
                return Err(CommandError::new(format!(
                    "it runs cd in a command with {first}, which the check does not read"
                )));
            }
            Some(&CD) => {
                if words.len() != chunks.len() {
                    return Err(CommandError::new(
                        "it runs cd with a redirection, which the check does not read",
                    ));
                }
                if words.len() != 2 {
                    return Err(CommandError::new(format!(
                        "it runs cd with {} arguments, but the check reads cd with exactly one",
                        words.len() - 1
                    )));
                }
                arguments.push(words[1].to_owned());
            }
            _ => {}
        }
    }
    Ok(arguments)
}

/// `directory` and `path` joined by `/`, either alone when the other is empty.
pub fn join(directory: &str, path: &str) -> String {
    match (directory.is_empty(), path.is_empty()) {
        (false, false) => format!("{directory}/{path}"),
        (false, true) => directory.to_owned(),
        _ => path.to_owned(),
    }
}

/// `word` without its leading `./`s.
pub fn strip_dot(mut word: &str) -> &str {
    while let Some(rest) = word.strip_prefix("./") {
        word = rest;
    }
    word
}

/// The root-relative directory `cd argument` leads to from `cwd`, which must be tracked.
pub fn cd_directory(
    argument: &str,
    cwd: &str,
    directories: &BTreeSet<String>,
) -> Result<String, CommandError> {
    if argument != "." && !argument.starts_with("./") {
        return Err(CommandError::new(format!(
            "it runs cd {argument}, which does not start with ./, so CDPATH can change where it goes"
        )));
    }
    let segments: Vec<&str> = argument.split('/').skip(1).collect();
    if segments.iter().any(|segment| matches!(*segment, "" | "..")) {
        return Err(CommandError::new(format!(
            "it runs cd {argument}, which has an empty or .. segment, which the check does not read"
        )));
    }
    let relative: Vec<&str> = segments.into_iter().filter(|s| *s != ".").collect();
    let target = join(cwd, &relative.join("/"));
    if !directories.contains(&target) {
        let place = if cwd.is_empty() {
            String::new()
        } else {
            format!(" (as {target})")
        };
        return Err(CommandError::new(format!(
            "it runs cd {argument}{place}, which is not a tracked directory"
        )));
    }
    Ok(target)
}

/// One simple command of a gate as read: its root-relative working directory, empty for the
/// root, and its words from the command word on.
pub type Read = (String, Vec<String>);

/// Each simple command of a gate command with the directory it runs in.
pub fn read_gate(command: &str, directories: &BTreeSet<String>) -> Result<Vec<Read>, CommandError> {
    let simple = simple_commands(command)?
        .iter()
        .map(|words| command_word(words))
        .collect::<Result<Vec<_>, _>>()?;
    let runs_cd = |words: &Vec<String>| words.first().is_some_and(|word| word == CD);
    if !simple.iter().any(runs_cd) {
        return Ok(simple
            .into_iter()
            .map(|words| (String::new(), words))
            .collect());
    }
    let mut arguments = cd_chain(command)?.into_iter();
    let mut cwd = String::new();
    let mut read = Vec::new();
    for words in simple {
        if runs_cd(&words) {
            let argument = arguments.next().ok_or_else(not_and_alone)?;
            cwd = cd_directory(&argument, &cwd, directories)?;
        }
        read.push((cwd.clone(), words));
    }
    Ok(read)
}

/// The root-relative path `word` names from the working directory `cwd`, a leading `./` dropped.
pub fn resolved(word: &str, cwd: &str) -> String {
    if word.starts_with('/') {
        word.to_owned()
    } else {
        join(cwd, strip_dot(word))
    }
}

/// Why `word`, from the working directory `cwd`, is not a tracked regular file, or `None`.
pub fn tracked_problem(
    word: &str,
    regular: &BTreeSet<String>,
    blobs: &BTreeSet<String>,
    cwd: &str,
) -> Option<String> {
    let path = resolved(word, cwd);
    let name = if cwd.is_empty() { word } else { path.as_str() };
    if regular.contains(&path) {
        None
    } else if blobs.contains(&path) {
        Some(format!(
            "{name}, which is a tracked symbolic link, not a regular file"
        ))
    } else {
        Some(format!("{name}, which is not a tracked file"))
    }
}

/// Whether `path` is `[DIR/]node_modules/.bin/NAME` under a tracked lockfile in DIR or a
/// directory above it.
pub fn locked_binary(path: &str, regular: &BTreeSet<String>) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    let n = segments.len();
    if n < 3 || segments[n - 3..n - 1] != ["node_modules", ".bin"] {
        return false;
    }
    if matches!(segments[n - 1], "" | "." | "..") {
        return false;
    }
    let directory = &segments[..n - 3];
    if directory
        .iter()
        .any(|segment| matches!(*segment, "" | "." | ".." | "node_modules"))
    {
        return false;
    }
    (0..=directory.len()).rev().any(|depth| {
        LOCKFILES
            .iter()
            .any(|lockfile| regular.contains(&join(&directory[..depth].join("/"), lockfile)))
    })
}

/// Why a locked binary path does not run from the tracked tree its path names, or `None`: an
/// ancestor of it is a tracked symbolic link, or its DIR is not a tracked directory.
pub fn locked_binary_problem(
    path: &str,
    blobs: &BTreeSet<String>,
    directories: &BTreeSet<String>,
) -> Option<String> {
    let segments: Vec<&str> = path.split('/').collect();
    for depth in 1..segments.len() {
        let prefix = segments[..depth].join("/");
        if blobs.contains(&prefix) {
            return Some(format!(
                "{path}, which is under the tracked symbolic link {prefix}"
            ));
        }
    }
    let directory = segments[..segments.len().saturating_sub(3)].join("/");
    if !directories.contains(&directory) {
        return Some(format!(
            "{path}, whose directory {directory} is not a tracked directory"
        ));
    }
    None
}

/// Whether `word` is a versioned interpreter name such as `python3.12`.
pub fn is_versioned(word: &str) -> bool {
    VERSIONED.iter().any(|name| {
        word.strip_prefix(name).is_some_and(|rest| {
            rest.starts_with(|c: char| c.is_ascii_digit())
                && rest.chars().all(|c| c.is_ascii_digit() || c == '.')
        })
    })
}

/// Why a readable simple command, run in the directory `cwd`, runs code that no tracked regular
/// file it names holds, or `None`.
pub fn script_problem(
    words: &[String],
    regular: &BTreeSet<String>,
    blobs: &BTreeSet<String>,
    cwd: &str,
    directories: &BTreeSet<String>,
) -> Option<String> {
    let first = words.first()?.as_str();
    if first == CD {
        return None;
    }
    if INTERPRETERS.contains(&first) {
        let script = words.get(1).map_or("", String::as_str);
        return tracked_problem(script, regular, blobs, cwd)
            .map(|problem| format!("{first} runs {problem}"));
    }
    if ALLOWED_BUILTINS.contains(&first) {
        return None;
    }
    if listed(WRAPPERS, first)
        || (first == "find" && words[1..].iter().any(|w| FIND_EXEC.contains(&w.as_str())))
    {
        return Some(format!(
            "it runs {first}, which runs another command the check does not follow"
        ));
    }
    if MAKES.contains(&first) {
        return make_problem(words, regular, blobs, cwd);
    }
    let subcommand = SUBCOMMAND_RUNNERS
        .iter()
        .find(|(name, _)| *name == first)
        .is_some_and(|(_, subs)| words.get(1).is_some_and(|w| listed(subs, w)));
    if TASK_RUNNERS.contains(&first) || subcommand {
        return Some(format!(
            "it runs {first}, which runs what an untracked recipe says"
        ));
    }
    if listed(UNMODELLED, first) || is_versioned(first) {
        return Some(format!(
            "it runs {first}, an interpreter the check does not read"
        ));
    }
    if first.contains('/') {
        let path = resolved(first, cwd);
        if !blobs.contains(&path) && locked_binary(&path, regular) {
            return locked_binary_problem(&path, blobs, directories)
                .map(|problem| format!("it runs {problem}"));
        }
        return tracked_problem(first, regular, blobs, cwd)
            .map(|problem| format!("it runs {problem}"));
    }
    None
}

/// Why a make command runs code that no tracked regular file it names holds, or `None`.
///
/// make runs tracked code only as `make -f FILE GOAL [-- WORD...]`: FILE a tracked regular file,
/// GOAL not starting with `-`, nothing but `--` after GOAL before the words, and no word holding
/// `=`, which make would read as a variable. Words after the `--`, even `-f`, `-C` or `-e`, are
/// goals make never reads as options; what the recipes do with them is the tracked file's.
pub fn make_problem(
    words: &[String],
    regular: &BTreeSet<String>,
    blobs: &BTreeSet<String>,
    cwd: &str,
) -> Option<String> {
    let first = words.first()?.as_str();
    if words.get(1).map(String::as_str) != Some("-f") {
        return Some(format!(
            "it runs {first}, which runs what an untracked recipe says"
        ));
    }
    let form = || {
        Some(format!(
            "it runs {first} other than as {first} -f FILE GOAL [-- WORD...] with no word holding =, \
             so it may run what an untracked recipe says"
        ))
    };
    if words.iter().any(|word| word.contains('=')) {
        return form();
    }
    let Some(file) = words.get(2) else {
        return form();
    };
    if let Some(problem) = tracked_problem(file, regular, blobs, cwd) {
        return Some(format!("{first} runs {problem}"));
    }
    match words.get(3) {
        Some(goal) if !goal.starts_with('-') => {}
        _ => return form(),
    }
    match words.get(4).map(String::as_str) {
        None | Some("--") => None,
        Some(_) => form(),
    }
}

/// The file a make command reads its recipes from, `FILE` of `make -f FILE ...`, or `None`.
pub fn make_file(words: &[String]) -> Option<&str> {
    let first = words.first()?.as_str();
    if MAKES.contains(&first) && words.get(1).map(String::as_str) == Some("-f") {
        words.get(2).map(String::as_str)
    } else {
        None
    }
}

/// The tools a script the gates run is known to need.
pub fn script_tools(path: &str) -> &'static [&'static str] {
    SCRIPT_TOOLS
        .iter()
        .find(|(script, _)| *script == path)
        .map_or(&[], |(_, tools)| tools)
}
