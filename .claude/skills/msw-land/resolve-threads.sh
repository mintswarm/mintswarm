#!/usr/bin/env bash
# resolve-threads.sh fixed ISSUE SLUG PR SHA : for every address artefact the job recorded, replies
#   to and resolves each unresolved bot review thread of address round N whose finding that round
#   marks `fixed` in the `responses` of its frontmatter, read with `tool frontmatter show`, citing
#   SHA. The address artefacts are read by number: the third field of each `address` binding line
#   address.sh appends to the job's .mintswarm/job/address-bindings, each number once, never by
#   name or URL. A job without that file, or with no address binding line in it, prints one line
#   and leaves every thread open; a number
#   no artefact answers to is skipped with one line on stderr. Each round N is read from the
#   document's `# Address round N:` title, the first line after its frontmatter. A document without
#   that title is skipped with one line on stderr. A round whose frontmatter does not read has no
#   responses: its threads stay open.
# resolve-threads.sh accepted PR ROUND URL : after review round ROUND passed with no findings,
#   replies to and resolves every unresolved bot review thread, each a dispute the round accepted.
# The msw-land skill owns it; land and judged-land call it.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

msw_setup
owner="${MSW_REPO%%/*}" name="${MSW_REPO#*/}"
bee="$(python3 -I "$(msw_helper preconditions.py)" identities | head -1)" || msw_fail "cannot read the bee's login"
bee="${bee%"[bot]"}"
case "$bee" in '' | *[!A-Za-z0-9-]*) msw_fail "the bee's login is not usable" ;; esac

# threads PR: one `<thread id>\t<finding id>\t<round>` line per unresolved bot review thread.
threads() {
    msw_gh api graphql -F "n=$1" -f "o=$owner" -f "r=$name" -f query='query($o:String!,$r:String!,$n:Int!){ repository(owner:$o,name:$r){ pullRequest(number:$n){ reviewThreads(first:100){ nodes{ id isResolved comments(first:1){ nodes{ body author{ login } } } } } } } }' \
        --jq '.data.repository.pullRequest.reviewThreads.nodes[] | select(.isResolved | not) | select(.comments.nodes[0].author.login | . == "'"$bee"'" or . == "'"$bee"'[bot]") | [.id, ((.comments.nodes[0].body | capture("\\*\\*(?<f>[A-Z][0-9]+) ·").f) // ""), ((.comments.nodes[0].body | capture("\\(round (?<k>[0-9]+)\\)").k) // "")] | @tsv'
}

# resolve THREAD BODY: replies to the thread and resolves it.
resolve() {
    msw_gh api graphql -f "t=$1" -f "b=$2" -f query='mutation($t:ID!,$b:String!){ addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$t,body:$b}){ comment{ id } } resolveReviewThread(input:{threadId:$t}){ thread{ isResolved } } }' \
        --jq '.data.resolveReviewThread.thread.isResolved'
}

case "${1:-}" in
fixed)
    [ "$#" -eq 5 ] || msw_fail "usage: resolve-threads.sh fixed ISSUE SLUG PR SHA"
    issue="$2" slug="$3" pr="$4" sha="$5"
    bindings="$(msw_job_dir "$issue" "$slug")/address-bindings"
    if [ ! -f "$bindings" ]; then
        echo "no address round recorded in $bindings; every thread stays open"
        exit 0
    fi
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    while IFS= read -r line; do
        [ "${line%% *}" = address ] || continue
        msw_binding_number "$line" || echo "not a binding line in $bindings: $line" >&2
    done <"$bindings" | sort -nu >"$tmp/numbers"
    if [ ! -s "$tmp/numbers" ]; then
        echo "no address round recorded in $bindings; every thread stays open"
        exit 0
    fi
    while IFS= read -r number; do
        if ! msw_gh api "repos/{owner}/{repo}/issues/$issue/artifacts/$number" --jq .artifact.body >"$tmp/artefact.md" ||
            [ ! -s "$tmp/artefact.md" ]; then
            echo "address artefact $number cannot be read; skipped" >&2
            continue
        fi
        # The title is the first line after the frontmatter block (line 1 `---` up to the next
        # line that is exactly `---`).
        title="$(awk 'NR == 1 && $0 == "---" { fm = 1; next } fm == 1 { if ($0 == "---") fm = 2; next } { print; exit }' "$tmp/artefact.md")"
        round="$(printf '%s\n' "$title" | sed -n 's/^# Address round \([1-9][0-9]*\):.*/\1/p')"
        if [ -z "$round" ]; then
            echo "artefact $number has no '# Address round N:' title; skipped" >&2
            continue
        fi
        mv "$tmp/artefact.md" "$tmp/address-$round.md"
        if ! (cd "$MSW_ROOT" && msw_tool frontmatter show "$tmp/address-$round.md") >"$tmp/address-$round.json"; then
            echo "address round $round: its frontmatter does not read, so it has no responses" >&2
            printf '{}\n' >"$tmp/address-$round.json"
        fi
    done <"$tmp/numbers"
    threads "$pr" >"$tmp/threads"
    while IFS=$'\t' read -r thread finding round; do
        [ -n "$finding" ] && [ -n "$round" ] && [ -f "$tmp/address-$round.json" ] || continue
        response="$(python3 -I -c 'import json, sys
data = json.load(open(sys.argv[1]))
answers = data.get("responses") if isinstance(data, dict) else None
print(next((a.get("response", "") for a in answers or [] if isinstance(a, dict) and a.get("finding") == sys.argv[2]), ""))' \
            "$tmp/address-$round.json" "$finding" || true)"
        case "$response" in
        fixed) echo "$finding (round $round) resolved: $(resolve "$thread" "Fixed in $sha (address round $round).")" ;;
        *) echo "$finding (round $round) left open (${response:-no response})" ;;
        esac
    done <"$tmp/threads"
    ;;
accepted)
    [ "$#" -eq 4 ] || msw_fail "usage: resolve-threads.sh accepted PR ROUND URL"
    pr="$2" round="$3" url="$4"
    threads "$pr" | while IFS=$'\t' read -r thread finding _; do
        echo "${finding:-thread} resolved: $(resolve "$thread" "Dispute accepted: review round $round ([review]($url)) passed without raising it again.")"
    done
    ;;
*) msw_fail "usage: resolve-threads.sh fixed ISSUE SLUG PR SHA | accepted PR ROUND URL" ;;
esac
