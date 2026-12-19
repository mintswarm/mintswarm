#!/usr/bin/env bash
# judged-plan.sh ISSUE SLUG ASSESSMENT : approves a plan under the maintainer's standing judged-80
#   policy, only when preconditions.py plan passes on the decision record just written: a usable
#   floor whose hits are waived (or blocking questions a keeper Q&A record answers), confidence of
#   at least 80, no unwaived hard trigger, the plan's digest and the job base bound, and no
#   protected path in the footprint: no path a glob of pipeline.landing.protected_paths in
#   .mintswarm/config.yaml at the job base matches. The experimental exemption: for a plan whose
#   every footprint path lies in a folder of pipeline.experimental_folders at the job base, the
#   judgement and every floor rule but footprint, external-steps and blocking-questions are
#   ignored, and the approval record names the exemption. Then the decision, shadow record and
#   TL;DR, the keeper's `plan approved` record with the plan digest, the held copy of an earlier
#   approved plan replaced, so that landing reads the plan approved last, `plan approved` and
#   `implementing`. Last, the record as the plan's decision_taken, by a delegated actor, at the
#   record's created_at.
# Refuses factory-branch first; on a failed check passes its refusal code through, having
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
plan_decide "$issue" "$slug" "$assessment"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" >"$tmp/comments.json"
config="$(git -C "$(msw_worktree "$issue" "$slug")" show "$base:.mintswarm/config.yaml")" || msw_fail "no config at the job base"
yq '.pipeline.landing.protected_paths // [] | .[]' <<<"$config" >"$tmp/protected"
yq '.pipeline.experimental_folders // [] | .[]' <<<"$config" >"$tmp/experimental"
ids="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
bee="$(sed -n 1p <<<"$ids")" keeper="$(sed -n 2p <<<"$ids")" cutover="$(sed -n 3p <<<"$ids")"
exempt="$(MSW_REFUSE_HINT="not approved: send the plan to the maintainer with msw-plan-package" \
    msw_check python3 -I "$(msw_helper preconditions.py)" plan --record "$job/outputs/decision.json" \
    --plan "$job/inputs/artefacts/plan.md" --analysis "$job/inputs/artefacts/analysis.md" --base "$base" \
    --qa "$tmp/comments.json" --keeper "$keeper" --bee "$bee" --cutover "$cutover" --protected "$tmp/protected" \
    --experimental "$tmp/experimental")"
plan_publish "$issue" "$slug"
confidence="$(python3 -I "$(msw_helper package.py)" band "$job/outputs/assessment.md" | cut -d'|' -f1)"
sha="$(shasum -a 256 "$job/inputs/artefacts/plan.md" | cut -c1-64)"
decided_at="$(date -u +%FT%TZ)"
{
    printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n'
    msw_decided_line approved "$keeper" "$decided_at" judged-80
    printf "**Plan approved** by \`%s\` at \`%s\` under the maintainer's standing judged-80 policy.\n\n" \
        "$keeper" "$decided_at"
    printf -- '- Package: %s\n- Plan sha256: %s\n' "$DECISION_URL" "$sha"
    if [ -n "$exempt" ]; then
        printf -- '- Experimental exemption: every path of the plan lies in an experimental folder, so its confidence, its hard triggers and the other floor rules do not count.\n'
    fi
    printf '\n'
    printf '> Judged: %s; floor, judgement, digest, base and footprint checked by msw-judged-plan ([assessment](%s), [shadow record](%s)).\n' \
        "$confidence" "$ASSESSMENT_URL" "$SHADOW_URL"
} >"$tmp/record.md"
read -r record_url record_at < <(msw_keeper_comment_at "$issue" "$tmp/record.md")
echo "record $record_url"
if [ -d "$job/held/artefacts" ]; then
    cp "$job/inputs/artefacts/plan.md" "$job/held/artefacts/plan.md"
fi
msw_pipeline_state "$issue" "Implementing" "Plan approved under the judged-80 policy ($confidence${exempt:+, $exempt}); implement dispatched"
msw_state "$issue" "plan approved"
msw_state "$issue" implementing
msw_fact decision --issue "$issue" --kind plan_approval --stage plan --url "$record_url" --time "$record_at" \
    --actor-kind delegated --actor "$keeper" --verdict approved
msw_facts_done
