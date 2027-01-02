#!/usr/bin/env bash
# judged-decomposition.sh ISSUE SLUG ASSESSMENT : approves a decomposition under the maintainer's
#   standing judged-80 policy, only when the decomposition floor exits 0 and preconditions.py
#   decomposition passes on the decomposition and the assessment (no duplicate or contradicts row
#   in the related list, confidence of at least 80, no unwaived hard trigger, and a safe safety verdict
#   on each waived one the judge lists).
#   Then the decomposition artefact and its assessment artefact, published from their result
#   records through the publish helper, the analysis published again from its result record (which
#   reuses its round), the verdict, the package, which is the template packages/decomposition.md
#   rendered over the data package.py gathers, as a decomposition for the maintainer has it
#   (package-record.sh), and which opens with the decomposition's sha256 from its binding line and the
#   binding list of the decomposition's and the analysis's binding lines, the keeper's
#   `decomposition approved` record, the release, the children and `implementing` (Session
#   procedure, step 11). The children are filed by `mintswarm-server tool file-tickets`, the plane's
#   file_tickets built-in, as the keeper, with --config the plane settings (msw_plane_settings),
#   whose database stores the link_changed fact of each link it adds; nothing here records them.
#   Its exit 3 (partial) runs it again, three rounds in all; its exit 5 (partial with a fact not
#   recorded) runs it again as a partial does and ends the run fact-not-recorded, since no later
#   round records those facts. Its exit 4 (a fact not recorded) counts as filed: implementing and
#   the facts below follow, and the run ends fact-not-recorded. Any other non-zero exit, or a third
#   partial of either code, leaves the issue escalated. Last, the package's
#   decision_requested, the record's decision_taken by a delegated actor and the root of the
#   decomposed issue, ending at the record's created_at.
# The sha256 of the decomposition goes to outputs/assessment.decomposition.sha256 once the floor has run:
#   it binds the saved assessment to it, for package-post.sh. An assessment refused before that, as
#   unsafe-verdict or missing-verdict, is bound to nothing.
# An assessment belongs to the decomposition it was first given for: outputs/assessment.decompositions
#   keeps a line for each, the sha256 of the assessment without its white space and the decomposition's.
#   Given again for another decomposition, it is refused, with the saved assessment and its binding kept.
# Right after the analysis record's check, `package.py review` checks outputs/review-line.json, the
#   review file the session writes when the decomposition's review rounds end: a missing file, a
#   malformed one or one of another decomposition fails, naming the file, before the assessment is
#   saved, the floor runs or anything is published, so no package, record or child. The package shows
#   it as its review line.
# A package that does not render exits 2 naming the template, before the keeper's record and before any
#   child is filed.
# Before the floor, msw_decomposition_verdicts returns an unsafe decomposition to the decompose stage
#   (unsafe-verdict), at most three times, and asks for one rerun of assess-decomposition for a missing
#   verdict (missing-verdict); past either limit the check below refuses and it goes to a person.
# A plane settings file that does not exist exits 2 naming its path, before anything is published.
# Refuses factory-branch first; no-job-dir; unsafe-verdict while a return of the decomposition is open;
#   document-invalid; digest-mismatch for the assessment of another decomposition; on a failed check
#   passes its refusal code through, having published nothing; fact-not-recorded at the end when a
#   fact was not recorded.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch
# shellcheck source=../msw-package-request/package-record.sh
source "$(msw_helper package-record.sh)"

[ "$#" -eq 3 ] || msw_fail "usage: judged-decomposition.sh ISSUE SLUG ASSESSMENT"
issue="$1" slug="$2" assessment="$(msw_abs "$3")"
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
base="$(msw_job_base "$job")"
decomposition="$job/inputs/artefacts/decomposition.md"
[ -f "$decomposition" ] || msw_fail "no inputs/artefacts/decomposition.md in the job"
[ -f "$job/inputs/artefacts/analysis.result.json" ] || msw_fail "no inputs/artefacts/analysis.result.json in the job"
review="$(python3 -I "$(msw_helper package.py)" review "$job" decomposition 2>&1)" ||
    msw_fail "the decomposition is not approved: ${review#package.py: }"
settings="$(msw_plane_settings)"
[ -f "$settings" ] ||
    msw_fail "no plane settings at $settings, whose database stores the filing's link facts: provide them (MSW_PLANE_SETTINGS, else ~/.config/mintswarm/mintswarm.yaml) and run it again"
msw_refuse_open_return "$issue" "$slug" decomposition
bound="$job/outputs/assessment.decomposition.sha256"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_save_document "$assessment" "$tmp/assessment.md"
LC_ALL=C tr -d '[:space:]' <"$tmp/assessment.md" >"$tmp/assessment.text"
given="$(msw_sha256 "$tmp/assessment.text")" laid_out="$(msw_sha256 "$decomposition")"
judged="$job/outputs/assessment.decompositions"
owner="$(awk -v given="$given" '$1 == given { print $2; exit }' "$judged" 2>/dev/null)" || owner=""
[ -z "$owner" ] || [ "$owner" = "$laid_out" ] ||
    msw_refuse digest-mismatch "$assessment was given before for another decomposition (sha256 $owner): run assess-decomposition on the laid-out one and give its new document"
rm -f "$bound"
msw_save_document "$assessment" "$job/outputs/assessment.md"
[ -n "$owner" ] || printf '%s %s\n' "$given" "$laid_out" >>"$judged"
msw_fetch
msw_decomposition_verdicts "$issue" "$slug"
floor_exit=0
(cd "$worktree" && msw_tool --head "origin/$(msw_work_branch)" decomposition-floor --worktree . --decomposition .mintswarm/job/inputs/artefacts/decomposition.md \
    --issue-document .mintswarm/job/inputs/issue.md --base "$base") || floor_exit=$?
msw_sha256 "$decomposition" >"$bound"
MSW_REFUSE_HINT="not approved: send the decomposition to the maintainer with its approval package (Session procedure, step 11)" \
    msw_check python3 -I "$(msw_helper preconditions.py)" decomposition --decomposition "$decomposition" \
    --assessment "$job/outputs/assessment.md" --floor-exit "$floor_exit"

cd "$MSW_ROOT"
work="$(git rev-parse "origin/$MSW_WORK_BRANCH")"
decomposition_publish "$issue" "$job"
# A rerun reuses the package and the record an earlier run posted, kept beside the children map.
posted="$job/outputs/decomposition-approval.txt"
if [[ -s "$posted" ]] && read -r package package_at < <(sed -n 1p "$posted") && [[ -n "$package_at" ]]; then
    echo "package $package (posted before)"
else
    decomposition_package "$job" true "" "$tmp/package.md"
    read -r package package_at < <(msw_comment_at "$issue" "$tmp/package.md")
    printf '%s %s\n' "$package" "$package_at" >"$posted"
    echo "package $package"
fi
ids="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
keeper="$(sed -n 2p <<<"$ids")" decided_at="$(date -u +%FT%TZ)"
jq -n --arg keeper "$keeper" --arg time "$decided_at" --arg package_url "$package" \
    --arg sha256 "$(awk '{ print $2 }' <<<"$DECOMPOSITION_BINDING")" --arg confidence "$CONFIDENCE" \
    --arg assessment_url "$ASSESSMENT_URL" \
    '{kind: "decomposition", $keeper, $time, $package_url, $sha256, $confidence, $assessment_url, exemption: false}' \
    >"$tmp/record.json" || msw_fail "cannot write the record's data"
msw_judged_record "$tmp/record.json" >"$tmp/record.md" || msw_fail "the judged-80 record did not render"
if read -r record record_at < <(sed -n 2p "$posted") && [[ -n "$record_at" ]]; then
    echo "record $record (posted before)"
else
    read -r record record_at < <(msw_keeper_comment_at "$issue" "$tmp/record.md")
    printf '%s %s\n' "$record" "$record_at" >>"$posted"
    echo "record $record"
fi
msw_release "$issue" decomposition
artefact="$(msw_binding_number "$DECOMPOSITION_BINDING")" || msw_fail "the publish helper printed no binding: $DECOMPOSITION_BINDING"
round=1
while :; do
    filed=0
    msw_tool --server --head "origin/$MSW_WORK_BRANCH" tool file-tickets "$issue" --repo "$MSW_REPO" \
        --setup "$MSW_DOGFOOD/project-setup.yaml" --config "$settings" --base "$work" --record-url "$record" --artefact "$artefact" ||
        filed=$?
    if [ "$filed" = 5 ]; then
        printf 'fact not recorded: tool file-tickets lost link_changed facts in a partial round (exit 5)\n' >&2
        MSW_FACT_FAILED=1
    fi
    if { [ "$filed" != 3 ] && [ "$filed" != 5 ]; } || [ "$round" -ge 3 ]; then break; fi
    round=$((round + 1))
done
if [ "$filed" = 4 ]; then
    printf 'fact not recorded: tool file-tickets stored not every link_changed fact (exit 4); the filing stands\n' >&2
    MSW_FACT_FAILED=1
elif [ "$filed" != 0 ]; then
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
