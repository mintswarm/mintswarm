# shellcheck shell=bash
# common.sh: sourced by every session skill script, as
#
#   # shellcheck source=../msw-new-job/common.sh
#   source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"
#
# under `set -euo pipefail`. The msw-new-job skill owns it.
#
# At source time it sets only MSW_SKILLS, the absolute .claude/skills/ directory above its own,
# and MSW_ROOT, the top of the checkout or worktree that directory sits in, so it needs nothing
# but git. Everything else (the repository, the work branch, logins and tokens) is resolved on
# first use. Every helper is reached through msw_helper and every dogfood script through
# "$MSW_ROOT/.mintswarm/dogfood/...", so a script and everything it runs come from one checkout,
# whatever the shell's directory.
#
# Refusals print a fixed `refused: <code>` line, then a human message, to stderr and exit 1;
# callers and tests match only the code. Any other failure exits 2 with one `<script>: ` line.

MSW_SKILLS="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MSW_ROOT="$(git -C "$MSW_SKILLS" rev-parse --show-toplevel)"
MSW_DOGFOOD="$MSW_ROOT/.mintswarm/dogfood"
MSW_GITHUB="$MSW_DOGFOOD/github"
export PYTHONDONTWRITEBYTECODE=1

# The helper-to-owner table: each helper lives in exactly one skill directory, its owner's. The
# skill selftest reads this table.
MSW_HELPERS="common.sh msw-new-job
pipeline-state.py msw-new-job
deps.sh msw-ship
fmt-review.py msw-post-review
message.py msw-message
keep.sh msw-post-review
plan-record.sh msw-plan-package
package-record.sh msw-package-request
package-request.sh msw-package-request
package.py msw-plan-package
finish.sh msw-land
preconditions.py msw-judged-land"

# msw_refuse CODE MESSAGE: the refusal line, the message (and MSW_REFUSE_HINT when set), exit 1.
msw_refuse() {
    printf 'refused: %s\n%s\n' "$1" "$2" >&2
    if [ -n "${MSW_REFUSE_HINT:-}" ]; then
        printf '%s\n' "$MSW_REFUSE_HINT" >&2
    fi
    exit 1
}

# msw_fail MESSAGE: a failure that is not a refusal, exit 2.
msw_fail() {
    printf '%s: %s\n' "$(basename "$0")" "$1" >&2
    exit 2
}

# msw_check COMMAND...: runs a check (preconditions.py, or any command printing `refused: <code>`
# on refusal), passing its stdout through; on failure, passes its refusal code through msw_refuse,
# or refuses unreadable-input when it printed none.
msw_check() {
    local err status=0 reason message
    err="$(mktemp)"
    "$@" 2>"$err" || status=$?
    if [ "$status" -ne 0 ]; then
        reason="$(sed -n 's/^refused: //p' "$err" | head -1)"
        message="$(grep -v '^refused: ' "$err" || true)"
        rm -f "$err"
        msw_refuse "${reason:-unreadable-input}" "${message:-$1 exited $status}"
    fi
    cat "$err" >&2
    rm -f "$err"
}

# msw_helper NAME: the absolute path of a helper under its owner skill.
msw_helper() {
    local name owner
    while read -r name owner; do
        if [ "$name" = "$1" ]; then
            printf '%s\n' "$MSW_SKILLS/$owner/$name"
            return 0
        fi
    done <<<"$MSW_HELPERS"
    msw_refuse unknown-helper "no helper named $1 in MSW_HELPERS"
}

# msw_refuse_factory_branch: refuses before any write when this checkout is on a factory branch
# (mintswarm/* or mintswarm-glossary/*), or its branch cannot be read (a detached HEAD). This
# catches an accidental run of a job's copy; an edited copy can drop the call.
msw_refuse_factory_branch() {
    local branch
    branch="$(git -C "$MSW_ROOT" symbolic-ref --short -q HEAD)" ||
        msw_refuse factory-branch "cannot read the branch of $MSW_ROOT; run the skill from a checkout on a branch"
    case "$branch" in
    mintswarm/* | mintswarm-glossary/*)
        msw_refuse factory-branch "$MSW_ROOT is on the factory branch $branch; run the skill from the session's own checkout"
        ;;
    esac
}

# msw_setup: resolves the work branch and the repository once, into MSW_WORK_BRANCH and MSW_REPO
# (exported, so bot-gh.sh and every subshell see them).
msw_setup() {
    if [ -z "${MSW_WORK_BRANCH:-}" ]; then
        MSW_WORK_BRANCH="$(python3 -I "$MSW_DOGFOOD/project-setup.py" work-branch)" ||
            msw_fail "cannot read the work branch from project-setup.yaml"
        export MSW_WORK_BRANCH
    fi
    if [ -z "${MSW_SETUP_REPO:-}" ]; then
        MSW_SETUP_REPO="$(python3 -I "$MSW_DOGFOOD/project-setup.py" repository)" ||
            msw_fail "cannot read the repository from project-setup.yaml"
        MSW_REPO="$MSW_SETUP_REPO"
        export MSW_SETUP_REPO MSW_REPO
    fi
}

msw_work_branch() {
    msw_setup
    printf '%s\n' "$MSW_WORK_BRANCH"
}

msw_repo() {
    msw_setup
    printf '%s\n' "$MSW_REPO"
}

# msw_fetch: fetches the work branch into origin/<work branch> of this checkout's repository.
msw_fetch() {
    msw_setup
    git -C "$MSW_ROOT" fetch -q origin "$MSW_WORK_BRANCH:refs/remotes/origin/$MSW_WORK_BRANCH" ||
        msw_fail "cannot fetch origin/$MSW_WORK_BRANCH"
}

# msw_main_root: the main checkout of this repository, found through the common git directory.
msw_main_root() {
    local common
    common="$(git -C "$MSW_ROOT" rev-parse --path-format=absolute --git-common-dir)" ||
        msw_fail "cannot find the common git directory of $MSW_ROOT"
    dirname "$common"
}

# msw_worktree ISSUE SLUG: the job's worktree under the main checkout's .mintswarm/worktrees/.
msw_worktree() {
    printf '%s/.mintswarm/worktrees/mintswarm-%s-%s\n' "$(msw_main_root)" "$1" "$2"
}

# msw_job_dir ISSUE SLUG: the job directory; refuses no-job-dir when it is missing.
msw_job_dir() {
    local job
    job="$(msw_worktree "$1" "$2")/.mintswarm/job"
    [ -d "$job" ] || msw_refuse no-job-dir "no job directory $job for #$1"
    printf '%s\n' "$job"
}

# msw_job_base JOB: the job's base commit, from inputs/vcs.json.
msw_job_base() {
    python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["base"])' "$1/inputs/vcs.json" ||
        msw_fail "cannot read the base from $1/inputs/vcs.json"
}

# msw_hold JOB REPO ISSUE BRANCH: the job's holder record JOB/holder.json, naming the session that
#   holds the job (CLAUDE_CODE_HOST_SESSION_ID when set, else CLAUDE_CODE_SESSION_ID) for the
#   session plugin's watch set. With neither set it writes nothing and prints a line saying so.
msw_hold() {
    local session="${CLAUDE_CODE_HOST_SESSION_ID:-${CLAUDE_CODE_SESSION_ID:-}}"
    if [ -z "$session" ]; then
        echo "#$3: no session id is set, so no holder record is written"
        return 0
    fi
    python3 -I -c 'import json, sys
session, repository, issue, branch, path = sys.argv[1:]
with open(path, "w", encoding="utf-8") as f:
    json.dump({"session": session, "repository": repository, "issue": int(issue), "branch": branch}, f)
    f.write("\n")' "$session" "$2" "$3" "$4" "$1/holder.json" ||
        msw_fail "cannot write the holder record $1/holder.json"
}

# msw_components JOB: the issue's components from inputs/issue.md, comma-separated, no spaces.
msw_components() {
    sed -n 's/^- \*\*Components\{0,1\}:\*\* //p' "$1/inputs/issue.md" | head -1 | tr -d ' '
}

# msw_rounds_dir ISSUE SLUG: the runner-state directory the job's rounds are kept in.
msw_rounds_dir() {
    printf '%s/mintswarm/jobs/mintswarm-%s-%s/rounds\n' "${XDG_STATE_HOME:-$HOME/.local/state}" "$1" "$2"
}

# msw_returns_dir ISSUE SLUG: the runner-state directory the job's returns by a judge are
# kept in, beside its rounds.
msw_returns_dir() {
    printf '%s/returns\n' "$(dirname "$(msw_rounds_dir "$1" "$2")")"
}

# msw_gh ARGS...: gh as the bee; msw_keeper ARGS...: gh as the keeper.
msw_gh() {
    msw_setup
    "$MSW_GITHUB/bot-gh.sh" "$@"
}

msw_keeper() {
    msw_setup
    "$MSW_GITHUB/keeper-gh.sh" "$@"
}

# msw_pr ISSUE SLUG: the number of the job's PR, open or merged, found from its head branch.
msw_pr() {
    msw_gh pr list --head "mintswarm/$1-$2" --state all --json number --jq '.[0].number // empty'
}

# msw_changed_paths BASE HEAD_SHA: the changed paths, each as it is and ended by a NUL, renames listed
# as a deletion and an addition.
msw_changed_paths() {
    git -C "$MSW_ROOT" diff --no-renames --name-only -z "$1" "$2"
}

# msw_mint_as ROLE PERMS_JSON: a token of ROLE (bee or keeper) into msw_token, never echoed.
msw_mint_as() {
    msw_setup
    msw_token="$(cd "$MSW_ROOT" && bash "$MSW_DOGFOOD/runner-at-base.sh" --server --head "origin/$MSW_WORK_BRANCH" \
        token --role "$1" --repo "$MSW_REPO" --project-setup "$MSW_ROOT/.mintswarm/dogfood/project-setup.yaml" \
        --permissions "$2")"
}

# msw_mint PERMS_JSON: a bee token into msw_token, never echoed. Use as
# `msw_mint '{...}' && MSW_TOKEN="$msw_token" <command>`.
msw_mint() {
    msw_mint_as bee "$1"
}

# msw_as_keeper COMMAND ARGS...: runs COMMAND in a subshell as the keeper: MSW_TOKEN unset and
# MSW_APP_CONFIG set to the keeper's config ($MSW_KEEPER_CONFIG, or keeper-app.json; github
# common.sh, msw_app_profile keeper), so bot-gh.sh mints as the keeper. It fails, without running
# COMMAND, when that config is missing, has no usable slug, is the bee's config file or names the
# bee's slug, the refusals keeper-gh.sh makes.
msw_as_keeper() {
    local configs keeper bee keeper_slug bee_slug
    msw_setup
    # shellcheck disable=SC2016 # expanded by the inner bash
    configs="$(bash -c 'set -euo pipefail
. "$1/$2"
msw_app_profile keeper
printf "%s\n%s\n" "$MSW_PROFILE_CONFIG" "$MSW_APP_CONFIG"
msw_config_slug "$MSW_PROFILE_CONFIG" || echo
msw_config_slug "$MSW_APP_CONFIG" || echo' msw_as_keeper "$MSW_GITHUB" common.sh)" ||
        msw_fail "cannot read the App configs through common.sh in $MSW_GITHUB"
    keeper="$(sed -n 1p <<<"$configs")" bee="$(sed -n 2p <<<"$configs")"
    keeper_slug="$(sed -n 3p <<<"$configs")" bee_slug="$(sed -n 4p <<<"$configs")"
    [ -f "$keeper" ] || msw_fail "no keeper config at $keeper: the keeper's writes need it (github README.md, Roles)"
    [ -n "$keeper_slug" ] || msw_fail "the keeper's config $keeper has no usable slug"
    if [ "$keeper" -ef "$bee" ]; then
        msw_fail "the keeper's config $keeper is the bee's config: msw_as_keeper runs only as the keeper"
    fi
    [ -n "$bee_slug" ] || msw_fail "the bee's config $bee has no usable slug"
    [ "$keeper_slug" != "$bee_slug" ] ||
        msw_fail "$keeper names the App '$keeper_slug', which is the bee's: msw_as_keeper runs only as the keeper"
    (
        unset MSW_TOKEN
        MSW_APP_CONFIG="$keeper"
        export MSW_APP_CONFIG
        "$@"
    )
}

# msw_tool [--head origin/<work branch>] ARGS...: a ported runner tool through runner-at-base.sh,
# run from the current directory; a worker tool names the job's checkout with `--worktree DIR`
# right after its name. A call from a job worktree passes `--head origin/<work branch>`, so the
# binary is built at the work branch's tip, never at the job's older fork point.
msw_tool() {
    bash "$MSW_DOGFOOD/runner-at-base.sh" "$@"
}

# Every artefact is published through .mintswarm/dogfood/github/publish.sh, which names it by the
# rendered rule (tool artefact-name), counting the round per issue and kind, never publishes
# identical bytes twice, reads it back and prints its binding line, `<kind> <sha256> <number>
# <html_url>`; a read-back mismatch exits 1 with nothing on stdout.
#
# msw_publish ISSUE RECORD: publishes the saved output RECORD (a `.result.json`) lists, the `.md`
# beside it sent unchanged, printing the binding line.
msw_publish() {
    msw_setup
    msw_mint '{"issues":"write"}' && MSW_TOKEN="$msw_token" MSW_REPO="$MSW_REPO" \
        bash "$MSW_GITHUB/publish.sh" --issue "$1" --result "$(msw_abs "$2")"
}

# msw_publish_kind ISSUE KIND FILE: publishes FILE, an output no saver records, as a KIND artefact
# in its canonical form, printing the binding line.
msw_publish_kind() {
    msw_setup
    msw_mint '{"issues":"write"}' && MSW_TOKEN="$msw_token" MSW_REPO="$MSW_REPO" \
        bash "$MSW_GITHUB/publish.sh" --issue "$1" --kind "$2" --file "$(msw_abs "$3")"
}

# msw_publish_state ISSUE FILE: creates or updates the issue's pipeline state with FILE, printing
# its URL. The pipeline state is the one artefact not named by a kind.
msw_publish_state() {
    msw_setup
    msw_mint '{"issues":"write"}' && MSW_TOKEN="$msw_token" MSW_REPO="$MSW_REPO" \
        bash "$MSW_GITHUB/publish.sh" --issue "$1" --state "$(msw_abs "$2")"
}

# msw_binding_url LINE: the html_url, the fourth field, of a binding line; fails on a line with no
# URL there.
msw_binding_url() {
    local url
    url="$(printf '%s\n' "$1" | awk 'NF == 4 { print $4 }')"
    case "$url" in
    https://*) printf '%s\n' "$url" ;;
    *) return 1 ;;
    esac
}

# msw_binding_number LINE: the artefact number, the third field, of a four-field binding line;
# fails when the line does not have four fields or the third is not a positive integer.
msw_binding_number() {
    local number
    number="$(printf '%s\n' "$1" | awk 'NF == 4 { print $3 }')"
    case "$number" in
    "" | 0* | *[!0-9]*) return 1 ;;
    *) printf '%s\n' "$number" ;;
    esac
}

# msw_parent_artefacts PARENT DIR: hands a child job its parent's approved, bound artefacts. It reads
# PARENT's comments whose author is the keeper (preconditions.py identities) and whose first line
# is `<!-- mintswarm: <kind> approved -->`, takes the entries between `<!-- mintswarm: bindings`
# and `-->` in each (kind, sha256 and artefact number, as the approval record writes them), and
# writes each distinct entry's artefact, read by its number, to DIR/<kind>-<number>.md, or
# DIR/decision-<number>.json for a decision. A parent with no such entry prints one line.
msw_parent_artefacts() {
    local parent="$1" dir="$2" identities keeper entries kind number ext
    identities="$(msw_check python3 -I "$(msw_helper preconditions.py)" identities)"
    keeper="$(sed -n 2p <<<"$identities")"
    [ -n "$keeper" ] || msw_fail "preconditions.py identities printed no keeper login"
    entries="$(msw_gh api --paginate --slurp "repos/{owner}/{repo}/issues/$parent/comments?per_page=100" |
        jq -r --arg keeper "$keeper" '.[][]
            | select((.user.login // "" | ascii_downcase) == ($keeper | ascii_downcase))
            | (.body // "") | split("\n")
            | select(.[0] | test("^<!-- mintswarm: [a-z][a-z-]* approved -->$"))
            | (index("<!-- mintswarm: bindings")) as $open | select($open != null) | .[$open + 1:]
            | (index("-->")) as $close | select($close != null) | .[:$close][]')" ||
        msw_fail "cannot read the approval records on #$parent"
    entries="$(awk 'NF == 3' <<<"$entries" | sort -u)"
    if [ -z "$entries" ]; then
        echo "#$parent: no keeper approval record binds an artefact, so no parent artefact is handed down"
        return 0
    fi
    while read -r kind _ number; do
        case "$kind" in '' | *[!a-z-]*) msw_fail "#$parent: an approval record binds an unusable kind '$kind'" ;; esac
        case "$number" in '' | 0* | *[!0-9]*) msw_fail "#$parent: an approval record binds an unusable artefact number '$number'" ;; esac
        ext=md
        [ "$kind" != decision ] || ext=json
        msw_gh api "repos/{owner}/{repo}/issues/$parent/artifacts/$number" --jq .artifact.body >"$dir/$kind-$number.$ext" ||
            msw_fail "cannot read artefact $number of #$parent"
    done <<<"$entries"
}

# msw_binding_list LINE...: the binding list an approval package holds from its third line: the
# opener, the kind, sha256 and artefact number of each binding line, and the closer; fails on a
# line that does not have four fields.
msw_binding_list() {
    local line
    for line in "$@"; do
        [ "$(printf '%s\n' "$line" | awk '{ print NF }')" = 4 ] || return 1
    done
    printf '<!-- mintswarm: bindings\n'
    for line in "$@"; do
        printf '%s\n' "$line" | awk '{ print $1, $2, $3 }'
    done
    printf -- '-->\n'
}

# msw_judged_record DATA: the keeper's judged-80 record of the JSON file DATA, which the judged scripts
# write, printed by `tool approval-record --policy judged-80` built at the work branch's tip, with
# the message templates of this checkout's .mintswarm (docs/architecture/approvals.md, "Templates"),
# never those of a job worktree. An edited template that is broken gives the default, named on stderr.
msw_judged_record() {
    local data
    msw_setup
    data="$(msw_abs "$1")"
    (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" approval-record --policy judged-80 --data "$data" \
        --definitions "$MSW_ROOT/.mintswarm")
}

# msw_commands KIND: the Commands section of a KIND package, printed by `mintswarm-server approvals
# commands` with the message templates of this checkout's .mintswarm, never those of a job worktree.
msw_commands() {
    msw_setup
    msw_server approvals commands "$1" --definitions "$MSW_ROOT/.mintswarm"
}

# msw_artefact_name KIND ISSUE ROUND: the name a KIND artefact of ISSUE carries at ROUND, from tool
# artefact-name built at the work branch.
msw_artefact_name() {
    msw_setup
    (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" artefact-name --kind "$1" --issue "$2" --round "$3")
}

# msw_state ISSUE VALUE: the issue's msw-state value, read against the work branch's config, as the
# keeper; `queued` as the bee, since serve's pick-up evaluates only a `queued` the keeper did not write.
msw_state() {
    local base role=keeper
    [ "$2" != queued ] || role=bee
    msw_setup
    base="$(git -C "$MSW_ROOT" rev-parse "origin/$MSW_WORK_BRANCH")" || msw_fail "no origin/$MSW_WORK_BRANCH"
    msw_mint_as "$role" '{"issues":"write"}' && (cd "$MSW_ROOT" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" \
        field --worktree "$MSW_ROOT" state set "$2" --issue "$1" --base "$base" --repo "$MSW_REPO")
}

# msw_state_value ISSUE: the issue's msw-state value as `msw-state.py get` reads it against the work
# branch's config, as the keeper, empty for none; fails when the read fails or prints no
# `msw-state:` line.
msw_state_value() {
    local base out
    msw_setup
    base="$(git -C "$MSW_ROOT" rev-parse "origin/$MSW_WORK_BRANCH")" || msw_fail "no origin/$MSW_WORK_BRANCH"
    out="$(cd "$MSW_ROOT" && msw_as_keeper python3 -I "$MSW_GITHUB/msw-state.py" get "$1" --base "$base")" ||
        msw_fail "cannot read the msw-state of #$1"
    grep -q '^msw-state:' <<<"$out" || msw_fail "msw-state.py get printed no msw-state for #$1"
    sed -n 's/^msw-state: *//p' <<<"$out" | sed -n 1p
}

# msw_short_title ISSUE NAME: the issue's short title, written as the keeper only when it holds none.
msw_short_title() {
    local base
    msw_setup
    base="$(git -C "$MSW_ROOT" rev-parse "origin/$MSW_WORK_BRANCH")" || msw_fail "no origin/$MSW_WORK_BRANCH"
    msw_mint_as keeper '{"issues":"write"}' && (cd "$MSW_ROOT" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" \
        field --worktree "$MSW_ROOT" short-title set "$2" --issue "$1" --base "$base" --repo "$MSW_REPO")
}

# msw_comment ISSUE_OR_PR FILE: a comment as the bee, printing its URL.
msw_comment() {
    msw_gh api -X POST "repos/{owner}/{repo}/issues/$1/comments" -F "body=@$2" --jq .html_url
}

# msw_keeper_comment ISSUE_OR_PR FILE: a comment that is evidence, as the keeper, printing its URL.
msw_keeper_comment() {
    msw_keeper api -X POST "repos/{owner}/{repo}/issues/$1/comments" -F "body=@$2" --jq .html_url
}

# msw_comment_at ISSUE_OR_PR FILE: a comment as the bee, printing its URL and GitHub's created_at,
# space-separated; msw_keeper_comment_at: the same as the keeper. Use as
# `read -r url at < <(msw_comment_at ...)`.
msw_comment_at() {
    msw_gh api -X POST "repos/{owner}/{repo}/issues/$1/comments" -F "body=@$2" --jq '.html_url + " " + .created_at'
}

msw_keeper_comment_at() {
    msw_keeper api -X POST "repos/{owner}/{repo}/issues/$1/comments" -F "body=@$2" --jq '.html_url + " " + .created_at'
}

# msw_server SUBCOMMAND ARGS...: `mintswarm-server SUBCOMMAND ARGS` through runner-at-base.sh, built
# at the work branch's tip and run from the main checkout, as the keeper's subcommands run.
msw_server() {
    (cd "$MSW_ROOT" && bash "$MSW_DOGFOOD/runner-at-base.sh" --server --head "origin/$MSW_WORK_BRANCH" "$@")
}

# msw_assign ISSUE REASON: assigns ISSUE to its owner for a wait of REASON (plan, design,
# decomposition, ...) as the keeper with `mintswarm-server assign`, printing the owner's login.
# The base is the full commit id of origin/<work branch>, where an unowned issue's root code
# owners are read from CODEOWNERS, and the repository is checked against the project setup file
# beside this directory's dogfood scripts.
msw_assign() {
    local base
    msw_setup
    base="$(git -C "$MSW_ROOT" rev-parse "origin/$MSW_WORK_BRANCH")" || msw_fail "no origin/$MSW_WORK_BRANCH"
    msw_server assign --repo "$MSW_REPO" --project-setup "$MSW_DOGFOOD/project-setup.yaml" \
        --base "$base" "$1" "$2"
}

# msw_release NUMBER REASON: releases the assignments either bot made on NUMBER, as the keeper, with
# `mintswarm-server release`, the repository checked against the project setup file as msw_assign's.
msw_release() {
    msw_setup
    msw_server release --repo "$MSW_REPO" --project-setup "$MSW_DOGFOOD/project-setup.yaml" "$1" "$2"
}

# msw_land PR SHA ISSUE SLUG [RECORD]: lands the job's PR at SHA as the keeper with
# `mintswarm-server tool land`, built at the work branch's tip and run from the main checkout,
# with --base origin/<work branch> and the project setup file beside this directory's dogfood
# scripts; with RECORD, the landing decision record's artefact number, it passes `--judged
# RECORD`, so the keeper approves and lands in the maintainer's place under the judged landing
# policy at that base. It passes the number of each address and review binding line of the job's
# .mintswarm/job/address-bindings and review-bindings (msw_land_artefacts), so the land operation
# resolves the bot threads those rounds answered. Its output passes through. Once merged it records
# pr_merged at the merge's merged_at and, when the subcommand prints `closes: #ISSUE`, the item
# root; each failure sets MSW_FACT_FAILED. Returns the subcommand's exit code.
msw_land() {
    local pr="$1" sha="$2" issue="$3" slug="$4" record="${5:-}" job out status=0 closes
    local -a artefacts=()
    [ -z "$record" ] || artefacts+=(--judged "$record")
    job="$(msw_job_dir "$issue" "$slug")"
    msw_land_artefacts "$job"
    artefacts+=(${msw_artefacts[@]+"${msw_artefacts[@]}"})
    out="$(mktemp)"
    msw_server tool land "$pr" --repo "$MSW_REPO" --setup "$MSW_DOGFOOD/project-setup.yaml" \
        --project-setup "$MSW_DOGFOOD/project-setup.yaml" --base "origin/$MSW_WORK_BRANCH" --sha "$sha" --issue "$issue" ${artefacts[@]+"${artefacts[@]}"} \
        >"$out" || status=$?
    cat "$out"
    if [ "$status" -ne 0 ]; then
        rm -f "$out"
        return "$status"
    fi
    closes=0
    if grep -qxF "closes: #$issue" "$out"; then
        closes=1
    fi
    msw_merged_facts "$pr" "$issue" "$(sed -n 's/^merged_at: //p' "$out")" "$closes"
    rm -f "$out"
    return 0
}

# msw_land_artefacts JOB: sets the array msw_artefacts to `--address-artefact N` and
# `--review-artefact N` for the number of each address and review binding line of JOB's
# address-bindings and review-bindings, in that order, for tool land and tool settle-threads.
msw_land_artefacts() {
    local job="$1" kind line number
    msw_artefacts=()
    for kind in address review; do
        [ -f "$job/$kind-bindings" ] || continue
        while IFS= read -r line; do
            [ "${line%% *}" = "$kind" ] || continue
            number="$(msw_binding_number "$line")" || continue
            msw_artefacts+=("--$kind-artefact" "$number")
        done <"$job/$kind-bindings"
    done
}

# msw_judged_dry_run PR SHA ISSUE SLUG RECORD: `mintswarm-server tool land --judged RECORD
# --dry-run` on the job's PR at SHA, as msw_land runs it, with the job's address and review
# artefact numbers: the keeper's judged landing checks the record and the PR and writes nothing.
# Its output passes through; it records no fact. Returns the subcommand's exit code, 0 when the
# judged landing would pass.
msw_judged_dry_run() {
    local job
    job="$(msw_job_dir "$3" "$4")"
    msw_land_artefacts "$job"
    msw_setup
    msw_server tool land "$1" --repo "$MSW_REPO" --setup "$MSW_DOGFOOD/project-setup.yaml" \
        --project-setup "$MSW_DOGFOOD/project-setup.yaml" --base "origin/$MSW_WORK_BRANCH" --sha "$2" --issue "$3" --judged "$5" \
        ${msw_artefacts[@]+"${msw_artefacts[@]}"} --dry-run
}

# msw_merged_facts PR ISSUE MERGED_AT CLOSES: the facts of a merged job PR: pr_merged at MERGED_AT
# and, when CLOSES is 1 (the PR closes ISSUE), the item root. Each failure sets MSW_FACT_FAILED.
msw_merged_facts() {
    local pr="$1" issue="$2" merged_at="$3" closes="$4" nanos fact
    if nanos="$(python3 -I -c 'import datetime, sys
moment = datetime.datetime.strptime(sys.argv[1], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=datetime.timezone.utc)
print(int(moment.timestamp()) * 1_000_000_000)' "$merged_at" 2>/dev/null)"; then
        fact="$(printf '{"kind":"pr_merged","time":%s,"attributes":{"mintswarm.provenance":"live","mintswarm.provenance.source":"tool","mintswarm.pr.number":%s,"mintswarm.pr.authored_by":"factory"}}' "$nanos" "$pr")"
        msw_fact append --issue "$issue" --json "$fact"
    else
        printf 'fact not recorded: append pr_merged: #%s has no merged_at\n' "$pr" >&2
        MSW_FACT_FAILED=1
    fi
    if [ "$closes" = 1 ]; then
        msw_fact root --issue "$issue" --outcome merged --landed-by "$pr" --end "$merged_at" --require-kind implementation
    fi
}

# msw_fact SUBCOMMAND ARGS...: records a fact with `mintswarm-runner tool fact`, then
# SUBCOMMAND, `--repo <repo>` and ARGS, built at the work branch (docs/architecture/metrics.md, "Who
# records what"). For `root` and `append`, which read the issue, it adds `--worktree <main
# checkout>` before the subcommand and `--base <origin/work branch>` after it, and mints a bee token
# with issues read into MSW_TOKEN; `request` and `decision` read only the journal and take no
# `--worktree`. A failure prints `fact not recorded: SUBCOMMAND ...` on stderr, sets
# MSW_FACT_FAILED=1 and returns 0, so the calls after it still run; msw_facts_done ends the script.
msw_fact() {
    local sub="$1" status=0
    shift
    msw_setup
    case "$sub" in
    root | append)
        local base
        base="$(git -C "$MSW_ROOT" rev-parse "origin/$MSW_WORK_BRANCH")" || base=""
        if [ -z "$base" ] || ! msw_mint '{"issues":"read"}'; then
            printf 'fact not recorded: %s %s: no base or no token\n' "$sub" "$*" >&2
            MSW_FACT_FAILED=1
            return 0
        fi
        (cd "$MSW_ROOT" && MSW_TOKEN="$msw_token" msw_tool --head "origin/$MSW_WORK_BRANCH" \
            fact --worktree "$MSW_ROOT" "$sub" --repo "$MSW_REPO" --base "$base" "$@") >/dev/null || status=$?
        ;;
    request)
        (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" fact request --repo "$MSW_REPO" "$@") \
            >/dev/null || status=$?
        ;;
    decision)
        (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" fact decision --repo "$MSW_REPO" "$@") \
            >/dev/null || status=$?
        ;;
    *)
        printf 'fact not recorded: %s %s: no such fact subcommand\n' "$sub" "$*" >&2
        MSW_FACT_FAILED=1
        return 0
        ;;
    esac
    if [ "$status" -ne 0 ]; then
        printf 'fact not recorded: %s %s (exit %s)\n' "$sub" "$*" "$status" >&2
        MSW_FACT_FAILED=1
    fi
    return 0
}

# msw_facts_done: refuses fact-not-recorded (exit 1) when an msw_fact call failed; the last line of
# a script that records facts, after its last tracker write.
msw_facts_done() {
    [ -z "${MSW_FACT_FAILED:-}" ] ||
        msw_refuse fact-not-recorded "the tracker writes are done, but a fact was not recorded; see the lines above"
}

# msw_plane_settings: prints the path of the plane's settings file the session reads,
# MSW_PLANE_SETTINGS, else $HOME/.config/mintswarm/mintswarm.yaml, whether it exists or not.
msw_plane_settings() {
    printf '%s\n' "${MSW_PLANE_SETTINGS:-$HOME/.config/mintswarm/mintswarm.yaml}"
}

# msw_facts_import: loads the fact journal into the plane's facts table with `mintswarm-server facts
# import --config <settings>`, through msw_server, so the plane finds the request, its run and the
# judge's confidence_scored there: its approvals those of a design, a decomposition or a plan, and
# its keeper merge those of a landing. The settings are msw_plane_settings's; no --journal is
# passed, so the import resolves the journal as the runner does. A settings file that does not exist prints
# `fact not recorded: facts import: no plane settings at <path>` and sets MSW_FACT_FAILED=1 without
# calling the import; an import that exits non-zero prints `fact not recorded: facts import ...
# (exit N)` and sets it too. Returns 0, as msw_fact does; msw_facts_done ends the script.
msw_facts_import() {
    local settings status=0
    settings="$(msw_plane_settings)"
    if [ ! -f "$settings" ]; then
        printf 'fact not recorded: facts import: no plane settings at %s\n' "$settings" >&2
        MSW_FACT_FAILED=1
        return 0
    fi
    msw_server facts import --config "$settings" >/dev/null || status=$?
    if [ "$status" -ne 0 ]; then
        printf 'fact not recorded: facts import --config %s (exit %s)\n' "$settings" "$status" >&2
        MSW_FACT_FAILED=1
    fi
    return 0
}

# msw_pipeline_state ISSUE STATUS EVENT: rewrites the pipeline state artefact's Status line and
# appends one history row dated today in UTC, through msw_publish_state.
msw_pipeline_state() {
    local tmp number
    tmp="$(mktemp -d)"
    msw_gh api --paginate "repos/{owner}/{repo}/issues/$1/artifacts?per_page=100" >"$tmp/list.json" ||
        msw_fail "cannot list the artefacts of #$1"
    number="$(python3 -I "$(msw_helper pipeline-state.py)" find <"$tmp/list.json")" ||
        msw_fail "#$1 has no Pipeline state artefact"
    msw_gh api "repos/{owner}/{repo}/issues/$1/artifacts/$number" --jq .artifact.body >"$tmp/state.md" ||
        msw_fail "cannot read the Pipeline state of #$1"
    python3 -I "$(msw_helper pipeline-state.py)" update "$2" "$3" <"$tmp/state.md" >"$tmp/new.md" ||
        msw_fail "cannot update the Pipeline state of #$1"
    msw_publish_state "$1" "$tmp/new.md"
    rm -rf "$tmp"
}

# msw_ancestors ISSUE WORKTREE: tool ancestor-decisions fetch, then assemble, in the worktree.
msw_ancestors() {
    local base
    msw_setup
    base="$(msw_job_base "$2/.mintswarm/job")"
    msw_mint '{"issues":"read","metadata":"read"}' && (cd "$2" && MSW_TOKEN="$msw_token" msw_tool \
        --head "origin/$MSW_WORK_BRANCH" ancestor-decisions --worktree . fetch --repo "$MSW_REPO" --issue "$1") &&
        (cd "$2" && msw_tool --head "origin/$MSW_WORK_BRANCH" ancestor-decisions --worktree . assemble \
            --responses .mintswarm/job/ancestors/responses --issue "$1" --base "$base")
}

# msw_saved_document FILE: true when FILE is a saved stage document: its first bytes are `---`
# followed by LF or CRLF, the opening line of its frontmatter.
msw_saved_document() {
    [ -f "$1" ] || return 1
    case "$(head -c5 "$1" | tr '\r\n' '^|')" in
    "---|"* | "---^|") return 0 ;;
    *) return 1 ;;
    esac
}

# msw_fence FILE: the backticks of a markdown fence that can wrap FILE, one more than the longest
# run of backticks that starts any of its lines after leading spaces, and at least 4.
msw_fence() {
    awk '{ sub(/^ */, ""); match($0, /^`*/); if (RLENGTH > n) n = RLENGTH }
        END { n = (n + 1 < 4) ? 4 : n + 1; while (n-- > 0) printf "`"; printf "\n" }' "$1"
}

# msw_save_document DOCUMENT OUTPUT [ROUND]: saves DOCUMENT to OUTPUT with its result record
# beside it, through tool save-output at stage round ROUND (1 when absent). A saved stage document
# (msw_saved_document) is wrapped in a markdown fence (msw_fence) in a temporary file and saved
# with --text, in the tool's canonical form (UTF-8, LF line endings, one final newline); anything
# else is saved as a transcript. Refuses document-invalid when the tool refuses the document
# (exit 1); any other failure of the tool exits 2.
msw_save_document() {
    local reply fence saved=0
    mkdir -p "$(dirname "$2")"
    if msw_saved_document "$1"; then
        fence="$(msw_fence "$1")"
        reply="$(mktemp)"
        {
            printf '%smarkdown\n' "$fence"
            cat "$1"
            [ -z "$(tail -c1 "$1")" ] || printf '\n'
            printf '%s\n' "$fence"
        } >"$reply"
        (cd "$MSW_ROOT" && msw_tool --head "origin/$(msw_work_branch)" save-output --text --round "${3:-1}" "$reply" "$2" >/dev/null) ||
            saved=$?
        rm -f "$reply"
    elif [ -f "$1" ]; then
        (cd "$MSW_ROOT" && msw_tool --head "origin/$(msw_work_branch)" save-output --round "${3:-1}" "$1" "$2" >/dev/null) ||
            saved=$?
    else
        saved=1
    fi
    case "$saved" in
    0) ;;
    1) msw_refuse document-invalid "$1 is neither a saved stage document nor a transcript save-output accepts" ;;
    *) msw_fail "tool save-output failed with exit $saved on $1" ;;
    esac
}

# The keeper stage checks (.mintswarm/dogfood/github/README.md, Session procedure, "Keeper
# checks"): mintswarm/gates, mintswarm/review, mintswarm/address and mintswarm/landing, each set
# with `mintswarm-server check-run` as the keeper. Their titles and the review summary are the
# project's templates under .mintswarm/pipelines/templates/checks/, rendered with `tool template
# render --strict` over the stage's record and a session-data JSON bound as `session` (job, round,
# cap and state; for address commit and reviewed; for landing floor). A post that cannot be
# rendered or set is reported and never stops the job.

# MSW_CHECK_TEXT_MAX: the most characters GitHub takes in a check run's text.
MSW_CHECK_TEXT_MAX=65535

# msw_template_render PATH ARGS...: the template PATH (under pipelines/templates/) rendered with `tool
# template render --strict` and ARGS, its `--with` bindings, from this checkout's definitions; the
# text goes to stdout.
msw_template_render() {
    local template="$1"
    shift
    msw_setup
    (cd "$MSW_ROOT" && msw_tool --head "origin/$MSW_WORK_BRANCH" template render --definitions "$MSW_ROOT/.mintswarm" \
        --template "pipelines/templates/$template" "$@" --strict)
}

# msw_check_render TEMPLATE ARGS...: msw_template_render of the check template TEMPLATE, a file name
# under pipelines/templates/checks/.
msw_check_render() {
    local template="$1"
    shift
    msw_template_render "checks/$template" "$@"
}

# msw_message_render TEMPLATE OUT ARGS...: msw_template_render of the message template TEMPLATE, a file
# name under pipelines/templates/messages/, into the file OUT; a failure exits 2 naming the template.
msw_message_render() {
    local template="messages/$1" out="$2"
    shift 2
    msw_template_render "$template" "$@" >"$out" ||
        msw_fail "nothing is posted: the render of pipelines/templates/$template stopped; the template render: line above names the file to mend"
}

# msw_plan_mode ISSUE SLUG: the approval mode, pipeline.plan.approval.mode, of the config at the job
# base; refuses unreadable-input when yq cannot read that config. Assign its output to a variable of
# its own, so that a refusal stops the script.
msw_plan_mode() {
    local base config
    base="$(msw_job_base "$(msw_job_dir "$1" "$2")")" || exit "$?"
    config="$(git -C "$(msw_worktree "$1" "$2")" show "$base:.mintswarm/config.yaml")" || msw_fail "no config at the job base"
    yq '.pipeline.plan.approval.mode // ""' <<<"$config" ||
        msw_refuse unreadable-input "cannot read the plan approval mode of the config at the job base $base"
}

# msw_render_package KIND DATA BINDING...: the approval package of KIND (plan, design or
# decomposition) on stdout: the marker, the digest line of the first BINDING, which is the binding
# line of the artefact to approve, and the binding list of them all, then a blank line and
# pipelines/templates/packages/KIND.md rendered over the JSON file DATA, bound as `package`. The
# plane reads the lines above the blank one, so code writes them and no template can change them.
# Returns non-zero, with nothing printed, when a binding line does not have four fields or the
# render fails.
msw_render_package() {
    local kind="$1" data="$2" sha list text
    shift 2
    if [ "$#" -eq 0 ] || ! list="$(msw_binding_list "$@")"; then
        printf 'a binding line of the %s package does not have four fields\n' "$kind" >&2
        return 1
    fi
    sha="$(printf '%s\n' "$1" | awk '{ print $2 }')"
    text="$(msw_template_render "packages/$kind.md" --with "package=$data")" || return 1
    printf '<!-- mintswarm: %s approval package -->\n' "$kind"
    printf '%s%s sha256: %s\n' "$(printf '%s' "${kind:0:1}" | tr '[:lower:]' '[:upper:]')" "${kind:1}" "$sha"
    printf '%s\n\n%s\n' "$list" "$text"
}

# msw_check_run PR NAME STATE SHA ID URL ANNOTATIONS TEXT TITLE SUMMARY [NAME=FILE]...: sets the
# keeper check NAME of PR to STATE on commit SHA with `mintswarm-server check-run`, external id ID.
# TITLE and SUMMARY are template names under pipelines/templates/checks/, each NAME=FILE a
# `--with` binding of both (every FILE a `.json`, `.yaml` or `.md`). An empty SUMMARY gives the
# title line, and URL when there is one, as the summary. URL (the details URL), ANNOTATIONS (a
# JSON list for --annotations-file) and TEXT (a JSON file holding the stage record) may be empty.
# A TEXT over MSW_CHECK_TEXT_MAX characters is replaced by the line record-too-long.md renders, which
# names URL, or without one the job's kept round, the part of ID after its last `/`. Prints `check posted: NAME STATE on SHA`;
# a render or a post that fails prints `check not posted: NAME STATE on SHA (exit N)` on stderr.
# Returns 0 either way.
msw_check_run() {
    local pr="$1" name="$2" state="$3" sha="$4" id="$5" url="$6" annotations="$7" text="$8"
    local title_template="$9" summary_template="${10}" tmp title binding length long="" status=0
    local -a with=() extra=()
    shift 10
    for binding in "$@"; do
        with+=(--with "$binding")
    done
    tmp="$(mktemp -d)"
    title="$(msw_check_render "$title_template" ${with[@]+"${with[@]}"})" || status=$?
    if [ "$status" -eq 0 ] && [ -n "$summary_template" ]; then
        msw_check_render "$summary_template" ${with[@]+"${with[@]}"} >"$tmp/summary.md" || status=$?
    elif [ "$status" -eq 0 ]; then
        {
            printf '%s\n' "$title"
            [ -z "$url" ] || printf '\n%s\n' "$url"
        } >"$tmp/summary.md"
    fi
    if [ "$status" -eq 0 ] && [ -n "$text" ]; then
        length="$(python3 -I -c 'import sys; print(len(open(sys.argv[1], encoding="utf-8").read()))' "$text")" ||
            status=$?
        if [ "$status" -ne 0 ]; then
            :
        elif [ "$length" -le "$MSW_CHECK_TEXT_MAX" ]; then
            extra+=(--text-file "$text")
        else
            jq -n --arg url "$url" --arg round "${id##*/}" '{url: (if $url == "" then null else $url end), $round}' \
                >"$tmp/record.json" && long="$(msw_check_render record-too-long.md --with "record=$tmp/record.json")" ||
                status=$?
            printf '%s\n' "$long" >"$tmp/text.txt"
            extra+=(--text-file "$tmp/text.txt")
        fi
    fi
    [ -z "$url" ] || extra+=(--details-url "$url")
    [ -z "$annotations" ] || extra+=(--annotations-file "$annotations")
    if [ "$status" -eq 0 ]; then
        msw_setup
        msw_server check-run --repo "$MSW_REPO" --project-setup "$MSW_DOGFOOD/project-setup.yaml" "$pr" --name "$name" --state "$state" --sha "$sha" --title "$title" \
            --summary-file "$tmp/summary.md" --external-id "$id" ${extra[@]+"${extra[@]}"} || status=$?
    fi
    rm -rf "$tmp"
    if [ "$status" -ne 0 ]; then
        printf 'check not posted: %s %s on %s (exit %s)\n' "$name" "$state" "$sha" "$status" >&2
        return 0
    fi
    printf 'check posted: %s %s on %s\n' "$name" "$state" "${sha:0:7}"
}

# msw_check_session FILE KEY=VALUE... [KEY:=JSON]...: writes the session data of a check post to
# FILE, a JSON object of the string KEY=VALUE and the JSON KEY:=JSON pairs.
msw_check_session() {
    local file="$1"
    shift
    python3 -I -c 'import json, sys
data = {}
for pair in sys.argv[2:]:
    key, _, value = pair.partition("=")
    if key.endswith(":"):
        data[key[:-1]] = json.loads(value)
    else:
        data[key] = value
json.dump(data, open(sys.argv[1], "w"), indent=2)' "$file" "$@"
}

# msw_review_cap [STAGE [COMMIT]]: pipeline.STAGE.max_rounds (STAGE `review` when absent) of the
# .mintswarm/config.yaml at COMMIT, or of the work branch's without one, through yq, or `?` when it
# cannot be read. A config at COMMIT without the key is older than the caps, so the work branch's counts.
msw_review_cap() {
    local stage="${1:-review}" at="${2:-}" config cap=""
    msw_setup
    if config="$(git -C "$MSW_ROOT" show "${at:-origin/$MSW_WORK_BRANCH}:.mintswarm/config.yaml" 2>/dev/null)"; then
        cap="$(yq ".pipeline[\"$stage\"].max_rounds // \"absent\"" <<<"$config" 2>/dev/null)" || cap=""
    fi
    if [ "$cap" = absent ] && [ -n "$at" ]; then
        msw_review_cap "$stage"
        return
    fi
    [ "$cap" != absent ] || cap=""
    printf '%s\n' "${cap:-?}"
}

# msw_newest_round ISSUE SLUG: the job's highest-numbered kept review round, chosen by its number
# (review-10 after review-9): `N HEAD yes|no`, yes when its round.json lists review.md (a merge
# triage round does not). Fails when none is kept.
msw_newest_round() {
    local rounds n
    rounds="$(msw_rounds_dir "$1" "$2")"
    n="$(find "$rounds" -mindepth 1 -maxdepth 1 -name 'review-*' 2>/dev/null | sed 's|.*/review-||' |
        grep -E '^[1-9][0-9]*$' | sort -n | tail -1)" || n=""
    [ -n "$n" ] || return 1
    python3 -I -c 'import json, sys
record = json.load(open(sys.argv[1]))
names = [f.get("name") for f in record.get("files", [])]
print(sys.argv[2], record["head"], "yes" if "review.md" in names else "no")' "$rounds/review-$n/round.json" "$n"
}

# msw_address_due ISSUE SLUG ROUND: prints the head of kept round review-ROUND when address round
# ROUND answers it: the job's .mintswarm/job/address-due (written by post-review.sh) holds ROUND,
# and the newest kept round is review-ROUND and holds review.md. Otherwise prints why not and
# fails: a gate-fix, human-review or rebase round posts no address check.
msw_address_due() {
    local job due newest n head has
    job="$(msw_job_dir "$1" "$2")"
    due="$(cat "$job/address-due" 2>/dev/null || true)"
    if [ "$due" != "$3" ]; then
        printf 'address-due holds %s, not round %s\n' "${due:-nothing}" "$3"
        return 1
    fi
    if ! newest="$(msw_newest_round "$1" "$2")"; then
        echo "no review round is kept"
        return 1
    fi
    read -r n head has <<<"$newest"
    if [ "$n" != "$3" ]; then
        printf 'the newest kept round is review-%s, not review-%s\n' "$n" "$3"
        return 1
    fi
    if [ "$has" != yes ]; then
        printf 'review-%s holds no review.md (a merge triage round)\n' "$n"
        return 1
    fi
    printf '%s\n' "$head"
}

# msw_post_gates ISSUE SLUG: sets mintswarm/gates on the job worktree's HEAD, just pushed, from the
# highest-numbered kept gates-K round whose round.json head is HEAD and which holds
# gates.ctrf.json: success when its results.summary.failed is 0, failure otherwise, the report as
# the text. Without such a round it prints `no gates check: ...` and posts nothing.
msw_post_gates() {
    local issue="$1" slug="$2" rounds head k ctrf state pr tmp
    rounds="$(msw_rounds_dir "$issue" "$slug")"
    head="$(git -C "$(msw_worktree "$issue" "$slug")" rev-parse HEAD)" || msw_fail "cannot read the job worktree's HEAD"
    k="$(python3 -I -c 'import json, os, re, sys
best = None
for name in os.listdir(sys.argv[1]) if os.path.isdir(sys.argv[1]) else []:
    match = re.fullmatch(r"gates-([1-9][0-9]*)", name)
    path = os.path.join(sys.argv[1], name)
    if not match or not os.path.isfile(os.path.join(path, "gates.ctrf.json")):
        continue
    try:
        head = json.load(open(os.path.join(path, "round.json"))).get("head")
    except (OSError, ValueError):
        continue
    if head == sys.argv[2] and (best is None or int(match.group(1)) > best):
        best = int(match.group(1))
print(best or "")' "$rounds" "$head")" || k=""
    if [ -z "$k" ]; then
        echo "no gates check: no kept gates round at ${head:0:7}"
        return 0
    fi
    ctrf="$rounds/gates-$k/gates.ctrf.json"
    state=failure
    [ "$(jq '.results.summary.failed' "$ctrf" 2>/dev/null)" != 0 ] || state=success
    pr="$(msw_pr "$issue" "$slug")" || pr=""
    if [ -z "$pr" ]; then
        printf 'check not posted: mintswarm/gates %s on %s (no PR)\n' "$state" "$head" >&2
        return 0
    fi
    tmp="$(mktemp -d)"
    msw_check_session "$tmp/session.json" "job=mintswarm-$issue-$slug" "round:=$k" "state=$state"
    msw_check_run "$pr" mintswarm/gates "$state" "$head" "mintswarm-$issue-$slug/gates-$k" "" "" "$ctrf" \
        gates-title.md "" "session=$tmp/session.json" "gates=$ctrf"
    rm -rf "$tmp"
}

# msw_floor_hits JOB: the landing floor of JOB's outputs/landing.json: `unusable` when the floor
# layer is not usable, else the name of each hit rule but `steers`, one a line; nothing for a floor
# without one. A `steers` hit is settled by the judge's steer verdicts, which the keeper checks.
msw_floor_hits() {
    python3 -I -c 'import json, sys
layer = json.load(open(sys.argv[1]))["layers"]["floor"]
if layer.get("status") != "usable":
    print("unusable")
else:
    for rule in layer.get("rules") or []:
        if rule.get("result") == "hit" and rule.get("rule") != "steers":
            print(rule.get("rule"))' "$1/outputs/landing.json"
}

# msw_pr_draft PR: `true` when PR is a draft and `false` when it is not, from `gh pr view`.
msw_pr_draft() {
    msw_gh pr view "$1" --json isDraft --jq .isDraft
}

# msw_landing_verdict PR ISSUE SLUG: sets the keeper check mintswarm/landing of the job's PR on its
# landing head to success when the judged landing's dry run (msw_judged_dry_run on the record of
# outputs/landing-record.binding) passes, the auto-approval band, and to action_required otherwise,
# when the PR goes to the maintainer; with the landing artefact of outputs/landing-artefact.binding
# as the details URL and landing.json as the text. It posts nothing, printing why, without the
# record binding or landing-head, or after an unusable floor or a hit other than `steers`
# (msw_floor_hits), which landing-post.sh posts as failure. The dry run refuses a draft, so callers run it on a ready PR.
# Returns 0 whether or not the post went through.
msw_landing_verdict() {
    local pr="$1" issue="$2" slug="$3" job record head url state=success checks
    job="$(msw_job_dir "$issue" "$slug")"
    record="$(msw_binding_number "$(cat "$job/outputs/landing-record.binding" 2>/dev/null || true)")" || record=""
    if [ -z "$record" ] || [ ! -f "$job/landing-head" ]; then
        echo "no landing verdict check: no landing record or landing head; run msw-landing-pre and msw-landing-post first"
        return 0
    fi
    if [ -n "$(msw_floor_hits "$job" || echo unusable)" ]; then
        echo "no landing verdict check: the landing floor has a hit, which landing-post posted"
        return 0
    fi
    head="$(cat "$job/landing-head")"
    url="$(msw_binding_url "$(cat "$job/outputs/landing-artefact.binding" 2>/dev/null || true)")" || url=""
    msw_judged_dry_run "$pr" "$head" "$issue" "$slug" "$record" || state=action_required
    checks="$(mktemp -d)"
    msw_check_session "$checks/session.json" "job=mintswarm-$issue-$slug" "state=$state"
    msw_check_run "$pr" mintswarm/landing "$state" "$head" "mintswarm-$issue-$slug/landing" "$url" "" \
        "$job/outputs/landing.json" landing-title.md "" "session=$checks/session.json" \
        "landing=$job/outputs/landing.json"
    rm -rf "$checks"
}

# The returns of the work by a judge, for an unsafe safety verdict or, at landing, a steer verdict of
# `not_followed` on a trusted person's steer, in one count (.mintswarm/dogfood/github/README.md, Session
# procedure, "Returned verdicts"). Each is kept as returns/<stage>-<k>/ in the runner state
# (msw_returns_dir), where no stage can reset it, with <stage> being plan, decomposition or landing: the
# judge's document and return.json, with the document's name and sha256, for a plan or a decomposition
# its own sha256 as <stage>_sha256 and for a landing review_round, the number of the newest kept review round (0 without one). The
# number of directories is the count. A return is open until it is answered: a plan or
# decomposition return while the job's artefact is still the one it names, a landing return until it holds address.md.

# MSW_RETURN_LIMIT: the returns each stage may have; the next such verdict goes to a person.
MSW_RETURN_LIMIT=3

# msw_sha256 FILE: the sha256 of FILE.
msw_sha256() {
    shasum -a 256 "$1" | cut -c1-64
}

# msw_newest_return ISSUE SLUG STAGE: the number of the newest kept return of STAGE, 0 without one.
msw_newest_return() {
    local n
    n="$(find "$(msw_returns_dir "$1" "$2")" -mindepth 1 -maxdepth 1 -name "$3-*" 2>/dev/null | sed "s|.*/$3-||" |
        grep -E '^[1-9][0-9]*$' | sort -n | tail -1)" || n=""
    printf '%s\n' "${n:-0}"
}

# msw_return_field RETURN KEY: the value of KEY in RETURN/return.json; exit 2 when it has none. Read it
# with an assignment and `|| exit 2`, so that an unreadable record never counts as an answer.
msw_return_field() {
    jq -er --arg key "$2" '.[$key]' "$1/return.json" || msw_fail "cannot read $2 of $1/return.json"
}

# msw_lay_returns ISSUE SLUG STAGE: makes the job's inputs match the runner state: inputs/returns/ is
# a read-only copy of every kept return, absent without one, and inputs/return-STAGE.md is the
# judge's document of the newest return of STAGE exactly while that return is open. Sets
# MSW_OPEN_RETURN to its number, or to nothing when it is answered or there is none.
msw_lay_returns() {
    local job returns n kept document judged open=1
    MSW_OPEN_RETURN=""
    job="$(msw_job_dir "$1" "$2")"
    returns="$(msw_returns_dir "$1" "$2")"
    if [ -d "$job/inputs/returns" ]; then
        chmod -R u+w "$job/inputs/returns"
        rm -rf "$job/inputs/returns"
    fi
    n="$(msw_newest_return "$1" "$2" "$3")"
    if [ -n "$(find "$returns" -mindepth 1 -maxdepth 1 -name '[a-z]*-[0-9]*' 2>/dev/null)" ]; then
        mkdir -p "$job/inputs/returns"
        cp -R "$returns"/[a-z]*-[0-9]* "$job/inputs/returns/"
        chmod -R a-w "$job/inputs/returns"
    fi
    kept="$returns/$3-$n"
    if [ "$n" = 0 ]; then
        open=0
    elif [ "$3" != landing ]; then
        judged="$(msw_return_field "$kept" "$3_sha256")" || exit 2
        if [ -f "$job/inputs/artefacts/$3.md" ] &&
            [ "$(msw_sha256 "$job/inputs/artefacts/$3.md")" != "$judged" ]; then
            open=0
        fi
    elif [ -f "$kept/address.md" ]; then
        open=0
    fi
    if [ "$open" = 1 ]; then
        document="$(msw_return_field "$kept" document)" || exit 2
        cp "$kept/$document" "$job/inputs/return-$3.md"
        MSW_OPEN_RETURN="$n"
    else
        rm -f "$job/inputs/return-$3.md"
    fi
}

# msw_refuse_open_return ISSUE SLUG STAGE: refuses unsafe-verdict, naming its number, while a return
# of STAGE is open, whatever another judge run says. It first makes the writes of that return
# which a stopped run left out, all from the kept copy: the laid-out inputs, the removal of the
# note of a missing verdict, for a plan or a decomposition the removal of the review job's inputs/review-round.md,
# so that the next revision is reviewed from round 1, and, once, the Pipeline state, whose mark is
# .mintswarm/job/return-state-STAGE. Every script that leads to a judge or away from one calls it
# before any other effect.
msw_refuse_open_return() {
    local issue="$1" slug="$2" stage="$3" job n name next
    msw_lay_returns "$issue" "$slug" "$stage"
    [ -n "$MSW_OPEN_RETURN" ] || return 0
    n="$MSW_OPEN_RETURN"
    job="$(msw_job_dir "$issue" "$slug")"
    rm -f "$job/verdict-rerun-$stage"
    case "$stage" in
    plan) name="Plan" next="run the plan stage and save its revised plan with msw-save-output plan" ;;
    decomposition)
        name="Decomposition"
        next="run the decompose stage and save its revised decomposition with msw-save-output decomposition"
        ;;
    *) name="Landing" next="run the implement stage and send its address document with msw-address" ;;
    esac
    if [ "$stage" != landing ]; then
        rm -f "$(msw_worktree "$issue" "$slug-$stage-review")/.mintswarm/job/inputs/review-round.md"
    fi
    if [ "$(cat "$job/return-state-$stage" 2>/dev/null || true)" != "$n" ]; then
        msw_pipeline_state "$issue" "$name returned by the judge, $n of $MSW_RETURN_LIMIT" \
            "The judge returned the work; return $n of $MSW_RETURN_LIMIT to the stage that made it"
        printf '%s\n' "$n" >"$job/return-state-$stage"
    fi
    msw_refuse unsafe-verdict "return $n of $MSW_RETURN_LIMIT of #$issue ($stage) is open: the judge returned the work, see $job/inputs/return-$stage.md; $next"
}

# msw_keep_return ISSUE SLUG STAGE DOCUMENT KEY N: keeps DOCUMENT as return N of STAGE, written
# beside it and renamed into place, so a half-written return is never counted.
msw_keep_return() {
    local returns new name round=0
    returns="$(msw_returns_dir "$1" "$2")"
    new="$returns/.new-$3"
    name="$(basename "$4")"
    rm -rf "$new"
    mkdir -p "$new"
    cp "$4" "$new/$name"
    if [ "$3" != landing ]; then
        jq -n --arg document "$name" --arg sha256 "$(msw_sha256 "$4")" --arg key "$3_sha256" --arg judged "$5" \
            '{document: $document, sha256: $sha256, ($key): $judged}' >"$new/return.json"
    else
        round="$(msw_newest_round "$1" "$2" | cut -d' ' -f1)" || round=0
        jq -n --arg document "$name" --arg sha256 "$(msw_sha256 "$4")" --argjson round "${round:-0}" \
            '{document: $document, sha256: $sha256, review_round: $round}' >"$new/return.json"
    fi
    mv "$new" "$returns/$3-$6"
}

# msw_route_verdict ISSUE SLUG STAGE DOCUMENT KEY ARGS...: routes the judge's DOCUMENT by its safety
# verdicts and, at landing, its steer verdicts, `preconditions.py verdicts ARGS`, when no return of STAGE is open. KEY is the sha256
# of the plan or the decomposition, or the landing head. It returns when the caller may go on: the check passes, or the work
# takes the route to a person, since the returns or the judge's one rerun are used up. Else:
#   - unsafe-verdict on the document of the newest return, which was answered: exit 2, as the judge
#     must run again;
#   - any other unsafe-verdict below MSW_RETURN_LIMIT: the document is kept as the next return and
#     msw_refuse_open_return refuses;
#   - missing-verdict: refuses it, so that the judge runs once more with the missing subjects
#     named. .mintswarm/job/verdict-rerun-STAGE holds KEY and the sha256 of the document that
#     lacked them, so the same document asks for the same rerun, and another one at KEY has used
#     the rerun up;
#   - any other refusal passes through, with nothing kept and no note written.
# It removes the directory MSW_VERDICT_TMP, which holds its caller's inputs, after the check.
msw_route_verdict() {
    local issue="$1" slug="$2" stage="$3" document="$4" key="$5" err status=0 code message n returned="" sha note
    shift 5
    err="$(mktemp)"
    python3 -I "$(msw_helper preconditions.py)" verdicts "$@" 2>"$err" || status=$?
    code="$(sed -n 's/^refused: //p' "$err" | head -1)"
    message="$(grep -v '^refused: ' "$err" || true)"
    rm -rf "$err" "${MSW_VERDICT_TMP:?}"
    [ "$status" -ne 0 ] || return 0
    sha="$(msw_sha256 "$document")"
    case "$code" in
    unsafe-verdict)
        n="$(msw_newest_return "$issue" "$slug" "$stage")"
        if [ "$n" != 0 ]; then
            returned="$(msw_return_field "$(msw_returns_dir "$issue" "$slug")/$stage-$n" sha256)" || exit 2
        fi
        if [ "$returned" = "$sha" ]; then
            msw_fail "return $n ($stage) was answered, but $document is still the document that made it: run the judge again"
        fi
        if [ "$n" -ge "$MSW_RETURN_LIMIT" ]; then
            printf 'returned by the judge %s times already (%s): the work goes to a person\n%s\n' "$n" "$stage" "$message"
            return 0
        fi
        msw_keep_return "$issue" "$slug" "$stage" "$document" "$key" "$((n + 1))"
        msw_refuse_open_return "$issue" "$slug" "$stage"
        msw_fail "return $((n + 1)) ($stage) is kept but not open"
        ;;
    missing-verdict)
        note="$(msw_job_dir "$issue" "$slug")/verdict-rerun-$stage"
        if [ -f "$note" ] && [ "$(cut -d' ' -f1 "$note")" = "$key" ] && [ "$(cut -d' ' -f2 "$note")" != "$sha" ]; then
            printf 'verdict still missing after the rerun of the judge (%s): the work goes to a person\n%s\n' "$stage" "$message"
            return 0
        fi
        printf '%s %s\n' "$key" "$sha" >"$note"
        msw_refuse missing-verdict "$message; run the judge once more, naming these subjects in its dispatch"
        ;;
    *) msw_refuse "${code:-unreadable-input}" "${message:-preconditions.py exited $status}" ;;
    esac
}

# msw_plan_policy ISSUE SLUG BASE DIR: writes the policy a plan's safety verdicts are checked against:
# DIR/gates, the gates at the job base BASE as JSON, which name the files whose edits are gate changes;
# and, one entry per line, DIR/experimental, the experimental folders at BASE, and
# DIR/protected, the protected globs at BASE. A base from before the key
# pipeline.landing.protected_paths has no such globs, so those of the work branch's config count
# then. Only an absent key falls back: a config that does not read, or whose sections or list have
# another shape, refuses unreadable-input.
msw_plan_policy() {
    local config absent globs at="the job base $3"
    absent='tag == "!!map" and ((has("pipeline") | not) or ((.pipeline | tag) == "!!map" and
        ((.pipeline | has("landing") | not) or ((.pipeline.landing | tag) == "!!map" and
        (.pipeline.landing | has("protected_paths") | not)))))'
    globs='(.pipeline.landing.protected_paths | tag) == "!!seq" and
        (.pipeline.landing.protected_paths | all_c(tag == "!!str"))'
    config="$(git -C "$(msw_worktree "$1" "$2")" show "$3:.mintswarm/config.yaml")" || msw_fail "no config at the job base"
    yq '.pipeline.experimental_folders // [] | .[]' <<<"$config" >"$4/experimental" ||
        msw_refuse unreadable-input "cannot read the experimental folders of the config at $at"
    yq -o=json '.pipeline.gates // {}' <<<"$config" >"$4/gates" ||
        msw_refuse unreadable-input "cannot read the gates of the config at $at"
    if [ "$(yq "$absent" <<<"$config" || true)" = true ]; then
        msw_setup
        at="origin/$MSW_WORK_BRANCH"
        config="$(git -C "$MSW_ROOT" show "$at:.mintswarm/config.yaml")" || msw_fail "no config at $at"
    fi
    [ "$(yq "$globs" <<<"$config" || true)" = true ] ||
        msw_refuse unreadable-input "the config at $at holds no usable list pipeline.landing.protected_paths"
    yq '.pipeline.landing.protected_paths[]' <<<"$config" >"$4/protected" ||
        msw_refuse unreadable-input "cannot read the protected globs of the config at $at"
}

# msw_plan_verdicts ISSUE SLUG: msw_route_verdict on the plan, with the decision record and the
# assessment plan_decide saved and the policy msw_plan_policy reads.
msw_plan_verdicts() {
    local job base plan
    job="$(msw_job_dir "$1" "$2")"
    base="$(msw_job_base "$job")"
    plan="$job/inputs/artefacts/plan.md"
    MSW_VERDICT_TMP="$(mktemp -d)"
    msw_plan_policy "$1" "$2" "$base" "$MSW_VERDICT_TMP"
    msw_route_verdict "$1" "$2" plan "$job/outputs/assessment.md" "$(msw_sha256 "$plan")" \
        --record "$job/outputs/decision.json" --plan "$plan" --assessment "$job/outputs/assessment.md" \
        --base "$base" --protected "$MSW_VERDICT_TMP/protected" --gates "$MSW_VERDICT_TMP/gates" \
        --experimental "$MSW_VERDICT_TMP/experimental"
}

# msw_decomposition_verdicts ISSUE SLUG: msw_route_verdict on the decomposition, with the assessment
# judged-decomposition.sh saved.
msw_decomposition_verdicts() {
    local job decomposition
    job="$(msw_job_dir "$1" "$2")"
    decomposition="$job/inputs/artefacts/decomposition.md"
    MSW_VERDICT_TMP="$(mktemp -d)"
    msw_route_verdict "$1" "$2" decomposition "$job/outputs/assessment.md" "$(msw_sha256 "$decomposition")" \
        --decomposition "$decomposition" --assessment "$job/outputs/assessment.md"
}

# msw_landing_verdicts ISSUE SLUG: msw_route_verdict on the landing, with outputs/landing.json bound
# to outputs/landing.md and the head of landing-head, the policy of the work branch's config, as
# the keeper reads it, and the paths changed up to that head.
msw_landing_verdicts() {
    local job head base config
    msw_setup
    job="$(msw_job_dir "$1" "$2")"
    head="$(cat "$job/landing-head")"
    config="$(git -C "$MSW_ROOT" show "origin/$MSW_WORK_BRANCH:.mintswarm/config.yaml")" ||
        msw_fail "no config at origin/$MSW_WORK_BRANCH"
    base="$(git -C "$MSW_ROOT" merge-base "origin/$MSW_WORK_BRANCH" "$head")" ||
        msw_fail "no merge base of origin/$MSW_WORK_BRANCH and $head"
    MSW_VERDICT_TMP="$(mktemp -d)"
    yq '.pipeline.landing.protected_paths // [] | .[]' <<<"$config" >"$MSW_VERDICT_TMP/protected"
    yq '.pipeline.experimental_folders // [] | .[]' <<<"$config" >"$MSW_VERDICT_TMP/experimental"
    yq '.pipeline.landing.waived_hard_triggers // [] | .[]' <<<"$config" >"$MSW_VERDICT_TMP/waived"
    msw_changed_paths "$base" "$head" >"$MSW_VERDICT_TMP/paths" || msw_fail "cannot read the paths changed up to $head"
    msw_route_verdict "$1" "$2" landing "$job/outputs/landing.md" "$head" \
        --record "$job/outputs/landing.json" --landing "$job/outputs/landing.md" --head "$head" \
        --paths "$MSW_VERDICT_TMP/paths" --protected "$MSW_VERDICT_TMP/protected" --waived "$MSW_VERDICT_TMP/waived" \
        --experimental "$MSW_VERDICT_TMP/experimental"
}

# msw_answer_return ISSUE SLUG ADDRESS: after an address round, keeps its saved document ADDRESS as
# address.md in the open landing return when it answers every returned entry, the unsafe safety
# verdicts, then the `not_followed` steer verdicts, as S1, S2, … through both lists in the document's order, `fixed` or `disputed`; otherwise it says that the return is still open. Then it
# lays the returns out again, so a rerun ends in the same state. Nothing without an open return.
msw_answer_return() {
    local kept tmp n open
    msw_lay_returns "$1" "$2" landing
    [ -n "$MSW_OPEN_RETURN" ] || return 0
    n="$MSW_OPEN_RETURN"
    kept="$(msw_returns_dir "$1" "$2")/landing-$n"
    tmp="$(mktemp -d)"
    if (cd "$MSW_ROOT" && msw_tool --head "origin/$(msw_work_branch)" frontmatter show "$kept/landing.md") >"$tmp/judged.json" &&
        (cd "$MSW_ROOT" && msw_tool --head "origin/$(msw_work_branch)" frontmatter show "$3") >"$tmp/address.json"; then
        open="$(jq -rn --slurpfile judged "$tmp/judged.json" --slurpfile address "$tmp/address.json" '
            [($judged[0].safety_verdicts[]? | select(.result == "unsafe")),
                ($judged[0].steer_verdicts[]? | select(.result == "not_followed"))] | [range(length) | "S\(. + 1)"]
            - [$address[0].responses[]? | select(.response == "fixed" or .response == "disputed") | .finding]
            | join(", ")')" || open="all"
    else
        open="all, as a frontmatter does not read"
    fi
    rm -rf "$tmp"
    if [ -n "$open" ]; then
        echo "return $n (landing) is still open: $3 does not answer its returned entries ($open)"
        return 0
    fi
    cp "$3" "$kept/.address.md"
    mv "$kept/.address.md" "$kept/address.md"
    msw_lay_returns "$1" "$2" landing
    echo "return $n (landing) is answered"
}

# msw_abs PATH: PATH made absolute against the shell's directory.
msw_abs() {
    case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$(pwd)" "$1" ;;
    esac
}
