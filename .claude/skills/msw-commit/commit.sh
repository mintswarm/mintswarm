#!/usr/bin/env bash
# commit.sh ISSUE SLUG [-m MSG]... -- PATHS... : commits the named paths in the job's worktree as
#   the bee with tool commit (Session procedure, step 15), such as a stage's work the permission
#   classifier refused to commit. Without -m it concludes a merge, keeping git's message. The
#   project setup is read at origin/<work branch>, so a job that adds a setup key commits.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -ge 3 ] || msw_fail "usage: commit.sh ISSUE SLUG [-m MSG]... -- PATHS..."
issue="$1" slug="$2"
shift 2
msw_job_dir "$issue" "$slug" >/dev/null
worktree="$(msw_worktree "$issue" "$slug")"
cd "$worktree"
work_branch="$(msw_work_branch)"
msw_tool --head "origin/$work_branch" commit --worktree . --work-branch "$work_branch" "$@"
git log --format='%h %an | %cn %s' -1
