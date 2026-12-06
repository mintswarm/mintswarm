#!/usr/bin/env python3
"""Self-test for run-gates.py's build prune and gate environment, run by the run-gates-selftest gate.

    run-gates-selftest.py

Builds a Cargo fixture in a fresh directory under the repository's
git-ignored build/run-gates-selftest/: a git repository holding a
dependency-free crate (a lib, a bin and an `extra` feature) with an empty
[workspace] table, its own .cargo/config.toml with target-dir build/target,
so that it never builds into or prunes the worktree's own target, and
.mintswarm/job/inputs/gates.json. run-gates.py runs there with
CARGO_TARGET_DIR and CARGO_BUILD_TARGET_DIR removed and CARGO_INCREMENTAL=1
set, which its gates must override. Before any case, `cargo metadata` in the
fixture must name the fixture's own build/target as the target directory;
otherwise no case runs and the self-test fails. The cases:

    1  a round on an empty target leaves debug/incremental absent or empty
    2  after a seed build with --features extra and incremental compilation,
       a round of cargo build, cargo test --no-run and false exits 1, removes
       the seed's units, their deps entries and incremental, and leaves only
       units last used at or after the round's start, deps entries of those
       units, uplifts of those deps entries (hard links, or copies made
       during the round) and other entries last used at or after it (a
       regular file by its access or modification time, anything else also
       by its change time); a regular file planted at the profile root with old access
       and modification times is removed, and so are a profile-root hard link
       to one of the seed's deps files and that deps file, and so are an
       old deps file and an old build directory planted with a hash no unit has,
       and an old deps/*.rcgu.o planted with a used unit's hash and no binary
       named after its stem, whose .rlib stays; of a binary planted with a
       used unit's hash, its dep-info, its own object written after that and
       before it, and itself, all old, stay, and its object older than its
       dep-info, from an earlier link, is removed
    3  two more such rounds compile nothing, keep the names in the profile
       directory, its fingerprint and its deps, and report removed 0 units
    4  in-process, with atime_works patched to False, a round removes nothing
       and prints `build prune: skipped`
    5  in-process, with debug/.cargo-lock held, LOCK_WAIT_S at 0.5 and
       atime_works patched to True, the profile is skipped with a note and
       nothing is removed
    6  a round outside any Cargo workspace, in a system temporary directory,
       prints `build prune: skipped (no Cargo workspace`
    7  in-process, with select patched to leave one of three gates out, the
       report has 2 passed and 1 skipped test, the skipped one with the
       selection's reason, status `skipped` and exit code null, and the
       verdict passes
    8  in-process, with a vcs.json naming a base and no runner-at-base.sh in
       the fixture, `tool gate-launch` fails and every gate runs
    9  in-process, with select patched to leave every gate out, the round
       exits 1 and the verdict fails: no gate ran
   10  in-process, with a vcs.json naming a base and RUNNER_AT_BASE patched to
       a stub that records its arguments and prints a document whose command
       for an `echo {packages} > selected.txt` gate is
       `echo -p fixture > selected.txt`: the stub gets exactly
       `--base B --head HEAD --checkout gate-launch --worktree . --base B --head HEAD`,
       with no `--cache`, selected.txt reads `-p fixture` and the report
       names the expanded command
   11  in-process, with no vcs.json, an `echo {packages} {lib_packages} >
       fallback.txt` gate runs with both placeholders as `--workspace`

Every case but 7 to 10 runs without a vcs.json, so the round runs every gate.

When the fixture's filesystem records no access times (a `noatime` mount),
cases 2 and 3 run in skip mode instead: each round must print
`build prune: skipped (no access times` and remove nothing, and the
self-test prints a line saying so.

Prints one line per case; exits 0 only when every case holds, 1 otherwise,
and removes the fixture whatever the outcome. Needs git and cargo on PATH.
Standard library only.
"""

import contextlib
import fcntl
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
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "run-gates.py"
SOURCE = HERE.parent.parent
FIXTURES = SOURCE / "build" / "run-gates-selftest"
NS = 1_000_000_000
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
ROUND = ["cargo build", "cargo test --no-run", "false"]
COMPILING = re.compile(r"^\s*Compiling ", re.MULTILINE)
# the environment's ways to move Cargo's target directory, which the fixture's builds must not inherit
TARGET_VARS = {"CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"}
ORPHAN = "0123456789abcdef"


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
        self.atime = True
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


def prune_line(output: str) -> str:
    lines = [line for line in output.splitlines() if line.startswith("build prune: ")]
    expect(len(lines) == 1, f"expected one build prune line, got {lines!r}")
    return lines[0]


def newest(path: Path, with_change: bool = False) -> int:
    st = path.lstat()
    times = [st.st_atime_ns, st.st_mtime_ns] + ([st.st_ctime_ns] if with_change else [])
    if path.is_dir() and not path.is_symlink():
        times += [max(e.lstat().st_atime_ns, e.lstat().st_mtime_ns) for e in path.iterdir()]
    return max(times)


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
    expect(prune_line(output).startswith("build prune: skipped (no target directory"), output)


def expect_skipped(fixture: Fixture, output: str, before: set) -> None:
    """In skip mode: the round printed the no-access-times skip and removed nothing."""
    expect(prune_line(output).startswith("build prune: skipped (no access times"), output)
    expect(before <= fixture.tree(), "the round removed entries")


def case_prune(fixture: Fixture) -> None:
    earlier = fixture.names(".fingerprint")
    fixture.cargo("build", "--features", "extra")
    seeded = fixture.names(".fingerprint") - earlier
    seeded_hashes = {name.rsplit("-", 1)[1] for name in seeded}
    expect(any((fixture.profile / "incremental").iterdir()), "the seed wrote no incremental cache")
    stale = fixture.profile / "stale.d"
    stale.write_text("stale: \n")
    old = time.time_ns() - 3600 * NS
    os.utime(stale, ns=(old, old))
    seeded_files = sorted(
        p
        for p in (fixture.profile / "deps").iterdir()
        if p.is_file() and not p.is_symlink() and any(f"-{h}" in p.name for h in seeded_hashes)
    )
    expect(seeded_files, "the seed wrote no deps files")
    linked = seeded_files[0]
    # an uplift hard-linking a deps file the round prunes: the prune of that file sets their shared ctime
    uplift = fixture.profile / "seeduplift"
    os.link(linked, uplift)
    # orphans: hash-named entries whose hash no unit has, older than the start
    orphans = [fixture.profile / "deps" / f"liborphan-{ORPHAN}.rlib", fixture.profile / "build" / f"orphan-{ORPHAN}"]
    orphans[0].write_bytes(b"orphan")
    (orphans[1] / "out").mkdir(parents=True)
    # a leftover incremental object file next to a unit the round uses
    used_hash = next(
        (
            n.rsplit("-", 1)[1]
            for n in earlier
            if (fixture.profile / "deps" / f"libfixture-{n.rsplit('-', 1)[1]}.rlib").exists()
        ),
        None,
    )
    expect(used_hash is not None, "case 1 left no libfixture rlib")
    used_rlib = fixture.profile / "deps" / f"libfixture-{used_hash}.rlib"
    leftover = fixture.profile / "deps" / f"fixture-{used_hash}.0abc123.rcgu.o"
    leftover.write_bytes(b"object")
    for path in (orphans[1] / "out", *orphans, leftover):
        os.utime(path, ns=(old, old))
    # a binary linked before the round, as on macOS, whose debug map points at its own objects: its
    # dep-info, then its object, then the binary; and an object of that binary older than its dep-info
    binary = fixture.profile / "deps" / f"fixturebin-{used_hash}"
    own = fixture.profile / "deps" / f"{binary.name}.fixturebin.0abc123-cgu.0.rcgu.o"
    earlier_link = fixture.profile / "deps" / f"{binary.name}.fixturebin.0def456-cgu.0.rcgu.o"
    linked_files = (earlier_link, binary.with_name(f"{binary.name}.d"), own, binary)
    for offset, path in enumerate(linked_files):
        path.write_bytes(b"linked")
        os.utime(path, ns=(old + offset * NS, old + offset * NS))
    time.sleep(1.1)
    before = fixture.tree()
    code, output, report = fixture.round(ROUND)
    expect(code == 1, f"the round exited {code}, expected 1:\n{output}")
    if not fixture.atime:
        expect_skipped(fixture, output, before)
        stale.unlink()
        uplift.unlink()
        orphans[0].unlink()
        shutil.rmtree(orphans[1])
        leftover.unlink()
        for path in linked_files:
            path.unlink()
        return
    expect(not stale.exists(), "the stale profile-root file stale.d survived the round")
    expect(not linked.exists(), f"the seeded deps file {linked.name} survived the round")
    expect(not uplift.exists(), f"the uplift seeduplift of {linked.name} survived the round")
    for path in orphans:
        expect(not path.exists(), f"the orphan {path.parent.name}/{path.name} survived the round")
    expect(not leftover.exists(), f"the old object file deps/{leftover.name} survived the round")
    expect(used_rlib.exists(), f"the used unit's deps/{used_rlib.name} was removed")
    for path in linked_files[1:]:
        expect(path.exists(), f"the kept binary's deps/{path.name} was removed")
    expect(not earlier_link.exists(), f"the object deps/{earlier_link.name} from an earlier link survived")
    line = prune_line(output)
    expect(re.match(r"build prune: removed [1-9]\d* units", line), line)
    survived = seeded & fixture.names(".fingerprint")
    expect(not survived, f"seeded units {sorted(survived)} survived the round: {line}")
    left = [n for n in fixture.names("deps") if any(f"-{h}" in n for h in seeded_hashes)]
    expect(not left, f"seeded deps entries survived: {left}")
    incremental = fixture.profile / "incremental"
    expect(not incremental.exists() or not any(incremental.iterdir()), "debug/incremental survived")
    floor = report["results"]["summary"]["start"] * 1_000_000 // NS * NS
    units = fixture.names(".fingerprint")
    for name in units:
        expect(newest(fixture.profile / ".fingerprint" / name) >= floor, f"unit {name} is older than the start")
    hashes = {name.rsplit("-", 1)[1] for name in units}
    for name in fixture.names("deps"):
        expect(set(re.findall(r"-([0-9a-f]+)(?=\.|$)", name)) & hashes, f"deps/{name} belongs to no used unit")
    kept = [p.stat() for p in (fixture.profile / "deps").iterdir() if p.is_file()]
    for path in fixture.profile.iterdir():
        if path.name in {".cargo-lock", ".fingerprint", "build", "deps", "examples", "incremental"}:
            continue
        st = path.lstat()
        regular = path.is_file() and not path.is_symlink()
        # an uplift is a hard link to a kept deps file, or a copy of one (keeping its modification
        # time) made during the round
        uplift = regular and any(
            (st.st_dev, st.st_ino) == (k.st_dev, k.st_ino)
            or (st.st_ctime_ns >= floor and (st.st_size, st.st_mtime_ns) == (k.st_size, k.st_mtime_ns))
            for k in kept
        )
        expect(uplift or newest(path, with_change=not regular) >= floor, f"{path.name} is older than the start")


def case_second_round(fixture: Fixture) -> None:
    before = (fixture.names(""), fixture.names(".fingerprint"), fixture.names("deps"))
    for attempt in (1, 2):
        tree = fixture.tree()
        code, output, report = fixture.round(ROUND)
        expect(code == 1, f"round {attempt} exited {code}, expected 1:\n{output}")
        for test in report["results"]["tests"]:
            stdout = "\n".join(test.get("stdout", []))
            expect(not COMPILING.search(stdout), f"round {attempt}, {test['name']} compiled:\n{stdout}")
        after = (fixture.names(""), fixture.names(".fingerprint"), fixture.names("deps"))
        expect(after == before, f"round {attempt} changed the profile directory: {before!r} -> {after!r}")
        if not fixture.atime:
            expect_skipped(fixture, output, tree)
            continue
        expect(prune_line(output).startswith("build prune: removed 0 units"), output)


def case_no_atime(fixture: Fixture) -> None:
    fixture.cargo("build", "--features", "extra")
    time.sleep(1.1)
    before = fixture.tree()
    code, output = run_in_process(fixture, ["true"], atime_works=lambda target: False)
    expect(code == 0, f"the round exited {code}:\n{output}")
    expect(prune_line(output).startswith("build prune: skipped (no access times"), output)
    expect(before <= fixture.tree(), "the round removed entries")


def case_lock_held(fixture: Fixture) -> None:
    before = fixture.tree()
    fd = os.open(fixture.profile / ".cargo-lock", os.O_RDWR | os.O_CREAT, 0o644)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        # atime_works patched to True, so that the lock is reached on a noatime filesystem too
        code, output = run_in_process(fixture, ["true"], LOCK_WAIT_S=0.5, atime_works=lambda target: True)
    finally:
        os.close(fd)
    expect(code == 0, f"the round exited {code}:\n{output}")
    line = prune_line(output)
    expect(line.startswith("build prune: removed 0 units") and "debug skipped: .cargo-lock held" in line, line)
    expect(before <= fixture.tree(), "the round removed entries")


def case_no_workspace(_: Fixture) -> None:
    outside = Path(tempfile.mkdtemp(prefix="run-gates-selftest-"))
    try:
        jobs = outside / ".mintswarm" / "job" / "inputs"
        jobs.mkdir(parents=True)
        (jobs / "gates.json").write_text(json.dumps({"gates": [{"name": "noop", "command": "true"}]}))
        proc = subprocess.run(
            [sys.executable, str(SCRIPT)],
            cwd=outside,
            env=child_env(),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        expect(proc.returncode == 0, f"the round exited {proc.returncode}:\n{proc.stdout}")
        expect(prune_line(proc.stdout).startswith("build prune: skipped (no Cargo workspace"), proc.stdout)
    finally:
        shutil.rmtree(outside, ignore_errors=True)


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
    ("a round prunes the units it did not use", case_prune),
    ("later rounds at the same head rebuild and remove nothing", case_second_round),
    ("without access times the prune is skipped", case_no_atime),
    ("a held .cargo-lock skips the profile", case_lock_held),
    ("outside a Cargo workspace the prune is skipped", case_no_workspace),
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
        fixture.atime = load_module().atime_works(fixture.root)
        if not fixture.atime:
            print("note  no access times on the fixture's filesystem: cases 2 and 3 run in skip mode")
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
