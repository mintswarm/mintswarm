#!/usr/bin/env bash
# The approval path against real GitHub, on a scratch issue it files and closes itself.
#
#   MSW_LIVE_PERSON_TOKEN=<token> approval-live-check.sh [OWNER/NAME]
#
# Run from the checkout under test (the PR head), in the repository named (default $MSW_REPO,
# else mintswarm/mintswarm). MSW_LIVE_PERSON_TOKEN is the operator's own token, a person with
# write access: it files the scratch issue and posts the approve command. The bee and keeper
# tokens are minted here from their App configs (common.sh), and the bee and keeper logins are read
# from `preconditions.py identities`. Nothing needs setting up beforehand.
#
# 1. Lints: `make -f Makefile cargo-clippy -- -p mintswarm-core --tests --features
#    mintswarm-core/live-github,mintswarm-core/pg-tests`, warnings denied, the one lint that covers
#    crates/core/tests/approvals_live.rs; any finding stops the run before GitHub is touched.
# 2. Files a scratch issue as the person with the `mintswarm` label, which tracker.ingest trusts,
#    and sets msw-state to `awaiting approval` as the bee with `tool field`, its state_changed facts
#    going to a fact journal of its own (MINTSWARM_JOURNAL, a temporary directory).
# 3. Uploads the fixture plan with CRLF line endings and the fixture analysis without its final
#    newline, each a canonical body C with a line naming the run, under names unique to the run,
#    and publishes the fixture decision with publish.sh; each entry binds C's sha256. Posts a
#    shadow record and the fixture package with those entries, numbers and links as the bee, then
#    the fixture command with the run line as the person.
# 4. Runs approvals_live.rs through cargo-nextest with both features: `evaluate` on the GitHub
#    tracker, as the keeper, into a harness Postgres.
# 5. Runs `tool approval-record` on the package and approve comment as GitHub serves them, and
#    compares its stdout with the record the plane posted, byte for byte.
# 6. Runs watch-plan-approvals.py on the issue, which must print no set-back and no hand-set line.
#
# Last, on success or failure, it sets msw-state back to none, removes the mintswarm label, closes
# the issue as not planned with a comment naming the run, removes its journal, and prints a summary
# of every check with the artefact and record URLs. Exits 0 when every check passed, 1 otherwise.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=common.sh
. "$here/common.sh"
root="$(git -C "$here" rev-parse --show-toplevel)"
cd "$root"
MSW_REPO="${1:-$MSW_REPO}"
export MSW_REPO
person="${MSW_LIVE_PERSON_TOKEN:?set MSW_LIVE_PERSON_TOKEN to your own token, with write access}"
fixtures="$root/crates/rules/tests/fixtures/approval-record"
run="live-$(date -u +%Y%m%dT%H%M%SZ)-$$"
summary=()
issue=""
failed=0
work="$(mktemp -d)"
journal="$(mktemp -d)"
export MINTSWARM_JOURNAL="$journal"

note() { summary+=("$1"); printf '%s\n' "$1" >&2; }
fail() { note "FAIL $1"; failed=1; exit 1; }
as_person() { GH_TOKEN="$person" GH_HOST=github.com GH_REPO="$MSW_REPO" gh "$@"; }

finish() {
    local status=$?
    if [ -n "$issue" ]; then
        MSW_TOKEN="$bee_token" "$bin" tool field --worktree "$root" state set none --issue "$issue" \
            --base "$base" --repo "$MSW_REPO" >/dev/null 2>&1 || note "cleanup: msw-state was not set back to none"
        as_person api -X DELETE "repos/{owner}/{repo}/issues/$issue/labels/mintswarm" >/dev/null 2>&1 ||
            note "cleanup: the mintswarm label was not removed"
        as_person api -X POST "repos/{owner}/{repo}/issues/$issue/comments" -f body="Live check $run done; closing." \
            >/dev/null 2>&1 || note "cleanup: the closing comment was not posted"
        as_person api -X PATCH "repos/{owner}/{repo}/issues/$issue" -f state=closed -f state_reason=not_planned \
            >/dev/null 2>&1 || note "cleanup: the issue was not closed"
    fi
    rm -rf "$work" "$journal"
    [ "$status" -eq 0 ] && [ "$failed" -eq 0 ] || status=1
    printf '\n## Live check %s\n\n' "$run"
    printf -- '- %s\n' "${summary[@]}"
    exit "$status"
}
bee_token="" bin="" base=""
trap finish EXIT

# 1. The lint that covers approvals_live.rs.
make -f Makefile cargo-clippy -- -p mintswarm-core --tests \
    --features mintswarm-core/live-github,mintswarm-core/pg-tests >"$work/clippy.log" 2>&1 ||
    { tail -40 "$work/clippy.log" >&2; fail "clippy on approvals_live.rs under live-github and pg-tests"; }
note "ok clippy on approvals_live.rs under live-github and pg-tests"

make -f Makefile cargo-build -- -p mintswarm-runner >"$work/build.log" 2>&1 ||
    { tail -40 "$work/build.log" >&2; fail "the runner builds"; }
bin="$root/build/target/debug/mintswarm-runner"
export MSW_RUST_BIN="$bin"
base="$(git rev-parse HEAD)"

identities="$(python3 -I "$root/.claude/skills/msw-judged-land/preconditions.py" identities)" ||
    fail "preconditions.py identities"
bee="$(sed -n 1p <<<"$identities")" keeper="$(sed -n 2p <<<"$identities")"
bee_token="$(unset MSW_TOKEN; msw_token '{"issues":"write"}')" || fail "a bee token is minted"
msw_app_profile keeper || fail "the keeper's config"
keeper_token="$(unset MSW_TOKEN; export MSW_APP_CONFIG="$MSW_PROFILE_CONFIG"; msw_token '{"issues":"write","metadata":"read"}')" ||
    fail "a keeper token is minted"
person_login="$(as_person api user --jq .login)" || fail "the person's token reads its login"

# 2. The scratch issue, trusted and awaiting approval.
issue="$(as_person api -X POST "repos/{owner}/{repo}/issues" -f title="Approval live check $run" \
    -f body="A scratch issue for the approval live check $run; it closes itself." -f 'labels[]=mintswarm' --jq .number)" ||
    fail "the scratch issue is filed"
note "scratch issue https://github.com/$MSW_REPO/issues/$issue"
MSW_TOKEN="$bee_token" "$bin" tool field --worktree "$root" state set "awaiting approval" --issue "$issue" \
    --base "$base" --repo "$MSW_REPO" >/dev/null || fail "msw-state is set to awaiting approval"

# 3. The artefacts, each a canonical body C with the run line, and their entries.
python3 -I - "$fixtures" "$work" "$run" <<'EOF'
import sys
from pathlib import Path

fixtures, work, run = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
for name in ("plan", "analysis"):
    text = (fixtures / f"{name}.md").read_text().rstrip("\r\n") + f"\n\nLive run {run}.\n"
    (work / f"{name}.c").write_text(text)
plan = (work / "plan.c").read_text()
(work / "plan.upload").write_bytes(plan.replace("\n", "\r\n").encode())
(work / "analysis.upload").write_bytes((work / "analysis.c").read_text().rstrip("\n").encode())
EOF
upload() {  # upload KIND: the upload variant under a name unique to the run; prints its number
    local name="$1 $run"
    python3 -I -c 'import json, sys; json.dump({"name": sys.argv[1], "body": open(sys.argv[2], "rb").read().decode()}, open(sys.argv[3], "w"))' \
        "$name" "$work/$1.upload" "$work/$1.json"
    MSW_TOKEN="$bee_token" "$here/bot-gh.sh" api -X POST "repos/{owner}/{repo}/issues/$issue/artifacts" --input "$work/$1.json" >/dev/null ||
        return 1
    MSW_TOKEN="$bee_token" "$here/bot-gh.sh" api "repos/{owner}/{repo}/issues/$issue/artifacts" >"$work/list.json" || return 1
    python3 -I -c '
import json, sys
items = json.load(open(sys.argv[1]))
items = items.get("artifacts", items) if isinstance(items, dict) else items
found = [a["number"] for a in items if a.get("name") == sys.argv[2]]
if len(found) != 1:
    sys.exit(f"{len(found)} artefacts are named {sys.argv[2]!r}")
print(found[0])
' "$work/list.json" "$name"
}
sha_of() { shasum -a 256 "$1" | cut -c1-64; }
plan_number="$(upload plan)" || fail "the plan is uploaded with CRLF line endings"
analysis_number="$(upload analysis)" || fail "the analysis is uploaded without its final newline"
plan_sha="$(sha_of "$work/plan.c")" analysis_sha="$(sha_of "$work/analysis.c")"
decision_line="$(MSW_TOKEN="$bee_token" "$here/publish.sh" --issue "$issue" --kind decision --file "$fixtures/decision.json")" ||
    fail "the decision is published"
decision_sha="$(cut -d' ' -f2 <<<"$decision_line")" decision_number="$(cut -d' ' -f3 <<<"$decision_line")"
note "plan artefact $plan_number, analysis artefact $analysis_number, decision artefact $(cut -d' ' -f4 <<<"$decision_line")"

post() {  # post TOKEN FILE: posts FILE as a comment with TOKEN; prints its id and html_url
    MSW_TOKEN="$1" "$here/bot-gh.sh" api -X POST "repos/{owner}/{repo}/issues/$issue/comments" -F "body=@$2" \
        --jq '"\(.id) \(.html_url)"'
}
printf '## Shadow record\n\n- **Maintainer decision:** pending\n' >"$work/shadow.md"
shadow="$(post "$bee_token" "$work/shadow.md")" || fail "the shadow record is posted"
python3 -I - "$fixtures/package.md" "$work/package.md" "$MSW_REPO" "$issue" "${shadow#* }" \
    "$plan_sha" "$plan_number" "$analysis_sha" "$analysis_number" "$decision_sha" "$decision_number" <<'EOF'
import re
import sys

src, out, repo, issue, shadow, plan, pn, analysis, an, decision, dn = sys.argv[1:]
text = open(src).read()
lines = text.split("\n")
lines[1] = f"Plan sha256: {plan}"
text = "\n".join(lines)
text = re.sub(
    r"<!-- mintswarm: bindings\n.*?\n-->",
    f"<!-- mintswarm: bindings\nplan {plan} {pn}\nanalysis {analysis} {an}\ndecision {decision} {dn}\n-->",
    text,
    flags=re.S,
)
text = text.replace("https://github.com/o/r/issues/7/artifacts/2", f"https://github.com/{repo}/issues/{issue}/artifacts/{pn}")
text = text.replace("https://github.com/o/r/issues/7/artifacts/3", f"https://github.com/{repo}/issues/{issue}/artifacts/{dn}")
text = text.replace("https://github.com/o/r/issues/7#issuecomment-69", shadow)
open(out, "w").write(text)
EOF
package="$(post "$bee_token" "$work/package.md")" || fail "the package is posted"
{ cat "$fixtures/command.md"; printf '\nLive run %s.\n' "$run"; } >"$work/command.md"
command="$(as_person api -X POST "repos/{owner}/{repo}/issues/$issue/comments" \
    -F "body=@$work/command.md" --jq '"\(.id) \(.html_url)"')" || fail "the approve command is posted"
note "package ${package#* }, command ${command#* }"

# 4. The plane's evaluation, on real GitHub, into a harness Postgres.
MSW_LIVE_REPO="$MSW_REPO" MSW_LIVE_ISSUE="$issue" MSW_LIVE_KEEPER_TOKEN="$keeper_token" MSW_LIVE_KEEPER="$keeper" \
    MSW_LIVE_BEE="$bee" MSW_LIVE_CONFIG="$root/.mintswarm/config.yaml" \
    make -f Makefile cargo-nextest -- -p mintswarm-core --features mintswarm-core/live-github,mintswarm-core/pg-tests \
    --test approvals_live --no-capture >"$work/live.log" 2>&1 || {
    while IFS= read -r line; do note "$line"; done < <(grep '^live: ' "$work/live.log")
    tail -60 "$work/live.log" >&2
    fail "approvals_live.rs"
}
while IFS= read -r line; do note "ok ${line#live: }"; done < <(grep '^live: ' "$work/live.log")

# 5. The tool's record, from the comments as GitHub serves them, against the plane's.
MSW_TOKEN="$bee_token" "$here/bot-gh.sh" api --paginate --slurp "repos/{owner}/{repo}/issues/$issue/comments?per_page=100" \
    >"$work/comments.json" || fail "the issue's comments read"
python3 -I - "$work/comments.json" "$work" "${package%% *}" "${command%% *}" "$keeper" <<'EOF'
import json
import sys
from pathlib import Path

pages, work, package, command, keeper = sys.argv[1], Path(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
items = [c for page in json.load(open(pages)) for c in page]
by_id = {c["id"]: c for c in items}
(work / "package.served").write_bytes(by_id[package]["body"].encode())
(work / "command.served").write_bytes(by_id[command]["body"].encode())
(work / "command.time").write_text(by_id[command]["created_at"])
records = [c for c in items if c["user"]["login"] == keeper and c["body"].startswith("<!-- mintswarm: plan approved -->")]
if len(records) != 1:
    sys.exit(f"{len(records)} keeper records on the issue")
(work / "record.served").write_bytes(records[0]["body"].encode())
(work / "record.url").write_text(records[0]["html_url"])
EOF
[ -f "$work/record.served" ] || fail "one keeper record is on the issue"
note "record $(cat "$work/record.url")"
MSW_TOKEN="$bee_token" "$bin" tool approval-record --repo "$MSW_REPO" --issue "$issue" --package "$work/package.served" \
    --package-url "${package#* }" --ruling approved --approver "$person_login" --time "$(cat "$work/command.time")" \
    --answer "${command%% *}" --command "$work/command.served" >"$work/record.tool" ||
    fail "tool approval-record prints a record"
cmp -s "$work/record.tool" "$work/record.served" || {
    diff "$work/record.tool" "$work/record.served" >&2 || true
    fail "tool approval-record prints the plane's record byte for byte"
}
note "ok tool approval-record prints the plane's record byte for byte"

# 6. The watcher reads the plane's record as the keeper's plan approved record.
watch="$(python3 -I "$here/watch-plan-approvals.py" "$issue" --base "$base")" || fail "watch-plan-approvals.py runs"
if grep -Eq "^(set-back|hand-set) #$issue " <<<"$watch"; then
    printf '%s\n' "$watch" >&2
    fail "watch-plan-approvals.py lets plan approved stand on the plane's record"
fi
note "ok watch-plan-approvals.py lets plan approved stand on the plane's record"
