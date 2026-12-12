#!/usr/bin/env bash
# finish.sh ISSUE SLUG : closes out a merged job: releases the PR, archives the job directory to
#   build/job-archive/<issue>/ of the main checkout and runs $MSW_JOB_BACKUP on the worktree when
#   it is set (either failing keeps the worktree), removes the worktree and the local branch,
#   fast-forwards the main checkout when it is on the work branch, and writes the Pipeline state
#   `Done`; the plane sets the `done` state when the issue closes. The msw-land skill owns it;
#   land and judged-land call it.
# Refuses no-job-dir, before any network call.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 2 ] || msw_fail "usage: finish.sh ISSUE SLUG"
issue="$1" slug="$2"
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
main="$(msw_main_root)"
cd "$main"
msw_fetch
pr="$(msw_pr "$issue" "$slug")"
[ -z "$pr" ] || python3 -I "$MSW_GITHUB/assign-approvers.py" release "$pr" pr
archive="$main/build/job-archive/$issue"
mkdir -p "$archive"
cp -R "$job" "$archive/" || msw_fail "the job directory was not archived; worktree kept"
if [ -n "${MSW_JOB_BACKUP:-}" ]; then
    read -r -a backup <<<"$MSW_JOB_BACKUP"
    "${backup[@]}" "$worktree" || msw_fail "MSW_JOB_BACKUP failed; worktree kept"
fi
chmod -R u+w "$worktree" 2>/dev/null || true
git -C "$main" worktree remove --force --force "$worktree" 2>/dev/null || rm -rf "$worktree"
git -C "$main" worktree prune
[ ! -e "$worktree" ] || echo "worktree $worktree NOT removed"
git -C "$main" branch -D "mintswarm/$issue-$slug" 2>/dev/null | tail -1 || true
if [ "$(git -C "$main" symbolic-ref --short -q HEAD || true)" = "$MSW_WORK_BRANCH" ]; then
    git -C "$main" merge -q --ff-only "origin/$MSW_WORK_BRANCH" && git -C "$main" log --format="$MSW_WORK_BRANCH at %h" -1
else
    echo "the main checkout is not on $MSW_WORK_BRANCH; not fast-forwarded"
fi
msw_pipeline_state "$issue" "Done; merged (PR #${pr:-?})" "Merged by the keeper (tool land); PR released; worktree removed"
