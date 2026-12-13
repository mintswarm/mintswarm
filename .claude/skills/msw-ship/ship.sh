#!/usr/bin/env bash
# ship.sh ISSUE SLUG TITLE BODY_FILE HANDOFF [--round N] [--refs] [--workflows-write] : a job's
#   first push with tool ship (Session procedure, "First push (ship)"): commit of the staged work,
#   push, draft PR, Handoff artefact, Pipeline state and `in review`, with one bee token; then the
#   dependency inputs. A rerun resumes at the failed step. After the push it sets the keeper check
#   mintswarm/gates to success or failure on the pushed head when a gates round kept at that head
#   (tool ship --local-gates) holds its report (msw_post_gates); a failed post is reported and the
#   script goes on.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -ge 5 ] || msw_fail "usage: ship.sh ISSUE SLUG TITLE BODY_FILE HANDOFF [--round N] [--refs] [--workflows-write]"
issue="$1" slug="$2" title="$3" body="$(msw_abs "$4")" handoff="$(msw_abs "$5")"
shift 5
extra=()
perms='"contents":"write","pull_requests":"write","issues":"write"'
while [ "$#" -gt 0 ]; do
    case "$1" in
    --round)
        [ "$#" -ge 2 ] || msw_fail "--round needs a value"
        extra+=(--round "$2")
        shift 2
        ;;
    --refs)
        extra+=(--refs)
        shift
        ;;
    --workflows-write)
        extra+=(--workflows-write)
        perms="$perms,\"workflows\":\"write\""
        shift
        ;;
    *) msw_fail "unknown option $1" ;;
    esac
done
msw_job_dir "$issue" "$slug" >/dev/null
worktree="$(msw_worktree "$issue" "$slug")"
msw_fetch
code=0
msw_mint "{$perms}" && (cd "$worktree" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$(msw_work_branch)" ship --worktree . --repo "$MSW_REPO" --issue "$issue" \
    --branch "mintswarm/$issue-$slug" --work-branch "$MSW_WORK_BRANCH" --title "$title" --body-file "$body" \
    --handoff "$handoff" ${extra[@]+"${extra[@]}"}) || code=$?
[ "$code" -eq 0 ] || msw_fail "tool ship exited $code; rerun the skill to resume at the failed step"
msw_post_gates "$issue" "$slug"
bash "$(msw_helper deps.sh)" "$issue" "$slug"
