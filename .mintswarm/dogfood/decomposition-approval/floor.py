#!/usr/bin/env python3
"""Check the structure of a decomposition against the deterministic floor of decomposition approval.

    floor.py --decomposition PATH --issue-document PATH --base REF

Dogfooding stand-in for the control plane's decomposition floor, with the
same rules, reasons and order as `mintswarm-runner tool decomposition-floor`.
The children are read from the decomposition's frontmatter with
`tool frontmatter show`, once, and each child's body is its `### <key>`
section under `## Children`. It checks structure, and the related list
against the questions:

- children-block: the frontmatter reads as a decomposition's, and its
  `children` list is not empty;
- unique-keys: no key is empty, and no two children share a key;
- child-component: an implementation child names one or more components,
  each once;
- known-components: every name in a child's `components` is a component of
  the base config, whatever the child's kind;
- depends-on-siblings: `depends_on` names only siblings;
- no-cycles: the dependencies have no cycle;
- external-waits: each external wait is a positive issue number;
- child-sections: each child has exactly one `### <key>` section under
  `## Children`, and no such section names an unknown key;
- section-layout: each child's section holds nothing before `#### Problem`,
  its `####` subsections are exactly Problem, Suggested approach, Non-goals
  and Acceptance criteria in that order, and `#### Acceptance criteria`
  holds a numbered item;
- coverage: each numbered item under the parent issue's
  `## Acceptance criteria` has a row in `## Coverage`;
- related-questions: each `duplicate` or `contradicts` row of the
  frontmatter's `related` list has a `must_decide` question of its header
  naming its item, as the plan floor's `related_reasons` matches it; clean
  when the frontmatter does not read as a decomposition's, which
  children-block holds.

Headings are found outside fenced blocks only. Paths are relative to the
working directory, the worktree root. All three arguments are required,
each given once as `--name value`; REF must not start with `-`.

The plan floor, .mintswarm/dogfood/plan-approval/floor.py, is loaded by path
and its object store, base-config loading, section, table, frontmatter
command, related-list and verdict helpers are reused: the config is .mintswarm/config.yaml
at the commit REF resolves to, read from an object store made for this run,
never the worktree's. The frontmatter is shown by $MSW_RUST_BIN, or by
runner-at-base.sh when it is unset.

The verdict is written to .mintswarm/job/outputs/floor.json: tool, version,
the sha256 of both documents, the base ref and commit, the component names
of the base config, the verdict (`clean` or `hit`), each rule's result and
reasons, and the rules not evaluated (the child rules after a
`children-block` hit). Exit 0 when clean, 1 on a hit, 2 on unusable input or
an unexpected error, a frontmatter tool that does not start included, with
no verdict left behind. Unusable input prints one `floor.py: ` line with the
reason; an unexpected error prints one fixed line naming only its class
(`floor.py: internal error: unexpected <class>`).

Every message is the floor's own, in the wording of `mintswarm-runner tool
decomposition-floor`: an operating system error or a failure to load the plan
floor is caught where it occurs and re-raised as a fixed cause `from` it,
never shown. The domain errors come from .mintswarm/dogfood/errors.py, loaded
by path.
"""

import hashlib
import importlib.util
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path



def load_errors():
    """errors.py from the directory above this script, loaded by path without writing bytecode.

    Run as a script, a failure prints a fixed line and exits 2; imported by another tool, it raises
    ImportError."""
    written = sys.dont_write_bytecode
    sys.dont_write_bytecode = True  # leave no __pycache__ next to errors.py
    try:
        path = Path(__file__).resolve().parent.parent / "errors.py"
        spec = importlib.util.spec_from_file_location("msw_dogfood_errors", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception as exc:
        if __name__ == "__main__":
            print("floor.py: cannot load errors.py", file=sys.stderr)
            sys.exit(2)
        raise ImportError("cannot load errors.py") from exc
    finally:
        sys.dont_write_bytecode = written
    return module


errors = load_errors()

HERE = Path(__file__).resolve().parent
PLAN_FLOOR = HERE / ".." / "plan-approval" / "floor.py"
VERDICT = Path(".mintswarm/job/outputs/floor.json")
TOOL = "mintswarm-decomposition-floor"
VERSION = 3
RULES = (
    "children-block",
    "unique-keys",
    "child-component",
    "known-components",
    "depends-on-siblings",
    "no-cycles",
    "external-waits",
    "child-sections",
    "section-layout",
    "coverage",
    "related-questions",
)
CHILD_RULES = RULES[1:9]
NOT_A_DECOMPOSITION = "the decomposition: its frontmatter does not read as a decomposition"
NO_CHILDREN = "the decomposition: 'children' is empty"
LAYOUT = ["Problem", "Suggested approach", "Non-goals", "Acceptance criteria"]
FENCE_RUN = re.compile(r"`{3,}|~{3,}")
HEADING = re.compile(r"(#+) ")
ARGS = ("--decomposition", "--issue-document", "--base")
USAGE = "usage: floor.py --decomposition PATH --issue-document PATH --base REF"
CRITERION = re.compile(r"([0-9]+)[.)](?:[ \t]|$)")

P = None  # the plan floor module, once loaded


class InputError(errors.DomainError):
    """Unusable input: exit 2, no verdict."""


class BlockError(errors.DomainError):
    """The children-block rule is a hit; the message is its reason."""


def remove_stale_verdict() -> None:
    try:
        os.unlink(VERDICT)
    except FileNotFoundError:
        pass
    except OSError as exc:
        raise InputError(f"cannot delete the stale verdict {VERDICT}") from exc


def load_plan_floor():
    path = PLAN_FLOOR.resolve()
    if not path.is_file():
        raise InputError(f"the plan floor {path} is missing")
    sys.dont_write_bytecode = True  # leave no __pycache__ next to the plan floor
    try:
        spec = importlib.util.spec_from_file_location("msw_plan_floor", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception as exc:
        raise InputError(f"cannot load the plan floor {path}") from exc
    return module


def parse_args(argv: list) -> dict:
    args = {}
    i = 0
    while i < len(argv):
        name = argv[i]
        if name not in ARGS:
            raise InputError(f"unknown argument {name!r}; {USAGE}")
        if name in args:
            raise InputError(f"{name} given twice; {USAGE}")
        if i + 1 >= len(argv) or argv[i + 1] == "" or argv[i + 1] in ARGS:
            raise InputError(f"{name} needs a value; {USAGE}")
        args[name] = argv[i + 1]
        i += 2
    missing = [name for name in ARGS if name not in args]
    if missing:
        raise InputError(f"missing {', '.join(missing)}; {USAGE}")
    if args["--base"].startswith("-"):
        raise InputError(f"--base must not start with '-': {args['--base']!r}")
    return {
        "decomposition": args["--decomposition"],
        "issue_document": args["--issue-document"],
        "base": args["--base"],
    }


# --- the children ----------------------------------------------------------


def read_frontmatter(text: str):
    """The decomposition's frontmatter, read with `tool frontmatter show`, or None when it does not read as a
    decomposition's."""
    with tempfile.TemporaryDirectory(prefix="msw-decomposition-frontmatter-") as tmp:
        path = os.path.join(tmp, "decomposition.md")
        with open(path, "w", encoding="utf-8", newline="") as handle:
            handle.write(text)
        command = P.frontmatter_command(path)
        try:
            shown = subprocess.run(command, capture_output=True)
        except OSError as exc:
            raise P.cannot_run("mintswarm-runner", exc) from exc
    if shown.returncode != 0:
        return None
    try:
        frontmatter = P.strict_json(shown.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError, RecursionError):
        return None
    if not isinstance(frontmatter, dict) or frontmatter.get("artefact") != "decomposition":
        return None
    if not isinstance(frontmatter.get("children"), list):
        return None
    return frontmatter


def read_children(frontmatter) -> list:
    """The children of the frontmatter read_frontmatter gave; raises BlockError."""
    if frontmatter is None:
        raise BlockError(NOT_A_DECOMPOSITION)
    children = frontmatter["children"]
    if not children:
        raise BlockError(NO_CHILDREN)
    return [
        {
            "key": c["key"],
            "kind": c["kind"],
            "components": c.get("components") or [],
            "depends_on": c.get("depends_on") or [],
            "external_waits": c.get("external_waits") or [],
        }
        for c in children
    ]


def unique_keys(children: list) -> list:
    """The keys of the children in order, each once."""
    return list(dict.fromkeys(c["key"] for c in children))


def key_reasons(children: list) -> list:
    reasons = []
    repeated = []
    for index, c in enumerate(children):
        key = c["key"]
        if not key:
            reasons.append(f"child {index + 1}: the key is empty")
        elif any(other["key"] == key for other in children[:index]) and key not in repeated:
            repeated.append(key)
            reasons.append(f"the key {key!r} is used by more than one child")
    return reasons


def component_reasons(children: list) -> list:
    reasons = []
    for c in children:
        if c["kind"] != "implementation":
            continue
        key = c["key"]
        names = c["components"]
        if not names or not all(names):
            reasons.append(f"child {key!r}: an implementation child needs a non-empty 'components' list of names")
            continue
        for index, name in enumerate(names):
            if name in names[index + 1 :] and name not in names[:index]:
                reasons.append(f"child {key!r}: components names {name!r} twice")
    return reasons


def known_reasons(children: list, components: list) -> list:
    reasons = []
    for c in children:
        for name in dict.fromkeys(c["components"]):
            if name not in components:
                reasons.append(f"child {c['key']!r}: component {name!r} is not in the base config")
    return reasons


def sibling_reasons(children: list) -> list:
    keys = [c["key"] for c in children]
    return [
        f"child {c['key']!r}: depends_on names {dep!r}, which is not a sibling"
        for c in children
        for dep in c["depends_on"]
        if dep not in keys
    ]


def cycle_reasons(children: list) -> list:
    """One reason per back edge found by a three-colour DFS over sibling edges, children and edges in document
    order, duplicate edges kept; an edge goes to the first child with the key it names."""
    keys = [c["key"] for c in children]
    edges = [[keys.index(d) for d in c["depends_on"] if d in keys] for c in children]
    colour = ["white"] * len(children)
    path = []
    reasons = []

    def visit(node: int) -> None:
        colour[node] = "grey"
        path.append(node)
        for dep in edges[node]:
            if colour[dep] == "grey":
                cycle = path[path.index(dep) :] + [dep]
                reasons.append(f"the dependencies form a cycle: {', '.join(keys[n] for n in cycle)}")
            elif colour[dep] == "white":
                visit(dep)
        path.pop()
        colour[node] = "black"

    for node in range(len(children)):
        if colour[node] == "white":
            visit(node)
    return reasons


def wait_reasons(children: list) -> list:
    return [
        f"child {c['key']!r}: external wait {wait} is not a positive issue number"
        for c in children
        for wait in c["external_waits"]
        if wait <= 0
    ]


# --- the child sections ------------------------------------------------------


def deep_headings(lines: list) -> list:
    """(index, level) of each heading of levels 1 to 4 outside fenced blocks, by the plan floor's fence rules."""
    found = []
    fence = None  # (character, length) of the open fence
    for i, line in enumerate(lines):
        stripped = line.lstrip(" \t")
        run = FENCE_RUN.match(stripped)
        if fence is not None:
            if (
                run
                and run.group()[0] == fence[0]
                and len(run.group()) >= fence[1]
                and not stripped[len(run.group()) :].strip()
            ):
                fence = None
            continue
        if run:
            fence = (run.group()[0], len(run.group()))
            continue
        heading = HEADING.match(line)
        if heading and len(heading.group(1)) <= 4:
            found.append((i, len(heading.group(1))))
    return found


def child_sections(text: str) -> list:
    """Each `### ` section under `## Children`, in document order, as (name, body lines, [(index in body,
    title) of each `####` heading]); raises P.DocumentError when there is no single `## Children` section."""
    _, body = P.section(P.document_lines(text), "Children", "the decomposition")
    marks = deep_headings(body)
    starts = [i for i, level in marks if level == 3]
    found = []
    for n, start in enumerate(starts):
        end = starts[n + 1] if n + 1 < len(starts) else len(body)
        subsections = [(i - start - 1, body[i][5:].strip()) for i, level in marks if level == 4 and start < i < end]
        found.append((body[start][4:].strip(), body[start + 1 : end], subsections))
    return found


def section_reasons(children: list, sections: list) -> list:
    keys = unique_keys(children)
    reasons = []
    for key in keys:
        count = sum(1 for name, _, _ in sections if name == key)
        if count == 0:
            reasons.append(f"child {key!r}: no '### {key}' section under '## Children'")
        elif count > 1:
            reasons.append(f"child {key!r}: {count} '### {key}' sections under '## Children'")
    for name, _, _ in sections:
        if name not in keys:
            reasons.append(f"the decomposition: '### {name}' under '## Children' names no child")
    return reasons


def layout_reasons(children: list, sections: list) -> list:
    keys = unique_keys(children)
    reasons = []
    for name, body, subsections in sections:
        if name not in keys:
            continue
        first = subsections[0][0] if subsections else len(body)
        if any(line.strip() for line in body[:first]):
            reasons.append(f"child {name!r}: text before '#### Problem'")
        titles = [title for _, title in subsections]
        if titles != LAYOUT:
            reasons.append(f"child {name!r}: its '####' subsections are {titles!r}, not {LAYOUT!r}")
        if "Acceptance criteria" in titles:
            n = titles.index("Acceptance criteria")
            start = subsections[n][0] + 1
            end = subsections[n + 1][0] if n + 1 < len(subsections) else len(body)
            if not any(CRITERION.match(line) for line in body[start:end]):
                reasons.append(f"child {name!r}: '#### Acceptance criteria' holds no numbered item")
    return reasons


# --- coverage --------------------------------------------------------------


def coverage_reasons(issue: str, decomposition: str) -> list:
    try:
        _, body = P.section(P.issue_body(issue), "Acceptance criteria", "the issue document")
        numbers = [m.group(1) for m in map(CRITERION.match, body) if m]
        if not numbers:
            raise P.DocumentError("the issue document: '## Acceptance criteria' holds no numbered criterion")
        _, coverage = P.section(P.document_lines(decomposition), "Coverage", "the decomposition")
    except P.DocumentError as error:
        return [error.message]
    start = next((i for i, line in enumerate(coverage) if line.strip()), len(coverage))
    table = []
    for line in coverage[start:]:
        if not line.lstrip(" \t").startswith("|"):
            break
        table.append(line)
    if len(table) < 2 or not all(P.SEPARATOR_CELL.fullmatch(cell) for cell in P.table_cells(table[1])):
        return ["the decomposition: '## Coverage' does not start with a table header and a '---' row"]
    rows = [P.table_cells(line) for line in table[2:]]
    reasons = []
    for n in numbers:
        if not any(
            len(cells) >= 2 and cells[0].strip().startswith((f"{n}.", f"{n})")) and cells[1].strip() for cells in rows
        ):
            reasons.append(f"criterion {n} of the issue has no Coverage row")
    return reasons


# --- related list ----------------------------------------------------------


def related_reasons(frontmatter) -> list:
    """The related-questions reasons: each duplicate or contradicts row no must_decide question of the header
    names; none when the frontmatter does not read as a decomposition's."""
    if frontmatter is None:
        return []
    try:
        questions = P.frontmatter_questions(frontmatter)
    except P.RecordError:
        questions = []
    must_decide = [question for kind, question in questions if kind == "must_decide"]
    rows = frontmatter.get("related") or []
    return [f"the decomposition: {reason}" for reason in P.related_reasons(rows, must_decide)]


# --- verdict ---------------------------------------------------------------


def conclude(text: str, issue: str, components: list) -> tuple:
    results = []
    skipped = []

    def record(rule: str, reasons: list) -> None:
        results.append({"rule": rule, "result": "hit" if reasons else "clean", "reasons": reasons})

    frontmatter = read_frontmatter(text)
    try:
        children = read_children(frontmatter)
    except BlockError as error:
        record("children-block", [error.message])
        skipped = list(CHILD_RULES)
    else:
        record("children-block", [])
        record("unique-keys", key_reasons(children))
        record("child-component", component_reasons(children))
        record("known-components", known_reasons(children, components))
        record("depends-on-siblings", sibling_reasons(children))
        record("no-cycles", cycle_reasons(children))
        record("external-waits", wait_reasons(children))
        try:
            sections = child_sections(text)
        except P.DocumentError as error:
            record("child-sections", [error.message])
            record("section-layout", [])
        else:
            record("child-sections", section_reasons(children, sections))
            record("section-layout", layout_reasons(children, sections))
    record("coverage", coverage_reasons(issue, text))
    record("related-questions", related_reasons(frontmatter))
    return results, skipped


def floor(argv: list) -> int:
    global P
    remove_stale_verdict()
    args = parse_args(argv)
    P = load_plan_floor()
    with P.job_object_store({"base": args["base"]}) as (store, commits):
        commit = commits["base"]
        config = P.load_config(commit, git_dir=store)
        if not isinstance(config.get("components"), dict):
            raise InputError(f"config: components at {commit} is not a mapping")
        components = sorted(config["components"])
        data = P.read_document(args["decomposition"], "decomposition")
        issue = P.read_document(args["issue_document"], "issue document")

    results, skipped = conclude(data.decode("utf-8"), issue.decode("utf-8"), components)
    hit = any(r["result"] == "hit" for r in results)
    verdict = {
        "tool": TOOL,
        "version": VERSION,
        "decomposition": {"path": args["decomposition"], "sha256": hashlib.sha256(data).hexdigest()},
        "issue_document": {"path": args["issue_document"], "sha256": hashlib.sha256(issue).hexdigest()},
        "base": {"ref": args["base"], "commit": commit},
        "config": P.CONFIG,
        "components": components,
        "verdict": "hit" if hit else "clean",
        "rules": results,
        "not_evaluated": skipped,
    }
    try:
        P.write_verdict(verdict)
    except OSError as exc:
        raise InputError(f"cannot write the verdict {VERDICT}") from exc
    for r in results:
        line = f"{r['result']:7} {r['rule']}"
        if r["reasons"]:
            line += f": {r['reasons'][0]}"
        print(line)
    print(f"floor: {verdict['verdict']}")
    return 1 if hit else 0


def main(argv: list) -> int:
    try:
        return floor(argv)
    except Exception as exc:  # a crash must never read as a hit or clean
        try:
            os.unlink(VERDICT)
        except Exception:  # the handler itself must always end in exit 2
            pass
        if isinstance(exc, InputError) or (P is not None and isinstance(exc, P.InputError)):
            print(f"floor.py: {exc.message}", file=sys.stderr)
        else:
            print(errors.crash_line("floor.py", exc), file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
