#!/usr/bin/env bash
# judged-decomposition.sh ISSUE SLUG ASSESSMENT : approves a decomposition under the maintainer's
#   standing judged-80 policy, only when the decomposition floor exits 0 and preconditions.py
#   decomposition passes on the decomposition and the assessment (no duplicate or contradicts row
#   in the related list, confidence of at least 80, no unwaived hard trigger, and a safe safety verdict
#   on each waived one the judge lists).
#   Then the decomposition artefact and its assessment artefact, published from their result
#   records through the publish helper, the analysis published again from its result record (which
#   reuses its round), the verdict, the package with the decomposition's sha256 from its binding
#   line, the binding list of the decomposition's and the analysis's binding lines and the related
#   list rendered by `tool frontmatter render --key related` and the Commands section
#   `mintswarm-server approvals commands decomposition` prints, the keeper's
#   `decomposition approved` record, the release, the children and `implementing` (Session
#   procedure, step 11). The children are filed by `mintswarm-server tool file-tickets`, the plane's
#   file_tickets built-in, as the keeper; each `fact` line it prints is recorded with `tool fact
#   append`, whatever its exit. Its exit 3 (partial) runs it again, three rounds in all; any other
#   non-zero exit, or a third partial, leaves the issue escalated. Last, the package's
#   decision_requested, the record's decision_taken by a delegated actor and the root of the
#   decomposed issue, ending at the record's created_at.
# Before the floor, msw_decomposition_verdicts returns an unsafe decomposition to the decompose stage
#   (unsafe-verdict), at most three times, and asks for one rerun of assess-decomposition for a missing
#   verdict (missing-verdict); past either limit the check below refuses and it goes to a person.
# Refuses factory-branch first; no-job-dir; unsafe-verdict while a return of the decomposition is open;
#   document-invalid; on a failed check passes its refusal
#   code through, having published nothing; fact-not-recorded at the end when a fact was not
#   recorded.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch

[ "$#" -eq 3 ] || msw_fail "usage: judged-decomposition.sh ISSUE SLUG ASSESSMENT"
issue="$1" slug="$2" assessment="$(msw_abs "$3")"
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
base="$(msw_job_base "$job")"
decomposition="$job/inputs/artefacts/decomposition.md"
[ -f "$decomposition" ] || msw_fail "no inputs/artefacts/decomposition.md in the job"
[ -f "$job/inputs/artefacts/analysis.result.json" ] || msw_fail "no inputs/artefacts/analysis.result.json in the job"
msw_refuse_open_return "$issue" "$slug" decomposition
msw_save_document "$assessment" "$job/outputs/assessment.md"
msw_fetch
msw_decomposition_verdicts "$issue" "$slug"
floor_exit=0
(cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" decomposition-floor --worktree . --decomposition .mintswarm/job/inputs/artefacts/decomposition.md \
    --issue-document .mintswarm/job/inputs/issue.md --base "$base") || floor_exit=$?
MSW_REFUSE_HINT="not approved: send the decomposition to the maintainer with its approval package (Session procedure, step 11)" \
    msw_check python3 -I "$(msw_helper preconditions.py)" decomposition --decomposition "$decomposition" \
    --assessment "$job/outputs/assessment.md" --floor-exit "$floor_exit"

cd "$MSW_ROOT"
related="$(msw_tool frontmatter render "$decomposition" --key related)"
work="$(git rev-parse "origin/$MSW_WORK_BRANCH")"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
decomposition_binding="$(msw_publish "$issue" "$job/inputs/artefacts/decomposition.result.json")" ||
    msw_fail "the decomposition artefact was not published"
link="$(msw_binding_url "$decomposition_binding")" || msw_fail "the publish helper printed no binding: $decomposition_binding"
binding="$(msw_publish "$issue" "$job/outputs/assessment.result.json")" ||
    msw_fail "the assessment artefact was not published"
assessed="$(msw_binding_url "$binding")" || msw_fail "the publish helper printed no binding: $binding"
analysis="$(msw_publish "$issue" "$job/inputs/artefacts/analysis.result.json")" ||
    msw_fail "the analysis artefact was not published"
# The helper path is read first: an older bash passes IFS='|' into the process substitution.
package_py="$(msw_helper package.py)"
IFS='|' read -r confidence band _ < <(python3 -I "$package_py" band "$job/outputs/assessment.md")
msw_as_keeper python3 -I "$MSW_GITHUB/msw-state.py" verdict set "$issue" decomp "$band" --base "$work" | tail -1
sha="$(printf '%s\n' "$decomposition_binding" | awk '{ print $2 }')"
{
    printf '<!-- mintswarm: decomposition approval package -->\nDecomposition sha256: %s\n' "$sha"
    msw_binding_list "$decomposition_binding" "$analysis" || msw_fail "a binding line has no four fields"
    printf '\n'
    printf '## Approval package: decomposition\n\n- **[Decomposition](%s)**. **[Assessment](%s): %s**, no unwaived hard trigger; floor clean.\n' \
        "$link" "$assessed" "$confidence"
    printf "%s\n\n" "- **Judged-80:** approved by the session under the maintainer's standing policy at confidence of at least 80."
    printf '%s\n\n' "$related"
    msw_server approvals commands decomposition
} >"$tmp/package.md"
# A rerun reuses the package and the record an earlier run posted, kept beside the children map.
posted="$job/outputs/decomposition-approval.txt"
if [[ -s "$posted" ]] && read -r package package_at < <(sed -n 1p "$posted") && [[ -n "$package_at" ]]; then
    echo "package $package (posted before)"
else
    read -r package package_at < <(msw_comment_at "$issue" "$tmp/package.md")
    printf '%s %s\n' "$package" "$package_at" >"$posted"
    echo "package $package"
fi
ids="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
keeper="$(sed -n 2p <<<"$ids")" decided_at="$(date -u +%FT%TZ)"
{
    printf '<!-- mintswarm: decomposition approved -->\n<!-- mintswarm: steer -->\n'
    msw_decided_line approved "$keeper" "$decided_at" judged-80
    printf "**Decomposition approved** by \`%s\` at \`%s\` under the maintainer's standing judged-80 policy.\n\n" \
        "$keeper" "$decided_at"
    printf -- '- Package: %s\n- Decomposition sha256: %s\n\n> Judged: %s, floor clean ([assessment](%s)).\n' \
        "$package" "$sha" "$confidence" "$assessed"
} >"$tmp/record.md"
if read -r record record_at < <(sed -n 2p "$posted") && [[ -n "$record_at" ]]; then
    echo "record $record (posted before)"
else
    read -r record record_at < <(msw_keeper_comment_at "$issue" "$tmp/record.md")
    printf '%s %s\n' "$record" "$record_at" >>"$posted"
    echo "record $record"
fi
msw_release "$issue" decomposition
artefact="$(printf '%s\n' "$decomposition_binding" | awk '{ print $3 }')"
round=1
while :; do
    filed=0
    output="$(msw_tool --server --head "origin/$MSW_WORK_BRANCH" tool file-tickets "$issue" --repo "$MSW_REPO" \
        --setup "$MSW_DOGFOOD/project-setup.yaml" --base "$work" --record-url "$record" --artefact "$artefact")" ||
        filed=$?
    printf '%s\n' "$output"
    while read -r kind target fact; do
        [ "$kind" = fact ] || continue
        msw_fact append --issue "$target" --json "$fact"
    done <<<"$output"
    if [ "$filed" != 3 ] || [ "$round" -ge 3 ]; then break; fi
    round=$((round + 1))
done
if [ "$filed" != 0 ]; then
    msw_state "$issue" escalated
    msw_fail "filing stopped with exit $filed after $round round(s); #$issue is escalated until a person looks (step 11, item 6)"
fi
msw_pipeline_state "$issue" "Decomposed (tracked through its children)" "Decomposition approved under the judged-80 policy; children filed"
msw_state "$issue" implementing
msw_fact request --issue "$issue" --kind decomposition_approval --stage decompose --url "$package" --time "$package_at"
msw_fact decision --issue "$issue" --kind decomposition_approval --stage decompose --url "$record" \
    --request-url "$package" --time "$record_at" --actor-kind delegated --actor "$keeper" --verdict approved
msw_fact root --issue "$issue" --outcome decomposed --end "$record_at"
msw_facts_done
