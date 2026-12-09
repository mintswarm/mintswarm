#!/usr/bin/env python3
"""Self-test for the merge-base helpers gate-select.sh and runner-at-base.sh, run by the
gate-select-selftest gate.

    gate-select-selftest.py

Each case builds a scratch git repository under build/gate-select-selftest/<run>/<case>/ of this
repository, with `/build/` in its .gitignore, and runs .mintswarm/dogfood/gate-select.sh, or
.mintswarm/dogfood/runner-at-base.sh directly, in it with stub `cargo` and `rustup` first on PATH.
gate-select.sh delegates to runner-at-base.sh, so the layout under build/runner-at-base/, the
MSW_RUNNER_AT_BASE_* variables and the `runner-at-base.sh: ` prefix of the helper's own failures
are the same for both. The environment is neutral: no GIT_*, MSW_TOKEN or MSW_BIN_DIR variables,
no global or system git config, pinned identities, and HOME and TMPDIR inside the case's directory.

The stubs, written once per run under <run>/bin, are Python scripts that count their calls and take
their behaviour from files in the case's control directory: `<stub>.block` and `<stub>.grandchild`
list the calls that wait for a `<stub>.release.<n>` file or start a long-lived grandchild,
`<stub>.exit` holds an exit code. Each call writes `<stub>.pid.<n>` and `<stub>.parent.<n>`, the pid
of the helper's wrapper that started it, then `<stub>.prior.<n>`, whether `<stub>.release.<n-1>`
existed when it started, `<stub>.token.<n>`, `set` or `unset` as MSW_TOKEN is in its environment,
then `<stub>.started.<n>`, which the cases wait on as handshakes, never on sleeps. Stub `cargo`
accepts `xtask ort-fetch --cargo-config .cargo/config.toml`, for which it writes `ort.seen`, the
content of `build/ort/copied.txt` in its working directory or `absent`, and exits 0. It also
accepts `build --locked -p mintswarm-runner` and `-p mintswarm-server`, and writes
$CARGO_TARGET_DIR/debug/<package>, the same stub tool for either, which prints the commit it was built
from, the content of `file.txt` at that commit, its working directory and its arguments on stdout,
one fixed line on stderr, and exits with the code in `tool.exit` (0 when absent); each call appends
its arguments to `tool.count` and writes `tool.token`, `set` or `unset` as MSW_TOKEN is in its
environment. When the run's environment sets GATE_SELECT_STUB_TOOL_BLOCK=1, the stub tool writes
`tool.started` and waits for `tool.release`. When it sets GATE_SELECT_STUB_TOOL_NEST to a helper's
path, the stub tool, after its own lines, runs `bash <helper> --protocol 2` with its own `--base`
and `--head`, with MSW_RUNNER_AT_BASE_BACKSTOP=5 and without GATE_SELECT_STUB_TOOL_NEST, so the
nested call does not nest again, and prints `nested_exit=<code>` and `nested=<its stdout as JSON>`.
Stub `cargo` answers `sweep ...` without counting it as a build: it logs the call to
`cargo-sweep.count`; at `--stamp cargo-sweep/PACKAGE` it appends to `order.log` whether the unit
file `target/PACKAGE/debug/.fingerprint/u-1/lib-u` beside it has its access time below its
modification time (`reset`, `not-reset` or `no-target`) and whether the stamp directory exists, and
writes its sweep.timestamp; at `--recursive --file DIR PROJECT` it appends its arguments and
$CARGO_TARGET_DIR to `order.log` and removes the stamp. Each build appends `build PACKAGE
target=$CARGO_TARGET_DIR` to `order.log` and writes that unit file under $CARGO_TARGET_DIR. The stub tool is also written once per run, with
`installed` for its commit and source, as <run>/installed/mintswarm-runner and mintswarm-server,
which the MSW_BIN_DIR cases name. The case environment's PATH holds no
real cargo-sweep; the sweep cases put a stub `cargo-sweep`, written once per run under <run>/sweep,
first on PATH.

The prune-in-gap cases also put a `python3` shim first on PATH, written once per run under
<run>/shim. It passes every call to the real interpreter, but before a call that takes a merge
base's lock shared while that merge base's binary exists, which only happens when the helper
retakes the lock after a build, it acts as a concurrent run's pruning: it takes the merge base's
lock exclusive without waiting, which succeeds only because the helper holds no lock in that gap,
removes the merge base as pruning does, and appends a line to `prune.count`, for as many calls as
`prune.limit` says. The helper's own sequence is the handshake, so these cases need no sleeps.

The cases cover gate-select.sh's protocols and refusals, and protocol 2: its tool arguments end in
`--checkout <merge-base>/src`, which is at the merge base and clean, and protocol 1 never passes
`--checkout`; `--cache DIR` and `--no-cache` reach the tool unchanged and in order, and `--base` is
still read after `--no-cache`; a `src` with an untracked file, a modified tracked file or no
worktree at all is added again under an installed binary without a second build, and a `src` that
stays unclean ends in a failure that names it; and a protocol-2 helper nested in an outer
`runner-at-base.sh --checkout gate-launch --worktree .` run, as `tool gate-launch` runs it under
run-gates.py,
finishes without waiting when the outer run found `src` with an untracked file. They cover the
helper's pass-through of any tool, default base of origin/<work branch>, refusals, shared and
exclusive locks, bounded steps, crash leftovers and pruning, and that MSW_TOKEN reaches the tool
alone, never stub cargo or rustup. The `--server` cases cover a server subcommand's arguments passed
unchanged without the `tool` word, the server's and the runner's binaries under one merge base with
one build each, MSW_TOKEN reaching the server alone, `--server --checkout` refused, and `--server
--head origin/<work branch>` building at the work branch's tip, not at HEAD's older fork point.
gate-select.sh passes `--worktree` naming the caller's directory right after `gate-select`, and the
helper places `--work-dir DIR` before `tool`, passes none without it, and refuses it without a
value, empty, twice or with `--server`.
The onnxruntime case covers a merge base whose `.cargo/config.toml` names ORT_LIB_LOCATION: the
helper copies the repository's `build/ort` into `src/build/`, runs `cargo xtask ort-fetch` there
before the build, and leaves `src` clean. Pruning keeps only the most recent merge base, and one
whose lock is held, exclusive or shared. A run from a linked worktree builds under the main
checkout's build/runner-at-base/ and creates no build/ in the linked worktree. The sweep cases
cover the order reset, stamp, build, then cargo sweep with `--recursive --file
<root>/cargo-sweep/<package> <src>/xtask` and the package's own target `<root>/target/<package>`,
with `src` clean and no stamp in it; a first build with no target yet; a runner build, a server
build and a runner build at a later merge base, each stamping, building and sweeping only its own
package's target; a build that leaves in `target/` only the packages' own targets, removing an older
layout's `debug/`, `CACHEDIR.TAG` and hidden files; and no cargo sweep without cargo-sweep on PATH or at a merge base without
`xtask/`.
The MSW_BIN_DIR cases cover the installed runner run with `--work-dir`, `tool`, the tool's name
and its arguments, its stdout, stderr, exit code and MSW_TOKEN passed through, and the installed
server run with its subcommand and arguments alone; no cargo or rustup call, target lock, target,
cargo-sweep stamp or installed binary for the runner, the server or `--checkout`, and nothing
under build/runner-at-base/ at all without `--checkout`; a held target lock blocking no run;
`--checkout` passing a clean `<merge-base>/src`, adding a dirtied one again, and pruning the other
merge bases; and an empty MSW_BIN_DIR, a missing binary and a non-executable one refused with
exit 2 and one line, creating nothing.
After each case the scratch repository shows nothing outside
build/ in `git status --porcelain --untracked-files=all`; every process a case started is reaped or
killed by process group. Prints one line per case; exits 0 only when every case passes, the whole
run takes under 120 s and this repository's `git status --porcelain --untracked-files=all` is the
same afterwards, 1 otherwise. The run directory is removed when every case passes. Needs git, bash,
ps and python3 on PATH.
"""

import fcntl
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
HELPER = HERE / "gate-select.sh"
RUNNER = HERE / "runner-at-base.sh"
SOURCE = HERE.parent.parent
TOOL = "gate-select-selftest"
LIMIT = 120
WAIT = 60

sys.dont_write_bytecode = True  # leave no __pycache__ next to errors.py
_spec = importlib.util.spec_from_file_location("msw_dogfood_errors", HERE / "errors.py")
errors = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(errors)

STUB = """#!{python}
import fcntl, os, subprocess, sys, time

TOOL = {tool}
name = os.path.basename(sys.argv[0])
ctl = os.environ["GATE_SELECT_STUB_DIR"]


def path(leaf):
    return os.path.join(ctl, leaf)


def setting(key, default):
    try:
        with open(path(name + "." + key)) as handle:
            return handle.read().split()
    except FileNotFoundError:
        return default


def write(leaf, text):
    with open(path(leaf), "w") as handle:
        handle.write(text)


def order(line):
    with open(path("order.log"), "a") as handle:
        handle.write(line + "\\n")


if name == "cargo" and sys.argv[1:2] == ["sweep"]:
    with open(path("cargo-sweep.count"), "a") as count:
        count.write(" ".join(sys.argv[1:]) + "\\n")
    if sys.argv[2:3] == ["--stamp"] and len(sys.argv) == 4:
        stamp = sys.argv[3]
        unit = os.path.join(
            os.path.dirname(os.path.dirname(stamp)), "target", os.path.basename(stamp), "debug", ".fingerprint", "u-1", "lib-u"
        )
        try:
            st = os.stat(unit)
            reset = "reset" if st.st_atime < st.st_mtime else "not-reset"
        except FileNotFoundError:
            reset = "no-target"
        order("stamp " + reset + (" dir" if os.path.isdir(stamp) else " no-dir"))
        with open(os.path.join(stamp, "sweep.timestamp"), "w") as handle:
            handle.write("{{}}")
        sys.exit(0)
    if sys.argv[2:4] == ["--recursive", "--file"] and len(sys.argv) == 6:
        order("sweep " + " ".join(sys.argv[2:]) + " target=" + os.environ.get("CARGO_TARGET_DIR", ""))
        try:
            os.remove(os.path.join(sys.argv[4], "sweep.timestamp"))
        except FileNotFoundError:
            sys.exit(1)
        sys.exit(0)
    sys.exit(9)
with open(path(name + ".count"), "a+") as count:
    fcntl.flock(count, fcntl.LOCK_EX)
    count.seek(0)
    call = len(count.read().splitlines()) + 1
    count.write(" ".join(sys.argv[1:]) + "\\n")
write(name + ".pid." + str(call), str(os.getpid()))
write(name + ".parent." + str(call), str(os.getppid()))
write(name + ".token." + str(call), "set" if "MSW_TOKEN" in os.environ else "unset")
if str(call) in setting("grandchild", []):
    child = subprocess.Popen(
        [sys.executable, "-c", "import time; time.sleep(600)"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    write(name + ".grandchild." + str(call), str(child.pid))
released = os.path.exists(path(name + ".release." + str(call - 1)))
write(name + ".prior." + str(call), "released" if released else "blocked")
write(name + ".started." + str(call), "")
if str(call) in setting("block", []):
    deadline = time.monotonic() + 300
    while not os.path.exists(path(name + ".release." + str(call))) and time.monotonic() < deadline:
        time.sleep(0.01)
code = int(setting("exit", ["0"])[0])
if code:
    sys.exit(code)
if name == "rustup":
    sys.exit(0 if sys.argv[1:] == ["toolchain", "install"] else 9)
if sys.argv[1:] == ["xtask", "ort-fetch", "--cargo-config", ".cargo/config.toml"]:
    copied = os.path.join("build", "ort", "copied.txt")
    if os.path.exists(copied):
        with open(copied) as handle:
            write("ort.seen", handle.read())
    else:
        write("ort.seen", "absent")
    sys.exit(0)
if sys.argv[1:4] != ["build", "--locked", "-p"] or sys.argv[4:] not in (["mintswarm-runner"], ["mintswarm-server"]):
    sys.exit(9)
order("build " + sys.argv[4] + " target=" + os.environ["CARGO_TARGET_DIR"])
commit = subprocess.run(["git", "rev-parse", "HEAD"], stdout=subprocess.PIPE, text=True, check=True).stdout.strip()
with open("file.txt") as handle:
    source = handle.read().strip()
debug = os.path.join(os.environ["CARGO_TARGET_DIR"], "debug")
os.makedirs(debug, exist_ok=True)
binary = os.path.join(debug, sys.argv[4])
with open(binary + ".new", "w") as handle:
    handle.write(TOOL.replace("@COMMIT@", commit).replace("@SOURCE@", source))
os.chmod(binary + ".new", 0o755)
os.replace(binary + ".new", binary)
unit = os.path.join(debug, ".fingerprint", "u-1", "lib-u")
os.makedirs(os.path.dirname(unit), exist_ok=True)
with open(unit, "w") as handle:
    handle.write(commit)
"""

TOOL_STUB = """#!{python}
import json, os, subprocess, sys, time

ctl = os.environ["GATE_SELECT_STUB_DIR"]
with open(os.path.join(ctl, "tool.count"), "a") as count:
    count.write(" ".join(sys.argv[1:]) + "\\n")
with open(os.path.join(ctl, "tool.env"), "w") as seen:
    json.dump({{k: os.environ.get(k) for k in ("GIT_DIR", "GIT_INDEX_FILE", "GIT_PREFIX")}}, seen)
with open(os.path.join(ctl, "tool.token"), "w") as token:
    token.write("set" if "MSW_TOKEN" in os.environ else "unset")
if os.environ.get("GATE_SELECT_STUB_TOOL_BLOCK") == "1":
    open(os.path.join(ctl, "tool.started"), "w").close()
    deadline = time.monotonic() + 300
    while not os.path.exists(os.path.join(ctl, "tool.release")) and time.monotonic() < deadline:
        time.sleep(0.01)
sys.stdout.write("commit=@COMMIT@\\nsource=@SOURCE@\\ncwd=" + os.getcwd() + "\\nargs=" + json.dumps(sys.argv[1:]) + "\\n")
sys.stderr.write("stub tool stderr\\n")
nest = os.environ.get("GATE_SELECT_STUB_TOOL_NEST")
if nest:
    args = sys.argv[1:]
    commits = []
    for flag in ("--base", "--head"):
        commits += [flag, args[args.index(flag) + 1]]
    env = {{k: v for k, v in os.environ.items() if k != "GATE_SELECT_STUB_TOOL_NEST"}}
    env["MSW_RUNNER_AT_BASE_BACKSTOP"] = "5"
    inner = subprocess.run(
        ["bash", nest, "--protocol", "2", *commits], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE
    )
    sys.stdout.write("nested_exit=" + str(inner.returncode) + "\\nnested=" + json.dumps(inner.stdout.decode()) + "\\n")
try:
    with open(os.path.join(ctl, "tool.exit")) as handle:
        code = int(handle.read())
except FileNotFoundError:
    code = 0
sys.exit(code)
"""


PRUNE_SHIM = """#!{python}
import fcntl, os, shutil, subprocess, sys

REAL = {python!r}
args = sys.argv[1:]
ctl = os.environ["GATE_SELECT_STUB_DIR"]
root = os.environ["GATE_SELECT_STUB_PRUNE_ROOT"]
if len(args) == 7 and args[:2] == ["-I", "-c"] and "fcntl.flock(fd," in args[2] and args[6] == "sh":
    name = args[5]
    count = os.path.join(ctl, "prune.count")
    with open(os.path.join(ctl, "prune.limit")) as handle:
        limit = int(handle.read())
    done = 0
    if os.path.exists(count):
        with open(count) as handle:
            done = len(handle.read().splitlines())
    if done < limit and os.path.isfile(os.path.join(root, name, "mintswarm-runner")):
        with open(os.path.join(root, "locks", name), "a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                sys.stderr.write("prune shim: the lock " + name + " is held in the gap\\n")
                sys.exit(3)
            subprocess.run(
                ["git", "worktree", "remove", "--force", os.path.join(root, name, "src")],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            shutil.rmtree(os.path.join(root, name))
        with open(count, "a") as handle:
            handle.write(name + "\\n")
os.execv(REAL, [REAL] + args)
"""


class Failed(errors.DomainError):
    """A case's expectation does not hold."""


def expect(condition: bool, message: str) -> None:
    if not condition:
        raise Failed(message)


def gone(pid: int) -> bool:
    """Whether pid has exited, a zombie counting as exited; waits up to 10 s."""
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        state = subprocess.run(
            ["ps", "-o", "stat=", "-p", str(pid)], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
        ).stdout.strip()
        if not state or state.startswith("Z"):
            return True
        time.sleep(0.05)
    return False


def kill_group(pid: int) -> None:
    try:
        os.killpg(pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


class Run:
    """One helper process, in its own session, with stdout and stderr in files."""

    def __init__(self, case, script, args, extra_env, cwd):
        case.runs += 1
        stem = case.base / f"run{case.runs}"
        self.out_path = Path(f"{stem}.out")
        self.err_path = Path(f"{stem}.err")
        env = dict(case.env)
        env.update(extra_env or {})
        with open(self.out_path, "wb") as out, open(self.err_path, "wb") as err:
            self.proc = subprocess.Popen(
                ["bash", str(script), *args],
                cwd=cwd or case.repo,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=out,
                stderr=err,
                start_new_session=True,
            )
        self.started = time.monotonic()
        case.started.append(self)

    def alive(self) -> bool:
        return self.proc.poll() is None

    def finish(self, timeout=WAIT) -> tuple:
        try:
            code = self.proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired as exc:
            kill_group(self.proc.pid)
            self.proc.wait()
            raise Failed(f"the helper did not finish within {timeout} s") from exc
        return code, self.out_path.read_bytes(), self.err_path.read_bytes()


class Case:
    """A scratch repository with linear commits c[0] to c[5], stubs and a control directory."""

    def __init__(self, base: Path, stubs: Path):
        self.base = base
        self.repo = base / "repo"
        self.ctl = base / "ctl"
        self.stubs = stubs
        self.runs = 0
        self.started = []
        self.held = []
        home = base / "home"
        tmp = base / "tmp"
        for directory in (self.repo, self.ctl, home, tmp):
            directory.mkdir(parents=True)
        env = {
            k: v
            for k, v in os.environ.items()
            if not k.startswith(
                ("GIT_", "MSW_GATE_SELECT_", "MSW_RUNNER_AT_BASE_", "CARGO_", "MSW_TOKEN", "MSW_BIN_DIR")
            )
        }
        # No real cargo-sweep: the cargo sweep cases put the stub's directory on PATH themselves.
        path = [
            entry
            for entry in os.environ.get("PATH", "").split(os.pathsep)
            if not os.access(os.path.join(entry or ".", "cargo-sweep"), os.X_OK)
        ]
        env.update(
            PATH=os.pathsep.join([str(self.stubs), *path]),
            HOME=str(home),
            TMPDIR=str(tmp),
            XDG_CONFIG_HOME=str(home / ".config"),
            XDG_CACHE_HOME=str(home / ".cache"),
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_EDITOR="true",
            PYTHONDONTWRITEBYTECODE="1",
            GIT_AUTHOR_NAME="Self Test",
            GIT_AUTHOR_EMAIL="selftest@example.invalid",
            GIT_AUTHOR_DATE="2026-01-01T00:00:00Z",
            GIT_COMMITTER_NAME="Self Test",
            GIT_COMMITTER_EMAIL="selftest@example.invalid",
            GIT_COMMITTER_DATE="2026-01-01T00:00:00Z",
            GATE_SELECT_STUB_DIR=str(self.ctl),
        )
        self.env = env
        self.git("init", "-q", "-b", "trunk")
        self.write(".gitignore", "/build/\n")
        self.write("sub/keep", "kept\n")
        self.c = []
        for n in range(6):
            self.write("file.txt", f"{n}\n")
            self.git("add", ".gitignore", "sub/keep", "file.txt")
            self.git("commit", "-q", "-m", f"c{n}")
            self.c.append(self.head())
        self.root = self.repo / "build" / "runner-at-base"

    def write(self, name: str, text: str) -> None:
        path = self.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def git(self, *args, cwd=None) -> str:
        proc = subprocess.run(
            ["git", *args],
            cwd=cwd or self.repo,
            env=self.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        if proc.returncode != 0:
            raise Failed(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
        return proc.stdout

    def head(self) -> str:
        return self.git("rev-parse", "HEAD").strip()

    def start(self, *args, extra_env=None, cwd=None, script=HELPER) -> Run:
        return Run(self, script, args, extra_env, cwd)

    def runner(self, *args, extra_env=None, cwd=None) -> Run:
        """runner-at-base.sh started directly, with ARGS as its whole command line."""
        return self.start(*args, extra_env=extra_env, cwd=cwd, script=RUNNER)

    def helper(self, *args, extra_env=None, cwd=None) -> tuple:
        return self.start(*args, extra_env=extra_env, cwd=cwd).finish()

    def select(self, commit: str, *rest, extra_env=None) -> Run:
        return self.start("--protocol", "1", "--base", commit, "--head", commit, *rest, extra_env=extra_env)

    def control(self, leaf: str, text: str) -> None:
        (self.ctl / leaf).write_text(text)

    def release(self, stub: str, call: int) -> None:
        self.control(f"{stub}.release.{call}", "")

    def calls(self, stub: str) -> int:
        path = self.ctl / f"{stub}.count"
        return len(path.read_text().splitlines()) if path.exists() else 0

    def pid(self, stub: str, kind: str, call: int) -> int:
        return int((self.ctl / f"{stub}.{kind}.{call}").read_text())

    def wait_for(self, leaf: str, run: Run) -> None:
        """Handshake: wait for the control file leaf, failing as soon as run exits."""
        path = self.ctl / leaf
        deadline = time.monotonic() + WAIT
        while not path.exists():
            if not run.alive():
                raise Failed(f"the helper exited before {leaf}: {run.err_path.read_text()!r}")
            if time.monotonic() > deadline:
                raise Failed(f"no {leaf} within {WAIT} s")
            time.sleep(0.01)

    def hold(self, name: str, mode: str = "ex"):
        """Hold locks/<name> from this process, exclusive (`ex`) or shared (`sh`), until the case
        ends or the returned handle is closed."""
        (self.root / "locks").mkdir(parents=True, exist_ok=True)
        handle = open(self.root / "locks" / name, "a")
        fcntl.flock(handle, fcntl.LOCK_EX if mode == "ex" else fcntl.LOCK_SH)
        self.held.append(handle)
        return handle

    def work_branch(self) -> str:
        """The work branch, as project-setup.py beside the helper reads it."""
        proc = subprocess.run(
            [sys.executable, "-I", str(HERE / "project-setup.py"), "work-branch"],
            env=self.env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        if proc.returncode != 0:
            raise Failed(f"project-setup.py work-branch failed: {proc.stderr.strip()}")
        return proc.stdout.strip()

    def sweeping(self) -> dict:
        """The extra environment that puts a cargo-sweep on PATH, so the helper sweeps each build."""
        return {"PATH": f"{self.stubs.parent / 'sweep'}{os.pathsep}{self.env['PATH']}"}

    def with_xtask(self) -> str:
        """A new commit on HEAD that adds an xtask/ member; its id."""
        self.write("xtask/Cargo.toml", '[package]\nname = "xtask"\n')
        self.git("add", "xtask/Cargo.toml")
        self.git("commit", "-q", "-m", "adds xtask")
        return self.head()

    def order(self) -> list:
        path = self.ctl / "order.log"
        return path.read_text().splitlines() if path.exists() else []

    def mb(self, commit: str) -> Path:
        return self.root / commit

    def worktrees(self) -> str:
        return self.git("worktree", "list", "--porcelain")

    def cleanup(self) -> None:
        for run in self.started:
            kill_group(run.proc.pid)
            run.proc.wait()
        for path in self.ctl.glob("*.pid.*"):
            kill_group(int(path.read_text()))
        for path in self.ctl.glob("*.grandchild.*"):
            try:
                os.kill(int(path.read_text()), signal.SIGKILL)
            except (ProcessLookupError, PermissionError):
                pass
        for handle in self.held:
            handle.close()


def expect_tool(f: Case, out: bytes, commit: str, args, cwd=None, tool="gate-select") -> None:
    where = os.path.realpath(cwd or f.repo)
    # gate-select.sh names the caller's directory as the job's worktree
    worktree = ["--worktree", where] if tool == "gate-select" else []
    argv = json.dumps(["tool", tool, *worktree, *args])
    source = f.git("show", f"{commit}:file.txt").strip()
    expected = f"commit={commit}\nsource={source}\ncwd={where}\nargs={argv}\n".encode()
    expect(out == expected, f"tool stdout {out!r}, expected {expected!r}")


def case_protocol(f: Case) -> None:
    code, out, err = f.helper("--protocol")
    expect((code, out, err) == (0, b"1 2\n", b""), f"--protocol gave {code}, {out!r}, {err!r}")


def case_unknown_protocol(f: Case) -> None:
    code, out, _ = f.helper("--protocol", "3", "--base", f.c[1])
    expect((code, out) == (3, b""), f"--protocol 3 gave {code}, {out!r}")
    expect(f.calls("cargo") == 0, "an unknown protocol built")


def stub_output(out: bytes) -> dict:
    """The stub tool's lines as {key: value}, with `args` read as JSON."""
    lines = dict(line.split("=", 1) for line in out.decode().splitlines())
    lines["args"] = json.loads(lines["args"])
    return lines


def protocol_2(f: Case, *args) -> dict:
    """gate-select.sh --protocol 2 ARGS, which must succeed; the stub tool's output."""
    code, out, err = f.helper("--protocol", "2", *args)
    expect(code == 0, f"--protocol 2 {list(args)} exited {code}: {err!r}")
    return stub_output(out)


def gate_select_args(f: Case, argv: list) -> list:
    """argv with the `--worktree` value gate-select.sh passes resolved, so it compares to the repository."""
    if argv[2:3] == ["--worktree"] and len(argv) > 3:
        return argv[:3] + [os.path.realpath(argv[3])] + argv[4:]
    return argv


def expect_checkout(f: Case, got: dict, commit: str, args) -> None:
    """The tool got ARGS and then `--checkout` with the merge base's src, at commit and clean."""
    src = f.mb(commit) / "src"
    expect(got["commit"] == commit, f"built at {got['commit']}, expected {commit}")
    argv = gate_select_args(f, got["args"])
    where = os.path.realpath(f.repo)
    expect(argv[:-1] == ["tool", "gate-select", "--worktree", where, *args, "--checkout"], f"tool arguments {argv}")
    expect(os.path.realpath(argv[-1]) == os.path.realpath(src), f"--checkout {argv[-1]}, expected {src}")
    expect(f.git("rev-parse", "HEAD", cwd=src).strip() == commit, "the checkout is not at the merge base")
    status = f.git("status", "--porcelain", "--untracked-files=normal", cwd=src)
    expect(status == "", f"the checkout is not clean: {status!r}")


def case_protocol_2_checkout(f: Case) -> None:
    commit = f.c[3]
    args = ["--base", commit, "--head", commit]
    expect_checkout(f, protocol_2(f, *args), commit, args)
    code, out, err = f.helper("--protocol", "1", *args)
    expect(code == 0, f"--protocol 1 exited {code}: {err!r}")
    got = gate_select_args(f, stub_output(out)["args"])
    where = os.path.realpath(f.repo)
    expect(got == ["tool", "gate-select", "--worktree", where, *args], "protocol 1 passed more than ARGS")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def case_protocol_2_cache_flags(f: Case) -> None:
    cache = str(f.base / "cache")
    for args in (
        ["--cache", cache, "--base", f.c[2], "--head", f.c[4]],
        ["--no-cache", "--base", f.c[2], "--head", f.c[4]],
        ["--base", f.c[2], "--no-cache", "--head", f.c[4], "--cache", cache],
    ):
        expect_checkout(f, protocol_2(f, *args), f.c[2], args)
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def case_protocol_2_readds_src(f: Case) -> None:
    commit = f.c[5]
    args = ["--base", commit, "--head", commit]
    src = f.mb(commit) / "src"
    expect_checkout(f, protocol_2(f, *args), commit, args)
    spoils = (
        ("an untracked file", lambda: (src / "untracked.txt").write_text("new\n")),
        ("a modified tracked file", lambda: (src / "file.txt").write_text("modified\n")),
        ("no worktree", lambda: f.git("worktree", "remove", "--force", str(src))),
    )
    for what, spoil in spoils:
        spoil()
        expect_checkout(f, protocol_2(f, *args), commit, args)
        expect(not (src / "untracked.txt").exists(), f"src with {what} was reused")
    expect((f.calls("cargo"), f.calls("rustup")) == (1, 1), "an installed binary was built again")


def case_protocol_2_src_never_clean(f: Case) -> None:
    # A post-checkout hook leaves an untracked file in every worktree git adds, so src is never
    # clean however often the helper adds it again.
    hook = f.repo / ".git" / "hooks" / "post-checkout"
    hook.parent.mkdir(parents=True, exist_ok=True)
    hook.write_text("#!/bin/sh\necho dirty > untracked.txt\n")
    hook.chmod(0o755)
    commit = f.c[5]
    code, out, err = f.helper("--protocol", "2", "--base", commit, "--head", commit)
    expect(code == 2 and out == b"", f"a src never clean gave {code}, {out!r}")
    last = err.splitlines()[-1] if err else b""
    expected = f"runner-at-base.sh: src not clean at {commit}, ".encode()
    expect(last.startswith(expected), f"stderr: {err!r}")
    expect(b"was removed" not in err, f"a src never clean was reported as a removed binary: {err!r}")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds, expected one")


def case_nested_protocol_2(f: Case) -> None:
    commit = f.c[5]
    args = ["--base", commit, "--head", commit]
    code, _, err = f.runner(*args, "some-tool").finish()
    expect(code == 0, f"the installing run exited {code}: {err!r}")
    src = f.mb(commit) / "src"
    (src / "untracked.txt").write_text("new\n")
    nest = {"GATE_SELECT_STUB_TOOL_NEST": str(HELPER)}
    before = f.calls("tool")
    code, out, err = f.runner(*args, "--checkout", "gate-launch", "--worktree", ".", *args, extra_env=nest).finish()
    expect(code == 0, f"the outer run exited {code}: {err!r}")
    got = stub_output(out)
    outer = got["args"]
    expected = ["tool", "gate-launch", "--worktree", ".", *args, "--checkout"]
    expect(outer[:-1] == expected, f"outer tool arguments {outer}")
    expect(got["nested_exit"] == "0", f"the nested helper exited {got['nested_exit']}: {err!r}")
    expect_checkout(f, stub_output(json.loads(got["nested"]).encode()), commit, args)
    calls = f.calls("tool") - before
    expect(calls == 2, f"the outer run called the stub tool {calls} times, expected two: one nested call")
    expect(not (src / "untracked.txt").exists(), "the outer --checkout run kept the untracked file")
    expect((f.calls("cargo"), f.calls("rustup")) == (1, 1), "an installed binary was built again")


def case_refusals(f: Case) -> None:
    for args in ((), ("--base", f.c[1]), ("--protocol", "1"), ("--protocol", "1", "--head", f.c[1])):
        code, out, err = f.helper(*args)
        expect(code == 2 and out == b"", f"{args} gave {code}, {out!r}")
        expect(err.startswith(b"gate-select.sh: ") and err.count(b"\n") == 1, f"{args}: stderr {err!r}")
    code, _, _ = f.helper("--protocol", "1", "--base", f.c[1], extra_env={"MSW_RUNNER_AT_BASE_BACKSTOP": "soon"})
    expect(code == 2, f"a non-numeric backstop gave {code}")


def case_passthrough(f: Case) -> None:
    sub = f.repo / "sub"
    args = ["--base", f.c[2], "--head", "HEAD", "--tree", f.c[5], "--all"]
    code, out, _ = f.helper("--protocol", "1", *args, cwd=sub)
    expect(code == 0, f"first run exited {code}")
    expect_tool(f, out, f.c[2], args, cwd=sub)
    f.control("tool.exit", "5")
    code, out, err = f.helper("--protocol", "1", *args, cwd=sub)
    expect(code == 5, f"the tool's exit code 5 came back as {code}")
    expect_tool(f, out, f.c[2], args, cwd=sub)
    expect(err == b"stub tool stderr\n", f"stderr on an installed-binary run: {err!r}")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def case_onnxruntime(f: Case) -> None:
    f.write(".cargo/config.toml", '[env]\nORT_LIB_LOCATION = { value = "build/ort/1.28.0", relative = true }\n')
    f.git("add", ".cargo/config.toml")
    f.git("commit", "-q", "-m", "links onnxruntime")
    commit = f.head()
    f.write("build/ort/copied.txt", "from the main checkout\n")
    worktree = os.path.realpath(f.repo)
    code, out, err = f.runner(
        "--base", commit, "--head", commit, "--checkout", "gate-select", "--worktree", worktree
    ).finish()
    expect(code == 0, f"the run exited {code}: {err!r}")
    src = f.mb(commit) / "src"
    expect_tool(f, out, commit, ["--checkout", str(src)])
    calls = (f.ctl / "cargo.count").read_text().splitlines()
    expected = ["xtask ort-fetch --cargo-config .cargo/config.toml", "build --locked -p mintswarm-runner"]
    expect(calls == expected, f"cargo calls {calls}, expected {expected}")
    seen = (f.ctl / "ort.seen").read_text()
    expect(seen == "from the main checkout\n", f"ort-fetch saw {seen!r} in build/ort")
    status = f.git("status", "--porcelain", "--untracked-files=normal", cwd=src)
    expect(status == "", f"src is not clean: {status!r}")


def case_sigkill_release(f: Case) -> None:
    f.control("cargo.block", "1")
    holder = f.select(f.c[3])
    f.wait_for("cargo.started.1", holder)
    waiter = f.select(f.c[3])
    expect(waiter.alive(), "the waiter did not wait for the holder")
    holder.proc.send_signal(signal.SIGKILL)
    holder.proc.wait()
    kill_group(holder.proc.pid)
    kill_group(f.pid("cargo", "pid", 1))
    code, out, err = waiter.finish()
    expect(code == 0, f"the waiter exited {code} after the holder died: {err!r}")
    expect_tool(f, out, f.c[3], ["--base", f.c[3], "--head", f.c[3]])
    expect(f.calls("cargo") == 2, f"{f.calls('cargo')} builds, expected the waiter's own")


def case_take_turns(f: Case) -> None:
    f.control("cargo.block", "1")
    first = f.select(f.c[3])
    f.wait_for("cargo.started.1", first)
    second = f.select(f.c[3])
    expect(second.alive(), "the second acquirer did not wait")
    f.release("cargo", 1)
    for run in (first, second):
        code, out, err = run.finish()
        expect(code == 0, f"an acquirer exited {code}: {err!r}")
        expect_tool(f, out, f.c[3], ["--base", f.c[3], "--head", f.c[3]])
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def case_two_merge_bases(f: Case) -> None:
    # The second build waits until the first run's tool is running, and that tool stays blocked,
    # holding its merge base's lock shared, until the second run has finished: pruning keeps one
    # merge base, so a run that pruned the other while that one sat between its exclusive and
    # shared locks would make it build a third time.
    f.control("cargo.block", "1 2")
    first = f.select(f.c[1], extra_env={"GATE_SELECT_STUB_TOOL_BLOCK": "1"})
    f.wait_for("cargo.started.1", first)
    second = f.select(f.c[2])
    f.wait_for("rustup.started.2", second)
    f.release("cargo", 1)
    f.wait_for("tool.started", first)
    f.wait_for("cargo.started.2", second)
    f.release("cargo", 2)
    for run, commit in ((second, f.c[2]), (first, f.c[1])):
        code, out, err = run.finish()
        expect(code == 0, f"the build of {commit} exited {code}: {err!r}")
        expect_tool(f, out, commit, ["--base", commit, "--head", commit])
        expect((f.mb(commit) / "mintswarm-runner").is_file(), f"no binary installed for {commit}")
        f.control("tool.release", "")
    expect(f.calls("cargo") == 2, f"{f.calls('cargo')} builds for two merge bases")
    prior = (f.ctl / "cargo.prior.2").read_text()
    expect(prior == "released", "the second build started before the first released the target lock")


def case_backstop(f: Case) -> None:
    f.control("cargo.block", "1")
    holder = f.select(f.c[3])
    f.wait_for("cargo.started.1", holder)
    waiter = f.select(f.c[3], extra_env={"MSW_RUNNER_AT_BASE_BACKSTOP": "3"})
    code, out, err = waiter.finish()
    elapsed = time.monotonic() - waiter.started
    expect(holder.alive(), "the holder ended before the waiter")
    expect(code == 2 and out == b"", f"the waiter gave {code}, {out!r}")
    expect(elapsed >= 2.9, f"the waiter gave up after {elapsed:.1f} s, before the 3 s backstop")
    expect(b"gave up waiting for the lock" in err, f"the waiter's stderr: {err!r}")
    f.release("cargo", 1)
    code, _, err = holder.finish()
    expect(code == 0, f"the holder exited {code}: {err!r}")


def prune_layout(f: Case) -> None:
    """Merge bases c1 to c4 installed by hand, with last-used times or none (c4)."""
    now = time.time()
    for commit, age in ((f.c[1], 100), (f.c[2], 400), (f.c[3], 300), (f.c[4], None)):
        directory = f.mb(commit)
        directory.mkdir(parents=True)
        (directory / "mintswarm-runner").write_text("stale\n")
        if age is not None:
            (directory / "last-used").write_text("")
            os.utime(directory / "last-used", (now - age, now - age))
    f.git("worktree", "add", "-q", "--detach", str(f.mb(f.c[2]) / "src"), f.c[2])
    (f.root / "locks").mkdir(exist_ok=True)
    (f.root / "locks" / f.c[2]).write_text("")
    (f.root / "not-a-commit").mkdir()
    (f.root / f"{f.c[1]}.sh").write_text("# a launcher copy\n")


def expect_kept(f: Case, kept, removed) -> None:
    for commit in kept:
        expect(f.mb(commit).is_dir(), f"pruning removed {commit}")
    for commit in removed:
        expect(not f.mb(commit).exists(), f"pruning kept {commit}")
    expect((f.root / "not-a-commit").is_dir(), "pruning removed a directory not named by a commit")
    expect((f.root / f"{f.c[1]}.sh").is_file(), "pruning removed a launcher copy")
    expect((f.root / "locks" / f.c[2]).is_file(), "pruning deleted a lock file")
    expect(str(f.mb(f.c[2]) / "src") not in f.worktrees(), "a pruned worktree is still registered")


def case_prune_keeps_one(f: Case) -> None:
    prune_layout(f)
    code, _, err = f.select(f.c[5]).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_kept(f, [f.c[5]], [f.c[1], f.c[2], f.c[3], f.c[4]])


def case_prune_skips_held(f: Case) -> None:
    prune_layout(f)
    f.hold(f.c[4])
    code, _, err = f.select(f.c[5]).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_kept(f, [f.c[5], f.c[4]], [f.c[1], f.c[2], f.c[3]])


def capped(f: Case, stub: str, variable: str) -> tuple:
    f.control(f"{stub}.block", "1")
    f.control(f"{stub}.grandchild", "1")
    run = f.select(f.c[2], extra_env={variable: "2"})
    code, out, err = run.finish()
    elapsed = time.monotonic() - run.started
    expect(code == 2 and out == b"", f"a {stub} past its cap gave {code}, {out!r}")
    expect(b"cap" in err, f"stderr after the {stub} cap: {err!r}")
    expect(elapsed < 30, f"the {stub} cap took {elapsed:.1f} s")
    expect(gone(f.pid(stub, "pid", 1)), f"stub {stub} outlived its cap")
    expect(gone(f.pid(stub, "grandchild", 1)), f"the grandchild of stub {stub} outlived its cap")
    return code, err


def case_rustup_cap(f: Case) -> None:
    capped(f, "rustup", "MSW_RUNNER_AT_BASE_RUSTUP_CAP")
    expect(f.calls("cargo") == 0, "the helper built after rustup hit its cap")


def case_cargo_cap(f: Case) -> None:
    capped(f, "cargo", "MSW_RUNNER_AT_BASE_BUILD_CAP")
    expect(not (f.mb(f.c[2]) / "src").exists(), "a timed-out build kept src")
    expect(not (f.mb(f.c[2]) / "mintswarm-runner").exists(), "a timed-out build installed a binary")


def case_interrupted_install(f: Case) -> None:
    f.control("cargo.block", "1")
    run = f.select(f.c[2])
    f.wait_for("cargo.started.1", run)
    run.proc.send_signal(signal.SIGKILL)
    run.proc.wait()
    kill_group(run.proc.pid)
    kill_group(f.pid("cargo", "pid", 1))
    expect(gone(f.pid("cargo", "pid", 1)), "the interrupted build's stub cargo survived")
    binary = f.mb(f.c[2]) / "mintswarm-runner"
    expect(not binary.exists(), "an interrupted install left a mintswarm-runner")
    stray = f.mb(f.c[2]) / "mintswarm-runner.tmp.99999"
    stray.write_text("partial")
    code, out, err = f.select(f.c[2]).finish()
    expect(code == 0, f"the run after a stray temporary file exited {code}: {err!r}")
    expect_tool(f, out, f.c[2], ["--base", f.c[2], "--head", f.c[2]])
    expect(binary.is_file(), "no binary installed after the interruption")
    expect(not stray.exists(), "the install kept a stray temporary copy")
    leftovers = sorted(p.name for p in f.mb(f.c[2]).glob("mintswarm-runner.tmp.*"))
    expect(not leftovers, f"temporary copies left after the install: {leftovers}")


def case_killed_wrapper(f: Case) -> None:
    f.control("cargo.block", "1")
    f.control("cargo.grandchild", "1")
    run = f.select(f.c[2])
    f.wait_for("cargo.started.1", run)
    kill_group(run.proc.pid)
    run.proc.wait()
    expect(gone(f.pid("cargo", "pid", 1)), "stub cargo outlived the killed helper")
    expect(gone(f.pid("cargo", "grandchild", 1)), "the grandchild of stub cargo outlived the killed helper")


def case_killed_wrapper_alone(f: Case) -> None:
    """Only the bounded() wrapper is signalled, as soon as its child starts."""
    f.control("cargo.block", "1 2")
    f.control("cargo.grandchild", "1 2")
    for call, (commit, number) in enumerate(((f.c[2], signal.SIGKILL), (f.c[3], signal.SIGTERM)), 1):
        run = f.select(commit)
        f.wait_for(f"cargo.started.{call}", run)
        os.kill(f.pid("cargo", "parent", call), number)
        code, out, err = run.finish()
        what = f"after {signal.Signals(number).name} to the wrapper"
        expect(code == 2 and out == b"", f"the helper gave {code}, {out!r} {what}")
        expect(gone(f.pid("cargo", "pid", call)), f"stub cargo outlived its wrapper {what}")
        expect(gone(f.pid("cargo", "grandchild", call)), f"the grandchild of stub cargo survived {what}")
        expect(not (f.mb(commit) / "mintswarm-runner").exists(), f"a binary was installed {what}")


def rebuilt_src(f: Case, spoil) -> None:
    """Install c[5], spoil its src with spoil(src), remove the binary, and expect src re-added."""
    commit = f.c[5]
    code, _, err = f.select(commit).finish()
    expect(code == 0, f"the first run exited {code}: {err!r}")
    src = f.mb(commit) / "src"
    (f.mb(commit) / "mintswarm-runner").unlink()
    spoil(src)
    (src / "marker").write_text("from before\n")
    code, out, err = f.select(commit).finish()
    expect(code == 0, f"the run after spoiling src exited {code}: {err!r}")
    expect_tool(f, out, commit, ["--base", commit, "--head", commit])
    expect(not (src / "marker").exists(), "src was reused, not added again")
    expect(f.git("rev-parse", "HEAD", cwd=src).strip() == commit, "the re-added src is not at the merge base")
    toplevel = f.git("rev-parse", "--show-toplevel", cwd=src).strip()
    expect(os.path.realpath(toplevel) == os.path.realpath(src), "the re-added src is not its own worktree")
    expect(f.git("status", "--porcelain", "--untracked-files=no", cwd=src) == "", "the re-added src is modified")
    expect(f.calls("cargo") == 2, f"{f.calls('cargo')} builds, expected two")


def case_src_wrong_commit(f: Case) -> None:
    rebuilt_src(f, lambda src: f.git("checkout", "-q", "--detach", f.c[1], cwd=src))


def case_src_modified(f: Case) -> None:
    rebuilt_src(f, lambda src: (src / "file.txt").write_text("modified\n"))


def case_src_not_worktree(f: Case) -> None:
    def spoil(src: Path) -> None:
        f.git("worktree", "remove", "--force", str(src))
        src.mkdir()

    expect(f.head() == f.c[5], "the scratch repository is not at the merge base")
    rebuilt_src(f, spoil)


def case_failed_build_removes_src(f: Case) -> None:
    f.control("cargo.exit", "1")
    code, out, err = f.select(f.c[2]).finish()
    expect(code == 2 and out == b"", f"a failed build gave {code}, {out!r}")
    expect(err.endswith(b"\n") and err.splitlines()[-1].startswith(b"runner-at-base.sh: "), f"stderr: {err!r}")
    src = f.mb(f.c[2]) / "src"
    expect(not src.exists(), "a failed build kept src")
    expect(str(src) not in f.worktrees(), "a failed build kept src registered")
    expect(not (f.mb(f.c[2]) / "mintswarm-runner").exists(), "a failed build installed a binary")


def case_reuse_binary(f: Case) -> None:
    for _ in range(2):
        code, out, err = f.select(f.c[4]).finish()
        expect(code == 0, f"a run exited {code}: {err!r}")
        expect_tool(f, out, f.c[4], ["--base", f.c[4], "--head", f.c[4]])
    expect((f.calls("cargo"), f.calls("rustup")) == (1, 1), "an installed binary was built again")


def case_merge_base_refusals(f: Case) -> None:
    f.git("checkout", "-q", "-b", "x", f.c[5])
    f.write("x.txt", "x\n")
    f.git("add", "x.txt")
    f.git("commit", "-q", "-m", "x")
    a = f.head()
    f.git("checkout", "-q", "-b", "y", f.c[5])
    f.write("y.txt", "y\n")
    f.git("add", "y.txt")
    f.git("commit", "-q", "-m", "y")
    b = f.head()
    f.git("checkout", "-q", "x")
    f.git("merge", "-q", "--no-ff", "-m", "m1", "y")
    m1 = f.head()
    f.git("checkout", "-q", "y")
    f.git("merge", "-q", "--no-ff", "-m", "m2", a)
    m2 = f.head()
    bases = sorted(f.git("merge-base", "--all", m1, m2).split())
    expect(bases == sorted([a, b]), "the fixture does not have two merge bases")
    tree = f.git("rev-parse", f"{f.c[0]}^{{tree}}").strip()
    orphan = f.git("commit-tree", tree, "-m", "orphan").strip()
    for base, head in ((m1, m2), (orphan, f.c[5])):
        code, out, err = f.helper("--protocol", "1", "--base", base, "--head", head)
        expect(code == 2 and out == b"", f"{base}..{head} gave {code}, {out!r}")
        expect(err.startswith(b"runner-at-base.sh: ") and err.count(b"\n") == 1, f"stderr: {err!r}")
    expect(f.calls("cargo") == 0, "the helper built without a single merge base")


def case_writes_under_build(f: Case) -> None:
    run_dir = str(f.base)
    for key in ("HOME", "TMPDIR"):
        expect(f.env[key].startswith(run_dir), f"{key} is outside the case directory")
    expect(str(f.base.resolve()).startswith(str((SOURCE / "build").resolve())), "the case is outside build/")
    code, _, err = f.select(f.c[3]).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect(
        (f.root / "locks" / f.c[3]).is_file() and (f.root / "target" / "mintswarm-runner").is_dir(),
        "the layout is not under build/",
    )


def case_any_tool(f: Case) -> None:
    args = ["one", "--flag", "two", ""]
    f.control("tool.exit", "5")
    code, out, err = f.runner("--base", f.c[2], "--head", f.c[4], "some-tool", *args).finish()
    expect(code == 5, f"the tool's exit code 5 came back as {code}: {err!r}")
    expect_tool(f, out, f.c[2], args, tool="some-tool")


def case_head_only_change(f: Case) -> None:
    work = f.work_branch()
    fork = f.c[5]
    f.git("update-ref", f"refs/remotes/origin/{work}", fork)
    f.git("checkout", "-q", "-b", "topic", fork)
    f.write("file.txt", "changed only on HEAD\n")
    f.git("add", "file.txt")
    f.git("commit", "-q", "-m", "head only")
    head = f.head()
    code, out, err = f.runner("some-tool", "--x").finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_tool(f, out, fork, ["--x"], tool="some-tool")
    expect(b"changed only on HEAD" not in out, "the binary was built with the change on HEAD")
    expect(not f.mb(head).exists(), "the helper made a directory for the HEAD commit")
    expect(sorted(p.name for p in f.root.iterdir() if len(p.name) >= 40) == [fork], "a merge base other than the fork")


def case_explicit_base(f: Case) -> None:
    f.git("update-ref", f"refs/remotes/origin/{f.work_branch()}", f.c[5])
    code, out, err = f.runner("--base", f.c[2], "some-tool").finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_tool(f, out, f.c[2], [], tool="some-tool")
    expect(not f.mb(f.c[5]).exists(), "--base did not override origin/<work branch>")


def case_work_dir(f: Case) -> None:
    args = ["--worktree", ".", "x"]
    for given, expected in (
        ([], []),
        (["--work-dir", "work dir"], ["--work-dir", "work dir"]),
        (["--work-dir", "tool"], ["--work-dir", "tool"]),
    ):
        code, out, err = f.runner("--base", f.c[2], *given, "--head", f.c[4], "some-tool", *args).finish()
        expect(code == 0, f"{given}: the helper exited {code}: {err!r}")
        got = stub_output(out)["args"]
        expect(got == [*expected, "tool", "some-tool", *args], f"{given}: the runner got {got}")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def case_runner_refusals(f: Case) -> None:
    cases = (
        ((), {}),
        (("--base",), {}),
        (("--base", f.c[1], "--head"), {}),
        (("--base", f.c[1], "--work-dir"), {}),
        (("--base", f.c[1], "--work-dir", "", "some-tool"), {}),
        (("--base", f.c[1], "--work-dir", "a", "--work-dir", "b", "some-tool"), {}),
        (("--frob", f.c[1], "some-tool"), {}),
        (("some-tool",), {}),
        (("--base", f.c[1], "some-tool"), {"MSW_RUNNER_AT_BASE_BACKSTOP": "soon"}),
    )
    for args, env in cases:
        code, out, err = f.runner(*args, extra_env=env).finish()
        expect(code == 2 and out == b"", f"{args} {env} gave {code}, {out!r}")
        expect(err.startswith(b"runner-at-base.sh: ") and err.count(b"\n") == 1, f"{args} {env}: stderr {err!r}")
    expect((f.calls("cargo"), f.calls("rustup")) == (0, 0), "a refused run built")


def case_shared_run(f: Case) -> None:
    args = ("--base", f.c[3], "--head", f.c[3], "some-tool")
    code, _, err = f.runner(*args).finish()
    expect(code == 0, f"the installing run exited {code}: {err!r}")
    first = f.runner(*args, extra_env={"GATE_SELECT_STUB_TOOL_BLOCK": "1"})
    f.wait_for("tool.started", first)
    code, out, err = f.runner(*args).finish()
    expect(code == 0, f"the second run exited {code}: {err!r}")
    expect_tool(f, out, f.c[3], [], tool="some-tool")
    expect(first.alive(), "the first run's tool ended before the second run")
    f.control("tool.release", "")
    code, out, err = first.finish()
    expect(code == 0, f"the first run exited {code}: {err!r}")
    expect_tool(f, out, f.c[3], [], tool="some-tool")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def waits_exclusive(run: Run) -> bool:
    """Whether a child of run is a lock process waiting in `ex` mode."""
    table = subprocess.run(["ps", "-A", "-o", "pid=,ppid="], stdout=subprocess.PIPE, text=True).stdout
    for line in table.splitlines():
        fields = line.split()
        if len(fields) != 2 or fields[1] != str(run.proc.pid):
            continue
        args = subprocess.run(
            ["ps", "-ww", "-o", "args=", "-p", fields[0]], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True
        ).stdout.split()
        if args and args[-1] == "ex" and "fcntl.flock(fd," in " ".join(args):
            return True
    return False


def case_concurrent_build(f: Case) -> None:
    handle = f.hold(f.c[3], "sh")
    args = ("--base", f.c[3], "--head", f.c[3], "some-tool")
    runs = [f.runner(*args), f.runner(*args)]
    deadline = time.monotonic() + WAIT
    while not all(waits_exclusive(run) for run in runs):
        for run in runs:
            if not run.alive():
                raise Failed(f"a run exited before waiting for the exclusive lock: {run.err_path.read_text()!r}")
        if time.monotonic() > deadline:
            raise Failed(f"the runs did not both wait for the exclusive lock within {WAIT} s")
        time.sleep(0.05)
    expect(f.calls("cargo") == 0, "a run built while the lock was held shared")
    handle.close()
    for run in runs:
        code, out, err = run.finish()
        expect(code == 0, f"a run exited {code}: {err!r}")
        expect_tool(f, out, f.c[3], [], tool="some-tool")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")


def case_prune_skips_shared(f: Case) -> None:
    prune_layout(f)
    f.hold(f.c[4], "sh")
    code, _, err = f.select(f.c[5]).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_kept(f, [f.c[5], f.c[4]], [f.c[1], f.c[2], f.c[3]])


def pruned_in_gap(f: Case, limit: int) -> tuple:
    """A run of c3 whose binary a concurrent pruning removes after each of its first limit builds."""
    f.control("prune.limit", str(limit))
    env = {
        "PATH": f"{f.stubs.parent / 'shim'}{os.pathsep}{f.env['PATH']}",
        "GATE_SELECT_STUB_PRUNE_ROOT": str(f.root),
    }
    code, out, err = f.runner("--base", f.c[3], "--head", f.c[3], "some-tool", extra_env=env).finish()
    pruned = len((f.ctl / "prune.count").read_text().splitlines()) if (f.ctl / "prune.count").exists() else 0
    return code, out, err, pruned


def case_prune_in_gap(f: Case) -> None:
    code, out, err, pruned = pruned_in_gap(f, 1)
    expect(pruned == 1, f"{pruned} prunings in the gap after the build")
    expect(code == 0, f"the run pruned once in the gap exited {code}: {err!r}")
    expect_tool(f, out, f.c[3], [], tool="some-tool")
    expect(f.calls("cargo") == 2, f"{f.calls('cargo')} builds when the first binary was pruned")
    expect((f.mb(f.c[3]) / "mintswarm-runner").is_file(), "no binary installed after the rebuild")


def case_prune_in_gap_bounded(f: Case) -> None:
    code, out, err, pruned = pruned_in_gap(f, 99)
    expect(code == 2 and out == b"", f"a run pruned after every build gave {code}, {out!r}")
    lines = err.splitlines()
    expect(err.endswith(b"\n") and lines[-1].startswith(b"runner-at-base.sh: "), f"stderr: {err!r}")
    expect(sum(line.startswith(b"runner-at-base.sh: ") for line in lines) == 1, f"stderr: {err!r}")
    expect(f.calls("cargo") == 3 and pruned == 3, f"{f.calls('cargo')} builds and {pruned} prunings")


def case_runner_writes_under_build(f: Case) -> None:
    run_dir = str(f.base)
    for key in ("HOME", "TMPDIR"):
        expect(f.env[key].startswith(run_dir), f"{key} is outside the case directory")
    code, _, err = f.runner("--base", f.c[3], "--head", f.c[3], "some-tool").finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect(
        sorted(p.name for p in (f.repo / "build").iterdir()) == ["runner-at-base"], "output beside build/runner-at-base"
    )
    for path in (f.root / "locks" / f.c[3], f.mb(f.c[3]) / "mintswarm-runner", f.mb(f.c[3]) / "last-used"):
        expect(path.is_file(), f"no {path.relative_to(f.repo)}")
    expect((f.root / "target" / "mintswarm-runner").is_dir(), "no runner target under build/runner-at-base")


def case_git_local_env(f: Case) -> None:
    # As under a pre-commit hook in a linked worktree: git's repository-local variables reach the
    # tool unchanged, and none of the helper's own commands, nor the build, uses them. The `=` in
    # the worktree's path, and so in the binary's, is never read as an assignment.
    linked = f.base / "linked=wt"
    f.git("worktree", "add", "-q", "--detach", str(linked), f.c[5])
    gitdir = f.git("rev-parse", "--absolute-git-dir", cwd=linked).strip()
    index = str(f.ctl / "hook-index")
    local = {"GIT_DIR": gitdir, "GIT_INDEX_FILE": index, "GIT_PREFIX": ""}
    commit = f.c[3]
    args = ("--base", commit, "--head", commit, "--checkout", "some-tool")
    for _ in range(2):
        code, out, err = f.runner(*args, extra_env=local, cwd=linked).finish()
        expect(code == 0, f"the helper exited {code}: {err!r}")
        expect(stub_output(out)["commit"] == commit, f"built at {stub_output(out)['commit']}, expected {commit}")
        seen = json.loads((f.ctl / "tool.env").read_text())
        expect(seen == local, f"the tool saw {seen}, expected {local}")
        expect(not os.path.exists(index), "the helper's own commands wrote the hook's index")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")
    src = f.mb(commit) / "src"
    expect(f.git("rev-parse", "HEAD", cwd=src).strip() == commit, "src is not at the merge base")
    expect(not (linked / "build").exists(), "the helper wrote under the linked worktree's build/")
    f.git("worktree", "remove", "--force", str(linked))


def case_linked_worktree_uses_main_checkout(f: Case) -> None:
    linked = f.base / "job-worktree"
    f.git("worktree", "add", "-q", "--detach", str(linked), f.c[5])
    commit = f.c[3]
    code, out, err = f.runner("--base", commit, "--head", commit, "some-tool", cwd=linked).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_tool(f, out, commit, [], cwd=linked, tool="some-tool")
    expect((f.mb(commit) / "mintswarm-runner").is_file(), "no binary under the main checkout's build/runner-at-base")
    expect((f.root / "target" / "mintswarm-runner").is_dir(), "no runner target under the main checkout")
    expect(not (linked / "build").exists(), "the helper created build/ under the linked worktree")
    f.git("worktree", "remove", "--force", str(linked))


def expect_no_stamp(src: Path) -> None:
    stamps = [str(p) for p in src.rglob("sweep.timestamp")]
    expect(not stamps, f"a cargo-sweep stamp in src: {stamps}")


def case_sweep_around_the_build(f: Case) -> None:
    commit = f.with_xtask()
    unit = f.root / "target" / "mintswarm-runner" / "debug" / ".fingerprint" / "u-1" / "lib-u"
    unit.parent.mkdir(parents=True)
    unit.write_text("fingerprint\n")
    old = time.time() - 100
    os.utime(unit, (old, old))
    code, out, err = f.runner("--base", commit, "--head", commit, "some-tool", extra_env=f.sweeping()).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_tool(f, out, commit, [], tool="some-tool")
    src = f.mb(commit) / "src"
    expected = [
        "stamp reset dir",
        f"build mintswarm-runner target={f.root}/target/mintswarm-runner",
        f"sweep --recursive --file {f.root}/cargo-sweep/mintswarm-runner {src}/xtask "
        f"target={f.root}/target/mintswarm-runner",
    ]
    expect(f.order() == expected, f"order {f.order()}, expected {expected}")
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds, the sweeps counted among them")
    status = f.git("status", "--porcelain", "--untracked-files=normal", cwd=src)
    expect(status == "", f"src is not clean: {status!r}")
    expect_no_stamp(src)


def case_sweep_first_build(f: Case) -> None:
    commit = f.with_xtask()
    code, _, err = f.runner("--base", commit, "--head", commit, "some-tool", extra_env=f.sweeping()).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    src = f.mb(commit) / "src"
    expected = [
        "stamp no-target dir",
        f"build mintswarm-runner target={f.root}/target/mintswarm-runner",
        f"sweep --recursive --file {f.root}/cargo-sweep/mintswarm-runner {src}/xtask "
        f"target={f.root}/target/mintswarm-runner",
    ]
    expect(f.order() == expected, f"order {f.order()}, expected {expected}")
    expect((f.mb(commit) / "mintswarm-runner").is_file(), "no binary installed")


def case_sweep_needs_cargo_sweep_and_xtask(f: Case) -> None:
    commit = f.with_xtask()
    code, _, err = f.runner("--base", commit, "--head", commit, "some-tool").finish()
    expect(code == 0, f"the helper without cargo-sweep exited {code}: {err!r}")
    code, _, err = f.runner("--base", f.c[3], "--head", f.c[3], "some-tool", extra_env=f.sweeping()).finish()
    expect(code == 0, f"the helper at a merge base without xtask/ exited {code}: {err!r}")
    expect(not (f.ctl / "cargo-sweep.count").exists(), "cargo sweep ran")
    build = f"build mintswarm-runner target={f.root}/target/mintswarm-runner"
    expect(f.order() == [build, build], f"order {f.order()}")


def case_target_keeps_only_package_targets(f: Case) -> None:
    target = f.root / "target"
    kept = target / "mintswarm-server" / "debug" / "kept"
    for path in (target / "debug" / "deps" / "old.rlib", target / "CACHEDIR.TAG", target / ".rustc_info.json", kept):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("old\n")
    code, _, err = f.runner("--base", f.c[3], "--head", f.c[3], "some-tool").finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    left = sorted(p.name for p in target.iterdir())
    expect(left == ["mintswarm-runner", "mintswarm-server"], f"target/ holds {left}")
    expect(kept.is_file(), "the server's target lost a file to the runner's build")


def case_sweep_keeps_packages_apart(f: Case) -> None:
    first = f.with_xtask()
    sweep = f.sweeping()
    for args in (("some-tool",), ("--server", *SERVER_ARGS)):
        server = args[:1] == ("--server",)
        run = f.runner(*args[:1] if server else (), "--base", first, "--head", first, *args[server:], extra_env=sweep)
        code, _, err = run.finish()
        expect(code == 0, f"the helper exited {code}: {err!r}")
    f.write("file.txt", "later\n")
    f.git("add", "file.txt")
    f.git("commit", "-q", "-m", "later")
    second = f.head()
    code, _, err = f.runner("--base", second, "--head", second, "some-tool", extra_env=sweep).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")

    def round_of(package: str, commit: str, unit: str) -> list:
        target = f"{f.root}/target/{package}"
        return [
            f"stamp {unit} dir",
            f"build {package} target={target}",
            f"sweep --recursive --file {f.root}/cargo-sweep/{package} {f.mb(commit)}/src/xtask target={target}",
        ]

    expected = [
        *round_of("mintswarm-runner", first, "no-target"),
        *round_of("mintswarm-server", first, "no-target"),
        *round_of("mintswarm-runner", second, "reset"),
    ]
    expect(f.order() == expected, f"order {f.order()}, expected {expected}")


def case_token_reaches_only_the_tool(f: Case) -> None:
    args = ("--base", f.c[3], "--head", f.c[3])
    code, _, err = f.runner(*args, "push", extra_env={"MSW_TOKEN": "ghs_selftest"}).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect((f.calls("cargo"), f.calls("rustup")) == (1, 1), "the helper did not build once")
    for stub in ("cargo", "rustup"):
        seen = (f.ctl / f"{stub}.token.1").read_text()
        expect(seen == "unset", f"{stub} saw MSW_TOKEN: {seen}")
    seen = (f.ctl / "tool.token").read_text()
    expect(seen == "set", f"the tool did not get MSW_TOKEN: {seen}")
    code, _, err = f.runner(*args, "push").finish()
    expect(code == 0, f"the helper exited {code} without a token: {err!r}")
    seen = (f.ctl / "tool.token").read_text()
    expect(seen == "unset", f"the tool got MSW_TOKEN when the caller set none: {seen}")


SERVER_ARGS = ["token", "--role", "bee", "--repo", "octo/widgets", "--permissions", '{"contents":"write"}']


def expect_server(f: Case, out: bytes, commit: str, args) -> None:
    """The stub server's output: built at commit, run in the repository, with args alone."""
    got = stub_output(out)
    expect(got["commit"] == commit, f"the server was built at {got['commit']}, expected {commit}")
    expect(got["cwd"] == os.path.realpath(f.repo), f"the server ran in {got['cwd']}")
    expect(got["args"] == list(args), f"the server got {got['args']}, expected {list(args)}")


def case_server_passes_arguments(f: Case) -> None:
    commit = f.c[3]
    for _ in range(2):
        code, out, err = f.runner("--server", "--base", commit, "--head", commit, *SERVER_ARGS).finish()
        expect(code == 0, f"the helper exited {code}: {err!r}")
        expect_server(f, out, commit, SERVER_ARGS)
    expect(f.calls("cargo") == 1, f"{f.calls('cargo')} builds for one merge base")
    built = (f.ctl / "cargo.count").read_text().split()
    expect(built == ["build", "--locked", "-p", "mintswarm-server"], f"stub cargo ran {built}")
    expect((f.mb(commit) / "mintswarm-server").is_file(), "no server binary installed")
    expect(not (f.mb(commit) / "mintswarm-runner").exists(), "--server installed a runner binary")


def case_server_beside_runner(f: Case) -> None:
    commit = f.c[3]
    args = ("--base", commit, "--head", commit)
    for _ in range(2):
        code, out, err = f.runner("--server", *args, *SERVER_ARGS).finish()
        expect(code == 0, f"the server run exited {code}: {err!r}")
        expect_server(f, out, commit, SERVER_ARGS)
        code, out, err = f.runner(*args, "some-tool", "--x").finish()
        expect(code == 0, f"the runner run exited {code}: {err!r}")
        expect_tool(f, out, commit, ["--x"], tool="some-tool")
    expect(f.calls("cargo") == 2, f"{f.calls('cargo')} builds, expected one per binary")
    built = sorted((f.ctl / "cargo.count").read_text().splitlines())
    expected = ["build --locked -p mintswarm-runner", "build --locked -p mintswarm-server"]
    expect(built == expected, f"stub cargo ran {built}")
    for name in ("mintswarm-runner", "mintswarm-server"):
        expect((f.mb(commit) / name).is_file(), f"no {name} under the merge base")


def case_server_token(f: Case) -> None:
    args = ("--server", "--base", f.c[3], "--head", f.c[3], *SERVER_ARGS)
    code, out, err = f.runner(*args, extra_env={"MSW_TOKEN": "ghs_selftest"}).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_server(f, out, f.c[3], SERVER_ARGS)
    for stub in ("cargo", "rustup"):
        seen = (f.ctl / f"{stub}.token.1").read_text()
        expect(seen == "unset", f"{stub} saw MSW_TOKEN: {seen}")
    seen = (f.ctl / "tool.token").read_text()
    expect(seen == "set", f"the server did not get MSW_TOKEN: {seen}")


def case_server_checkout_refused(f: Case) -> None:
    for args in (
        ("--server", "--checkout", "--base", f.c[3], *SERVER_ARGS),
        ("--checkout", "--server", "--base", f.c[3], *SERVER_ARGS),
        ("--server", "--work-dir", "w", "--base", f.c[3], *SERVER_ARGS),
        ("--work-dir", "w", "--server", "--base", f.c[3], *SERVER_ARGS),
    ):
        code, out, err = f.runner(*args).finish()
        expect(code == 2 and out == b"", f"{args} gave {code}, {out!r}")
        expect(err.startswith(b"runner-at-base.sh: ") and err.count(b"\n") == 1, f"{args}: stderr {err!r}")
    expect((f.calls("cargo"), f.calls("rustup")) == (0, 0), "a refused run built")


def case_server_at_work_branch_tip(f: Case) -> None:
    work = f.work_branch()
    tip = f.c[5]
    fork = f.c[2]
    f.git("update-ref", f"refs/remotes/origin/{work}", tip)
    f.git("checkout", "-q", "-b", "topic", fork)
    f.write("file.txt", "changed only on HEAD\n")
    f.git("add", "file.txt")
    f.git("commit", "-q", "-m", "head only")
    code, out, err = f.runner("--server", "--head", f"origin/{work}", *SERVER_ARGS).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    expect_server(f, out, tip, SERVER_ARGS)
    expect(b"changed only on HEAD" not in out, "the server was built with the change on HEAD")
    expect(not f.mb(fork).exists(), "the helper made a directory for HEAD's fork point")
    expect(sorted(p.name for p in f.root.iterdir() if len(p.name) >= 40) == [tip], "a merge base other than the tip")
    f.git("checkout", "-q", "trunk")


def bin_dir(f: Case) -> dict:
    """The extra environment that points MSW_BIN_DIR at the run's installed stub binaries."""
    return {"MSW_BIN_DIR": str(f.stubs.parent / "installed")}


def expect_no_build(f: Case, commit: str) -> None:
    """No cargo or rustup call, no target lock, target, cargo-sweep stamp or installed binary."""
    expect((f.calls("cargo"), f.calls("rustup")) == (0, 0), "a run with MSW_BIN_DIR called cargo or rustup")
    for leaf in ("locks/target", "target", "cargo-sweep"):
        expect(not (f.root / leaf).exists(), f"a run with MSW_BIN_DIR created {leaf}")
    for name in ("mintswarm-runner", "mintswarm-server"):
        expect(not (f.mb(commit) / name).exists(), f"a run with MSW_BIN_DIR installed {name}")


def case_bin_dir_runner(f: Case) -> None:
    commit = f.c[3]
    f.control("tool.exit", "7")
    env = {**bin_dir(f), "MSW_TOKEN": "ghs_selftest"}
    args = ("--base", commit, "--head", commit, "--work-dir", "wd", "sometool", "a", "b")
    code, out, err = f.runner(*args, extra_env=env).finish()
    expect(code == 7, f"the installed runner's exit code 7 came back as {code}: {err!r}")
    got = stub_output(out)
    expect(got["source"] == "installed", f"the tool ran from {got['source']}, not MSW_BIN_DIR")
    expect(got["args"] == ["--work-dir", "wd", "tool", "sometool", "a", "b"], f"the runner got {got['args']}")
    expect(got["cwd"] == os.path.realpath(f.repo), f"the runner ran in {got['cwd']}")
    expect(err == b"stub tool stderr\n", f"stderr: {err!r}")
    seen = (f.ctl / "tool.token").read_text()
    expect(seen == "set", f"the installed runner did not get MSW_TOKEN: {seen}")


def case_bin_dir_server(f: Case) -> None:
    commit = f.c[3]
    code, out, err = f.runner(
        "--server", "--base", commit, "--head", commit, "token", "x", extra_env=bin_dir(f)
    ).finish()
    expect(code == 0, f"the helper exited {code}: {err!r}")
    got = stub_output(out)
    expect(got["source"] == "installed", f"the server ran from {got['source']}, not MSW_BIN_DIR")
    expect(got["args"] == ["token", "x"], f"the server got {got['args']}")
    calls = (f.ctl / "tool.count").read_text().splitlines()
    expect(calls == ["token x"], f"the installed binaries ran {calls}")


def case_bin_dir_no_build(f: Case) -> None:
    commit = f.c[3]
    args = ("--base", commit, "--head", commit)
    for run in ((*args, "sometool"), ("--server", *args, "token")):
        code, _, err = f.runner(*run, extra_env=bin_dir(f)).finish()
        expect(code == 0, f"{run} exited {code}: {err!r}")
    expect(not f.root.exists(), "a run with MSW_BIN_DIR and without --checkout created build/runner-at-base/")
    expect_no_build(f, commit)
    code, _, err = f.runner("--checkout", *args, "sometool", extra_env=bin_dir(f)).finish()
    expect(code == 0, f"the --checkout run exited {code}: {err!r}")
    expect_no_build(f, commit)


def case_bin_dir_target_lock_held(f: Case) -> None:
    commit = f.c[3]
    f.hold("target")
    for flags in ((), ("--checkout",)):
        code, out, err = f.runner(*flags, "--base", commit, "--head", commit, "sometool", extra_env=bin_dir(f)).finish()
        expect(code == 0, f"{flags} with the target lock held exited {code}: {err!r}")
        expect(stub_output(out)["source"] == "installed", f"{flags}: the tool did not run from MSW_BIN_DIR")


def case_bin_dir_checkout(f: Case) -> None:
    prune_layout(f)
    commit = f.c[5]
    src = f.mb(commit) / "src"
    for _ in range(2):
        code, out, err = f.runner(
            "--checkout", "--base", commit, "--head", commit, "sometool", "--worktree", ".", extra_env=bin_dir(f)
        ).finish()
        expect(code == 0, f"the --checkout run exited {code}: {err!r}")
        got = stub_output(out)
        expect(got["source"] == "installed", f"the tool ran from {got['source']}, not MSW_BIN_DIR")
        argv = got["args"]
        expect(argv[:-1] == ["tool", "sometool", "--worktree", ".", "--checkout"], f"tool arguments {argv}")
        expect(os.path.realpath(argv[-1]) == os.path.realpath(src), f"--checkout {argv[-1]}, expected {src}")
        expect(f.git("rev-parse", "HEAD", cwd=src).strip() == commit, "src is not at the merge base")
        status = f.git("status", "--porcelain", "--untracked-files=normal", cwd=src)
        expect(status == "", f"src is not clean: {status!r}")
        (src / "untracked.txt").write_text("dirty\n")
    expect_kept(f, [commit], [f.c[1], f.c[2], f.c[3], f.c[4]])
    expect_no_build(f, commit)


def case_bin_dir_refusals(f: Case) -> None:
    empty = f.base / "empty"
    empty.mkdir()
    plain = f.base / "plain"
    plain.mkdir()
    (plain / "mintswarm-runner").write_text("#!/bin/sh\nexit 0\n")
    for where in ("", str(empty), str(plain)):
        args = ("--base", f.c[3], "--head", f.c[3], "sometool")
        code, out, err = f.runner(*args, extra_env={"MSW_BIN_DIR": where}).finish()
        expect(code == 2 and out == b"", f"MSW_BIN_DIR={where!r} gave {code}, {out!r}")
        expect(err.startswith(b"runner-at-base.sh: ") and err.count(b"\n") == 1, f"MSW_BIN_DIR={where!r}: {err!r}")
    expect(not f.root.exists(), "a refused run created build/runner-at-base/")
    expect((f.calls("cargo"), f.calls("rustup")) == (0, 0), "a refused run built")


CASES = [
    ("protocol", case_protocol),
    ("unknown-protocol", case_unknown_protocol),
    ("protocol-2-checkout", case_protocol_2_checkout),
    ("protocol-2-cache-flags", case_protocol_2_cache_flags),
    ("protocol-2-readds-src", case_protocol_2_readds_src),
    ("protocol-2-src-never-clean", case_protocol_2_src_never_clean),
    ("nested-protocol-2-under-checkout", case_nested_protocol_2),
    ("refusals", case_refusals),
    ("passthrough", case_passthrough),
    ("sigkill-release", case_sigkill_release),
    ("take-turns", case_take_turns),
    ("two-merge-bases", case_two_merge_bases),
    ("backstop", case_backstop),
    ("prune-keeps-one", case_prune_keeps_one),
    ("prune-skips-held", case_prune_skips_held),
    ("rustup-cap", case_rustup_cap),
    ("cargo-cap", case_cargo_cap),
    ("interrupted-install", case_interrupted_install),
    ("killed-wrapper", case_killed_wrapper),
    ("killed-wrapper-alone", case_killed_wrapper_alone),
    ("src-wrong-commit", case_src_wrong_commit),
    ("src-modified", case_src_modified),
    ("src-not-worktree", case_src_not_worktree),
    ("failed-build-removes-src", case_failed_build_removes_src),
    ("reuse-binary", case_reuse_binary),
    ("merge-base-refusals", case_merge_base_refusals),
    ("writes-under-build", case_writes_under_build),
    ("any-tool", case_any_tool),
    ("head-only-change", case_head_only_change),
    ("explicit-base", case_explicit_base),
    ("work-dir", case_work_dir),
    ("runner-refusals", case_runner_refusals),
    ("shared-run", case_shared_run),
    ("concurrent-build", case_concurrent_build),
    ("prune-skips-shared", case_prune_skips_shared),
    ("runner-writes-under-build", case_runner_writes_under_build),
    ("prune-in-gap", case_prune_in_gap),
    ("prune-in-gap-bounded", case_prune_in_gap_bounded),
    ("git-local-env", case_git_local_env),
    ("token-reaches-only-the-tool", case_token_reaches_only_the_tool),
    ("server-passes-arguments", case_server_passes_arguments),
    ("server-beside-runner", case_server_beside_runner),
    ("server-token", case_server_token),
    ("server-checkout-refused", case_server_checkout_refused),
    ("server-at-work-branch-tip", case_server_at_work_branch_tip),
    ("onnxruntime", case_onnxruntime),
    ("linked-worktree-uses-main-checkout", case_linked_worktree_uses_main_checkout),
    ("sweep-around-the-build", case_sweep_around_the_build),
    ("sweep-first-build", case_sweep_first_build),
    ("sweep-needs-cargo-sweep-and-xtask", case_sweep_needs_cargo_sweep_and_xtask),
    ("sweep-keeps-packages-apart", case_sweep_keeps_packages_apart),
    ("target-keeps-only-package-targets", case_target_keeps_only_package_targets),
    ("bin-dir-runner", case_bin_dir_runner),
    ("bin-dir-server", case_bin_dir_server),
    ("bin-dir-no-build", case_bin_dir_no_build),
    ("bin-dir-target-lock-held", case_bin_dir_target_lock_held),
    ("bin-dir-checkout", case_bin_dir_checkout),
    ("bin-dir-refusals", case_bin_dir_refusals),
]


def source_status() -> bytes:
    return subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=all", "-z"],
        cwd=SOURCE,
        stdout=subprocess.PIPE,
        check=True,
    ).stdout


def write_stubs(stubs: Path) -> None:
    """Stub cargo and rustup, and the python3 shim beside them, written once per run: macOS checks a
    new executable on its first run, which can take seconds under load."""
    stubs.mkdir(parents=True)
    python = sys.executable
    text = STUB.format(python=python, tool=repr(TOOL_STUB.format(python=python)))
    for name in ("cargo", "rustup"):
        stub = stubs / name
        stub.write_text(text)
        stub.chmod(0o755)
    sweep = stubs.parent / "sweep" / "cargo-sweep"
    sweep.parent.mkdir(parents=True)
    sweep.write_text("#!/bin/sh\nexit 9\n")
    sweep.chmod(0o755)
    shim = stubs.parent / "shim" / "python3"
    shim.parent.mkdir(parents=True)
    shim.write_text(PRUNE_SHIM.format(python=python))
    shim.chmod(0o755)
    installed = stubs.parent / "installed"
    installed.mkdir()
    tool = TOOL_STUB.format(python=python).replace("@COMMIT@", "installed").replace("@SOURCE@", "installed")
    for name in ("mintswarm-runner", "mintswarm-server"):
        binary = installed / name
        binary.write_text(tool)
        binary.chmod(0o755)


def run_case(case, base: Path, stubs: Path) -> None:
    f = Case(base, stubs)
    try:
        case(f)
    finally:
        f.cleanup()
    status = f.git("status", "--porcelain", "--untracked-files=all")
    expect(status == "", f"the scratch repository changed outside build/: {status!r}")


def main() -> int:
    for tool in ("git", "bash", "ps"):
        if shutil.which(tool) is None:
            print(f"{TOOL}: {tool} is not on PATH", file=sys.stderr)
            return 1
    start = time.monotonic()
    before = source_status()
    run = SOURCE / "build" / "gate-select-selftest" / f"{os.getpid()}-{time.time_ns()}"
    failures = 0
    write_stubs(run / "bin")
    for name, case in CASES:
        began = time.monotonic()
        try:
            run_case(case, run / name, run / "bin")
            print(f"ok   {name} ({time.monotonic() - began:.1f} s)")
        except Failed as exc:
            failures += 1
            print(f"FAIL {name}: {exc}")
        except Exception as exc:
            failures += 1
            print(f"FAIL {name}: {errors.crash_line(TOOL, exc)}")
    elapsed = time.monotonic() - start
    if elapsed >= LIMIT:
        failures += 1
        print(f"FAIL duration: the run took {elapsed:.0f} s, over {LIMIT} s")
    if source_status() != before:
        failures += 1
        print("FAIL source-tree: git status --porcelain --untracked-files=all changed while the self-test ran")
    print(f"{failures} failure(s) in {len(CASES)} cases, {elapsed:.1f} s")
    if failures:
        print(f"the case directories are kept under {run}")
        return 1
    shutil.rmtree(run, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
