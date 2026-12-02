#!/usr/bin/env bash
# new-job.sh ISSUE SLUG KIND : starts a job: the worktree and branch mintswarm/<issue>-<slug> from
#   origin/<work branch>, inputs/issue.md, the parent's issue and artefacts, inputs/vcs.json, the
#   Pipeline state artefact, the `analysing` state and the ancestor decisions.
# new-job.sh --refresh ISSUE SLUG : rebuilds inputs/issue.md, keeping its kind.
# Refuses job-exists for an existing worktree, no-job-dir for --refresh without one.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

# issue_document ISSUE KIND OUT: the header, the body, the steer comments and the notes.
issue_document() {
    local steer notes
    msw_gh issue view "$1" --json title,body,labels --jq '"# \(.title)\n\n- **Issue:** #'"$1"'\n- **Kind:** '"$2"'\n- **Components:** \([.labels[].name | select(startswith("component:")) | sub("component:";"")] | join(", "))\n- **Labels:** \([.labels[].name] | join(", "))\n\n\(.body)"' >"$3"
    steer="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$1/comments?per_page=100" --jq '.[] | select(.body | startswith("<!-- mintswarm: steer -->")) | .body + "\n"')"
    if [ -n "$steer" ]; then
        printf '\n\n## Maintainer decisions\n\n%s\n' "$steer" >>"$3"
    fi
    notes="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$1/comments?per_page=100" --jq '.[] | select(.body | startswith("<!-- mintswarm: note -->")) | .body + "\n"')"
    if [ -n "$notes" ]; then
        printf '\n\n## Runner notes\n\nNotes relayed by the runner from other jobs (reviews, environment findings). They are not maintainer decisions; treat each as a requirement unless it conflicts with the issue or a decision above.\n\n%s\n' "$notes" >>"$3"
    fi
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

[ "$#" -eq 3 ] || msw_fail "usage: new-job.sh ISSUE SLUG KIND"
issue="$1" slug="$2" kind="$3"
worktree="$(msw_worktree "$issue" "$slug")"
branch="mintswarm/$issue-$slug"
[ ! -e "$worktree" ] || msw_refuse job-exists "the worktree $worktree exists already"
msw_fetch
main="$(msw_main_root)"
git -C "$main" worktree add -q -b "$branch" "$worktree" "origin/$MSW_WORK_BRANCH" || msw_fail "cannot add the worktree"
job="$worktree/.mintswarm/job"
mkdir -p "$job/inputs/artefacts" "$job/outputs"
issue_document "$issue" "$kind" "$job/inputs/issue.md"

parent="$(msw_gh api "repos/{owner}/{repo}/issues/$issue/parent" --jq .number 2>/dev/null | grep -E '^[0-9]+$' || true)"
if [ -n "$parent" ]; then
    dir="$job/inputs/artefacts/parent"
    mkdir -p "$dir"
    msw_gh issue view "$parent" --json title,body --jq '"# #'"$parent"' \(.title)\n\n\(.body)"' >"$dir/issue-$parent.md"
    steer="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$parent/comments?per_page=100" --jq '.[] | select(.body | startswith("<!-- mintswarm: steer -->")) | .body + "\n"')"
    if [ -n "$steer" ]; then
        printf '\n\n## Maintainer decisions on #%s\n\n%s\n' "$parent" "$steer" >>"$dir/issue-$parent.md"
    fi
    msw_gh api --paginate "repos/{owner}/{repo}/issues/$parent/artifacts?per_page=100" \
        --jq '.[] | select(.name != "Pipeline state") | "\(.number)\t\(.name)"' |
        while IFS=$'\t' read -r number name; do
            file="$(printf '%s' "$name" | tr 'A-Z ' 'a-z-' | tr -cd 'a-z0-9-')"
            msw_gh api "repos/{owner}/{repo}/issues/$parent/artifacts/$number" --jq .artifact.body >"$dir/$file.md"
        done
fi

base="$(git -C "$worktree" rev-parse HEAD)"
printf '{"base": "%s"}\n' "$base" >"$job/inputs/vcs.json"
python3 -I "$(msw_helper pipeline-state.py)" new "$issue" "$branch" "$base" "Unblocked; job created; analyse dispatched" \
    >"$job/outputs/pipeline-state.md"
msw_publish "$issue" "Pipeline state" "$job/outputs/pipeline-state.md"
msw_state "$issue" analysing
msw_ancestors "$issue" "$worktree"
echo "#$issue parent=${parent:-none} base=${base:0:7} worktree=$worktree"
