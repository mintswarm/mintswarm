#!/usr/bin/env python3
"""Self-test for run-gates.py's gate environment and selection, run by the run-gates-selftest gate.

    run-gates-selftest.py

Builds a Cargo fixture in a fresh directory under the repository's
git-ignored build/run-gates-selftest/: a git repository holding a
dependency-free crate (a lib, a bin and an `extra` feature) with an empty
[workspace] table, its own .cargo/config.toml with target-dir build/target,
so that it never builds into the worktree's own target, and
.mintswarm/job/inputs/gates.json. run-gates.py runs there with
CARGO_TARGET_DIR and CARGO_BUILD_TARGET_DIR removed and CARGO_INCREMENTAL=1
set, which its gates must override. Before any case, `cargo metadata` in the
fixture must name the fixture's own build/target as the target directory;
otherwise no case runs and the self-test fails. The cases:

    1  a round on an empty target leaves debug/incremental absent or empty
    2  in-process, with select patched to leave one of three gates out, the
       report has 2 passed and 1 skipped test, the skipped one with the
       selection's reason, status `skipped` and exit code null, and the
       verdict passes
    3  in-process, with a vcs.json naming a base and no runner-at-base.sh in
       the fixture, `tool gate-launch` fails and every gate runs
    4  in-process, with select patched to leave every gate out, the round
       exits 1 and the verdict fails: no gate ran
    5  in-process, with a vcs.json naming a base and RUNNER_AT_BASE patched to
       a stub that records its arguments and prints a document whose command
       for an `echo {packages} > selected.txt` gate is
       `echo -p fixture > selected.txt`: the stub gets exactly
       `--base B --head HEAD --checkout gate-launch --worktree . --base B --head HEAD`,
       with no `--cache`, selected.txt reads `-p fixture` and the report
       names the expanded command
    6  in-process, with no vcs.json, an `echo {packages} {lib_packages} >
       fallback.txt` gate runs with both placeholders as `--workspace`

Every case but 2 to 5 runs without a vcs.json, so the round runs every gate.

Prints one line per case; exits 0 only when every case holds, 1 otherwise,
and removes the fixture whatever the outcome. Needs git and cargo on PATH.
Standard library only.
"""

import contextlib
import importlib.util
import io
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "run-gates.py"
SOURCE = HERE.parent.parent
FIXTURES = SOURCE / "build" / "run-gates-selftest"
MANIFEST = """[package]
name = "fixture"
version = "0.1.0"
edition = "2021"

[features]
extra = []

[workspace]
"""
LIB = """pub fn value() -> u32 {
    #[cfg(feature = "extra")]
    return 2;
    #[cfg(not(feature = "extra"))]
    return 1;
}

#[cfg(test)]
mod tests {
    #[test]
    fn value_is_positive() {
        assert!(super::value() > 0);
    }
}
"""
MAIN = 'fn main() {\n    println!("{}", fixture::value());\n}\n'
# the environment's ways to move Cargo's target directory, which the fixture's builds must not inherit
TARGET_VARS = {"CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"}


class Failed(Exception):
    """A case's expectation does not hold."""


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise Failed(message)


def child_env() -> dict:
    env = {k: v for k, v in os.environ.items() if k not in TARGET_VARS}
    env["CARGO_INCREMENTAL"] = "1"
    return env


class Fixture:
    def __init__(self, root: Path):
        self.root = root
        self.profile = root / "build" / "target" / "debug"
        (root / "src").mkdir(parents=True)
        (root / ".cargo").mkdir()
        (root / "Cargo.toml").write_text(MANIFEST, encoding="utf-8")
        (root / "src" / "lib.rs").write_text(LIB, encoding="utf-8")
        (root / "src" / "main.rs").write_text(MAIN, encoding="utf-8")
        (root / ".cargo" / "config.toml").write_text('[build]\ntarget-dir = "build/target"\n', encoding="utf-8")
        (root / ".gitignore").write_text("/build/\n/.mintswarm/job/\n", encoding="utf-8")
        subprocess.run(["git", "init", "-q", str(root)], check=True, stdin=subprocess.DEVNULL)

    def gates(self, commands: list) -> None:
        gates = [{"name": f"gate-{i}", "command": c, "timeout": 600} for i, c in enumerate(commands)]
        path = self.root / ".mintswarm" / "job" / "inputs" / "gates.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"gates": gates}) + "\n", encoding="utf-8")

    def round(self, commands: list) -> tuple:
        """Run run-gates.py on commands; return (exit code, stdout, report)."""
        self.gates(commands)
        proc = subprocess.run(
            [sys.executable, str(SCRIPT)],
            cwd=self.root,
            env=child_env(),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        report = self.root / ".mintswarm" / "job" / "outputs" / "gates.ctrf.json"
        return proc.returncode, proc.stdout, json.loads(report.read_text(encoding="utf-8"))

    def cargo(self, *args: str) -> None:
        subprocess.run(["cargo", *args, "-q"], cwd=self.root, env=child_env(), check=True, stdin=subprocess.DEVNULL)

    def target(self) -> Path:
        """The target directory Cargo resolves for the fixture, by `cargo metadata` there."""
        proc = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--offline", "--format-version", "1"],
            cwd=self.root,
            env=child_env(),
            check=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            text=True,
        )
        return Path(json.loads(proc.stdout)["target_directory"]).resolve()

    def names(self, folder: str) -> set:
        path = self.profile / folder
        return set(os.listdir(path)) if path.is_dir() else set()

    def tree(self) -> set:
        return {str(p.relative_to(self.profile)) for p in self.profile.rglob("*")}


def load_module():
    sys.dont_write_bytecode = True  # leave no __pycache__ next to run-gates.py
    spec = importlib.util.spec_from_file_location("run_gates", SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def run_in_process(fixture: Fixture, commands: list, entry: str = "run", **patches) -> tuple:
    """Run run-gates.py's round, or another entry such as `verdict`, in this process with module
    attributes patched; return (code, stdout). The entry `verdict` writes no gates.json."""
    module = load_module()
    for name, value in patches.items():
        setattr(module, name, value)
    if entry == "run":
        fixture.gates(commands)
    saved_cwd, saved_env, env = os.getcwd(), dict(os.environ), child_env()
    out = io.StringIO()
    try:
        os.chdir(fixture.root)
        os.environ.clear()
        os.environ.update(env)
        with contextlib.redirect_stdout(out):
            code = getattr(module, entry)()
    finally:
        os.chdir(saved_cwd)
        os.environ.clear()
        os.environ.update(saved_env)
    return code, out.getvalue()


def report_of(fixture: Fixture) -> dict:
    return json.loads((fixture.root / ".mintswarm" / "job" / "outputs" / "gates.ctrf.json").read_text(encoding="utf-8"))


def case_empty_target(fixture: Fixture) -> None:
    code, output, _ = fixture.round(["cargo build"])
    expect(code == 0, f"the round exited {code}:\n{output}")
    expect(fixture.profile.is_dir(), "the round built nothing")
    incremental = fixture.profile / "incremental"
    expect(not incremental.exists() or not any(incremental.iterdir()), "debug/incremental was written")


def case_selected(fixture: Fixture) -> None:
    reason = "not affected: no changed path or crate selects it"
    chosen = {
        "gate-0": (True, "no paths declared", "true"),
        "gate-1": (False, reason, None),
        "gate-2": (True, "affected: a matches **", "true"),
    }
    code, output = run_in_process(fixture, ["true", "false", "true"], select=lambda: (chosen, None))
    expect(code == 0, f"the round exited {code}:\n{output}")
    expect("gate selection: 2 of 3 gates selected" in output, output)
    expect(re.search(r"^skip\s+gate-1 ", output, re.MULTILINE), output)
    report = report_of(fixture)
    summary = report["results"]["summary"]
    expect((summary["tests"], summary["passed"], summary["failed"], summary["skipped"]) == (3, 2, 0, 1), summary)
    skipped = report["results"]["tests"][1]
    expect(skipped["name"] == "gate-1" and skipped["status"] == "skipped", skipped)
    expect(skipped["message"] == reason and skipped["duration"] == 0 and "stdout" not in skipped, skipped)
    gate = skipped["extra"]["mintswarm.gate"]
    expect(gate["exitCode"] is None and gate["timedOut"] is False and gate["command"] == "false", gate)
    code, output = run_in_process(fixture, [], entry="verdict")
    expect(code == 0 and output.strip() == "gates passed", f"the verdict exited {code}: {output}")


def case_selection_fails(fixture: Fixture) -> None:
    vcs = fixture.root / ".mintswarm" / "job" / "inputs" / "vcs.json"
    vcs.write_text(json.dumps({"base": "0" * 40}) + "\n", encoding="utf-8")
    try:
        code, output = run_in_process(fixture, ["true", "true"])
    finally:
        vcs.unlink()
    expect(code == 0, f"the round exited {code}:\n{output}")
    expect("gate selection: every gate runs (tool gate-launch exited" in output, output)
    summary = report_of(fixture)["results"]["summary"]
    expect((summary["passed"], summary["skipped"]) == (2, 0), summary)


def case_nothing_selected(fixture: Fixture) -> None:
    reason = "not affected: no changed path or crate selects it"
    code, output = run_in_process(
        fixture, ["true", "true"], select=lambda: ({f"gate-{i}": (False, reason, None) for i in range(2)}, None)
    )
    expect(code == 1, f"the round exited {code}, expected 1:\n{output}")
    code, output = run_in_process(fixture, [], entry="verdict")
    expect(code == 1 and "no gate ran" in output, f"the verdict exited {code}: {output}")


def case_selected_command(fixture: Fixture) -> None:
    base = "1" * 40
    vcs = fixture.root / ".mintswarm" / "job" / "inputs" / "vcs.json"
    recorded = fixture.root.parent / "runner-at-base-args"
    stub = fixture.root.parent / "runner-at-base-stub.sh"
    document = {
        "gates": [
            {
                "name": "gate-0",
                "command": "echo -p fixture > selected.txt",
                "timeout": 600,
                "run": True,
                "reason": "affected crates: fixture",
                "units": [],
            }
        ],
        "selection": {},
    }
    stub.write_text(
        f"printf '%s\\n' \"$@\" > {shlex.quote(str(recorded))}\n"
        f"printf '%s\\n' {shlex.quote(json.dumps(document))}\n",
        encoding="utf-8",
    )
    selected = fixture.root / "selected.txt"
    vcs.write_text(json.dumps({"base": base}) + "\n", encoding="utf-8")
    try:
        code, output = run_in_process(fixture, ["echo {packages} > selected.txt"], RUNNER_AT_BASE=stub)
        expect(code == 0, f"the round exited {code}:\n{output}")
        commits = ["--base", base, "--head", "HEAD"]
        args = recorded.read_text(encoding="utf-8").splitlines()
        expect(args == [*commits, "--checkout", "gate-launch", "--worktree", ".", *commits], args)
        expect(selected.read_text(encoding="utf-8") == "-p fixture\n", selected.read_text(encoding="utf-8"))
        gate = report_of(fixture)["results"]["tests"][0]["extra"]["mintswarm.gate"]
        expect(gate["command"] == "echo -p fixture > selected.txt", gate)
    finally:
        vcs.unlink()
        selected.unlink(missing_ok=True)
        recorded.unlink(missing_ok=True)
        stub.unlink()


def case_every_gate_placeholders(fixture: Fixture) -> None:
    written = fixture.root / "fallback.txt"
    try:
        code, output = run_in_process(fixture, ["echo {packages} {lib_packages} > fallback.txt"])
        expect(code == 0, f"the round exited {code}:\n{output}")
        expect("gate selection: every gate runs (no " in output, output)
        text = written.read_text(encoding="utf-8")
        expect(text == "--workspace --workspace\n", text)
    finally:
        written.unlink(missing_ok=True)


CASES = [
    ("a round on an empty target writes no incremental cache", case_empty_target),
    ("unselected gates are reported as skipped and the verdict passes", case_selected),
    ("a failing selection runs every gate", case_selection_fails),
    ("a round that skips every gate fails", case_nothing_selected),
    ("a selected gate runs the selection's expanded command", case_selected_command),
    ("a round of every gate runs placeholders as --workspace", case_every_gate_placeholders),
]


def main() -> int:
    FIXTURES.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=FIXTURES))
    failed = 0
    try:
        fixture = Fixture(root / "repo")
        target = fixture.target()
        if target != (fixture.root / "build" / "target").resolve():
            print(f"FAIL  the fixture's target directory is {target}, outside the fixture: no case runs")
            return 1
        for name, case in CASES:
            try:
                case(fixture)
                print(f"ok    {name}")
            except (Failed, OSError, subprocess.CalledProcessError, ValueError, KeyError) as exc:
                failed += 1
                print(f"FAIL  {name}: {exc}")
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print(f"{len(CASES) - failed} of {len(CASES)} cases passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
