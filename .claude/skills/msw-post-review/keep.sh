#!/usr/bin/env bash
# keep.sh ISSUE SLUG [--no-address] : keeps the job's current review round, as the next review-K,
#   at the worktree's HEAD, with tool keep-round, into the runner-state rounds directory
#   ($XDG_STATE_HOME, or $HOME/.local/state, then mintswarm/jobs/mintswarm-<issue>-<slug>/rounds).
#   The gates rounds are kept by tool ship and tool address when they run with --local-gates.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -ge 2 ] || msw_fail "usage: keep.sh ISSUE SLUG [--no-address]"
issue="$1" slug="$2"
shift 2
msw_job_dir "$issue" "$slug" >/dev/null
rounds="$(msw_rounds_dir "$issue" "$slug")"
mkdir -p "$rounds"
cd "$(msw_worktree "$issue" "$slug")"
kept="$(find "$rounds" -mindepth 1 -maxdepth 1 -name 'review-*' | wc -l | tr -d ' ')"
round=$((kept + 1))
head="$(git rev-parse HEAD)"
msw_tool --head "origin/$(msw_work_branch)" keep-round --worktree . review "$round" --head "$head" --rounds "$rounds" "$@"
echo "kept review-$round at ${head:0:7} in $rounds"
