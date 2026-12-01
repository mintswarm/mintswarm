#!/usr/bin/env python3
"""Select the gates a change can affect by path globs, with no Rust build: the CI twin of
`mintswarm-runner tool gate-select`.

    gate-match.py --gates GATES --base COMMIT --head COMMIT [--all]

GATES is the `pipeline.gates` block of `.mintswarm/config.yaml` as JSON (`yq -o=json
'.pipeline.gates'`): an object whose `run` is a non-empty list of gates, each with a non-empty
string `name` and `command`, an optional `timeout` (an integer of 1 or more, 1800 when absent)
and optional `paths` (a non-empty list of non-empty glob strings), and whose optional `run_all`
is a list of non-empty glob strings.

The changed paths are those of the repository in the working directory from the one merge base of
`--base` and `--head` to `--head`, as `git diff --no-renames --name-only -z` lists them: both paths
of a rename and every deleted path count. They are taken with `--all` too, so a full run still
needs a usable base and head.

It applies the path steps of the rule of `mintswarm_rules::gate_select`
(crates/rules/src/gate_select.rs) with their reasons word for word; it knows no crates. Each gate
is decided by the first of five steps that applies:

1. `--all` was given: `full run requested`;
2. a changed path matches `run_all` or is `.mintswarm/config.yaml`:
   `shared input changed: <path>`;
3. the gate declares no `paths`: `no paths declared`;
4. a changed path matches one of the gate's `paths`: `affected: <path> matches <glob>`;
5. otherwise the gate does not run: `not affected: no changed path or crate selects it`.

The changed paths are sorted and deduplicated first, so the path a reason names is the first
sorted one that matches, and the glob is the gate's first in config order that matches it.
Globs have the semantics of crates/rules/src/glob.rs: `**/` an optional run of characters ending
in `/`, `**` any run, `*` any run without `/`, `?` one character other than `/`, and every other
character itself. They match case-insensitively as glob.rs does, by comparing each character's
simple lowercase: U+0130 becomes `i`, and any other character its lowercase when that is one
character, else itself.

On success it prints `{"gates": [...]}` on stdout, every `run` entry in config order as
`{"name", "command", "timeout", "run", "reason"}`, and exits 0. A selection in which no gate runs,
or any unusable input, is one `gate-match: ` line on stderr, exit 2 and nothing on stdout.
Standard library only; it reads its gates file and runs git, and nothing else.
"""

import json
import re
import subprocess
import sys

CONFIG = ".mintswarm/config.yaml"
FULL_RUN = "full run requested"
NO_PATHS = "no paths declared"
NOT_AFFECTED = "not affected: no changed path or crate selects it"
DEFAULT_TIMEOUT = 1800
USAGE = "usage: gate-match.py --gates GATES --base COMMIT --head COMMIT [--all]"


class Unusable(Exception):
    """An input this tool cannot use; the message is its own."""


def lower(c: str) -> str:
    """The character's simple lowercase, as glob.rs's `lower` gives it."""
    if c == "İ":
        return "i"
    lowered = c.lower()
    return lowered if len(lowered) == 1 else c


def fold(text: str) -> str:
    """`text` with every character replaced by its simple lowercase."""
    return "".join(lower(c) for c in text)


def glob(pattern: str) -> "re.Pattern":
    """The glob as a regular expression for a full match of a folded path."""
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
            out.append(re.escape(lower(pattern[i])))
            i += 1
    return re.compile("".join(out), re.DOTALL)


def matches(regex: "re.Pattern", path: str) -> bool:
    """Whether the compiled glob matches the whole of `path`, case-insensitively."""
    return regex.fullmatch(fold(path)) is not None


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


def select(run: list, run_all: list, changed: list, full: bool = False) -> list:
    """Every gate of `run`, in order, with whether it runs and why; raises Unusable when none runs."""
    changed = sorted(set(changed))
    shared_globs = [glob(pattern) for pattern in [*run_all, CONFIG]]
    shared = next((path for path in changed if any(matches(g, path) for g in shared_globs)), None)
    gates = []
    for gate in run:
        runs, reason = decide(gate, changed, shared, full)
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


def decide(gate: dict, changed: list, shared, full: bool) -> tuple:
    """Whether `gate` runs and why, given the sorted changed paths and the first shared input."""
    if full:
        return True, FULL_RUN
    if shared is not None:
        return True, f"shared input changed: {shared}"
    if not gate["paths"]:
        return True, NO_PATHS
    compiled = [glob(pattern) for pattern in gate["paths"]]
    for path in changed:
        for pattern, regex in zip(gate["paths"], compiled):
            if matches(regex, path):
                return True, f"affected: {path} matches {pattern}"
    return False, NOT_AFFECTED


def git(*args: str) -> tuple:
    """(exit code, stdout) of git run with `args` in the working directory."""
    try:
        proc = subprocess.run(["git", *args], stdin=subprocess.DEVNULL, capture_output=True)
    except OSError as exc:
        raise Unusable("cannot run git") from exc
    return proc.returncode, proc.stdout


def commit(revision: str, flag: str) -> str:
    """The full id of the commit `revision` names."""
    code, out = git("rev-parse", "--verify", "--quiet", "--end-of-options", f"{revision}^{{commit}}")
    if code != 0:
        raise Unusable(f"{flag} is not a commit")
    return out.decode("ascii").strip()


def changed_paths(base: str, head: str) -> list:
    """The paths changed from the one merge base of `base` and `head` to `head`."""
    base, head = commit(base, "--base"), commit(head, "--head")
    code, out = git("merge-base", "--all", base, head)
    merge_bases = out.split()
    if code not in (0, 1) or len(merge_bases) != 1:
        raise Unusable("base and head do not have exactly one merge base")
    code, out = git(
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--no-renames",
        "--name-only",
        "-z",
        merge_bases[0].decode("ascii"),
        head,
        "--",
    )
    if code != 0:
        raise Unusable("the VCS failed")
    try:
        return [path.decode("utf-8") for path in out.split(b"\0") if path]
    except UnicodeDecodeError as exc:
        raise Unusable("a changed path is not UTF-8") from exc


def arguments(argv: list) -> dict:
    """--gates, --base and --head, each given once with a value, and --all at most once."""
    args = {}
    i = 0
    while i < len(argv):
        flag = argv[i]
        if flag == "--all" and flag not in args:
            args[flag] = True
            i += 1
            continue
        if flag not in ("--gates", "--base", "--head") or flag in args or i + 1 >= len(argv):
            raise Unusable(USAGE)
        args[flag] = argv[i + 1]
        i += 2
    if not {"--gates", "--base", "--head"} <= set(args):
        raise Unusable(USAGE)
    return args


def main(argv: list) -> int:
    try:
        args = arguments(argv)
        try:
            with open(args["--gates"], "rb") as handle:
                block = json.loads(handle.read().decode("utf-8"))
        except OSError as exc:
            raise Unusable(f"cannot read the gates file {args['--gates']}") from exc
        except (UnicodeDecodeError, ValueError) as exc:
            raise Unusable(f"the gates file {args['--gates']} is not JSON") from exc
        run, run_all = gates_block(block)
        changed = changed_paths(args["--base"], args["--head"])
        gates = select(run, run_all, changed, "--all" in args)
    except Unusable as exc:
        print(f"gate-match: {exc}", file=sys.stderr)
        return 2
    sys.stdout.write(json.dumps({"gates": gates}) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
