#!/usr/bin/env bash
# land.sh PR : lands a job's PR the maintainer approved on GitHub: requires APPROVED and CLEAN and
#   not a draft, posts the keeper's approval steer quoting the review time, runs land.py, then
#   finish.sh for the job its head branch mintswarm/<issue>-<slug> names (Session procedure, step 13).
# land.sh --glossary PR : lands a green glossary PR with land.py --glossary and no steer (step 18).
# Refuses factory-branch first; pr-not-approved; checks-not-green.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch

glossary=0
if [ "${1:-}" = "--glossary" ]; then
    glossary=1
    shift
fi
[ "$#" -eq 1 ] || msw_fail "usage: land.sh [--glossary] PR"
pr="$1"
case "$pr" in '' | *[!0-9]*) msw_fail "not a PR number: $pr" ;; esac
msw_fetch
cd "$MSW_ROOT"
head="$(msw_gh pr view "$pr" --json headRefOid --jq .headRefOid)"

if [ "$glossary" = 1 ]; then
    checks_exit=0
    buckets="$(msw_gh pr checks "$pr" --json bucket --jq '[.[].bucket] | unique | join(",")')" || checks_exit=$?
    case "$checks_exit:$buckets" in
    0:pass | 0:pass,skipping | 0:skipping,pass) ;;
    *) msw_refuse checks-not-green "PR #$pr checks are not all green (${buckets:-none})" ;;
    esac
    python3 -I "$MSW_GITHUB/land.py" "$pr" --sha "$head" --base "origin/$MSW_WORK_BRANCH" --glossary ||
        msw_fail "land.py did not merge PR #$pr"
    exit 0
fi

branch="$(msw_gh pr view "$pr" --json headRefName --jq .headRefName)"
case "$branch" in
mintswarm/[0-9]*-?*) ;;
*) msw_fail "PR #$pr's head $branch is not a job branch" ;;
esac
job="${branch#mintswarm/}"
issue="${job%%-*}" slug="${job#*-}"
state=""
for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    state="$(msw_gh pr view "$pr" --json reviewDecision,mergeStateStatus,isDraft --jq '"\(.reviewDecision) \(.mergeStateStatus) draft=\(.isDraft)"')"
    [ "$state" = "APPROVED CLEAN draft=false" ] && break
    sleep 5
done
[ "$state" = "APPROVED CLEAN draft=false" ] || msw_refuse pr-not-approved "PR #$pr is $state, not APPROVED CLEAN"
at="$(msw_gh pr view "$pr" --json reviews --jq '[.reviews[] | select(.state == "APPROVED") | .submittedAt] | last')"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
{
    printf '<!-- mintswarm: steer -->\n<!-- mintswarm: steer approval -->\nApproved head: %s\n\n' "$head"
    printf '> Approved by the maintainer in GitHub (review, %s).\n' "$at"
} >"$tmp/approve.md"
echo "steer $(msw_keeper_comment "$pr" "$tmp/approve.md")"
python3 -I "$MSW_GITHUB/land.py" "$pr" --sha "$head" --base "origin/$MSW_WORK_BRANCH" || msw_fail "land.py did not merge PR #$pr"
bash "$(msw_helper finish.sh)" "$issue" "$slug"
