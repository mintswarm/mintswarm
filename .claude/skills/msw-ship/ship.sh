#!/usr/bin/env bash
# ship.sh ISSUE SLUG TITLE DATA_FILE HANDOFF [--round N] [--refs] [--workflows-write] : a job's
#   first push with tool ship (Session procedure, "First push (ship)"): commit of the staged work,
#   push, draft PR, Handoff artefact, Pipeline state and `in review`, with one bee token; then the
#   dependency inputs. The PR's description is the template pull-request/description.md under
#   .mintswarm/pipelines/templates/ of this checkout, rendered over the data `fmt-review.py
#   description` gathers: DATA_FILE, the session's JSON file (`summary`, `changes` and the optional
#   `notes`), and the `verification` of HANDOFF, saved to a temporary file first. A DATA_FILE that is
#   refused, a HANDOFF without its `verification` and a failed render exit 2 with nothing pushed,
#   before the token is minted. A rerun renders again, then tool ship resumes at its failed step; an
#   open PR keeps its description. After the push it sets the keeper check
#   mintswarm/gates to success or failure on the pushed head when a gates round kept at that head
#   (tool ship --local-gates) holds its report (msw_post_gates); a failed post is reported and the
#   script goes on.
# Refuses no-job-dir; document-invalid when HANDOFF does not read, with nothing pushed.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -ge 5 ] || msw_fail "usage: ship.sh ISSUE SLUG TITLE DATA_FILE HANDOFF [--round N] [--refs] [--workflows-write]"
issue="$1" slug="$2" title="$3" data="$(msw_abs "$4")" handoff="$(msw_abs "$5")"
shift 5
round=1
extra=()
perms='"contents":"write","pull_requests":"write","issues":"write"'
while [ "$#" -gt 0 ]; do
    case "$1" in
    --round)
        [ "$#" -ge 2 ] || msw_fail "--round needs a value"
        round="$2"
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
template=pull-request/description.md
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_save_document "$handoff" "$tmp/handoff.md" "$round"
python3 -I "$(msw_helper fmt-review.py)" description "$data" "$tmp/handoff.md" >"$tmp/data.json" ||
    msw_fail "nothing is pushed: the description's data could not be gathered"
msw_template_render "$template" --with "description=$tmp/data.json" >"$tmp/body.md" ||
    msw_fail "nothing is pushed: the render of pipelines/templates/$template stopped; the template render: line above names the file to mend"
code=0
msw_mint "{$perms}" && (cd "$worktree" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$(msw_work_branch)" ship --worktree . --repo "$MSW_REPO" --issue "$issue" \
    --branch "mintswarm/$issue-$slug" --work-branch "$MSW_WORK_BRANCH" --title "$title" --body-file "$tmp/body.md" \
    --handoff "$handoff" ${extra[@]+"${extra[@]}"}) || code=$?
[ "$code" -eq 0 ] || msw_fail "tool ship exited $code; rerun the skill to resume at the failed step"
msw_post_gates "$issue" "$slug"
bash "$(msw_helper deps.sh)" "$issue" "$slug"
