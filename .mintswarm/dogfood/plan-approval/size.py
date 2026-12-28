#!/usr/bin/env python3
"""Read the size of an analysis or a plan, and print a plan's size for the approval package.

    size.py analysis PATH
    size.py plan PATH

Dogfooding stand-in for the control plane's size estimate. PATH is read as
UTF-8, relative to the working directory.

Both sizes are `size.value` in the document's frontmatter
(`.mintswarm/pipelines/agents/analyse.md`, `.mintswarm/pipelines/agents/plan.md`), read through
`mintswarm-runner tool frontmatter show`, the command floor.py's
frontmatter_command gives ($MSW_RUST_BIN when it is set, runner-at-base.sh
otherwise), so the domain reader has checked it; the prose is never read.

Modes:

- `analysis`: exit 0 and print `size: V` when the frontmatter reads as an
  analysis's and holds a size; exit 1 and print one `unusable size: `
  line with the reason when the runner refuses the frontmatter, it is
  another kind's, or it holds no size, as a failed analysis may.
- `plan`: read the plan's `size.value` and its footprint's
  `production_lines`, which give the lines floor below. Exit 0 and print
  the approval package's size lines:
  - `size: <judged>` when the judged size is at or above the floor;
  - `size: <floor>`, then `size raised from <judged> to <floor> by planned
    lines` when it is below.

Exit 2, with one line on stderr and nothing on stdout, on bad arguments,
an unknown mode, a file that cannot be read or is not UTF-8, a runner that
cannot be run, in `plan` mode a frontmatter the runner refuses, that is
another kind's or that holds no footprint or no size, or any unexpected
error, which prints one fixed line naming only its class
(`size.py: internal error: unexpected <class>`).

Every message is the script's own, in the wording of `mintswarm-runner tool
size`: a read failure is `cannot read PATH: ` and the fixed phrase of
.mintswarm/dogfood/errors.py, loaded by path, and a frontmatter the runner
refuses gives the reader's reason from the runner's stderr line, without its
`frontmatter: PATH: ` prefix. Standard library only.
"""

import importlib.util
import json
import subprocess
import sys
from pathlib import Path

USAGE = "usage: size.py analysis PATH | size.py plan PATH"
SIZES = ("XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL")
# The lines floor of design §5 (mintswarm/mintswarm#299, artifact 5): the
# smallest size whose upper bound holds the production lines; 4XL above 7000.
BANDS = ((25, "XS"), (75, "S"), (200, "M"), (500, "L"), (1200, "XL"), (3000, "2XL"), (7000, "3XL"))
MODES = ("analysis", "plan")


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
            print("size.py: cannot load errors.py", file=sys.stderr)
            sys.exit(2)
        raise ImportError("cannot load errors.py") from exc
    finally:
        sys.dont_write_bytecode = written
    return module


errors = load_errors()


class UsageError(errors.DomainError):
    """Unusable input: exit 2, nothing on stdout."""


class SizeError(errors.DomainError):
    """Why a frontmatter holds no usable size: a bare reason, which each mode words in its own line."""


def load_floor():
    sys.dont_write_bytecode = True  # leave no __pycache__ next to the scripts
    path = Path(__file__).resolve().parent / "floor.py"
    spec = importlib.util.spec_from_file_location("msw_floor", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def floor_size(lines: int) -> str:
    for bound, size in BANDS:
        if lines <= bound:
            return size
    return SIZES[-1]


def shown(path: str, floor) -> dict:
    """The frontmatter of the document at path, as `tool frontmatter show` prints it; raises SizeError with the
    reason when the runner refuses it, and UsageError when the runner cannot be run.

    The reason is the reader's error, the runner's stderr line without its `frontmatter: PATH: ` prefix, as
    `tool size` words it; or the script's own when the runner gives no reason or no JSON object."""
    try:
        command = floor.frontmatter_command(path)
    except floor.InputError as error:
        raise UsageError(error.message) from error
    try:
        shown = subprocess.run(command, capture_output=True)
    except OSError as exc:
        raise UsageError(f"cannot run {command[0]}") from exc
    if shown.returncode != 0:
        # The runner's own line, the reader's error after `frontmatter: PATH: `: mintswarm text, passed on.
        detail = " ".join(shown.stderr.decode("utf-8", "replace").split())
        prefix = f"frontmatter: {path}: "
        if detail.startswith(prefix):
            detail = detail[len(prefix) :]
        raise SizeError(detail if detail else "the runner gave no reason")
    try:
        frontmatter = json.loads(shown.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as exc:
        raise SizeError("the runner printed no JSON") from exc
    if not isinstance(frontmatter, dict):
        raise SizeError("the runner printed no JSON object")
    return frontmatter


def analysis_size(path: str, floor) -> str:
    """The size the analysis's frontmatter holds; raises SizeError when the runner refuses the frontmatter, it is
    another kind's or it holds no size, and UsageError when the runner cannot be run."""
    frontmatter = shown(path, floor)
    if frontmatter.get("artefact") != "analysis":
        raise SizeError(f"the document is a {frontmatter.get('artefact')}, not an analysis")
    size = frontmatter.get("size")
    value = size.get("value") if isinstance(size, dict) else None
    if value not in SIZES:
        raise SizeError("the frontmatter holds no size")
    return value


def plan_size(path: str, floor) -> tuple:
    """(judged size, production_lines) from the plan's frontmatter; raises UsageError when the runner refuses the
    frontmatter or cannot be run, it is another kind's, or it holds no footprint or no size."""
    try:
        frontmatter = shown(path, floor)
    except SizeError as error:
        raise UsageError(f"the plan's frontmatter is not usable: {error.message}") from error
    if frontmatter.get("artefact") != "plan":
        raise UsageError(f"the document's artefact is {frontmatter.get('artefact')}, not plan")
    footprint = frontmatter.get("footprint")
    if not isinstance(footprint, dict):
        raise UsageError("the plan's frontmatter holds no footprint")
    size = frontmatter.get("size")
    value = size.get("value") if isinstance(size, dict) else None
    if value not in SIZES:
        raise UsageError("the plan's frontmatter holds no size")
    return value, footprint["production_lines"]


def run(argv: list) -> tuple:
    """(exit code, stdout lines)."""
    if len(argv) != 2:
        raise UsageError(USAGE)
    mode, path = argv
    if mode not in MODES:
        raise UsageError(f"unknown mode {json.dumps(mode, ensure_ascii=False)}; {USAGE}")
    try:
        Path(path).read_bytes().decode("utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise UsageError(f"cannot read {path}: {errors.read_phrase(exc)}") from exc
    floor = load_floor()
    if mode == "analysis":
        try:
            return 0, [f"size: {analysis_size(path, floor)}"]
        except SizeError as error:
            return 1, [f"unusable size: {error.message}"]
    judged, planned = plan_size(path, floor)
    lowest = floor_size(planned)
    if SIZES.index(judged) >= SIZES.index(lowest):
        return 0, [f"size: {judged}"]
    return 0, [f"size: {lowest}", f"size raised from {judged} to {lowest} by planned lines"]


def main(argv: list) -> int:
    try:
        code, out = run(argv)
    except UsageError as error:
        print(f"size.py: {error.message}", file=sys.stderr)
        return 2
    except Exception as exc:  # a crash must never read as a size
        print(errors.crash_line("size.py", exc), file=sys.stderr)
        return 2
    for line in out:
        print(line)
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
