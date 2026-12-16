#!/usr/bin/env python3
"""Parity self-test for gate-match.py, run by the gate-match-selftest gate.

    gate-match-selftest.py --runner RUNNER --cases CASES

RUNNER is a built `mintswarm-runner`; CASES the curated parity cases,
.mintswarm/dogfood/gate-match/fixtures/cases.json. Any other argument is a usage error.

The parity cases hold gate-match.py to the Rust rule. CASES is an object with `configs`, named
`pipeline.gates` blocks, and `cases`, each with a `name`, the `config` it uses, optional `base`
files ({path: content}), the `head` change (`write` {path: content}, `delete` [path], `rename`
[[old, new]] and `touch_config`, which rewrites .mintswarm/config.yaml), an optional `all` and an
`expect` ({"exit": 0, "run": [names]} or {"exit": 2}). For each case the self-test builds a scratch
git repository under build/gate-match-selftest/ of this repository, commits a config carrying the
block and the base files at the base and the change at the head, and runs `RUNNER tool gate-select`
and gate-match.py on it with the same base, head and `--all`. gate-match.py gets the block through
`yq -o=json -I=0 '.pipeline.gates // {}'`, as CI gives it. The two must exit with the same code,
print `gates` arrays of one length whose entries agree on `name`, `command`, `timeout`, `run` and
`reason` on success, and nothing on stdout on failure, and give what `expect` says. Each scratch
repository also commits a setup file at .mintswarm/dogfood/project-setup.yaml at the base, with one
repository, one tracker and both locations at .mintswarm, so `RUNNER tool gate-select` finds a
project record; no case's change touches it. gate-select's `units` have no counterpart in
gate-match.py, which knows no crates.

The other cases run gate-match.py's rule in process: shared inputs by run_all and by
.mintswarm/config.yaml, no paths, the affected path and glob, not affected, config order, `--all`,
case-insensitive matching, order-independent reasons and the empty selection; a glob table pins
glob.rs's semantics and its simple lowercase. The command-line cases check gate-match.py's
refusals.

Prints one line per case; exits 0 only when every case passes, 1 otherwise, and 2 on a usage
error. The scratch directory is removed afterwards. Needs python3, git and yq on PATH.
"""

import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "gate-match.py"
SOURCE = HERE.parent.parent
SCRATCH = SOURCE / "build" / "gate-match-selftest"
CONFIG = ".mintswarm/config.yaml"
SETUP = ".mintswarm/dogfood/project-setup.yaml"
SETUP_TEXT = """project: scratch
repositories:
  - { repo_key: scratch--scratch, repo: scratch/scratch, work_branch: main }
trackers:
  - { tracker_key: scratch--scratch, repo: scratch/scratch }
locations:
  definitions: { repo: scratch/scratch, ref: main, path: .mintswarm }
  settings: { repo: scratch/scratch, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: scratch/scratch, branch: mintswarm-memories }
decision_tracker: scratch--scratch
"""
USAGE = "usage: gate-match-selftest.py --runner RUNNER --cases CASES"
NOT_AFFECTED = "not affected: no changed path or crate selects it"
# The fields of each gates entry the parity cases compare.
PARITY_FIELDS = ("name", "command", "timeout", "run", "reason")
# The rest of a config that loads, around the gates block.
SKELETON = {
    "components": {},
    "pipeline": {
        "plan": {"approval": {"mode": "human", "limits": {"files": 10, "lines": 500, "new_files": 3}}},
        "plan-review": {"max_rounds": 3},
        "design-review": {"max_rounds": 3},
        "decomposition-review": {"max_rounds": 3},
        "review": {"max_rounds": 5},
        "landing": {"mode": "human", "footprint": {"lines_factor": 1.5}},
    },
}

sys.dont_write_bytecode = True  # leave no __pycache__ next to gate-match.py
_spec = importlib.util.spec_from_file_location("gate_match", SCRIPT)
gm = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(gm)


class Failed(Exception):
    """A case's expectation does not hold."""


def expect(condition: bool, message) -> None:
    if not condition:
        raise Failed(message)


# --- scratch repositories ---------------------------------------------------------------------


def git_env() -> dict:
    """The environment for git and both tools: no inherited git state, no user or system config."""
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env.update(
        {
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "selftest",
            "GIT_AUTHOR_EMAIL": "selftest@example.invalid",
            "GIT_COMMITTER_NAME": "selftest",
            "GIT_COMMITTER_EMAIL": "selftest@example.invalid",
        }
    )
    return env


def git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args], cwd=repo, env=git_env(), stdin=subprocess.DEVNULL, capture_output=True, text=True
    )
    if proc.returncode != 0:
        raise Failed(f"git {' '.join(args)}: {proc.stderr.strip()}")
    return proc.stdout.strip()


def config_text(block: dict, extra: str = "") -> str:
    """A config carrying `block` as pipeline.gates, as JSON, which YAML reads too."""
    config = json.loads(json.dumps(SKELETON))
    config["pipeline"]["gates"] = block
    return json.dumps(config, indent=2, ensure_ascii=False) + "\n" + extra


def write(repo: Path, path: str, content: str) -> None:
    target = repo / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(content, encoding="utf-8")


def commit_all(repo: Path, message: str) -> str:
    git(repo, "add", "--all")
    git(repo, "commit", "--quiet", "--allow-empty", "-m", message)
    return git(repo, "rev-parse", "HEAD")


def scratch_repo(scratch: Path, name: str, block: dict, case: dict) -> tuple:
    """A repository with the case's base and head committed; (repo, base, head)."""
    repo = Path(tempfile.mkdtemp(dir=scratch, prefix=f"{name}-"))
    git(repo, "init", "--quiet")
    write(repo, CONFIG, config_text(block))
    write(repo, SETUP, SETUP_TEXT)
    write(repo, "README", "scratch\n")
    for path, content in case.get("base", {}).items():
        write(repo, path, content)
    base = commit_all(repo, "base")
    head = case["head"]
    for path, content in head.get("write", {}).items():
        write(repo, path, content)
    for path in head.get("delete", []):
        git(repo, "rm", "--quiet", "--", path)
    for old, new in head.get("rename", []):
        (repo / new).parent.mkdir(parents=True, exist_ok=True)
        git(repo, "mv", "--", old, new)
    if head.get("touch_config"):
        write(repo, CONFIG, config_text(block, "\n"))
    return repo, base, commit_all(repo, "head")


def run(argv: list, cwd: Path) -> tuple:
    proc = subprocess.run(argv, cwd=cwd, env=git_env(), stdin=subprocess.DEVNULL, capture_output=True, text=True)
    return proc.returncode, proc.stdout, proc.stderr


def gates_json(repo: Path, into: Path) -> Path:
    """The repository's pipeline.gates block as CI extracts it."""
    code, out, err = run(["yq", "-o=json", "-I=0", ".pipeline.gates // {}", CONFIG], repo)
    expect(code == 0, f"yq: {err.strip()}")
    into.write_text(out, encoding="utf-8")
    return into


def parity_case(runner: Path, configs: dict, case: dict, scratch: Path, index: int) -> None:
    block = configs[case["config"]]
    repo, base, head = scratch_repo(scratch, f"case{index}", block, case)
    extra = ["--all"] if case.get("all") else []
    flags = ["--base", base, "--head", head, *extra]
    rust = run([str(runner), "tool", "gate-select", "--worktree", ".", *flags], repo)
    gates = gates_json(repo, scratch / f"case{index}-gates.json")
    python = run([sys.executable, "-I", str(SCRIPT), "--gates", str(gates), *flags], repo)
    expect(
        rust[0] == python[0], f"exit {rust[0]} from gate-select, {python[0]} from gate-match.py: {rust[2]}{python[2]}"
    )
    if rust[0] == 0:
        rust_gates, python_gates = json.loads(rust[1])["gates"], json.loads(python[1])["gates"]
        expect(len(rust_gates) == len(python_gates), f"gate-select gives {rust_gates}, gate-match.py {python_gates}")
        for rust_gate, python_gate in zip(rust_gates, python_gates):
            rust_fields = {key: rust_gate.get(key) for key in PARITY_FIELDS}
            python_fields = {key: python_gate.get(key) for key in PARITY_FIELDS}
            expect(rust_fields == python_fields, f"gate-select gives {rust_fields}, gate-match.py {python_fields}")
    else:
        expect(rust[1] == "" and python[1] == "", f"stdout on failure: {rust[1]!r} {python[1]!r}")
    want = case["expect"]
    expect(python[0] == want["exit"], f"exit {python[0]}, expected {want['exit']}: {python[2]}")
    if want["exit"] == 0:
        running = [g["name"] for g in json.loads(python[1])["gates"] if g["run"]]
        expect(running == want["run"], f"runs {running}, expected {want['run']}")


# --- the rule in process ------------------------------------------------------------------------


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


def case_full_run_requested() -> None:
    got = gm.select(three(), ["Cargo.lock"], ["Cargo.lock"], full=True)
    expect(all(g["run"] and g["reason"] == "full run requested" for g in got), got)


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
    run_ = [gate("whitespace"), gate("both", ["b/**", "**/x"])]
    expect(gm.select(run_, [], ["c/x", "b/x", "b/a"])[1]["reason"] == "affected: b/a matches b/**", "b/a")
    expect(gm.select(run_, [], ["c/x", "b/x"])[1]["reason"] == "affected: b/x matches b/**", "b/x")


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
    run_ = [gate("whitespace"), gate("web", ["web/**"])]
    expect(gm.select(run_, [], ["Web/app.ts"])[1]["reason"] == "affected: Web/app.ts matches web/**", "by paths")
    for g in gm.select(run_, ["web/**"], ["Web/app.ts"]):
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
        ("ä/**", "Ä/x", True),
        ("Ä/**", "ä/x", True),
        ("s/**", "ſ/x", False),
        ("ſ/**", "S/x", False),
        ("I/**", "ı/x", False),
        ("i/**", "İ/x", True),
        ("İ/**", "I/x", True),
        ("µ", "μ", False),
        ("σ", "ς", False),
        ("σ", "Σ", True),
    ]
    for pattern, path, want in table:
        expect(gm.matches(gm.glob(pattern), path) == want, f"{pattern!r} against {path!r}")


# --- the command line ---------------------------------------------------------------------------


def case_cli_refusals(scratch: Path) -> None:
    good = {"run": [{"name": "w", "command": "true"}]}
    repo, base, head = scratch_repo(scratch, "refusals", good, {"head": {"write": {"x": "x\n"}}})
    gates_file = scratch / "refusal-gates.json"
    revisions = ["--base", base, "--head", head]
    cases = [
        (good, ["--gates"]),
        (good, ["--gates", "x", "--gates", "y", *revisions]),
        (good, ["--gates", str(gates_file), *revisions, "--all", "--all"]),
        (good, ["--gates", str(gates_file), "--base", base]),
        (good, ["--gates", str(scratch / "missing"), *revisions]),
        (good, ["--gates", str(gates_file), "--base", "no-such-commit", "--head", head]),
        (good, ["--gates", str(gates_file), "--base", base, "--head", "0" * 40]),
        ("{not json", ["--gates", str(gates_file), *revisions]),
        ({"run": []}, ["--gates", str(gates_file), *revisions]),
        ({"run": [{"name": "", "command": "x"}]}, ["--gates", str(gates_file), *revisions]),
        ({"run": [{"name": "w", "command": "x", "paths": []}]}, ["--gates", str(gates_file), *revisions]),
        ({"run": [{"name": "w", "command": "x", "timeout": 0}]}, ["--gates", str(gates_file), *revisions]),
        ({"run": [{"name": "w", "command": "x"}], "run_all": [""]}, ["--gates", str(gates_file), *revisions]),
    ]
    for gates, argv in cases:
        gates_file.write_text(gates if isinstance(gates, str) else json.dumps(gates), encoding="utf-8")
        code, out, err = run([sys.executable, "-I", str(SCRIPT), *argv], repo)
        expect(code == 2 and out == "", f"{gates!r} {argv}: exit {code}, stdout {out!r}")
        expect(err.startswith("gate-match: ") and err.count("\n") == 1, f"{gates!r} {argv}: stderr {err!r}")
    gates_file.write_text(json.dumps(good), encoding="utf-8")
    code, out, err = run([sys.executable, "-I", str(SCRIPT), "--gates", str(gates_file), *revisions], repo)
    want = {"gates": [{"name": "w", "command": "true", "timeout": 1800, "run": True, "reason": "no paths declared"}]}
    expect(code == 0 and json.loads(out) == want, f"exit {code}: {out!r} {err!r}")


CASES = [
    ("a run_all path runs every gate", case_full_run_by_run_all),
    ("a full run runs every gate", case_full_run_requested),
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
]


def arguments(argv: list) -> dict:
    flags = ("--runner", "--cases")
    args = {}
    i = 0
    while i < len(argv):
        if argv[i] not in flags or argv[i] in args or i + 1 >= len(argv):
            raise ValueError(USAGE)
        args[argv[i]] = Path(argv[i + 1]).resolve()
        i += 2
    if set(args) != set(flags):
        raise ValueError(USAGE)
    return args


def main(argv: list) -> int:
    try:
        args = arguments(argv)
        cases = json.loads(args["--cases"].read_text(encoding="utf-8"))
    except (ValueError, OSError) as exc:
        print(f"gate-match-selftest: {exc}", file=sys.stderr)
        return 2
    results = []

    def attempt(name: str, call) -> None:
        try:
            call()
            print(f"ok    {name}")
            results.append(True)
        except (Failed, OSError, ValueError, KeyError, TypeError, gm.Unusable) as exc:
            print(f"FAIL  {name}: {exc}")
            results.append(False)

    SCRATCH.mkdir(parents=True, exist_ok=True)
    scratch = Path(tempfile.mkdtemp(dir=SCRATCH))
    try:
        for index, case in enumerate(cases["cases"]):
            attempt(
                f"parity: {case['name']}",
                lambda case=case, index=index: parity_case(args["--runner"], cases["configs"], case, scratch, index),
            )
        for name, case in CASES:
            attempt(name, case)
        attempt("unusable input exits 2 with one line", lambda: case_cli_refusals(scratch))
    finally:
        shutil.rmtree(scratch, ignore_errors=True)
    passed = sum(results)
    print(f"{passed} of {len(results)} cases passed")
    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
