#!/usr/bin/env bash
# Run any `mintswarm-runner tool` built from the merge base with the work branch, never from HEAD.
#
#   runner-at-base.sh [--base REF] [--head REF] [--work-dir DIR] [--checkout] TOOL [ARGS...]
#   runner-at-base.sh --server [--base REF] [--head REF] SUBCOMMAND [ARGS...]
#
# Finds the one merge base of --base and --head (default HEAD) with `git merge-base --all`, makes
# sure build/runner-at-base/<merge-base>/mintswarm-runner exists, and runs `<merge-base>/
# mintswarm-runner [--work-dir DIR] tool TOOL ARGS` in the caller's working directory, passing ARGS,
# stdout, stderr and the exit code through unchanged. --work-dir DIR names the runner's work
# directory, which the runner resolves against the caller's working directory; without it the
# helper passes none, and the runner's work directory is the caller's working directory. A worker
# tool takes the job's checkout as `--worktree DIR`, the first of ARGS. The helper's flags come
# first; the first word that does not start with `--` is the tool name, and everything after it goes
# to the tool. Without --base, the
# base is origin/<work branch>, the work branch read by project-setup.py beside this script; the
# helper never fetches, so callers fetch first, and it never falls back to HEAD. With --checkout,
# which takes no value, the helper also makes sure <merge-base>/src is clean, and passes
# `--checkout <merge-base>/src` to the tool after ARGS.
#
# With --server, which takes no value, the helper builds `mintswarm-server` in place of the runner
# (`cargo build --locked -p mintswarm-server`), installs it as <merge-base>/mintswarm-server beside
# the runner's binary, and runs `<merge-base>/mintswarm-server SUBCOMMAND ARGS`, without the `tool`
# word; everything else, locks, caps, MSW_TOKEN, the cargo sweep and pruning, is the same. The
# session's mints pass `--head origin/<work branch>`, so the server is built at the work branch's
# tip whatever HEAD's fork point. --server with --checkout or --work-dir is refused, since no server
# subcommand takes either.
#
# With MSW_BIN_DIR set, for an early adopter, who runs the released binaries with no source to
# build, the helper runs `$MSW_BIN_DIR/mintswarm-runner`, or with --server
# `$MSW_BIN_DIR/mintswarm-server`, in place of <merge-base>/mintswarm-*, with the same arguments,
# MSW_TOKEN and git variables; it still resolves the merge base, the work branch and --work-dir, and it builds, sweeps and installs
# nothing and never takes the target lock. Without --checkout it takes no lock, creates nothing
# under build/runner-at-base/ and prunes nothing; with --checkout it takes the merge base's lock
# for `src` alone, prepares `src` as below and prunes as usual. An empty MSW_BIN_DIR, or a binary
# there that is missing or not executable, exits 2 before any lock.
#
# Layout, under build/runner-at-base/ of the main checkout, the parent of `git rev-parse
# --path-format=absolute --git-common-dir`, whichever worktree of it the working directory is in,
# so a run from a job's linked worktree builds and reads nothing under that worktree:
#   <merge-base>/src               a detached worktree of the merge base
#   <merge-base>/mintswarm-runner  the installed binary
#   <merge-base>/mintswarm-server  the installed server binary, with --server
#   <merge-base>/last-used         touched on each run and on each creation
#   target/<package>/              the cargo target each package builds in, shared by merge bases
#   cargo-sweep/<package>/         where cargo-sweep keeps that target's stamp
#   locks/<merge-base>, locks/target
#
# Locks are flock(2) locks taken by inline python3 on descriptors this shell opened (9 for the
# merge base, 8 for the target, 7 for a pruning try-lock), so a lock is released when the helper
# dies, by any signal. A run holds its merge base's lock shared while the tool runs. When the
# binary is missing it releases that lock, takes it exclusive, checks again and builds, then
# releases it and takes it shared again, and checks again, since a concurrent run may prune the
# merge base while no lock is held; after three builds whose binary was removed so, it fails. A
# lock is never converted between modes in place. Each lock step is followed by `|| exit 2`; a
# waiter gives up after MSW_RUNNER_AT_BASE_BACKSTOP seconds (3600). Every child runs with those
# descriptors closed. Lock files are never deleted. `rustup toolchain install` and `cargo build
# --locked -p mintswarm-runner` (`-p mintswarm-server` with --server) run in a new session under
# MSW_RUNNER_AT_BASE_RUSTUP_CAP (900) and MSW_RUNNER_AT_BASE_BUILD_CAP (1800) seconds; a cap kills
# the process group and exits 2, and a watchdog kills that group when the helper dies first, by
# any signal.
#
# Each package builds in its own target, `target/<package>`, so a runner build never sweeps away
# what only the server build reads, nor the reverse; under the target lock and before each build,
# the helper removes every other entry of `target/`, silently and best-effort. Each build is swept, when cargo-sweep is on
# PATH and the merge base has an `xtask/` member: under the target lock and before `cargo xtask
# ort-fetch`, the helper sets the access time of every file under the package's target's
# `.fingerprint/<unit>/` directories below its modification time (so Cargo's next read moves it),
# then records a stamp with `cargo sweep --stamp cargo-sweep/<package>`; after a successful build
# and install, it runs `cargo sweep --recursive --file cargo-sweep/<package> src/xtask` with that
# target, which removes what the build did not read. Both cargo-sweep steps run under the build
# cap; all of it is silent and best-effort, and never fails the run.
#
# A runner build links onnxruntime statically from `src/build/ort`, where `src/.cargo/config.toml`
# names an ORT_LIB_LOCATION: before `cargo build` the helper copies `$top/build/ort` into
# `src/build/` when `src` has none, and runs `cargo xtask ort-fetch --cargo-config
# .cargo/config.toml` in `src`, under the build cap and the target lock, with the package's target.
# The task does nothing when the copy holds the pinned archive, and fetches it otherwise. A merge
# base whose config names no ORT_LIB_LOCATION skips both, as does --server.
#
# `src` is reused for a build only when it is its own worktree, at the merge base, with clean
# tracked files; otherwise it is removed and added again, and a failed build removes it. With
# --checkout, a run also requires `src` to be clean, with no untracked file that is not ignored
# either, whether or not it builds: under the exclusive lock it removes and adds again a `src`
# that is not, without building again, and the check is repeated each time the shared lock is
# retaken, as for the binary. The binary is installed
# by a temporary copy and a rename, after removing the copies an interrupted install left. After
# the tool, only the most recent merge base, this run's, is kept: every other one whose lock is
# free is removed, and one whose lock is held stays; pruning is silent and never changes the exit
# code.
#
# git's repository-local variables, those `git rev-parse --local-env-vars` lists (GIT_DIR,
# GIT_WORK_TREE, GIT_INDEX_FILE, GIT_PREFIX, GIT_CONFIG_PARAMETERS and the rest), are kept away
# from the helper's own commands: before project-setup.py and its first git command, the helper
# saves each one that is set, even if empty, and unsets it. The tool alone gets them back,
# unchanged, exported in the subshell that runs it, so under a pre-commit hook, which git gives
# GIT_INDEX_FILE and, in a linked worktree, GIT_DIR, the tool works on the commit's index while
# the helper reads and builds its own worktrees.
#
# stdout belongs to the tool alone: the output of git, rustup and cargo goes to stderr. Exits with
# the tool's code, and 2 for any failure of the helper itself, with one `runner-at-base.sh: ` line
# on stderr. build/ must be on a local filesystem, and must not be deleted while the helper runs.
# Needs git and python3, yq without --base, and rustup and cargo to build, but not with
# MSW_BIN_DIR.
set -u

# MSW_TOKEN is kept unexported and given to the tool alone: no build step, git or helper sees it.
unset msw_token
msw_token_set=0
if [ -n "${MSW_TOKEN+set}" ]; then
    msw_token_set=1
    msw_token="$MSW_TOKEN"
fi
unset MSW_TOKEN

fail() {
    printf 'runner-at-base.sh: %s\n' "$1" >&2
    exit 2
}

seconds() {
    case "$2" in
    '' | *[!0-9]* | 0*) fail "$1 must be a positive number of seconds" ;;
    esac
}

usage="usage: runner-at-base.sh [--server] [--base REF] [--head REF] [--work-dir DIR] [--checkout] TOOL [ARGS...]"
base=""
head="HEAD"
checkout=0
server=0
work_dir=()
while [ "$#" -gt 0 ]; do
    case "$1" in
    --checkout)
        checkout=1
        shift
        ;;
    --server)
        server=1
        shift
        ;;
    --base | --head)
        [ "$#" -ge 2 ] || fail "$1 needs a value"
        [ -n "$2" ] || fail "$1 is empty"
        if [ "$1" = "--base" ]; then base="$2"; else head="$2"; fi
        shift 2
        ;;
    --work-dir)
        [ "$#" -ge 2 ] || fail "$1 needs a value"
        [ -n "$2" ] || fail "$1 is empty"
        [ "${#work_dir[@]}" = 0 ] || fail "$1 is given more than once"
        work_dir=(--work-dir "$2")
        shift 2
        ;;
    --*) fail "unknown flag $1; $usage" ;;
    *) break ;;
    esac
done
[ "$#" -gt 0 ] || fail "$usage"
[ -n "$1" ] || fail "the tool name is empty"
if [ "$server" = 1 ] && [ "$checkout" = 1 ]; then
    fail "--server cannot be given with --checkout"
fi
if [ "$server" = 1 ] && [ "${#work_dir[@]}" != 0 ]; then
    fail "--server cannot be given with --work-dir"
fi
tool="$1"
shift

# git's repository-local variables, saved for the tool and unset for the helper's own commands.
saved=()
locals="$(git rev-parse --local-env-vars 2>/dev/null)" || fail "cannot list git's repository-local variables"
for name in $locals; do
    if [ -n "${!name+x}" ]; then
        saved+=("$name=${!name}")
        unset "$name"
    fi
done

backstop="${MSW_RUNNER_AT_BASE_BACKSTOP:-3600}"
rustup_cap="${MSW_RUNNER_AT_BASE_RUSTUP_CAP:-900}"
build_cap="${MSW_RUNNER_AT_BASE_BUILD_CAP:-1800}"
seconds MSW_RUNNER_AT_BASE_BACKSTOP "$backstop"
seconds MSW_RUNNER_AT_BASE_RUSTUP_CAP "$rustup_cap"
seconds MSW_RUNNER_AT_BASE_BUILD_CAP "$build_cap"
bin_dir=0
if [ -n "${MSW_BIN_DIR+set}" ]; then
    bin_dir=1
    [ -n "$MSW_BIN_DIR" ] || fail "MSW_BIN_DIR is empty"
fi

if [ -z "$base" ]; then
    here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || fail "cannot find the directory of runner-at-base.sh"
    work="$(python3 -I "$here/project-setup.py" work-branch 2>/dev/null)" ||
        fail "cannot read the work branch from project-setup.yaml"
    base="origin/$work"
fi

# The main checkout: the parent of git's common directory, whichever worktree this is.
common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || fail "not in a repository"
top="$(dirname "$common")"
bases="$(git merge-base --all "$base" "$head" 2>/dev/null)" || fail "--base and --head have no merge base"
case "$bases" in
*[!0-9a-f]*) fail "--base and --head have several merge bases" ;;
esac
case "${#bases}" in
40 | 64) mb="$bases" ;;
*) fail "--base and --head have no single merge base" ;;
esac

root="$top/build/runner-at-base"
mbdir="$root/$mb"
src="$mbdir/src"
if [ "$server" = 1 ]; then
    package="mintswarm-server"
else
    package="mintswarm-runner"
fi
bin="$mbdir/$package"
if [ "$bin_dir" = 1 ]; then
    bin="$MSW_BIN_DIR/$package"
    [ -f "$bin" ] && [ -x "$bin" ] || fail "$bin is not an executable file"
fi
target="$root/target/$package"
stamp="$root/cargo-sweep/$package"

# lock FD NAME MODE: a flock on the inherited descriptor FD, exclusive for `ex` and shared for
# `sh`, waiting up to the backstop. MODE stays on the lock process's command line.
lock() {
    python3 -I -c '
import fcntl, signal, sys


class Expired(Exception):
    pass


def expired(signum, frame):
    raise Expired


fd, limit, name, mode = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3], sys.argv[4]
signal.signal(signal.SIGALRM, expired)
signal.alarm(limit)
try:
    fcntl.flock(fd, fcntl.LOCK_EX if mode == "ex" else fcntl.LOCK_SH)
except Expired:
    sys.stderr.write("runner-at-base.sh: gave up waiting for the lock %s after %d s\n" % (name, limit))
    sys.exit(2)
except OSError:
    sys.stderr.write("runner-at-base.sh: cannot take the lock %s\n" % name)
    sys.exit(2)
' "$1" "$backstop" "$2" "$3"
}

# unlock FD NAME: releases the flock on the inherited descriptor FD.
unlock() {
    python3 -I -c '
import fcntl, sys

try:
    fcntl.flock(int(sys.argv[1]), fcntl.LOCK_UN)
except OSError:
    sys.stderr.write("runner-at-base.sh: cannot release the lock %s\n" % sys.argv[2])
    sys.exit(2)
' "$1" "$2"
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
    sys.stderr.write("runner-at-base.sh: cannot run %s\n" % argv[0])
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
    sys.stderr.write("runner-at-base.sh: %s ran past its %d s cap and was killed\n" % (argv[0], cap))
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

# src_state UNTRACKED: src is its own worktree, at the merge base, and `git status --porcelain
# --untracked-files=UNTRACKED` prints nothing there.
src_state() {
    [ -d "$src" ] || return 1
    local real toplevel commit status
    real="$(cd "$src" 2>/dev/null && pwd -P)" || return 1
    toplevel="$(git -C "$src" rev-parse --show-toplevel 2>/dev/null 9>&- 8>&- 7>&-)" || return 1
    [ "$toplevel" = "$real" ] || return 1
    commit="$(git -C "$src" rev-parse HEAD 2>/dev/null 9>&- 8>&- 7>&-)" || return 1
    [ "$commit" = "$mb" ] || return 1
    status="$(git -C "$src" status --porcelain --untracked-files="$1" 2>/dev/null 9>&- 8>&- 7>&-)" || return 1
    [ -z "$status" ]
}

# src_reusable: src is its own worktree, at the merge base, with no modified tracked file.
src_reusable() {
    src_state no
}

# src_clean: src_reusable, and no untracked file that is not ignored either.
src_clean() {
    src_state normal
}

# ready: the binary is installed, unless MSW_BIN_DIR names it, and, with --checkout, src is clean.
ready() {
    if [ "$bin_dir" = 0 ]; then
        [ -f "$bin" ] && [ -x "$bin" ] || return 1
    fi
    [ "$checkout" = 0 ] || src_clean
}

# add_src: src removed and added again as a detached worktree of the merge base.
add_src() {
    remove_src || fail "cannot remove $src"
    git -C "$top" worktree add --force --detach "$src" "$mb" >&2 9>&- 8>&- 7>&- ||
        fail "cannot add the worktree of $mb"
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

# With MSW_BIN_DIR and without --checkout, nothing under build/runner-at-base/ is needed: no lock,
# and ready() holds at once, so the loop below never runs.
uses_build=1
if [ "$bin_dir" = 1 ] && [ "$checkout" = 0 ]; then
    uses_build=0
fi
if [ "$uses_build" = 1 ]; then
    mkdir -p "$root/locks" || fail "cannot create $root/locks"
    exec 9>>"$root/locks/$mb" || fail "cannot open the lock $mb"
    lock 9 "$mb" sh || exit 2
    mkdir -p "$mbdir" 9>&- || fail "cannot create $mbdir"
    touch "$mbdir/last-used" 9>&- 8>&- 7>&- || fail "cannot touch $mbdir/last-used"
fi

# A concurrent run may prune this merge base whenever its lock is free, so the binary, and with
# --checkout src, are checked again each time the shared lock is retaken, for up to `passes` passes.
passes=3
pass=0
while ! ready; do
    if [ "$pass" -ge "$passes" ]; then
        # Name what is not ready: the binary, or with --checkout, src.
        if [ "$bin_dir" = 1 ] || { [ -f "$bin" ] && [ -x "$bin" ]; }; then
            fail "src not clean at $mb, $passes times"
        fi
        fail "$bin was removed before it could run, $passes times"
    fi
    pass=$((pass + 1))
    unlock 9 "$mb" || exit 2
    lock 9 "$mb" ex || exit 2
    # Another run may have built, or pruned this merge base, between the two locks.
    mkdir -p "$mbdir" 9>&- || fail "cannot create $mbdir"
    touch "$mbdir/last-used" 9>&- 8>&- 7>&- || fail "cannot touch $mbdir/last-used"
    # With MSW_BIN_DIR nothing is ever built, swept or installed, and the target lock is never taken.
    if [ "$bin_dir" = 0 ] && { [ ! -f "$bin" ] || [ ! -x "$bin" ]; }; then
        src_reusable || add_src
        bounded "$rustup_cap" "$src" rustup toolchain install >&2 || fail "rustup toolchain install failed"

        exec 8>>"$root/locks/target" || fail "cannot open the lock target"
        lock 8 target ex || exit 2
        # Anything in target/ other than a package's own target (an older layout's debug/, its
        # CACHEDIR.TAG) is never swept, so it goes, silent and best-effort.
        if [ -d "$root/target" ]; then
            for entry in "$root/target"/* "$root/target"/.[!.]* "$root/target"/..?*; do
                case "${entry##*/}" in
                    mintswarm-runner | mintswarm-server) ;;
                    *) if [ -e "$entry" ] || [ -L "$entry" ]; then rm -rf -- "$entry"; fi ;;
                esac
            done
        fi >/dev/null 2>&1 9>&- 8>&- 7>&- || true
        # The cargo sweep's reset and stamp, silent and best-effort.
        sweep=0
        if command -v cargo-sweep >/dev/null 2>&1 && [ -d "$src/xtask" ]; then
            sweep=1
            {
                if [ -d "$target" ]; then
                    find "$target" -path '*/.fingerprint/*/*' -type f -exec touch -a -t 197001020000 {} + || true
                fi
                mkdir -p "$stamp" || sweep=0
            } >/dev/null 2>&1 9>&- 8>&- 7>&-
            if [ "$sweep" = 1 ]; then
                bounded "$build_cap" "$src" cargo sweep --stamp "$stamp" >/dev/null 2>&1 || sweep=0
            fi
        fi
        if [ "$package" = mintswarm-runner ] && grep -q '^ORT_LIB_LOCATION' "$src/.cargo/config.toml" 2>/dev/null; then
            if [ -d "$top/build/ort" ] && [ ! -e "$src/build/ort" ]; then
                if ! { mkdir -p "$src/build" && cp -R "$top/build/ort" "$src/build/"; } 9>&- 8>&- 7>&-; then
                    remove_src 9>&- 8>&-
                    fail "cannot copy build/ort into the worktree of $mb"
                fi
            fi
            if ! CARGO_TARGET_DIR="$target" bounded "$build_cap" "$src" cargo xtask ort-fetch --cargo-config .cargo/config.toml >&2; then
                remove_src 9>&- 8>&-
                fail "cargo xtask ort-fetch failed at $mb"
            fi
        fi
        if ! CARGO_TARGET_DIR="$target" bounded "$build_cap" "$src" cargo build --locked -p "$package" >&2; then
            remove_src 9>&- 8>&-
            fail "the build of $mb failed"
        fi
        rm -f "$bin".tmp.* 9>&- 8>&- 7>&- || fail "cannot remove the leftover copies of $bin"
        tmp="$bin.tmp.$$"
        if ! cp "$target/debug/$package" "$tmp" 9>&- 8>&- 7>&-; then
            rm -f "$tmp" 9>&- 8>&- 7>&-
            fail "cannot copy the built binary"
        fi
        if ! mv -f "$tmp" "$bin" 9>&- 8>&- 7>&-; then
            rm -f "$tmp" 9>&- 8>&- 7>&-
            fail "cannot install $bin"
        fi
        if [ "$sweep" = 1 ]; then
            CARGO_TARGET_DIR="$target" bounded "$build_cap" "$src" cargo sweep --recursive --file "$stamp" "$src/xtask" >/dev/null 2>&1 || true
        fi
        exec 8>&-
    fi
    if [ "$checkout" = 1 ] && ! src_clean; then
        add_src
    fi
    touch "$mbdir/last-used" 9>&- 8>&- 7>&- || fail "cannot touch $mbdir/last-used"
    unlock 9 "$mb" || exit 2
    lock 9 "$mb" sh || exit 2
done

if [ "$uses_build" = 1 ]; then
    touch "$mbdir/last-used" 9>&- 8>&- 7>&- || fail "cannot touch $mbdir/last-used"
fi
if [ "$checkout" = 1 ]; then
    set -- "$@" --checkout "$src"
fi
(
    for pair in ${saved[@]+"${saved[@]}"}; do
        export "${pair?}"
    done
    if [ "$msw_token_set" = 1 ]; then
        export MSW_TOKEN="$msw_token"
    fi
    if [ "$server" = 1 ]; then
        exec "$bin" "$tool" "$@"
    fi
    exec "$bin" ${work_dir[@]+"${work_dir[@]}"} tool "$tool" "$@"
) 9>&- 8>&- 7>&-
code=$?
if [ "$uses_build" = 0 ]; then
    exit "$code"
fi

# Pruning, silent and best-effort: nothing more reaches stdout or stderr, and the code stays.
exec >/dev/null 2>&1
stale="$(python3 -I -c '
import os, re, sys

root, current = sys.argv[1], sys.argv[2]
for name in sorted(os.listdir(root)):
    path = os.path.join(root, name)
    if not re.fullmatch("[0-9a-f]{40}|[0-9a-f]{64}", name) or os.path.islink(path) or not os.path.isdir(path):
        continue
    if name != current:
        print(name)
' "$root" "$mb" 9>&- 8>&- 7>&-)" || exit "$code"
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
