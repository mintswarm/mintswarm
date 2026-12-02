#!/usr/bin/env bash
# landing-post.sh ISSUE SLUG : steps 5 and 6 of the landing sequence (landing/decision.py): the
#   landing decision from a fresh base-ref copy, the `Landing assessment` and `Landing record`
#   artefacts, the PR comment as the bee and the PR's verdict band (Session procedure, step 16).
#   Run after msw-landing-pre and the landing stage.
# Refuses no-job-dir; pr-not-found.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 2 ] || msw_fail "usage: landing-post.sh ISSUE SLUG"
issue="$1" slug="$2"
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
components="$(msw_components "$job")"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
[ -f "$job/landing-head" ] || msw_fail "no landing-head; run msw-landing-pre first"
[ -f "$job/outputs/landing.md" ] || msw_fail "no outputs/landing.md; run the landing stage first"
head="$(cat "$job/landing-head")"
msw_setup
cd "$worktree"
base="$(msw_job_base "$job")"
copy="$(mktemp -d)"
tmp="$(mktemp -d)"
trap 'rm -rf "$copy" "$tmp"' EXIT
git archive "$base" .mintswarm/dogfood | tar -x -C "$copy"
plan=.mintswarm/job/held/artefacts/plan.md
[ -f "$plan" ] || plan=.mintswarm/job/inputs/artefacts/plan.md
decision=0
python3 -I "$copy/.mintswarm/dogfood/landing/decision.py" --pr "$pr" --components "$components" --plan "$plan" \
    --base "$base" --head "$head" --facts .mintswarm/job/inputs/landing/facts.json \
    --landing .mintswarm/job/outputs/landing.md >"$tmp/comment.md" || decision=$?
echo "landing decision exit $decision"
[ -f .mintswarm/job/outputs/landing.json ] || msw_fail "the landing decision wrote no landing.json"
assessment="$(msw_publish "$issue" "Landing assessment" "$job/outputs/landing.md")"
record="$(msw_publish "$issue" "Landing record" "$job/outputs/landing.json")"
echo "Landing assessment: $assessment"
echo "Landing record: $record"
if [ -s "$tmp/comment.md" ]; then
    printf '\nLanding assessment: %s · landing record: %s\n' "$assessment" "$record" >>"$tmp/comment.md"
    msw_gh pr comment "$pr" --body-file "$tmp/comment.md" | tail -1
fi
band="$(python3 -I -c 'import json, sys; print((json.load(open(sys.argv[1]))["layers"]["judgement"] or {}).get("band") or "")' \
    .mintswarm/job/outputs/landing.json)"
if [ -n "$band" ]; then
    python3 -I "$MSW_GITHUB/msw-state.py" verdict set "$pr" pr "$band" --base "$base" | tail -1
fi
