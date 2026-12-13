#!/usr/bin/env bash
# pr-ready.sh ISSUE SLUG PACKAGE_FILE : posts the PR approval package, marks the PR ready, requests
#   review from the code owners and assigns them (Session procedure, steps 3 and 4), then writes
#   the Pipeline state and `awaiting merge`. Last, it records the package's decision_requested
#   (landing_approval) with msw_fact, and exits 1 (fact-not-recorded) when it was not recorded.
#   After the assignment it sets the keeper check mintswarm/landing on the landing head: success
#   when the judged landing's dry run (msw_judged_dry_run, tool land --judged N --dry-run on the
#   record landing-post.sh keeps) passes, the auto-approval band, and action_required otherwise,
#   when the PR goes to the maintainer; with the landing artefact of
#   outputs/landing-artefact.binding as the details URL and landing.json as the text. It posts
#   nothing after a floor hit (landing-post.sh posted failure) or without
#   outputs/landing-record.binding, printing why. A failed post is reported and the script goes on.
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
record="$(msw_binding_number "$(cat "$job/outputs/landing-record.binding" 2>/dev/null || true)")" || record=""
if [ -z "$record" ] || [ ! -f "$job/landing-head" ]; then
    echo "no landing verdict check: no landing record or landing head; run msw-landing-pre and msw-landing-post first"
elif [ -n "$(msw_floor_hits "$job" || echo unusable)" ]; then
    echo "no landing verdict check: the landing floor has an unwaived hit, which landing-post posted"
else
    head="$(cat "$job/landing-head")"
    url="$(msw_binding_url "$(cat "$job/outputs/landing-artefact.binding" 2>/dev/null || true)")" || url=""
    state=success
    msw_judged_dry_run "$pr" "$head" "$issue" "$slug" "$record" || state=action_required
    checks="$(mktemp -d)"
    msw_check_session "$checks/session.json" "job=mintswarm-$issue-$slug" "state=$state"
    msw_check_run "$pr" mintswarm/landing "$state" "$head" "mintswarm-$issue-$slug/landing" "$url" "" \
        "$job/outputs/landing.json" landing-title.md "" "session=$checks/session.json" \
        "landing=$job/outputs/landing.json"
    rm -rf "$checks"
fi
msw_pipeline_state "$issue" "Awaiting approval, PR #$pr" "Reviews done; approval package posted; PR ready; review requested; assigned"
msw_state "$issue" "awaiting merge"
msw_fact request --issue "$issue" --kind landing_approval --stage landing --stage review --stage address \
    --url "$package_url" --time "$package_at"
msw_facts_done
