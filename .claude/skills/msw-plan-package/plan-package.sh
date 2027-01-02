#!/usr/bin/env bash
# plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened] : a plan that goes to the maintainer
#   (plan-approval/README.md, "Outcomes" and "The approval package"): the assessment, the plan
#   artefact and the plan's assessment artefact, published through the publish helper, the decision,
#   the shadow record, the TL;DR, the approval package, the owner's assignment, the pipeline state
#   and `awaiting approval`.
#   The package is the template packages/plan.md under .mintswarm/pipelines/templates/ of this
#   checkout, rendered over the data `package.py plan` gathers (msw_render_package). NOTE_FILE is an
#   optional remark in Markdown, shown folded: an empty argument or file means none, a named file
#   that does not exist fails before anything is published. Code writes what the plane reads back:
#   the lines down to the end of the binding list, the Mode line and the Commands section, which
#   `mintswarm-server approvals commands plan` prints with the template commands.md of this
#   checkout's .mintswarm (msw_commands); `package.py check` reads the finished package
#   before it is posted. A remark that could break a fold, a failed render and a failed check exit 2,
#   naming the remark's file or the template, with no package posted, nobody assigned and no
#   `awaiting approval`; the shadow record and the TL;DR comment are posted before that.
#   Under the approval mode `human` at the job base no floor, assessment or decision ran, so ASSESSMENT
#   must be empty: the script publishes the plan and the analysis and posts the TL;DR comment and the
#   package, which has no Mode line, and no `decision` entry in its binding list.
#   --widened publishes the edited plan as the next plan round and refreshes the held copy landing
#   reads.
#   The package's second line takes the plan's sha256 from the plan's binding line, and its
#   binding list, from the third line, holds the plan's, the analysis's and the decision's binding
#   lines; plan_decide publishes the analysis again from inputs/artefacts/analysis.result.json,
#   which reuses its round, before any comment is posted. A job without that record fails before
#   anything is published or posted.
#   Right after that, `package.py review` checks outputs/review-line.json, the review file the session
#   writes when the plan's review rounds end: a missing file, a malformed one or one of another plan
#   revision fails, naming the file, before the decision, any publish, the shadow record or the TL;DR
#   comment. The package shows it as its review line.
#   Last, it records the package's decision_requested (plan_approval) with msw_fact and imports the
#   journal into the plane's facts table (msw_facts_import), so the plane's approvals find the
#   request, its run and the plan judge's confidence_scored there; it exits 1 (fact-not-recorded)
#   after every tracker write when the fact was not recorded or the import failed.
#   Right after the decision, and before the held copy, any comment or any assignment,
#   msw_plan_verdicts returns an unsafe plan to the plan stage (unsafe-verdict), at most three
#   times, and asks for one rerun of assess for a missing verdict (missing-verdict); past either
#   limit the package goes to the maintainer.
# Refuses document-invalid, no-job-dir; unreadable-input on a config at the job base that does not
#   read; unsafe-verdict while a return of the plan is open, before
#   the decision runs or anything is published; unsafe-verdict and missing-verdict as above.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
# shellcheck source=../msw-plan-package/plan-record.sh
source "$(msw_helper plan-record.sh)"

[ "$#" -eq 4 ] || [ "$#" -eq 5 ] || msw_fail "usage: plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened]"
issue="$1" slug="$2" assessment="$3" note=""
if [ -n "$4" ]; then
    note="$(msw_abs "$4")"
    [ -f "$note" ] || msw_fail "no note file $note"
fi
if [ "$#" -eq 5 ]; then
    [ "$5" = "--widened" ] || msw_fail "unknown option $5"
    widened=1
fi
job="$(msw_job_dir "$issue" "$slug")"
msw_refuse_open_return "$issue" "$slug" plan
[ -f "$job/inputs/artefacts/analysis.result.json" ] || msw_fail "no inputs/artefacts/analysis.result.json in the job"
review="$(python3 -I "$(msw_helper package.py)" review "$job" plan 2>&1)" ||
    msw_fail "the plan package is not posted: ${review#package.py: }"
approval_mode="$(msw_plan_mode "$issue" "$slug")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
if [ "$approval_mode" = human ]; then
    [ -z "$assessment" ] || msw_fail "the approval mode is human, where no assessment runs: give an empty ASSESSMENT"
    msw_fetch
    plan_artefacts "$issue" "$job"
else
    plan_decide "$issue" "$slug" "$assessment"
    msw_plan_verdicts "$issue" "$slug"
fi
if [ -n "${widened:-}" ] && [ -d "$job/held/artefacts" ]; then
    cp "$job/inputs/artefacts/plan.md" "$job/held/artefacts/plan.md"
fi
package="$(msw_helper package.py)"
template="pipelines/templates/packages/plan.md"
if [ "$approval_mode" = human ]; then
    plan_tldr "$job" "$tmp"
    TLDR_URL="$(msw_comment "$issue" "$tmp/tldr.md")"
    mode_line="" ASSESSMENT_URL="" DECISION_URL="" SHADOW_URL=""
    bindings=("$PLAN_BINDING" "$ANALYSIS_BINDING")
    summary="Plan; approval mode human, so no floor, assessment or decision; TL;DR comment and approval package posted; assigned"
else
    plan_publish "$issue" "$slug"
    IFS='|' read -r confidence _ < <(python3 -I "$package" band "$job/outputs/assessment.md")
    read -r mode decision < <(python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(d["mode"], d["decision"])' \
        "$job/outputs/decision.json")
    mode_line="$(printf -- '- **Mode `%s`:** decision **%s** ([decision](%s), [shadow record](%s)).' \
        "$mode" "$decision" "$DECISION_URL" "$SHADOW_URL")"
    bindings=("$PLAN_BINDING" "$ANALYSIS_BINDING" "$DECISION_BINDING")
    summary="Plan; floor run once; assess $confidence; decision $decision ($mode); TL;DR comment, shadow record and approval package posted; assigned"
fi
commands="$(msw_commands plan)" || msw_fail "mintswarm-server approvals commands plan failed"
size="$(cd "$MSW_ROOT" && msw_tool size plan "$job/inputs/artefacts/plan.md")" || size=""
jq -n --rawfile remark "${note:-/dev/null}" --arg file "$note" --arg mode_line "$mode_line" --arg commands "$commands" \
    --arg size "$size" --arg plan "$PLAN_URL" --arg tldr "$TLDR_URL" --arg assessment "$ASSESSMENT_URL" \
    --arg decision "$DECISION_URL" --arg shadow "$SHADOW_URL" \
    'def given: if . == "" then null else . end;
    {urls: ({$plan, $tldr, $assessment, $decision, $shadow} | map_values(given)), mode_line: ($mode_line | given), $commands,
        size: ($size | given), remark: {text: $remark, $file}}' >"$tmp/values.json" ||
    msw_fail "cannot write the package's values"
python3 -I "$package" plan "$job" "$(msw_job_base "$job")" "$tmp/values.json" >"$tmp/data.json" ||
    msw_fail "the plan package is not posted: its data could not be gathered"
msw_render_package plan "$tmp/data.json" "${bindings[@]}" >"$tmp/package.md" ||
    msw_fail "the plan package is not posted: $template did not render"
python3 -I "$package" check "$tmp/package.md" "$mode_line" ||
    msw_fail "the plan package is not posted: $template and the remark gave a package the plane cannot read"
read -r package_url package_at < <(msw_comment_at "$issue" "$tmp/package.md")
echo "package $package_url"
msw_assign "$issue" plan
msw_pipeline_state "$issue" "Awaiting plan approval" "$summary"
msw_state "$issue" "awaiting approval"
msw_fact request --issue "$issue" --kind plan_approval --stage plan --url "$package_url" --time "$package_at"
msw_facts_import
msw_facts_done
