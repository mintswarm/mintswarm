#!/usr/bin/env bash
# Run `mintswarm-runner tool gate-select` built from the merge base, never from the change.
#
#   gate-select.sh --protocol
#   gate-select.sh --protocol 1 --base COMMIT [--head COMMIT] [--tree COMMIT] [--all]
#   gate-select.sh --protocol 2 --base COMMIT [--head COMMIT] [--tree COMMIT] [--all]
#                  [--cache DIR] [--no-cache]
#
# `--protocol` alone prints the protocol versions this helper speaks, space-separated (`1 2`), and
# exits 0. `--protocol 1 ARGS` reads --base and --head (default HEAD) from ARGS as the tool does
# and delegates to runner-at-base.sh beside this script (exit 2 when it is missing), as
# `runner-at-base.sh --base B --head H gate-select --worktree "$PWD" ARGS`, which builds
# `mintswarm-runner` at the one merge base of the two and runs `tool gate-select --worktree "$PWD"
# ARGS` in the caller's working directory, the job's checkout, passing ARGS, stdout, stderr and the
# exit code through unchanged. `--protocol 2 ARGS` delegates the same way as `runner-at-base.sh
# --base B --head H --checkout gate-select --worktree "$PWD" ARGS`, so the tool also gets
# `--checkout <merge-base>/src`, a clean worktree of the merge base, after ARGS; `--cache DIR` and
# `--no-cache` reach the tool unchanged among ARGS. Any other protocol exits 3.
#
# The layout, locks, caps, cargo sweep and pruning are runner-at-base.sh's: build/runner-at-base/
# of the main checkout, the parent of git's common directory, with <merge-base>/src,
# <merge-base>/mintswarm-runner, <merge-base>/last-used, target/, cargo-sweep/ and locks/, the most
# recent merge base alone kept, and the variables MSW_RUNNER_AT_BASE_BACKSTOP,
# MSW_RUNNER_AT_BASE_RUSTUP_CAP and MSW_RUNNER_AT_BASE_BUILD_CAP.
#
# Exits with the tool's code, 3 for an unknown protocol, and 2 with one line on stderr for any
# failure: prefixed `gate-select.sh: ` for this script's own refusals, and `runner-at-base.sh: `
# for the helper's. Needs bash, git and python3, and rustup and cargo to build.
set -u

PROTOCOLS="1 2"

fail() {
    printf 'gate-select.sh: %s\n' "$1" >&2
    exit 2
}

if [ "$#" -eq 0 ] || [ "$1" != "--protocol" ]; then
    fail "usage: gate-select.sh --protocol [N ARGS...]"
fi
if [ "$#" -eq 1 ]; then
    printf '%s\n' "$PROTOCOLS"
    exit 0
fi
case "$2" in
1 | 2) protocol="$2" ;;
*)
    printf 'gate-select.sh: unknown protocol %s; this helper speaks %s\n' "$2" "$PROTOCOLS" >&2
    exit 3
    ;;
esac
shift 2

# --base and --head as the tool reads them: `--all` and `--no-cache` stand alone, every other
# argument is a flag and its value. The arguments themselves are passed to the tool unchanged.
base=""
head="HEAD"
read_flags() {
    while [ "$#" -gt 0 ]; do
        case "$1" in
        --all | --no-cache)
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

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || fail "cannot find the directory of gate-select.sh"
[ -f "$here/runner-at-base.sh" ] || fail "no runner-at-base.sh beside gate-select.sh in $here"
if [ "$protocol" = 2 ]; then
    exec bash "$here/runner-at-base.sh" --base "$base" --head "$head" --checkout gate-select --worktree "$PWD" "$@"
fi
exec bash "$here/runner-at-base.sh" --base "$base" --head "$head" gate-select --worktree "$PWD" "$@"
