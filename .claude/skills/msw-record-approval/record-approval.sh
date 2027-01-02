#!/usr/bin/env bash
# record-approval.sh ISSUE SLUG RECORD_URL : follows up an approval, a changes request or a rejection
#   the plane recorded on the tracker (Session procedure, step 14, the plane-facts pass). RECORD_URL is
#   the keeper's record on ISSUE: a comment by the keeper opening with a decision marker
#   (`<!-- mintswarm: <kind> <ruling> -->`, the ruling approved, changes_requested or rejected, the
#   steer line and, for a command, its answer marker).
#   Who decided, how and under which policy come from the record's stable line, right after those
#   (`<!-- mintswarm: decided {...} -->`; docs/architecture/approvals.md, "Stable lines"). A record
#   posted before records carried it is read by its sentence.
#   The plane has already posted the record, set msw-state, released the issue, recorded the
#   decision's facts (the decision_taken, its wait, the decomposed root and the state changes) and,
#   for a plan, written the shadow line and the decision artefact; this script posts nothing and
#   records no fact. It prints `record <url> (<kind> <ruling> by <approver>)`. For an approved plan
#   it reads msw-state (msw-state.py get) and, only while the value is still `plan approved`, the
#   plane's target, sets the Pipeline state and msw-state `implementing`; otherwise it writes nothing
#   and says so, so a run on a record already handled is harmless.
#   An approval msw-judged-plan or msw-judged-decomposition posted, whose stable line has the policy
#   `judged-80` or, without the line, whose sentence ends `under the maintainer's standing judged-80
#   policy.`, is skipped: it prints `skipped:` and writes nothing. Only an explicit `policy: null` is
#   a person's decision.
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
marker = re.fullmatch(r"<!-- mintswarm: (plan|design|decomposition) (approved|changes_requested|rejected) -->", lines[0] if lines else "")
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
    ruled = next((m for m in (re.fullmatch(r"\*\*\w+ (approved|changes requested|rejected)\*\* by (\x60+)([^\x60]+)\2 at (\x60+)([^\x60]+)\4\.", line)
                              for line in lines) if m), None)
    judged = r"\*\*\w+ approved\*\* by (\x60+)[^\x60]+\1 at (\x60+)[^\x60]+\2 under the maintainer\x27s standing judged-80 policy\."
    if marker.group(2) == "approved" and any(re.fullmatch(judged, line) for line in lines):
        print("judged")
        sys.exit(0)
    if not ruled or ruled.group(1).replace(" ", "_") != marker.group(2):
        sys.exit(0)
    approver = ruled.group(3)
if not package:
    sys.exit(0)
print("\x1f".join([marker.group(1), marker.group(2), answer.group(1) if answer else "", approver.strip(), package,
                 str(comment.get("html_url") or ""), str(comment.get("created_at") or "")]))
' "$tmp/record.json" "$keeper" "$issue")"
[ -n "$fields" ] ||
    msw_refuse not-a-record "$url is not a keeper approval, changes or rejection record on #$issue"
if [ "$fields" = judged ]; then
    echo "skipped: $url is a judged-80 record; the judged skill followed it up"
    exit 0
fi
IFS=$'\x1f' read -r kind ruling _answer approver _package record_url _record_at <<<"$fields"
echo "record $record_url ($kind $ruling by $approver)"

if [ "$kind" = plan ] && [ "$ruling" = approved ]; then
    value="$(msw_state_value "$issue")"
    if [ "$value" = "plan approved" ]; then
        msw_pipeline_state "$issue" "Implementing" "Plan approved by $approver on the tracker; recorded by the plane; implement dispatched"
        msw_state "$issue" implementing
    else
        echo "msw-state of #$issue is '$value', not 'plan approved': nothing written"
    fi
fi
