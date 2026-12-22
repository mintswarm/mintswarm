# shellcheck shell=bash
# plan-record.sh: sourced by plan-package.sh and judged-plan.sh through msw_helper; the
# msw-plan-package skill owns it.
#
#   plan_decide ISSUE SLUG ASSESSMENT  saves the assessment, publishes the plan artefact, the
#                                      plan's assessment artefact and, again, the analysis from
#                                      their result records through the publish helper (identical
#                                      bytes are never published twice, so all three are
#                                      idempotent; a widened plan is the next plan round) and runs
#                                      the plan decision once, into outputs/decision.json and
#                                      outputs/decision.out
#   plan_artefacts ISSUE JOB           publishes the plan artefact and, again, the analysis
#   plan_tldr JOB DIR                  renders the TL;DR comment, the template packages/tldr.md over the
#                                      data of `package.py tldr`, into DIR/tldr.md; exits 2 naming the
#                                      template when that fails
#   plan_publish ISSUE SLUG            renders the TL;DR comment first, so that a failed render posts
#                                      nothing, then publishes exactly that decision.json as the plan's
#                                      `decision` artefact, with its kind given, posts the shadow
#                                      record and the TL;DR comment as the bee, and records the
#                                      plan verdict band
#
# The assess harness and model are what the session ran assess on: MSW_ASSESS_HARNESS and
# MSW_ASSESS_MODEL, or the configured ones at the job base. The functions set the URLs they
# learn: PLAN_URL, ASSESSMENT_URL, DECISION_URL, SHADOW_URL and TLDR_URL, each from the binding
# line the publish helper prints, and keep the plan's, the analysis's and the decision's binding
# lines whole as PLAN_BINDING, ANALYSIS_BINDING and DECISION_BINDING, for the package's binding
# list. The plan decision takes the assessment artefact by its number, the binding line's third
# field, never by its URL. Every artefact is published before any comment is posted.
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

plan_decide() {
    local issue="$1" slug="$2" assessment job worktree base components config harness model status=0 binding number
    assessment="$(msw_abs "$3")"
    job="$(msw_job_dir "$issue" "$slug")"
    worktree="$(msw_worktree "$issue" "$slug")"
    base="$(msw_job_base "$job")"
    components="$(msw_components "$job")"
    [ -n "$components" ] || msw_fail "inputs/issue.md names no components"
    msw_save_document "$assessment" "$job/outputs/assessment.md"
    msw_fetch
    plan_artefacts "$issue" "$job"
    binding="$(msw_publish "$issue" "$job/outputs/assessment.result.json")" ||
        msw_fail "the assessment artefact was not published"
    ASSESSMENT_URL="$(msw_binding_url "$binding")" || msw_fail "the publish helper printed no binding: $binding"
    number="$(msw_binding_number "$binding")" || msw_fail "the publish helper printed no binding: $binding"
    config="$(git -C "$worktree" show "$base:.mintswarm/config.yaml")" || msw_fail "no config at the job base"
    harness="${MSW_ASSESS_HARNESS:-$(yq '.pipeline.assess.agent.harness // .pipeline.agent.harness // ""' <<<"$config")}"
    model="${MSW_ASSESS_MODEL:-$(yq '.pipeline.assess.agent.model // .pipeline.agent.model // ""' <<<"$config")}"
    [ -n "$harness" ] && [ -n "$model" ] || msw_fail "no assess harness or model; set MSW_ASSESS_HARNESS and MSW_ASSESS_MODEL"
    rm -f "$job/outputs/decision.json" "$job/outputs/decision.out"
    (cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" plan-decision --worktree . --issue "$issue" --components "$components" \
        --plan .mintswarm/job/inputs/artefacts/plan.md --issue-document .mintswarm/job/inputs/issue.md \
        --analysis .mintswarm/job/inputs/artefacts/analysis.md --assessment .mintswarm/job/outputs/assessment.md \
        --assessment-artefact "$number" --repo "$MSW_REPO" --screen .mintswarm/job/outputs/screen.json --base "$base" \
        --harness "$harness" --model "$model" >.mintswarm/job/outputs/decision.out) || status=$?
    echo "plan decision exit $status"
    [ -f "$job/outputs/decision.json" ] || msw_fail "the plan decision wrote no decision.json"
}

plan_artefacts() {
    local issue="$1" job="$2"
    PLAN_BINDING="$(msw_publish "$issue" "$job/inputs/artefacts/plan.result.json")" || msw_fail "the plan artefact was not published"
    PLAN_URL="$(msw_binding_url "$PLAN_BINDING")" || msw_fail "the publish helper printed no binding: $PLAN_BINDING"
    # shellcheck disable=SC2034 # read by the sourcing script
    ANALYSIS_BINDING="$(msw_publish "$issue" "$job/inputs/artefacts/analysis.result.json")" ||
        msw_fail "the analysis artefact was not published"
}

plan_tldr() {
    local template="pipelines/templates/packages/tldr.md"
    python3 -I "$(msw_helper package.py)" tldr "$1/inputs/artefacts/plan.md" "$PLAN_URL" >"$2/tldr.json" ||
        msw_fail "the TL;DR comment is not posted: its data could not be gathered"
    msw_template_render packages/tldr.md --with "package=$2/tldr.json" >"$2/tldr.md" ||
        msw_fail "the TL;DR comment is not posted: $template did not render"
}

plan_publish() {
    local issue="$1" slug="$2" job base band tmp
    job="$(msw_job_dir "$issue" "$slug")"
    base="$(msw_job_base "$job")"
    tmp="$(mktemp -d)"
    plan_tldr "$job" "$tmp"
    DECISION_BINDING="$(msw_publish_kind "$issue" decision "$job/outputs/decision.json")" ||
        msw_fail "the decision artefact was not published"
    DECISION_URL="$(msw_binding_url "$DECISION_BINDING")" || msw_fail "the publish helper printed no binding: $DECISION_BINDING"
    {
        cat "$job/outputs/decision.out"
        printf '\nArtifacts: [Plan](%s), [Plan assessment](%s), [Plan approval decision](%s).\n' \
            "$PLAN_URL" "$ASSESSMENT_URL" "$DECISION_URL"
    } >"$tmp/shadow.md"
    # shellcheck disable=SC2034 # read by the sourcing script
    SHADOW_URL="$(msw_comment "$issue" "$tmp/shadow.md")"
    # shellcheck disable=SC2034 # read by the sourcing script
    TLDR_URL="$(msw_comment "$issue" "$tmp/tldr.md")"
    band="$(python3 -I "$(msw_helper package.py)" band "$job/outputs/assessment.md" | cut -d'|' -f2)"
    if [ "$band" != unusable ]; then
        (cd "$MSW_ROOT" && msw_as_keeper python3 -I "$MSW_GITHUB/msw-state.py" verdict set "$issue" plan "$band" --base "$base" | tail -1)
    fi
    rm -rf "$tmp"
}
