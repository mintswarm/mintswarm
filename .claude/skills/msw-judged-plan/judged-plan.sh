#!/usr/bin/env bash
# judged-plan.sh ISSUE SLUG ASSESSMENT : approves a plan under the maintainer's standing judged-80
#   policy, only when preconditions.py plan passes on the decision record just written: a usable
#   floor whose hits are waived (or blocking questions a keeper Q&A record answers), confidence of
#   at least 80, no unwaived hard trigger, the plan's and the assessment's digests and the job base
#   bound, and a safe verdict of the assessment on each protected path in the footprint, one a glob
#   of pipeline.landing.protected_paths in .mintswarm/config.yaml at the job base matches, and on
#   each waived hard trigger it lists. Then the decision, shadow record and TL;DR, the keeper's
#   `plan approved` record with the plan digest, `plan approved` and `implementing`. Last, the
#   record as the plan's decision_taken, by a delegated actor, at the record's created_at.
# Right after the decision, msw_plan_verdicts returns an unsafe plan to the plan stage
#   (unsafe-verdict), at most three times, and asks for one rerun of assess for a missing verdict
#   (missing-verdict); past either limit the check below refuses and the plan goes to a person.
# Refuses factory-branch first, then unsafe-verdict while a return of the plan is open, before
#   the decision runs or anything is published; on a failed check passes its refusal code through, having
#   published only the plan artefact, the plan's assessment artefact and the analysis again, which
#   the publish helper never publishes twice with identical bytes: run msw-plan-package then;
#   fact-not-recorded at the end when the decision was not recorded.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch
# shellcheck source=../msw-plan-package/plan-record.sh
source "$(msw_helper plan-record.sh)"

[ "$#" -eq 3 ] || msw_fail "usage: judged-plan.sh ISSUE SLUG ASSESSMENT"
issue="$1" slug="$2" assessment="$3"
job="$(msw_job_dir "$issue" "$slug")"
base="$(msw_job_base "$job")"
msw_refuse_open_return "$issue" "$slug" plan
plan_decide "$issue" "$slug" "$assessment"
msw_plan_verdicts "$issue" "$slug"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" >"$tmp/comments.json"
config="$(git -C "$(msw_worktree "$issue" "$slug")" show "$base:.mintswarm/config.yaml")" || msw_fail "no config at the job base"
yq '.pipeline.landing.protected_paths // [] | .[]' <<<"$config" >"$tmp/protected"
ids="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
bee="$(sed -n 1p <<<"$ids")" keeper="$(sed -n 2p <<<"$ids")" cutover="$(sed -n 3p <<<"$ids")"
MSW_REFUSE_HINT="not approved: send the plan to the maintainer with msw-plan-package" \
    msw_check python3 -I "$(msw_helper preconditions.py)" plan --record "$job/outputs/decision.json" \
    --plan "$job/inputs/artefacts/plan.md" --analysis "$job/inputs/artefacts/analysis.md" \
    --assessment "$job/outputs/assessment.md" --base "$base" \
    --qa "$tmp/comments.json" --keeper "$keeper" --bee "$bee" --cutover "$cutover" --protected "$tmp/protected"
plan_publish "$issue" "$slug"
confidence="$(python3 -I "$(msw_helper package.py)" band "$job/outputs/assessment.md" | cut -d'|' -f1)"
sha="$(shasum -a 256 "$job/inputs/artefacts/plan.md" | cut -c1-64)"
{
    printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n'
    printf "**Plan approved** by \`%s\` at \`%s\` under the maintainer's standing judged-80 policy.\n\n" \
        "$keeper" "$(date -u +%FT%TZ)"
    printf -- '- Package: %s\n- Plan sha256: %s\n\n' "$DECISION_URL" "$sha"
    printf '> Judged: %s; floor, judgement, digest, base and safety verdicts checked by msw-judged-plan ([assessment](%s), [shadow record](%s)).\n' \
        "$confidence" "$ASSESSMENT_URL" "$SHADOW_URL"
} >"$tmp/record.md"
read -r record_url record_at < <(msw_keeper_comment_at "$issue" "$tmp/record.md")
echo "record $record_url"
msw_pipeline_state "$issue" "Implementing" "Plan approved under the judged-80 policy ($confidence); implement dispatched"
msw_state "$issue" "plan approved"
msw_state "$issue" implementing
msw_fact decision --issue "$issue" --kind plan_approval --stage plan --url "$record_url" --time "$record_at" \
    --actor-kind delegated --actor "$keeper" --verdict approved
msw_facts_done
