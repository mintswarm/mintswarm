#!/usr/bin/env bash
# pr-ready.sh ISSUE SLUG PACKAGE_FILE : posts the PR approval package, marks the PR ready, requests
#   review from the code owners with `mintswarm-server request-review` and assigns them (Session
#   procedure, steps 3 and 4), then writes the Pipeline state and `awaiting merge`. When the
#   request exits 3, the others were requested but an approval group's own code owners could not
#   be asked: it goes on, writes `review requested in part` in the Pipeline state, and refuses
#   review-partial after its last tracker write and fact; the tracker writes stand, and the skill
#   is not run again for it. Any other failure of the request stops it there. Last, it records the package's decision_requested
#   (landing_approval) with msw_fact, and exits 1 (fact-not-recorded) when it was not recorded.
#   After the assignment it sets the keeper check mintswarm/landing on the landing head with
#   msw_landing_verdict: success when the judged landing's dry run (tool land --judged N --dry-run
#   on the record landing-post.sh keeps) passes, the auto-approval band, and action_required
#   otherwise, when the PR goes to the maintainer; with the landing artefact of
#   outputs/landing-artefact.binding as the details URL and landing.json as the text. This is the
#   first landing pass's verdict, as the PR was a draft when landing-post.sh ran. It posts nothing
#   after a floor hit (landing-post.sh posted failure) or without outputs/landing-record.binding,
#   printing why. A failed post is reported and the script goes on.
# Refuses pr-not-found when the job has no PR; no-job-dir; review-partial as above, which wins over
#   fact-not-recorded when both apply.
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
requested="review requested"
msw_fetch
cd "$MSW_ROOT"
read -r package_url package_at < <(msw_comment_at "$pr" "$package")
echo "package $package_url"
msw_gh pr ready "$pr"
status=0
msw_server request-review --repo "$MSW_REPO" "$pr" --base "$base" || status=$?
case "$status" in
0) ;;
3) requested="review requested in part" ;;
*) msw_fail "mintswarm-server request-review exited $status" ;;
esac
msw_as_keeper python3 -I "$MSW_GITHUB/assign-approvers.py" assign "$pr" pr --base "$base" --branch "$branch"
msw_landing_verdict "$pr" "$issue" "$slug"
msw_pipeline_state "$issue" "Awaiting approval, PR #$pr" "Reviews done; approval package posted; PR ready; $requested; assigned"
msw_state "$issue" "awaiting merge"
msw_fact request --issue "$issue" --kind landing_approval --stage landing --stage review --stage address \
    --url "$package_url" --time "$package_at"
[ "$requested" = "review requested" ] ||
    msw_refuse review-partial "an approval group of PR #$pr has no code owner who could be asked; see the notes above"
msw_facts_done
