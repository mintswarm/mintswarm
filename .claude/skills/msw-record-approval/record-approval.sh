#!/usr/bin/env bash
# record-approval.sh ISSUE SLUG RECORD_URL : records the facts of an approval or rejection the
#   plane recorded on the tracker (Session procedure, step 14, the plane-facts pass). RECORD_URL is
#   the keeper's record on ISSUE: a comment by the keeper opening with a decision marker
#   (`<!-- mintswarm: <kind> <ruling> -->`, the steer line and, for a command, its answer marker).
#   Who decided, how and under which policy come from the record's stable line, right after those
#   (`<!-- mintswarm: decided {...} -->`; docs/architecture/approvals.md, "Stable lines"). A record
#   posted before records carried it is read by its sentence.
#   The plane has already posted the record, set msw-state, released the issue and, for a plan,
#   written the shadow line and the decision artefact; this script posts nothing.
#   It records the human decision_taken from the record: the answered command's URL and time, or,
#   for a record with no answer marker (a label), the record's own URL and time; for an approved
#   decomposition also the decomposed item root; for an approved plan it then sets the Pipeline
#   state and msw-state `implementing`. A fact not recorded refuses fact-not-recorded at the end.
#   An approval msw-judged-plan or msw-judged-decomposition posted, whose stable line has the policy
#   `judged-80` or, without the line, whose sentence ends `under the maintainer's standing judged-80
#   policy.`, is skipped: it prints `skipped:` and records nothing, since that skill recorded its
#   facts. Only an explicit `policy: null` is a person's decision.
# Refuses factory-branch first; no-job-dir; not-a-record unless the comment is the keeper's, on
#   ISSUE, with a decision marker, a stable line that reads and agrees with it (or, without one, an
#   approver line) and a package line; a rejection under `judged-80`, and any other policy, are no
#   record either.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
msw_refuse_factory_branch

[ "$#" -eq 3 ] || msw_fail "usage: record-approval.sh ISSUE SLUG RECORD_URL"
issue="$1" slug="$2" url="$3"
case "$issue" in '' | *[!0-9]*) msw_fail "not an issue number: $issue" ;; esac
msw_job_dir "$issue" "$slug" >/dev/null
record_id="${url##*issuecomment-}"
case "$record_id" in '' | *[!0-9]*) msw_fail "not a comment URL: $url" ;; esac
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_setup
cd "$MSW_ROOT"

keeper="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities | sed -n 2p)"
[ -n "$keeper" ] || msw_fail "preconditions.py identities printed no keeper login"
msw_gh api "repos/{owner}/{repo}/issues/comments/$record_id" >"$tmp/record.json" ||
    msw_fail "cannot read the comment $url"
# The record's fields, separated by US (0x1f): kind, ruling, answer id (empty for none), approver, package
# URL, the record's html_url and created_at; nothing when the comment is no keeper record on ISSUE.
fields="$(python3 -I -c '
import json, re, sys
comment, keeper, issue = json.load(open(sys.argv[1])), sys.argv[2], sys.argv[3]
login = str((comment.get("user") or {}).get("login") or "")
on_issue = str(comment.get("issue_url") or "").endswith(f"/issues/{issue}")
lines = [line.strip() for line in str(comment.get("body") or "").replace("\r\n", "\n").split("\n")]
marker = re.fullmatch(r"<!-- mintswarm: (plan|design|decomposition) (approved|rejected) -->", lines[0] if lines else "")
if login != keeper or not on_issue or not marker or len(lines) < 2 or lines[1] != "<!-- mintswarm: steer -->":
    sys.exit(0)
answer = re.fullmatch(r"<!-- mintswarm: answer ([1-9][0-9]*) -->", lines[2] if len(lines) > 2 else "")
package = next((line[len("- Package: "):] for line in lines if line.startswith("- Package: ")), "")
opening, closing = "<!-- mintswarm: decided ", " -->"
place = 3 if answer else 2
decided = lines[place] if len(lines) > place else ""
filled = lambda value: isinstance(value, str) and value != ""
if decided.startswith(opening):
    # The stable line decides alone: the sentence under it is never read, also when the line is bad.
    try:
        data = json.loads(decided[len(opening):-len(closing)]) if decided.endswith(closing) else None
        # A lone surrogate, which json.loads takes, is no text: this raises a ValueError.
        json.dumps(data, ensure_ascii=False).encode()
    except (ValueError, RecursionError):
        data = None
    if not isinstance(data, dict) or set(data) != {"ruling", "by", "at", "policy"}:
        sys.exit(0)
    if not all(filled(data.get(key)) for key in ("ruling", "by", "at")):
        sys.exit(0)
    if data["ruling"] != marker.group(2):
        sys.exit(0)
    if data["policy"] is None:
        approver = data["by"]
    elif data["policy"] == "judged-80" and data["ruling"] == "approved":
        print("judged")
        sys.exit(0)
    else:
        sys.exit(0)
else:
    # A record posted before records carried the line.
    ruled = next((m for m in (re.fullmatch(r"\*\*\w+ (approved|rejected)\*\* by (\x60+)([^\x60]+)\2 at (\x60+)([^\x60]+)\4\.", line)
                              for line in lines) if m), None)
    judged = r"\*\*\w+ approved\*\* by (\x60+)[^\x60]+\1 at (\x60+)[^\x60]+\2 under the maintainer\x27s standing judged-80 policy\."
    if marker.group(2) == "approved" and any(re.fullmatch(judged, line) for line in lines):
        print("judged")
        sys.exit(0)
    if not ruled or ruled.group(1) != marker.group(2):
        sys.exit(0)
    approver = ruled.group(3)
if not package:
    sys.exit(0)
print("\x1f".join([marker.group(1), marker.group(2), answer.group(1) if answer else "", approver.strip(), package,
                 str(comment.get("html_url") or ""), str(comment.get("created_at") or "")]))
' "$tmp/record.json" "$keeper" "$issue")"
[ -n "$fields" ] ||
    msw_refuse not-a-record "$url is not a keeper approval or rejection record on #$issue"
if [ "$fields" = judged ]; then
    echo "skipped: $url is a judged-80 record; the judged skill recorded its facts"
    exit 0
fi
IFS=$'\x1f' read -r kind ruling answer approver package record_url record_at <<<"$fields"
echo "record $record_url ($kind $ruling by $approver)"

if [ -n "$answer" ]; then
    source_url="${record_url%%#*}#issuecomment-$answer"
    at="$(msw_gh api "repos/{owner}/{repo}/issues/comments/$answer" --jq .created_at)" ||
        msw_fail "cannot read the command comment $source_url"
else
    source_url="$record_url" at="$record_at"
fi
if [ "$kind" = plan ] && [ "$ruling" = approved ]; then
    msw_pipeline_state "$issue" "Implementing" "Plan approved by $approver on the tracker; recorded by the plane; implement dispatched"
    msw_state "$issue" implementing
fi
case "$kind" in
plan) stage=plan ;;
design) stage=design ;;
decomposition) stage=decompose ;;
esac
msw_fact decision --issue "$issue" --kind "${kind}_approval" --stage "$stage" --url "$source_url" \
    --request-url "$package" --time "$at" --actor-kind human --actor "$approver" --verdict "$ruling"
if [ "$kind" = decomposition ] && [ "$ruling" = approved ]; then
    msw_fact root --issue "$issue" --outcome decomposed --end "$at"
fi
msw_facts_done
