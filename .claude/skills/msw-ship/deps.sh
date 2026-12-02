#!/usr/bin/env bash
# deps.sh ISSUE SLUG : lays out the review stage's dependency inputs under inputs/dependencies:
#   tool new-packages, then prefetch.py and screen.py review from a base-ref copy of
#   .mintswarm/dogfood. The msw-ship skill owns it; ship and address call it after their tool.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 2 ] || msw_fail "usage: deps.sh ISSUE SLUG"
issue="$1" slug="$2"
msw_job_dir "$issue" "$slug" >/dev/null
worktree="$(msw_worktree "$issue" "$slug")"
msw_setup
if [ -f /etc/ssl/cert.pem ]; then
    export SSL_CERT_FILE="${SSL_CERT_FILE:-/etc/ssl/cert.pem}" # python.org Python on macOS ships no CA bundle
fi
cd "$worktree"
base="$(git merge-base HEAD "origin/$MSW_WORK_BRANCH")" || msw_fail "no merge base with origin/$MSW_WORK_BRANCH"
out=.mintswarm/job/inputs/dependencies
copy="$(mktemp -d)"
trap 'rm -rf "$copy"' EXIT
git archive "$base" .mintswarm/dogfood | tar -x -C "$copy"
rm -rf "$out"
mkdir -p "$out"
msw_tool new-packages --base "$base" --head HEAD --out "$out" | tail -1
if [ -f "$out/packages.json" ]; then
    python3 -I "$copy/.mintswarm/dogfood/dependencies/prefetch.py" --dir "$out" | tail -1
    python3 -I "$copy/.mintswarm/dogfood/dependencies/screen.py" review --dir "$out" | tail -1
else
    rmdir "$out" 2>/dev/null || true
fi
