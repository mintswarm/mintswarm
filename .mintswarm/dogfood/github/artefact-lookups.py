#!/usr/bin/env python3
"""Find code that locates an issue artefact by its URL or by its GitHub name.

    artefact-lookups.py [--root DIR]

Artefacts are located by number only: the third field of the binding line the
publish helper prints, or an entry of an approval record's binding list. This
check reads every file `git -C DIR ls-files -z` lists (DIR is the current
directory by default) and reports each line that breaks one of two rules, one
`path:line: rule: text` line each on stdout:

- url-number: the text after `artifacts/` is captured or stripped: a regex
  group or digit class after it (`artifacts/(\\d+)`, `artifacts/\\([0-9]*\\)`,
  `artifacts/[0-9]+`), a shell `${url##*/artifacts/}` strip, `split`,
  `rsplit`, `partition`, `split_once`, `strip_prefix`, `removeprefix`,
  `capture` or `trim_start_matches` with `artifacts/` in its argument,
  `replace` or `replaceAll` whose first argument (a string, an f-string, a
  template literal, a concatenation or a Rust `&format!(...)`) ends in
  `artifacts/` and a closing quote, perhaps followed by `)`, and whose second is
  an empty string (a replace whose replacement holds `artifacts/` builds a
  URL and is not reported), `index`, `rindex`, `find`, `rfind`, `indexOf` or
  `lastIndexOf` with `artifacts/` in its argument and followed by `+`, a sed
  `s<d>...artifacts/<d><d>` substitution by nothing, or an awk
  `-F...artifacts/` field separator.
- name-lookup: in a file that lists an issue's artefacts (`/artifacts?`,
  `/artifacts` followed by a quote, a space or the line's end,
  `list_artifacts(` or `artifacts_named(`), a line that compares, selects or
  prefix-matches a name: `.name ==` or `!=`, `select(.name`, `\\(.name)`,
  `.name | test(`, `.name | startswith(`, `["name"] ==`,
  `["name"].startswith(`, `.get("name") ==`, `.get("name", ...).startswith(`,
  awk's `$2 ==`, or `==` or `!=` with a bare `name` on either side.

Test fixtures are not read: files matching `**/tests/**`, `**/*selftest*`,
`**/test_*.py`, `**/*_test.*`, `**/*.test.*`, `**/*.spec.*` or
`**/fixtures/**`, files that are not UTF-8, and in a Rust file the item a
`#[cfg(test)]` attribute annotates. That skip starts on the attribute's line,
runs past any further attributes, and ends at the first `;` or `,` at bracket
depth 0 or at the `}` that matches the item's first `{`, counting `{}`, `()`
and `[]` outside strings, raw strings, char literals and comments; a closing
bracket that leaves the enclosing block ends it too. Scanning resumes on the
next line. `<>` are not counted, so a comma inside generics or a where clause
ends the skip early: that can only over-report, never hide a hit.
An out-of-line `mod x;` file is read as its own file. A skip still open at the
end of the file is an error, `path:line: cfg-test item not closed`, never a
silent skip.

The allowlist is keyed by path and rule, as the maintainer ruled on #867: name
matching only in the publish helper's own code and the `Pipeline state` lookup.
This script holds the patterns, so it is exempt from both rules;
crates/runner/src/tool/artefact.rs, the publish helper, and
crates/github/src/writes.rs, the publish helper's artefact writes, from
name-lookup; and
crates/runner/src/tool/ship.rs from name-lookup on lines naming
STATE_ARTEFACT, the pipeline state. An entry whose file is listed and which
suppresses no hit of its own rule is reported as `path: stale allowlist entry:
rule`; a tree without the file, such as a planted one, has nothing to report.

Blind spots: a name match over a listing read from stdin or a file (as
pipeline-state.py find does, by design) is not seen, because the file itself
lists nothing; nor is a URL split with no `artifacts/` literal in its argument,
such as `url.rsplit("/", 1)[-1]`, or a sed strip that uses the `/` delimiter
with an escaped `\\/` (as in `s/.*\\/artifacts\\///`), because it holds no
literal `artifacts/`. Nor is a replace whose first argument holds a comma, such
as `url.replace(f"{fmt(a, b)}/artifacts/", "")`.

Exits 0 when nothing is found; 1 when a line or a stale entry is reported; 2
for a usage error, a git failure or an unclosed `#[cfg(test)]` skip. Standard
library only.
"""

import fnmatch
import re
import subprocess
import sys
from pathlib import Path

SELF = ".mintswarm/dogfood/github/artefact-lookups.py"
# (path, rule, the text a line must hold to be exempt, or None for any line)
ALLOWLIST = (
    (SELF, "url-number", None),
    (SELF, "name-lookup", None),
    ("crates/runner/src/tool/artefact.rs", "name-lookup", None),
    ("crates/github/src/writes.rs", "name-lookup", None),
    ("crates/runner/src/tool/ship.rs", "name-lookup", "STATE_ARTEFACT"),
)
FIXTURE_DIRS = ("tests", "fixtures")
FIXTURE_NAMES = ("*selftest*", "test_*.py", "*_test.*", "*.test.*", "*.spec.*")

AFTER = r"artifacts/"
URL_NUMBER = re.compile(
    "|".join(
        (
            # a regex group or digit class right after artifacts/
            AFTER + r"(?:(?<!\\)\(|\\\((?:\[|\\d|\.\*|\.\\\+)|\[0-9|\\d|\[\[:digit:\]\])",
            # a shell strip of everything up to artifacts/
            r"\$\{[A-Za-z_][A-Za-z0-9_]*#{1,2}[^}]*" + AFTER,
            # a split or capture whose argument holds artifacts/
            r"\b(?:split|rsplit|partition|rpartition|split_once|rsplit_once|strip_prefix|removeprefix|capture"
            r"|trim_start_matches)"
            r"\s*\([^)]*" + AFTER,
            # a replace of a first argument ending in artifacts/, a quote and perhaps a `)` by nothing
            r"\breplace(?:All)?\(\s*[^,)]*" + AFTER + r"[\"'`]\)?\s*,\s*(?:\"\"|''|``)",
            # a slice from the index of artifacts/ on
            r"\b(?:r?index|r?find|indexOf|lastIndexOf)\(\s*[\"'][^\"']*" + AFTER + r"[\"']\s*\)\s*\+",
            # a sed substitution of everything up to artifacts/ by nothing
            r"\bsed\b.*\bs([^\w\s])[^\n]*" + AFTER + r"\1\1",
            # an awk field separator holding artifacts/
            r"\bawk\b.*-F\s*[\"']?[^\"'\s]*" + AFTER,
        )
    )
)
LISTS = re.compile(r"/artifacts(?:\?|[\"' ]|$)|\blist_artifacts\(|\bartifacts_named\(", re.MULTILINE)
NAME_MATCH = re.compile(
    "|".join(
        (
            r"\.name\s*[!=]=",
            r"select\(\s*\.name\b",
            r"\\\(\.name\)",
            r"\.name\s*\|\s*(?:test|startswith)\(",
            r"\[[\"']name[\"']\]\s*[!=]=",
            r"\[[\"']name[\"']\]\.startswith\(",
            r"\.get\([\"']name[\"']\)\s*[!=]=",
            r"\.get\([\"']name[\"'][^)]*\)\.startswith\(",
            r"\$2\s*==",
            r"(?<![\w.])name\s*[!=]=",
            r"[!=]=\s*name\b",
        )
    )
)
WORD = re.compile(r"[A-Za-z0-9_]+")
RAW_OPEN = re.compile(r"(#*)\"")
CFG_TEST = ["#", "[", "cfg", "(", "test", ")", "]"]
OPEN = {"(": ")", "[": "]", "{": "}"}
CLOSE = {")", "]", "}"}


class UsageError(Exception):
    pass


class Unclosed(Exception):
    def __init__(self, line: int):
        super().__init__(line)
        self.line = line


def is_fixture(path: str) -> bool:
    parts = path.split("/")
    if any(part in FIXTURE_DIRS for part in parts[:-1]):
        return True
    return any(fnmatch.fnmatchcase(parts[-1], pattern) for pattern in FIXTURE_NAMES)


def rust_tokens(text: str) -> list:
    """The brackets, `;`, `,`, `#` and words of Rust source, each with its line, outside strings, raw strings, char
    literals and comments."""
    tokens = []
    i, line, n = 0, 1, len(text)

    def skip_string(i: int, line: int) -> tuple:
        """From just past an opening `"`, past its closing `"`, honouring escapes."""
        while i < n:
            c = text[i]
            if c == "\\":
                if i + 1 < n and text[i + 1] == "\n":
                    line += 1
                i += 2
                continue
            if c == "\n":
                line += 1
            i += 1
            if c == '"':
                break
        return i, line

    while i < n:
        c = text[i]
        if c == "\n":
            line += 1
            i += 1
        elif text.startswith("//", i):
            end = text.find("\n", i)
            i = n if end < 0 else end
        elif text.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    line += text[i] == "\n"
                    i += 1
        elif c == '"':
            i, line = skip_string(i + 1, line)
        elif c == "'":
            # a char literal ('{', '\'', '\u{7b}') or a lifetime or label ('a), told apart by the closing quote
            if i + 1 < n and text[i + 1] == "\\":
                end = text.find("'", i + 3)
                i = n if end < 0 else end + 1
            elif i + 2 < n and text[i + 2] == "'":
                i += 3
            else:
                i += 1
        elif (m := WORD.match(text, i)) is not None:
            word = m.group(0)
            after = m.end()
            raw = RAW_OPEN.match(text, after) if word in ("r", "br", "cr") else None
            if raw:
                close = '"' + raw.group(1)
                end = text.find(close, raw.end())
                end = n if end < 0 else end + len(close)
                line += text.count("\n", i, end)
                i = end
            elif word in ("b", "c") and after < n and text[after] == '"':
                i, line = skip_string(after + 1, line)
            elif word == "b" and after < n and text[after] == "'":
                if after + 1 < n and text[after + 1] == "\\":
                    end = text.find("'", after + 3)
                    i = n if end < 0 else end + 1
                else:
                    i = after + 3
            else:
                tokens.append((word, line))
                i = after
        elif c in "{}()[];#,":
            tokens.append((c, line))
            i += 1
        else:
            i += 1
    return tokens


def cfg_test_lines(text: str) -> set:
    """The lines of the items `#[cfg(test)]` annotates; Unclosed when one is still open at the end."""
    tokens = rust_tokens(text)
    words = [t for t, _ in tokens]
    skipped = set()
    i = 0
    while i < len(tokens):
        if words[i : i + len(CFG_TEST)] != CFG_TEST:
            i += 1
            continue
        start = tokens[i][1]
        j = i + len(CFG_TEST)
        # further attributes
        while j + 1 < len(tokens) and words[j] == "#" and words[j + 1] == "[":
            depth, j = 1, j + 2
            while j < len(tokens) and depth:
                depth += words[j] in OPEN
                depth -= words[j] in CLOSE
                j += 1
        depth, end = 0, None
        while j < len(tokens):
            word, line = tokens[j]
            if word in OPEN:
                depth += 1
            elif word in CLOSE:
                depth -= 1
                if depth <= 0:
                    # the `}` that matches the item's first `{`, or a closer that leaves the enclosing block
                    if depth == 0 and word != "}":
                        j += 1
                        continue
                    end = line
                    break
            elif word in (";", ",") and depth == 0:
                end = line
                break
            j += 1
        if end is None:
            raise Unclosed(start)
        skipped.update(range(start, end + 1))
        i = j + 1
    return skipped


def rules_of(line: str, lists: bool) -> list:
    found = []
    if URL_NUMBER.search(line):
        found.append("url-number")
    if lists and NAME_MATCH.search(line):
        found.append("name-lookup")
    return found


def allowed(path: str, rule: str, line: str, used: set) -> bool:
    for entry in ALLOWLIST:
        entry_path, entry_rule, needle = entry
        if entry_path == path and entry_rule == rule and (needle is None or needle in line):
            used.add(entry)
            return True
    return False


def scan(root: Path) -> tuple:
    """The hit lines, the stale lines and the unclosed-skip lines of the tree at root."""
    try:
        listed = subprocess.run(["git", "-C", str(root), "ls-files", "-z"], capture_output=True, check=False)
    except OSError as exc:
        raise UsageError(f"cannot run git: {exc}") from None
    if listed.returncode != 0:
        raise UsageError(f"git ls-files failed in {root}: {listed.stderr.decode('utf-8', 'replace').strip()}")
    hits, unclosed, used, tracked = [], [], set(), set()
    for raw in listed.stdout.split(b"\0"):
        if not raw:
            continue
        path = raw.decode("utf-8", "surrogateescape")
        tracked.add(path)
        if is_fixture(path):
            continue
        try:
            text = (root / path).read_bytes().decode("utf-8")
        except (OSError, UnicodeDecodeError):
            continue
        skipped = set()
        if path.endswith(".rs"):
            try:
                skipped = cfg_test_lines(text)
            except Unclosed as exc:
                unclosed.append(f"{path}:{exc.line}: cfg-test item not closed")
                continue
        lists = bool(LISTS.search(text))
        for number, line in enumerate(text.splitlines(), 1):
            if number in skipped:
                continue
            for rule in rules_of(line, lists):
                if not allowed(path, rule, line, used):
                    hits.append(f"{path}:{number}: {rule}: {line.strip()}")
    stale = [
        f"{p}: stale allowlist entry: {rule}"
        for (p, rule, needle) in ALLOWLIST
        if p in tracked and (p, rule, needle) not in used
    ]
    return hits, stale, unclosed


def main(argv: list) -> int:
    root = Path(".")
    args = list(argv)
    try:
        if args[:1] == ["--root"] and len(args) == 2:
            root = Path(args[1])
        elif args:
            raise UsageError("usage: artefact-lookups.py [--root DIR]")
        hits, stale, unclosed = scan(root)
    except UsageError as err:
        print(f"artefact-lookups.py: {err}", file=sys.stderr)
        return 2
    for line in hits + stale + unclosed:
        print(line)
    if unclosed:
        return 2
    return 1 if hits or stale else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
