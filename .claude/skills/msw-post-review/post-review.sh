#!/usr/bin/env bash
# post-review.sh ISSUE SLUG ROUND [--no-address] : publishes the saved review round as the issue's
#   review artefact, from its result record through the publish helper, posts it on the PR as a bee
#   review once (skipped when a review already names the round), posts its PATH:LINE findings
#   inline, and keeps the round. Pass --no-address for the last round before landing. Before
#   publishing, lays the review and its result record out under inputs/artefacts with tool
#   job-inputs, for the next address round. The review artefact's binding line is appended to the
#   job's .mintswarm/job/review-bindings, so the keeper's land operation reads the round by number.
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
(cd "$(msw_worktree "$issue" "$slug")" && msw_tool --head "origin/$(msw_work_branch)" job-inputs --worktree . "$job/outputs/review.result.json") ||
    msw_fail "tool job-inputs could not lay out $review and its record in inputs/artefacts"
binding="$(msw_publish "$issue" "$job/outputs/review.result.json")" ||
    msw_fail "the review artefact was not published"
url="$(msw_binding_url "$binding")" || msw_fail "the publish helper printed no binding: $binding"
printf '%s\n' "$binding" >>"$job/review-bindings"
echo "artefact $binding"
posted="$(msw_gh api --paginate "repos/{owner}/{repo}/pulls/$pr/reviews?per_page=100" \
    --jq ".[] | select(.body | contains(\"Review round $round\")) | .id" | wc -l | tr -d ' ')"
if [ "$posted" -gt 0 ]; then
    echo "PR #$pr already has review round $round; not posted again"
else
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    python3 -I "$MSW_SKILLS/msw-post-review/fmt-review.py" payload "$review" "$issue" "$round" "$url" "$tmp/review.json"
    python3 -I "$MSW_SKILLS/msw-post-review/fmt-review.py" post "$tmp/review.json" "$pr"
fi
bash "$(msw_helper keep.sh)" "$issue" "$slug" ${keep[@]+"${keep[@]}"}
