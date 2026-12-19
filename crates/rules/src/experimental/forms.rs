//! The forms in which a file names a path, as the module doc of [`super`] lists them.

use std::sync::LazyLock;

use regex::Regex;

use super::kept_out::string_length;
use super::{fixed, points_into};

/// A name that may be a path into a listed folder.
pub(super) struct Candidate {
    /// The byte of the text it starts at.
    pub at: usize,
    /// The path it stands for.
    pub path: String,
    /// The path as the finding shows it.
    pub shown: String,
}

impl Candidate {
    fn new(at: usize, path: &str) -> Candidate {
        Candidate {
            at,
            path: path.to_owned(),
            shown: path.to_owned(),
        }
    }
}

/// The argument of `cd`, `pushd` and `-C`, after a blank or as the next string of a list.
static DIRECTORY: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r#"(?:^|[^\w./@*$-])(?:cd|pushd|-C)(?:[ \t]+|["'],[ \t]*)["']?([\p{Alphabetic}\p{N}_./@*-]+)"#,
    )
});
/// The line up to the `@` of a file that a curl option reads.
static CURL_FILE: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r#"(?:^|[\s"'])(?:(?:-d|--data(?:-[a-z]+)?|--json)(?:=|[ \t]*|["'],[ \t]*)["']?|(?:-F|--form)(?:=|[ \t]*|["'],[ \t]*)["']?[^\s"'=]+=["']?)$"#,
    )
});
/// A printf conversion and the `/` after it, without the `%`.
static CONVERSION: LazyLock<Regex> = LazyLock::new(|| fixed(r"^[-0-9.]*[A-Za-z]{1,3}/"));
static FROM_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    fixed(r"(?m)(?:^|[;:])[ \t]*from[ \t]+(\.*)([\w.]*)[ \t]+import\b[ \t(]*([^\n#;)]*)")
});
static IMPORT: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"(?m)(?:^|[;:])[ \t]*import[ \t]+([^\n#;]+)"));
/// A module or a name of an import, with the name it is bound to.
static IMPORTED: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"^\s*([\w.]+)(?:[ \t]+as[ \t]+\w+)?\s*$"));
static COPY: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"(?i)^[ \t]*(?:ONBUILD[ \t]+)?(?:COPY|ADD)[ \t]+"));
static YAML_KEY: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r#"(?:^|[^\w./@*-])(?:working-directory|working_dir|path|context|build|directory)["']?[ \t]*:[ \t]*["']?([\p{Alphabetic}\p{N}_./@*-]+)["']?"#,
    )
});
static YAML_ITEM: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"^[ \t]*(?:-[ \t]+)+([\p{Alphabetic}\p{N}_./@*-]+)"));
static FLOW_LIST: LazyLock<Regex> = LazyLock::new(|| fixed(r"\[([^\[\]]*)\]"));
/// A call that builds a path or changes the directory, up to its arguments.
static PATH_CALL: LazyLock<Regex> = LazyLock::new(|| {
    fixed(
        r"(?:\bPath::new|\bPathBuf::from|\bpath\.resolve|\b(?:join|joinpath|Path|PurePath|PosixPath|PurePosixPath|chdir|current_dir|resolve))\(",
    )
});
/// A `/` between an operand and a string, up to the string.
static PATH_OPERATOR: LazyLock<Regex> =
    LazyLock::new(|| fixed(r#"[\w)\]}"'][ \t\r\n]*/[ \t\r\n]*["']"#));
/// What carries a path on after a call: a further operand or a further `join`.
static CARRIED_ON: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"^\s*(?:(/)\s*|\.(?:join|joinpath)(\())"));

/// Every candidate in `text`, the contents of the file `file`, in no order.
pub(super) fn candidates(folders: &[String], file: &str, text: &str) -> Vec<Candidate> {
    let name = file.rsplit('/').next().unwrap_or(file);
    let yaml = name.ends_with(".yaml") || name.ends_with(".yml");
    let quoted = yaml
        || matches!(name, "Cargo.toml" | "package.json")
        || (name.starts_with("tsconfig") && name.ends_with(".json"));
    let points: &dyn Fn(&str) -> bool = &|path| points_into(folders, file, path);
    let mut found = Vec::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        for (at, path) in names(line) {
            found.push(Candidate::new(start + at, path));
        }
        for argument in DIRECTORY.captures_iter(line) {
            found.push(Candidate::new(start + at(&argument, 1), &argument[1]));
        }
        if quoted {
            for (at, folder) in quoted_folders(line, folders) {
                found.push(Candidate::new(start + at, folder));
            }
        }
        if yaml {
            for (at, value) in yaml_values(line) {
                found.push(Candidate::new(start + at, value));
            }
        }
        start += line.len();
    }
    if yaml {
        flow_items(text, &mut found);
    }
    if name.ends_with(".py") || name.ends_with(".pyi") {
        imports(text, points, &mut found);
    }
    if matches!(name, "Dockerfile" | "Containerfile")
        || name.starts_with("Dockerfile.")
        || name.to_ascii_lowercase().ends_with(".dockerfile")
    {
        copied(text, &mut found);
    }
    built_paths(text, points, &mut found);
    found
}

/// The byte the group `index` of `captures` starts at.
fn at(captures: &regex::Captures<'_>, index: usize) -> usize {
    captures.get(index).map_or(0, |group| group.start())
}

/// Whether `c` belongs to a name.
fn path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@' | '*')
}

/// The names in `line` that hold a `/`, each with the byte it starts at, and what each holds
/// behind a glued option, conversion or curl `@`. A name that a `$` stands before starts after
/// the variable's name.
fn names(line: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(next) = line[at..].find(path_char) {
        let mut start = at + next;
        let end = line[start..]
            .find(|c| !path_char(c))
            .map_or(line.len(), |length| start + length);
        at = end;
        let name = &line[start..end];
        if line[..start].ends_with('$') {
            start = name
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .map_or(end, |length| start + length);
        } else if ["-I", "-L", "-C"]
            .iter()
            .any(|option| name.starts_with(option))
        {
            found.push((start + 2, &name[2..]));
        } else if let Some(file) = name.strip_prefix("-d@") {
            found.push((start + 3, file));
        } else if name.starts_with('@') && CURL_FILE.is_match(&line[..start]) {
            found.push((start + 1, &name[1..]));
        } else if line[..start].ends_with('%')
            && let Some(conversion) = CONVERSION.find(name)
        {
            let slash = conversion.end() - 1;
            found.push((start + slash, &name[slash..]));
        }
        if line[start..end].contains('/') {
            found.push((start, &line[start..end]));
        }
    }
    found
}

/// The listed folders that `line` holds as a whole quoted string.
fn quoted_folders<'f>(line: &str, folders: &'f [String]) -> Vec<(usize, &'f str)> {
    let mut found = Vec::new();
    for folder in folders {
        for quote in ['"', '\''] {
            for (at, _) in line.match_indices(&format!("{quote}{folder}{quote}")) {
                found.push((at + 1, folder.as_str()));
            }
        }
    }
    found
}

/// The values on the YAML `line` that are a name and nothing more: those of the keys that take
/// a path, and an unquoted list item.
fn yaml_values(line: &str) -> Vec<(usize, &str)> {
    let item = YAML_ITEM.captures_iter(line);
    item.chain(YAML_KEY.captures_iter(line))
        .filter(|value| {
            let end = value.get(0).map_or(0, |whole| whole.end());
            let rest = line[end..].trim_start();
            rest.is_empty() || rest.starts_with(['#', ',', '}', ']'])
        })
        .filter_map(|value| value.get(1))
        .map(|value| (value.start(), value.as_str()))
        .collect()
}

/// The items of the YAML flow lists in `text`; a Markdown link and an index are no list.
fn flow_items(text: &str, found: &mut Vec<Candidate>) {
    for list in FLOW_LIST.captures_iter(text) {
        let Some((whole, items)) = list.get(0).zip(list.get(1)) else {
            continue;
        };
        if text[whole.end()..].starts_with('(') || text[..whole.start()].ends_with(path_char) {
            continue;
        }
        let mut start = items.start();
        for item in items.as_str().split(',') {
            let name = item.trim();
            if !name.is_empty() && name.chars().all(path_char) {
                let blank = item.len() - item.trim_start().len();
                found.push(Candidate::new(start + blank, name));
            }
            start += item.len() + 1;
        }
    }
}

/// The modules the Python `text` imports, and each name it imports from one outside the folders,
/// as `points` says, since that name may be a module as well.
fn imports(text: &str, points: &dyn Fn(&str) -> bool, found: &mut Vec<Candidate>) {
    for import in FROM_IMPORT.captures_iter(text) {
        let (dots, module) = (&import[1], &import[2]);
        let mut path = match dots.len() {
            0 => String::new(),
            levels => format!("./{}", "../".repeat(levels - 1)),
        };
        path.push_str(&module.replace('.', "/"));
        found.push(Candidate {
            at: at(&import, 1),
            path: path.clone(),
            shown: format!("{dots}{module}"),
        });
        if points(&path) {
            continue;
        }
        for name in import[3]
            .split(',')
            .filter_map(|name| IMPORTED.captures(name))
        {
            let dot = if module.is_empty() { "" } else { "." };
            found.push(Candidate {
                at: at(&import, 1),
                path: format!("{path}/{}", &name[1]),
                shown: format!("{dots}{module}{dot}{}", &name[1]),
            });
        }
    }
    for import in IMPORT.captures_iter(text) {
        for module in import[1]
            .split(',')
            .filter_map(|name| IMPORTED.captures(name))
        {
            found.push(Candidate {
                at: at(&import, 1),
                path: module[1].replace('.', "/"),
                shown: module[1].to_owned(),
            });
        }
    }
}

/// The sources that the `COPY` and `ADD` instructions of the Dockerfile `text` take from the
/// build context: every word but the options and the last, over continued lines.
fn copied(text: &str, found: &mut Vec<Candidate>) {
    let mut words: Vec<(usize, &str)> = Vec::new();
    let mut within = false;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let comment = line.trim_start().starts_with('#');
        let skipped = match COPY.find(line) {
            _ if within => 0,
            Some(instruction) => {
                within = true;
                instruction.end()
            }
            None => line.len(),
        };
        if within && !comment {
            let mut at = start + skipped;
            for word in line[skipped..]
                .split(|c: char| c.is_whitespace() || matches!(c, '[' | ']' | ',' | '"' | '\''))
            {
                if !matches!(word, "" | "\\") {
                    words.push((at, word));
                }
                // Every separator is one byte long, but for blanks outside ASCII.
                at += word.len();
                at += text[at..].chars().next().map_or(0, char::len_utf8);
            }
        }
        start += line.len();
        let continued = line.trim_end().ends_with('\\') || comment;
        if within && (!continued || start == text.len()) {
            within = false;
            let sources = words.len().saturating_sub(1);
            if !words.iter().any(|(_, word)| word.starts_with("--from=")) {
                found.extend(
                    words[..sources]
                        .iter()
                        .filter(|(_, word)| !word.starts_with("--"))
                        .map(|(at, word)| Candidate::new(*at, word)),
                );
            }
            words.clear();
        }
    }
}

/// A path under construction: the strings that follow one another, joined.
#[derive(Default)]
struct Built {
    path: String,
    /// Whether the path already points into a folder, so that the rest of it adds nothing.
    reported: bool,
}

impl Built {
    /// Adds the operand `operand`, a string or, as `None`, anything else, which may be any
    /// directory and so starts the path afresh.
    fn push(
        &mut self,
        operand: Option<(usize, &str)>,
        points: &dyn Fn(&str) -> bool,
        found: &mut Vec<Candidate>,
    ) {
        let Some((at, segment)) = operand else {
            *self = Built::default();
            return;
        };
        if !self.path.is_empty() {
            self.path.push('/');
        }
        self.path.push_str(segment);
        if !self.reported && points(&self.path) {
            self.reported = true;
            found.push(Candidate::new(at, &self.path));
        }
    }
}

/// The paths that `text` builds from strings with a call or the operator `/`, each up to the
/// string that brings it into a folder, as `points` says.
fn built_paths(text: &str, points: &dyn Fn(&str) -> bool, found: &mut Vec<Candidate>) {
    // Where an operator or a call carries on a path that is already read.
    let mut read: Vec<usize> = Vec::new();
    for call in PATH_CALL.find_iter(text) {
        if read.contains(&call.end()) {
            continue;
        }
        let Some((arguments, end)) = arguments(text, call.end()) else {
            continue;
        };
        // With one argument, `resolve` settles a promise as often as it builds a path.
        let promise = call.as_str() == "resolve(" && arguments.len() < 2;
        if promise {
            continue;
        }
        let mut built = Built::default();
        for argument in arguments {
            built.push(argument, points, found);
        }
        carry_on(text, end, &mut built, points, found, &mut read);
    }
    for operator in PATH_OPERATOR.find_iter(text) {
        let operand = operator.end() - 1;
        if read.contains(&operand) {
            continue;
        }
        if let Some((segment, end)) = string(text, operand) {
            let mut built = Built::default();
            built.push(Some(segment), points, found);
            carry_on(text, end, &mut built, points, found, &mut read);
        }
    }
}

/// Reads on from the byte `end`, the end of an operand of `built`, while operators and calls
/// add to it, and notes in `read` each one read.
fn carry_on(
    text: &str,
    mut end: usize,
    built: &mut Built,
    points: &dyn Fn(&str) -> bool,
    found: &mut Vec<Candidate>,
    read: &mut Vec<usize>,
) {
    while let Some(next) = CARRIED_ON.captures(&text[end..]) {
        let operand = end + next.get(0).map_or(0, |whole| whole.end());
        if next.get(1).is_some() {
            let Some((segment, after)) = string(text, operand) else {
                return;
            };
            built.push(Some(segment), points, found);
            end = after;
        } else {
            let Some((arguments, after)) = arguments(text, operand) else {
                return;
            };
            for argument in arguments {
                built.push(argument, points, found);
            }
            end = after;
        }
        read.push(operand);
    }
}

/// An argument of a call: a string that is a name, with the byte it starts at, or anything else.
type Argument<'t> = Option<(usize, &'t str)>;

/// The arguments of the call whose `(` ends at the byte `at`, and the byte after its `)`; `None`
/// when it does not close.
fn arguments(text: &str, mut at: usize) -> Option<(Vec<Argument<'_>>, usize)> {
    let mut found = Vec::new();
    loop {
        at += blank(&text[at..]);
        if text[at..].starts_with(')') {
            return Some((found, at + 1));
        }
        let whole = string(text, at).filter(|(_, end)| {
            let rest = &text[end + blank(&text[*end..])..];
            rest.starts_with([',', ')'])
        });
        found.push(whole.map(|(segment, _)| segment));
        at = argument_end(text, at)?;
        if text[at..].starts_with(',') {
            at += 1;
        }
    }
}

/// The byte of the `,` or `)` that ends the argument at the byte `at`.
fn argument_end(text: &str, mut at: usize) -> Option<usize> {
    let mut depth = 0;
    while let Some(c) = text[at..].chars().next() {
        match c {
            ',' | ')' if depth == 0 => return Some(at),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '"' | '\'' | '`' => {
                if let Some(length) = string_length(&text[at..]) {
                    at += length;
                    continue;
                }
            }
            _ => {}
        }
        at += c.len_utf8();
    }
    None
}

/// The string at the byte `at` when it is a name: the byte it starts at inside its quotes, its
/// contents and the byte after it.
fn string(text: &str, at: usize) -> Option<((usize, &str), usize)> {
    let prefix = text[at..]
        .find(|c| !matches!(c, 'r' | 'R' | 'b' | 'B' | 'f' | 'F' | 'u' | 'U'))
        .filter(|length| *length <= 2)?;
    let quote = at + prefix;
    if !text[quote..].starts_with(['"', '\'', '`']) {
        return None;
    }
    let end = quote + string_length(&text[quote..])?;
    let contents = &text[quote + 1..end - 1];
    (!contents.is_empty() && contents.chars().all(path_char))
        .then_some(((quote + 1, contents), end))
}

/// The length of the blanks `text` starts with.
fn blank(text: &str) -> usize {
    text.len() - text.trim_start().len()
}
