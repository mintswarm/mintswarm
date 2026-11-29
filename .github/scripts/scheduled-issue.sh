#!/usr/bin/env bash
# Keeps one open issue per scheduled check: opens it, or comments on it, when the check fails,
# and closes it when the check passes again. Only scheduled runs report this way; a PR shows its
# result as the check itself.
#
#   scheduled-issue.sh failed|passed TITLE BODY
#
# TITLE names the issue and finds it again, so it must stay the same between runs. BODY is used
# only when the issue is opened. Needs GH_TOKEN with issues: write, GH_REPO and RUN_URL; LABELS,
# a comma-separated list, is applied when the issue is opened.
set -euo pipefail
outcome="$1"
title="$2"
body="$3"
open="$(gh issue list --state open --search "\"$title\" in:title" --json number,title \
    --jq "map(select(.title == \"$title\")) | .[0].number // empty")"
case "$outcome" in
    failed)
        if [ -n "$open" ]; then
            gh issue comment "$open" --body "Still failing: $RUN_URL"
        else
            gh issue create --title "$title" --body "$body

Run: $RUN_URL" ${LABELS:+--label "$LABELS"}
        fi
        ;;
    passed)
        if [ -n "$open" ]; then
            gh issue close "$open" --comment "Passes again: $RUN_URL"
        fi
        ;;
    *)
        printf '%s\n' "usage: scheduled-issue.sh failed|passed TITLE BODY" >&2
        exit 2
        ;;
esac
