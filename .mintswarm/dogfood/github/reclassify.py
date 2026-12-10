#!/usr/bin/env python3
"""Check that a parent issue may have children filed under it.

    reclassify.py check-parent PARENT [--base origin/<work branch>]

Dogfooding stand-in for the runner's parent check before decomposed children
are filed. Re-classifying a split issue as a plan is `mintswarm-server
reclassify split` (crates/server/README.md); this script has no split.
Every GitHub call goes through bot-gh.sh, so as the bee, the runner App.

check-parent reads .mintswarm/config.yaml at the base ref (--base, resolved
with `git rev-parse --verify` in the current directory), never the worktree's
copy: `git show COMMIT:.mintswarm/config.yaml` piped to
`yq -o=json . /dev/stdin`. The issue types are tracker.kinds:

    tracker:
      kinds:
        design:         {issue_type: Design}
        plan:           {issue_type: Plan}
        implementation: {issue_type: Task}

It reads the parent and exits 0 when its type is the plan or the design type;
otherwise it exits 1 with
`refusing to file children under #N: type <name or none> is neither Plan nor Design`.

shown_frontmatter(path) gives a document's frontmatter as `mintswarm-runner
tool frontmatter show` prints it, through the command floor.py's
frontmatter_command gives ($MSW_RUST_BIN when it is set, runner-at-base.sh
otherwise; ../plan-approval/floor.py is loaded by path, only when needed,
without writing bytecode). msw-state.py loads this script for it.

Exits 0 on success; 1 on a refusal, or when git, yq or a request fails;
2 on bad arguments or configuration. Standard library only.
"""

import argparse
import importlib.util
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
BOT_GH = HERE / "bot-gh.sh"
FLOOR = HERE.parent / "plan-approval" / "floor.py"
CONFIG = ".mintswarm/config.yaml"
KINDS = ("implementation", "plan", "design")


class UsageError(Exception):
    pass


class RunnerError(Exception):
    """floor.py cannot be loaded, or the runner it names cannot be run."""


class FrontmatterError(Exception):
    """The runner refuses the document's frontmatter, or prints no JSON object for it."""


def run(argv: list, data: str = None) -> str:
    try:
        proc = subprocess.run(argv, input=data, capture_output=True, text=True)
    except OSError as exc:
        raise RuntimeError(f"cannot run {argv[0]}: {exc}") from exc
    if proc.returncode != 0:
        raise RuntimeError(f"{' '.join(argv[:2])} failed: {proc.stderr.strip()}")
    return proc.stdout


def issue_types(ref: str) -> dict:
    try:
        commit = run(["git", "rev-parse", "--verify", "--quiet", "--end-of-options", f"{ref}^{{commit}}"]).strip()
    except RuntimeError as exc:
        raise RuntimeError(f"base ref {ref!r} does not resolve to a commit") from exc
    text = run(["git", "show", f"{commit}:{CONFIG}"])
    config = json.loads(run(["yq", "-o=json", ".", "/dev/stdin"], text) or "null")
    if not isinstance(config, dict):
        raise UsageError(f"{CONFIG} at {ref} is not a mapping")
    kinds = (config.get("tracker") or {}).get("kinds") if isinstance(config.get("tracker"), dict) else None
    if not isinstance(kinds, dict):
        raise UsageError(f"tracker.kinds at {ref} must be a mapping")
    types = {}
    for kind in KINDS:
        entry = kinds.get(kind)
        name = entry.get("issue_type") if isinstance(entry, dict) else None
        if not isinstance(name, str) or not name.strip():
            raise UsageError(f"tracker.kinds.{kind}.issue_type at {ref} must be a type name")
        types[kind] = name
    return types


def shown_frontmatter(path: str) -> dict:
    """The frontmatter of the document at path, as `mintswarm-runner tool frontmatter show` prints it.

    The command is floor.py's frontmatter_command, floor.py loaded by path, only when this is called, without
    writing bytecode. Raises RunnerError when floor.py cannot be loaded or the runner cannot be run, and
    FrontmatterError when the runner refuses the frontmatter or prints no JSON object."""
    written = sys.dont_write_bytecode
    sys.dont_write_bytecode = True  # leave no __pycache__ next to floor.py or errors.py
    try:
        spec = importlib.util.spec_from_file_location("msw_plan_floor", FLOOR)
        floor = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(floor)
    except Exception:
        raise RunnerError("cannot load floor.py") from None
    finally:
        sys.dont_write_bytecode = written
    try:
        command = floor.frontmatter_command(path)
    except floor.InputError as err:
        raise RunnerError(err.message) from None
    try:
        shown = subprocess.run(command, capture_output=True)
    except OSError:
        raise RunnerError(f"cannot run {command[0]}") from None
    if shown.returncode != 0:
        detail = shown.stderr.decode("utf-8", "replace").strip()
        raise FrontmatterError(
            f"the frontmatter is not usable: {detail}" if detail else "the frontmatter is not usable"
        )
    try:
        frontmatter = json.loads(shown.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise FrontmatterError("the frontmatter is not usable: the runner printed no JSON") from None
    if not isinstance(frontmatter, dict):
        raise FrontmatterError("the frontmatter is not usable: the runner printed no JSON object")
    return frontmatter


def gh(args: list, body: dict = None):
    argv = [str(BOT_GH), "api"] + args
    if body is not None:
        argv += ["--input", "-"]
    return json.loads(run(argv, json.dumps(body) if body is not None else None) or "null")


def type_of(issue) -> str:
    if not isinstance(issue, dict):
        raise RuntimeError("GitHub returned no issue")
    kind = issue.get("type")
    name = kind.get("name") if isinstance(kind, dict) else None
    return name if isinstance(name, str) else None


def check_parent(number: int, base: str) -> int:
    types = issue_types(base)
    current = type_of(gh([f"repos/{{owner}}/{{repo}}/issues/{number}"]))
    if current in (types["plan"], types["design"]):
        print(f"#{number} is a {current} issue: children may be filed under it")
        return 0
    print(
        f"refusing to file children under #{number}: type {current or 'none'} is neither"
        f" {types['plan']} nor {types['design']}",
        file=sys.stderr,
    )
    return 1


def default_base() -> str:
    """origin/ and the work branch, read by ../project-setup.py loaded by path; RuntimeError when it cannot be."""
    sys.dont_write_bytecode = True  # leave no __pycache__ next to project-setup.py
    try:
        spec = importlib.util.spec_from_file_location("msw_project_setup", HERE.parent / "project-setup.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception:
        raise RuntimeError("cannot load project-setup.py") from None
    try:
        return "origin/" + module.work_branch()
    except module.SetupError as err:
        raise RuntimeError(f"cannot read the work branch: {err}") from None


def main(argv: list) -> int:
    parser = argparse.ArgumentParser(description="Check a parent's type.")
    sub = parser.add_subparsers(dest="action", required=True)
    c = sub.add_parser("check-parent", help="refuse a parent that is neither a plan nor a design issue")
    c.add_argument("number", type=int, help="parent issue number")
    c.add_argument("--base", default=None, help="ref to read the config at (default origin/<work branch>)")
    args = parser.parse_args(argv)

    try:
        if getattr(args, "base", "") is None:
            args.base = default_base()
        if args.number <= 0:
            raise UsageError("the issue number must be positive")
        return check_parent(args.number, args.base)
    except UsageError as err:
        print(f"reclassify.py: {err}", file=sys.stderr)
        return 2
    except (RuntimeError, json.JSONDecodeError, OSError) as err:
        print(f"reclassify.py: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
