#!/usr/bin/env bash
# landing-pre.sh ISSUE SLUG : steps 2 and 3 of the landing sequence (landing/decision.py): the
#   landing facts (tool landing-facts fetch, with a bee read token, and assemble), the ancestor
#   decisions and the landing floor (tool landing-floor), all through runner-at-base.sh, then the
#   landing stage's inputs (rounds, plan, diff, vcs.json). Keep the last review round first
#   (msw-post-review with --no-address). Records the head in .mintswarm/job/landing-head. Once the
#   plan approval is found, it sets the keeper check mintswarm/landing to in_progress on the
#   candidate head, also on a run that then waits with exit 3; a failed post is reported and the
#   script goes on.
# Exits 3 once the facts are assembled, while a check they list is still running (a check run with
#   no conclusion or a pending commit status). Keeper check runs outside
#   tracker.actions.merge.required_checks are not in the facts. A wait, not a refusal; run it again
#   after the checks complete.
# It lays out every kept return of the job again from the runner state as inputs/returns/
#   (msw_lay_returns), so an edit in the worktree does not count.
# It removes outputs/landing.md right before it assembles the facts, so no verdict is ever paired with
#   the text of a steer its judge did not read.
# The ancestor decisions refuse issue-text-not-accepted, before the landing floor, when someone who is
#   not a trusted actor edited the parent's title or body since a trusted actor took it in, or when
#   GitHub does not show an event after the parent was created; run it again once a trusted actor
#   has taken the text in.
# Refuses unsafe-verdict while a return of the landing is open, for an unsafe safety verdict or a
#   steer verdict of `not_followed`, before the check, the removal of landing.md and every other step; no-plan-approval when no keeper `plan approved` record is on
#   the issue, or the last one names no approver, as when its stable line does not read; no-job-dir;
#   pr-not-found; plan-exemption-lost, before the landing floor, when every path of the approved plan
#   lies in an experimental folder and a path of the diff does not: the plan was approved under the
#   experimental exemption, so it is revised to name the outside files and approved again. The folders
#   are pipeline.experimental_folders at the base the plan's approval read, subject.base.commit of
#   outputs/decision.json, else at the diff's base.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 2 ] || msw_fail "usage: landing-pre.sh ISSUE SLUG"
issue="$1" slug="$2"
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
msw_refuse_open_return "$issue" "$slug" landing
components="$(msw_components "$job")"
[ -n "$components" ] || msw_fail "inputs/issue.md names no components"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
msw_fetch
cd "$worktree"
head="$(git rev-parse HEAD)"
base="$(git merge-base HEAD "origin/$MSW_WORK_BRANCH")"
git diff "origin/$MSW_WORK_BRANCH...HEAD" >.mintswarm/job/inputs/diff.patch
printf '{"base": "%s"}\n' "$base" >.mintswarm/job/inputs/vcs.json

ids="$(python3 -I "$(msw_helper preconditions.py)" identities)" || msw_fail "cannot read the keeper's login"
keeper="$(sed -n 2p <<<"$ids")"
# The approver a record names: by its stable line, the empty string when that line does not read, and
# by its sentence only in a record posted before records carried the line
# (docs/architecture/approvals.md, "Stable lines").
# shellcheck disable=SC2016 # a jq program: its $ and backticks are jq's
approver_jq='def approver:
    def filled: type == "string" and . != "";
    [gsub("\r\n"; "\n") | split("\n")[] | gsub("^[\\p{Z}\\x09-\\x0d\\x1c-\\x1f\u0085]+|[\\p{Z}\\x09-\\x0d\\x1c-\\x1f\u0085]+$"; "")] as $lines
    | (if ($lines[2] // "") | test("^<!-- mintswarm: answer [1-9][0-9]* -->$") then $lines[3] else $lines[2] end // "") as $line
    | if $line | startswith("<!-- mintswarm: decided ") then
        (if $line | endswith(" -->") then $line | ltrimstr("<!-- mintswarm: decided ") | rtrimstr(" -->") | try fromjson catch null else null end) as $data
        | if ($data | type) == "object" and ($data | keys) == ["at", "by", "policy", "ruling"] and $data.ruling == "approved" and ($data.by | filled) and ($data.at | filled)
            and ($data.policy == null or ($data.policy | filled)) then $data.by else "" end
      else capture("approved\\*\\* by `(?<l>[^`]+)`").l // "" end;'
approval="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" \
    --jq "$approver_jq .[] | select(.user.login == \"$keeper\") | select(.body | startswith(\"<!-- mintswarm: plan approved -->\")) | [.created_at, (.body | approver)] | @tsv" | tail -1)"
approved_at="$(cut -f1 <<<"$approval")"
approver="$(cut -f2 <<<"$approval")"
[ -n "$approved_at" ] && [ -n "$approver" ] || msw_refuse no-plan-approval "#$issue has no keeper plan approved record naming its approver"

responses="$(mktemp -d)"
checks="$(mktemp -d)"
trap 'rm -rf "$responses" "$checks"' EXIT
msw_check_session "$checks/session.json" "job=mintswarm-$issue-$slug" state=in_progress
msw_check_run "$pr" mintswarm/landing in_progress "$head" "mintswarm-$issue-$slug/landing" "" "" "" \
    landing-floor-title.md "" "session=$checks/session.json"

rounds="$(msw_rounds_dir "$issue" "$slug")"
msw_mint '{"pull_requests":"read","issues":"read","checks":"read","statuses":"read","metadata":"read"}' ||
    msw_fail "cannot mint a bee token to read the PR"
MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" landing-facts --worktree . fetch --repo "$MSW_REPO" \
    --pr "$pr" --issue "$issue" --head "$head" --out "$responses" >/dev/null
extra=()
for pair in decision:decision.json kickoff-floor:floor.json assessment:assessment.md; do
    if [ -f ".mintswarm/job/outputs/${pair#*:}" ]; then
        extra+=("--${pair%%:*}" ".mintswarm/job/outputs/${pair#*:}")
    fi
done
rm -f .mintswarm/job/outputs/landing.md
msw_tool --head "origin/$MSW_WORK_BRANCH" landing-facts --worktree . assemble --responses "$responses" --pr "$pr" --issue "$issue" \
    --head "$head" --base "$base" --approver "$approver" --approved-at "$approved_at" \
    ${extra[@]+"${extra[@]}"} --rounds "$rounds"
pending="$(jq '[.checks[] | select((.source == "check-run" and .conclusion == null) or (.source == "status" and .conclusion == "pending"))] | length' .mintswarm/job/inputs/landing/facts.json)" || msw_fail "cannot read the checks of .mintswarm/job/inputs/landing/facts.json"
if [ "$pending" != 0 ]; then
    echo "landing-pre: $pending checks still running on PR #$pr's head; run it again after they complete"
    exit 3
fi
msw_ancestors "$issue" "$worktree"

plan=.mintswarm/job/held/artefacts/plan.md
[ -f "$plan" ] || plan=.mintswarm/job/inputs/artefacts/plan.md
approved_base="$base"
if [ -f .mintswarm/job/outputs/decision.json ]; then
    approved_base="$(jq -er '.subject.base.commit' .mintswarm/job/outputs/decision.json)" || msw_fail "outputs/decision.json names no base"
fi
config="$(git show "$approved_base:.mintswarm/config.yaml")" || msw_fail "no config at $approved_base"
yq '.pipeline.experimental_folders // [] | .[]' <<<"$config" >"$checks/experimental"
git diff --no-renames --name-only -z "origin/$MSW_WORK_BRANCH...HEAD" >"$checks/paths"
MSW_REFUSE_HINT="revise the plan to name the files outside the experimental folders, then take it through its review rounds, floor and approval" \
    msw_check python3 -I "$(msw_helper preconditions.py)" experimental --plan "$plan" --folders "$checks/experimental" --paths "$checks/paths"
floor=0
msw_tool --head "origin/$MSW_WORK_BRANCH" landing-floor --worktree . --plan "$plan" --components "$components" --base "$base" \
    --head "$head" --facts .mintswarm/job/inputs/landing/facts.json || floor=$?
echo "landing floor exit $floor"
if [ -d .mintswarm/job/inputs/rounds ]; then
    chmod -R u+w .mintswarm/job/inputs/rounds
    rm -rf .mintswarm/job/inputs/rounds
fi
cp -R "$rounds" .mintswarm/job/inputs/rounds
chmod -R a-w .mintswarm/job/inputs/rounds
mkdir -p .mintswarm/job/inputs/artefacts
[ "$plan" = .mintswarm/job/inputs/artefacts/plan.md ] || cp "$plan" .mintswarm/job/inputs/artefacts/plan.md
printf '%s\n' "$head" >.mintswarm/job/landing-head
echo "#$issue landing inputs laid out at ${head:0:7}; run the landing stage, then msw-landing-post"
