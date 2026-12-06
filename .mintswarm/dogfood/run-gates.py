#!/usr/bin/env python3
"""Run a job's gates and record the result as a CTRF report.

Dogfooding stand-in for the runner's GateRunner. Paths are relative to the
working directory, which is the worktree root. The input is the gates the
runner prepared in .mintswarm/job/inputs/gates.json:

    {"gates": [{"name": "rust-format", "command": "cargo fmt --all --check",
                "timeout": 600}]}

`timeout` is in seconds and optional (default 1800).

    run-gates.py              run the selected gates with `bash -c` and write the report
    run-gates.py --verdict    the runner's verdict, read from the report; runs nothing
    run-gates.py --failures   the failed gates as plain text, for the gates agent

Running the gates first deletes any stale report, then selects the gates the
job's change can affect through `mintswarm-runner tool gate-launch`, built at
the merge base: it reads `base` from .mintswarm/job/inputs/vcs.json and runs
`bash .mintswarm/dogfood/runner-at-base.sh --base BASE --head HEAD --checkout
gate-launch --worktree . --base BASE --head HEAD`, never with `--cache`. The tool runs the
merge base's own gate selection helper, or selects every gate when the merge base has
none it can run, and prints each gate with `run`, `reason` and `command`, its
`{packages}` and `{lib_packages}` expanded (see crates/rules/src/gate_select.rs
and crates/runner/src/tool/gate_launch.rs). Each selected gate runs the
document's `command`. A missing or unusable vcs.json, or a launch that fails,
times out (SELECT_TIMEOUT_S, 3600 s) or prints no selection, which includes a
running gate without a command and a merge base whose runner has no
`gate-launch`, runs every gate; so does a gate of the input that the document
does not name. Such a gate runs the input's command with `{packages}` and
`{lib_packages}` replaced by `--workspace`. One `gate selection: ` line says
which gates run, or why every gate does.

It then writes .mintswarm/job/outputs/gates.ctrf.json, a CTRF 0.3.0 report
(https://ctrf.io): `results.tool.name` is `mintswarm-gates` and each gate of
the input is one test, in the input's order, `passed` or `failed`, or
`skipped` when it was not selected: a skipped gate has duration 0, `message`
set to the selection's reason, no `stdout`, and exit code null and timeout
flag false in `extra["mintswarm.gate"]`. Every gate that ran has `stdout`, the last 200 lines
of the gate's combined stdout and stderr (left out when empty), and the
command, exit code (null on timeout), timeout flag and timeout in
`extra["mintswarm.gate"]`. A failed gate also carries `message` (`exit code N`
or `timed out after N s`) and `trace` (the same tail as one string); a
timeout also has `rawStatus` `timeout`. Each gate runs in its own session,
and on timeout its whole process group is killed. One line per gate is
printed (`skip` for a skipped one). Then, as the runner's own check of the tree, the tracked files that
differ from HEAD (`git status --porcelain --untracked-files=no`) are printed
after a `modified tracked files:` line, one path per line (a rename or copy
as its new path, then its original), when there are any; a failure to list
them is printed as `modified tracked files: unknown (<reason>)`. Exits 0 when every gate that ran passed and at least one ran, 1 when any failed or timed out or none ran,
2 when the input is unusable, whatever the tree holds.

The workspace's `[profile.dev]` sets `incremental = false`; every gate also
runs with `CARGO_INCREMENTAL=0`, overriding any inherited value.

The round prunes the Cargo build directory to what it used. Before the first
gate, `cargo metadata --no-deps --offline` names the target directory, a
probe file there checks that a read moves its access time, and every file
and unit directory under each profile directory's `.fingerprint` (depth 1 or
2 under the target: `debug`, `<triple>/release`), and every regular file at
the top of each profile directory, such as the `.d` files, gets an access
time just below its modification time, so that Cargo's next read moves it
to now. That reset sets the status-change time of those top-level files, so
for one whose status-change time is still the reset's at the prune, only its
access and modification times count; one changed or created since, such as
a copy Cargo uplifted during the round, which keeps its source's access and
modification times, counts as used.
After the last gate, whatever the verdict, each profile directory is pruned
under its `.cargo-lock` (`flock`, retried for up to LOCK_WAIT_S, 60 s;
skipped with a note when still held), against the round's start floored to
a second. A unit, a `.fingerprint/<name>-<hash>` directory, was used when
the newest access or modification time of it and its files is not older.
Each unused hash no used unit shares is removed whole: its `.fingerprint`
and `build` directories and the `deps` and `examples` entries named
`<anything>-<hash>`, whole or followed by `.`. So is each such `build`,
`deps` or `examples` entry whose hashes name no used unit, such as one whose
unit is gone, when the newest access or modification time of it and of its
own entries, a directory counting by its modification time alone, is older
(a listing can move a directory's access time). So is each `deps` `*.rcgu.o`
object file, whatever its hash, whose newest access or modification time is
older and that no current link refers to: on macOS a linked binary's debug
map points at the objects its link wrote, so one stays while its binary,
`deps/<stem>` (the name up to the first `.`), stays and it is not older than
that binary's dep-info `deps/<stem>.d`, which every compile of the binary
rewrites before its objects; it is removed when that binary is gone or pruned
in the round, or when it is older than the dep-info, left over from an
earlier link or an incremental build. So is a regular file at the
top of the profile directory that shares its inode with one of those removed
`build`, `deps` or `examples` files, whatever its times. So is each
`incremental` entry when the newest access or modification time of it and of
its own entries, a directory counting by its modification time alone, is
older, and so are the other
profile entries whose newest access, modification or status-change time is
older, except `.cargo-lock` and a regular file sharing its inode with a kept
`deps` or `examples` file. Nothing else is touched, and the prune never
changes the exit code. After the gate lines one line reports it:
`build prune: removed N units (M MB) from <target>`, then `; <note>` per
skipped profile or error, or `build prune: skipped (<reason>)` when there is
no Cargo workspace or cargo, no target directory at the start, or no access
times.

--verdict exits 0 only when the report exists and parses, is CTRF, has no
`results.errors`, is no older than inputs/gates.json, counts as many tests as
the input has gates (at least one) and as `results.tests` holds, names the
input's gates in order, and every test passed or was skipped, with none
failed or other and at least one passed: in the summary, where `skipped` must
be an integer too and `passed` and `skipped` add up to `tests`, and in each
test, where as many have status `skipped` as the summary counts. Otherwise it prints the first unmet condition
and exits 1. It exits 2 when the report exists but the input is unusable.
The verdict is this, never a summary written by an agent. The runner deletes
the report before each gates stage (see report-gates.py --clean), so a stage
that never ran the gates leaves no report and fails.

--failures prints, for each failed gate, `== <name>: <message>` and then its
trace verbatim, or `no failed gates`. Exits 0 when printed, 2 when the report
is missing or unreadable.

Other report formats are written by converters that the runner runs
afterwards; see report-gates.py. Standard library only.
"""

import fcntl
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

JOB = Path(".mintswarm/job")
INPUT = JOB / "inputs" / "gates.json"
VCS = JOB / "inputs" / "vcs.json"
RUNNER_AT_BASE = Path(".mintswarm/dogfood/runner-at-base.sh")
PLACEHOLDERS = ("{packages}", "{lib_packages}")
SELECT_TIMEOUT_S = 3600
REPORT = JOB / "outputs" / "gates.ctrf.json"
DEFAULT_TIMEOUT_S = 1800
TAIL_LINES = 200
TOOL = "mintswarm-gates"
EXTRA_KEY = "mintswarm.gate"
USAGE = "usage: run-gates.py [--verdict | --failures]"
GATE_ENV = {"CARGO_INCREMENTAL": "0"}
LOCK_WAIT_S = 60
METADATA_TIMEOUT_S = 120
RESET_MARGIN_NS = 2_000_000_000
NS = 1_000_000_000
PROFILE_KEPT = {".cargo-lock", ".fingerprint", "build", "deps", "examples", "incremental"}
HASHED = re.compile(r"-([0-9a-f]+)(?=\.|$)")


class InputError(Exception):
    pass


def now_ms() -> int:
    return int(time.time() * 1000)


def tail(text: str) -> list:
    return text.splitlines()[-TAIL_LINES:]


def seconds(value) -> str:
    return f"{value:g}"


def load_gates() -> list:
    try:
        spec = json.loads(INPUT.read_text(encoding="utf-8"))
        gates = spec["gates"]
        if not isinstance(gates, list) or not gates:
            raise InputError("no gates defined")
        for gate in gates:
            if not isinstance(gate, dict) or not gate.get("name") or not gate.get("command"):
                raise InputError(f"gate without name or command: {gate!r}")
    except (OSError, ValueError, KeyError, TypeError, InputError) as exc:
        raise InputError(f"unusable {INPUT}: {exc}") from exc
    return gates


def kill_group(proc: subprocess.Popen) -> None:
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def run_in_session(argv: list, timeout, **kwargs) -> tuple:
    """Run argv in a new session; return (returncode, stdout, timed_out).

    On timeout the whole process group is killed, not only the direct child.
    """
    proc = subprocess.Popen(argv, start_new_session=True, **kwargs)
    try:
        out, _ = proc.communicate(timeout=timeout)
        return proc.returncode, out, False
    except subprocess.TimeoutExpired:
        kill_group(proc)
        try:
            out, _ = proc.communicate(timeout=5)
        except subprocess.TimeoutExpired as exc:
            out = exc.stdout
            proc.kill()
            proc.wait()
        return None, out, True
    except BaseException:
        kill_group(proc)
        proc.wait()
        raise


def run_gate(gate: dict) -> dict:
    name, command = gate["name"], gate["command"]
    timeout = gate.get("timeout", DEFAULT_TIMEOUT_S)
    start = now_ms()
    started = time.monotonic()
    exit_code, raw, timed_out = run_in_session(
        ["bash", "-c", command],
        timeout,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        env={**os.environ, **GATE_ENV},
    )
    duration = int((time.monotonic() - started) * 1000)
    stop = now_ms()
    output = (raw or b"").decode("utf-8", errors="replace")

    test = {
        "name": name,
        "status": "passed" if exit_code == 0 else "failed",
        "duration": duration,
        "start": start,
        "stop": stop,
    }
    lines = tail(output)
    if lines:
        test["stdout"] = lines
    if test["status"] == "failed":
        test["message"] = f"timed out after {seconds(timeout)} s" if timed_out else f"exit code {exit_code}"
        if lines:
            test["trace"] = "\n".join(lines)
        if timed_out:
            test["rawStatus"] = "timeout"
    test["extra"] = {
        EXTRA_KEY: {
            "command": command,
            "exitCode": exit_code,
            "timedOut": timed_out,
            "timeoutSeconds": timeout,
        }
    }
    return test


def select() -> tuple:
    """The selection for the job's change: ({name: (run, reason, command)}, None), or (None, why every gate runs)."""
    try:
        base = json.loads(VCS.read_text(encoding="utf-8"))["base"]
        if not isinstance(base, str) or not base:
            raise TypeError("base is not a commit")
    except FileNotFoundError:
        return None, f"no {VCS}"
    except (OSError, ValueError, KeyError, TypeError):
        return None, f"unusable {VCS}"
    commits = ["--base", base, "--head", "HEAD"]
    argv = ["bash", str(RUNNER_AT_BASE), *commits, "--checkout", "gate-launch", "--worktree", ".", *commits]
    try:
        code, out, timed_out = run_in_session(
            argv, SELECT_TIMEOUT_S, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE
        )
    except OSError:
        return None, "tool gate-launch did not run"
    if timed_out:
        return None, f"tool gate-launch timed out after {seconds(SELECT_TIMEOUT_S)} s"
    if code != 0:
        return None, f"tool gate-launch exited {code}"
    try:
        document = json.loads(out)
        decided = {}
        for gate in document["gates"]:
            name, runs, reason, command = gate["name"], gate["run"], gate["reason"], gate["command"]
            if not isinstance(name, str) or not isinstance(runs, bool) or not isinstance(reason, str):
                raise TypeError("a gate without name, run or reason")
            if runs and (not isinstance(command, str) or not command):
                raise TypeError("a running gate without a command")
            decided[name] = (runs, reason, command)
    except (ValueError, KeyError, TypeError):
        return None, "tool gate-launch printed no selection"
    return decided, None


def every_gate_command(command: str) -> str:
    """The input's command for a run of every gate: each placeholder becomes `--workspace`."""
    for placeholder in PLACEHOLDERS:
        command = command.replace(placeholder, "--workspace")
    return command


def skip_gate(gate: dict, reason: str) -> dict:
    now = now_ms()
    return {
        "name": gate["name"],
        "status": "skipped",
        "duration": 0,
        "start": now,
        "stop": now,
        "message": reason,
        "extra": {
            EXTRA_KEY: {
                "command": gate["command"],
                "exitCode": None,
                "timedOut": False,
                "timeoutSeconds": gate.get("timeout", DEFAULT_TIMEOUT_S),
            }
        },
    }


def run() -> int:
    REPORT.unlink(missing_ok=True)
    try:
        gates = load_gates()
    except InputError as exc:
        print(f"run-gates: {exc}", file=sys.stderr)
        return 2
    decided, why = select()
    if decided is None:
        print(f"gate selection: every gate runs ({why})")
        decided = {}
    chosen = [decided.get(g["name"], (True, "", every_gate_command(g["command"]))) for g in gates]
    if decided:
        print(f"gate selection: {sum(1 for runs, _, _ in chosen if runs)} of {len(gates)} gates selected")

    start_ns = time.time_ns()
    timestamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
    start = start_ns // 1_000_000
    started = time.monotonic()
    target, reset, skipped = prepare_prune()
    tests = [
        run_gate({**gate, "command": command}) if runs else skip_gate(gate, reason)
        for gate, (runs, reason, command) in zip(gates, chosen)
    ]
    duration = int((time.monotonic() - started) * 1000)
    stop = now_ms()
    passed = sum(1 for t in tests if t["status"] == "passed")
    skipped_gates = sum(1 for t in tests if t["status"] == "skipped")
    report = {
        "reportFormat": "CTRF",
        "specVersion": "0.3.0",
        "reportId": str(uuid.uuid4()),
        "timestamp": timestamp,
        "generatedBy": "mintswarm run-gates.py",
        "results": {
            "tool": {"name": TOOL},
            "summary": {
                "tests": len(tests),
                "passed": passed,
                "failed": len(tests) - passed - skipped_gates,
                "skipped": skipped_gates,
                "pending": 0,
                "other": 0,
                "start": start,
                "stop": stop,
                "duration": duration,
            },
            "tests": tests,
        },
    }
    REPORT.parent.mkdir(parents=True, exist_ok=True)
    REPORT.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    for t in tests:
        if t["status"] == "passed":
            state = "pass"
        elif t["status"] == "skipped":
            state = "skip"
        elif t.get("rawStatus") == "timeout":
            state = "timeout"
        else:
            state = "FAIL"
        print(f"{state:7} {t['name']} ({t['duration'] / 1000:.1f}s)")
    print(prune(target, start_ns, reset) if target else f"build prune: skipped ({skipped})")
    report_modified_tracked_files()
    return 0 if passed >= 1 and passed + skipped_gates == len(tests) else 1


def target_directory() -> tuple:
    """Cargo's target directory as (path, None), or (None, reason) when there is no Cargo workspace."""
    try:
        proc = subprocess.run(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--offline"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=METADATA_TIMEOUT_S,
        )
    except FileNotFoundError:
        return None, "no cargo on PATH"
    except (OSError, subprocess.TimeoutExpired) as exc:
        return None, f"no Cargo workspace: cargo metadata did not run: {exc}"
    if proc.returncode != 0:
        return None, f"no Cargo workspace: cargo metadata exited {proc.returncode}"
    try:
        target = json.loads(proc.stdout)["target_directory"]
        if not isinstance(target, str) or not target:
            raise TypeError("target_directory is not a path")
    except (ValueError, KeyError, TypeError) as exc:
        return None, f"no Cargo workspace: unreadable cargo metadata output: {exc}"
    return Path(target), None


def atime_works(target: Path) -> bool:
    """Whether reading a file in target moves its access time forward past its modification time."""
    fd, name = tempfile.mkstemp(prefix=".run-gates-atime-", dir=target)
    probe = Path(name)
    try:
        os.write(fd, b"atime probe\n")
        os.close(fd)
        fd = None
        mtime = probe.stat().st_mtime_ns
        os.utime(probe, ns=(mtime - RESET_MARGIN_NS, mtime))
        before = probe.stat().st_atime_ns
        probe.read_bytes()
        return probe.stat().st_atime_ns > before
    finally:
        if fd is not None:
            os.close(fd)
        probe.unlink(missing_ok=True)


def profile_dirs(target: Path) -> list:
    """The directories at depth 1 or 2 under target that hold Cargo's .fingerprint."""
    found = []
    for first in sorted(p for p in target.iterdir() if p.is_dir() and not p.is_symlink()):
        if (first / ".fingerprint").is_dir():
            found.append(first)
            continue
        for second in sorted(p for p in first.iterdir() if p.is_dir() and not p.is_symlink()):
            if (second / ".fingerprint").is_dir():
                found.append(second)
    return found


def reset_time(path) -> None:
    mtime = os.stat(path, follow_symlinks=False).st_mtime_ns
    os.utime(path, ns=(mtime - RESET_MARGIN_NS, mtime), follow_symlinks=False)


def reset_access_times(target: Path) -> dict:
    """Set the access time of each fingerprint file, unit directory and top-level regular file of each
    profile directory just below its modification time; return each such top-level file's
    (device, inode) mapped to its status-change time after the reset."""
    reset = {}
    for profile in profile_dirs(target):
        for entry in os.scandir(profile):
            if entry.is_file(follow_symlinks=False):
                reset_time(entry.path)
                st = os.stat(entry.path, follow_symlinks=False)
                reset[(st.st_dev, st.st_ino)] = st.st_ctime_ns
        for unit in os.scandir(profile / ".fingerprint"):
            if not unit.is_dir(follow_symlinks=False):
                continue
            for entry in os.scandir(unit.path):
                reset_time(entry.path)
            reset_time(unit.path)
    return reset


def prepare_prune() -> tuple:
    """Prepare the round's prune; return (target, the reset_access_times map, None), or
    (None, None, the reason it is skipped)."""
    target, reason = target_directory()
    if target is None:
        return None, None, reason
    if not target.is_dir():
        return None, None, f"no target directory {target} at the round's start"
    try:
        if not atime_works(target):
            return None, None, f"no access times on {target}"
        reset = reset_access_times(target)
    except OSError as exc:
        return None, None, f"cannot prepare {target}: {exc}"
    return target, reset, None


def last_use(st: os.stat_result, with_change: bool = False) -> int:
    return max(st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns if with_change else 0)


def dated_use(entry: os.DirEntry) -> int:
    """A file's newest access or modification time; a directory's modification time alone, since any
    listing of it, such as a `du` or the prune's own, may move its access time (Linux `relatime`)."""
    st = entry.stat(follow_symlinks=False)
    return st.st_mtime_ns if entry.is_dir(follow_symlinks=False) else last_use(st)


def entry_use(entry: os.DirEntry) -> int:
    """The last use of entry and, for a directory, of its own entries, each by dated_use."""
    newest = dated_use(entry)
    if entry.is_dir(follow_symlinks=False):
        for child in os.scandir(entry.path):
            newest = max(newest, dated_use(child))
    return newest


def leftover_object(deps: Path, entry: os.DirEntry, gone: set, floor: int) -> bool:
    """Whether a deps/*.rcgu.o object, last used before the start, is one no current link refers to.
    Its binary is deps/<stem>, the name up to the first '.'. On macOS the binary's debug map points at
    the objects its link wrote, which rustc writes after the binary's dep-info deps/<stem>.d and before
    the binary itself. So the object is left over when the binary is gone or pruned in this round, or
    when the object is older than deps/<stem>.d, which every compile of the binary rewrites."""
    if entry_use(entry) >= floor:
        return False
    stem = entry.name.split(".", 1)[0]
    if stem in gone or not (deps / stem).exists():
        return True
    try:
        return entry.stat(follow_symlinks=False).st_mtime_ns < (deps / f"{stem}.d").stat().st_mtime_ns
    except FileNotFoundError:
        return False


def remove(path: Path) -> int:
    """Remove path, a file or a whole directory; return the bytes it held."""
    try:
        if not path.is_dir() or path.is_symlink():
            size = path.lstat().st_size
            path.unlink()
            return size
        size = sum(os.lstat(os.path.join(r, n)).st_size for r, ds, fs in os.walk(path) for n in ds + fs)
        shutil.rmtree(path)
        return size
    except FileNotFoundError:
        return 0


def lock_profile(profile: Path):
    """An fd holding profile's .cargo-lock exclusively, or None when it stayed held for LOCK_WAIT_S."""
    fd = os.open(profile / ".cargo-lock", os.O_RDWR | os.O_CREAT, 0o644)
    deadline = time.monotonic() + LOCK_WAIT_S
    while True:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return fd
        except BlockingIOError:
            if time.monotonic() >= deadline:
                os.close(fd)
                return None
            time.sleep(0.1)


def prune_profile(profile: Path, floor: int, reset: dict) -> tuple:
    """Prune one locked profile directory; return (units removed, bytes removed). reset maps each
    top-level regular file the round's access-time reset touched to its status-change time after it."""
    used, unused = set(), {}
    for unit in os.scandir(profile / ".fingerprint"):
        if not unit.is_dir(follow_symlinks=False) or "-" not in unit.name:
            continue
        newest = last_use(os.stat(unit.path, follow_symlinks=False))
        for entry in os.scandir(unit.path):
            newest = max(newest, last_use(entry.stat(follow_symlinks=False)))
        unit_hash = unit.name.rsplit("-", 1)[1]
        if newest >= floor:
            used.add(unit_hash)
        else:
            unused.setdefault(unit_hash, []).append(unit.name)
    stale = set(unused) - used
    units = sum(len(unused[h]) for h in stale)
    removed = 0
    for unit_hash in stale:
        for name in unused[unit_hash]:
            removed += remove(profile / ".fingerprint" / name)
    kept_inodes, pruned_inodes = set(), set()

    def drop(entry: os.DirEntry, doomed: bool, keyed: str) -> int:
        """Remove entry when doomed, noting its inode; otherwise note a kept deps or examples file's inode."""
        if not doomed:
            if keyed != "build" and entry.is_file(follow_symlinks=False):
                st = entry.stat(follow_symlinks=False)
                kept_inodes.add((st.st_dev, st.st_ino))
            return 0
        if entry.is_file(follow_symlinks=False):
            st = entry.stat(follow_symlinks=False)
            pruned_inodes.add((st.st_dev, st.st_ino))
        return remove(Path(entry.path))

    for keyed in ("build", "deps", "examples"):
        folder = profile / keyed
        if not folder.is_dir():
            continue
        objects, gone = [], set()
        for entry in os.scandir(folder):
            if keyed == "deps" and entry.name.endswith(".rcgu.o"):
                objects.append(entry)
                continue
            hashes = set(HASHED.findall(entry.name))
            # an orphan: its hash names no kept unit, as when its unit is gone, and it is older than the start
            orphan = hashes and not hashes & used and entry_use(entry) < floor
            if hashes & stale or orphan:
                gone.add(entry.name)
            removed += drop(entry, entry.name in gone, keyed)
        # object files go last, since whether one is left over depends on whether its binary goes
        for entry in objects:
            removed += drop(entry, leftover_object(folder, entry, gone, floor), keyed)
    incremental = profile / "incremental"
    if incremental.is_dir() and not incremental.is_symlink():
        for entry in os.scandir(incremental):
            # judged as orphans are: a listing during the round moves a directory's access time
            if entry_use(entry) < floor:
                removed += remove(Path(entry.path))
    for entry in os.scandir(profile):
        if entry.name in PROFILE_KEPT:
            continue
        st = entry.stat(follow_symlinks=False)
        regular = entry.is_file(follow_symlinks=False)
        # a hard link to a file pruned above: its unlink set the shared inode's ctime, so times say nothing
        if regular and (st.st_dev, st.st_ino) in pruned_inodes:
            removed += remove(Path(entry.path))
            continue
        # the access-time reset set a top-level file's ctime: it counts only when changed since then,
        # as by a copy Cargo uplifted during the round, which keeps its source's access and modification times
        untouched = regular and reset.get((st.st_dev, st.st_ino)) == st.st_ctime_ns
        if last_use(st, with_change=not untouched) >= floor:
            continue
        if regular and (st.st_dev, st.st_ino) in kept_inodes:
            continue
        removed += remove(Path(entry.path))
    return units, removed


def prune(target: Path, start_ns: int, reset: dict) -> str:
    """Prune every profile directory under target of what the round did not use; return the report line."""
    floor = start_ns // NS * NS
    units, removed, notes = 0, 0, []
    try:
        profiles = profile_dirs(target)
    except OSError as exc:
        profiles = []
        notes.append(f"cannot list {target}: {exc}")
    for profile in profiles:
        name = profile.relative_to(target)
        try:
            fd = lock_profile(profile)
        except OSError as exc:
            notes.append(f"{name} skipped: cannot lock: {exc}")
            continue
        if fd is None:
            notes.append(f"{name} skipped: .cargo-lock held for {seconds(LOCK_WAIT_S)} s")
            continue
        try:
            count, size = prune_profile(profile, floor, reset)
            units += count
            removed += size
        except OSError as exc:
            notes.append(f"{name}: error while pruning: {exc}")
        finally:
            os.close(fd)
    line = f"build prune: removed {units} units ({removed / 1_000_000:.1f} MB) from {target}"
    return "; ".join([line] + notes)


def modified_tracked_files() -> list:
    """The tracked files that differ from HEAD; raises OSError or ValueError when git cannot list them."""
    proc = subprocess.run(
        ["git", "status", "--porcelain", "--untracked-files=no", "-z"],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if proc.returncode != 0:
        raise ValueError(f"git status exited {proc.returncode}")
    entries = proc.stdout.split(b"\0")
    paths = []
    at = 0
    while at < len(entries):
        entry = entries[at]
        at += 1
        if len(entry) < 4:
            continue
        paths.append(entry[3:].decode("utf-8", errors="replace"))
        if entry[:1] in (b"R", b"C") and at < len(entries):
            # -z gives a rename's or copy's original path as the next entry: list it too
            if entries[at]:
                paths.append(entries[at].decode("utf-8", errors="replace"))
            at += 1
    return paths


def report_modified_tracked_files() -> None:
    try:
        paths = modified_tracked_files()
    except (OSError, ValueError) as exc:
        print(f"modified tracked files: unknown ({exc})")
        return
    if paths:
        print("modified tracked files:")
        for path in paths:
            print(path)


def load_report():
    """Return the parsed report, or None when it is missing; raises ValueError when unreadable."""
    try:
        text = REPORT.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    except (OSError, UnicodeDecodeError) as exc:
        raise ValueError(f"cannot read {REPORT}: {exc}") from exc
    try:
        return json.loads(text)
    except ValueError as exc:
        raise ValueError(f"{REPORT} does not parse: {exc}") from exc


def unmet_condition():
    """Return the first unmet verdict condition, or None when every gate passed."""
    try:
        report = load_report()
    except ValueError as exc:
        return str(exc)
    if report is None:
        return f"no report: {REPORT} does not exist"
    if not isinstance(report, dict) or report.get("reportFormat") != "CTRF":
        return "reportFormat is not CTRF"
    results = report.get("results")
    if not isinstance(results, dict):
        return "the report has no results"
    if "errors" in results:
        return "results.errors is present"
    summary = results.get("summary")
    tests = results.get("tests")
    if not isinstance(summary, dict) or not isinstance(tests, list):
        return "the report has no results.summary or results.tests"
    counts = {}
    for key in ("tests", "passed", "failed", "skipped", "other"):
        value = summary.get(key)
        if not isinstance(value, int) or isinstance(value, bool):
            return f"summary.{key} is not an integer"
        counts[key] = value
    gates = load_gates()
    try:
        stale = REPORT.stat().st_mtime_ns < INPUT.stat().st_mtime_ns
    except OSError as exc:
        raise InputError(f"cannot stat {INPUT}: {exc}") from exc
    if stale:
        return f"stale report: {REPORT} is older than {INPUT}"
    if counts["tests"] != len(gates) or counts["tests"] <= 0:
        return f"summary.tests is {counts['tests']}, the input has {len(gates)} gates"
    if counts["tests"] != len(tests):
        return f"summary.tests is {counts['tests']}, results.tests holds {len(tests)}"
    names = [t.get("name") if isinstance(t, dict) else None for t in tests]
    expected = [g["name"] for g in gates]
    if names != expected:
        return f"results.tests names {names}, the input has {expected}"
    if counts["passed"] + counts["skipped"] != counts["tests"]:
        if counts["skipped"] == 0:
            return f"summary.passed is {counts['passed']} of {counts['tests']}"
        return f"summary.passed is {counts['passed']} and summary.skipped is {counts['skipped']} of {counts['tests']}"
    if counts["failed"] != 0 or counts["other"] != 0:
        return f"summary.failed is {counts['failed']}, summary.other is {counts['other']}"
    if counts["passed"] < 1:
        return "summary.passed is 0: no gate ran"
    for test in tests:
        if test.get("status") not in ("passed", "skipped"):
            return f"test {test['name']} has status {test.get('status')!r}"
    marked = sum(1 for test in tests if test.get("status") == "skipped")
    if marked != counts["skipped"]:
        return f"results.tests holds {marked} skipped tests, summary.skipped is {counts['skipped']}"
    return None


def verdict() -> int:
    try:
        unmet = unmet_condition()
    except InputError as exc:
        print(f"run-gates: {exc}", file=sys.stderr)
        return 2
    if unmet:
        print(f"gates failed: {unmet}")
        return 1
    print("gates passed")
    return 0


def failures() -> int:
    try:
        report = load_report()
        if report is None:
            raise ValueError(f"no report: {REPORT} does not exist")
        tests = report["results"]["tests"]
        if not isinstance(tests, list):
            raise TypeError("results.tests is not a list")
        failed = [t for t in tests if t.get("status") in ("failed", "other")]
    except (ValueError, KeyError, TypeError, AttributeError) as exc:
        print(f"run-gates: unreadable report: {exc}", file=sys.stderr)
        return 2
    if not failed:
        print("no failed gates")
        return 0
    for t in failed:
        print(f"== {t.get('name')}: {t.get('message', t.get('status'))}")
        if t.get("trace"):
            print(t["trace"])
    return 0


def main(argv: list) -> int:
    if argv == []:
        return run()
    if argv == ["--verdict"]:
        return verdict()
    if argv == ["--failures"]:
        return failures()
    print(USAGE, file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
