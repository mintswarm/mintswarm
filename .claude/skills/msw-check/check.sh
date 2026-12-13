#!/usr/bin/env bash
# check.sh ISSUE SLUG review|address ROUND : the keeper check a review or address round shows while
#   it runs, posted right before the round's stage is dispatched (.mintswarm/dogfood/github/README.md,
#   "Keeper checks"). `review` sets mintswarm/review to in_progress on the job worktree's HEAD, the
#   commit under review; `address` sets mintswarm/address to in_progress on the head of kept round
#   review-ROUND, only when the round answers that bee review round (msw_address_due), and otherwise
#   prints `no address check: <reason>` and posts nothing. A post that fails is reported with
#   `check not posted: ...` and the script still exits 0.
# Refuses no-job-dir; pr-not-found.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 4 ] || msw_fail "usage: check.sh ISSUE SLUG review|address ROUND"
issue="$1" slug="$2" kind="$3" round="$4"
case "$kind" in review | address) ;; *) msw_fail "unknown check $kind: review or address" ;; esac
case "$round" in "" | 0* | *[!0-9]*) msw_fail "ROUND must be a positive integer, not '$round'" ;; esac
msw_job_dir "$issue" "$slug" >/dev/null
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
msw_fetch
job="mintswarm-$issue-$slug"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
if [ "$kind" = review ]; then
    sha="$(git -C "$(msw_worktree "$issue" "$slug")" rev-parse HEAD)" || msw_fail "cannot read the job worktree's HEAD"
    msw_check_session "$tmp/session.json" "job=$job" "round:=$round" "cap=$(msw_review_cap)" state=in_progress
    msw_check_run "$pr" mintswarm/review in_progress "$sha" "$job/review-$round" "" "" "" review-title.md "" \
        "session=$tmp/session.json"
    exit 0
fi
if ! reviewed="$(msw_address_due "$issue" "$slug" "$round")"; then
    echo "no address check: $reviewed"
    exit 0
fi
msw_check_session "$tmp/session.json" "job=$job" "round:=$round" "cap=$(msw_review_cap)" state=in_progress \
    "reviewed=$reviewed"
msw_check_run "$pr" mintswarm/address in_progress "$reviewed" "$job/address-$round" "" "" "" address-title.md "" \
    "session=$tmp/session.json"
