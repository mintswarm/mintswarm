#!/usr/bin/env bash
# landing-post.sh ISSUE SLUG : steps 5 and 6 of the landing sequence (landing/decision.py): the
#   landing decision (tool landing-decision through runner-at-base.sh), the landing stage's `landing` artefact and the
#   landing decision record as a `decision` artefact, both published with their kind given through
#   the publish helper, the PR comment as the bee and the PR's verdict band (Session procedure,
#   step 16). The decision record's binding line is kept in outputs/landing-record.binding, which
#   judged-land reads, and the landing artefact's in outputs/landing-artefact.binding, which
#   pr-ready reads. When the floor layer of landing.json is not usable or has a hit other than
#   `steers` (msw_floor_hits), it sets the keeper check
#   mintswarm/landing to failure on the landing head, with landing.json as the text and the
#   landing artefact as the details URL. Otherwise, on a PR that is no longer a draft (a repeat
#   landing pass, after the PR went ready), it posts the verdict with msw_landing_verdict: success
#   or action_required from the judged landing's dry run, as pr-ready.sh does; on a draft the
#   check stays in_progress for pr-ready, as the dry run refuses drafts. A failed post is reported
#   and the script goes on. Run after msw-landing-pre and the landing stage.
#   After the artefacts and the comment, and before the floor, the verdict check and the band,
#   msw_landing_verdicts returns a PR with an unsafe safety verdict, or with a trusted person's
#   steer that it does not follow, to the implement stage (unsafe-verdict), at most three
#   times, and asks for one rerun of the landing stage for a missing safety or steer verdict
#   (missing-verdict), leaving mintswarm/landing in progress; past either limit the PR goes on to a person.
# Refuses no-job-dir; unsafe-verdict while a return of the landing is open, before the decision
#   runs or anything is published; pr-not-found; unsafe-verdict and missing-verdict as above.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 2 ] || msw_fail "usage: landing-post.sh ISSUE SLUG"
issue="$1" slug="$2"
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
msw_refuse_open_return "$issue" "$slug" landing
components="$(msw_components "$job")"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
[ -f "$job/landing-head" ] || msw_fail "no landing-head; run msw-landing-pre first"
[ -f "$job/outputs/landing.md" ] || msw_fail "no outputs/landing.md; run the landing stage first"
head="$(cat "$job/landing-head")"
msw_setup
cd "$worktree"
base="$(msw_job_base "$job")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
plan=.mintswarm/job/held/artefacts/plan.md
[ -f "$plan" ] || plan=.mintswarm/job/inputs/artefacts/plan.md
decision=0
msw_tool --head "origin/$MSW_WORK_BRANCH" landing-decision --worktree . --pr "$pr" --components "$components" \
    --plan "$plan" --base "$base" --head "$head" --facts .mintswarm/job/inputs/landing/facts.json \
    --landing .mintswarm/job/outputs/landing.md >"$tmp/comment.md" || decision=$?
echo "landing decision exit $decision"
[ -f .mintswarm/job/outputs/landing.json ] || msw_fail "the landing decision wrote no landing.json"
assessed="$(msw_publish_kind "$issue" landing "$job/outputs/landing.md")" ||
    msw_fail "the landing artefact was not published"
assessment="$(msw_binding_url "$assessed")" || msw_fail "the publish helper printed no binding: $assessed"
printf '%s\n' "$assessed" >"$job/outputs/landing-artefact.binding"
recorded="$(msw_publish_kind "$issue" decision "$job/outputs/landing.json")" ||
    msw_fail "the landing decision record was not published"
record="$(msw_binding_url "$recorded")" || msw_fail "the publish helper printed no binding: $recorded"
printf '%s\n' "$recorded" >"$job/outputs/landing-record.binding"
echo "Landing assessment: $assessed"
echo "Landing record: $recorded"
if [ -s "$tmp/comment.md" ]; then
    printf '\nLanding assessment: %s · landing record: %s\n' "$assessment" "$record" >>"$tmp/comment.md"
    msw_gh pr comment "$pr" --body-file "$tmp/comment.md" | tail -1
fi
msw_landing_verdicts "$issue" "$slug"
hits="$(msw_floor_hits "$job")" || hits=unusable
if [ -n "$hits" ]; then
    if [ "$hits" = unusable ]; then
        floor='{"usable": false, "hits": []}'
    else
        floor="$(jq -Rn '{usable: true, hits: [inputs]}' <<<"$hits")"
    fi
    msw_check_session "$tmp/session.json" "job=mintswarm-$issue-$slug" state=failure "floor:=$floor"
    msw_check_run "$pr" mintswarm/landing failure "$head" "mintswarm-$issue-$slug/landing" "$assessment" "" \
        "$job/outputs/landing.json" landing-floor-title.md "" "session=$tmp/session.json" \
        "landing=$job/outputs/landing.json"
elif [ "$(msw_pr_draft "$pr" || echo unknown)" = false ]; then
    msw_landing_verdict "$pr" "$issue" "$slug"
else
    echo "no landing verdict check: the PR is a draft or its draft state is unknown; msw-pr-ready posts the verdict"
fi
band="$(python3 -I -c 'import json, sys; print((json.load(open(sys.argv[1]))["layers"]["judgement"] or {}).get("band") or "")' \
    .mintswarm/job/outputs/landing.json)"
if [ -n "$band" ]; then
    msw_as_keeper python3 -I "$MSW_GITHUB/msw-state.py" verdict set "$pr" pr "$band" --base "$base" | tail -1
fi
