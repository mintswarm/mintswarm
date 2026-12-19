#!/usr/bin/env bash
# plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened] : a plan that goes to the maintainer
#   (plan-approval/README.md, "Outcomes" and "The approval package"): the assessment, the plan
#   artefact and the plan's assessment artefact, published through the publish helper, the decision,
#   the shadow record, the TL;DR, the approval package with NOTE_FILE's lines and the plan's related
#   list rendered by `tool frontmatter render --key related`, ending with the Commands section
#   `mintswarm-server approvals commands plan` prints, the owner's assignment, the pipeline
#   state and `awaiting approval`.
#   --widened publishes the edited plan as the next plan round and refreshes the held copy landing
#   reads.
#   The package's second line takes the plan's sha256 from the plan's binding line, and its
#   binding list, from the third line, holds the plan's, the analysis's and the decision's binding
#   lines; plan_decide publishes the analysis again from inputs/artefacts/analysis.result.json,
#   which reuses its round, before any comment is posted. A job without that record fails before
#   anything is published or posted.
#   Last, it records the package's decision_requested (plan_approval) with msw_fact, and exits 1
#   (fact-not-recorded) after every tracker write when it was not recorded.
#   Right after the decision, and before the held copy, any comment or any assignment,
#   msw_plan_verdicts returns an unsafe plan to the plan stage (unsafe-verdict), at most three
#   times, and asks for one rerun of assess for a missing verdict (missing-verdict); past either
#   limit the package goes to the maintainer.
# Refuses document-invalid, no-job-dir; unsafe-verdict while a return of the plan is open, before
#   the decision runs or anything is published; unsafe-verdict and missing-verdict as above.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
# shellcheck source=../msw-plan-package/plan-record.sh
source "$(msw_helper plan-record.sh)"

[ "$#" -eq 4 ] || [ "$#" -eq 5 ] || msw_fail "usage: plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened]"
issue="$1" slug="$2" assessment="$3" note="$(msw_abs "$4")"
[ -f "$note" ] || msw_fail "no note file $note"
if [ "$#" -eq 5 ]; then
    [ "$5" = "--widened" ] || msw_fail "unknown option $5"
    widened=1
fi
job="$(msw_job_dir "$issue" "$slug")"
msw_refuse_open_return "$issue" "$slug" plan
[ -f "$job/inputs/artefacts/analysis.result.json" ] || msw_fail "no inputs/artefacts/analysis.result.json in the job"
plan_decide "$issue" "$slug" "$assessment"
msw_plan_verdicts "$issue" "$slug"
if [ -n "${widened:-}" ] && [ -d "$job/held/artefacts" ]; then
    cp "$job/inputs/artefacts/plan.md" "$job/held/artefacts/plan.md"
fi
plan_publish "$issue" "$slug"
package="$(msw_helper package.py)"
IFS='|' read -r confidence _ why < <(python3 -I "$package" band "$job/outputs/assessment.md")
hits="$(python3 -I "$package" hits "$job/outputs/floor-run1.json")"
read -r mode decision < <(python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(d["mode"], d["decision"])' \
    "$job/outputs/decision.json")
sha="$(printf '%s\n' "$PLAN_BINDING" | awk '{ print $2 }')"
related="$(cd "$MSW_ROOT" && msw_tool frontmatter render "$job/inputs/artefacts/plan.md" --key related)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
{
    printf '<!-- mintswarm: plan approval package -->\nPlan sha256: %s\n' "$sha"
    msw_binding_list "$PLAN_BINDING" "$ANALYSIS_BINDING" "$DECISION_BINDING" || msw_fail "a binding line has no four fields"
    printf '\n'
    printf '## Approval package: plan\n\n- **[TL;DR](%s)** · **[Plan](%s)**\n' "$TLDR_URL" "$PLAN_URL"
    cat "$note"
    printf -- '- **Floor:** %s.\n- **Confidence: %s** ([Plan assessment](%s)): %s\n' "$hits" "$confidence" "$ASSESSMENT_URL" "$why"
    printf -- '- **Mode `%s`:** decision **%s** ([decision](%s), [shadow record](%s)).\n' "$mode" "$decision" "$DECISION_URL" "$SHADOW_URL"
    printf '\n%s\n\n' "$related"
    msw_server approvals commands plan
} >"$tmp/package.md"
read -r package_url package_at < <(msw_comment_at "$issue" "$tmp/package.md")
echo "package $package_url"
msw_assign "$issue" plan
msw_pipeline_state "$issue" "Awaiting plan approval" "Plan; floor run once; assess $confidence; decision $decision ($mode); TL;DR comment, shadow record and approval package posted; assigned"
msw_state "$issue" "awaiting approval"
msw_fact request --issue "$issue" --kind plan_approval --stage plan --url "$package_url" --time "$package_at"
msw_facts_done
