#!/usr/bin/env bash
# new-job.sh ISSUE SLUG KIND : starts a job once `tool intake-trust` finds the issue eligible and its
#   text and its parent's accepted at origin/<work branch>: the worktree and branch
#   mintswarm/<issue>-<slug> from that commit, the holder record (msw_hold), inputs/issue.md and the
#   parent's issue, both from the text the tool judged, the artefacts the parent's keeper approval
#   records bind (msw_parent_artefacts, by number), inputs/vcs.json, the Pipeline state artefact, the
#   `analysing` state and the ancestor decisions. Copies the main checkout's build/ort and
#   build/models into the worktree when it has them, so the job's runner builds and tests need no
#   fetch.
# new-job.sh --refresh ISSUE SLUG : rebuilds inputs/issue.md, keeping its kind, once the same check
#   accepts the issue at origin/<work branch>; a refusal leaves it as it was.
# new-job.sh --review ISSUE SLUG KIND ROUND : makes or refreshes the review job of the author job
#   ISSUE SLUG for artefact review round ROUND of KIND (plan, design or decomposition), Session
#   procedure step 23. When its worktree mintswarm-<issue>-<slug>-<kind>-review is missing, adds it
#   on the branch mintswarm/<issue>-<slug>-<kind>-review at the base in the author job's
#   inputs/vcs.json, never at origin/<work branch>, and writes the holder record. Every run copies
#   the author job's inputs/issue.md and inputs/vcs.json, runs the ancestor decisions, updates the
#   issue's existing Pipeline state to `<Kind> review round <ROUND>` and sets `planning` (plan,
#   decomposition) or `designing` (design). It publishes no new Pipeline state, sets no
#   `analysing` and copies no parent artefacts.
# Refuses job-exists for an existing worktree (but for --review, which runs every round),
#   issue-not-eligible for an issue without a trusted label that a trusted actor set, and
#   issue-text-not-accepted for a title or body, the issue's or its parent's, that someone who is not
#   a trusted actor edited since, or a parent with an event GitHub does not show, both before it creates or rewrites anything; --review copies the
#   accepted issue.md, so only the parent's text is judged there, by the ancestor decisions, which
#   every run but --refresh makes; and no-job-dir for --refresh or --review without the job.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

# The texts `tool intake-trust` accepted, which no run leaves behind.
judged="$(mktemp -d)"
trap 'rm -rf "$judged"' EXIT

# can_write LOGIN: whether LOGIN has write access, judged as ancestor-decisions.py judges it. A 404
#   means no access; any other failed or unusable answer exits 2.
can_write() {
    local err answer reason status=0
    err="$(mktemp)"
    answer="$(msw_gh api "repos/{owner}/{repo}/collaborators/$1/permission" \
        --jq '(.permission | IN("admin", "write")) or (.role_name | IN("admin", "maintain", "write"))' 2>"$err")" || status=$?
    reason="$(cat "$err")"
    rm -f "$err"
    if [ "$status" -ne 0 ]; then
        if grep -q '^gh: .*(HTTP 404)$' <<<"$reason"; then return 1; fi
        msw_fail "cannot read the permission of $1: ${reason:-exit $status}"
    fi
    case "$answer" in
    true) return 0 ;;
    false) return 1 ;;
    *) msw_fail "the permission of $1 has no usable answer" ;;
    esac
}

# marked_comments ISSUE KIND...: the issue's comments that open with the marker of a KIND (steer or
#   note), one JSON object a line: kind, login, url, body and counts. This is the one place that says
#   whose comments count: the keeper's, the bee's and those of persons with write access. An App
#   counts by account type Bot and its whole login, a person by type User and write access. A steer by
#   the bee counts only before the cut-over, which says who relays decisions; a note is no decision, so
#   the bee's counts at any time. A failed read exits 2: `set -e` does not hold inside `$(...)`, so
#   each step checks itself.
marked_comments() {
    local issue="$1" identities bee keeper cutover kinds comments logins login writers=""
    shift
    identities="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
    bee="$(sed -n 1p <<<"$identities")" keeper="$(sed -n 2p <<<"$identities")" cutover="$(sed -n 3p <<<"$identities")"
    [ -n "$bee" ] && [ -n "$keeper" ] && [ -n "$cutover" ] || msw_fail "preconditions.py identities printed no logins"
    kinds="$(printf '"%s", ' "$@")"
    comments="$(msw_gh api --paginate "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" \
        --jq '.[] | (.body // "") as $body | ('"${kinds%, }"') as $kind
            | select($body | startswith("<!-- mintswarm: \($kind) -->"))
            | {kind: $kind, login: (.user.login // "ghost"), type: .user.type, created_at, url: .html_url, body: $body}')" ||
        msw_fail "cannot read the comments of #$issue"
    logins="$(jq -rs 'map(select(.type == "User") | .login) | unique | .[]' <<<"$comments")" ||
        msw_fail "cannot read the authors of the comments of #$issue"
    for login in $logins; do
        if can_write "$login"; then writers+="$login"$'\n'; fi
    done
    jq -c --arg bee "$bee" --arg keeper "$keeper" --arg cutover "$cutover" --arg writers "$writers" '
        def is($login): ascii_downcase == ($login | ascii_downcase);
        .login as $login
        | {kind, login, url, body, counts: (
            (.type == "Bot" and (($login | is($keeper))
                or (($login | is($bee)) and (.kind == "note" or .created_at < $cutover))))
            or (.type == "User" and ($writers | split("\n") | any(. == $login))))}' <<<"$comments" ||
        msw_fail "cannot judge the authors of the comments of #$issue"
}

# counted KIND: the bodies of the KIND comments that count, from marked_comments' lines on stdin.
counted() {
    jq -r --arg kind "$1" 'select(.kind == $kind and .counts) | .body + "\n"'
}

# issue_document ISSUE KIND TEXT OUT: the header and the body, from the accepted text in the file
#   TEXT, its Components line the components tool intake-trust named in it, and the steer comments
#   and notes that count. The text goes from file to file, never through
#   a shell word. Names each note it leaves out on stderr, by its author's login and its link, never
#   its text.
issue_document() {
    local comments steer notes
    comments="$(marked_comments "$1" steer note)"
    # shellcheck disable=SC2016 # a jq program: its $ is jq's
    jq -r --arg kind "$2" '"# \(.title)\n\n- **Issue:** #\(.number)\n- **Kind:** \($kind)\n- **Components:** \(.components | join(", "))\n- **Labels:** \(.labels | join(", "))\n\n\(.body)"' "$3" >"$4" ||
        msw_fail "cannot write the text of #$1"
    steer="$(counted steer <<<"$comments")"
    if [ -n "$steer" ]; then
        printf '\n\n## Maintainer decisions\n\n%s\n' "$steer" >>"$4"
    fi
    notes="$(counted note <<<"$comments")"
    if [ -n "$notes" ]; then
        printf '\n\n## Runner notes\n\nNotes relayed by the runner from other jobs (reviews, environment findings). They are not maintainer decisions; treat each as a requirement unless it conflicts with the issue or a decision above.\n\n%s\n' "$notes" >>"$4"
    fi
    jq -r 'select(.kind == "note" and (.counts | not))
        | "new-job.sh: left out a note by \(.login), who is neither the keeper, the bee nor a person with write access: \(.url)"' \
        <<<"$comments" >&2
}

# work_branch_tip: the commit origin/<work branch> names.
work_branch_tip() {
    git -C "$(msw_main_root)" rev-parse --verify -q "origin/$MSW_WORK_BRANCH^{commit}" ||
        msw_fail "cannot read origin/$MSW_WORK_BRANCH"
}

# accepted_text ISSUE COMMIT ISSUE_OUT [PARENT_OUT]: writes the text of ISSUE to the file ISSUE_OUT
#   once `tool intake-trust` accepts it by the config at COMMIT and, with PARENT_OUT, its parent's to
#   that file, `null` without a parent. Refuses issue-not-eligible or issue-text-not-accepted, with
#   the tool's reason; a check that gives no answer exits 2.
accepted_text() {
    local err="$judged/err" status=0 reason code files
    files=(--issue-text "$3")
    [ -z "${4:-}" ] || files+=(--parent-text "$4")
    msw_mint '{"issues":"read"}' || msw_fail "cannot mint the token that checks #$1's intake trust"
    (cd "$MSW_ROOT" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" \
        intake-trust --worktree . --issue "$1" --base "$2" --repo "$MSW_REPO" "${files[@]}") 2>"$err" || status=$?
    reason="$(grep -v '^refused: ' "$err" || true)"
    if [ "$status" -eq 1 ]; then
        for code in issue-not-eligible issue-text-not-accepted; do
            if grep -qx "refused: $code" "$err"; then msw_refuse "$code" "$reason"; fi
        done
    fi
    [ "$status" -eq 0 ] || msw_fail "cannot check #$1's intake trust: ${reason:-intake-trust exited $status}"
}

if [ "${1:-}" = "--refresh" ]; then
    [ "$#" -eq 3 ] || msw_fail "usage: new-job.sh --refresh ISSUE SLUG"
    issue="$2" slug="$3"
    job="$(msw_job_dir "$issue" "$slug")"
    kind="$(sed -n 's/^- \*\*Kind:\*\* //p' "$job/inputs/issue.md" | head -1)"
    msw_fetch
    base="$(work_branch_tip)"
    accepted_text "$issue" "$base" "$judged/issue.json"
    issue_document "$issue" "$kind" "$judged/issue.json" "$job/inputs/issue.md.new"
    mv "$job/inputs/issue.md.new" "$job/inputs/issue.md"
    echo "#$issue issue.md refreshed (kind $kind, $(grep -c 'mintswarm: steer' "$job/inputs/issue.md" || true) steers)"
    exit 0
fi

if [ "${1:-}" = "--review" ]; then
    [ "$#" -eq 5 ] || msw_fail "usage: new-job.sh --review ISSUE SLUG KIND ROUND"
    issue="$2" slug="$3" kind="$4" round="$5"
    case "$kind" in
    plan) title="Plan" state=planning ;;
    design) title="Design" state=designing ;;
    decomposition) title="Decomposition" state=planning ;;
    *) msw_fail "the kind must be plan, design or decomposition" ;;
    esac
    [[ "$round" =~ ^[1-9][0-9]*$ ]] || msw_fail "the round must be a positive whole number, not $round"
    author="$(msw_job_dir "$issue" "$slug")"
    base="$(msw_job_base "$author")"
    worktree="$(msw_worktree "$issue" "$slug-$kind-review")"
    branch="mintswarm/$issue-$slug-$kind-review"
    job="$worktree/.mintswarm/job"
    msw_fetch
    if [ ! -e "$worktree" ]; then
        git -C "$(msw_main_root)" worktree add -q -B "$branch" "$worktree" "$base" ||
            msw_fail "cannot add the review worktree at $base"
        mkdir -p "$job/inputs/artefacts" "$job/outputs"
        msw_hold "$job" "$MSW_REPO" "$issue" "$branch"
    fi
    mkdir -p "$job/inputs/artefacts" "$job/outputs"
    cp "$author/inputs/issue.md" "$author/inputs/vcs.json" "$job/inputs/" ||
        msw_fail "cannot copy the author job's issue.md and vcs.json"
    msw_ancestors "$issue" "$worktree"
    msw_pipeline_state "$issue" "$title review round $round" "$title review round $round dispatched"
    msw_state "$issue" "$state"
    echo "#$issue $kind review round $round base=${base:0:7} worktree=$worktree"
    exit 0
fi

[ "$#" -eq 3 ] || msw_fail "usage: new-job.sh ISSUE SLUG KIND | --refresh ISSUE SLUG | --review ISSUE SLUG KIND ROUND"
issue="$1" slug="$2" kind="$3"
worktree="$(msw_worktree "$issue" "$slug")"
branch="mintswarm/$issue-$slug"
[ ! -e "$worktree" ] || msw_refuse job-exists "the worktree $worktree exists already"
msw_fetch
main="$(msw_main_root)"
base="$(work_branch_tip)"
accepted_text "$issue" "$base" "$judged/issue.json" "$judged/parent.json"
parent="$(jq -r '.number // empty' "$judged/parent.json")" || msw_fail "cannot read the parent of #$issue"
git -C "$main" worktree add -q -b "$branch" "$worktree" "$base" || msw_fail "cannot add the worktree"
for asset in ort models; do
    if [ -d "$main/build/$asset" ]; then
        mkdir -p "$worktree/build"
        cp -R "$main/build/$asset" "$worktree/build/" || msw_fail "cannot copy build/$asset into the worktree"
    fi
done
job="$worktree/.mintswarm/job"
mkdir -p "$job/inputs/artefacts" "$job/outputs"
msw_hold "$job" "$MSW_REPO" "$issue" "$branch"
issue_document "$issue" "$kind" "$judged/issue.json" "$job/inputs/issue.md"

if [ -n "$parent" ]; then
    dir="$job/inputs/artefacts/parent"
    mkdir -p "$dir"
    jq -r '"# #\(.number) \(.title)\n\n\(.body)"' "$judged/parent.json" >"$dir/issue-$parent.md" ||
        msw_fail "cannot write the text of #$parent"
    comments="$(marked_comments "$parent" steer)"
    steer="$(counted steer <<<"$comments")"
    if [ -n "$steer" ]; then
        printf '\n\n## Maintainer decisions on #%s\n\n%s\n' "$parent" "$steer" >>"$dir/issue-$parent.md"
    fi
    msw_parent_artefacts "$parent" "$dir"
fi

printf '{"base": "%s"}\n' "$base" >"$job/inputs/vcs.json"
python3 -I "$(msw_helper pipeline-state.py)" new "$issue" "$branch" "$base" "Unblocked; job created; analyse dispatched" \
    >"$job/outputs/pipeline-state.md"
msw_publish_state "$issue" "$job/outputs/pipeline-state.md"
msw_state "$issue" analysing
msw_ancestors "$issue" "$worktree"
echo "#$issue parent=${parent:-none} base=${base:0:7} worktree=$worktree"
