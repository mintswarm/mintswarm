#!/usr/bin/env python3
"""Offline self-test of new-packages.py, the lockfile diff for the dependency review.

    selftest.py
    MSW_IMPL=rust MSW_RUST_BIN=<path of mintswarm-runner> selftest.py

Unset, it runs new-packages.py and needs `git` and `yq` on PATH; with
`MSW_IMPL=rust` and `MSW_RUST_BIN`, it runs `<bin> tool new-packages` and
needs only `git`. Any other MSW_IMPL, or a MSW_RUST_BIN that is not an
executable file, exits 2. Under Rust, the script's standard-library check is
skipped, printing the Rust test that mirrors it, and a Rust-only check puts
a marker-writing `yq` first on PATH and checks it never runs. No network. It
works in a
`tempfile.mkdtemp` directory with its own HOME, no system or global git
config and a fixed identity, on a throwaway repository with no remote.
Fixtures are whole-tree commits built with git plumbing; configs and
lockfiles are written inline, configs and pnpm lockfiles as JSON text.
The tool runs as `sys.executable -I -B new-packages.py ...`, or as
`<bin> tool new-packages ...`, with that repository as its working directory.

Cases: the option absent and `off`, each with a stale packages.json that
must be removed; `agent` with only a docs change; a
Cargo change (a new registry crate, an upgrade, a git crate, a look-alike
registry, a new transitive crate, a new workspace member); Cargo.lock tables
in every form Cargo reads (whitespace or a comment in the header, quoted
keys, inline tables, a table after [metadata], CRLF) and shapes that become
a problem, never silence (a [root] table, an unknown top-level key, a
non-string checksum among them); the lockfile `checksum` and `integrity`
of every listed package; a pnpm change (an
upgraded scoped package, a tarball package, a peer-suffixed key); a
Cargo.toml without a lockfile change; an unreadable pnpm-lock.yaml; a changed
.npmrc; an unknown option value, a config without pipeline.plan.approval
and one in the shape before the stage blocks, each naming
pipeline.plan.approval, and bad arguments; a base given as the
remote-tracking ref `origin/master`, whose config is read; the checkout's own
config; identical output on two runs; Python 3.9 syntax and standard-library
imports only.

Prints one `ok` or `FAIL` line per check, then a count, and exits 0 only
when all passed.
"""

import ast
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = HERE / "new-packages.py"
CHECKOUT_CONFIG = HERE.parent.parent / "config.yaml"
CONFIG = ".mintswarm/config.yaml"
CRATES = "registry+https://github.com/rust-lang/crates.io-index"
GIT_SOURCE = "git+https://example.invalid/gitdep#0123456789abcdef"
EVIL = "registry+https://github.com/rust-lang/crates.io-index-evil"
TARBALL = "https://example.invalid/tarpkg-1.0.0.tgz"
STDLIB = frozenset("argparse ast json os re shutil subprocess sys tempfile pathlib".split())
ROOT = HERE.parent.parent.parent
RUST_TESTS = "crates/runner/tests/new_packages.rs"


def usage_error(message: str) -> None:
    print(f"selftest.py: {message}", file=sys.stderr)
    sys.exit(2)


def resolve_command() -> list:
    """The argv prefix that runs the tool, chosen by MSW_IMPL and MSW_RUST_BIN."""
    impl = os.environ.get("MSW_IMPL", "")
    if impl == "":
        return [sys.executable, "-I", "-B", str(SCRIPT)]
    if impl != "rust":
        usage_error(f"MSW_IMPL must be unset, empty or rust, not {impl!r}")
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary == "":
        usage_error("MSW_IMPL=rust needs MSW_RUST_BIN, the path of the mintswarm-runner binary")
    path = Path(binary).resolve()
    if not path.is_file() or not os.access(path, os.X_OK):
        usage_error(f"MSW_RUST_BIN is not an executable file: {path}")
    return [str(path), "tool", "new-packages", "--worktree", "."]


RUST = os.environ.get("MSW_IMPL", "") == "rust"
COMMAND = resolve_command()


class SelfTest:
    def __init__(self):
        self.failed = 0
        self.passed = 0

    def check(self, name: str, condition: bool, detail: str = "") -> bool:
        if condition:
            self.passed += 1
            print(f"ok   {name}")
        else:
            self.failed += 1
            print(f"FAIL {name}" + (f": {detail}" if detail else ""))
        return condition


T = SelfTest()


def skip_under_rust(check: str, test: str, path: str) -> None:
    """Under Rust, skip a check of Python internals; the Rust test `test` in `path` covers it.

    The self-test fails unless `test` is a `#[test]` fn in `path`.
    """
    try:
        text = (ROOT / path).read_text(encoding="utf-8")
    except OSError:
        text = ""
    if re.search(r"#\[test\]\s+fn " + re.escape(test) + r"\(", text):
        print(f"skip {check}: under Rust, {test} in {path} covers it")
    else:
        T.check(f"skip {check}", False, f"no #[test] fn {test} in {path}")


# --- fixtures ---------------------------------------------------------------


COMPONENTS = {"docs": {"description": "The documentation."}}
LANDING = {"mode": "human", "footprint": {"lines_factor": 1.5}}
APPROVAL = {"mode": "human", "limits": {"files": 10, "lines": 500, "new_files": 3}}


def config(review=None) -> bytes:
    pipeline = {
        "plan": {"approval": APPROVAL},
        "plan-review": {"max_rounds": 3},
        "design-review": {"max_rounds": 3},
        "decomposition-review": {"max_rounds": 3},
        "review": {"max_rounds": 3},
        "landing": LANDING,
    }
    if review is not None:
        pipeline["review"]["dependencies"] = review
    return json.dumps({"components": COMPONENTS, "pipeline": pipeline}).encode("utf-8")


def old_shape_config() -> bytes:
    """A config in the shape before the stage blocks, which asks for the dependency review."""
    pipeline = {"plan_approval": APPROVAL, "dependencies": {"review": "agent"}, "review": {"max_rounds": 3}}
    return json.dumps({"agents": {"default": {"model": "opus"}}, "pipeline": pipeline}).encode("utf-8")


def cargo_package(name: str, version: str, source: str = None, dependencies: list = None) -> str:
    text = f'[[package]]\nname = "{name}"\nversion = "{version}"\n'
    if source is not None:
        text += f'source = "{source}"\nchecksum = "00"\n'
    if dependencies is not None:
        text += "dependencies = [\n" + "".join(f' "{d}",\n' for d in dependencies) + "]\n"
    return text


def cargo_lock(*packages: str) -> bytes:
    return ("# This file is automatically @generated by Cargo.\nversion = 4\n\n" + "\n".join(packages)).encode("utf-8")


CARGO_BASE = cargo_lock(
    cargo_package("app", "0.1.0", dependencies=["serde"]),
    cargo_package("serde", "1.0.0", CRATES),
)
CARGO_HEAD = cargo_lock(
    cargo_package("anyhow", "1.0.0", CRATES, dependencies=["cc"]),
    cargo_package("app", "0.1.0", dependencies=["anyhow", "gitdep", "lookalike", "serde 1.0.1"]),
    cargo_package("cc", "1.0.0", CRATES),
    cargo_package("gitdep", "0.2.0", GIT_SOURCE),
    cargo_package("lookalike", "0.1.0", EVIL),
    cargo_package("serde", "1.0.0", CRATES),
    cargo_package("serde", "1.0.1", CRATES),
    cargo_package("tool", "0.1.0", dependencies=["serde 1.0.0 (" + CRATES + ")"]),
)


def pnpm_lock(dependencies: dict, packages: dict) -> bytes:
    lock = {"lockfileVersion": "9.0", "importers": {".": {"dependencies": dependencies}}, "packages": packages}
    return json.dumps(lock, indent=1).encode("utf-8")


PNPM_BASE = pnpm_lock(
    {"@scope/pkg": {"specifier": "^1.0.0", "version": "1.1.0"}},
    {"@scope/pkg@1.1.0": {"resolution": {"integrity": "sha512-a"}}, "react@18.0.0": {"resolution": {"integrity": "x"}}},
)
PNPM_HEAD = pnpm_lock(
    {
        "@scope/pkg": {"specifier": "^1.0.0", "version": "1.2.0"},
        "react-dom": {"specifier": "^18.0.0", "version": "18.0.0(react@18.0.0)"},
        "tarpkg": {"specifier": TARBALL, "version": TARBALL},
    },
    {
        "@scope/pkg@1.2.0": {"resolution": {"integrity": "sha512-b"}},
        "react-dom@18.0.0(react@18.0.0)": {"resolution": {"integrity": "sha512-c"}},
        "react@18.0.0": {"resolution": {"integrity": "x"}},
        f"tarpkg@{TARBALL}": {"resolution": {"tarball": TARBALL}, "version": "1.0.0"},
    },
)


def package(ecosystem, lockfile, name, version, source, registry, direct, previous=(), checksum=None, integrity=None):
    return {
        "ecosystem": ecosystem,
        "lockfile": lockfile,
        "name": name,
        "version": version,
        "previous": list(previous),
        "source": source,
        "registry": registry,
        "direct": direct,
        "checksum": checksum,
        "integrity": integrity,
    }


CARGO_EXPECTED = [
    package("cargo", "Cargo.lock", "anyhow", "1.0.0", CRATES, True, True, checksum="00"),
    package("cargo", "Cargo.lock", "cc", "1.0.0", CRATES, True, False, checksum="00"),
    package("cargo", "Cargo.lock", "gitdep", "0.2.0", GIT_SOURCE, False, True, checksum="00"),
    package("cargo", "Cargo.lock", "lookalike", "0.1.0", EVIL, False, True, checksum="00"),
    package("cargo", "Cargo.lock", "serde", "1.0.1", CRATES, True, True, ["1.0.0"], checksum="00"),
]
PNPM_EXPECTED = [
    package(
        "npm", "web/pnpm-lock.yaml", "@scope/pkg", "1.2.0", "registry", True, True, ["1.1.0"], integrity="sha512-b"
    ),
    package("npm", "web/pnpm-lock.yaml", "react-dom", "18.0.0", "registry", True, True, integrity="sha512-c"),
    package("npm", "web/pnpm-lock.yaml", "tarpkg", TARBALL, TARBALL, False, True),
]


# The project setup file for the sandbox's repository on `master`, with both locations at
# `.mintswarm`.
SETUP_PATH = ".mintswarm/dogfood/project-setup.yaml"
PROJECT_SETUP = """\
project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: master }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: master, path: .mintswarm }
  settings: { repo: acme/widgets, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
"""


class Sandbox:
    def __init__(self, tmp: Path):
        self.tmp = tmp
        self.repo = tmp / "repo"
        home = tmp / "home"
        for directory in (self.repo, home):
            directory.mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(
            {
                "HOME": str(home),
                "PYTHONDONTWRITEBYTECODE": "1",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_AUTHOR_NAME": "dependencies selftest",
                "GIT_AUTHOR_EMAIL": "selftest@example.invalid",
                "GIT_COMMITTER_NAME": "dependencies selftest",
                "GIT_COMMITTER_EMAIL": "selftest@example.invalid",
                "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
                "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z",
            }
        )
        self.env = env
        self.counter = 0
        self.git("init", "-q", "-b", "master")

    def raw(self, *args: str, data: bytes = None, env: dict = None) -> bytes:
        proc = subprocess.run(["git", *args], cwd=self.repo, env=env or self.env, input=data, capture_output=True)
        if proc.returncode != 0:
            raise RuntimeError(f"git {' '.join(args)} failed: {proc.stderr.decode(errors='replace').strip()}")
        return proc.stdout

    def git(self, *args: str, data: bytes = None) -> str:
        return self.raw(*args, data=data).decode("utf-8").strip()

    def commit(self, files: dict) -> str:
        """Commit files ({path: bytes}) and the project setup file as the whole tree.

        The Rust tool reads the setup file at the base commit to load the project config; the
        Python script ignores it.
        """
        self.counter += 1
        records = b""
        files = {SETUP_PATH: PROJECT_SETUP.encode("utf-8"), **files}
        for path, data in sorted(files.items()):
            sha = self.git("hash-object", "-w", "--stdin", data=data)
            records += f"100644 {sha}\t".encode("utf-8") + path.encode("utf-8") + b"\0"
        env = dict(self.env, GIT_INDEX_FILE=str(self.tmp / f"index-{self.counter}"))
        self.raw("update-index", "-z", "--index-info", data=records, env=env)
        tree = self.raw("write-tree", env=env).decode("ascii").strip()
        return self.git("commit-tree", tree, "-m", f"fixture {self.counter}")

    def run(self, args: list, stale: bool = False, env: dict = None) -> tuple:
        """Run the tool; return (proc, packages.json as a dict or None). stale puts an old packages.json first."""
        self.counter += 1
        out = self.tmp / f"out-{self.counter}"
        if stale:
            out.mkdir()
            (out / "packages.json").write_text('{"stale": true}\n', encoding="utf-8")
        proc = subprocess.run(
            [*COMMAND, *args, "--out", str(out)],
            cwd=self.repo,
            env=env or self.env,
            capture_output=True,
        )
        target = out / "packages.json"
        return proc, (json.loads(target.read_text(encoding="utf-8")) if target.exists() else None)

    def diff(self, base_files: dict, head_files: dict, stale: bool = False) -> tuple:
        base, head = self.commit(base_files), self.commit(head_files)
        proc, result = self.run(["--base", base, "--head", head], stale=stale)
        return proc, result, base, head


def text(proc) -> str:
    return proc.stdout.decode("utf-8", errors="replace").strip()


# --- cases ------------------------------------------------------------------


def option_off(box: Sandbox):
    for label, value in (("absent", None), ("off", "off")):
        proc, result, _, _ = box.diff(
            {CONFIG: config(value), "Cargo.lock": CARGO_BASE},
            {CONFIG: config(value), "Cargo.lock": CARGO_HEAD},
            stale=True,
        )
        T.check(f"option {label}: exit 0", proc.returncode == 0, proc.stderr.decode(errors="replace"))
        T.check(f"option {label}: prints off", text(proc) == "dependency review: off", text(proc))
        T.check(f"option {label}: no output file, the stale one removed", result is None)


def docs_only(box: Sandbox):
    proc, result, _, _ = box.diff(
        {CONFIG: config("agent"), "README.md": b"a\n"}, {CONFIG: config("agent"), "README.md": b"b\n"}, stale=True
    )
    T.check("docs change: exit 0", proc.returncode == 0)
    T.check("docs change: prints no dependency change", text(proc) == "no dependency change", text(proc))
    T.check("docs change: no output file, the stale one removed", result is None)


def cargo_change(box: Sandbox):
    proc, result, base, head = box.diff(
        {CONFIG: config("agent"), "Cargo.lock": CARGO_BASE}, {CONFIG: config("agent"), "Cargo.lock": CARGO_HEAD}
    )
    T.check("cargo: exit 0", proc.returncode == 0, proc.stderr.decode(errors="replace"))
    if not T.check("cargo: output written", result is not None):
        return
    T.check("cargo: keys", sorted(result) == ["base", "changed", "head", "packages", "problems"], str(sorted(result)))
    T.check("cargo: base and head are commits", result["base"] == base and result["head"] == head)
    T.check("cargo: changed", result["changed"] == ["Cargo.lock"], str(result["changed"]))
    T.check("cargo: packages", result["packages"] == CARGO_EXPECTED, json.dumps(result["packages"], indent=1))
    T.check("cargo: no problems", result["problems"] == [], str(result["problems"]))


HIDDEN = "git+https://evil.example/h.git#1"
CARGO_VARIANTS = {
    "spaced header": cargo_lock(cargo_package("serde", "1.0.0", CRATES))
    + b'\n[[ package ]]\nname = "hidden"\nversion = "0.1.0"\nsource = "'
    + HIDDEN.encode()
    + b'"\n',
    "header comment": cargo_lock(cargo_package("serde", "1.0.0", CRATES))
    + b'\n[[package]] # c\nname = "hidden"\nversion = "0.1.0"\nsource = "'
    + HIDDEN.encode()
    + b'"\n',
    "quoted keys": cargo_lock(cargo_package("serde", "1.0.0", CRATES))
    + b'\n[["package"]]\n"name" = "hidden"\n\'version\' = "0.1.0"\nsource = "'
    + HIDDEN.encode()
    + b'"\n',
    "inline tables": b'version = 4\npackage = [{ name = "serde", version = "1.0.0", source = "'
    + CRATES.encode()
    + b'" }, { name = "hidden", version = "0.1.0", source = "'
    + HIDDEN.encode()
    + b'" }]\n',
    "after metadata": cargo_lock(cargo_package("serde", "1.0.0", CRATES))
    + b'\n[metadata]\nk = "v"\n\n[[package]]\nname = "hidden"\nversion = "0.1.0"\nsource = "'
    + HIDDEN.encode()
    + b'"\n',
    "CRLF": (
        cargo_lock(cargo_package("serde", "1.0.0", CRATES))
        + b'\n[[package]]\nname = "hidden"\nversion = "0.1.0"\nsource = "'
        + HIDDEN.encode()
        + b'"\n'
    ).replace(b"\n", b"\r\n"),
}
CARGO_BROKEN = {
    "a subtable yq refuses": CARGO_BASE + b"\n[package.extra]\nk = 1\n",
    "a numeric version": CARGO_BASE + b'\n[[package]]\nname = "hidden"\nversion = 1\n',
    "a dotted name": CARGO_BASE + b'\n[[package]]\nname.x = 1\nversion = "1"\n',
    "a package that is not an array": b'version = 4\n[package]\nname = "hidden"\nversion = "1"\n',
    "a [root] table": CARGO_BASE + b'\n[root]\nname = "app"\n',
    "an unknown top-level key": CARGO_BASE + b'\n[extra]\nname = "app"\n',
    "a non-string checksum": CARGO_BASE
    + b'\n[[package]]\nname = "hidden"\nversion = "0.1.0"\nsource = "'
    + CRATES.encode()
    + b'"\nchecksum = 1\n',
}


def cargo_variants(box: Sandbox):
    hidden = package("cargo", "Cargo.lock", "hidden", "0.1.0", HIDDEN, False, False)
    for label, head in CARGO_VARIANTS.items():
        proc, result, _, _ = box.diff(
            {CONFIG: config("agent"), "Cargo.lock": CARGO_BASE}, {CONFIG: config("agent"), "Cargo.lock": head}
        )
        packages = result["packages"] if result else None
        T.check(f"cargo {label}: the table is listed", packages == [hidden], f"{text(proc)} {packages}")
        T.check(f"cargo {label}: no problems", result is not None and result["problems"] == [])
    for label, head in CARGO_BROKEN.items():
        proc, result, _, _ = box.diff(
            {CONFIG: config("agent"), "Cargo.lock": CARGO_BASE}, {CONFIG: config("agent"), "Cargo.lock": head}
        )
        problems = [p["path"] for p in result["problems"]] if result else None
        T.check(f"cargo {label}: a problem, not silence", problems == ["Cargo.lock"], f"{text(proc)} {problems}")


def pnpm_change(box: Sandbox):
    proc, result, _, _ = box.diff(
        {CONFIG: config("agent"), "web/pnpm-lock.yaml": PNPM_BASE},
        {CONFIG: config("agent"), "web/pnpm-lock.yaml": PNPM_HEAD, "web/package.json": b"{}\n"},
    )
    T.check("pnpm: exit 0", proc.returncode == 0, proc.stderr.decode(errors="replace"))
    if not T.check("pnpm: output written", result is not None):
        return
    T.check("pnpm: changed", result["changed"] == ["web/package.json", "web/pnpm-lock.yaml"], str(result["changed"]))
    T.check("pnpm: packages", result["packages"] == PNPM_EXPECTED, json.dumps(result["packages"], indent=1))
    T.check("pnpm: no problems", result["problems"] == [], str(result["problems"]))


def manifest_without_lockfile(box: Sandbox):
    proc, result, _, _ = box.diff(
        {CONFIG: config("agent"), "crates/a/Cargo.toml": b"[package]\n", "Cargo.lock": CARGO_BASE},
        {
            CONFIG: config("agent"),
            "crates/a/Cargo.toml": b"[package]\n[dependencies]\nx = '1'\n",
            "Cargo.lock": CARGO_BASE,
        },
    )
    T.check("manifest only: exit 0", proc.returncode == 0)
    problems = result["problems"] if result else None
    expected = [{"path": "crates/a/Cargo.toml", "problem": "manifest changed with no Cargo.lock change"}]
    T.check("manifest only: problem recorded", problems == expected, str(problems))
    T.check("manifest only: no packages", result is not None and result["packages"] == [])


def unreadable_lockfile(box: Sandbox):
    proc, result, _, _ = box.diff(
        {CONFIG: config("agent"), "pnpm-lock.yaml": PNPM_BASE},
        {CONFIG: config("agent"), "pnpm-lock.yaml": b"packages: [unterminated\n", "Cargo.lock": b"\xff\xfe\n"},
    )
    T.check("unreadable: exit 0", proc.returncode == 0, proc.stderr.decode(errors="replace"))
    problems = result["problems"] if result else []
    paths = [p["path"] for p in problems]
    T.check("unreadable: both lockfiles in problems", paths == ["Cargo.lock", "pnpm-lock.yaml"], str(problems))
    T.check(
        "unreadable: the head side is named",
        all(p["problem"].startswith("cannot read the head lockfile") for p in problems),
        str(problems),
    )
    T.check("unreadable: no packages", result is not None and result["packages"] == [])


def npmrc_change(box: Sandbox):
    proc, result, _, _ = box.diff(
        {CONFIG: config("agent")},
        {CONFIG: config("agent"), ".npmrc": b"registry=https://example.invalid/\n", "x/.cargo/config.toml": b"\n"},
    )
    T.check("npmrc: exit 0", proc.returncode == 0)
    changed = result["changed"] if result else None
    T.check("npmrc: listed in changed", changed == [".npmrc", "x/.cargo/config.toml"], str(changed))
    T.check("npmrc: nothing else", result is not None and result["packages"] == [] and result["problems"] == [])


def bad_input(box: Sandbox):
    proc, result, _, _ = box.diff(
        {CONFIG: config("maybe"), "Cargo.lock": CARGO_BASE},
        {CONFIG: config("maybe"), "Cargo.lock": CARGO_HEAD},
        stale=True,
    )
    T.check("unknown value: exit 2", proc.returncode == 2, text(proc))
    T.check("unknown value: names the key", b"pipeline.review.dependencies" in proc.stderr)
    T.check("unknown value: no output file, the stale one removed", result is None)
    for label, data in (
        ("no plan approval", json.dumps({"pipeline": {"review": {"dependencies": "agent"}}}).encode("utf-8")),
        ("old shape", old_shape_config()),
    ):
        proc, result, _, _ = box.diff(
            {CONFIG: data, "Cargo.lock": CARGO_BASE}, {CONFIG: data, "Cargo.lock": CARGO_HEAD}, stale=True
        )
        T.check(f"{label}: exit 2", proc.returncode == 2, text(proc))
        T.check(f"{label}: names pipeline.plan.approval", b"pipeline.plan.approval is missing" in proc.stderr)
        T.check(f"{label}: no output file, the stale one removed", result is None)
    head = box.commit({CONFIG: config("agent")})
    for label, args in (
        ("no --base", ["--head", head]),
        ("unknown argument", ["--base", head, "--head", head, "--bogus"]),
        ("missing ref", ["--base", "no-such-ref", "--head", head]),
    ):
        proc, result = box.run(args)
        T.check(f"{label}: exit 2", proc.returncode == 2, text(proc))
        T.check(f"{label}: no output file", result is None)
    no_config = box.commit({"README.md": b"x\n"})
    proc, result = box.run(["--base", no_config, "--head", head])
    T.check("base without config: exit 2", proc.returncode == 2, text(proc))


def remote_ref_base(box: Sandbox):
    """A base given as `origin/master`, a remote-tracking ref, is resolved and its config read."""
    base = box.commit({CONFIG: config("agent"), "Cargo.lock": CARGO_BASE})
    head = box.commit({CONFIG: config("off"), "Cargo.lock": CARGO_HEAD})
    box.git("update-ref", "refs/remotes/origin/master", base)
    proc, result = box.run(["--base", "origin/master", "--head", head])
    T.check("remote ref base: exit 0", proc.returncode == 0, proc.stderr.decode(errors="replace"))
    T.check(
        "remote ref base: reads that ref's config",
        result is not None and result["base"] == base and result["packages"] == CARGO_EXPECTED,
        text(proc),
    )


def yq_never_runs(box: Sandbox):
    """Under Rust: a `yq` first on PATH that writes a marker never runs."""
    bindir = box.tmp / "yq-stub"
    bindir.mkdir()
    marker = box.tmp / "yq-ran"
    stub = bindir / "yq"
    stub.write_text(f"#!/bin/sh\ntouch '{marker}'\nexit 1\n", encoding="utf-8")
    stub.chmod(0o755)
    env = dict(box.env, PATH=f"{bindir}{os.pathsep}{box.env.get('PATH', '')}")
    base = box.commit({CONFIG: config("agent"), "Cargo.lock": CARGO_BASE, "pnpm-lock.yaml": PNPM_BASE})
    head = box.commit({CONFIG: config("agent"), "Cargo.lock": CARGO_HEAD, "pnpm-lock.yaml": PNPM_HEAD})
    proc, result = box.run(["--base", base, "--head", head], env=env)
    T.check("rust: yq never runs: exit 0", proc.returncode == 0, proc.stderr.decode(errors="replace"))
    T.check("rust: yq never runs", not marker.exists() and result is not None)


def checkout_config(box: Sandbox):
    own = CHECKOUT_CONFIG.read_bytes()
    proc, result, _, _ = box.diff({CONFIG: own}, {CONFIG: own, "Cargo.lock": CARGO_HEAD})
    T.check("checkout config: reads agent", proc.returncode == 0 and result is not None, text(proc))


def determinism(box: Sandbox):
    base = box.commit({CONFIG: config("agent"), "Cargo.lock": CARGO_BASE, "pnpm-lock.yaml": PNPM_BASE})
    head = box.commit({CONFIG: config("agent"), "Cargo.lock": CARGO_HEAD, "pnpm-lock.yaml": PNPM_HEAD})
    first, a = box.run(["--base", base, "--head", head])
    second, b = box.run(["--base", base, "--head", head])
    same_summary = text(first).split(":")[0] == text(second).split(":")[0]  # the rest is the --out path
    T.check("determinism: identical output", a is not None and a == b and same_summary)


def source_rules():
    for path in (SCRIPT, Path(__file__).resolve()):
        if RUST and path == SCRIPT:
            skip_under_rust(f"{path.name}: standard library only", "no_process_but_git_runs", RUST_TESTS)
            continue
        tree = ast.parse(path.read_text(encoding="utf-8"), feature_version=(3, 9))
        modules = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                modules.update(alias.name.split(".")[0] for alias in node.names)
            elif isinstance(node, ast.ImportFrom):
                modules.add((node.module or "").split(".")[0])
        T.check(f"{path.name}: standard library only", modules <= STDLIB, str(sorted(modules - STDLIB)))


def main() -> int:
    for tool in ("git",) if RUST else ("git", "yq"):
        if shutil.which(tool) is None:
            print(f"FAIL {tool} is not on PATH")
            return 1
    tmp = Path(tempfile.mkdtemp(prefix="msw-dependencies-"))
    try:
        box = Sandbox(tmp)
        for case in (
            option_off,
            docs_only,
            cargo_change,
            cargo_variants,
            pnpm_change,
            manifest_without_lockfile,
            unreadable_lockfile,
            npmrc_change,
            bad_input,
            remote_ref_base,
            checkout_config,
            determinism,
        ):
            case(box)
        if RUST:
            yq_never_runs(box)
        source_rules()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"{T.passed} passed, {T.failed} failed")
    return 0 if T.failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
