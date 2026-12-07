#!/usr/bin/env bash
# address.sh ISSUE SLUG ROUND TITLE ADDRESS [--force-with-lease=SHA] [--workflows-write] : one
#   address round with tool address --worktree . N (Session procedure, "Address round (address)"):
#   commit of the round's staged work, push, the round's `address` artefact (rendered name,
#   verified), review inputs and `in review`,
#   with one bee token; then the dependency inputs. After a rebase round, pass
#   --force-with-lease=<sha the branch has on GitHub>. A rerun resumes at the failed step.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -ge 5 ] || msw_fail "usage: address.sh ISSUE SLUG ROUND TITLE ADDRESS [--force-with-lease=SHA] [--workflows-write]"
issue="$1" slug="$2" round="$3" title="$4" address="$(msw_abs "$5")"
shift 5
extra=()
perms='"contents":"write","pull_requests":"write","issues":"write"'
while [ "$#" -gt 0 ]; do
    case "$1" in
    --force-with-lease=?*) extra+=("$1") ;;
    --workflows-write)
        extra+=(--workflows-write)
        perms="$perms,\"workflows\":\"write\""
        ;;
    *) msw_fail "unknown option $1" ;;
    esac
    shift
done
msw_job_dir "$issue" "$slug" >/dev/null
worktree="$(msw_worktree "$issue" "$slug")"
msw_fetch
code=0
msw_mint "{$perms}" && (cd "$worktree" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$(msw_work_branch)" address --worktree . "$round" --repo "$MSW_REPO" \
    --issue "$issue" --branch "mintswarm/$issue-$slug" --work-branch "$MSW_WORK_BRANCH" --title "$title" \
    --address "$address" ${extra[@]+"${extra[@]}"}) || code=$?
[ "$code" -eq 0 ] || msw_fail "tool address exited $code; rerun the skill to resume at the failed step"
bash "$(msw_helper deps.sh)" "$issue" "$slug"
