#!/usr/bin/env bash
# pr-ready.sh ISSUE SLUG DATA_FILE : posts the PR approval package, marks the PR ready, requests
#   review from the code owners with `mintswarm-server request-review` and assigns them (Session
#   procedure, steps 3 and 4), then writes the Pipeline state and `awaiting merge`. When the
#   request exits 3, the others were requested but an approval group's own code owners could not
#   be asked: it goes on, writes `review requested in part` in the Pipeline state, and refuses
#   review-partial after its last tracker write and fact; the tracker writes stand, and the skill
#   is not run again for it. Any other failure of the request stops it there. Last, it records the package's decision_requested
#   (landing_approval) with msw_fact and, right after it, imports the fact journal into the plane's
#   facts table with `mintswarm-server facts import` (msw_facts_import), so the plane's merge finds
#   the request, its run and the landing judge's confidence; a missing plane settings file or a
#   failed import prints `fact not recorded: facts import ...`. It exits 1 (fact-not-recorded) after
#   its last write when the request was not recorded or the journal not imported.
#   After the assignment it sets the keeper check mintswarm/landing on the landing head with
#   msw_landing_verdict: success when the judged landing's dry run (tool land --judged N --dry-run
#   on the record landing-post.sh keeps) passes, the auto-approval band, and action_required
#   otherwise, when the PR goes to the maintainer; with the landing artefact of
#   outputs/landing-artefact.binding as the details URL and landing.json as the text. This is the
#   first landing pass's verdict, as the PR was a draft when landing-post.sh ran. It posts nothing
#   after a floor hit other than `steers` (landing-post.sh posted failure) or without outputs/landing-record.binding,
#   printing why. A failed post is reported and the script goes on.
#   The package is the template packages/pr.md under .mintswarm/pipelines/templates/ of this
#   checkout, rendered over the data `package.py pr` gathers: DATA_FILE, the session's JSON file
#   (what the change does, the decision asked for, external steps and links), outputs/landing.json
#   when the job has one, and the plan and landing modes of the config at the job base. A DATA_FILE
#   that is refused and a failed render exit 2, naming the file or the template, before the script
#   settles a review thread or posts, marks or assigns anything.
#   Before it posts the package, and only when the job has a landing-head, it checks that the newest
#   landing document is of the current head and passed msw_landing_verdicts or took its route to a
#   person: the job worktree's HEAD is landing-head, outputs/landing.md is there, and
#   outputs/landing.json was made from it at that head.
#   Once the package is rendered, and directly before it is posted, the script resolves the PR's
#   settled review threads as the keeper with `mintswarm-server tool settle-threads`, given the job's address and review artefact
#   numbers: a fixed finding's thread, and a dispute a later passing review round accepted. Any
#   other open thread refuses open-threads, and a failure exits 2, both with nothing posted; the
#   settled threads stay resolved.
# Refuses unsafe-verdict while a return of the landing is open, for an unsafe safety verdict or a
#   steer verdict of `not_followed`, before every other step;
#   digest-mismatch when the worktree's HEAD is not landing-head (run msw-landing-pre, the landing
#   stage and msw-landing-post) or landing.json was made from another document or at another head
#   (run msw-landing-post); unreadable-input without landing.json (run msw-landing-post);
#   unsafe-verdict and missing-verdict as landing-post.sh does;
#   open-threads when a review thread that is not settled is open;
#   pr-not-found when the job has no PR; no-job-dir; review-partial as above, which wins over
#   fact-not-recorded when both apply.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -eq 3 ] || msw_fail "usage: pr-ready.sh ISSUE SLUG DATA_FILE"
issue="$1" slug="$2" data="$(msw_abs "$3")"
job="$(msw_job_dir "$issue" "$slug")"
msw_refuse_open_return "$issue" "$slug" landing
[ -f "$data" ] || msw_fail "no data file $data"
pr="$(msw_pr "$issue" "$slug")"
[ -n "$pr" ] || msw_refuse pr-not-found "no PR has the head branch mintswarm/$issue-$slug"
base="$(msw_job_base "$job")"
branch="mintswarm/$issue-$slug"
requested="review requested"
msw_fetch
if [ -f "$job/landing-head" ]; then
    head="$(git -C "$(msw_worktree "$issue" "$slug")" rev-parse HEAD)" || msw_fail "cannot read the job worktree's HEAD"
    [ "$head" = "$(cat "$job/landing-head")" ] ||
        msw_refuse digest-mismatch "the job is at ${head:0:7}, which no landing judged: run msw-landing-pre, the landing stage and msw-landing-post"
    [ -f "$job/outputs/landing.md" ] || msw_fail "no outputs/landing.md; run the landing stage first"
    msw_landing_verdicts "$issue" "$slug"
fi
template="pipelines/templates/packages/pr.md"
config="$(git -C "$(msw_worktree "$issue" "$slug")" show "$base:.mintswarm/config.yaml")" || msw_fail "no config at the job base"
plan_mode="$(yq '.pipeline.plan.approval.mode // ""' <<<"$config")"
landing_mode="$(yq '.pipeline.landing.mode // ""' <<<"$config")"
[ -n "$plan_mode" ] && [ -n "$landing_mode" ] || msw_fail "the config at the job base names no plan or landing mode"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
jq -n --arg plan_mode "$plan_mode" --arg landing_mode "$landing_mode" '{$plan_mode, $landing_mode}' >"$tmp/values.json" ||
    msw_fail "cannot write the package's values"
python3 -I "$(msw_helper package.py)" pr "$job" "$tmp/values.json" "$data" >"$tmp/data.json" ||
    msw_fail "the PR package is not posted: its data could not be gathered"
msw_template_render packages/pr.md --with "package=$tmp/data.json" >"$tmp/package.md" ||
    msw_fail "the PR package is not posted: $template did not render"
cd "$MSW_ROOT"
msw_land_artefacts "$job"
status=0
msw_server tool settle-threads "$pr" --repo "$MSW_REPO" --issue "$issue" --project-setup "$MSW_DOGFOOD/project-setup.yaml" \
    ${msw_artefacts[@]+"${msw_artefacts[@]}"} || status=$?
case "$status" in
0) ;;
3) msw_refuse open-threads "PR #$pr has an open review thread that is not settled; see the open: lines above" ;;
*) msw_fail "mintswarm-server tool settle-threads exited $status" ;;
esac
read -r package_url package_at < <(msw_comment_at "$pr" "$tmp/package.md")
echo "package $package_url"
msw_gh pr ready "$pr"
status=0
msw_server request-review --repo "$MSW_REPO" --project-setup "$MSW_DOGFOOD/project-setup.yaml" "$pr" --base "$base" || status=$?
case "$status" in
0) ;;
3) requested="review requested in part" ;;
*) msw_fail "mintswarm-server request-review exited $status" ;;
esac
msw_as_keeper python3 -I "$MSW_GITHUB/assign-approvers.py" assign "$pr" pr --base "$base" --branch "$branch"
msw_landing_verdict "$pr" "$issue" "$slug"
msw_pipeline_state "$issue" "Awaiting approval, PR #$pr" "Reviews done; approval package posted; PR ready; $requested; assigned"
msw_state "$issue" "awaiting merge"
msw_fact request --issue "$issue" --kind landing_approval --stage landing --stage review --stage address \
    --url "$package_url" --time "$package_at"
msw_facts_import
[ "$requested" = "review requested" ] ||
    msw_refuse review-partial "an approval group of PR #$pr has no code owner who could be asked; see the notes above"
msw_facts_done
