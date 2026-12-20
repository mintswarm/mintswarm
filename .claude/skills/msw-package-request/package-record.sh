# shellcheck shell=bash
# package-record.sh: sourced by package-post.sh and judged-decomposition.sh through msw_helper; the
# msw-package-request skill owns it.
#
#   package_write KIND DATA OUT BINDING...  writes the approval package of KIND (design or
#                                      decomposition) over the JSON file DATA into OUT with
#                                      msw_render_package and has `package.py check` read it; exits 2
#                                      naming the template when either fails
#   decomposition_bound JOB            refuses digest-mismatch unless judged-decomposition.sh bound
#                                      the saved assessment to the laid-out decomposition, whose
#                                      sha256 it writes to outputs/assessment.decomposition.sha256
#   decomposition_publish ISSUE JOB    publishes the decomposition, its assessment and, again, the
#                                      analysis from their result records through the publish helper
#                                      (identical bytes are never published twice), and records the
#                                      verdict band as the keeper unless it is `unusable`. Sets
#                                      DECOMPOSITION_BINDING, DECOMPOSITION_URL, ASSESSMENT_URL,
#                                      ANALYSIS_BINDING and CONFIDENCE
#   decomposition_package JOB JUDGED NOTE OUT  writes the decomposition package into OUT, after
#                                      decomposition_publish. JUDGED is true for a decomposition the
#                                      session approves under the judged-80 policy, else false; NOTE
#                                      is the file of an optional remark, or empty. Its data files go
#                                      beside OUT. Exits 2 naming the remark's file or the template when
#                                      it cannot
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

package_write() {
    local kind="$1" data="$2" out="$3" template="pipelines/templates/packages/$1.md"
    shift 3
    msw_render_package "$kind" "$data" "$@" >"$out" ||
        msw_fail "the $kind package is not posted: $template did not render"
    python3 -I "$(msw_helper package.py)" check "$out" "" ||
        msw_fail "the $kind package is not posted: $template and the session's text gave a package the plane cannot read"
}

decomposition_bound() {
    local decomposition="$1/inputs/artefacts/decomposition.md" bound
    [ -f "$decomposition" ] || msw_fail "no inputs/artefacts/decomposition.md in the job"
    bound="$(cat "$1/outputs/assessment.decomposition.sha256" 2>/dev/null)" || bound=""
    [ "$bound" = "$(msw_sha256 "$decomposition")" ] ||
        msw_refuse digest-mismatch "no assessment of the laid-out decomposition is saved in the job: run assess-decomposition on it, then the msw-judged-decomposition skill"
}

decomposition_publish() {
    local issue="$1" job="$2" binding package band work
    DECOMPOSITION_BINDING="$(msw_publish "$issue" "$job/inputs/artefacts/decomposition.result.json")" ||
        msw_fail "the decomposition artefact was not published"
    DECOMPOSITION_URL="$(msw_binding_url "$DECOMPOSITION_BINDING")" ||
        msw_fail "the publish helper printed no binding: $DECOMPOSITION_BINDING"
    binding="$(msw_publish "$issue" "$job/outputs/assessment.result.json")" ||
        msw_fail "the assessment artefact was not published"
    ASSESSMENT_URL="$(msw_binding_url "$binding")" || msw_fail "the publish helper printed no binding: $binding"
    ANALYSIS_BINDING="$(msw_publish "$issue" "$job/inputs/artefacts/analysis.result.json")" ||
        msw_fail "the analysis artefact was not published"
    # The helper path is read first: an older bash passes IFS='|' into the process substitution.
    package="$(msw_helper package.py)"
    # shellcheck disable=SC2034 # CONFIDENCE is read by the sourcing script
    IFS='|' read -r CONFIDENCE band _ < <(python3 -I "$package" band "$job/outputs/assessment.md")
    if [ "$band" != unusable ]; then
        work="$(git -C "$MSW_ROOT" rev-parse "origin/$(msw_work_branch)")" || msw_fail "no origin/$(msw_work_branch)"
        (cd "$MSW_ROOT" && msw_as_keeper python3 -I "$MSW_GITHUB/msw-state.py" verdict set "$issue" decomp "$band" --base "$work" | tail -1)
    fi
}

decomposition_package() {
    local job="$1" judged="$2" note="$3" out="$4" commands tmp
    tmp="$(dirname "$out")"
    commands="$(msw_server approvals commands decomposition)" ||
        msw_fail "mintswarm-server approvals commands decomposition failed"
    jq -n --rawfile remark "${note:-/dev/null}" --arg file "$note" --arg commands "$commands" --argjson judged "$judged" \
        --arg decomposition "$DECOMPOSITION_URL" --arg assessment "$ASSESSMENT_URL" \
        '{urls: {$decomposition, $assessment}, $commands, $judged, remark: {text: $remark, $file}}' >"$tmp/values.json" ||
        msw_fail "cannot write the package's values"
    python3 -I "$(msw_helper package.py)" decomposition "$job" "$tmp/values.json" >"$tmp/data.json" ||
        msw_fail "the decomposition package is not posted: its data could not be gathered"
    package_write decomposition "$tmp/data.json" "$out" "$DECOMPOSITION_BINDING" "$ANALYSIS_BINDING"
}
