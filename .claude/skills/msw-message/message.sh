#!/usr/bin/env bash
# message.sh KIND NUMBER DATA_FILE [--again | --edit URL] : renders one of the session's messages from its template
#   under .mintswarm/pipelines/templates/messages/ of this checkout, over the data message.py gathers from
#   the JSON file DATA_FILE, and posts it on the issue or pull request NUMBER, printing the comment's URL
#   and nothing else on stdout. The KINDs, whose template has the same name:
#     needs-input, review-cap       as the bee, opened by the note marker
#     external-steps                as the bee
#     glossary-replaced             as the bee, after it has closed the pull request NUMBER
#     qa-record, steer              as the keeper, opened by the steer marker, which `mintswarm-server
#                                   comment --marker steer` writes
#   Code writes the marker lines; message.py check refuses a render that holds one, or one that does not
#   keep the quoted questions, answers and words unchanged.
#   Before it posts, it reads every comment on NUMBER. When one has the same text, whoever wrote it, it
#   posts nothing and refuses already-posted with that comment's URL; --again leaves the reading out
#   and posts the text once more.
#   Bad data, a failed render, a failed check, and a failed read or close exit 2 with nothing posted.
#   A failed post exits 2 as well, but the comment may stand there: run the same command again without
#   --again, which refuses already-posted when it does. It never posts twice in one run.
#   --edit URL, for qa-record only, posts nothing: it edits the keeper's Q&A record at URL on NUMBER in
#   place, as the keeper, into the render, which adds the decision notes of the data file's `notes`
#   (Session procedure, step 24). message.py edit refuses not-editable, with nothing written, unless that
#   comment is the keeper's, opens with the steer marker and differs from the render only by the added
#   note lines; an equal text writes nothing and prints URL. A failed or unconfirmed edit exits 2: run the
#   same command again, which finds the equal text when the edit landed.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

usage="usage: message.sh needs-input|review-cap|external-steps|qa-record|steer|glossary-replaced NUMBER DATA_FILE [--again | --edit URL]"
[ "$#" -ge 3 ] && [ "$#" -le 5 ] || msw_fail "$usage"
kind="$1" number="$2" data="$3" again="" edit=""
case "$#:${4:-}" in
3:) ;;
4:--again) again="$4" ;;
5:--edit) edit="$5" ;;
*) msw_fail "unknown option ${*:4}; $usage" ;;
esac
marker="" keeper=""
case "$kind" in
needs-input | review-cap) marker="<!-- mintswarm: note -->" ;;
external-steps | glossary-replaced) ;;
qa-record | steer) marker="<!-- mintswarm: steer -->" keeper=1 ;;
*) msw_fail "unknown message $kind; $usage" ;;
esac
case "$number" in "" | 0* | *[!0-9]*) msw_fail "$number is no issue or pull request number; $usage" ;; esac
if [ "$#" -eq 5 ]; then
    [ "$kind" = qa-record ] || msw_fail "--edit is for qa-record only; $usage"
    [[ "$edit" =~ ^https://[^[:space:]]+$ ]] || msw_fail "--edit needs the full URL of the record; $usage"
fi
[ -f "$data" ] || msw_fail "no data file $data"
messages="$(msw_helper message.py)"
msw_fetch
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

cap=()
if [ "$kind" = review-cap ]; then
    found="$(python3 -I "$messages" stage "$data")" || msw_fail "nothing is posted: the review does not read"
    stage="$(sed -n 1p <<<"$found")" job="$(sed -n 2p <<<"$found")" base=""
    if [ -n "$job" ]; then
        base="$(msw_job_base "$job")" || exit 2
    fi
    cap=("$(msw_review_cap "$stage" "$base")")
fi
python3 -I "$messages" data "$kind" "$data" ${cap[@]+"${cap[@]}"} >"$tmp/data.json" ||
    msw_fail "nothing is posted: the data of the $kind message could not be gathered"
msw_message_render "$kind.md" "$tmp/body.md" --with "message=$tmp/data.json"
python3 -I "$messages" check "$kind" "$tmp/data.json" "$tmp/body.md" ||
    msw_fail "nothing is posted: mend pipelines/templates/messages/$kind.md, whose render the check above refuses"
{
    [ -z "$marker" ] || printf '%s\n' "$marker"
    cat "$tmp/body.md"
} >"$tmp/comment.md"

if [ -n "$edit" ]; then
    identities="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
    login="$(sed -n 2p <<<"$identities")"
    [ -n "$login" ] || msw_fail "nothing is edited: preconditions.py identities printed no keeper login"
    msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$number/comments?per_page=100" >"$tmp/comments.json" ||
        msw_fail "nothing is edited: the comments on #$number could not be read"
    status=0
    found="$(python3 -I "$messages" edit "$login" "$edit" "$tmp/comment.md" <"$tmp/comments.json" 2>"$tmp/why")" ||
        status=$?
    case "$status" in
    0) ;;
    1) msw_refuse not-editable "$(sed 's/^message.py: //' "$tmp/why"); nothing is edited" ;;
    *)
        cat "$tmp/why" >&2
        msw_fail "nothing is edited: the comments on #$number could not be read"
        ;;
    esac
    if [ "$found" = same ]; then
        printf '%s\n' "$edit"
        exit 0
    fi
    id="${found#edit }"
    [[ "$found" =~ ^edit\ [0-9]+$ ]] || msw_fail "nothing is edited: message.py edit printed $found"
    edited=0
    url="$(msw_keeper api -X PATCH "repos/{owner}/{repo}/issues/comments/$id" -F "body=@$tmp/comment.md" --jq .html_url)" ||
        edited=$?
    if [ "$edited" -ne 0 ] || [ "$url" != "$edit" ]; then
        msw_fail "the edit of $edit was not confirmed (exit $edited) and may have landed: run the same command again, which writes nothing when it did"
    fi
    printf '%s\n' "$url"
    exit 0
fi
if [ -z "$again" ]; then
    msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$number/comments?per_page=100" >"$tmp/comments.json" ||
        msw_fail "nothing is posted: the comments on #$number could not be read"
    found="$(python3 -I "$messages" equal "$tmp/comment.md" <"$tmp/comments.json")" ||
        msw_fail "nothing is posted: the comments on #$number could not be read"
    [ -z "$found" ] ||
        msw_refuse already-posted "the same text stands on #$number, ${found%% *} time(s), the newest at ${found#* }; nothing is posted. If this is a new message in the same words, --again posts it once more"
fi
if [ "$kind" = glossary-replaced ]; then
    state="$(msw_gh pr view "$number" --json state --jq .state)" ||
        msw_fail "nothing is posted: the state of PR #$number could not be read"
    case "$state" in
    OPEN)
        msw_gh pr close "$number" >&2 ||
            msw_fail "nothing is posted: PR #$number could not be closed; run the same command again"
        ;;
    CLOSED) ;;
    *) msw_fail "nothing is posted: PR #$number is ${state:-in no known state}, so nothing replaces it" ;;
    esac
fi

posted=0
if [ -n "$keeper" ]; then
    url="$(msw_server comment --repo "$MSW_REPO" --project-setup "$MSW_DOGFOOD/project-setup.yaml" \
        --issue "$number" --body-file "$tmp/body.md" --marker steer)" || posted=$?
else
    url="$(msw_comment "$number" "$tmp/comment.md")" || posted=$?
fi
if [ "$posted" -ne 0 ] || ! [[ "$url" =~ ^https://[^[:space:]]+$ ]]; then
    msw_fail "the $kind message was not confirmed (exit $posted) and may stand on #$number: run the same command again without --again, which refuses already-posted when it does"
fi
printf '%s\n' "$url"
