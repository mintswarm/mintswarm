#!/usr/bin/env bash
# new-job.sh ISSUE SLUG KIND : starts a job once `tool intake-trust` finds the issue eligible at
#   origin/<work branch>: the worktree and branch mintswarm/<issue>-<slug> from that commit, the holder record (msw_hold), inputs/issue.md, the parent's issue and
#   the artefacts its keeper approval records bind (msw_parent_artefacts, by number),
#   inputs/vcs.json, the
#   Pipeline state artefact, the `analysing` state and the ancestor decisions. Copies the main
#   checkout's build/ort and build/models into the worktree when it has them, so the job's runner
#   builds and tests need no fetch.
# new-job.sh --refresh ISSUE SLUG : rebuilds inputs/issue.md, keeping its kind.
# new-job.sh --review ISSUE SLUG KIND ROUND : makes or refreshes the review job of the author job
#   ISSUE SLUG for artefact review round ROUND of KIND (plan, design or decomposition), Session
#   procedure step 23. When its worktree mintswarm-<issue>-<slug>-<kind>-review is missing, adds it
#   on the branch mintswarm/<issue>-<slug>-<kind>-review at the base in the author job's
#   inputs/vcs.json, never at origin/<work branch>, and writes the holder record. Every run copies
#   the author job's inputs/issue.md and inputs/vcs.json, runs the ancestor decisions, updates the
#   issue's existing Pipeline state to `<Kind> review round <ROUND>` and sets `planning` (plan,
#   decomposition) or `designing` (design). It publishes no new Pipeline state, sets no
#   `analysing` and copies no parent artefacts.
# Refuses job-exists for an existing worktree (but for --review, which runs every round),
#   issue-not-eligible for an issue without a trusted label that a trusted actor set (but for
#   --refresh and --review, which do not check), before it creates anything, and no-job-dir for
#   --refresh or --review without the job.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

# can_write LOGIN: whether LOGIN has write access, judged as ancestor-decisions.py judges it.
can_write() {
    [ "$(msw_gh api "repos/{owner}/{repo}/collaborators/$1/permission" \
        --jq '(.permission | IN("admin", "write")) or (.role_name | IN("admin", "maintain", "write"))' 2>/dev/null)" = true ]
}

# steer_comments ISSUE: the bodies of the issue's steer comments that count: the keeper's, the bee's
#   before the cut-over, and those of persons with write access.
steer_comments() {
    local identities bee keeper cutover comments login writers=()
    identities="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
    bee="$(sed -n 1p <<<"$identities")" keeper="$(sed -n 2p <<<"$identities")" cutover="$(sed -n 3p <<<"$identities")"
    [ -n "$bee" ] && [ -n "$keeper" ] && [ -n "$cutover" ] || msw_fail "preconditions.py identities printed no logins"
    comments="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$1/comments?per_page=100" \
        --jq '.[] | select(.body | startswith("<!-- mintswarm: steer -->")) | {login: .user.login, type: .user.type, created_at, body}')"
    [ -n "$comments" ] || return 0
    for login in $(jq -r 'select(.type == "User") | .login' <<<"$comments" | sort -u); do
        if can_write "$login"; then writers+=("$login"); fi
    done
    jq -r --arg bee "$bee" --arg keeper "$keeper" --arg cutover "$cutover" \
        --argjson writers "$(printf '%s\n' "${writers[@]+"${writers[@]}"}" | jq -R . | jq -sc 'map(select(. != ""))')" '
        select((.login | ascii_downcase) == ($keeper | ascii_downcase)
            or ((.login | ascii_downcase) == ($bee | ascii_downcase) and .created_at < $cutover)
            or (.type == "User" and (.login as $l | $writers | index($l))))
        | .body + "\n"' <<<"$comments"
}

# issue_document ISSUE KIND OUT: the header, the body, the steer comments that count and the notes.
issue_document() {
    local steer notes
    msw_gh issue view "$1" --json title,body,labels --jq '"# \(.title)\n\n- **Issue:** #'"$1"'\n- **Kind:** '"$2"'\n- **Components:** \([.labels[].name | select(startswith("component:")) | sub("component:";"")] | join(", "))\n- **Labels:** \([.labels[].name] | join(", "))\n\n\(.body)"' >"$3"
    steer="$(steer_comments "$1")"
    if [ -n "$steer" ]; then
        printf '\n\n## Maintainer decisions\n\n%s\n' "$steer" >>"$3"
    fi
    notes="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$1/comments?per_page=100" --jq '.[] | select(.body | startswith("<!-- mintswarm: note -->")) | .body + "\n"')"
    if [ -n "$notes" ]; then
        printf '\n\n## Runner notes\n\nNotes relayed by the runner from other jobs (reviews, environment findings). They are not maintainer decisions; treat each as a requirement unless it conflicts with the issue or a decision above.\n\n%s\n' "$notes" >>"$3"
    fi
}

# require_eligible ISSUE COMMIT: refuses issue-not-eligible, with the tool's reason, unless
#   `tool intake-trust` finds ISSUE eligible by the config at COMMIT; a check that gives no answer
#   exits 2.
require_eligible() {
    local err status=0 reason
    msw_mint '{"issues":"read"}' || msw_fail "cannot mint the token that checks #$1's intake trust"
    err="$(mktemp)"
    (cd "$MSW_ROOT" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" \
        intake-trust --worktree . --issue "$1" --base "$2" --repo "$MSW_REPO") 2>"$err" || status=$?
    reason="$(grep -v '^refused: ' "$err" || true)"
    if [ "$status" -eq 1 ] && grep -qx 'refused: issue-not-eligible' "$err"; then
        rm -f "$err"
        msw_refuse issue-not-eligible "$reason"
    fi
    rm -f "$err"
    [ "$status" -eq 0 ] || msw_fail "cannot check #$1's intake trust: ${reason:-intake-trust exited $status}"
}

if [ "${1:-}" = "--refresh" ]; then
    [ "$#" -eq 3 ] || msw_fail "usage: new-job.sh --refresh ISSUE SLUG"
    issue="$2" slug="$3"
    job="$(msw_job_dir "$issue" "$slug")"
    kind="$(sed -n 's/^- \*\*Kind:\*\* //p' "$job/inputs/issue.md" | head -1)"
    issue_document "$issue" "$kind" "$job/inputs/issue.md.new"
    mv "$job/inputs/issue.md.new" "$job/inputs/issue.md"
    echo "#$issue issue.md refreshed (kind $kind, $(grep -c 'mintswarm: steer' "$job/inputs/issue.md" || true) steers)"
    exit 0
fi

if [ "${1:-}" = "--review" ]; then
    [ "$#" -eq 5 ] || msw_fail "usage: new-job.sh --review ISSUE SLUG KIND ROUND"
    issue="$2" slug="$3" kind="$4" round="$5"
    case "$kind" in
    plan) title="Plan" state=planning ;;
    design) title="Design" state=designing ;;
    decomposition) title="Decomposition" state=planning ;;
    *) msw_fail "the kind must be plan, design or decomposition" ;;
    esac
    [[ "$round" =~ ^[1-9][0-9]*$ ]] || msw_fail "the round must be a positive whole number, not $round"
    author="$(msw_job_dir "$issue" "$slug")"
    base="$(msw_job_base "$author")"
    worktree="$(msw_worktree "$issue" "$slug-$kind-review")"
    branch="mintswarm/$issue-$slug-$kind-review"
    job="$worktree/.mintswarm/job"
    msw_fetch
    if [ ! -e "$worktree" ]; then
        git -C "$(msw_main_root)" worktree add -q -B "$branch" "$worktree" "$base" ||
            msw_fail "cannot add the review worktree at $base"
        mkdir -p "$job/inputs/artefacts" "$job/outputs"
        msw_hold "$job" "$MSW_REPO" "$issue" "$branch"
    fi
    mkdir -p "$job/inputs/artefacts" "$job/outputs"
    cp "$author/inputs/issue.md" "$author/inputs/vcs.json" "$job/inputs/" ||
        msw_fail "cannot copy the author job's issue.md and vcs.json"
    msw_ancestors "$issue" "$worktree"
    msw_pipeline_state "$issue" "$title review round $round" "$title review round $round dispatched"
    msw_state "$issue" "$state"
    echo "#$issue $kind review round $round base=${base:0:7} worktree=$worktree"
    exit 0
fi

[ "$#" -eq 3 ] || msw_fail "usage: new-job.sh ISSUE SLUG KIND | --refresh ISSUE SLUG | --review ISSUE SLUG KIND ROUND"
issue="$1" slug="$2" kind="$3"
worktree="$(msw_worktree "$issue" "$slug")"
branch="mintswarm/$issue-$slug"
[ ! -e "$worktree" ] || msw_refuse job-exists "the worktree $worktree exists already"
msw_fetch
main="$(msw_main_root)"
base="$(git -C "$main" rev-parse --verify -q "origin/$MSW_WORK_BRANCH^{commit}")" ||
    msw_fail "cannot read origin/$MSW_WORK_BRANCH"
require_eligible "$issue" "$base"
git -C "$main" worktree add -q -b "$branch" "$worktree" "$base" || msw_fail "cannot add the worktree"
for asset in ort models; do
    if [ -d "$main/build/$asset" ]; then
        mkdir -p "$worktree/build"
        cp -R "$main/build/$asset" "$worktree/build/" || msw_fail "cannot copy build/$asset into the worktree"
    fi
done
job="$worktree/.mintswarm/job"
mkdir -p "$job/inputs/artefacts" "$job/outputs"
msw_hold "$job" "$MSW_REPO" "$issue" "$branch"
issue_document "$issue" "$kind" "$job/inputs/issue.md"

parent="$(msw_gh api "repos/{owner}/{repo}/issues/$issue/parent" --jq .number 2>/dev/null | grep -E '^[0-9]+$' || true)"
if [ -n "$parent" ]; then
    dir="$job/inputs/artefacts/parent"
    mkdir -p "$dir"
    msw_gh issue view "$parent" --json title,body --jq '"# #'"$parent"' \(.title)\n\n\(.body)"' >"$dir/issue-$parent.md"
    steer="$(steer_comments "$parent")"
    if [ -n "$steer" ]; then
        printf '\n\n## Maintainer decisions on #%s\n\n%s\n' "$parent" "$steer" >>"$dir/issue-$parent.md"
    fi
    msw_parent_artefacts "$parent" "$dir"
fi

printf '{"base": "%s"}\n' "$base" >"$job/inputs/vcs.json"
python3 -I "$(msw_helper pipeline-state.py)" new "$issue" "$branch" "$base" "Unblocked; job created; analyse dispatched" \
    >"$job/outputs/pipeline-state.md"
msw_publish_state "$issue" "$job/outputs/pipeline-state.md"
msw_state "$issue" analysing
msw_ancestors "$issue" "$worktree"
echo "#$issue parent=${parent:-none} base=${base:0:7} worktree=$worktree"
