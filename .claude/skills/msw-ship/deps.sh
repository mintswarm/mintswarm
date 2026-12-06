#!/usr/bin/env bash
# deps.sh ISSUE SLUG : lays out the review stage's dependency inputs under inputs/dependencies:
#   tool new-packages, then tool prefetch and tool screen review, each built at the work branch.
#   The msw-ship skill owns it; ship and address call it after their tool.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 2 ] || msw_fail "usage: deps.sh ISSUE SLUG"
issue="$1" slug="$2"
msw_job_dir "$issue" "$slug" >/dev/null
worktree="$(msw_worktree "$issue" "$slug")"
msw_setup
cd "$worktree"
base="$(git merge-base HEAD "origin/$MSW_WORK_BRANCH")" || msw_fail "no merge base with origin/$MSW_WORK_BRANCH"
out=.mintswarm/job/inputs/dependencies
rm -rf "$out"
mkdir -p "$out"
msw_tool --head "origin/$MSW_WORK_BRANCH" new-packages --worktree . --base "$base" --head HEAD --out "$out" | tail -1
if [ -f "$out/packages.json" ]; then
    msw_tool --head "origin/$MSW_WORK_BRANCH" prefetch --dir "$out" | tail -1
    msw_tool --head "origin/$MSW_WORK_BRANCH" screen review --dir "$out" | tail -1
else
    rmdir "$out" 2>/dev/null || true
fi
