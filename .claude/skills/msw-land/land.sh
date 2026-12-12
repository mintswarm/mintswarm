#!/usr/bin/env bash
# land.sh PR : closes out a job PR the plane's keeper merged (Session procedure, steps 13 and 14,
#   the plane-facts pass): takes only a mintswarm/<issue>-<slug> head, requires the PR merged with
#   a keeper merge-ready record naming its head, then records pr_merged at mergedAt, the item root
#   when the PR closes the issue, and the latest APPROVED review across every page of the PR's
#   reviews as the landing's decision_taken; runs finish.sh for the job; last, checks the head
#   branch: it reads git/ref/heads/<branch> once and, while the branch is still there, up to five
#   more times 2 s apart, prints `head_branch: deleted`, `head_branch: kept at <sha>` or
#   `head_branch: unknown (<reason>)`, and deletes a kept or unknown branch as the bee.
# land.sh --glossary PR : lands a green glossary PR with `mintswarm-server tool land --glossary`
#   and no steer (step 18), then acts on that tool's own `head_branch:` line the same way, without
#   reading the branch again.
# Refuses factory-branch first; pr-not-merged; checks-not-green; branch-not-deleted after the last
#   write and fact when the head branch could not be deleted; fact-not-recorded when a fact was not
#   recorded.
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
branch="$(msw_gh pr view "$pr" --json headRefName --jq .headRefName)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
branch_failed=""

# head_ref: what the head branch is now, as one line: `deleted` (the ref reads 404), `kept <sha>`
# or `unknown <reason>` (any other failure).
head_ref() {
    local out status=0
    out="$(msw_gh api "repos/{owner}/{repo}/git/ref/heads/$branch" --jq .object.sha 2>&1)" || status=$?
    if [ "$status" -eq 0 ] && [ -n "$out" ]; then
        printf 'kept %s\n' "$out"
    elif grep -q 'HTTP 404' <<<"$out"; then
        echo deleted
    else
        printf 'unknown %s\n' "$(head -1 <<<"${out:-no answer}")"
    fi
}

# delete_head FATE: for a branch kept or unknown, deletes it as the bee. A DELETE answered 422
# "Reference does not exist", or a ref that reads 404 after the DELETE, is deleted too; any other
# failure is printed with the PR's link and sets branch_failed.
delete_head() {
    local out status=0
    [ "$1" != deleted ] || return 0
    out="$(msw_gh api --method DELETE "repos/{owner}/{repo}/git/refs/heads/$branch" 2>&1)" || status=$?
    if [ "$status" -eq 0 ] || grep -q 'Reference does not exist' <<<"$out" || [ "$(head_ref)" = deleted ]; then
        echo "head branch $branch deleted as the bee"
        return 0
    fi
    printf 'branch not deleted: %s of https://github.com/%s/pull/%s: %s\n' "$branch" "$MSW_REPO" "$pr" \
        "$(head -1 <<<"${out:-no answer}")" >&2
    branch_failed=1
}

if [ "$glossary" = 1 ]; then
    head="$(msw_gh pr view "$pr" --json headRefOid --jq .headRefOid)"
    checks_exit=0
    buckets="$(msw_gh pr checks "$pr" --json bucket --jq '[.[].bucket] | unique | join(",")')" || checks_exit=$?
    case "$checks_exit:$buckets" in
    0:pass | 0:pass,skipping | 0:skipping,pass) ;;
    *) msw_refuse checks-not-green "PR #$pr checks are not all green (${buckets:-none})" ;;
    esac
    msw_server tool land "$pr" --repo "$MSW_REPO" --setup "$MSW_DOGFOOD/project-setup.yaml" \
        --base "origin/$MSW_WORK_BRANCH" --sha "$head" --glossary >"$tmp/land" ||
        { cat "$tmp/land"; msw_fail "tool land did not merge PR #$pr"; }
    cat "$tmp/land"
    line="$(sed -n 's/^head_branch: //p' "$tmp/land" | head -1)"
    case "$line" in
    deleted) delete_head deleted ;;
    "kept at "*) delete_head kept ;;
    *) delete_head unknown ;;
    esac
    [ -z "$branch_failed" ] ||
        msw_refuse branch-not-deleted "the head branch $branch of PR #$pr is still there; delete it by hand"
    exit 0
fi

case "$branch" in
mintswarm/[0-9]*-?*) ;;
*) msw_fail "PR #$pr's head $branch is not a job branch" ;;
esac
job="${branch#mintswarm/}"
issue="${job%%-*}" slug="${job#*-}"
view="$(msw_gh pr view "$pr" --json state,mergedAt,headRefOid --jq '"\(.state) \(.mergedAt) \(.headRefOid)"')" ||
    msw_fail "cannot read PR #$pr"
read -r state merged_at head <<<"$view"
[ "$state" = MERGED ] || msw_refuse pr-not-merged "PR #$pr is $state, not merged"
keeper="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities | sed -n 2p)"
[ -n "$keeper" ] || msw_fail "preconditions.py identities printed no keeper login"
msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$pr/comments?per_page=100" >"$tmp/comments.json" ||
    msw_fail "cannot read the comments of PR #$pr"
# The keeper's merge-ready record at the head: its marker line first, its `Head:` line the first
# line after it that is not blank.
ready="$(python3 -I -c '
import json, sys
pages, keeper, head = json.load(open(sys.argv[1])), sys.argv[2], sys.argv[3]
items = [c for page in pages for c in (page if isinstance(page, list) else [page])]
for c in items:
    lines = [line.strip() for line in str(c.get("body") or "").replace("\r\n", "\n").split("\n")]
    rest = [line for line in lines[1:] if line]
    if (c.get("user") or {}).get("login") == keeper and lines[0] == "<!-- mintswarm: merge ready -->" \
            and rest and rest[0].startswith("Head: ") and rest[0][len("Head: "):].strip("\x60") == head:
        print(c.get("html_url", ""))
' "$tmp/comments.json" "$keeper" "$head")"
[ -n "$ready" ] || msw_refuse pr-not-merged "PR #$pr has no keeper merge-ready record at its head $head"
echo "merged #$pr at $head ($ready)"

closes=0
if msw_gh pr view "$pr" --json closingIssuesReferences --jq '.closingIssuesReferences[].number' |
    grep -qxF "$issue"; then
    closes=1
fi
msw_merged_facts "$pr" "$issue" "$merged_at" "$closes"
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
bash "$(msw_helper finish.sh)" "$issue" "$slug"

fate="$(head_ref)"
for _ in 1 2 3 4 5; do
    [ "${fate%% *}" = kept ] || break
    sleep 2
    fate="$(head_ref)"
done
case "$fate" in
deleted) echo "head_branch: deleted" ;;
kept\ *) echo "head_branch: kept at ${fate#kept }" ;;
*) echo "head_branch: unknown (${fate#unknown })" ;;
esac
delete_head "${fate%% *}"
[ -z "$branch_failed" ] ||
    msw_refuse branch-not-deleted "the head branch $branch of PR #$pr is still there; delete it by hand"
msw_facts_done
