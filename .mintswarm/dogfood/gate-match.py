#!/usr/bin/env python3
"""Select the gates a change can affect by path globs, with no Rust build: the CI twin of
`mintswarm-runner tool gate-select`.

    gate-match.py --gates GATES --changed CHANGED

GATES is the `pipeline.gates` block of `.mintswarm/config.yaml` as JSON (`yq -o=json
'.pipeline.gates'`): an object whose `run` is a non-empty list of gates, each with a non-empty
string `name` and `command`, an optional `timeout` (an integer of 1 or more, 1800 when absent)
and optional `paths` (a non-empty list of non-empty glob strings), and whose optional `run_all`
is a list of non-empty glob strings. CHANGED holds the changed paths separated by NUL bytes, as
`git diff -z --name-only --no-renames` writes them; empty entries are ignored.

It applies the rule of `mintswarm_rules::gate_select` (crates/rules/src/gate_select.rs) with its
reasons word for word. Each gate is decided by the first of five steps that applies:

1. (`--all` in the Rust tool; not offered here: a full run reads the config alone);
2. a changed path matches `run_all` or is `.mintswarm/config.yaml`:
   `shared input changed: <path>`;
3. the gate declares no `paths`: `no paths declared`;
4. a changed path matches one of the gate's `paths`: `affected: <path> matches <glob>`;
5. otherwise the gate does not run: `not affected: no changed path matches its paths`.

The changed paths are sorted and deduplicated first, so the path a reason names is the first
sorted one that matches, and the glob is the gate's first in config order that matches it.
Globs have the semantics of crates/rules/src/glob.rs and match case-insensitively: `**/` an
optional run of characters ending in `/`, `**` any run, `*` any run without `/`, `?` one character
other than `/`, and every other character itself. Python's case folding differs from Rust's simple
lowercase for a few non-ASCII pairs; ASCII paths match exactly as in Rust.

On success it prints `{"gates": [...]}` on stdout, every `run` entry in config order as
`{"name", "command", "timeout", "run", "reason"}`, and exits 0. A selection in which no gate runs,
or any unusable input, is one `gate-match: ` line on stderr, exit 2 and nothing on stdout.
Standard library only; it runs nothing and reads only its two files.
"""

import json
import re
import sys

CONFIG = ".mintswarm/config.yaml"
NO_PATHS = "no paths declared"
NOT_AFFECTED = "not affected: no changed path matches its paths"
DEFAULT_TIMEOUT = 1800
USAGE = "usage: gate-match.py --gates GATES --changed CHANGED"


class Unusable(Exception):
    """An input this tool cannot use; the message is its own."""


def glob(pattern: str) -> "re.Pattern":
    """The glob as a case-insensitive regular expression for a full match."""
    out = []
    i = 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out.append("(?:.*/)?")
            i += 3
        elif pattern.startswith("**", i):
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    return re.compile("".join(out), re.DOTALL | re.IGNORECASE)


def globs(value, where: str, allow_empty: bool) -> list:
    """A list of non-empty glob strings at `where`."""
    if not isinstance(value, list) or (not value and not allow_empty):
        qualifier = "" if allow_empty else "non-empty "
        raise Unusable(f"{where} must be a {qualifier}list of non-empty strings")
    for item in value:
        if not isinstance(item, str) or not item:
            raise Unusable(f"{where} must be a list of non-empty strings")
    return value


def gates_block(block) -> tuple:
    """(run, run_all) from the `pipeline.gates` block, checked."""
    if not isinstance(block, dict):
        raise Unusable("pipeline.gates is not an object")
    run = block.get("run")
    if not isinstance(run, list) or not run:
        raise Unusable("pipeline.gates.run must be a non-empty list")
    checked = []
    for index, gate in enumerate(run):
        where = f"pipeline.gates.run[{index}]"
        if not isinstance(gate, dict):
            raise Unusable(f"{where} is not an object")
        name, command = gate.get("name"), gate.get("command")
        if not isinstance(name, str) or not name.strip():
            raise Unusable(f"{where}.name must be a non-empty string")
        if not isinstance(command, str) or not command.strip():
            raise Unusable(f"{where}.command must be a non-empty string")
        timeout = gate.get("timeout", DEFAULT_TIMEOUT)
        if not isinstance(timeout, int) or isinstance(timeout, bool) or timeout < 1:
            raise Unusable(f"{where}.timeout must be an integer of 1 or more")
        paths = gate.get("paths")
        if paths is not None:
            paths = globs(paths, f"{where}.paths", False)
        checked.append({"name": name, "command": command, "timeout": timeout, "paths": paths})
    run_all = block.get("run_all")
    run_all = [] if run_all is None else globs(run_all, "pipeline.gates.run_all", True)
    return checked, run_all


def select(run: list, run_all: list, changed: list) -> list:
    """Every gate of `run`, in order, with whether it runs and why; raises Unusable when none runs."""
    changed = sorted(set(changed))
    shared_globs = [glob(pattern) for pattern in [*run_all, CONFIG]]
    shared = next((path for path in changed if any(g.fullmatch(path) for g in shared_globs)), None)
    gates = []
    for gate in run:
        runs, reason = decide(gate, changed, shared)
        gates.append(
            {
                "name": gate["name"],
                "command": gate["command"],
                "timeout": gate["timeout"],
                "run": runs,
                "reason": reason,
            }
        )
    if not any(gate["run"] for gate in gates):
        raise Unusable("no gate selected")
    return gates


def decide(gate: dict, changed: list, shared) -> tuple:
    """Whether `gate` runs and why, given the sorted changed paths and the first shared input."""
    if shared is not None:
        return True, f"shared input changed: {shared}"
    if not gate["paths"]:
        return True, NO_PATHS
    compiled = [glob(pattern) for pattern in gate["paths"]]
    for path in changed:
        for pattern, regex in zip(gate["paths"], compiled):
            if regex.fullmatch(path):
                return True, f"affected: {path} matches {pattern}"
    return False, NOT_AFFECTED


def arguments(argv: list) -> dict:
    """--gates and --changed, each given once with a value."""
    args = {}
    i = 0
    while i < len(argv):
        flag = argv[i]
        if flag not in ("--gates", "--changed") or flag in args or i + 1 >= len(argv):
            raise Unusable(USAGE)
        args[flag] = argv[i + 1]
        i += 2
    if set(args) != {"--gates", "--changed"}:
        raise Unusable(USAGE)
    return args


def read(path: str, what: str) -> bytes:
    try:
        with open(path, "rb") as handle:
            return handle.read()
    except OSError as exc:
        raise Unusable(f"cannot read the {what} file {path}") from exc


def main(argv: list) -> int:
    try:
        args = arguments(argv)
        try:
            block = json.loads(read(args["--gates"], "gates").decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise Unusable(f"the gates file {args['--gates']} is not JSON") from exc
        try:
            changed = read(args["--changed"], "changed").decode("utf-8")
        except UnicodeDecodeError as exc:
            raise Unusable(f"the changed file {args['--changed']} is not UTF-8") from exc
        run, run_all = gates_block(block)
        gates = select(run, run_all, [path for path in changed.split("\0") if path])
    except Unusable as exc:
        print(f"gate-match: {exc}", file=sys.stderr)
        return 2
    sys.stdout.write(json.dumps({"gates": gates}) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
