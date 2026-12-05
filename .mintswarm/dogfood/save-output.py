#!/usr/bin/env python3
"""Save the document a stage returned in its final reply.

Dogfooding stand-in for the runner's save step.

    save-output.py [--text] --round N INPUT OUTPUT.md

A thin wrapper: it runs `mintswarm-runner tool save-output` with the same
operands, which applies every rule of "Returning the output" in
.mintswarm/stages.md, reads the document's frontmatter, runs the question
checks, and writes OUTPUT.md and its result record. The runner is
`$MSW_RUST_BIN tool save-output` when MSW_RUST_BIN is set, and otherwise
`runner-at-base.sh save-output`, the runner built at the merge base, from
the directory beside this script. Stdout, stderr and the exit code are the
runner's, passed through unchanged: 0 when saved, 1 when the reply breaks a
rule (nothing is written; stderr names the rule), 2 on a usage error or
when INPUT cannot be read or OUTPUT cannot be written. A MSW_RUST_BIN that
is not an executable file, or a runner that cannot be started, exits 2 with
one line on stderr; a runner killed by a signal exits 2. Standard library
only.

On exit 1, the dispatching session sends the agent one corrective message
that quotes the broken rule and re-runs this script on the new reply; it
never repairs the output by hand. If the reply still fails, the stage is
`failed`, with the runner's message as the reason.
"""

import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def command(operands: list):
    """The argv that runs `tool save-output` on operands, or None when MSW_RUST_BIN names no executable file."""
    binary = os.environ.get("MSW_RUST_BIN")
    if binary:
        if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
            return None
        return [binary, "tool", "save-output", *operands]
    return ["bash", str(HERE / "runner-at-base.sh"), "save-output", *operands]


def main(argv: list) -> int:
    run = command(argv)
    if run is None:
        print(f"save-output: MSW_RUST_BIN is not an executable file: {os.environ['MSW_RUST_BIN']}", file=sys.stderr)
        return 2
    try:
        code = subprocess.run(run).returncode
    except OSError:
        print("save-output: cannot run mintswarm-runner", file=sys.stderr)
        return 2
    return code if code >= 0 else 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
