#!/usr/bin/env bash
# Run `mintswarm-runner tool gate-select` built from the merge base, never from the change.
#
#   gate-select.sh --protocol
#   gate-select.sh --protocol 1 --base COMMIT [--head COMMIT] [--tree COMMIT] [--all]
#
# `--protocol` alone prints the protocol versions this helper speaks, space-separated (`1`), and
# exits 0. `--protocol 1 ARGS` finds the one merge base of --base and --head (default HEAD) with
# `git merge-base --all`, makes sure build/gate-select/<merge-base>/mintswarm-runner exists, and
# runs `<merge-base>/mintswarm-runner tool gate-select ARGS` in the caller's working directory,
# passing ARGS, stdout, stderr and the exit code through unchanged. Any other protocol exits 3.
#
# Layout, under build/gate-select/ at `git rev-parse --show-toplevel` of the working directory:
#   <merge-base>/src               a detached worktree of the merge base
#   <merge-base>/mintswarm-runner  the installed binary
#   <merge-base>/last-used         touched on each run; its mtime orders pruning
#   target/                        the shared cargo target
#   locks/<merge-base>, locks/target
#
# Locks are flock(2) locks taken by inline python3 on descriptors this shell opened (9 for the
# merge base, 8 for the target, 7 for a pruning try-lock), so a lock is released when the helper
# dies, by any signal. Each lock step is followed by `|| exit 2`; a waiter gives up after
# MSW_GATE_SELECT_BACKSTOP seconds (3600). Every child runs with those descriptors closed. Lock
# files are never deleted. `rustup toolchain install` and `cargo build --locked -p
# mintswarm-runner` run in a new session under MSW_GATE_SELECT_RUSTUP_CAP (900) and
# MSW_GATE_SELECT_BUILD_CAP (1800) seconds; a cap kills the process group and exits 2, and a
# watchdog kills that group when the helper dies first, by any signal.
#
# `src` is reused only when it is its own worktree, at the merge base, with clean tracked files;
# otherwise it is removed and added again, and a failed build removes it. The binary is installed
# by a temporary copy and a rename, after removing the copies an interrupted install left. After
# the tool, the three merge bases with the newest `last-used` are kept, and every other one whose
# lock is free is removed; pruning is silent and never changes the exit code.
#
# stdout belongs to the tool alone: the output of git, rustup and cargo goes to stderr. Exits with
# the tool's code, 3 for an unknown protocol and 2 for any failure of the helper itself, with one
# `gate-select.sh: ` line on stderr. build/ must be on a local filesystem, and must not be deleted
# while the helper runs. Needs git and python3, and rustup and cargo to build.
set -u

PROTOCOLS="1"

fail() {
    printf 'gate-select.sh: %s\n' "$1" >&2
    exit 2
}

seconds() {
    case "$2" in
    '' | *[!0-9]* | 0*) fail "$1 must be a positive number of seconds" ;;
    esac
}

if [ "$#" -eq 0 ] || [ "$1" != "--protocol" ]; then
    fail "usage: gate-select.sh --protocol [N ARGS...]"
fi
if [ "$#" -eq 1 ]; then
    printf '%s\n' "$PROTOCOLS"
    exit 0
fi
case "$2" in
1) ;;
*)
    printf 'gate-select.sh: unknown protocol %s; this helper speaks %s\n' "$2" "$PROTOCOLS" >&2
    exit 3
    ;;
esac
shift 2

backstop="${MSW_GATE_SELECT_BACKSTOP:-3600}"
rustup_cap="${MSW_GATE_SELECT_RUSTUP_CAP:-900}"
build_cap="${MSW_GATE_SELECT_BUILD_CAP:-1800}"
seconds MSW_GATE_SELECT_BACKSTOP "$backstop"
seconds MSW_GATE_SELECT_RUSTUP_CAP "$rustup_cap"
seconds MSW_GATE_SELECT_BUILD_CAP "$build_cap"

# --base and --head as the tool reads them: `--all` stands alone, every other argument is a flag
# and its value. The arguments themselves are passed to the tool unchanged.
base=""
head="HEAD"
read_flags() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
        --all)
            shift
            continue
            ;;
        --base) base="${2-}" ;;
        --head) head="${2-}" ;;
        esac
        if [ "$#" -ge 2 ]; then shift 2; else shift; fi
    done
}
read_flags "$@"
[ -n "$base" ] || fail "--base is required"
[ -n "$head" ] || fail "--head is empty"

top="$(git rev-parse --show-toplevel 2>/dev/null)" || fail "not in a repository"
bases="$(git merge-base --all "$base" "$head" 2>/dev/null)" || fail "--base and --head have no merge base"
case "$bases" in
*[!0-9a-f]*) fail "--base and --head have several merge bases" ;;
esac
case "${#bases}" in
40 | 64) mb="$bases" ;;
*) fail "--base and --head have no single merge base" ;;
esac

root="$top/build/gate-select"
mbdir="$root/$mb"
src="$mbdir/src"
bin="$mbdir/mintswarm-runner"

# lock FD NAME: an exclusive flock on the inherited descriptor FD, waiting up to the backstop.
lock() {
    python3 -I -c '
import fcntl, signal, sys


class Expired(Exception):
    pass


def expired(signum, frame):
    raise Expired


fd, limit, name = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
signal.signal(signal.SIGALRM, expired)
signal.alarm(limit)
try:
    fcntl.flock(fd, fcntl.LOCK_EX)
except Expired:
    sys.stderr.write("gate-select.sh: gave up waiting for the lock %s after %d s\n" % (name, limit))
    sys.exit(2)
except OSError:
    sys.stderr.write("gate-select.sh: cannot take the lock %s\n" % name)
    sys.exit(2)
' "$1" "$backstop" "$2"
}

# trylock: an exclusive flock on descriptor 7 without waiting; fails when it is held.
trylock() {
    python3 -I -c '
import fcntl, sys

try:
    fcntl.flock(7, fcntl.LOCK_EX | fcntl.LOCK_NB)
except OSError:
    sys.exit(1)
'
}

# bounded CAP DIR ARGV...: ARGV in DIR, in a new session, its process group killed at CAP seconds
# or when the wrapper is interrupted. A watchdog in a session of its own kills that group too when
# the wrapper dies without saying it is done, even by SIGKILL, or a few seconds past the cap. Exits
# 0 when ARGV succeeded, 1 when it failed, 2 at the cap.
bounded() {
    python3 -I -c '
import os, select, signal, subprocess, sys, time


class Stopped(Exception):
    pass


def stop(signum, frame):
    raise Stopped


def watch(read, limit):
    """The watchdog: reads the pid the child sends, then waits for done, end of file or the limit.
    The child holds the write end until its exec, so a wrapper that dies after the fork still
    leaves the pid on the pipe."""
    os.setsid()
    null = os.open(os.devnull, os.O_RDWR)
    for fd in (0, 1, 2):
        os.dup2(null, fd)
    deadline = time.monotonic() + limit
    data = b""
    while b"done\n" not in data:
        left = deadline - time.monotonic()
        if left <= 0 or not select.select([read], [], [], left)[0]:
            break
        chunk = os.read(read, 64)
        if not chunk:
            break
        data += chunk
    lines = data.split(b"\n")
    if b"done" not in lines and lines[0].isdigit():
        try:
            os.killpg(int(lines[0]), signal.SIGKILL)
        except OSError:
            pass
    os._exit(0)


cap, cwd, argv = int(sys.argv[1]), sys.argv[2], sys.argv[3:]
read, write = os.pipe()
if os.fork() == 0:
    os.close(write)
    try:
        watch(read, cap + 5)
    finally:
        os._exit(0)
os.close(read)
for number in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
    signal.signal(number, stop)


def done():
    try:
        os.write(write, b"done\n")
    except OSError:
        pass


def tell():
    """In the child, after setsid() and before exec: its pid, the group id, to the watchdog."""
    os.write(write, b"%d\n" % os.getpid())


try:
    proc = subprocess.Popen(argv, cwd=cwd, start_new_session=True, preexec_fn=tell)
except OSError:
    done()
    sys.stderr.write("gate-select.sh: cannot run %s\n" % argv[0])
    sys.exit(1)
except (Stopped, subprocess.SubprocessError):
    sys.exit(1)


def kill_group():
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except OSError:
        pass


try:
    code = proc.wait(timeout=cap)
except subprocess.TimeoutExpired:
    kill_group()
    proc.wait()
    done()
    sys.stderr.write("gate-select.sh: %s ran past its %d s cap and was killed\n" % (argv[0], cap))
    sys.exit(2)
except BaseException:
    kill_group()
    proc.wait()
    done()
    sys.exit(1)
done()
sys.exit(0 if code == 0 else 1)
' "$@" 9>&- 8>&- 7>&-
}

# src_reusable: src is its own worktree, at the merge base, with no modified tracked file.
src_reusable() {
    [ -d "$src" ] || return 1
    local real toplevel commit status
    real="$(cd "$src" 2>/dev/null && pwd -P)" || return 1
    toplevel="$(git -C "$src" rev-parse --show-toplevel 2>/dev/null 9>&- 8>&- 7>&-)" || return 1
    [ "$toplevel" = "$real" ] || return 1
    commit="$(git -C "$src" rev-parse HEAD 2>/dev/null 9>&- 8>&- 7>&-)" || return 1
    [ "$commit" = "$mb" ] || return 1
    status="$(git -C "$src" status --porcelain --untracked-files=no 2>/dev/null 9>&- 8>&- 7>&-)" || return 1
    [ -z "$status" ]
}

# remove_src: the worktree removed through git, or deleted and pruned when git does not know it.
remove_src() {
    if [ -e "$src" ] || [ -L "$src" ]; then
        if ! git -C "$top" worktree remove --force "$src" >/dev/null 2>&1 9>&- 8>&- 7>&-; then
            rm -rf "$src" 9>&- 8>&- 7>&- || return 1
            git -C "$top" worktree prune >&2 9>&- 8>&- 7>&- || return 1
        fi
    fi
    return 0
}

mkdir -p "$root/locks" || fail "cannot create $root/locks"
exec 9>>"$root/locks/$mb" || fail "cannot open the lock $mb"
lock 9 "$mb" || exit 2
mkdir -p "$mbdir" 9>&- || fail "cannot create $mbdir"

if [ ! -f "$bin" ] || [ ! -x "$bin" ]; then
    if ! src_reusable; then
        remove_src || fail "cannot remove $src"
        git -C "$top" worktree add --force --detach "$src" "$mb" >&2 9>&- 8>&- 7>&- ||
            fail "cannot add the worktree of $mb"
    fi
    bounded "$rustup_cap" "$src" rustup toolchain install >&2 || fail "rustup toolchain install failed"

    exec 8>>"$root/locks/target" || fail "cannot open the lock target"
    lock 8 target || exit 2
    if ! CARGO_TARGET_DIR="$root/target" bounded "$build_cap" "$src" cargo build --locked -p mintswarm-runner >&2; then
        remove_src 9>&- 8>&-
        fail "the build of $mb failed"
    fi
    rm -f "$bin".tmp.* 9>&- 8>&- 7>&- || fail "cannot remove the leftover copies of $bin"
    tmp="$bin.tmp.$$"
    if ! cp "$root/target/debug/mintswarm-runner" "$tmp" 9>&- 8>&- 7>&-; then
        rm -f "$tmp" 9>&- 8>&- 7>&-
        fail "cannot copy the built binary"
    fi
    if ! mv -f "$tmp" "$bin" 9>&- 8>&- 7>&-; then
        rm -f "$tmp" 9>&- 8>&- 7>&-
        fail "cannot install $bin"
    fi
    exec 8>&-
fi

touch "$mbdir/last-used" 9>&- 8>&- 7>&- || fail "cannot touch $mbdir/last-used"
"$bin" tool gate-select "$@" 9>&- 8>&- 7>&-
code=$?

# Pruning, silent and best-effort: nothing more reaches stdout or stderr, and the code stays.
exec >/dev/null 2>&1
stale="$(python3 -I -c '
import os, re, sys

root = sys.argv[1]
found = []
for name in os.listdir(root):
    path = os.path.join(root, name)
    if not re.fullmatch("[0-9a-f]{40}|[0-9a-f]{64}", name) or os.path.islink(path) or not os.path.isdir(path):
        continue
    try:
        used = os.stat(os.path.join(path, "last-used")).st_mtime_ns
    except OSError:
        used = -1
    found.append((used, name))
found.sort(reverse=True)
for _, name in found[3:]:
    print(name)
' "$root" 9>&- 8>&- 7>&-)" || exit "$code"
for other in $stale; do
    exec 7>>"$root/locks/$other" || continue
    if trylock 9>&- 8>&-; then
        if ! git -C "$top" worktree remove --force "$root/$other/src" 9>&- 8>&- 7>&-; then
            rm -rf "$root/$other/src" 9>&- 8>&- 7>&-
            git -C "$top" worktree prune 9>&- 8>&- 7>&-
        fi
        rm -rf "${root:?}/$other" 9>&- 8>&- 7>&-
    fi
    exec 7>&-
done
exit "$code"
