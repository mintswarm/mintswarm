#!/usr/bin/env bash
# pr-ready.sh ISSUE SLUG PACKAGE_FILE : posts the PR approval package, marks the PR ready, requests
#   review from the code owners and assigns them (Session procedure, steps 3 and 4), then writes
#   the Pipeline state and `awaiting merge`. Last, it records the package's decision_requested
#   (landing_approval) with msw_fact, and exits 1 (fact-not-recorded) when it was not recorded.
# Refuses pr-not-found when the job has no PR; no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 3 ] || msw_fail "usage: pr-ready.sh ISSUE SLUG PACKAGE_FILE"
issue="$1" slug="$2" package="$(msw_abs "$3")"
job="$(msw_job_dir "$issue" "$slug")"
[ -f "$package" ] || msw_fail "no package file $package"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
base="$(msw_job_base "$job")"
branch="mintswarm/$issue-$slug"
msw_fetch
cd "$MSW_ROOT"
read -r package_url package_at < <(msw_comment_at "$pr" "$package")
echo "package $package_url"
msw_gh pr ready "$pr"
python3 -I "$MSW_GITHUB/request-review.py" "$pr" --branch "$branch" --base "$base"
msw_as_keeper python3 -I "$MSW_GITHUB/assign-approvers.py" assign "$pr" pr --base "$base" --branch "$branch"
msw_pipeline_state "$issue" "Awaiting approval, PR #$pr" "Reviews done; approval package posted; PR ready; review requested; assigned"
msw_state "$issue" "awaiting merge"
msw_fact request --issue "$issue" --kind landing_approval --stage landing --stage review --stage address \
    --url "$package_url" --time "$package_at"
msw_facts_done
