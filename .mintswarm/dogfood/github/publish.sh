#!/usr/bin/env bash
# Publish an artefact on an issue as the bee: the one route by which the session publishes one.
#
#   publish.sh --issue N --result PATH            a saved output, from its result record
#   publish.sh --issue N --kind KIND --file PATH  an output no saver records, with its kind given
#   publish.sh --issue N --state PATH             the issue's pipeline state, updated in place
#
# A thin wrapper over `mintswarm-runner tool artefact` (`publish` for the first two forms, `state`
# for the third), with `--repo "$MSW_REPO"` (common.sh). The runner does the work: it names the
# artefact by the rendered rule (`tool artefact-name`), counting the round per issue and kind,
# never publishes identical canonical bytes twice and never overwrites an artefact, reads the
# artefact back by number and prints one binding line, `<kind> <sha256> <number> <html_url>`; on
# a read-back whose canonical sha256 differs it exits 1 with nothing on stdout. `--state` prints
# the pipeline state's URL. Its stdout and exit code pass through unchanged.
#
# PATH may be relative to the caller's directory. The token is $MSW_TOKEN when set, otherwise a
# bee token with issues write minted through `runner-at-base.sh --server --head origin/<work
# branch> token --role bee`, with the dogfood's setup file as its record option; it is never
# printed and reaches the runner only through its environment. The runner is $MSW_RUST_BIN when set (selftest.sh), otherwise the one
# runner-at-base.sh builds at origin/<work branch>.
#
# Bad arguments exit 2, before any token is minted or the runner is started.
set -euo pipefail

# shellcheck source=common.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

usage() {
  printf '%s\n' "usage: publish.sh --issue N (--result PATH | --kind KIND --file PATH | --state PATH)" >&2
  exit 2
}

issue="" result="" kind="" file="" state=""
while [ $# -gt 0 ]; do
  [ $# -ge 2 ] && [ -n "$2" ] || usage
  case "$1" in
    --issue) [ -z "$issue" ] || usage; issue="$2" ;;
    --result) [ -z "$result" ] || usage; result="$2" ;;
    --kind) [ -z "$kind" ] || usage; kind="$2" ;;
    --file) [ -z "$file" ] || usage; file="$2" ;;
    --state) [ -z "$state" ] || usage; state="$2" ;;
    *) usage ;;
  esac
  shift 2
done

case "$issue" in
  [1-9] | [1-9]*[0-9]) case "$issue" in *[!0-9]*) usage ;; esac ;;
  *) usage ;;
esac

absolute() {
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$(pwd)" "$1" ;;
  esac
}

if [ -n "$result" ] && [ -z "$kind$file$state" ]; then
  args=(publish --repo "$MSW_REPO" --issue "$issue" --result "$(absolute "$result")")
elif [ -n "$kind" ] && [ -n "$file" ] && [ -z "$result$state" ]; then
  args=(publish --repo "$MSW_REPO" --issue "$issue" --kind "$kind" --file "$(absolute "$file")")
elif [ -n "$state" ] && [ -z "$result$kind$file" ]; then
  args=(state --repo "$MSW_REPO" --issue "$issue" --file "$(absolute "$state")")
else
  usage
fi

# MSW_HERE is .mintswarm/dogfood/github; the repository root is three levels up.
top="$(cd "$MSW_HERE/../../.." && pwd)"

if [ -n "${MSW_RUST_BIN:-}" ]; then
  runner() { "$MSW_RUST_BIN" tool artefact "$@"; }
else
  work="$(msw_work_branch)" || exit 2
  runner() { (cd "$top" && bash .mintswarm/dogfood/runner-at-base.sh --head "origin/$work" artefact "$@"); }
fi

if [ -z "${MSW_TOKEN:-}" ]; then
  work="${work:-}"
  [ -n "$work" ] || { work="$(msw_work_branch)" || exit 2; }
  MSW_TOKEN="$(cd "$top" && bash .mintswarm/dogfood/runner-at-base.sh --server --head "origin/$work" \
    token --role bee --repo "$MSW_REPO" --project-setup "$top/.mintswarm/dogfood/project-setup.yaml" \
    --permissions '{"issues":"write"}')" || {
    printf '%s\n' "publish.sh: minting a bee token failed" >&2
    exit 2
  }
fi
export MSW_TOKEN

runner "${args[@]}"
