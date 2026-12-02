#!/usr/bin/env bash
# judged-land.sh ISSUE SLUG : lands a job's PR under the maintainer's standing judged-80 policy,
#   only when preconditions.py landing passes: first the landing record alone, offline (a usable
#   floor whose hits are waived, confidence of at least 80, no unwaived hard trigger), then the
#   record bound to the PR head, green checks and no protected changed path. Then the fixed
#   threads resolved, the keeper's APPROVE review and approval steer, land.py and finish.sh.
# Refuses factory-branch first; no-job-dir; not-mergeable when the PR does not become mergeable;
#   head-mismatch when the record, the PR head and the pushed branch differ; on a failed check
#   passes its refusal code through, having touched nothing.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch

[ "$#" -eq 2 ] || msw_fail "usage: judged-land.sh ISSUE SLUG"
issue="$1" slug="$2"
job="$(msw_job_dir "$issue" "$slug")"
precondition="$(msw_helper preconditions.py)"
landing="$job/outputs/landing.json"
msw_check python3 -I "$precondition" landing --record "$landing" --record-only

msw_fetch
cd "$MSW_ROOT"
branch="mintswarm/$issue-$slug"
git fetch -q origin "$branch:refs/remotes/origin/$branch" || msw_fail "cannot fetch $branch"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch $branch"
head="$(git rev-parse "origin/$branch")"
judged="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["subject"]["head"]["commit"])' "$landing")"
pr_head="$(msw_gh pr view "$pr" --json headRefOid --jq .headRefOid)"
[ "$judged" = "$head" ] && [ "$pr_head" = "$head" ] ||
    msw_refuse head-mismatch "the landing record judged $judged, the PR head is $pr_head and $branch is at $head"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
checks_exit=0
msw_gh pr checks "$pr" --json bucket,name >"$tmp/checks.json" || checks_exit=$?
merge_base="$(git merge-base "origin/$MSW_WORK_BRANCH" "$head")"
msw_changed_paths "$merge_base" "$head" >"$tmp/changed"
msw_check python3 -I "$precondition" landing --record "$landing" --checks "$tmp/checks.json" \
    --checks-exit "$checks_exit" --changed "$tmp/changed" --head "$head"

state=""
for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    state="$(msw_gh pr view "$pr" --json reviewDecision,mergeStateStatus,isDraft --jq '"\(.reviewDecision) \(.mergeStateStatus) draft=\(.isDraft)"')"
    case "$state" in
    "APPROVED CLEAN draft=false" | "REVIEW_REQUIRED BLOCKED draft=false" | "REVIEW_REQUIRED CLEAN draft=false") break ;;
    esac
    sleep 5
done
case "$state" in
"APPROVED CLEAN draft=false" | "REVIEW_REQUIRED BLOCKED draft=false" | "REVIEW_REQUIRED CLEAN draft=false") ;;
*) msw_refuse not-mergeable "PR #$pr is $state" ;;
esac
record="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$issue/artifacts?per_page=100" \
    --jq '.[] | select(.name == "Landing record") | .html_url' | head -1)"
bash "$(msw_helper resolve-threads.sh)" fixed "$issue" "$pr" "$head"
msw_keeper api -X POST "repos/{owner}/{repo}/pulls/$pr/reviews" -f event=APPROVE -f commit_id="$head" \
    -f body="Judged landing approval under the maintainer's standing judged-80 policy: ${record:-the landing record}" --jq .state
{
    printf '<!-- mintswarm: steer -->\n<!-- mintswarm: steer approval -->\nApproved head: %s\n\n' "$head"
    printf "> Approved by the keeper under the maintainer's standing judged-80 policy (landing record: %s).\n" "${record:-none found}"
} >"$tmp/approve.md"
echo "steer $(msw_keeper_comment "$pr" "$tmp/approve.md")"
python3 -I "$MSW_GITHUB/land.py" "$pr" --sha "$head" --base "origin/$MSW_WORK_BRANCH" || msw_fail "land.py did not merge PR #$pr"
bash "$(msw_helper finish.sh)" "$issue" "$slug"
