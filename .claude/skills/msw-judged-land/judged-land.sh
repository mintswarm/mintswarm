#!/usr/bin/env bash
# judged-land.sh ISSUE SLUG : lands a job's PR under the judged landing policy of the base config
#   (approval.landing and pipeline.landing), through `mintswarm-server tool land --judged N`, N the
#   landing decision record's artefact number from the binding line landing-post.sh keeps in
#   outputs/landing-record.binding. The keeper's judged approval checks the record and the PR
#   (a usable floor with no hit but one of `steers` that the judge's steer verdicts settle,
#   confidence at the threshold, no unwaived hard trigger, the record bound to the PR head, green
#   checks, a safe verdict of the landing judge on each changed path of the protected list and on
#   each waived hard trigger, a `followed` verdict on each steer of the record and no other steer
#   verdict, and the live steers of the PR and the issue as the judge read them, with no reject and
#   no open request for changes) before any write. For a PR
#   wholly in the folders of pipeline.experimental_folders it ignores the judgement, but for the
#   safety verdicts on protected paths and every steer verdict, and every floor rule but checks,
#   review, steers and review-requests. Only then does it resolve the answered bot threads, post the
#   keeper's APPROVE review and approval steer and land the PR. msw_land passes the job's address
#   and review artefact numbers and, once merged, records pr_merged and the item root. Then
#   finish.sh, and last the keeper's review, from the subcommand's `approved:` lines, as the
#   landing's decision_taken by a delegated actor.
# Refuses factory-branch first; no-job-dir; no-landing-record, offline before any tracker call, when
#   outputs/landing-record.binding is missing or holds no artefact number; pr-not-found;
#   fact-not-recorded after finish.sh when a fact was not recorded. When tool land does not land
#   the PR, its refusals pass through on stderr and the script exits with its exit code: 1 for a
#   refusal or a failure reaching GitHub, 2 for a usage or config refusal; a review it posted
#   before is still recorded as the decision_taken.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch

[ "$#" -eq 2 ] || msw_fail "usage: judged-land.sh ISSUE SLUG"
issue="$1" slug="$2"
job="$(msw_job_dir "$issue" "$slug")"
bound="$job/outputs/landing-record.binding"
binding="$(cat "$bound" 2>/dev/null || true)"
record="$(msw_binding_number "$binding")" ||
    msw_refuse no-landing-record "$bound is missing or holds no artefact number; run msw-landing-post to publish the landing record"

msw_fetch
cd "$MSW_ROOT"
branch="mintswarm/$issue-$slug"
git fetch -q origin "$branch:refs/remotes/origin/$branch" || msw_fail "cannot fetch $branch"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch $branch"
head="$(git rev-parse "origin/$branch")"
out="$(mktemp)"
trap 'rm -f "$out"' EXIT
status=0
msw_land "$pr" "$head" "$issue" "$slug" "$record" >"$out" || status=$?
cat "$out"
review_url="$(sed -n 's/^approved: //p' "$out")"
review_at="$(sed -n 's/^approved_at: //p' "$out")"
reviewer="$(sed -n 's/^approved_by: //p' "$out")"
record_decision() {
    msw_fact decision --issue "$issue" --kind landing_approval --stage landing --stage review --stage address \
        --url "$review_url" --time "$review_at" --actor-kind delegated --actor "$reviewer" --verdict approved
}
if [ "$status" -ne 0 ]; then
    [ -z "$review_url" ] || record_decision
    printf '%s: tool land --judged did not land PR #%s\n' "$(basename "$0")" "$pr" >&2
    exit "$status"
fi
bash "$(msw_helper finish.sh)" "$issue" "$slug"
record_decision
msw_facts_done
