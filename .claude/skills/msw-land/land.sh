#!/usr/bin/env bash
# land.sh PR : lands a job's PR the maintainer approved on GitHub: requires APPROVED, CLEAN or
#   BLOCKED (the keeper's land operation resolves the answered threads that keep it blocked), and
#   not a draft, posts the keeper's approval steer quoting the review time, runs `mintswarm-server
#   tool land` through msw_land, then finish.sh for the job its head branch
#   mintswarm/<issue>-<slug> names (Session procedure, step 13). msw_land passes the job's address
#   and review artefact numbers and, once merged, records pr_merged and the item root. Last, the
#   latest APPROVED review across every page of the PR's reviews as the landing's decision_taken.
# land.sh --glossary PR : lands a green glossary PR with `mintswarm-server tool land --glossary`
#   and no steer (step 18).
# Refuses factory-branch first; pr-not-approved; checks-not-green; fact-not-recorded after
#   finish.sh when a fact was not recorded.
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
    msw_server tool land "$pr" --repo "$MSW_REPO" --setup "$MSW_DOGFOOD/project-setup.yaml" \
        --base "origin/$MSW_WORK_BRANCH" --sha "$head" --glossary ||
        msw_fail "tool land did not merge PR #$pr"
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
    case "$state" in "APPROVED CLEAN draft=false" | "APPROVED BLOCKED draft=false") break ;; esac
    sleep 5
done
case "$state" in
"APPROVED CLEAN draft=false" | "APPROVED BLOCKED draft=false") ;;
*) msw_refuse pr-not-approved "PR #$pr is $state, not APPROVED CLEAN or BLOCKED" ;;
esac
at="$(msw_gh pr view "$pr" --json reviews --jq '[.reviews[] | select(.state == "APPROVED") | .submittedAt] | last')"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
{
    printf '<!-- mintswarm: steer -->\n<!-- mintswarm: steer approval -->\nApproved head: %s\n\n' "$head"
    printf '> Approved by the maintainer in GitHub (review, %s).\n' "$at"
} >"$tmp/approve.md"
echo "steer $(msw_keeper_comment "$pr" "$tmp/approve.md")"
msw_land "$pr" "$head" "$issue" "$slug" || msw_fail "tool land did not merge PR #$pr"
bash "$(msw_helper finish.sh)" "$issue" "$slug"
# Every page of the reviews, slurped (gh refuses --slurp with --jq): the latest APPROVED one by submitted_at.
if msw_gh api --paginate --slurp "repos/{owner}/{repo}/pulls/$pr/reviews?per_page=100" >"$tmp/reviews.json"; then
    review="$(python3 -I -c '
import json, sys
pages = json.load(open(sys.argv[1]))
reviews = [r for page in pages for r in (page if isinstance(page, list) else [page])]
approved = [r for r in reviews if isinstance(r, dict) and r.get("state") == "APPROVED"]
if approved:
    r = max(approved, key=lambda r: r.get("submitted_at") or "")
    login = (r.get("user") or {}).get("login", "")
    if login:
        print(r.get("html_url", ""), r.get("submitted_at", ""), login)
' "$tmp/reviews.json" 2>/dev/null)" || review=""
else
    review=""
fi
read -r review_url review_at reviewer <<<"$review" || true
if [ -n "${reviewer:-}" ] && [ "$reviewer" != null ]; then
    msw_fact decision --issue "$issue" --kind landing_approval --stage landing --stage review --stage address \
        --url "$review_url" --time "$review_at" --actor-kind human --actor "$reviewer" --verdict approved
else
    printf 'fact not recorded: decision landing_approval: no APPROVED review of PR #%s read\n' "$pr" >&2
    MSW_FACT_FAILED=1
fi
msw_facts_done
