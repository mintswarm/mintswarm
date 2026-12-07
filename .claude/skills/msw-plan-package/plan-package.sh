#!/usr/bin/env bash
# plan-package.sh ISSUE SLUG ASSESSMENT NOTE_FILE [--widened] : a plan that goes to the maintainer
#   (plan-approval/README.md, "Outcomes" and "The approval package"): the assessment, the plan
#   artefact and the plan's assessment artefact, published through the publish helper, the decision,
#   the shadow record, the TL;DR, the approval package with NOTE_FILE's lines and the plan's related
#   list rendered by `tool frontmatter render --key related`, the owner's assignment, the pipeline
#   state and `awaiting approval`.
#   --widened publishes the edited plan as the next plan round and refreshes the held copy landing
#   reads.
#   The package's second line takes the plan's sha256 from the plan's binding line, and its
#   binding list, from the third line, holds the plan's, the analysis's and the decision's binding
#   lines; the analysis is published again from inputs/artefacts/analysis.result.json, which
#   reuses its round. A job without that record fails before anything is published or posted.
#   Last, it records the package's decision_requested (plan_approval) with msw_fact, and exits 1
#   (fact-not-recorded) after every tracker write when it was not recorded.
# Refuses document-invalid, no-job-dir.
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
[ -f "$job/inputs/artefacts/analysis.result.json" ] || msw_fail "no inputs/artefacts/analysis.result.json in the job"
base="$(msw_job_base "$job")"
plan_decide "$issue" "$slug" "$assessment"
if [ -n "${widened:-}" ] && [ -d "$job/held/artefacts" ]; then
    cp "$job/inputs/artefacts/plan.md" "$job/held/artefacts/plan.md"
fi
plan_publish "$issue" "$slug"
package="$(msw_helper package.py)"
IFS='|' read -r confidence _ why < <(python3 -I "$package" band "$job/outputs/assessment.md")
hits="$(python3 -I "$package" hits "$job/outputs/floor-run1.json")"
read -r mode decision < <(python3 -I -c 'import json, sys; d = json.load(open(sys.argv[1])); print(d["mode"], d["decision"])' \
    "$job/outputs/decision.json")
analysis="$(msw_publish "$issue" "$job/inputs/artefacts/analysis.result.json")" ||
    msw_fail "the analysis artefact was not published"
sha="$(printf '%s\n' "$PLAN_BINDING" | awk '{ print $2 }')"
related="$(cd "$MSW_ROOT" && msw_tool frontmatter render "$job/inputs/artefacts/plan.md" --key related)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
{
    printf '<!-- mintswarm: plan approval package -->\nPlan sha256: %s\n' "$sha"
    msw_binding_list "$PLAN_BINDING" "$analysis" "$DECISION_BINDING" || msw_fail "a binding line has no four fields"
    printf '\n'
    printf '## Approval package: plan\n\n- **[TL;DR](%s)** · **[Plan](%s)**\n' "$TLDR_URL" "$PLAN_URL"
    cat "$note"
    printf -- '- **Floor:** %s.\n- **Confidence: %s** ([Plan assessment](%s)): %s\n' "$hits" "$confidence" "$ASSESSMENT_URL" "$why"
    printf -- '- **Mode `%s`:** decision **%s** ([decision](%s), [shadow record](%s)).\n' "$mode" "$decision" "$DECISION_URL" "$SHADOW_URL"
    printf '\n%s\n' "$related"
} >"$tmp/package.md"
read -r package_url package_at < <(msw_comment_at "$issue" "$tmp/package.md")
echo "package $package_url"
(cd "$MSW_ROOT" && python3 -I "$MSW_GITHUB/assign-approvers.py" assign "$issue" plan --base "$base")
msw_pipeline_state "$issue" "Awaiting plan approval" "Plan; floor run once; assess $confidence; decision $decision ($mode); TL;DR comment, shadow record and approval package posted; assigned"
msw_state "$issue" "awaiting approval"
msw_fact request --issue "$issue" --kind plan_approval --stage plan --url "$package_url" --time "$package_at"
msw_facts_done
