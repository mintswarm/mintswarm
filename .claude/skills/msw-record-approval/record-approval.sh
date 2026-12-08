#!/usr/bin/env bash
# record-approval.sh ISSUE SLUG COMMENT_URL|--hand-set BAND [plan|design|decomposition] : records an
#   approval given on the tracker (Session procedure, step 14), only when preconditions.py approval
#   passes: for a plan set by hand (--hand-set), the `hand-set` line watch-plan-approvals.py prints
#   for the issue, with the package digest; for a plan, a design or a decomposition approved by
#   comment, the cited comment by the issue owner with write access, unedited, after the latest
#   package, with `approve` (or, for a plan, `/approve-plan`) as its first line.
#   Then the keeper's approval record, rendered by `tool approval-record` from the package body, the
#   approval's facts and, for a comment, the command comment itself (its note, and its id as the
#   answer marker), after the tool has checked every listed artefact on the issue; the maintainer
#   object in the decision record, published
#   again with its kind given through the publish helper (as the next `decision` round), and the
#   shadow record (plans), which gains the maintainer's line and that round's URL; the release
#   and, for a plan, `plan approved` then `implementing`.
#   Last, the decision_taken facts watch-plan-approvals.py does not record: a plan comment whose
#   first line is `approve`, and every design or decomposition comment, with the root of a
#   decomposed issue; --hand-set and `/approve-plan` record nothing, the watcher being the writer.
#   A fact not recorded, the watcher's exit 3 included, refuses fact-not-recorded at the end.
# Refuses factory-branch first; digest-mismatch unless outputs/<kind>.md is the package digest;
#   binding-mismatch when the tool finds a listed artefact changed or missing; on a failed check
#   passes its refusal code through and posts nothing.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch

[ "$#" -eq 4 ] || [ "$#" -eq 5 ] || msw_fail "usage: record-approval.sh ISSUE SLUG COMMENT_URL|--hand-set BAND [plan|design|decomposition]"
issue="$1" slug="$2" source_="$3" band="$4" kind="${5:-plan}"
case "$kind" in
plan | design | decomposition) ;;
*) msw_fail "the kind must be plan, design or decomposition" ;;
esac
job="$(msw_job_dir "$issue" "$slug")"
base="$(msw_job_base "$job")"
[ -f "$job/outputs/$kind.md" ] || msw_fail "no outputs/$kind.md in the job"
sha="$(shasum -a 256 "$job/outputs/$kind.md" | cut -c1-64)"
comment=""
if [ "$source_" != "--hand-set" ]; then
    comment="${source_##*issuecomment-}"
    case "$comment" in '' | *[!0-9]*) msw_fail "not a comment URL: $source_" ;; esac
fi
precondition="$(msw_helper preconditions.py)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_setup
cd "$MSW_ROOT"

if [ "$kind" = plan ] && [ -z "$comment" ]; then
    watch_exit=0
    python3 -I "$MSW_GITHUB/watch-plan-approvals.py" "$issue" --base "$base" >"$tmp/watch" || watch_exit=$?
    if [ "$watch_exit" -eq 3 ]; then
        MSW_FACT_FAILED=1
    fi
    checked="$(msw_check python3 -I "$precondition" approval --issue "$issue" --hand-set --sha "$sha" \
        --watch "$tmp/watch" --watch-exit "$watch_exit")"
    at="$(date -u +%FT%TZ)"
else
    [ -n "$comment" ] || msw_fail "a $kind approval cites the approving comment, not --hand-set"
    bee="$(msw_check python3 -I "$precondition" identities | sed -n 1p)"
    msw_gh api "repos/{owner}/{repo}/issues/comments/$comment" >"$tmp/comment.json"
    msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" >"$tmp/comments.json"
    python3 -I -c '
import json, sys
pages, bee, marker = json.load(open(sys.argv[1])), sys.argv[2], sys.argv[3]
items = [c for page in pages for c in (page if isinstance(page, list) else [page])]
found = [c for c in items if c["user"]["login"] == bee and c["body"].replace("\r\n", "\n").split("\n", 1)[0].strip() == marker]
json.dump(found[-1] if found else {}, open(sys.argv[4], "w"))
' "$tmp/comments.json" "$bee" "<!-- mintswarm: $kind approval package -->" "$tmp/package.json"
    owner="$(python3 -I "$MSW_GITHUB/assign-approvers.py" assign "$issue" plan --dry-run | head -1)"
    [ -n "$owner" ] || msw_fail "no owner found for #$issue"
    permission="$(msw_gh api "repos/{owner}/{repo}/collaborators/$owner/permission" --jq .permission)"
    checked="$(msw_check python3 -I "$precondition" approval --kind "$kind" --comment-json "$tmp/comment.json" \
        --package-json "$tmp/package.json" --owner "$owner" --permission "$permission")"
    [ "$(sed -n 3p <<<"$checked")" = "$sha" ] ||
        msw_refuse digest-mismatch "outputs/$kind.md is not the package's digest $(sed -n 3p <<<"$checked")"
    at="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["created_at"])' "$tmp/comment.json")"
    first="$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["body"].replace("\r\n", "\n").split("\n", 1)[0].strip().lower())' \
        "$tmp/comment.json")"
fi
login="$(sed -n 1p <<<"$checked")" package="$(sed -n 2p <<<"$checked")"

# The package body: from the package comment read above, or by the id in the hand-set line's URL.
if [ -n "$comment" ]; then
    python3 -I -c 'import json, sys; open(sys.argv[2], "w").write(json.load(open(sys.argv[1]))["body"])' \
        "$tmp/package.json" "$tmp/package.md"
else
    package_id="${package##*issuecomment-}"
    case "$package_id" in '' | *[!0-9]*) msw_fail "the hand-set line names no package comment: $package" ;; esac
    msw_gh api "repos/{owner}/{repo}/issues/comments/$package_id" --jq .body >"$tmp/package.md"
fi
# The record's note: the command comment's own, as the plane takes it; the hand-set sentence otherwise.
tool_args=(approval-record --repo "$MSW_REPO" --issue "$issue" --package "$tmp/package.md" --package-url "$package"
    --ruling approved --approver "$login" --time "$at")
if [ -n "$comment" ]; then
    python3 -I -c 'import json, sys; open(sys.argv[2], "w").write(json.load(open(sys.argv[1]))["body"])' \
        "$tmp/comment.json" "$tmp/command.md"
    tool_args+=(--answer "$comment")
    if [ "$first" = /approve-plan ]; then
        # `/approve-plan` is no command the tool reads: its other lines are the note, blank when none.
        note="$(python3 -I -c 'import sys; t = open(sys.argv[1]).read().replace("\r\n", "\n"); print(t.split("\n", 1)[1].strip() if "\n" in t else "")' "$tmp/command.md")"
        if [ -n "$note" ]; then
            tool_args+=(--note "$note")
        fi
    else
        tool_args+=(--command "$tmp/command.md")
    fi
else
    tool_args+=(--note "Set by hand to plan approved on the tracker (assessed $band).")
fi
# Mint first: a failed mint is no binding mismatch, so only the tool's own exit 1 refuses.
msw_mint '{"issues":"read"}' || msw_fail "no issues-read token could be minted for tool approval-record"
tool_exit=0
MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" "${tool_args[@]}" >"$tmp/record.md" 2>"$tmp/tool.err" ||
    tool_exit=$?
case "$tool_exit" in
0) ;;
1) msw_refuse binding-mismatch "$(cat "$tmp/tool.err")" ;;
*) msw_fail "tool approval-record failed: $(cat "$tmp/tool.err")" ;;
esac
record="$(msw_keeper_comment "$issue" "$tmp/record.md")"
echo "record $record"

if [ "$kind" = plan ] && [ -f "$job/outputs/decision.json" ]; then
    line="$(python3 -I "$MSW_SKILLS/msw-record-approval/maintainer.py" "$job/outputs/decision.json" approved "$login" "$at" "$record")"
    decided="$(msw_publish_kind "$issue" decision "$job/outputs/decision.json")" ||
        msw_fail "the decision artefact was not published"
    decided_url="$(msw_binding_url "$decided")" || msw_fail "the publish helper printed no binding: $decided"
    echo "decision $decided"
    identities="$(msw_check python3 -I "$precondition" identities)"
    bee="$(sed -n 1p <<<"$identities")"
    [ -n "$bee" ] || msw_fail "preconditions.py identities printed no bee login"
    shadow="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" \
        --jq ".[] | select(.user.login == \"$bee\") | select(.body | contains(\"[Plan approval decision](\")) | .id" | tail -1)"
    if [ -n "$shadow" ]; then
        msw_gh api "repos/{owner}/{repo}/issues/comments/$shadow" --jq .body >"$tmp/shadow.md"
        printf "\n%s\nDecision with the maintainer's ruling: %s\n" "$line" "$decided_url" >>"$tmp/shadow.md"
        msw_gh api -X PATCH "repos/{owner}/{repo}/issues/comments/$shadow" -F "body=@$tmp/shadow.md" --jq .html_url
    fi
fi
python3 -I "$MSW_GITHUB/assign-approvers.py" release "$issue" plan | tail -1
if [ "$kind" = plan ]; then
    msw_pipeline_state "$issue" "Implementing" "Plan approved by $login on the tracker; record posted; implement dispatched"
    msw_state "$issue" "plan approved"
    msw_state "$issue" implementing
fi
if [ -n "$comment" ] && { [ "$kind" != plan ] || [ "$first" != /approve-plan ]; }; then
    case "$kind" in
    plan) stage=plan ;;
    design) stage=design ;;
    decomposition) stage=decompose ;;
    esac
    msw_fact decision --issue "$issue" --kind "${kind}_approval" --stage "$stage" --url "$source_" \
        --request-url "$package" --time "$at" --actor-kind human --actor "$login" --verdict approved
    if [ "$kind" = decomposition ]; then
        msw_fact root --issue "$issue" --outcome decomposed --end "$at"
    fi
fi
msw_facts_done
