#!/usr/bin/env python3
"""Render the Claude Code stage agents from the harness-neutral definitions.

Dogfooding stand-in for the runner's harness adapter. Reads every stage
definition in .mintswarm/pipelines/agents/<stage>.md (README.md, and any .md
that does not open with a `---` line, excepted):

    ---
    name: plan
    description: mintswarm plan stage. ...
    capabilities: [read, search, shell]
    tier: strong
    includes: [glossary]
    ---
    <instructions>

and writes .claude/agents/msw-<stage>.md, mapping capabilities to Claude tool
names and the tier to a Claude model. The body is copied byte for byte, with
each included fragment spliced in. The frontmatter is a YAML subset: flat
`key: value` lines with literal values, and inline `capabilities: [a, b]` and
`includes: [a, b]` lists; blank lines and `#` comments are ignored.
`description` is written out as a double-quoted YAML scalar. The vocabulary is
documented in .mintswarm/pipelines/agents/README.md.

A fragment is .mintswarm/pipelines/fragments/<name>.md, plain Markdown without
frontmatter. A stage's `includes` (optional, possibly empty) names the
fragments it takes. Each replaces the marker line `<!-- fragment: <name> -->`
in the body when there is one, and is otherwise appended after the body, in
`includes` order, after a blank line; a fragment's trailing line ends are
dropped and one newline ends it. These are source errors: an included fragment
with no file, a name included twice, a marker for a fragment the stage does
not include or a marker given twice, a fragment with frontmatter or not in
UTF-8, and a fragment file no stage includes. A marker's line number counts
the stage file's lines. crates/config/src/stage_definition.rs, which parses,
and crates/runner/src/harness/render.rs, which splices, are the Rust port, and
these messages take its wording.

The renderer owns .claude/agents/msw-*.md and nothing else in .claude/agents/.
Without arguments it writes every rendered file and removes msw-*.md files
that have no source. With --check it writes nothing and reports drift.

Every message is the tool's own: a failed read, write or removal is reported
as `cannot read PATH`, `cannot write PATH` or `cannot remove PATH` with the
fixed phrase of .mintswarm/dogfood/errors.py, loaded by path, as
crates/runner/src/tool/render_agents.rs words it, and an exception it did not
expect prints only its class.

Exits 0 on success (or no drift), 1 on drift (--check only), 2 when the
sources are unusable. Standard library only.
"""

import difflib
import importlib.util
import re
import sys
import unicodedata
from pathlib import Path


def load_errors():
    """errors.py from beside this script, loaded by path without writing bytecode.

    Run as a script, a failure prints a fixed line and exits 2; imported by another tool, it raises
    ImportError."""
    written = sys.dont_write_bytecode
    sys.dont_write_bytecode = True  # leave no __pycache__ next to errors.py
    try:
        path = Path(__file__).resolve().parent / "errors.py"
        spec = importlib.util.spec_from_file_location("msw_dogfood_errors", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception as exc:
        if __name__ == "__main__":
            print("render-agents: cannot load errors.py", file=sys.stderr)
            sys.exit(2)
        raise ImportError("cannot load errors.py") from exc
    finally:
        sys.dont_write_bytecode = written
    return module


E = load_errors()

ROOT = Path(__file__).resolve().parents[2]
SOURCES = ROOT / ".mintswarm" / "pipelines" / "agents"
FRAGMENTS = ROOT / ".mintswarm" / "pipelines" / "fragments"
TARGET = ROOT / ".claude" / "agents"
SCRIPT = ".mintswarm/dogfood/render-agents.py"

CAPABILITIES = {
    "read": ["Read"],
    "search": ["Grep", "Glob"],
    "shell": ["Bash"],
    "edit": ["Edit", "Write"],
}
TOOL_ORDER = ["Read", "Grep", "Glob", "Bash", "Edit", "Write"]
TIERS = {
    "strong": "opus",
    "standard": "sonnet",
    "light": "haiku",
}
KEYS = ("name", "description", "capabilities", "tier")
OPTIONAL_KEYS = ("includes",)
LISTS = ("capabilities", "includes")
FRAGMENT_NAME = re.compile(r"[a-z0-9][a-z0-9-]*")
FRAGMENT_NAME_RULE = "ASCII lowercase letters, digits and `-`, starting with a letter or digit"
MARKER = re.compile(r"<!-- fragment: (.*) -->")


class SourceError(E.DomainError):
    pass


def read_text(path: Path, not_utf8=None) -> str:
    """The file's text; a failed read or undecodable bytes raise a SourceError in the tool's words."""
    try:
        with path.open(encoding="utf-8", newline="") as f:
            return f.read()
    except UnicodeDecodeError as exc:
        raise SourceError(not_utf8 or f"cannot read {rel(path)}: {E.NOT_UTF8}") from exc
    except OSError as exc:
        raise SourceError(f"cannot read {rel(path)}: {E.read_phrase(exc)}") from exc


def write_text(path: Path, text: str) -> None:
    try:
        with path.open("w", encoding="utf-8", newline="") as f:
            f.write(text)
    except OSError as exc:
        raise SourceError(f"cannot write {rel(path)}: {E.write_phrase(exc)}") from exc


def rel(path: Path) -> str:
    return str(path.relative_to(ROOT))


def parse(path: Path) -> dict:
    where = rel(path)
    text = read_text(path, f"{where}: the stage definition is not UTF-8")
    # Split on LF only: str.splitlines() also breaks at U+2028, U+0085 and
    # the like, which must be reported as characters, not as line ends.
    pieces = text.split("\n")
    if pieces[0].removesuffix("\r") != "---":
        raise SourceError(f"{where}: must start with a '---' line")
    fields = {}
    for index, piece in enumerate(pieces[1:], start=1):
        stripped = piece.removesuffix("\r")
        if stripped == "---":
            body = "\n".join(pieces[index + 1 :])
            body_line = index + 2
            break
        if not stripped.strip() or stripped.lstrip().startswith("#"):
            continue
        key, sep, value = stripped.partition(": ")
        if not sep:
            raise SourceError(f"{where}:{index + 1}: expected 'key: value'")
        if key not in KEYS + OPTIONAL_KEYS:
            raise SourceError(f"{where}:{index + 1}: unknown key {key!r}")
        if key in fields:
            raise SourceError(f"{where}:{index + 1}: duplicate key {key!r}")
        if key in LISTS and value.startswith("[") and value.endswith("]"):
            items = [item.strip() for item in value[1:-1].split(",")]
            value = [item for item in items if item]
        fields[key] = value
    else:
        raise SourceError(f"{where}: frontmatter has no closing '---' line")

    missing = [key for key in KEYS if key not in fields]
    if missing:
        raise SourceError(f"{where}: missing keys: {', '.join(missing)}")
    if fields["name"] != path.stem:
        raise SourceError(f"{where}: name {fields['name']!r} does not match the file name")
    # YAML allows neither control characters (tab apart) nor U+FFFE, U+FFFF;
    # line and paragraph separators (U+2028, U+2029) would break the line.
    control = [
        c
        for c in fields["description"]
        if c != "\t" and (unicodedata.category(c) == "Cc" or c in "\ufffe\uffff\u2028\u2029")
    ]
    if control:
        raise SourceError(
            f"{where}: description contains characters that are not allowed: "
            + ", ".join(f"U+{ord(c):04X}" for c in control)
        )
    if not isinstance(fields["capabilities"], list):
        raise SourceError(f"{where}: capabilities must be a [ ] list")
    if not fields["capabilities"]:
        raise SourceError(f"{where}: capabilities must not be empty")
    unknown = [c for c in fields["capabilities"] if c not in CAPABILITIES]
    if unknown:
        raise SourceError(f"{where}: unknown capabilities: {', '.join(unknown)}")
    if fields["tier"] not in TIERS:
        raise SourceError(f"{where}: unknown tier {fields['tier']!r}")
    includes = fields.setdefault("includes", [])
    if not isinstance(includes, list):
        raise SourceError(f"{where}: includes must be a [ ] list")
    for name in includes:
        if not FRAGMENT_NAME.fullmatch(name):
            raise SourceError(f"{where}: `{name}` is not a fragment name: {FRAGMENT_NAME_RULE}")
        if includes.count(name) > 1:
            raise SourceError(f"{where}: fragment `{name}` is included twice")
    fields["body"] = body
    fields["body_line"] = body_line
    return fields


def quote(value: str) -> str:
    """Return value as a YAML double-quoted scalar."""
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def fragments_dir() -> Path:
    # Read at each call: readiness/check.py points FRAGMENTS at a copy.
    return FRAGMENTS


def load_fragments() -> dict:
    """Return each fragment's name and text, its trailing line ends dropped."""
    fragments = {}
    for path in sorted(fragments_dir().glob("*.md")):
        where = rel(path)
        if not FRAGMENT_NAME.fullmatch(path.stem):
            raise SourceError(f"{where}: `{path.stem}` is not a fragment name: {FRAGMENT_NAME_RULE}")
        text = read_text(path, f"{where} is not UTF-8")
        if text.split("\n", 1)[0].removesuffix("\r") == "---":
            raise SourceError(f"{where}: a fragment must not have frontmatter")
        fragments[path.stem] = text.rstrip("\r\n")
    return fragments


def splice(stage: dict, path: Path, fragments: dict) -> str:
    """Return the stage's body with its included fragments spliced in."""
    where = rel(path)
    includes = stage["includes"]
    for name in includes:
        if name not in fragments:
            raise SourceError(
                f"{where}: includes fragment `{name}`, but {rel(fragments_dir() / (name + '.md'))} does not exist"
            )
    lines = stage["body"].split("\n")
    placed = []
    for index, line in enumerate(lines):
        match = MARKER.fullmatch(line.removesuffix("\r"))
        if not match:
            continue
        name = match.group(1)
        number = stage["body_line"] + index
        if name not in includes:
            raise SourceError(f"{where}:{number}: marker for fragment `{name}`, which is not in includes")
        if name in placed:
            raise SourceError(f"{where}:{number}: second marker for fragment `{name}`")
        placed.append(name)
        ending = "\r" if line.endswith("\r") else ""
        lines[index] = fragments[name] + ending
    body = "\n".join(lines)
    rest = [name for name in includes if name not in placed]
    if rest:
        body = body.rstrip("\n") + "\n"
        for name in rest:
            body += "\n" + fragments[name] + "\n"
    return body


def render(stage: dict) -> str:
    tools = {tool for cap in stage["capabilities"] for tool in CAPABILITIES[cap]}
    ordered = [tool for tool in TOOL_ORDER if tool in tools]
    name = stage["name"]
    sources = " and ".join(
        [f".mintswarm/pipelines/agents/{name}.md"]
        + [f".mintswarm/pipelines/fragments/{fragment}.md" for fragment in stage["includes"]]
    )
    return (
        "---\n"
        f"# Generated from {sources} by {SCRIPT}; do not edit.\n"
        f"name: msw-{name}\n"
        f"description: {quote(stage['description'])}\n"
        f"tools: {', '.join(ordered)}\n"
        f"model: {TIERS[stage['tier']]}\n"
        "---\n"
        f"{stage['body']}"
    )


def opens_with_frontmatter(path: Path) -> bool:
    """Whether the file opens with the `---` line a stage definition starts with; a .md that does not,
    such as a pack agent fragment, is not a stage definition."""
    try:
        with path.open("rb") as handle:
            first = handle.readline()
    except OSError as exc:
        raise SourceError(f"cannot read {rel(path)}: {E.read_phrase(exc)}") from exc
    return first.removesuffix(b"\n").removesuffix(b"\r") == b"---"


def load() -> dict:
    sources = sorted(p for p in SOURCES.glob("*.md") if p.name != "README.md" and opens_with_frontmatter(p))
    if not sources:
        raise SourceError(f"no stage definitions in {rel(SOURCES)}")
    fragments = load_fragments()
    rendered = {}
    used = set()
    for path in sources:
        stage = parse(path)
        stage["body"] = splice(stage, path, fragments)
        used.update(stage["includes"])
        rendered[TARGET / f"msw-{path.stem}.md"] = render(stage)
    for name in fragments:
        if name not in used:
            raise SourceError(f"{rel(fragments_dir() / (name + '.md'))}: fragment `{name}` is included by no stage")
    return rendered


def check(rendered: dict) -> int:
    drift = False
    for path, text in rendered.items():
        if not path.exists():
            print(f"missing: {rel(path)}")
            drift = True
            continue
        current = read_text(path)
        if current != text:
            print(f"differs: {rel(path)}")
            sys.stdout.writelines(
                difflib.unified_diff(
                    current.splitlines(keepends=True),
                    text.splitlines(keepends=True),
                    fromfile=f"{rel(path)} (on disk)",
                    tofile=f"{rel(path)} (rendered)",
                )
            )
            drift = True
    for path in sorted(TARGET.glob("msw-*.md")):
        if path not in rendered:
            print(f"orphan: {rel(path)}")
            drift = True
    if drift:
        print(f"run python3 {SCRIPT} to regenerate")
        return 1
    return 0


def write(rendered: dict) -> int:
    try:
        TARGET.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise SourceError(f"cannot write {rel(TARGET)}: {E.write_phrase(exc)}") from exc
    for path, text in rendered.items():
        write_text(path, text)
        print(f"wrote {rel(path)}")
    for path in sorted(TARGET.glob("msw-*.md")):
        if path not in rendered:
            try:
                path.unlink()
            except OSError as exc:
                raise SourceError(f"cannot remove {rel(path)}: {E.write_phrase(exc)}") from exc
            print(f"removed {rel(path)}")
    return 0


def main(argv: list) -> int:
    if argv not in ([], ["--check"]):
        print(f"usage: {SCRIPT} [--check]", file=sys.stderr)
        return 2
    try:
        rendered = load()
        return check(rendered) if argv else write(rendered)
    except SourceError as exc:
        print(f"render-agents: {exc}", file=sys.stderr)
        return 2
    except Exception as exc:
        print(E.crash_line("render-agents", exc), file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
