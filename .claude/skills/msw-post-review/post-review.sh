#!/usr/bin/env bash
# post-review.sh ISSUE SLUG ROUND [--no-address] : publishes the saved review round as the issue's
#   review artefact, from its result record through the publish helper, posts it on the PR as a bee
#   review once, posts its PATH:LINE findings inline, and keeps the round. Pass --no-address for the
#   last round before landing.
#   First it gathers the round's data from the saved review (fmt-review.py review) and renders the
#   round, with a placeholder for the artefact's URL, its inline findings and the check's annotations
#   from the templates review.md, finding.md and annotation.md under
#   .mintswarm/pipelines/templates/pull-request/ of this checkout. A review that gives no data, such
#   as one whose findings are null or absent, and a failed render exit 2 with nothing published or
#   posted, the latter naming the template.
#   Before publishing, it lays the review and its result record out under inputs/artefacts with tool
#   job-inputs, for the next address round. The review artefact's binding line is appended to the
#   job's .mintswarm/job/review-bindings, so the keeper's land operation reads the round by number.
#   Then it renders the round with the artefact's URL and posts it, unless a review of the bee's on the PR
#   opens with the marker `<!-- mintswarm: review round ROUND -->`, which code writes above the rendered text.
#   A rerun renders and publishes again: the same document keeps its artefact, an identical binding
#   line is added, and a round already posted is not posted again, nor are its findings.
#   Before keeping the round it sets the keeper check mintswarm/review on the job worktree's HEAD,
#   the reviewed commit keep.sh keeps: success when the frontmatter's findings are empty, failure
#   otherwise, with each PATH:LINE finding as an annotation (fmt-review.py annotations), the review
#   frontmatter as the text and the review artefact as the details URL; a failed post is reported
#   and the script goes on. After keeping it, it writes ROUND to .mintswarm/job/address-due, the
#   round the next address round answers (msw-check, msw-address), or with --no-address removes that
#   file.
# Refuses round-mismatch unless outputs/review.md is that round; no-result-record without
#   outputs/review.result.json; no-job-dir; pr-not-found.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 3 ] || [ "$#" -eq 4 ] || msw_fail "usage: post-review.sh ISSUE SLUG ROUND [--no-address]"
issue="$1" slug="$2" round="$3"
keep=()
if [ "$#" -eq 4 ]; then
    [ "$4" = "--no-address" ] || msw_fail "unknown option $4"
    keep=(--no-address)
fi
job="$(msw_job_dir "$issue" "$slug")"
review="$job/outputs/review.md"
# The title is the first line after the frontmatter block (line 1 `---` up to the next line that
# is exactly `---`); fmt-review.py refuses a review whose frontmatter does not read.
first="$(awk 'NR == 1 && $0 == "---" { fm = 1; next } fm == 1 { if ($0 == "---") fm = 2; next } { print; exit }' "$review" 2>/dev/null || true)"
case "$first" in
"# Review round $round:"*) ;;
*) msw_refuse round-mismatch "$review is not review round $round (${first:0:60})" ;;
esac
[ -f "$job/outputs/review.result.json" ] ||
    msw_refuse no-result-record "$job/outputs/review.result.json is missing; save the review with tool save-output"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
msw_fetch
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# render WHAT TEMPLATE OUT ARGS...: the pull-request template TEMPLATE rendered over the round's data
# into OUT; a failure exits 2 and says that WHAT is not posted.
render() {
    local what="$1" template="pull-request/$2" out="$3"
    shift 3
    msw_template_render "$template" --with "review=$tmp/data.json" "$@" >"$out" ||
        msw_fail "$what is not posted: the render of pipelines/templates/$template stopped; the template render: line above names the file to mend"
}

# render_round URL: the round, linking the review artefact at URL, into $tmp/round.md.
render_round() {
    jq -n --arg review "$1" '{$review}' >"$tmp/links.json" || msw_fail "cannot write the round's links"
    render "review round $round" review.md "$tmp/round.md" --with "links=$tmp/links.json"
}

bee="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities | sed -n 1p)"
[ -n "$bee" ] || msw_fail "preconditions.py identities printed no bee login"
formatter="$(msw_helper fmt-review.py)"
python3 -I "$formatter" review "$review" "$issue" "$round" >"$tmp/data.json" ||
    msw_fail "review round $round is not posted: its data could not be gathered"
render "review round $round" finding.md "$tmp/findings.json" --each review.located
render "review round $round" annotation.md "$tmp/annotation-texts.json" --each review.located
python3 -I "$formatter" annotations "$tmp/data.json" "$tmp/annotation-texts.json" "$tmp/annotations.json" ||
    msw_fail "review round $round is not posted: its annotations could not be made"
render_round https://example.invalid/review
(cd "$(msw_worktree "$issue" "$slug")" && msw_tool --head "origin/$(msw_work_branch)" job-inputs --worktree . "$job/outputs/review.result.json") ||
    msw_fail "tool job-inputs could not lay out $review and its record in inputs/artefacts"
binding="$(msw_publish "$issue" "$job/outputs/review.result.json")" ||
    msw_fail "the review artefact was not published"
url="$(msw_binding_url "$binding")" || msw_fail "the publish helper printed no binding: $binding"
printf '%s\n' "$binding" >>"$job/review-bindings"
echo "artefact $binding"
render_round "$url"
marker="<!-- mintswarm: review round $round -->"
posted="$(msw_gh api --paginate "repos/{owner}/{repo}/pulls/$pr/reviews?per_page=100" \
    --jq ".[] | select((.user.login // \"\" | ascii_downcase) == (\"$bee\" | ascii_downcase)) | select((.body // \"\") | startswith(\"$marker\")) | .id" | wc -l | tr -d ' ')"
if [ "$posted" -gt 0 ]; then
    echo "PR #$pr already has review round $round; not posted again"
else
    python3 -I "$formatter" join "$tmp/data.json" "$tmp/round.md" "$tmp/findings.json" "$tmp/review.json"
    python3 -I "$formatter" post "$tmp/review.json" "$pr"
fi
name="mintswarm-$issue-$slug"
sha="$(git -C "$(msw_worktree "$issue" "$slug")" rev-parse HEAD)" || msw_fail "cannot read the job worktree's HEAD"
mkdir "$tmp/check"
if (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" frontmatter show "$review") >"$tmp/check/review.json"; then
    state=failure
    [ "$(jq '.findings | length' "$tmp/check/review.json")" != 0 ] || state=success
    annotations=""
    [ "$(jq length "$tmp/annotations.json")" = 0 ] || annotations="$tmp/annotations.json"
    msw_check_session "$tmp/check/session.json" "job=$name" "round:=$round" "cap=$(msw_review_cap)" "state=$state"
    msw_check_run "$pr" mintswarm/review "$state" "$sha" "$name/review-$round" "$url" "$annotations" \
        "$tmp/check/review.json" review-title.md review-summary.md "session=$tmp/check/session.json" \
        "review=$tmp/check/review.json"
else
    printf 'check not posted: mintswarm/review on %s (the review frontmatter does not read)\n' "$sha" >&2
fi
bash "$(msw_helper keep.sh)" "$issue" "$slug" ${keep[@]+"${keep[@]}"}
if [ "${#keep[@]}" -eq 0 ]; then
    printf '%s\n' "$round" >"$job/address-due"
else
    rm -f "$job/address-due"
fi
