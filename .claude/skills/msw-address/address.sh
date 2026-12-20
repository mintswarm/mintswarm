#!/usr/bin/env bash
# address.sh ISSUE SLUG ROUND TITLE ADDRESS [--force-with-lease=SHA] [--workflows-write] : one
#   address round with tool address --worktree . N (Session procedure, "Address round (address)"):
#   commit of the round's staged work, push, the review threads of the findings it fixed resolved,
#   the round's `address` artefact (rendered name, verified), review inputs and `in review`,
#   with one bee token; then the dependency inputs. After a rebase round, pass
#   --force-with-lease=<sha the branch has on GitHub>. A rerun resumes at the failed step.
#   tool address's output is printed as it runs, and the binding line its `address-artefact` step
#   prints is appended to the job's .mintswarm/job/address-bindings, also when a later step fails,
#   so the keeper's land operation reads the round's artefact by number.
#   Keeper checks, each reported and never stopping the round when its post fails: after the push,
#   mintswarm/gates on the pushed head as ship.sh sets it (msw_post_gates); and, for a round that
#   answers a kept bee review round (msw_address_due: .mintswarm/job/address-due holds ROUND and
#   the newest kept round is review-ROUND with its review.md), mintswarm/address at success on the
#   commit that round reviewed, titled with the new commit, the address frontmatter as its text and
#   the round's address artefact as its details URL. Any other round prints `no address check:
#   <reason>`. address-due is removed once tool address succeeds.
#   While a return of the landing is open (msw_answer_return), a document that answers every returned
#   entry, an unsafe safety verdict or a `not_followed` steer verdict, by its S id is kept as that return's answer, and inputs/return-landing.md goes; after any
#   other round the script says that the return is still open.
# Refuses no-job-dir.
set -euo pipefail
# shellcheck source=../msw-new-job/common.sh
source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"

[ "$#" -ge 5 ] || msw_fail "usage: address.sh ISSUE SLUG ROUND TITLE ADDRESS [--force-with-lease=SHA] [--workflows-write]"
issue="$1" slug="$2" round="$3" title="$4" address="$(msw_abs "$5")"
shift 5
extra=()
perms='"contents":"write","pull_requests":"write","issues":"write"'
while [ "$#" -gt 0 ]; do
    case "$1" in
    --force-with-lease=?*) extra+=("$1") ;;
    --workflows-write)
        extra+=(--workflows-write)
        perms="$perms,\"workflows\":\"write\""
        ;;
    *) msw_fail "unknown option $1" ;;
    esac
    shift
done
job="$(msw_job_dir "$issue" "$slug")"
worktree="$(msw_worktree "$issue" "$slug")"
msw_fetch
due=0
if reviewed="$(msw_address_due "$issue" "$slug" "$round")"; then
    due=1
else
    echo "no address check: $reviewed"
fi
out="$(mktemp)"
tmp="$(mktemp -d)"
trap 'rm -f "$out"; rm -rf "$tmp"' EXIT
code=0
msw_mint "{$perms}" && (cd "$worktree" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$(msw_work_branch)" address --worktree . "$round" --repo "$MSW_REPO" \
    --issue "$issue" --branch "mintswarm/$issue-$slug" --work-branch "$MSW_WORK_BRANCH" --title "$title" \
    --address "$address" ${extra[@]+"${extra[@]}"}) | tee "$out" || code=$?
bound="$(sed -n 's/^step address-artefact: //p' "$out" | awk 'NF == 4')"
[ -z "$bound" ] || printf '%s\n' "$bound" >>"$job/address-bindings"
[ "$code" -eq 0 ] || msw_fail "tool address exited $code; rerun the skill to resume at the failed step"
rm -f "$job/address-due"
msw_answer_return "$issue" "$slug" "$job/outputs/address.md"
msw_post_gates "$issue" "$slug"
if [ "$due" = 1 ]; then
    name="mintswarm-$issue-$slug"
    commit="$(git -C "$worktree" rev-parse HEAD)" || msw_fail "cannot read the job worktree's HEAD"
    url="$(msw_binding_url "$(grep '^address ' "$job/address-bindings" 2>/dev/null | tail -1)")" || url=""
    text=""
    if (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" frontmatter show "$address") >"$tmp/address.json"; then
        text="$tmp/address.json"
    fi
    msw_check_session "$tmp/session.json" "job=$name" "round:=$round" "cap=$(msw_review_cap)" state=success \
        "commit=$commit" "reviewed=$reviewed"
    pr="$(msw_pr "$issue" "$slug")" || pr=""
    if [ -n "$pr" ]; then
        msw_check_run "$pr" mintswarm/address success "$reviewed" "$name/address-$round" "$url" "" "$text" \
            address-title.md "" "session=$tmp/session.json"
    else
        printf 'check not posted: mintswarm/address success on %s (no PR)\n' "$reviewed" >&2
    fi
fi
bash "$(msw_helper deps.sh)" "$issue" "$slug"
