#!/usr/bin/env python3
"""Self-test for gate-match.py, run by the gate-match-selftest gate.

    gate-match-selftest.py

The rule cases mirror crates/rules/tests/gate_select.rs one for one, with the same gates, paths and
reasons, so the CI twin keeps the Rust rule's decisions and wording: shared inputs by run_all and by
.mintswarm/config.yaml, no paths, the affected path and glob, not affected, config order,
case-insensitive matching, order-independent reasons and the empty selection. The glob cases pin the
semantics of crates/rules/src/glob.rs. The coarse cases read crates/rules/tests/fixtures/gate_select/
coarse-gates.yaml through `yq -o=json`, the same copy of the config's gates block the Rust cases
read, and check that a web/ change selects no Rust gate and a docs/ change no Rust or TypeScript
gate. The command-line cases run gate-match.py on files under build/gate-match-selftest/ of this
repository and check its output, its refusals and its exit codes.

Prints one line per case; exits 0 only when every case passes, 1 otherwise. The scratch directory
is removed afterwards. Needs python3 and, for the coarse cases, yq on PATH.
"""

import importlib.util
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "gate-match.py"
SOURCE = HERE.parent.parent
COARSE = SOURCE / "crates" / "rules" / "tests" / "fixtures" / "gate_select" / "coarse-gates.yaml"
SCRATCH = SOURCE / "build" / "gate-match-selftest"
RUST_GATES = [
    "rust-format",
    "rust-lint",
    "rust-test",
    "rust-test-postgres",
    "schemas-drift",
    "tenet-imports",
    "save-output-selftest-rust",
    "msw-vcs-selftest-rust",
    "plan-approval-selftest-rust",
]
TYPESCRIPT_GATES = ["typescript-typecheck", "typescript-lint", "typescript-format", "typescript-test"]
NOT_AFFECTED = "not affected: no changed path matches its paths"

sys.dont_write_bytecode = True  # leave no __pycache__ next to gate-match.py
_spec = importlib.util.spec_from_file_location("gate_match", SCRIPT)
gm = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gm)


class Failed(Exception):
    """A case's expectation does not hold."""


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise Failed(message)


def gate(name: str, paths=None) -> dict:
    return {"name": name, "command": f"run {name}", "timeout": 1800, "paths": paths}


def three() -> list:
    return [gate("whitespace"), gate("alpha", ["a/**"]), gate("beta", ["b/**", "docs/*.md"])]


def decisions(gates: list) -> list:
    return [(g["name"], g["run"], g["reason"]) for g in gates]


def case_full_run_by_run_all() -> None:
    got = gm.select(three(), ["Cargo.toml", "Cargo.lock"], ["z/other", "Cargo.lock", "a/x"])
    reason = "shared input changed: Cargo.lock"
    expect(decisions(got) == [("whitespace", True, reason), ("alpha", True, reason), ("beta", True, reason)], got)


def case_no_paths() -> None:
    got = gm.select(three(), ["Cargo.toml"], ["a/x"])
    expect(decisions(got)[0] == ("whitespace", True, "no paths declared"), got)


def case_affected() -> None:
    got = gm.select(three(), [], ["z/other", "docs/guide.md", "c/x", "aa/y"])
    expect(
        decisions(got)
        == [
            ("whitespace", True, "no paths declared"),
            ("alpha", False, NOT_AFFECTED),
            ("beta", True, "affected: docs/guide.md matches docs/*.md"),
        ],
        got,
    )


def case_first_glob() -> None:
    run = [gate("whitespace"), gate("both", ["b/**", "**/x"])]
    expect(gm.select(run, [], ["c/x", "b/x", "b/a"])[1]["reason"] == "affected: b/a matches b/**", "b/a")
    expect(gm.select(run, [], ["c/x", "b/x"])[1]["reason"] == "affected: b/x matches b/**", "b/x")


def case_not_affected() -> None:
    got = gm.select(three(), [], ["c/x"])
    want = {"name": "alpha", "command": "run alpha", "timeout": 1800, "run": False, "reason": NOT_AFFECTED}
    expect(got[1] == want, got[1])
    expect(not got[2]["run"], got[2])


def case_config_order() -> None:
    got = gm.select([gate("zeta", ["z/**"]), gate("alpha", ["a/**"]), gate("mid")], [], ["a/x"])
    expect([g["name"] for g in got] == ["zeta", "alpha", "mid"], got)


def case_config_yaml() -> None:
    for g in gm.select(three(), [], ["c/x", ".mintswarm/config.yaml"]):
        expect(g["run"] and g["reason"] == "shared input changed: .mintswarm/config.yaml", g)


def case_case_insensitive() -> None:
    run = [gate("whitespace"), gate("web", ["web/**"])]
    expect(gm.select(run, [], ["Web/app.ts"])[1]["reason"] == "affected: Web/app.ts matches web/**", "by paths")
    for g in gm.select(run, ["web/**"], ["Web/app.ts"]):
        expect(g["reason"] == "shared input changed: Web/app.ts", g)


def case_order_independent() -> None:
    forward = gm.select(three(), [], ["a/one", "a/two", "b/one", "b/one"])
    backward = gm.select(three(), [], ["b/one", "b/one", "a/two", "a/one"])
    expect(forward == backward, (forward, backward))
    expect(forward[1]["reason"] == "affected: a/one matches a/**", forward[1])
    expect(gm.select(three(), ["z/**"], ["z/b", "z/a"])[0]["reason"] == "shared input changed: z/a", "z/a")


def case_no_gate_selected() -> None:
    try:
        gm.select([gate("alpha", ["a/**"]), gate("beta", ["b/**"])], [], ["c/x"])
    except gm.Unusable as exc:
        expect(str(exc) == "no gate selected", str(exc))
        return
    raise Failed("an empty selection was accepted")


def case_globs() -> None:
    table = [
        ("**/Cargo.toml", "Cargo.toml", True),
        ("**/Cargo.toml", "crates/a/Cargo.toml", True),
        ("**/Cargo.toml", "xCargo.toml", False),
        ("*.toml", "deny.toml", True),
        ("*.toml", "crates/deny.toml", False),
        ("docs/?.md", "docs/a.md", True),
        ("docs/?.md", "docs//.md", False),
        ("[ab].md", "[ab].md", True),
        ("[ab].md", "a.md", False),
        ("a.b", "axb", False),
        ("**", "any/where\nat/all", True),
        ("*", ".dockerignore", True),
        ("*", "web/a", False),
        ("web/**", "WEB/A.TS", True),
    ]
    for pattern, path, want in table:
        expect(bool(gm.glob(pattern).fullmatch(path)) == want, f"{pattern} against {path!r}")


def coarse_block() -> tuple:
    proc = subprocess.run(
        ["yq", "-p=yaml", "-o=json", ".pipeline.gates", str(COARSE)],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        check=True,
    )
    return gm.gates_block(json.loads(proc.stdout))


def coarse(changed: list) -> list:
    run, run_all = coarse_block()
    return [g["name"] for g in gm.select(run, run_all, changed) if g["run"]]


def case_coarse_web() -> None:
    running = coarse(["web/apps/ui/src/a.tsx"])
    expect(not set(RUST_GATES) & set(running), f"Rust gates run for a web/ change: {running}")
    expect(set(TYPESCRIPT_GATES) <= set(running), f"TypeScript gates do not run for a web/ change: {running}")


def case_coarse_docs() -> None:
    running = coarse(["docs/guide.md"])
    expect(not set(RUST_GATES + TYPESCRIPT_GATES) & set(running), f"Rust or TypeScript gates run: {running}")
    expect({"glossary-check", "whitespace"} <= set(running), running)


def case_coarse_shared() -> None:
    run, run_all = coarse_block()
    expect(".mintswarm/config.yaml" in run_all, f"run_all is {run_all}")
    for path in run_all:
        expect(coarse([path]) == [g["name"] for g in run], f"{path} does not select every gate")


def run_cli(scratch: Path, gates, changed: bytes, *argv: str) -> tuple:
    gates_file, changed_file = scratch / "gates.json", scratch / "changed"
    gates_file.write_text(gates if isinstance(gates, str) else json.dumps(gates), encoding="utf-8")
    changed_file.write_bytes(changed)
    args = list(argv) or ["--gates", str(gates_file), "--changed", str(changed_file)]
    proc = subprocess.run(
        [sys.executable, "-I", str(SCRIPT), *args], stdin=subprocess.DEVNULL, capture_output=True, text=True
    )
    return proc.returncode, proc.stdout, proc.stderr


def case_cli(scratch: Path) -> None:
    block = {
        "run_all": ["Cargo.lock"],
        "run": [{"name": "w", "command": "true"}, {"name": "a", "command": "x", "paths": ["a/**"], "timeout": 60}],
    }
    code, out, err = run_cli(scratch, block, b"b/x\0a/y\0")
    expect(code == 0 and err == "", (code, err))
    want = {
        "gates": [
            {"name": "w", "command": "true", "timeout": 1800, "run": True, "reason": "no paths declared"},
            {"name": "a", "command": "x", "timeout": 60, "run": True, "reason": "affected: a/y matches a/**"},
        ]
    }
    expect(json.loads(out) == want, out)
    code, out, _ = run_cli(scratch, block, b"")
    expect(code == 0 and [g["run"] for g in json.loads(out)["gates"]] == [True, False], out)


def case_cli_refusals(scratch: Path) -> None:
    good = {"run": [{"name": "w", "command": "true"}]}
    cases = [
        (good, b"", ("--gates",)),
        (good, b"", ("--gates", "x", "--gates", "y")),
        (good, b"", ("--gates", str(scratch / "missing"), "--changed", str(scratch / "changed"))),
        ("{not json", b"", ()),
        ({"run": []}, b"", ()),
        ({"run": [{"name": "", "command": "x"}]}, b"", ()),
        ({"run": [{"name": "w", "command": "x", "paths": []}]}, b"", ()),
        ({"run": [{"name": "w", "command": "x", "timeout": 0}]}, b"", ()),
        ({"run": [{"name": "w", "command": "x"}], "run_all": [""]}, b"", ()),
        ({"run": [{"name": "w", "command": "x", "paths": ["a/**"]}]}, b"b/x", ()),
        (good, b"\xff", ()),
    ]
    for gates, changed, argv in cases:
        code, out, err = run_cli(scratch, gates, changed, *argv)
        expect(code == 2 and out == "", f"{gates!r} {argv}: exit {code}, stdout {out!r}")
        expect(err.startswith("gate-match: ") and err.count("\n") == 1, f"{gates!r} {argv}: stderr {err!r}")


CASES = [
    ("a run_all path runs every gate", case_full_run_by_run_all),
    ("a gate without paths runs", case_no_paths),
    ("an affected gate names its path and glob", case_affected),
    ("the first matching glob in config order is named", case_first_glob),
    ("an unaffected gate does not run", case_not_affected),
    ("gates keep config order", case_config_order),
    (".mintswarm/config.yaml runs every gate", case_config_yaml),
    ("paths match case-insensitively", case_case_insensitive),
    ("reasons do not depend on the changed order", case_order_independent),
    ("a selection with no gate is refused", case_no_gate_selected),
    ("globs follow crates/rules/src/glob.rs", case_globs),
    ("a web/ change selects no Rust gate", case_coarse_web),
    ("a docs/ change selects no Rust or TypeScript gate", case_coarse_docs),
    ("a shared input selects every coarse gate", case_coarse_shared),
]
CLI_CASES = [
    ("the command line prints the selection", case_cli),
    ("unusable input exits 2 with one line", case_cli_refusals),
]


def main() -> int:
    failed = 0
    SCRATCH.mkdir(parents=True, exist_ok=True)
    scratch = Path(tempfile.mkdtemp(dir=SCRATCH))
    try:
        for name, case in CASES + CLI_CASES:
            try:
                case(scratch) if (name, case) in CLI_CASES else case()
                print(f"ok    {name}")
            except (Failed, OSError, ValueError, KeyError, subprocess.CalledProcessError, gm.Unusable) as exc:
                failed += 1
                print(f"FAIL  {name}: {exc}")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    total = len(CASES) + len(CLI_CASES)
    print(f"{total - failed} of {total} cases passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
