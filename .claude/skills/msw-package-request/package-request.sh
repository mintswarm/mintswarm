#!/usr/bin/env bash
# package-request.sh ISSUE design|decomposition PACKAGE_URL : records a design or decomposition
#   approval package posted on the issue as the item's decision_requested (Session procedure,
#   step 19 and step 11, item 4); package-post.sh runs it right after it posts one. It reads the
#   comment, then runs `tool fact request --kind design_approval|decomposition_approval --stage
#   design|decompose` with its URL and created_at, and imports the journal into the plane's facts
#   table (msw_facts_import), so the plane's approvals find the request, its run and the judge's
#   confidence_scored there. It makes no tracker write: package-post.sh writes the Status line and
#   msw-state.
# Refuses not-a-package unless the comment is the bee's and its first line is
#   `<!-- mintswarm: <kind> approval package -->`; fact-not-recorded when the fact was not written or
#   the import failed, a missing plane settings file included.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 3 ] || msw_fail "usage: package-request.sh ISSUE design|decomposition PACKAGE_URL"
issue="$1" kind="$2" url="$3"
case "$issue" in '' | *[!0-9]*) msw_fail "not an issue number: $issue" ;; esac
case "$kind" in
design) fact_kind=design_approval stage=design ;;
decomposition) fact_kind=decomposition_approval stage=decompose ;;
*) msw_fail "the kind must be design or decomposition" ;;
esac
comment="${url##*issuecomment-}"
case "$comment" in '' | *[!0-9]*) msw_fail "not a comment URL: $url" ;; esac
cd "$MSW_ROOT"
bee="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities | sed -n 1p)"
[ -n "$bee" ] || msw_fail "preconditions.py identities printed no bee login"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
msw_gh api "repos/{owner}/{repo}/issues/comments/$comment" >"$tmp/comment.json" || msw_fail "cannot read $url"
at="$(python3 -I -c '
import json, sys
c, bee, marker = json.load(open(sys.argv[1])), sys.argv[2], sys.argv[3]
first = c.get("body", "").replace("\r\n", "\n").split("\n", 1)[0].strip()
if c.get("user", {}).get("login") != bee or first != marker:
    sys.exit(1)
print(c["created_at"])
' "$tmp/comment.json" "$bee" "<!-- mintswarm: $kind approval package -->")" ||
    msw_refuse not-a-package "$url is not a $kind approval package posted by $bee"
msw_fact request --issue "$issue" --kind "$fact_kind" --stage "$stage" --url "$url" --time "$at"
msw_facts_import
msw_facts_done
echo "requested #$issue $kind $url"
