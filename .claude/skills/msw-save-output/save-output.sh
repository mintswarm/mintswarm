#!/usr/bin/env bash
# save-output.sh analysis|plan|design|decomposition ISSUE SLUG DOCUMENT [--round N] : saves a stage's
#   document and its result record into the job and lays both out for the next stage with tool
#   job-inputs. DOCUMENT is a saved stage document (first bytes `---` and LF) or a harness
#   transcript, saved with tool save-output --round N.
#   analysis: publishes the analysis artefact from its result record through the publish helper,
#   writes the short title, sets the pipeline state to Planning.
#   plan: runs the dependency screen and the plan floor once (kept as floor-run1.json), sets planning.
# Refuses document-invalid, no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 4 ] || [ "$#" -eq 6 ] || msw_fail "usage: save-output.sh analysis|plan|design|decomposition ISSUE SLUG DOCUMENT [--round N]"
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
    base="$(msw_job_base "$job")"
    components="$(msw_components "$job")"
    [ -n "$components" ] || msw_fail "inputs/issue.md names no components"
    if [ -f /etc/ssl/cert.pem ]; then
        export SSL_CERT_FILE="${SSL_CERT_FILE:-/etc/ssl/cert.pem}"
    fi
    (cd "$worktree" && python3 -I "$MSW_DOGFOOD/dependencies/screen.py" plan --plan .mintswarm/job/inputs/artefacts/plan.md \
        --root . --out .mintswarm/job/outputs/screen.json | tail -1)
    floor=0
    (cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" plan-floor --worktree . --plan .mintswarm/job/inputs/artefacts/plan.md --components "$components" \
        --base "$base" --issue-document .mintswarm/job/inputs/issue.md \
        --analysis .mintswarm/job/inputs/artefacts/analysis.md --screen .mintswarm/job/outputs/screen.json) || floor=$?
    echo "plan floor exit $floor"
    [ -f "$job/outputs/floor.json" ] || msw_fail "the plan floor wrote no floor.json"
    cp "$job/outputs/floor.json" "$job/outputs/floor-run1.json"
    msw_state "$issue" planning
    ;;
esac
echo "#$issue $kind saved to $job/outputs/$kind.md"
