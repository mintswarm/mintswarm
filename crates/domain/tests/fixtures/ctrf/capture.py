#!/usr/bin/env python3
"""Capture a gates round written by run-gates.py, as fixtures for the domain crate's CTRF types.

Usage: capture.py

Writes `.mintswarm/job/inputs/gates.json` with six gates into a fresh temporary job directory
outside the repository, runs the real `.mintswarm/dogfood/run-gates.py` there unchanged, and copies
its report and its input next to this script, as `round.ctrf.json` and `round.gates.json`. The six
gates cover each test shape the report has:

- a passing gate with two lines of output, and a silent passing gate;
- a failing gate with output and exit code 3, and a silent failing gate with exit code 1;
- a gate that prints a line and times out after 0.5 s (`rawStatus` `timeout`, `exitCode` null);
- a passing gate with the default integer timeout.

The job directory is outside the repository, so `cargo metadata` finds no workspace there and the
round's build prune is skipped; it is removed afterwards. All gate output is ASCII, so the report's
bytes are what serde_json pretty-prints too: the domain crate's round-trip test relies on that.

It reads `.mintswarm/dogfood/` and never modifies it. No gate runs it, so the committed fixtures are
refreshed by hand. Refresh them whenever a change touches run-gates.py's report or
`crates/domain/src/ctrf.rs`, from the repository root:

    PYTHONDONTWRITEBYTECODE=1 python3 crates/domain/tests/fixtures/ctrf/capture.py
    cargo nextest run -p mintswarm-domain --test ctrf --test ctrf_verdict

Standard library only.
"""

import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[4]
RUN_GATES = ROOT / ".mintswarm" / "dogfood" / "run-gates.py"
GATES = [
    {"name": "pass-output", "command": "printf 'line one\\nline two\\n'", "timeout": 60},
    {"name": "pass-silent", "command": "true", "timeout": 60},
    {"name": "fail-output", "command": "echo 'something broke' >&2; exit 3", "timeout": 60},
    {"name": "fail-silent", "command": "exit 1", "timeout": 60},
    {"name": "time-out", "command": "echo waiting; sleep 5", "timeout": 0.5},
    {"name": "default-timeout", "command": "echo done"},
]


def main() -> int:
    job = Path(tempfile.mkdtemp(prefix="msw-ctrf-capture-"))
    try:
        gates_json = job / ".mintswarm" / "job" / "inputs" / "gates.json"
        gates_json.parent.mkdir(parents=True)
        gates_json.write_text(json.dumps({"gates": GATES}, indent=2) + "\n", encoding="utf-8")
        proc = subprocess.run(
            [sys.executable, "-I", str(RUN_GATES)], cwd=job, capture_output=True, text=True, check=False
        )
        report = job / ".mintswarm" / "job" / "outputs" / "gates.ctrf.json"
        if proc.returncode not in (0, 1) or not report.is_file():
            print(f"capture: run-gates.py exited {proc.returncode}:\n{proc.stdout}{proc.stderr}", file=sys.stderr)
            return 1
        shutil.copyfile(report, HERE / "round.ctrf.json")
        shutil.copyfile(gates_json, HERE / "round.gates.json")
    finally:
        shutil.rmtree(job, ignore_errors=True)
    print(f"capture: wrote {HERE / 'round.ctrf.json'} and {HERE / 'round.gates.json'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
