#!/usr/bin/env bash
# package-post.sh ISSUE SLUG design DATA_FILE : posts the approval package of the job's laid-out
#   design; package-post.sh ISSUE SLUG decomposition NOTE_FILE : that of a decomposition which goes to
#   the maintainer (Session procedure, step 19 and step 11, item 4); package-post.sh record ISSUE
#   design|decomposition PACKAGE_URL : records the request of a package already posted, and only that.
#   It publishes the artefacts from their result records through the publish helper (the design and the
#   analysis; or the decomposition, its assessment and the analysis, with the verdict band), renders the
#   template packages/<kind>.md of this checkout over the data package.py gathers (msw_render_package),
#   has `package.py check` read the result, posts it as the bee and prints its URL. It then writes the
#   Pipeline state Status line `Awaiting design approval` or `Awaiting decomposition approval`
#   (msw_pipeline_state) and msw-state `awaiting approval`, and runs package-request.sh, which records
#   the request and imports the journal.
#   DATA_FILE is the JSON file with the session's texts, whose keys the skill describes. NOTE_FILE is
#   an optional remark in Markdown, shown folded; an empty argument or file means none.
#   After the result-record checks, and before the fetch or any publish, `package.py review` checks
#   outputs/review-line.json, the review file the session writes when the review rounds end: a missing
#   file, a malformed one or one of another revision of the artefact fails, naming the file, with
#   nothing published or posted. The package shows it as its review line.
#   A file that does not exist fails before anything is published; a text that could break a fold, a
#   failed render and a failed check exit 2, naming the file or the template, with nothing posted. The
#   script assigns nobody.
#   The record form posts and publishes nothing and writes no msw-state: once it has read that the
#   comment at PACKAGE_URL is on ISSUE, it runs package-request.sh, and once that has recorded the
#   request it writes the same Status line only while `msw-state.py get` reads `awaiting approval`,
#   which holds only before a decision, and otherwise prints that it leaves the Status line alone.
# Refuses no-job-dir; for a decomposition, before the fetch and before anything is published,
#   unsafe-verdict while its return is open and digest-mismatch unless judged-decomposition.sh bound
#   the saved assessment to it; and after the post package-request.sh's not-a-package and
#   fact-not-recorded: the package stands, and the record form is run with the printed URL. The record
#   form refuses not-a-package also for a comment that is not on ISSUE.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
# shellcheck source=../msw-package-request/package-record.sh
source "$(msw_helper package-record.sh)"

# awaiting_line KIND: the Pipeline state Status line of a KIND package waiting for its decision.
awaiting_line() {
    case "$1" in
    design) echo "Awaiting design approval" ;;
    *) echo "Awaiting decomposition approval" ;;
    esac
}

[ "$#" -eq 4 ] || msw_fail "usage: package-post.sh ISSUE SLUG design DATA_FILE | ISSUE SLUG decomposition NOTE_FILE | record ISSUE design|decomposition PACKAGE_URL"
if [ "$1" = record ]; then
    issue="$2" kind="$3" url="$4" comment="${4##*issuecomment-}"
    case "$issue" in '' | *[!0-9]*) msw_fail "not an issue number: $issue" ;; esac
    case "$comment" in '' | *[!0-9]*) msw_fail "not a comment URL: $url" ;; esac
    cd "$MSW_ROOT"
    found="$(msw_gh api "repos/{owner}/{repo}/issues/comments/$comment" | jq -r .html_url)" || msw_fail "cannot read $url"
    [[ "$found" = "$url" && "$url" = */issues/"$issue"#issuecomment-"$comment" ]] ||
        msw_refuse not-a-package "$url is not a comment on #$issue"
    bash "$(msw_helper package-request.sh)" "$issue" "$kind" "$url"
    value="$(msw_state_value "$issue")"
    if [ "$value" = "awaiting approval" ]; then
        msw_pipeline_state "$issue" "$(awaiting_line "$kind")" "$kind approval package $url recorded"
    else
        echo "msw-state of #$issue is '$value', not 'awaiting approval': the Status line is left alone"
    fi
    exit 0
fi
issue="$1" slug="$2" kind="$3" file=""
case "$issue" in '' | *[!0-9]*) msw_fail "not an issue number: $issue" ;; esac
case "$kind" in
design) [ -n "$4" ] || msw_fail "the design package needs a data file" ;;
decomposition) ;;
*) msw_fail "the kind must be design or decomposition" ;;
esac
if [ -n "$4" ]; then
    file="$(msw_abs "$4")"
    [ -f "$file" ] || msw_fail "no file $file"
fi
job="$(msw_job_dir "$issue" "$slug")"
for record in "$kind" analysis; do
    [ -f "$job/inputs/artefacts/$record.result.json" ] || msw_fail "no inputs/artefacts/$record.result.json in the job"
done
review="$(python3 -I "$(msw_helper package.py)" review "$job" "$kind" 2>&1)" ||
    msw_fail "the $kind package is not posted: ${review#package.py: }"
if [ "$kind" = decomposition ]; then
    msw_refuse_open_return "$issue" "$slug" decomposition
    decomposition_bound "$job"
fi

cd "$MSW_ROOT"
msw_fetch
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
if [ "$kind" = design ]; then
    design="$(msw_publish "$issue" "$job/inputs/artefacts/design.result.json")" ||
        msw_fail "the design artefact was not published"
    design_url="$(msw_binding_url "$design")" || msw_fail "the publish helper printed no binding: $design"
    analysis="$(msw_publish "$issue" "$job/inputs/artefacts/analysis.result.json")" ||
        msw_fail "the analysis artefact was not published"
    analysis_url="$(msw_binding_url "$analysis")" || msw_fail "the publish helper printed no binding: $analysis"
    commands="$(msw_commands design)" || msw_fail "mintswarm-server approvals commands design failed"
    jq -n --arg design "$design_url" --arg analysis "$analysis_url" --arg commands "$commands" \
        '{urls: {$design, $analysis}, $commands}' >"$tmp/values.json" || msw_fail "cannot write the package's values"
    python3 -I "$(msw_helper package.py)" design "$job" "$(msw_job_base "$job")" "$tmp/values.json" "$file" >"$tmp/data.json" ||
        msw_fail "the design package is not posted: its data could not be gathered"
    package_write design "$tmp/data.json" "$tmp/package.md" "$design" "$analysis"
else
    decomposition_publish "$issue" "$job"
    decomposition_package "$job" false "$file" "$tmp/package.md"
fi
url="$(msw_comment "$issue" "$tmp/package.md")"
echo "package $url"
msw_pipeline_state "$issue" "$(awaiting_line "$kind")" "$kind approval package posted: $url"
msw_state "$issue" "awaiting approval"
bash "$(msw_helper package-request.sh)" "$issue" "$kind" "$url"
