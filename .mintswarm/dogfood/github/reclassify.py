#!/usr/bin/env python3
"""The frontmatter reader msw-state.py loads; no longer a plane stand-in.

    reclassify.py

It runs no subcommand: run as a script it prints a usage line and exits 2.
Re-classifying a split issue as a plan is `mintswarm-server reclassify split`,
checking a parent's type is `mintswarm-server reclassify check-parent`, and
filing a decomposition's children is `mintswarm-server tool file-tickets`
(crates/server/README.md).

shown_frontmatter(path) gives a document's frontmatter as `mintswarm-runner
tool frontmatter show` prints it, through the command floor.py's
frontmatter_command gives ($MSW_RUST_BIN when it is set, runner-at-base.sh
otherwise; ../plan-approval/floor.py is loaded by path, only when needed,
without writing bytecode). It raises RunnerError when floor.py cannot be loaded
or the runner cannot be run, and FrontmatterError when the runner refuses the
frontmatter or prints no JSON object. A refusal's detail is the runner's own
line, the last non-blank stderr line when it starts with `frontmatter: `, and
otherwise only that the runner exited N: no other runner, cargo or git text is
relayed. msw-state.py loads this module for it. Standard library only.
"""

import importlib.util
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
FLOOR = HERE.parent / "plan-approval" / "floor.py"
# The start of the line `mintswarm-runner tool frontmatter show` refuses a frontmatter with.
RUNNER_PREFIX = "frontmatter: "


class RunnerError(Exception):
    """floor.py cannot be loaded, or the runner it names cannot be run."""


class FrontmatterError(Exception):
    """The runner refuses the document's frontmatter, or prints no JSON object for it."""


def refusal(stderr: bytes, status: int) -> str:
    """The runner's own one-line refusal, the last non-blank stderr line when it starts with RUNNER_PREFIX;
    otherwise that the runner exited STATUS, so no cargo, git or other text is relayed."""
    lines = [line.strip() for line in stderr.decode("utf-8", "replace").splitlines() if line.strip()]
    if lines and lines[-1].startswith(RUNNER_PREFIX):
        return lines[-1]
    return f"the runner exited {status}"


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
        raise FrontmatterError(f"the frontmatter is not usable: {refusal(shown.stderr, shown.returncode)}")
    try:
        frontmatter = json.loads(shown.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise FrontmatterError("the frontmatter is not usable: the runner printed no JSON") from None
    if not isinstance(frontmatter, dict):
        raise FrontmatterError("the frontmatter is not usable: the runner printed no JSON object")
    return frontmatter


def main(argv: list) -> int:
    print("reclassify.py: no subcommand; it is the frontmatter reader msw-state.py loads", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
