#!/usr/bin/env bash
# save-output.sh analysis|plan|design|decomposition ISSUE SLUG DOCUMENT [--round N] : saves a stage's
#   document and its result record into the job and lays both out for the next stage with tool
#   job-inputs. DOCUMENT is a saved stage document (first bytes `---` and LF) or a harness
#   transcript, saved with tool save-output --round N.
#   analysis: publishes the analysis artefact from its result record through the publish helper,
#   writes the short title, sets the pipeline state to Planning.
#   plan: sets planning; it runs no screen and no floor. A plan that differs from the one an open
#   return names answers that return, so inputs/return-plan.md goes (msw_lay_returns); with the
#   same plan the return stays open.
#   decomposition: a changed decomposition answers its open return (inputs/return-decomposition.md) likewise.
# save-output.sh plan-floor ISSUE SLUG : runs the dependency screen (tool screen plan) and the plan
#   floor once on the job's laid-out inputs/artefacts/plan.md, keeps the floor as floor-run1.json and
#   sets planning. Under the approval mode `human` at the job base it runs the screen alone and sets
#   planning, as the floor does not run there. Run once on the plan that leaves the artefact review rounds (Session procedure,
#   step 23).
# Refuses document-invalid, no-job-dir; plan-floor refuses unsafe-verdict while a return of the plan
#   is open, and unreadable-input on a config that does not read, before the screen and the floor.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

usage="usage: save-output.sh analysis|plan|design|decomposition ISSUE SLUG DOCUMENT [--round N] | plan-floor ISSUE SLUG"

if [ "${1:-}" = plan-floor ]; then
    [ "$#" -eq 3 ] || msw_fail "$usage"
    issue="$2" slug="$3"
    job="$(msw_job_dir "$issue" "$slug")"
    worktree="$(msw_worktree "$issue" "$slug")"
    [ -f "$job/inputs/artefacts/plan.md" ] ||
        msw_fail "no laid-out plan $job/inputs/artefacts/plan.md; save the plan with save-output.sh plan first"
    msw_refuse_open_return "$issue" "$slug" plan
    msw_fetch
    base="$(msw_job_base "$job")"
    components="$(msw_components "$job")"
    [ -n "$components" ] || msw_fail "inputs/issue.md names no components"
    approval_mode="$(msw_plan_mode "$issue" "$slug")"
    (cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" screen plan --plan .mintswarm/job/inputs/artefacts/plan.md \
        --root . --out .mintswarm/job/outputs/screen.json | tail -1)
    if [ "$approval_mode" = human ]; then
        msw_state "$issue" planning
        echo "#$issue dependency screen run on $job/inputs/artefacts/plan.md; the approval mode is human, so no floor runs"
        exit 0
    fi
    floor=0
    (cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" plan-floor --worktree . --plan .mintswarm/job/inputs/artefacts/plan.md --components "$components" \
        --base "$base" --issue-document .mintswarm/job/inputs/issue.md \
        --analysis .mintswarm/job/inputs/artefacts/analysis.md --screen .mintswarm/job/outputs/screen.json) || floor=$?
    echo "plan floor exit $floor"
    [ -f "$job/outputs/floor.json" ] || msw_fail "the plan floor wrote no floor.json"
    cp "$job/outputs/floor.json" "$job/outputs/floor-run1.json"
    msw_state "$issue" planning
    echo "#$issue plan floor run on $job/inputs/artefacts/plan.md"
    exit 0
fi

[ "$#" -eq 4 ] || [ "$#" -eq 6 ] || msw_fail "$usage"
kind="$1" issue="$2" slug="$3" document="$(msw_abs "$4")" round=1
if [ "$#" -eq 6 ]; then
    [ "$5" = "--round" ] || msw_fail "unknown option $5"
    round="$6"
fi
case "$kind" in
analysis | plan | design | decomposition) ;;
*) msw_fail "the kind must be analysis, plan, design or decomposition" ;;
esac
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
msw_save_document "$document" "$job/outputs/$kind.md" "$round"
(cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" job-inputs --worktree . "$job/outputs/$kind.result.json") ||
    msw_fail "tool job-inputs could not lay out $job/outputs/$kind.md and its record in inputs/artefacts"
msw_fetch

case "$kind" in
analysis)
    msw_publish "$issue" "$job/outputs/analysis.result.json"
    # short-title read prints `short title: NAME`; the field takes the bare NAME.
    if name="$(python3 -I "$MSW_GITHUB/msw-state.py" short-title read "$job/outputs/analysis.md")" &&
        name="${name#short title: }" && [ -n "$name" ]; then
        msw_short_title "$issue" "$name"
    else
        echo "#$issue: the analysis has no usable short title; none written"
    fi
    msw_pipeline_state "$issue" "Planning" "Analysis done (artefact); plan dispatched"
    msw_state "$issue" planning
    ;;
plan)
    msw_lay_returns "$issue" "$slug" plan
    msw_state "$issue" planning
    ;;
decomposition) msw_lay_returns "$issue" "$slug" decomposition ;;
esac
echo "#$issue $kind saved to $job/outputs/$kind.md"
