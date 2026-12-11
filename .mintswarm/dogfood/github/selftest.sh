#!/usr/bin/env bash
# Offline self-test of the bee's tooling in this directory.
#
#   selftest.sh
#
# Runs in a fresh mktemp -d sandbox with HOME, TMPDIR, XDG_RUNTIME_DIR and
# MSW_APP_CONFIG inside it, and PATH starting with stubs for security, secret-tool,
# pass, systemd-creds, uname, curl and gh that record their argv and stdin. It
# aborts before any check unless those commands resolve to the stubs, so no real
# key store and not GitHub are ever reached. The key store settings
# (MSW_KEY_STORE, DBUS_SESSION_BUS_ADDRESS, PASSWORD_STORE_DIR, GNUPGHOME,
# CREDENTIALS_DIRECTORY) are unset. uname -s answers $MSW_STUB_UNAME, Darwin by
# default. git runs without the system config, against repositories and a bare
# "remote" inside the sandbox.
#
# Checks: shellcheck and py_compile; render-agents-selftest.py, the stage
# renderer's fragments on fixture trees; project-setup.py, the work branch's one
# reader, on the shared project-setup.json cases the Rust loader also runs; the
# per-role table and the login and e-mail derived from a role's config, with
# their failures; the manifests; App
# creation with store-credentials.sh create, whose listener is driven over
# 127.0.0.1 (matching and wrong states, loopback only, the timeout, a client that
# trickles bytes, a held port) with the conversion and the bot user answered by
# the curl stub; create envoy, which writes the key-less config and touches no
# key store, and create ROLE --manifests DIR, which reads an adopting project's
# DIR/ROLE.json and writes under ~/.config/mintswarm/OWNER/NAME/; recording the bot user id with bot-id; writing the envoy's
# config with store-credentials.sh envoy, from the App's public record or a
# private App's 404 answered by the curl stub, the arguments it then needs, its
# refusals, and no key store touched;
# the JWT and the installation token; key rotation for both Apps, with no
# per-use confirmation; every key store backend (selection, round trips, put
# --confirm, the file backend's modes and refusals, rotate and jwt through
# each); the bot identity include; push.sh pushes and refusals; the inline
# credential helper; bot-gh.sh; keeper-gh.sh, which always mints the keeper's
# token and refuses the bee's config; reviewer resolution; assignment and release of
# approvers; re-classification of a split issue, read from the analysis
# frontmatter, and the parent check before children are filed; landing a PR as the keeper with land.py, on the keeper's
# approval steer (a bee one never counts) or, for a glossary PR, a person's or
# the keeper's plan or design record as its source, run inside a
# sandbox repository whose config at --base gives merge.apps, and each of its
# refusals; an App rename that is only a slug edit in the sandbox configs; msw-state.py in field and labels mode (exact bodies, no-op re-runs,
# unavailable fields, ignored writes, a single label swapped in one PUT, label
# names in any case) and the issue status it maps to (reset after GitHub moves
# it, none and status: off leave it alone); field ids resolved by name into the
# per-account cache (learnt from an issue, a recreated field, a refused stale id,
# a renamed field, a failure that keeps the cache, fields resolve, the account
# key); its verdict mode for plan, decomp and pr; its short-title mode (the
# analysis frontmatter's short_title, written only when the field or label is
# empty, and the case-keeping fallback and sanitising rule); and the README's
# msw-state section against tracker.state.options, whose checks run the shared
# tracker-state.json cases as the Rust loader does; push.sh, land.py,
# assign-approvers.py, common.sh and watch-plan-approvals.py run from a copy of
# this directory whose project setup names acme/widgets and the work branch
# develop; and a grep that no tool, gate or product source names master or
# main as the factory's branch (skip without a git repository or crates/, as in
# the Linux check, and the shared cases skip without crates/); publish.sh, the one
# artefact publisher, against a fake runner given as MSW_RUST_BIN that logs its
# argv and whether MSW_TOKEN is set (each form passed through, the binding line
# and a read-back mismatch's exit 1 passed through, bad arguments refused with
# exit 2 before the runner or a mint) and, without MSW_RUST_BIN, a stub
# runner-at-base.sh run from the repository root of a copied tree for the
# mint and the tool, README.md's requirement that every
# artefact goes through it, and a scoped check that no publish call in the
# skills or this directory, no jq artefact selector and no runner source
# outside tests names an artefact by a retired
# literal or writes one outside tool/artefact.rs (skipped without crates/runner
# or .claude/skills). Secrets and the
# manifest code must appear in no recorded argv, nothing may be left in TMPDIR, each create
# adds only its own App's config to HOME, and .git/config stays byte-identical
# across pushes. Every background process runs in its own process group, every
# wait is bounded, and any group still there is killed on exit. Waits on a
# condition give up after 60 seconds, enough for a fully loaded machine, and the
# only elapsed-time bounds are the trickle case and the locked keyring (21
# seconds). The trickle client must connect within create's 5-second timeout and
# be dropped within 9 seconds of connecting, below the listener's 10-second
# per-request bound; it is started before create and connects as soon as the
# listening line appears, and a run in which the listener was gone first is
# repeated, at most 3 attempts.
#
# The facts land.py and watch-plan-approvals.py record go through the seam
# (../README.md, "Running a ported tool"): MSW_RUST_BIN is a fake runner that
# logs each call as a JSON line, its argv and whether MSW_TOKEN was set, and can
# be made to fail its Nth call, and MINTSWARM_JOURNAL a sandbox directory. With
# MSW_IMPL=rust and MSW_RUST_BIN the path of a mintswarm-runner binary, the
# fact cases also pass fact request, fact decision and plain fact append to that
# binary, after seeding the journal with real stage_run_started and
# confidence_scored lines, and read each journal line's eventName and attribute
# keys; root and append --issue, which read the tracker, stay faked. The other
# cases run as without MSW_IMPL.
#
# msw-state.py short-title read and set, through reclassify.py, read the
# analysis frontmatter through mintswarm-runner tool frontmatter show. They get
# MSW_RUST_BIN, when it names an executable file, per call as the frontmatter
# runner, kept apart from the fake fact runner; the analyses in their cases hold
# no data section in the prose. Without one, as in the Linux check, those cases
# print one skip line each and the other cases still run.
#
# Prints one line per check and exits 0 only if every check passed.
# Needs shellcheck, jq, yq, openssl, python3 and git.
#
# shellcheck disable=SC2016,SC2329,SC2030,SC2031,SC2012
# SC2016: sh -c '...' scripts take their values as positional parameters.
# SC2012: ls -ld and ls -A list sandbox paths the test created, for their modes and names.
# SC2329: check functions are invoked through check and refuses.
# SC2030, SC2031: subshells that source common.sh change variables on purpose.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
frontmatter_runner=""   # the mintswarm-runner msw-state.py reads frontmatter with (through reclassify.py), when given
if [ -n "${MSW_RUST_BIN:-}" ] && [ -f "$MSW_RUST_BIN" ] && [ -x "$MSW_RUST_BIN" ]; then
  frontmatter_runner="$(cd "$(dirname "$MSW_RUST_BIN")" && pwd)/$(basename "$MSW_RUST_BIN")"
fi
case "${MSW_IMPL:-}" in
  "") real_runner="" ;;
  rust)
    [ -x "${MSW_RUST_BIN:-}" ] || { echo "selftest: MSW_IMPL=rust needs MSW_RUST_BIN, a mintswarm-runner binary" >&2; exit 2; }
    real_runner="$(cd "$(dirname "$MSW_RUST_BIN")" && pwd)/$(basename "$MSW_RUST_BIN")" ;;
  *) echo "selftest: MSW_IMPL must be unset, empty or rust" >&2; exit 2 ;;
esac
unset MSW_RUST_BIN MINTSWARM_JOURNAL MSW_FAKE_FACT_FAIL MSW_FAKE_FACT_REAL
sandbox="$(mktemp -d "${TMPDIR:-/tmp}/msw-selftest.XXXXXX")"
sandbox="$(cd "$sandbox" && pwd -P)"
bg_groups=""   # process groups started in the background, killed on exit if still there
cleanup() {
  local g
  for g in $bg_groups; do kill -TERM -- "-$g" 2>/dev/null || true; done
  rm -rf "$sandbox"
}
trap cleanup EXIT
trap 'printf "selftest: setup failed at line %s\n" "$LINENO" >&2' ERR

unset MSW_REPO MSW_TOKEN MSW_PUSH_URL GH_TOKEN GITHUB_TOKEN GH_ENTERPRISE_TOKEN GITHUB_ENTERPRISE_TOKEN \
      GH_REPO GH_HOST GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_COMMON_DIR \
      GIT_AUTHOR_NAME GIT_AUTHOR_EMAIL GIT_AUTHOR_DATE GIT_COMMITTER_NAME GIT_COMMITTER_EMAIL \
      GIT_COMMITTER_DATE GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GIT_CONFIG_GLOBAL GIT_CONFIG \
      GIT_ASKPASS SSH_ASKPASS GIT_SSL_NO_VERIFY GIT_SSL_CAINFO GIT_SSL_CAPATH \
      MSW_KEY_STORE DBUS_SESSION_BUS_ADDRESS PASSWORD_STORE_DIR GNUPGHOME CREDENTIALS_DIRECTORY \
      MSW_STUB_UNAME MSW_STUB_SYSTEMD_VERSION MSW_STUB_SECRET_TOOL_HANG MSW_KEY_STORE_TIMEOUT \
      MSW_KEEPER_CONFIG MSW_MANIFEST_TIMEOUT MSW_STUB_CONV_SLUG MSW_STUB_CONV_OWNER MSW_STUB_CONV_MANIFEST MSW_STUB_CURL_FAIL \
      MSW_STUB_BOT_LOGIN MSW_STUB_BOT_TYPE MSW_STUB_BOT_ID MSW_STUB_BOT_FAIL \
      MSW_ENVOY_CONFIG MSW_STUB_APP_PUBLIC MSW_STUB_APP_ID MSW_STUB_APP_SLUG MSW_STUB_APP_CLIENT_ID \
      MSW_STUB_SECURITY_READ_FAIL MSW_STUB_SECURITY_WRITE_FAIL MSW_LAND_RETRY_DELAY
export HOME="$sandbox/home"
export TMPDIR="$sandbox/tmp"
export XDG_RUNTIME_DIR="$sandbox/run"
export MSW_APP_CONFIG="$HOME/.config/mintswarm/bee-app.json"
export MSW_STUB_STATE="$sandbox/stub-state"
export MSW_FIELD_CACHE="$sandbox/field-cache/issue-fields.json"
export GIT_CONFIG_NOSYSTEM=1
export GIT_TERMINAL_PROMPT=0
stubs="$sandbox/stubs"
keys="$sandbox/keys"
mkdir -p "$HOME" "$TMPDIR" "$XDG_RUNTIME_DIR" "$MSW_STUB_STATE" "$stubs" "$keys"

DUMMY=ghs_SelfTestDummyToken0123456789abcdefABCDEF
MINTED=ghs_SelfTestMintedToken9876543210fedcbaFEDCBA
CLIENT_ID=Iv23liSelfTest0001
CODE=selftestcode
BOT="mintswarm-dev-bee[bot]|359856778+mintswarm-dev-bee[bot]@users.noreply.github.com"
BOT_IDENT="$BOT|$BOT"
MAINT="Maintainer|maintainer@example.com"
export MSW_STUB_MINTED="$MINTED" MSW_STUB_CLIENT_ID="$CLIENT_ID" MSW_STUB_CODE="$CODE"

# --- stubs -------------------------------------------------------------------

cat > "$stubs/stublib.py" <<'EOF'
import json, os, sys

STATE = os.environ["MSW_STUB_STATE"]


def record(cmd, argv):
    with open(os.path.join(STATE, "argv.log"), "a") as f:
        f.write(json.dumps({"cmd": cmd, "argv": argv}) + "\n")


def record_stdin(cmd, data):
    with open(os.path.join(STATE, "stdin-" + cmd + ".log"), "a") as f:
        f.write(data + "\n--\n")


def opt(argv, flag):
    for i, a in enumerate(argv[:-1]):
        if a == flag:
            return argv[i + 1]
    return None
EOF

cat > "$stubs/security" <<'EOF'
#!/usr/bin/env python3
# Stub of macOS security: a keychain kept in a JSON file in the stub state.
import json, os, shlex, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import STATE, record, record_stdin, opt

argv = sys.argv[1:]
record("security", argv)
path = os.path.join(STATE, "keychain.json")
kc = json.load(open(path)) if os.path.exists(path) else {}

if argv == ["-i"]:
    data = sys.stdin.read()
    record_stdin("security", data)
    if os.environ.get("MSW_STUB_SECURITY_WRITE_FAIL"):
        # As when the keychain refuses the write.
        print("security: SecKeychainItemCreateFromContent: Write permissions error.", file=sys.stderr)
        sys.exit(1)
    for line in data.splitlines():
        words = shlex.split(line)
        if not words:
            continue
        if words[0] != "add-generic-password":
            sys.exit(1)
        s, a, w = opt(words, "-s"), opt(words, "-a"), opt(words, "-w")
        if not (s and a and w):
            sys.exit(1)
        if "-U" not in words and s + "/" + a in kc:
            # As the real one: without -U an existing item is not replaced.
            print("security: The specified item already exists in the keychain.", file=sys.stderr)
            sys.exit(45)
        kc[s + "/" + a] = w
    json.dump(kc, open(path, "w"))
    sys.exit(0)

if argv and argv[0] in ("find-generic-password", "delete-generic-password"):
    key = (opt(argv, "-s") or "") + "/" + (opt(argv, "-a") or "")
    if key not in kc:
        print("security: The specified item could not be found in the keychain.", file=sys.stderr)
        sys.exit(44)
    if argv[0] == "delete-generic-password":
        del kc[key]
        json.dump(kc, open(path, "w"))
        sys.exit(0)
    if "-w" in argv and os.environ.get("MSW_STUB_SECURITY_READ_FAIL"):
        # As when the item cannot be read, for example from a locked keychain.
        print("security: User interaction is not allowed.", file=sys.stderr)
        sys.exit(36)
    print(kc[key] if "-w" in argv else 'keychain: "stub"')
    sys.exit(0)

sys.exit(1)
EOF

cat > "$stubs/secret-tool" <<'EOF'
#!/usr/bin/env python3
# Stub of secret-tool (libsecret): store, lookup and clear, kept in a JSON file.
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import STATE, record, record_stdin

argv = sys.argv[1:]
record("secret-tool", argv)
if os.environ.get("MSW_STUB_SECRET_TOOL_HANG"):
    # A locked collection: secret-tool waits for an unlock prompt nobody answers.
    import time
    with open(os.path.join(STATE, "secret-tool.pid"), "w") as f:
        f.write("%d\n" % os.getpid())
    time.sleep(60)
    sys.exit(0)
if not os.environ.get("DBUS_SESSION_BUS_ADDRESS"):
    print("secret-tool: Cannot autolaunch D-Bus without X11 $DISPLAY", file=sys.stderr)
    sys.exit(1)
path = os.path.join(STATE, "secret-service.json")
db = json.load(open(path)) if os.path.exists(path) else {}
cmd, rest = (argv[0], argv[1:]) if argv else ("", [])
labels = [a for a in rest if a.startswith("--label=")]
attrs = [a for a in rest if not a.startswith("--")]
if len(attrs) % 2 or not attrs:
    sys.exit(2)
key = "/".join(attrs)
if cmd == "store" and labels:
    data = sys.stdin.read()
    record_stdin("secret-tool", data)
    db[key] = data
    json.dump(db, open(path, "w"))
elif cmd == "lookup":
    if key not in db:
        sys.exit(1)
    sys.stdout.write(db[key])
elif cmd == "clear":
    db.pop(key, None)
    json.dump(db, open(path, "w"))
else:
    sys.exit(2)
EOF

cat > "$stubs/pass" <<'EOF'
#!/usr/bin/env python3
# Stub of pass: insert -m -f, show and rm -f, kept in a JSON file.
import json, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import STATE, record, record_stdin

argv = sys.argv[1:]
record("pass", argv)
store = os.environ.get("PASSWORD_STORE_DIR") or os.path.join(os.environ["HOME"], ".password-store")
if not os.path.exists(os.path.join(store, ".gpg-id")):
    print("Error: You must run: pass init your-gpg-id", file=sys.stderr)
    sys.exit(1)
path = os.path.join(STATE, "pass.json")
db = json.load(open(path)) if os.path.exists(path) else {}
if argv[:3] == ["insert", "-m", "-f"] and len(argv) == 4:
    print("Enter contents of %s and press Ctrl+D when finished:" % argv[3])
    data = sys.stdin.read()
    record_stdin("pass", data)
    db[argv[3]] = data
elif argv[:1] == ["show"] and len(argv) == 2:
    if argv[1] not in db:
        print("Error: %s is not in the password store." % argv[1], file=sys.stderr)
        sys.exit(1)
    sys.stdout.write(db[argv[1]])
elif argv[:2] == ["rm", "-f"] and len(argv) == 3:
    if argv[2] not in db:
        print("Error: %s is not in the password store." % argv[2], file=sys.stderr)
        sys.exit(1)
    del db[argv[2]]
else:
    sys.exit(1)
json.dump(db, open(path, "w"))
EOF

cat > "$stubs/systemd-creds" <<'EOF'
#!/usr/bin/env python3
# Stub of systemd-creds: --version, and encrypt and decrypt with --name and
# stdin or stdout. The "encrypted" file is a marker line and the reversed value
# in base64, so it holds no plaintext line.
import base64, os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import STATE, record, record_stdin

argv = sys.argv[1:]
record("systemd-creds", argv)
if argv == ["--version"]:
    print("systemd %s (stub)" % os.environ.get("MSW_STUB_SYSTEMD_VERSION", "257"))
    sys.exit(0)
args = [a for a in argv if a != "--user"]
names = [a[len("--name="):] for a in args if a.startswith("--name=")]
args = [a for a in args if not a.startswith("--name=")]
if len(names) != 1 or len(args) != 3:
    sys.exit(2)
marker = "SYSTEMD-CREDS-STUB name=%s user=%s" % (names[0], "--user" in argv)
if args[0] == "encrypt" and args[1] == "-":
    data = sys.stdin.read()
    record_stdin("systemd-creds", data)
    with open(args[2], "w") as f:
        f.write(marker + "\n" + base64.b64encode(data[::-1].encode()).decode() + "\n")
elif args[0] == "decrypt" and args[2] == "-":
    with open(args[1]) as f:
        head, body = f.read().split("\n", 1)
    if head != marker:
        print("systemd-creds: Embedded credential name or scope does not match", file=sys.stderr)
        sys.exit(1)
    sys.stdout.write(base64.b64decode(body.strip()).decode()[::-1])
else:
    sys.exit(2)
EOF

cat > "$stubs/uname" <<'EOF'
#!/usr/bin/env python3
# Stub of uname: -s answers $MSW_STUB_UNAME (Darwin by default); anything else fails.
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import record

record("uname", sys.argv[1:])
if sys.argv[1:] != ["-s"]:
    sys.exit(1)
print(os.environ.get("MSW_STUB_UNAME", "Darwin"))
EOF

cat > "$sandbox/on-tty.py" <<'EOF'
# on-tty.py COMMAND...: run COMMAND with stdout on a pseudo-terminal; print what
# reached the terminal on stdout and exit with COMMAND's status.
import os, subprocess, sys

m, s = os.openpty()
p = subprocess.Popen(sys.argv[1:], stdout=s, stderr=subprocess.PIPE)
os.close(s)
out = b""
while True:
    try:
        chunk = os.read(m, 4096)
    except OSError:
        break
    if not chunk:
        break
    out += chunk
err = p.stderr.read()
rc = p.wait()
sys.stdout.write(out.decode(errors="replace"))
sys.stderr.write(err.decode(errors="replace"))
sys.exit(rc)
EOF

cat > "$stubs/curl" <<'EOF'
#!/usr/bin/env python3
# Stub of curl for the GitHub endpoints mint-token.sh and store-credentials.sh call.
# Headers come on stdin with -H @-; with -K - the stdin is a config whose url line
# gives the URL. The conversion answers slug $MSW_STUB_CONV_SLUG (mintswarm-dev-bee
# by default), owner $MSW_STUB_CONV_OWNER (mintswarm by default), and the permissions and events of the manifest
# named by $MSW_STUB_CONV_MANIFEST, when set. users/SLUG%5Bbot%5D answers the login
# $MSW_STUB_BOT_LOGIN (SLUG[bot] by default), the type $MSW_STUB_BOT_TYPE (Bot) and
# the id $MSW_STUB_BOT_ID (359856778), only when no Authorization header is sent,
# and fails when $MSW_STUB_BOT_FAIL is set. apps/SLUG answers a public App record,
# the id $MSW_STUB_APP_ID (2400002), the slug $MSW_STUB_APP_SLUG (SLUG) and the
# client id $MSW_STUB_APP_CLIENT_ID (Iv23liEnvoyPublic0001), only when
# $MSW_STUB_APP_PUBLIC is set and no Authorization header is sent, on stdin or in
# argv; otherwise it answers 404, as GitHub does for a private App.
import json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import STATE, record, record_stdin, opt

argv = sys.argv[1:]
record("curl", argv)
headers = ""
config = ""
if any(argv[i] == "-H" and argv[i + 1] == "@-" for i in range(len(argv) - 1)):
    headers = sys.stdin.read()
    record_stdin("curl", headers)
if any(argv[i] == "-K" and argv[i + 1] == "-" for i in range(len(argv) - 1)):
    config = sys.stdin.read()
    record_stdin("curl", config)
if os.environ.get("MSW_STUB_CURL_FAIL"):
    sys.exit(22)
urls = [a for a in argv if a.startswith("https://")]
m = re.search(r'^url = "(https://[^"]*)"$', config, re.M)
if m:
    urls.append(m.group(1))
url = urls[-1] if urls else ""
bot_user = re.fullmatch(r"https://api\.github\.com/users/([A-Za-z0-9-]+)%5Bbot%5D", url)
app_record = re.fullmatch(r"https://api\.github\.com/apps/([A-Za-z0-9-]+)", url)
argv_credential = any(a.lower().startswith("authorization") for a in argv)
authed = re.search(r"^Authorization: Bearer [A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$", headers, re.M)

# The Apps are installed on this repository and on acme/widgets, the dev-tools copy's setup.
if url in ("https://api.github.com/repos/mintswarm/mintswarm/installation",
           "https://api.github.com/repos/acme/widgets/installation") and authed:
    print(json.dumps({"id": 4242}))
elif url == "https://api.github.com/app/installations/4242/access_tokens" and authed:
    print(json.dumps({"token": os.environ["MSW_STUB_MINTED"], "expires_at": "2026-11-22T13:00:00Z"}))
elif bot_user and os.environ.get("MSW_STUB_BOT_FAIL"):
    print("curl: (22) The requested URL returned error: 500", file=sys.stderr)
    sys.exit(22)
elif bot_user and not headers and opt(argv, "-X") is None:
    ident = os.environ.get("MSW_STUB_BOT_ID", "359856778")
    print(json.dumps({"login": os.environ.get("MSW_STUB_BOT_LOGIN", bot_user.group(1) + "[bot]"),
                      "id": int(ident) if ident.isdigit() else ident,
                      "type": os.environ.get("MSW_STUB_BOT_TYPE", "Bot")}))
elif app_record and os.environ.get("MSW_STUB_APP_PUBLIC") and not headers and not argv_credential \
        and opt(argv, "-X") is None:
    app_id = os.environ.get("MSW_STUB_APP_ID", "2400002")
    print(json.dumps({"id": int(app_id) if app_id.isdigit() else app_id,
                      "slug": os.environ.get("MSW_STUB_APP_SLUG", app_record.group(1)),
                      "client_id": os.environ.get("MSW_STUB_APP_CLIENT_ID", "Iv23liEnvoyPublic0001"),
                      "owner": {"login": "mintswarm"}}))
elif url == "https://api.github.com/app-manifests/%s/conversions" % os.environ["MSW_STUB_CODE"] \
        and opt(argv, "-X") == "POST":
    pem = open(os.path.join(STATE, "conv-key.pem")).read()
    conv = {"id": 5874301, "slug": os.environ.get("MSW_STUB_CONV_SLUG", "mintswarm-dev-bee"),
            "owner": {"login": os.environ.get("MSW_STUB_CONV_OWNER", "mintswarm")},
            "client_id": os.environ["MSW_STUB_CLIENT_ID"],
            "client_secret": "selftest-client-secret-value", "webhook_secret": "selftest-webhook-secret",
            "pem": pem}
    if os.environ.get("MSW_STUB_CONV_MANIFEST"):
        manifest = json.load(open(os.environ["MSW_STUB_CONV_MANIFEST"]))
        conv["permissions"] = manifest["default_permissions"]
        conv["events"] = manifest["default_events"]
    print(json.dumps(conv))
else:
    print("curl: (22) The requested URL returned error: 404", file=sys.stderr)
    sys.exit(22)
EOF

cat > "$stubs/gh" <<'EOF'
#!/usr/bin/env python3
# Stub of gh: records argv, the environment it was given and stdin for --input -.
# Issues, their assignees, events, type and comments are kept in issues.json in
# the stub state: {"<n>": {"assignees": [...], "events": [...], "unassignable":
# [...], "type": "<name>" or null, "comments": [...], "untypeable": bool,
# "comment_failures": n, "comment_reads": [[...], ...], "user": {"login": ...,
# "type": ...} or null, "parent": <n>}}; the issue GET carries its "user", and
# issues/<n>/parent serves the parent's number and user, or answers HTTP 404
# when the issue has no "parent"; a PATCH of the issue
# sets its type unless it is untypeable; a comment POST fails while
# comment_failures is above 0, counting it down; a GET of the comments serves
# one list of comment_reads per read, the last repeating, when it is set,
# counted in comments-reads.json; a PR's reviews and inline review comments,
# served for pulls/<n>/reviews and pulls/<n>/comments, in reviews.json and
# review-comments.json: {"<n>": [...]} or {"<n>": {"reads": [[...], ...]}},
# one list per read, the last repeating, counted in reviews-reads.json and
# review-comments-reads.json. A collaborator's permission,
# collaborators/<login>/permission, comes from permissions.json,
# {"<login, lower case>": "<role_name>"}, write when the login is not there,
# and HTTP 404 for the role "404"; role_name is the role and permission is
# admin, write, read or none, as GitHub maps the role.
# For land.py: pulls/<n> from pulls.json, {"<n>": [read 1, read 2, ...]}, the
# last read repeating, counted in pulls-reads.json; check runs, check suites
# and statuses per commit in commits.json, {"<sha>": {"check_runs": [...],
# "check_suites": [...], "statuses": [...], "status_total": n}} or
# {"<sha>": {"reads": [{...}, ...]}}, one per read of each of check-runs,
# check-suites and status, the last repeating, counted per "<sha>/<kind>" in
# commits-reads.json, check runs and suites two to a page; review threads for
# "api graphql" with no body on stdin in threads.json,
# {"<n>": [isResolved, ...]} or {"<n>": {"reads": [[isResolved, ...], ...]}},
# one list per read of the first page, the last repeating, counted in
# threads-reads.json, two to a page with the index as cursor; and PUT
# pulls/<n>/merge, recorded in merges.json and answered 405 while merges.json
# has "merge_refused": true, after which pulls/<n> answers merged, by
# mintswarm-dev-keeper[bot]. For land.py --glossary: pulls/<n>/files from
# pull-files.json, {"<n>": [...]}, and issues/comments/<id> from
# issue-comments.json, {"<id>": {...}}, HTTP 404 for an id not there.
# For msw-state.py an issue also keeps "fields" (its issue-field values, served
# and POSTed at issues/<n>/issue-field-values; a POST replaces the value of each
# field id given, named as the organisation's field table names it, unless
# "field_ignores_post", and is refused with HTTP 422 for an id the table lacks;
# with "field_post_fails" a POST answers HTTP 502, and with "fields_unavailable"
# both answer HTTP 404), "labels" (names, served and PUT at
# issues/<n>/labels), "status" (a status name or null; the issue GET returns
# it with node_id I_<n>) and "title" (the issue GET returns it, empty by
# default). A POSTed msw-short-title value is stored as a text field's value,
# with no single_select_option. The repository's labels are in labels.json (served and
# POSTed at repos/.../labels) and its issue statuses in statuses.json
# ([{"id", "name", "category"}], four by default); api graphql with --input -
# answers the planningStatuses query from them and applies setIssueStatus to the issue whose
# node id is I_<n>, unless that issue has "status_ignores_set". The organisation's
# field table is org-fields.json ([{"id", "name"}], msw-state, msw-plan,
# msw-decomp and msw-short-title by default); orgs/<owner>/issue-fields lists it only while
# org-fields-readable exists, and answers HTTP 403 otherwise, as it does for a bot
# without read:org. repos/<owner>/<repo> answers the owner login in repo-owner
# (mintswarm by default).
import json, os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from stublib import STATE, record, record_stdin, opt

STATUSES = [{"id": "S_todo", "name": "Todo", "category": "TODO"},
            {"id": "S_progress", "name": "In progress", "category": "IN_PROGRESS"},
            {"id": "S_review", "name": "In review", "category": "IN_PROGRESS"},
            {"id": "S_done", "name": "Done", "category": "DONE"}]
ORG_FIELDS = [{"id": 50325307, "name": "msw-state"}, {"id": 50375240, "name": "msw-plan"},
              {"id": 50375368, "name": "msw-decomp"}, {"id": 50411001, "name": "msw-short-title"}]
TEXT_FIELDS = ("msw-short-title",)
argv = sys.argv[1:]
record("gh", argv)
names = ["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "GITHUB_ENTERPRISE_TOKEN",
         "GH_REPO", "GH_HOST", "GH_PROMPT_DISABLED", "MSW_TOKEN"]
with open(os.path.join(STATE, "gh-env.log"), "a") as f:
    f.write(json.dumps({n: os.environ.get(n) for n in names}) + "\n")
data = ""
if any(argv[i] == "--input" and argv[i + 1] == "-" for i in range(len(argv) - 1)):
    data = sys.stdin.read()
    record_stdin("gh", data)
if argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/pulls/\d+/(reviews|comments)", a) for a in argv):
    n, kind = re.search(r"/pulls/(\d+)/(reviews|comments)", next(a for a in argv if a.startswith("repos/"))).groups()
    name = "reviews" if kind == "reviews" else "review-comments"
    store = os.path.join(STATE, name + ".json")
    reviews = (json.load(open(store)) if os.path.exists(store) else {}).get(n, [])
    if isinstance(reviews, dict):
        reads_path = os.path.join(STATE, name + "-reads.json")
        reads = json.load(open(reads_path)) if os.path.exists(reads_path) else {}
        seen = reads.get(n, 0)
        reads[n] = seen + 1
        json.dump(reads, open(reads_path, "w"))
        reviews = reviews["reads"][min(seen, len(reviews["reads"]) - 1)]
    print(json.dumps([reviews] if "--slurp" in argv else reviews))
elif argv[:2] == ["api", "graphql"] and not data:
    store = os.path.join(STATE, "threads.json")
    n = (opt(argv, "-F") or "number=0").split("=", 1)[1]
    after = [a.split("=", 1)[1] for i, a in enumerate(argv) if argv[i - 1] == "-f" and a.startswith("after=")]
    start = int(after[0]) if after else 0
    threads = (json.load(open(store)) if os.path.exists(store) else {}).get(n)
    if isinstance(threads, dict):
        reads_path = os.path.join(STATE, "threads-reads.json")
        reads = json.load(open(reads_path)) if os.path.exists(reads_path) else {}
        seen = reads.get(n, 0) - (0 if start == 0 else 1)
        if start == 0:
            reads[n] = seen + 1
            json.dump(reads, open(reads_path, "w"))
        threads = threads["reads"][min(seen, len(threads["reads"]) - 1)]
    if threads is None:
        print(json.dumps({"data": {"repository": {"pullRequest": None}}}))
        sys.exit(0)
    page = threads[start:start + 2]
    more = start + 2 < len(threads)
    print(json.dumps({"data": {"repository": {"pullRequest": {"reviewThreads": {
        "nodes": [{"isResolved": r} for r in page],
        "pageInfo": {"hasNextPage": more, "endCursor": str(start + 2) if more else None}}}}}}))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/pulls/\d+/files", a) for a in argv):
    n = re.search(r"/pulls/(\d+)/files", next(a for a in argv if a.startswith("repos/"))).group(1)
    store = os.path.join(STATE, "pull-files.json")
    files = (json.load(open(store)) if os.path.exists(store) else {}).get(n, [])
    print(json.dumps([files] if "--slurp" in argv else files))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/issues/comments/\d+", a) for a in argv):
    cid = re.search(r"/issues/comments/(\d+)$", next(a for a in argv if a.startswith("repos/"))).group(1)
    store = os.path.join(STATE, "issue-comments.json")
    comments = json.load(open(store)) if os.path.exists(store) else {}
    if cid not in comments:
        print("gh: Not Found (HTTP 404)", file=sys.stderr)
        sys.exit(1)
    print(json.dumps(comments[cid]))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/pulls/\d+/merge", a) for a in argv):
    store = os.path.join(STATE, "merges.json")
    merges = json.load(open(store)) if os.path.exists(store) else {}
    n = re.search(r"/pulls/(\d+)/", next(a for a in argv if a.startswith("repos/"))).group(1)
    merges.setdefault("calls", []).append({"pr": n, "method": opt(argv, "--method"), "body": json.loads(data or "null")})
    if merges.get("merge_refused"):
        json.dump(merges, open(store, "w"))
        print("gh: Repository rule violations found (HTTP 405)", file=sys.stderr)
        sys.exit(1)
    merges.setdefault("merged", []).append(n)
    json.dump(merges, open(store, "w"))
    print(json.dumps({"sha": "f" * 40, "merged": True, "message": "Pull Request successfully merged"}))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/pulls/\d+", a) for a in argv):
    n = re.search(r"/pulls/(\d+)$", next(a for a in argv if a.startswith("repos/"))).group(1)
    reads_path = os.path.join(STATE, "pulls-reads.json")
    reads = json.load(open(reads_path)) if os.path.exists(reads_path) else {}
    seen = reads.get(n, 0)
    reads[n] = seen + 1
    json.dump(reads, open(reads_path, "w"))
    versions = json.load(open(os.path.join(STATE, "pulls.json")))[n]
    pr = dict(versions[min(seen, len(versions) - 1)])
    merges_path = os.path.join(STATE, "merges.json")
    if os.path.exists(merges_path) and n in json.load(open(merges_path)).get("merged", []):
        pr.update({"state": "closed", "merged": True, "merge_commit_sha": "f" * 40, "merged_at": "2026-11-23T12:30:00Z",
                   "merged_by": {"login": "mintswarm-dev-keeper[bot]"}})
    print(json.dumps(pr))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/commits/[0-9a-f]+/(check-runs|check-suites|status)(\?.*)?", a) for a in argv):
    sha, kind = re.search(r"/commits/([0-9a-f]+)/(check-runs|check-suites|status)", next(a for a in argv if a.startswith("repos/"))).groups()
    store = os.path.join(STATE, "commits.json")
    commit = (json.load(open(store)) if os.path.exists(store) else {}).get(sha, {})
    if "reads" in commit:
        reads_path = os.path.join(STATE, "commits-reads.json")
        reads = json.load(open(reads_path)) if os.path.exists(reads_path) else {}
        seen = reads.get(sha + "/" + kind, 0)
        reads[sha + "/" + kind] = seen + 1
        json.dump(reads, open(reads_path, "w"))
        commit = commit["reads"][min(seen, len(commit["reads"]) - 1)]
    if kind == "status":
        statuses = commit.get("statuses", [])
        print(json.dumps({"state": "success", "total_count": commit.get("status_total", len(statuses)),
                          "statuses": statuses}))
    else:
        key = kind.replace("-", "_")
        items = commit.get(key, [])
        pages = [{"total_count": len(items), key: items[i:i + 2]} for i in range(0, len(items), 2)]
        pages = pages or [{"total_count": 0, key: []}]
        print(json.dumps(pages if "--slurp" in argv else pages[0]))
elif argv[:1] == ["api"] and any(a.endswith("/requested_reviewers") for a in argv):
    reviewers = json.loads(data)["reviewers"]
    print(json.dumps({"number": 7, "requested_reviewers": [{"login": r} for r in reviewers]}))
elif argv[:2] == ["api", "graphql"]:
    store = os.path.join(STATE, "issues.json")
    issues = json.load(open(store)) if os.path.exists(store) else {}
    spath = os.path.join(STATE, "statuses.json")
    statuses = json.load(open(spath)) if os.path.exists(spath) else STATUSES
    req = json.loads(data)
    if "planningStatuses" in req["query"]:
        print(json.dumps({"data": {"node": {"repository": {"planningStatuses": {"nodes": statuses}}}}}))
    elif "setIssueStatus" in req["query"]:
        n = req["variables"]["issue"][len("I_"):]
        item = issues.setdefault(n, {})
        match = [s for s in statuses if s["id"] == req["variables"]["status"]]
        if not match:
            print(json.dumps({"data": None, "errors": [{"message": "no such status"}]}))
            sys.exit(1)
        if not item.get("status_ignores_set"):
            item["status"] = match[0]["name"]
        json.dump(issues, open(store, "w"))
        print(json.dumps({"data": {"setIssueStatus": {"clientMutationId": None}}}))
    else:
        sys.exit(1)
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/issues/\d+/(issue-field-values|labels)", a) for a in argv):
    path = next(a for a in argv if a.startswith("repos/"))
    n, tail = re.fullmatch(r"repos/[^/]+/[^/]+/issues/(\d+)/(.*)", path).groups()
    method = opt(argv, "--method") or "GET"
    store = os.path.join(STATE, "issues.json")
    issues = json.load(open(store)) if os.path.exists(store) else {}
    item = issues.setdefault(n, {})
    if tail == "issue-field-values":
        if item.get("fields_unavailable"):
            print("gh: Not Found (HTTP 404)", file=sys.stderr)
            sys.exit(1)
        fields = item.setdefault("fields", [])
        opath = os.path.join(STATE, "org-fields.json")
        table = {f["id"]: f["name"] for f in (json.load(open(opath)) if os.path.exists(opath) else ORG_FIELDS)}
        if method == "POST" and item.get("field_post_fails"):
            print("gh: HTTP 502: Bad Gateway", file=sys.stderr)
            sys.exit(1)
        if method == "POST" and any(fv["field_id"] not in table for fv in json.loads(data)["issue_field_values"]):
            print("gh: Validation Failed (HTTP 422)", file=sys.stderr)
            sys.exit(1)
        if method == "POST" and not item.get("field_ignores_post"):
            for fv in json.loads(data)["issue_field_values"]:
                fields[:] = [f for f in fields if f["issue_field_id"] != fv["field_id"]]
                entry = {"issue_field_id": fv["field_id"], "node_id": "IFV_%d" % fv["field_id"],
                         "data_type": "single_select", "issue_field_name": table[fv["field_id"]],
                         "value": fv["value"],
                         "single_select_option": {"id": 1, "name": fv["value"], "color": "GRAY"}}
                if entry["issue_field_name"] in TEXT_FIELDS:
                    entry["data_type"] = "text"
                    del entry["single_select_option"]
                fields.append(entry)
        out = fields
    else:
        if method == "PUT":
            item["labels"] = list(json.loads(data)["labels"])
        out = [{"name": name} for name in item.setdefault("labels", [])]
        if "--slurp" in argv:
            out = [out]
    json.dump(issues, open(store, "w"))
    print(json.dumps(out))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/labels", a) for a in argv):
    store = os.path.join(STATE, "labels.json")
    labels = json.load(open(store)) if os.path.exists(store) else []
    if opt(argv, "--method") == "POST":
        label = json.loads(data)
        labels.append(label)
        json.dump(labels, open(store, "w"))
        print(json.dumps(label))
    else:
        print(json.dumps([labels] if "--slurp" in argv else labels))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/collaborators/[^/]+/permission", a) for a in argv):
    path = next(a for a in argv if a.startswith("repos/"))
    who = path.split("/")[4]
    store = os.path.join(STATE, "permissions.json")
    roles = json.load(open(store)) if os.path.exists(store) else {}
    role = roles.get(who.lower(), "write")
    if role == "404":
        print("gh: Not Found (HTTP 404)", file=sys.stderr)
        sys.exit(1)
    permission = {"maintain": "write", "triage": "read"}.get(role, role)
    print(json.dumps({"permission": permission, "role_name": role, "user": {"login": who}}))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+/issues/\d+(/assignees|/events|/comments|/parent)?", a) for a in argv):
    path = next(a for a in argv if a.startswith("repos/"))
    n, tail = re.fullmatch(r"repos/[^/]+/[^/]+/issues/(\d+)(.*)", path).groups()
    method = opt(argv, "--method") or "GET"
    store = os.path.join(STATE, "issues.json")
    issues = json.load(open(store)) if os.path.exists(store) else {}
    item = issues.setdefault(n, {})
    for k in ("assignees", "events", "unassignable", "comments"):
        item.setdefault(k, [])
    item.setdefault("type", None)
    bot = {"login": "mintswarm-dev-bee[bot]"}
    app = {"slug": "mintswarm-dev-bee"}
    if tail == "/assignees" and method in ("POST", "DELETE"):
        for login in json.loads(data)["assignees"]:
            if method == "POST" and login not in item["assignees"] and login not in item["unassignable"]:
                item["assignees"].append(login)
                item["events"].append({"event": "assigned", "actor": bot, "assignee": {"login": login},
                                       "assigner": bot, "performed_via_github_app": app})
            elif method == "DELETE" and login in item["assignees"]:
                item["assignees"].remove(login)
                item["events"].append({"event": "unassigned", "actor": bot, "assignee": {"login": login},
                                       "assigner": bot, "performed_via_github_app": app})
        json.dump(issues, open(store, "w"))
    if tail == "" and method == "PATCH":
        if not item.get("untypeable"):
            item["type"] = json.loads(data)["type"]
        json.dump(issues, open(store, "w"))
    if tail == "/comments" and method == "POST" and item.get("comment_failures", 0) > 0:
        item["comment_failures"] -= 1
        json.dump(issues, open(store, "w"))
        print("gh: HTTP 502: Bad Gateway", file=sys.stderr)
        sys.exit(1)
    if tail == "/comments" and method == "POST":
        url = "https://github.com/mintswarm/mintswarm/issues/%s#issuecomment-%d" % (n, 100 + len(item["comments"]))
        comment = {"body": json.loads(data)["body"], "html_url": url}
        item["comments"].append(comment)
        json.dump(issues, open(store, "w"))
        out = comment
    elif tail == "/comments":
        comments = item["comments"]
        if "comment_reads" in item:
            reads_path = os.path.join(STATE, "comments-reads.json")
            reads = json.load(open(reads_path)) if os.path.exists(reads_path) else {}
            seen = reads.get(n, 0)
            reads[n] = seen + 1
            json.dump(reads, open(reads_path, "w"))
            comments = item["comment_reads"][min(seen, len(item["comment_reads"]) - 1)]
        out = [comments] if "--slurp" in argv else comments
    elif tail == "/events":
        out = [item["events"]] if "--slurp" in argv else item["events"]
    elif tail == "/parent":
        if item.get("parent") is None:
            print("gh: Not Found (HTTP 404)", file=sys.stderr)
            sys.exit(1)
        out = {"number": int(item["parent"]), "user": issues.get(str(item["parent"]), {}).get("user")}
    else:
        spath = os.path.join(STATE, "statuses.json")
        statuses = json.load(open(spath)) if os.path.exists(spath) else STATUSES
        status = next((s for s in statuses if s["name"] == item.get("status")), None)
        out = {"number": int(n), "node_id": "I_%s" % n, "title": item.get("title", ""),
               "assignees": [{"login": a} for a in item["assignees"]],
               "type": {"name": item["type"]} if item["type"] else None, "user": item.get("user"),
               "status": {"category": status["category"], "id": status["id"], "name": status["name"]}
               if status else None}
    print(json.dumps(out))
elif argv[:1] == ["api"] and any(re.fullmatch(r"orgs/[^/]+/issue-fields", a) for a in argv):
    if not os.path.exists(os.path.join(STATE, "org-fields-readable")):
        print("gh: Resource not accessible by integration (HTTP 403)", file=sys.stderr)
        sys.exit(1)
    opath = os.path.join(STATE, "org-fields.json")
    table = json.load(open(opath)) if os.path.exists(opath) else ORG_FIELDS
    out = [{"id": f["id"], "name": f["name"], "data_type": "single_select"} for f in table]
    print(json.dumps([out] if "--slurp" in argv else out))
elif argv[:1] == ["api"] and any(re.fullmatch(r"repos/[^/]+/[^/]+", a) for a in argv):
    opath = os.path.join(STATE, "repo-owner")
    owner = open(opath).read().strip() if os.path.exists(opath) else "mintswarm"
    print(json.dumps({"full_name": "mintswarm/mintswarm", "owner": {"login": owner}}))
else:
    print(json.dumps({"full_name": "mintswarm/mintswarm"}))
EOF
chmod 755 "$stubs/security" "$stubs/secret-tool" "$stubs/pass" "$stubs/systemd-creds" "$stubs/uname" \
          "$stubs/curl" "$stubs/gh"

export PATH="$stubs:$PATH"
for c in security secret-tool pass systemd-creds uname curl gh; do
  if [ "$(command -v "$c")" != "$stubs/$c" ]; then
    printf 'selftest: %s does not resolve to the stub; aborting before anything runs\n' "$c" >&2
    exit 1
  fi
done

# --- helpers -----------------------------------------------------------------

passed=0
failed=0
ok() { passed=$((passed + 1)); printf 'ok    %s\n' "$1"; }
not_ok() { failed=$((failed + 1)); printf 'FAIL  %s\n' "$1"; }
check() {  # check NAME COMMAND...: COMMAND succeeds; its output is shown only on failure
  local name="$1"; shift
  if "$@" >"$sandbox/check.out" 2>&1; then
    ok "$name"
  else
    not_ok "$name"; sed 's/^/      /' "$sandbox/check.out"
  fi
}
refuses() {  # refuses NAME COMMAND...: COMMAND fails
  local name="$1"; shift
  if "$@" >"$sandbox/check.out" 2>&1; then
    not_ok "$name"; sed 's/^/      /' "$sandbox/check.out"
  else
    ok "$name"
  fi
}
eq() { [ "$1" = "$2" ] || { printf '      expected: %s\n      got:      %s\n' "$2" "$1"; return 1; }; }
absent() {  # absent NEEDLE FILE...: NEEDLE is in none of the existing FILEs
  local needle="$1" f; shift
  for f in "$@"; do
    if [ -e "$f" ] && grep -rqF -- "$needle" "$f"; then
      printf '      found in %s\n' "$f"; return 1
    fi
  done
}
present() { grep -qF -- "$1" "$2"; }
tmp_empty() { [ -z "$(ls -A "$TMPDIR")" ]; }
home_files() { (cd "$HOME" && find . -type f | LC_ALL=C sort); }
argv_log="$MSW_STUB_STATE/argv.log"
touch "$argv_log"
gh_calls() { if [ -f "$MSW_STUB_STATE/gh-env.log" ]; then wc -l < "$MSW_STUB_STATE/gh-env.log" | tr -d ' '; else echo 0; fi; }
gh_env() { tail -n 1 "$MSW_STUB_STATE/gh-env.log" | jq -r --arg n "$1" '.[$n] // "(unset)"'; }
b64url_decode() {
  local s
  s="$(printf '%s' "$1" | tr '_-' '/+')"
  while [ $((${#s} % 4)) -ne 0 ]; do s="$s="; done
  printf '%s' "$s" | openssl base64 -d -A
}
exits_2() {  # exits_2 COMMAND...: COMMAND fails as bad usage
  local rc=0
  "$@" </dev/null >/dev/null 2>&1 || rc=$?
  eq "$rc" 2
}
fails_saying() {  # fails_saying TEXT COMMAND...: COMMAND fails and its output contains TEXT
  local text="$1"; shift
  if "$@" >"$sandbox/fails.out" 2>&1; then echo "succeeded"; cat "$sandbox/fails.out"; return 1; fi
  cat "$sandbox/fails.out"
  grep -qF -- "$text" "$sandbox/fails.out"
}
curl_calls() { jq -r 'select(.cmd == "curl") | .cmd' "$argv_log" | wc -l | tr -d ' '; }
kc_adds() {  # kc_adds PATTERN: the add-generic-password lines security -i got that match PATTERN
  grep -E -- "^add-generic-password.*$1" "$MSW_STUB_STATE/stdin-security.log" || true
}
fingerprint_of() { openssl pkey -in "$1" -pubout -outform DER | openssl sha256 -binary | openssl base64; }
ident() { git log -1 --format='%an|%ae|%cn|%ce' "$@"; }
S="$here/store-credentials.sh"
M="$here/mint-token.sh"
P="$here/push.sh"
G="$here/bot-gh.sh"
R="$here/request-review.py"

# --- static checks -----------------------------------------------------------

# At severity warning: info and style notes differ between shellcheck versions
# (0.10 on Debian, 0.11 on Homebrew), so they do not fail the check.
check "shellcheck on every script" sh -c 'cd "$1" && shellcheck -S warning -x ./*.sh linux/*.sh' sh "$here"
check "manifest-listener.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$here/manifest-listener.py" "$sandbox/manifest-listener.pyc"
check "request-review.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$R" "$sandbox/request-review.pyc"
check "linux/yq compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$here/linux/yq" "$sandbox/yq.pyc"
check "render-agents-selftest.py passes" python3 -I "$here/../render-agents-selftest.py"

# --- project setup -----------------------------------------------------------

PS="$here/../project-setup.py"
check "project-setup.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$PS" "$sandbox/project-setup.pyc"
check "project-setup.py prints master, the work branch in the repository's own setup" \
  eq "$(python3 -I "$PS" work-branch)" master
check "project-setup.py prints mintswarm/mintswarm, the repository in the repository's own setup" \
  eq "$(python3 -I "$PS" repository)" mintswarm/mintswarm
skip() { printf 'skip  %s\n' "$1"; }
ps_dir="$sandbox/project-setup"
mkdir -p "$ps_dir"
cp "$PS" "$ps_dir/project-setup.py"
ps_table="$here/../../../crates/config/tests/conformance/project-setup.json"
ps_case() {  # ps_case: run the scratch reader on its project-setup.yaml; sets ps_rc and ps_out, stderr in ps.err
  ps_rc=0
  ps_out="$(python3 -I "$ps_dir/project-setup.py" work-branch 2>"$sandbox/ps.err")" || ps_rc=$?
}
ps_names() {  # ps_names LIST: every name of LIST in the shared table, at each branch key, gives what the table says
  local list="$1" count keys i k at path name bad=0
  count="$(jq --arg l "$list" '.[$l] | length' "$ps_table")"
  keys="$(jq '.branch_keys | length' "$ps_table")"
  [ "$count" -gt 0 ] || { echo "$list is empty"; return 1; }
  [ "$keys" -gt 0 ] || { echo "branch_keys is empty"; return 1; }
  k=0
  while [ "$k" -lt "$keys" ]; do
    at="$(jq -c --argjson k "$k" '.branch_keys[$k].at' "$ps_table")"
    path="$(jq -r --argjson k "$k" '.branch_keys[$k].path' "$ps_table")"
    i=0
    while [ "$i" -lt "$count" ]; do
      name="$(jq -r --arg l "$list" --argjson i "$i" '.[$l][$i]' "$ps_table")"
      # As JSON with every non-ASCII character escaped, so the name reaches the name rule unchanged.
      jq -a --argjson at "$at" --arg n "$name" '.base | setpath($at; $n)' "$ps_table" > "$ps_dir/project-setup.yaml"
      ps_case
      if [ "$list" = valid_names ]; then
        if [ "$ps_rc" -ne 0 ]; then
          printf '%s[%d] at %s: exit %d\n' "$list" "$i" "$path" "$ps_rc"; cat "$sandbox/ps.err"; bad=1
        elif [ "$path" = "repositories[0].work_branch" ] && [ "$ps_out" != "$name" ]; then
          printf '%s[%d] at %s: printed %s\n' "$list" "$i" "$path" "$ps_out"; bad=1
        fi
      elif [ "$ps_rc" -ne 2 ] || ! grep -qF "project-setup: $path: " "$sandbox/ps.err"; then
        printf '%s[%d]: exit %d, not refused at %s\n' "$list" "$i" "$ps_rc" "$path"; cat "$sandbox/ps.err"; bad=1
      fi
      i=$((i + 1))
    done
    k=$((k + 1))
  done
  return "$bad"
}
ps_documents() {  # every document in the shared table exits 2 naming its path
  local count i=0 path bad=0
  count="$(jq '.documents | length' "$ps_table")"
  [ "$count" -gt 0 ] || { echo "documents is empty"; return 1; }
  while [ "$i" -lt "$count" ]; do
    jq -j --argjson i "$i" '.documents[$i].yaml' "$ps_table" > "$ps_dir/project-setup.yaml"
    path="$(jq -r --argjson i "$i" '.documents[$i].path' "$ps_table")"
    ps_case
    if [ "$ps_rc" -ne 2 ]; then
      printf 'documents[%d]: exit %d\n' "$i" "$ps_rc"; bad=1
    elif [ -n "$path" ] && ! grep -qF "project-setup: $path: " "$sandbox/ps.err"; then
      printf 'documents[%d]: not refused at %s\n' "$i" "$path"; cat "$sandbox/ps.err"; bad=1
    fi
    i=$((i + 1))
  done
  return "$bad"
}
ps_valid_documents() {  # every valid document in the shared table prints its work branch
  local count i=0 want bad=0
  count="$(jq '.valid_documents | length' "$ps_table")"
  [ "$count" -gt 0 ] || { echo "valid_documents is empty"; return 1; }
  while [ "$i" -lt "$count" ]; do
    jq -j --argjson i "$i" '.valid_documents[$i].yaml' "$ps_table" > "$ps_dir/project-setup.yaml"
    want="$(jq -r --argjson i "$i" '.valid_documents[$i].work_branch' "$ps_table")"
    ps_case
    if [ "$ps_rc" -ne 0 ] || [ "$ps_out" != "$want" ]; then
      printf 'valid_documents[%d]: exit %d, printed %s\n' "$i" "$ps_rc" "$ps_out"; cat "$sandbox/ps.err"; bad=1
    fi
    i=$((i + 1))
  done
  return "$bad"
}
if [ -f "$ps_table" ]; then
  check "project-setup.py takes every valid name of the shared table at each branch key" ps_names valid_names
  check "project-setup.py refuses every name git refuses, at each branch key" ps_names invalid_names
  check "project-setup.py refuses -x and HEAD, which git accepts, at each branch key" ps_names invalid_by_rule
  check "project-setup.py refuses every document of the shared table at its path" ps_documents
  check "project-setup.py loads every valid document of the shared table" ps_valid_documents
else
  skip "the shared project-setup.json cases: no crates/ here"
fi
# Several repositories: the one whose repo is the checkout's origin, in the setup file's own directory.
ps_sel="$sandbox/project-setup-selection"
mkdir -p "$ps_sel"
git init -q "$ps_sel"
cp "$PS" "$ps_sel/project-setup.py"
cat > "$ps_sel/project-setup.yaml" <<'EOF'
project: acme
repositories:
  - { repo_key: acme--first, repo: acme/first, work_branch: master }
  - { repo_key: acme--second, repo: acme/second, work_branch: develop }
trackers:
  - { tracker_key: acme--first, repo: acme/first }
locations:
  definitions: { repo: acme/first, ref: master, path: .mintswarm }
  settings: { repo: acme/first, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/first, branch: mintswarm-memories }
decision_tracker: acme--first
EOF
ps_selected() {  # ps_selected [SUBCOMMAND]: run the selection copy's SUBCOMMAND (default work-branch) from elsewhere; sets ps_rc and ps_out
  ps_rc=0
  ps_out="$(cd "$sandbox" && python3 -I "$ps_sel/project-setup.py" "${1:-work-branch}" 2>"$sandbox/ps.err")" || ps_rc=$?
}
ps_refused_at_repositories() {  # ps_refused_at_repositories [SUBCOMMAND]: the selection copy exits 2 naming repositories
  ps_selected "$@"
  if [ "$ps_rc" -ne 2 ] || ! grep -qF "project-setup: repositories: " "$sandbox/ps.err"; then
    printf 'exit %d, printed %s\n' "$ps_rc" "$ps_out"; cat "$sandbox/ps.err"; return 1
  fi
}
check "project-setup.py refuses several repositories at repositories without an origin" ps_refused_at_repositories
check "project-setup.py repository refuses several repositories at repositories without an origin" \
  ps_refused_at_repositories repository
git -C "$ps_sel" remote add origin https://github.com/Acme/Second.git
ps_selected
check "project-setup.py prints the work branch of the repository that is the checkout's origin" \
  eq "$ps_rc $ps_out" "0 develop"
ps_selected repository
check "project-setup.py repository prints the repository that is the checkout's origin, as the setup spells it" \
  eq "$ps_rc $ps_out" "0 acme/second"
git -C "$ps_sel" remote set-url origin git@github.com:acme/third.git
check "project-setup.py refuses several repositories at repositories when none is the origin" ps_refused_at_repositories
check "project-setup.py repository refuses several repositories at repositories when none is the origin" \
  ps_refused_at_repositories repository
check "project-setup.py exits 2 on a usage error" exits_2 python3 -I "$PS"
rm -f "$ps_dir/project-setup.yaml"
check "project-setup.py exits 2 without its setup file" exits_2 python3 -I "$ps_dir/project-setup.py" work-branch
check "project-setup.py repository exits 2 without its setup file" exits_2 python3 -I "$ps_dir/project-setup.py" repository
check "diff-check exits 2 without its setup file" exits_2 python3 -I "$ps_dir/project-setup.py" diff-check
check "packs-check exits 2 without its setup file" exits_2 python3 -I "$ps_dir/project-setup.py" packs-check
no_secret_redirections() {
  local f
  for f in "$here"/*.sh "$here"/linux/*.sh; do
    [ "$f" = "$here/selftest.sh" ] && continue
    if grep -nE '<<|set -x|curl -v' "$f"; then return 1; fi
  done
}
check "no here-string, heredoc or tracing in the tools" no_secret_redirections

# --- per-role table and derived identity -------------------------------------

profile_of() {  # profile_of ROLE: MSW_PROFILE_CONFIG for ROLE
  (
    unset MSW_KEEPER_CONFIG MSW_ENVOY_CONFIG
    # shellcheck source=common.sh
    . "$here/common.sh"
    msw_app_profile "$1" || exit 1
    printf '%s\n' "$MSW_PROFILE_CONFIG"
  )
}
check "the bee's profile is bee-app.json" eq "$(profile_of bee)" "$MSW_APP_CONFIG"
check "the keeper's profile is keeper-app.json" eq "$(profile_of keeper)" "$HOME/.config/mintswarm/keeper-app.json"
keeper_config_from_env() {
  (
    MSW_KEEPER_CONFIG="$sandbox/elsewhere.json"
    # shellcheck source=common.sh
    . "$here/common.sh"
    msw_app_profile keeper
    printf '%s\n' "$MSW_PROFILE_CONFIG"
  )
}
check "MSW_KEEPER_CONFIG from the environment is taken first" eq "$(keeper_config_from_env)" "$sandbox/elsewhere.json"
keeper_config_not_derived() {
  (
    unset MSW_KEEPER_CONFIG
    MSW_APP_CONFIG="$sandbox/other/bee-app.json"
    # shellcheck source=common.sh
    . "$here/common.sh"
    msw_app_profile keeper
    printf '%s\n' "$MSW_PROFILE_CONFIG"
  )
}
check "the keeper's config is never derived from MSW_APP_CONFIG" \
  eq "$(keeper_config_not_derived)" "$HOME/.config/mintswarm/keeper-app.json"
check "the envoy's profile is envoy-app.json" eq "$(profile_of envoy)" "$HOME/.config/mintswarm/envoy-app.json"
envoy_config_from_env() {
  (
    MSW_ENVOY_CONFIG="$sandbox/elsewhere-envoy.json"
    # shellcheck source=common.sh
    . "$here/common.sh"
    msw_app_profile envoy
    printf '%s\n' "$MSW_PROFILE_CONFIG"
  )
}
check "MSW_ENVOY_CONFIG from the environment is taken first" eq "$(envoy_config_from_env)" "$sandbox/elsewhere-envoy.json"
refuses "an App's slug is not a role" profile_of mintswarm-dev-bee
refuses "an unknown role has no profile" profile_of other

# The login and e-mail are read from a role's config when asked for, never when common.sh is sourced.
ident="$sandbox/ident"
mkdir -p "$ident"
printf '{"slug": "acme-bee", "bot_user_id": 7}\n' > "$ident/good.json"
derived() {  # derived FUNCTION [CONFIG]: what FUNCTION of common.sh prints, and its status
  (
    # shellcheck source=common.sh
    . "$here/common.sh"
    "$@"
  )
}
check "msw_bot_login gives <slug>[bot] from the config" eq "$(derived msw_bot_login "$ident/good.json")" "acme-bee[bot]"
check "msw_bot_email gives <bot_user_id>+<slug>[bot]@users.noreply.github.com" \
  eq "$(derived msw_bot_email "$ident/good.json")" "7+acme-bee[bot]@users.noreply.github.com"
check "both read \$MSW_APP_CONFIG by default" \
  eq "$(MSW_APP_CONFIG="$ident/good.json" derived msw_bot_login)|$(MSW_APP_CONFIG="$ident/good.json" derived msw_bot_email)" \
     "acme-bee[bot]|7+acme-bee[bot]@users.noreply.github.com"
check "sourcing common.sh reads no config" \
  env MSW_APP_CONFIG="$ident/none.json" MSW_KEEPER_CONFIG="$ident/none.json" bash -c '. "$1"' sh "$here/common.sh"
check "a missing config fails, naming the path" fails_saying "no App config at $ident/none.json" derived msw_bot_login "$ident/none.json"
printf 'not json\n' > "$ident/broken.json"
refuses "a config that is not JSON fails" derived msw_bot_login "$ident/broken.json"
i=0
for slug in null '""' '"acme bee"' '"acme/bee"' '"acme_bee"' '"acme.bee"' '"acme-bee\n"' 7 '["acme-bee"]'; do
  i=$((i + 1))
  printf '{"slug": %s, "bot_user_id": 7}\n' "$slug" > "$ident/slug-$i.json"
  check "msw_bot_login refuses the slug $slug" fails_saying "has no usable slug" derived msw_bot_login "$ident/slug-$i.json"
  check "msw_bot_email refuses the slug $slug" fails_saying "has no usable slug" derived msw_bot_email "$ident/slug-$i.json"
done
printf '{"bot_user_id": 7}\n' > "$ident/no-slug.json"
check "a config without a slug fails" fails_saying "has no usable slug" derived msw_bot_login "$ident/no-slug.json"
printf '{"slug": "acme-bee"}\n' > "$ident/no-id.json"
check "without bot_user_id the login is still derived" eq "$(derived msw_bot_login "$ident/no-id.json")" "acme-bee[bot]"
check "but msw_bot_email fails, pointing at store-credentials.sh bot-id" \
  fails_saying "store-credentials.sh bot-id" derived msw_bot_email "$ident/no-id.json"
i=0
for id in null '"7"' 7.5 -7 '"abc"' true; do
  i=$((i + 1))
  printf '{"slug": "acme-bee", "bot_user_id": %s}\n' "$id" > "$ident/id-$i.json"
  check "msw_bot_email refuses the bot_user_id $id" fails_saying "records no bot_user_id" derived msw_bot_email "$ident/id-$i.json"
done

# --- App creation: create ----------------------------------------------------

openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$keys/key1.pem" 2>/dev/null
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out "$keys/key2.pem" 2>/dev/null
openssl pkey -in "$keys/key1.pem" -pubout -out "$keys/pub1.pem"
openssl pkey -in "$keys/key2.pem" -pubout -out "$keys/pub2.pem"
cp "$keys/key1.pem" "$MSW_STUB_STATE/conv-key.pem"
key1_b64="$(openssl base64 -A -in "$keys/key1.pem")"
key2_b64="$(openssl base64 -A -in "$keys/key2.pem")"
key1_line="$(sed -n 2p "$keys/key1.pem")"
key2_line="$(sed -n 2p "$keys/key2.pem")"

# The manifests in the repository.
check "the three manifests are valid JSON" \
  jq -e . "$here/manifests/mintswarm-dev-bee.json" "$here/manifests/mintswarm-dev-keeper.json" "$here/manifests/mintswarm-dev-envoy.json"
dev_description="mintswarm's runner while dogfooding: pushes branches and opens PRs, issues and artifacts in mintswarm/mintswarm."
# Name, url, description, permissions and events are App 5874301's settings.
dev_manifest_as_before() {
  eq "$(jq -cS '{name, url, description, default_permissions, default_events}' "$here/manifests/mintswarm-dev-bee.json")" \
     "$(jq -cnS --arg d "$dev_description" '{name: "mintswarm-dev-bee", url: "https://github.com/mintswarm/mintswarm", description: $d,
          default_permissions: {contents: "write", pull_requests: "write", issues: "write", workflows: "write",
                                checks: "read", statuses: "read", metadata: "read"},
          default_events: []}')"
}
check "the mintswarm-dev-bee manifest keeps its name, url, description and events, with contents, pull_requests, issues and workflows write and checks, statuses and metadata read" \
  dev_manifest_as_before
check "the keeper's permissions are exactly contents, pull_requests, issues, issue_types, issue_fields, checks and actions write, statuses, metadata and members read" \
  eq "$(jq -cS .default_permissions "$here/manifests/mintswarm-dev-keeper.json")" \
     '{"actions":"write","checks":"write","contents":"write","issue_fields":"write","issue_types":"write","issues":"write","members":"read","metadata":"read","pull_requests":"write","statuses":"read"}'
check "the keeper's events are the webhook receiver's" \
  eq "$(jq -c .default_events "$here/manifests/mintswarm-dev-keeper.json")" \
     '["check_run","check_suite","issue_comment","issue_dependencies","issues","pull_request","pull_request_review","pull_request_review_comment","push","status","sub_issues"]'
for f in mintswarm-dev-bee mintswarm-dev-keeper mintswarm-dev-envoy; do
  check "$f: named after its file, private, redirect to 127.0.0.1:8765" \
    jq -e --arg n "$f" '.name == $n and .public == false and .redirect_url == "http://127.0.0.1:8765/"' "$here/manifests/$f.json"
done
check "mintswarm-dev-bee: no events, no webhook" \
  jq -e '.default_events == [] and (has("hook_attributes") | not)' "$here/manifests/mintswarm-dev-bee.json"
check "mintswarm-dev-keeper: no hook_attributes: the webhook URL and secret are set by hand in the App's settings" \
  jq -e 'has("hook_attributes") | not' "$here/manifests/mintswarm-dev-keeper.json"
check "the envoy's permissions are exactly administration write and metadata read" \
  eq "$(jq -cS .default_permissions "$here/manifests/mintswarm-dev-envoy.json")" '{"administration":"write","metadata":"read"}'
check "mintswarm-dev-envoy: no events, no webhook" \
  jq -e '.default_events == [] and (has("hook_attributes") | not)' "$here/manifests/mintswarm-dev-envoy.json"
check "mintswarm-dev-envoy: its description names administration" \
  jq -e '.description | strings | test("administration")' "$here/manifests/mintswarm-dev-envoy.json"

# Helpers for the runs of create.
cat > "$sandbox/setsid.py" <<'EOF'
# setsid.py COMMAND...: run COMMAND as the leader of a new process group, so that
# the whole group, the listener included, can be killed.
import os, sys
os.setsid()
os.execvp(sys.argv[1], sys.argv[1:])
EOF
cat > "$sandbox/probe.py" <<'EOF'
# probe.py page PAGE              the page's form action and manifest, as JSON
# probe.py get PORT TARGET HOST   GET TARGET from 127.0.0.1:PORT with that Host header, waiting
#                                 at most 60 seconds; the status, headers and body as JSON
# probe.py connect HOST PORT [SECS]  exit 0 if a TCP connection opens within SECS seconds, 1 by default
# probe.py trickle ERR SECS       wait at most 60 seconds for ERR to hold the listener's listening
#                                 line, connect to its port at once, print "connected", then send a
#                                 request one byte every 0.2 seconds for SECS seconds; prints
#                                 "dropped after N seconds" (from connecting) when the listener drops
#                                 it, "refused" when it was already gone, and exits 1 unless dropped
import html, http.client, json, re, socket, sys, time

cmd = sys.argv[1]
if cmd == "page":
    text = open(sys.argv[2]).read()
    action = html.unescape(re.search(r'<form [^>]*action="([^"]*)"', text).group(1))
    manifest = html.unescape(re.search(r'<input type="hidden" name="manifest" value="([^"]*)"', text).group(1))
    print(json.dumps({"action": action, "manifest": json.loads(manifest),
                      "autosubmit": 'document.getElementById("f").submit()' in text,
                      "button": '<button type="submit">' in text}))
elif cmd == "get":
    conn = http.client.HTTPConnection("127.0.0.1", int(sys.argv[2]), timeout=60)
    conn.putrequest("GET", sys.argv[3], skip_host=True, skip_accept_encoding=True)
    conn.putheader("Host", sys.argv[4])
    conn.endheaders()
    r = conn.getresponse()
    print(json.dumps({"status": r.status, "headers": {k.lower(): v for k, v in r.getheaders()},
                      "body": r.read().decode()}))
elif cmd == "connect":
    host, port = sys.argv[2], int(sys.argv[3])
    try:
        s = socket.socket(socket.AF_INET6 if ":" in host else socket.AF_INET, socket.SOCK_STREAM)
        s.settimeout(float(sys.argv[4]) if len(sys.argv) > 4 else 1)
        s.connect((host, port))
    except OSError:
        sys.exit(1)
    s.close()
elif cmd == "trickle":
    line = re.compile(r"^manifest-listener\.py: listening on 127\.0\.0\.1:(\d+);", re.M)
    give_up = time.monotonic() + 60
    while True:
        try:
            found = line.search(open(sys.argv[2]).read())
        except OSError:
            found = None
        if found:
            break
        if time.monotonic() >= give_up:
            print("no listening line within 60 seconds", flush=True)
            sys.exit(1)
        time.sleep(0.02)
    try:
        s = socket.create_connection(("127.0.0.1", int(found.group(1))), timeout=1)
    except ConnectionRefusedError:
        print("refused", flush=True)
        sys.exit(1)
    connected = time.monotonic()
    print("connected", flush=True)
    end = connected + float(sys.argv[3])
    data = b"GET /?code=" + b"a" * 10000
    i = 0
    try:
        while time.monotonic() < end:
            s.sendall(data[i:i + 1])
            i += 1
            time.sleep(0.2)
    except OSError:
        print("dropped after %.1f seconds" % (time.monotonic() - connected), flush=True)
        sys.exit(0)
    print("not dropped within %s seconds" % sys.argv[3], flush=True)
    sys.exit(1)
else:
    sys.exit(2)
EOF
probe() { python3 "$sandbox/probe.py" "$@"; }
free_port() { python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'; }
mkdir -p "$sandbox/manifests" "$sandbox/probe"
manifest_copy() {  # manifest_copy NAME [JQ]: manifests/NAME.json redirecting to a free port, then changed by JQ; prints its path
  local port out
  port="$(free_port)"
  out="$sandbox/manifests/$1.$port.json"
  jq --arg r "http://127.0.0.1:$port/" ".redirect_url = \$r | ${2:-.}" "$here/manifests/$1.json" > "$out"
  printf '%s\n' "$out"
}
port_of() { jq -r .redirect_url "$1" | sed 's|^http://127\.0\.0\.1:\([0-9]*\)/$|\1|'; }
conversions() { jq -r 'select(.cmd == "curl") | .argv | select(index("-K")) | "x"' "$argv_log" | wc -l | tr -d ' '; }
create_pid=""
create_out=""
wait_ceiling=60  # seconds any wait on a condition may take: long enough for a fully loaded machine,
                 # as when several gate runs overlap; each loop returns as soon as its condition holds
repoint() {  # repoint MANIFEST: MANIFEST rewritten in place to redirect to a fresh free port; prints the port
  local port
  port="$(free_port)"
  jq --arg r "http://127.0.0.1:$port/" '.redirect_url = $r' "$1" > "$1.tmp" || return 1
  mv "$1.tmp" "$1"
  printf '%s\n' "$port"
}
start_create() {  # start_create NAME COMMAND...: COMMAND in the background, in its own process group, with
                  # stdout and stderr to NAME.out and NAME.err; waits at most 60 seconds for the listening line.
                  # When COMMAND exits because another process took lport, the manifest among its arguments
                  # (or among the *.json of a --manifests DIR there) that redirects to lport is repointed, lport
                  # set to the new port and COMMAND started again, at most 3 attempts in all.
  local attempt=1 deadline m a prev cand
  create_out="$sandbox/$1"; shift
  while :; do
    m=""
    python3 "$sandbox/setsid.py" "$@" > "$create_out.out" 2> "$create_out.err" &
    create_pid=$!
    bg_groups="$bg_groups $create_pid"
    deadline=$((SECONDS + wait_ceiling))
    while ! grep -q '^manifest-listener.py: listening on ' "$create_out.err" 2>/dev/null; do
      if ! kill -0 "$create_pid" 2>/dev/null; then
        if [ "$attempt" -lt 3 ] && grep -qF "manifest-listener.py: cannot listen on 127.0.0.1:$lport:" "$create_out.err"; then
          prev=""
          for a in "$@"; do
            case "$a" in
              "$sandbox"/manifests/*) if [ -f "$a" ] && [ "$(port_of "$a")" = "$lport" ]; then m="$a"; fi ;;
            esac
            if [ "$prev" = --manifests ] && [ -d "$a" ]; then
              for cand in "$a"/*.json; do
                if [ -f "$cand" ] && [ "$(port_of "$cand")" = "$lport" ]; then m="$cand"; fi
              done
            fi
            prev="$a"
          done
        fi
        [ -n "$m" ] && break
        echo "create exited before listening"; cat "$create_out.out" "$create_out.err"; return 1
      fi
      if [ "$SECONDS" -ge "$deadline" ]; then
        echo "no listening line within $wait_ceiling seconds"; kill -TERM -- "-$create_pid" 2>/dev/null; return 1
      fi
      sleep 0.1
    done
    [ -n "$m" ] || return 0
    wait "$create_pid" 2>/dev/null || true
    echo "port $lport was taken before create bound it; retrying"
    lport="$(repoint "$m")" || return 1
    attempt=$((attempt + 1))
  done
}
finish_create() {  # finish_create: create's exit status, waiting at most 60 seconds; 124 when it had to be killed
  local deadline=$((SECONDS + wait_ceiling)) rc=0
  while kill -0 "$create_pid" 2>/dev/null; do
    if [ "$SECONDS" -ge "$deadline" ]; then
      kill -TERM -- "-$create_pid" 2>/dev/null || true
      wait "$create_pid" 2>/dev/null || true
      return 124
    fi
    sleep 0.1
  done
  wait "$create_pid" || rc=$?
  return "$rc"
}
create_page() { sed -n 's/^manifest-listener.py: listening on .*; open \(.*\) in the browser$/\1/p' "$create_out.err"; }
create_state() { probe page "$(create_page)" | jq -r '.action | sub("^.*[?]state="; "")'; }
accept() {  # accept NAME [HOST]: the matching redirect gets 200 with no-store and no referrer
  probe get "$lport" "/?code=$CODE&state=$state" "${2:-127.0.0.1:$lport}" > "$sandbox/probe/$1.json" || return 1
  cat "$sandbox/probe/$1.json"
  eq "$(jq -c '[.status, .headers["cache-control"], .headers["referrer-policy"], .headers.connection, .body]' "$sandbox/probe/$1.json")" \
     '[200,"no-store","no-referrer","close","received; return to the terminal\n"]'
}
rejected() {  # rejected NAME TARGET [HOST]: 400 with the fixed body, and create keeps running
  probe get "$lport" "$2" "${3:-127.0.0.1:$lport}" > "$sandbox/probe/$1.json" || return 1
  cat "$sandbox/probe/$1.json"
  eq "$(jq -c '[.status, .body]' "$sandbox/probe/$1.json")" '[400,"rejected\n"]' || return 1
  kill -0 "$create_pid"
}
created() {  # created: create exits 0 within 60 seconds
  local rc=0
  finish_create || rc=$?
  cat "$create_out.out" "$create_out.err"
  eq "$rc" 0
}
failed_saying() {  # failed_saying TEXT: create exits non-zero within 60 seconds and its output holds TEXT
  local rc=0
  finish_create || rc=$?
  cat "$create_out.out" "$create_out.err"
  [ "$rc" -ne 0 ] && [ "$rc" -ne 124 ] && grep -qF -- "$1" "$create_out.out" "$create_out.err"
}
refused_early() {  # refused_early TEXT COMMAND...: COMMAND fails saying TEXT before listening, calls no curl, leaves no page
  local text="$1" calls; shift
  calls="$(curl_calls)"
  fails_saying "$text" env MSW_MANIFEST_TIMEOUT=2 "$@" || return 1
  if grep -qF 'listening on' "$sandbox/fails.out"; then echo "it listened"; return 1; fi
  eq "$(curl_calls)" "$calls" || return 1
  eq "$(find "$sandbox" -name 'create-*.html' | wc -l | tr -d ' ')" 0
}
key_store_calls() {
  jq -r 'select(.cmd == "security" or .cmd == "secret-tool" or .cmd == "pass" or .cmd == "systemd-creds") | .cmd' \
    "$argv_log" | wc -l | tr -d ' '
}
dir_state() { if [ -e "$1" ]; then echo present; else echo absent; fi; }
config_is() { eq "$(jq -cS . "$1")" "$2"; }  # config_is FILE JSON: FILE holds exactly JSON
create_argv_start="$(wc -l < "$argv_log" | tr -d ' ')"
create_gh_start="$(gh_calls)"

# Usage and the manifest, the config and the key store, all checked before listening.
check "create without a manifest is bad usage" exits_2 "$S" create
check "create with an unknown option is bad usage" exits_2 "$S" create bee "$here/manifests/mintswarm-dev-bee.json" --confirm
check "create with --unconfirmed-key is bad usage" \
  exits_2 "$S" create keeper "$here/manifests/mintswarm-dev-keeper.json" --unconfirmed-key
check "prepare is gone" exits_2 "$S" prepare
check "convert is gone" exits_2 "$S" convert "$CODE" 0123
check "create refuses a missing manifest" refused_early "no such manifest" "$S" create bee "$sandbox/manifests/none.json"
printf '[]\n' > "$sandbox/manifests/array.json"
check "create refuses a manifest that is not an object" refused_early "is not a JSON object" "$S" create bee "$sandbox/manifests/array.json"
check "create without a role is bad usage" exits_2 "$S" create "$here/manifests/mintswarm-dev-bee.json"
check "create refuses an unknown role" \
  refused_early "no profile for the role 'mintswarm-dev-bee'" "$S" create mintswarm-dev-bee "$(manifest_copy mintswarm-dev-bee)"
check "create refuses an App name that is not a slug" \
  refused_early "unexpected App name" "$S" create bee "$(manifest_copy mintswarm-dev-bee '.name = "mintswarm_other"')"
check "create refuses a localhost redirect_url" \
  refused_early "must be http://127.0.0.1:PORT/" "$S" create bee "$(manifest_copy mintswarm-dev-bee '.redirect_url = "http://localhost:8765/"')"
check "create refuses an https redirect_url" \
  refused_early "must be http://127.0.0.1:PORT/" "$S" create bee "$(manifest_copy mintswarm-dev-bee '.redirect_url = "https://127.0.0.1:8765/"')"
check "create refuses a redirect_url without a port" \
  refused_early "must be http://127.0.0.1:PORT/" "$S" create bee "$(manifest_copy mintswarm-dev-bee '.redirect_url = "http://127.0.0.1/"')"
check "create refuses a redirect port below 1024" \
  refused_early "from 1024 to 65535" "$S" create bee "$(manifest_copy mintswarm-dev-bee '.redirect_url = "http://127.0.0.1:80/"')"
check "create refuses a public App" \
  refused_early '"public": false' "$S" create bee "$(manifest_copy mintswarm-dev-bee '.public = true')"
check "create refuses an invalid MSW_MANIFEST_TIMEOUT" \
  refused_early "MSW_MANIFEST_TIMEOUT must be a whole number" env MSW_MANIFEST_TIMEOUT=0 MSW_APP_CONFIG="$sandbox/none/bee-app.json" \
  "$S" create bee "$(manifest_copy mintswarm-dev-bee)"

# mintswarm-dev-bee: the bee-app.json the later checks use.
m_dev="$(manifest_copy mintswarm-dev-bee)"
lport="$(port_of "$m_dev")"
home_files > "$sandbox/home-before"
calls="$(conversions)"
check "create mintswarm-dev-bee: the listener starts" start_create c-dev env MSW_STUB_CONV_MANIFEST="$m_dev" "$S" create bee "$m_dev"
page="$(create_page)"
check "the page is ~/.config/mintswarm/create-mintswarm-dev-bee.html, mode 0600" \
  eq "$page|$(ls -ld "$page" | cut -c1-10)" "$HOME/.config/mintswarm/create-mintswarm-dev-bee.html|-rw-------"
probe page "$page" > "$sandbox/page-dev.json" || true
state="$(jq -r '.action | sub("^.*[?]state="; "")' "$sandbox/page-dev.json")"
page_action() { jq -r .action "$sandbox/page-dev.json" | grep -E '^https://github\.com/organizations/mintswarm/settings/apps/new\?state=[0-9a-f]{32}$' >/dev/null; }
check "the page posts to the organisation's new-App form with a random state" page_action
check "the page carries the manifest, submits itself and has a button" \
  eq "$(jq -c --slurpfile m "$m_dev" '[.manifest == $m[0], .autosubmit, .button]' "$sandbox/page-dev.json")" '[true,true,true]'
check "the create output says an owner of the organisation must be signed in" \
  present "signed in as an owner of the mintswarm organisation" "$create_out.out"
check "the state is in no argv" absent "$state" "$argv_log"
check "the matching redirect is accepted" accept dev
check "create mintswarm-dev-bee succeeds" created
check "with one conversion call" eq "$(conversions)" "$((calls + 1))"
home_files > "$sandbox/home-after"
check "HOME gains only bee-app.json, and the page is gone" \
  eq "$(LC_ALL=C comm -13 "$sandbox/home-before" "$sandbox/home-after")" "./.config/mintswarm/bee-app.json"
check "bee-app.json holds the identifiers, the bot user id, the key store and the confirmation kind" \
  eq "$(jq -c 'keys' "$MSW_APP_CONFIG")" '["app_id","bot_user_id","client_id","key_confirm","key_fingerprint","key_store","keychain_service","slug"]'
check "bee-app.json records the bot user id GitHub gave for mintswarm-dev-bee[bot]" eq "$(jq -c .bot_user_id "$MSW_APP_CONFIG")" 359856778
check "bee-app.json: mintswarm-dev-bee's slug and service, the keychain, no confirmation" \
  eq "$(jq -r '[.slug, .keychain_service, .key_store, .key_confirm] | join(" ")' "$MSW_APP_CONFIG")" \
     "mintswarm-dev-bee mintswarm-dev-bee-private-key keychain none"
check "bee-app.json records the key's fingerprint" \
  eq "$(jq -r .key_fingerprint "$MSW_APP_CONFIG")" "SHA256:$(fingerprint_of "$keys/key1.pem")"
check "bee-app.json holds no secret" absent selftest-client-secret-value "$MSW_APP_CONFIG"
check "no secret anywhere under HOME" \
  sh -c '! grep -rqE "selftest-client-secret|selftest-webhook|PRIVATE KEY" "$1"' sh "$HOME"
check "key base64 in no argv" absent "$key1_b64" "$argv_log"
check "key PEM in no argv" absent "$key1_line" "$argv_log"
check "no PRIVATE KEY in any argv" absent "PRIVATE KEY" "$argv_log"
check "key reaches security -i on stdin" present "-w $key1_b64" "$MSW_STUB_STATE/stdin-security.log"
dev_kc_line() {  # mintswarm-dev-bee's item: its label, -U and no -T, as before
  local l
  l="$(kc_adds ' -s mintswarm-dev-bee-private-key ')"
  printf '%s\n' "$l"
  [ "$(printf '%s\n' "$l" | grep -c .)" = 1 ] || return 1
  printf '%s\n' "$l" | grep -qF -- '-U -s mintswarm-dev-bee-private-key ' || return 1
  printf '%s\n' "$l" | grep -qF -- ' -l "mintswarm-dev-bee GitHub App private key" -w ' || return 1
  ! printf '%s\n' "$l" | grep -qF -- ' -T '
}
check "mintswarm-dev-bee's Keychain item: its label quoted, -U and no -T" dev_kc_line
check "TMPDIR is empty after create" tmp_empty

# mintswarm-dev-keeper: the listener, and an item and a config of its own.
cp "$MSW_APP_CONFIG" "$sandbox/bee-app.before"
dev_item() { jq -r --arg k "mintswarm-dev-bee-private-key/$CLIENT_ID" '.[$k]' "$MSW_STUB_STATE/keychain.json"; }
dev_item_before="$(dev_item)"
keeper_cfg="$HOME/.config/mintswarm/keeper-app.json"
m_st="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_st")"
home_files > "$sandbox/home-before"
calls="$(conversions)"
check "create mintswarm-dev-keeper: the listener starts" \
  start_create c-st env MSW_STUB_CONV_SLUG=mintswarm-dev-keeper MSW_STUB_CONV_MANIFEST="$m_st" "$S" create keeper "$m_st"
state="$(create_state)" || state=""
check "the listening line names 127.0.0.1 and the manifest's port" \
  present "listening on 127.0.0.1:$lport; open $HOME/.config/mintswarm/create-mintswarm-dev-keeper.html in the browser" "$create_out.err"
check "the listener answers on 127.0.0.1 (the next two checks are not vacuous)" probe connect 127.0.0.1 "$lport" "$wait_ceiling"
refuses "the listener does not answer on [::1]" probe connect ::1 "$lport"
refuses "the listener does not answer on 127.0.0.2 (decisive on Linux)" probe connect 127.0.0.2 "$lport"
check "a wrong state is rejected" rejected wrong-state "/?code=$CODE&state=00000000000000000000000000000000"
check "a missing state is rejected" rejected no-state "/?code=$CODE"
check "an extra parameter is rejected" rejected extra "/?code=$CODE&state=$state&x=1"
check "a repeated parameter is rejected" rejected repeated "/?code=$CODE&code=$CODE&state=$state"
check "another path is rejected" rejected path "/x?code=$CODE&state=$state"
check "a malformed code with the right state is rejected" rejected bad-code "/?code=bad%2Fcode&state=$state"
check "a code with a trailing newline is rejected" rejected nl-code "/?code=$CODE%0A&state=$state"
check "a state with a trailing newline is rejected" rejected nl-state "/?code=$CODE&state=$state%0A"
check "another Host is rejected" rejected host "/?code=$CODE&state=$state" "evil.example:$lport"
reasons_logged() {
  local r
  for r in "wrong state" "unexpected parameters" "wrong path" "malformed code" "unexpected Host"; do
    grep -qF "manifest-listener.py: rejected a request: $r" "$create_out.err" || { echo "no line for: $r"; return 1; }
  done
}
check "each rejection is logged with its reason" reasons_logged
check "no conversion before the matching redirect" eq "$(conversions)" "$calls"
check "the matching redirect is accepted, with localhost as Host" accept keeper "localhost:$lport"
check "create mintswarm-dev-keeper succeeds" created
check "with exactly one conversion call" eq "$(conversions)" "$((calls + 1))"
refuses "the listener is gone after the conversion" probe connect 127.0.0.1 "$lport"
home_files > "$sandbox/home-after"
check "HOME gains only keeper-app.json" \
  eq "$(LC_ALL=C comm -13 "$sandbox/home-before" "$sandbox/home-after")" "./.config/mintswarm/keeper-app.json"
check "bee-app.json is byte-identical" cmp "$sandbox/bee-app.before" "$MSW_APP_CONFIG"
check "mintswarm-dev-bee's Keychain item is unchanged" eq "$(dev_item)" "$dev_item_before"
check "keeper-app.json holds exactly the identifiers, the bot user id, the key store and the confirmation kind" \
  eq "$(jq -c 'keys' "$keeper_cfg")" '["app_id","bot_user_id","client_id","key_confirm","key_fingerprint","key_store","keychain_service","slug"]'
check "keeper-app.json: the keeper's slug and service, the keychain, no confirmation" \
  eq "$(jq -r '[.slug, .keychain_service, .key_store, .key_confirm] | join(" ")' "$keeper_cfg")" \
     "mintswarm-dev-keeper mintswarm-dev-keeper-private-key keychain none"
check "keeper-app.json records the key's fingerprint" \
  eq "$(jq -r .key_fingerprint "$keeper_cfg")" "SHA256:$(fingerprint_of "$keys/key1.pem")"
check "the stub keychain holds the key under the keeper's service" \
  eq "$(jq -r --arg k "mintswarm-dev-keeper-private-key/$CLIENT_ID" '.[$k]' "$MSW_STUB_STATE/keychain.json")" "$key1_b64"
keeper_kc_line() {  # the keeper's item: its label, -U and no -T, as mintswarm-dev-bee's
  local l
  l="$(kc_adds ' -s mintswarm-dev-keeper-private-key ')"
  printf '%s\n' "$l"
  [ "$(printf '%s\n' "$l" | grep -c .)" = 1 ] || return 1
  printf '%s\n' "$l" | grep -qF -- '-U -s mintswarm-dev-keeper-private-key ' || return 1
  printf '%s\n' "$l" | grep -qF -- ' -l "mintswarm-dev-keeper GitHub App private key" -w ' || return 1
  ! printf '%s\n' "$l" | grep -qF -- ' -T '
}
check "the keeper's Keychain item: its own label quoted, -U and no -T" keeper_kc_line
check "create's output holds no key line" absent "$key1_line" "$sandbox/c-dev.out" "$sandbox/c-dev.err" "$sandbox/c-st.out" "$sandbox/c-st.err"
check "create's output holds no PRIVATE KEY" absent "PRIVATE KEY" "$sandbox/c-dev.out" "$sandbox/c-dev.err" "$sandbox/c-st.out" "$sandbox/c-st.err"
check "create's output holds no client or webhook secret" \
  sh -c '! grep -qE "selftest-client-secret|selftest-webhook" "$@"' sh "$sandbox"/c-dev.* "$sandbox"/c-st.*
check "create prints the slug, id, client id, store, confirmation, fingerprint and config" \
  sh -c 'grep -qF "created: app mintswarm-dev-keeper (id 5874301, client $2, bot user 359856778)" "$1" \
         && grep -qF "key in the keychain key store, confirmation: none" "$1" \
         && grep -qF "key fingerprint SHA256:" "$1" && grep -qF "identifiers: $3" "$1" \
         && grep -qF "README.md, Keeper" "$1"' sh "$sandbox/c-st.out" "$CLIENT_ID" "$keeper_cfg"

# Refusals once the keeper exists.
check "a second keeper create is refused because its config exists" \
  refused_early "keeper-app.json exists" "$S" create keeper "$(manifest_copy mintswarm-dev-keeper)"
check "a second bee create is refused because bee-app.json exists" \
  refused_early "bee-app.json exists" "$S" create bee "$(manifest_copy mintswarm-dev-bee)"
check "the keeper's config set to bee-app.json is refused" \
  refused_early "is the bee's config" env MSW_KEEPER_CONFIG="$MSW_APP_CONFIG" "$S" create keeper "$(manifest_copy mintswarm-dev-keeper)"
check "the keeper's config set to ~/.config/mintswarm/bee-app.json is refused, whatever MSW_APP_CONFIG says" \
  refused_early "is the bee's config" env MSW_APP_CONFIG="$sandbox/none/bee-app.json" \
  MSW_KEEPER_CONFIG="$HOME/.config/../.config/mintswarm/bee-app.json" "$S" create keeper "$(manifest_copy mintswarm-dev-keeper)"
check "the bee's config set to the keeper's is refused" \
  refused_early "is the keeper's config" env MSW_APP_CONFIG="$keeper_cfg" "$S" create bee "$(manifest_copy mintswarm-dev-bee)"

# A conversion for another App stores nothing.
m_mis="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_mis")"
cp "$MSW_STUB_STATE/keychain.json" "$sandbox/keychain.before"
check "create with a slug mismatch: the listener starts" \
  start_create c-mis env MSW_KEEPER_CONFIG="$sandbox/mis/keeper-app.json" MSW_STUB_CONV_SLUG=someone-else \
  MSW_STUB_CONV_MANIFEST="$m_mis" "$S" create keeper "$m_mis"
state="$(create_state)" || state=""
check "its redirect is accepted" accept mis
check "a slug mismatch fails and names the App's id" failed_saying "GitHub created the App someone-else (id 5874301)"
check "and says to delete it" present "delete it (organisation settings, GitHub Apps)" "$create_out.err"
check "and writes no config" test ! -e "$sandbox/mis/keeper-app.json"
check "and stores no key" cmp "$sandbox/keychain.before" "$MSW_STUB_STATE/keychain.json"

# The key and the config are stored first: a failed bot user lookup leaves a config without bot_user_id,
# with a warning and the bot-id command to run next.
bu_case() {  # bu_case NAME STUB_ENV: a keeper create whose users call is answered as STUB_ENV says
  local name="$1" stub="$2" m
  m="$(manifest_copy mintswarm-dev-keeper)"
  lport="$(port_of "$m")"
    check "create with $name: the listener starts" \
    start_create "c-$name" env MSW_KEEPER_CONFIG="$sandbox/$name/keeper-app.json" MSW_STUB_CONV_SLUG=mintswarm-dev-keeper \
    "$stub" MSW_STUB_CONV_MANIFEST="$m" "$S" create keeper "$m"
  state="$(create_state)" || state=""
  check "its redirect is accepted" accept "$name"
  check "it succeeds" created
  check "and warns that the config has no bot_user_id" \
    present "so $sandbox/$name/keeper-app.json has no bot_user_id" "$create_out.err"
  check "and prints the bot-id command to run next" \
    present "next: MSW_APP_CONFIG=$sandbox/$name/keeper-app.json $here/store-credentials.sh bot-id" "$create_out.out"
  check "and writes the config with every identifier but bot_user_id" \
    eq "$(jq -c 'keys' "$sandbox/$name/keeper-app.json")" '["app_id","client_id","key_confirm","key_fingerprint","key_store","keychain_service","slug"]'
  check "and stores the key under the keeper's service" \
    eq "$(jq -r --arg k "mintswarm-dev-keeper-private-key/$CLIENT_ID" '.[$k]' "$MSW_STUB_STATE/keychain.json")" "$key1_b64"
  check "after which bot-id records the id" \
    sh -c 'MSW_APP_CONFIG="$1" "$2" bot-id >/dev/null && test "$(jq -c .bot_user_id "$1")" = 359856778' \
    sh "$sandbox/$name/keeper-app.json" "$S"
}
bu_case users-fail MSW_STUB_BOT_FAIL=1
check "the failure is named in the warning" present "cannot read the bot user mintswarm-dev-keeper[bot] from GitHub" "$create_out.err"
bu_case users-user MSW_STUB_BOT_TYPE=User
check "an answer that is not a Bot is named in the warning" \
  present "GitHub's answer for mintswarm-dev-keeper[bot] is not that bot user" "$create_out.err"

# Permissions that differ from the manifest only warn: the key can be taken only once.
m_warn="$(manifest_copy mintswarm-dev-bee)"
lport="$(port_of "$m_warn")"
check "create with other permissions in the answer: the listener starts" \
  start_create c-warn env MSW_APP_CONFIG="$sandbox/warn/bee-app.json" MSW_STUB_CONV_MANIFEST="$here/manifests/mintswarm-dev-keeper.json" \
  "$S" create bee "$m_warn"
state="$(create_state)" || state=""
check "its redirect is accepted" accept warn
check "it succeeds" created
check "and warns that the permissions differ" present "warning: mintswarm-dev-bee's permissions differ from the manifest's" "$create_out.err"
check "and writes its config" test -f "$sandbox/warn/bee-app.json"

# Failures after the conversion say what is left behind.
m_put="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_put")"
check "create whose key store refuses the key: the listener starts" \
  start_create c-put env MSW_STUB_SECURITY_WRITE_FAIL=1 MSW_KEEPER_CONFIG="$sandbox/put/keeper-app.json" \
  MSW_STUB_CONV_SLUG=mintswarm-dev-keeper \
  MSW_STUB_CONV_MANIFEST="$m_put" "$S" create keeper "$m_put"
state="$(create_state)" || state=""
check "its redirect is accepted" accept put
check "it fails, saying the App exists and its key was not stored" \
  failed_saying "the App mintswarm-dev-keeper (id 5874301) exists on GitHub, but its key was not stored."
check "and writes no config" test ! -e "$sandbox/put/keeper-app.json"
m_rb="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_rb")"
check "create whose read-back fails (as from a locked keychain): the listener starts" \
  start_create c-rb env MSW_STUB_SECURITY_READ_FAIL=1 MSW_KEEPER_CONFIG="$sandbox/rb/keeper-app.json" \
  MSW_STUB_CONV_SLUG=mintswarm-dev-keeper MSW_STUB_CONV_MANIFEST="$m_rb" "$S" create keeper "$m_rb"
state="$(create_state)" || state=""
check "its redirect is accepted" accept rb
check "it fails, saying the App exists and its key is in the key store" \
  failed_saying "(id 5874301) exists on GitHub and its key is in the key store, but create did not finish."
check "and names the command that deletes the key" \
  present "MSW_KEY_STORE=keychain $here/key-store.sh delete mintswarm-dev-keeper-private-key $CLIENT_ID" "$create_out.err"
check "and writes no config" test ! -e "$sandbox/rb/keeper-app.json"
check "the listener's line comes before any instruction to open the page" \
  sh -c '! grep -qF "create-mintswarm-dev-keeper.html" "$1" && grep -qF "once the listener says it is listening" "$1"' sh "$create_out.out"

# Timeout, and a port held by another socket.
m_to="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_to")"
calls="$(curl_calls)"
check "create with a 2-second timeout: the listener starts" \
  start_create c-to env MSW_MANIFEST_TIMEOUT=2 MSW_KEEPER_CONFIG="$sandbox/to/keeper-app.json" "$S" create keeper "$m_to"
page="$(create_page)"
check "with no redirect, create fails within 60 seconds" failed_saying "no matching redirect within 2 seconds"
check "and calls no curl" eq "$(curl_calls)" "$calls"
check "and writes no config" test ! -e "$sandbox/to/keeper-app.json"
check "and removes the page" test ! -e "$page"
m_tr="$(manifest_copy mintswarm-dev-keeper)"
trickle_bounded() {  # a client sending a byte every 0.2 seconds is dropped within 9 seconds of connecting
                     # when create's timeout is 5: the timeout plus a 4-second margin, below the listener's
                     # 10-second per-request bound, so a listener that honoured only that bound fails. The client
                     # is started before create and connects as soon as the listening line appears, so no
                     # process start falls inside the 5 seconds; if the listener was still gone first, the
                     # case is run again, at most 3 attempts in all.
  local attempt=1 deadline tpid rc took
  lport="$(port_of "$m_tr")"
  while :; do
    rc=0
    python3 "$sandbox/setsid.py" python3 "$sandbox/probe.py" trickle "$sandbox/c-tr.$attempt.err" 30 \
      > "$sandbox/trickle.out" 2>&1 &
    tpid=$!
    bg_groups="$bg_groups $tpid"
    start_create "c-tr.$attempt" env MSW_MANIFEST_TIMEOUT=5 MSW_KEEPER_CONFIG="$sandbox/tr/keeper-app.json" \
      "$S" create keeper "$m_tr" || { kill -TERM -- "-$tpid" 2>/dev/null; return 1; }
    deadline=$((SECONDS + wait_ceiling))
    until grep -qE '^(connected|refused)' "$sandbox/trickle.out" 2>/dev/null || ! kill -0 "$tpid" 2>/dev/null; do
      [ "$SECONDS" -lt "$deadline" ] || { echo "the trickle client did not connect"; cat "$sandbox/trickle.out"; return 1; }
      sleep 0.1
    done
    finish_create || rc=$?
    deadline=$((SECONDS + wait_ceiling))
    while kill -0 "$tpid" 2>/dev/null; do
      [ "$SECONDS" -lt "$deadline" ] || { kill -TERM -- "-$tpid" 2>/dev/null || true; break; }
      sleep 0.1
    done
    wait "$tpid" 2>/dev/null || true
    cat "$create_out.out" "$create_out.err" "$sandbox/trickle.out"
    grep -qx connected "$sandbox/trickle.out" && break
    { grep -qx refused "$sandbox/trickle.out" && [ "$attempt" -lt 3 ]; } || return 1
    echo "the listener was gone before the client connected; retrying"
    attempt=$((attempt + 1))
  done
  { [ "$rc" -ne 0 ] && [ "$rc" -ne 124 ]; } || { echo "create's status: $rc"; return 1; }
  grep -qF "no matching redirect within 5 seconds" "$create_out.err" || return 1
  took="$(sed -n 's/^dropped after \([0-9]*\)\.[0-9] seconds$/\1/p' "$sandbox/trickle.out")"
  [ -n "$took" ] || { echo "the client was not dropped"; return 1; }
  [ "$took" -lt 9 ] || { echo "dropped only after $took seconds"; return 1; }
}
check "a client sending one byte at a time cannot keep the listener past its timeout" trickle_bounded
check "and nothing was converted or written" test ! -e "$sandbox/tr/keeper-app.json"
m_held="$(manifest_copy mintswarm-dev-keeper)"
held_port=""
held_pid=""
hold_port() {  # hold_port MANIFEST: a socket bound to 127.0.0.1 on MANIFEST's port, in the background, until it is
               # killed, with held_port set to that port. When another process took the port first, MANIFEST is
               # repointed and the bind retried, at most 3 attempts in all.
  local attempt=1 deadline
  held_port="$(port_of "$1")"
  while :; do
    python3 "$sandbox/setsid.py" python3 -c 'import socket, sys, time
s = socket.socket()
s.bind(("127.0.0.1", int(sys.argv[1])))
s.listen(1)
print("held", flush=True)
time.sleep(600)' "$held_port" > "$sandbox/held.out" 2>&1 &
    held_pid=$!
    bg_groups="$bg_groups $held_pid"
    deadline=$((SECONDS + wait_ceiling))
    until grep -qx held "$sandbox/held.out" 2>/dev/null; do
      if ! kill -0 "$held_pid" 2>/dev/null; then
        grep -qx held "$sandbox/held.out" && return 0
        [ "$attempt" -lt 3 ] || { cat "$sandbox/held.out"; return 1; }
        break
      fi
      [ "$SECONDS" -lt "$deadline" ] || { cat "$sandbox/held.out"; return 1; }
      sleep 0.1
    done
    grep -qx held "$sandbox/held.out" && return 0
    wait "$held_pid" 2>/dev/null || true
    echo "port $held_port was taken before it could be held; retrying"
    held_port="$(repoint "$1")" || return 1
    attempt=$((attempt + 1))
  done
}
check "another socket holds a port" hold_port "$m_held"
check "with the port held, create fails before listening" \
  refused_early "cannot listen on 127.0.0.1:$held_port" env MSW_KEEPER_CONFIG="$sandbox/held/keeper-app.json" "$S" create keeper "$m_held"
kill -TERM -- "-$held_pid" 2>/dev/null || true
wait "$held_pid" 2>/dev/null || true

# macOS: another key store is taken for the keeper as for mintswarm-dev-bee.
mf_env=(HOME="$sandbox/macfile" MSW_KEY_STORE=file)
mkdir -p "$sandbox/macfile"
m_mf="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_mf")"
check "on macOS the keeper's create with MSW_KEY_STORE=file: the listener starts" \
  start_create c-mf env "${mf_env[@]}" MSW_STUB_CONV_SLUG=mintswarm-dev-keeper MSW_STUB_CONV_MANIFEST="$m_mf" \
  "$S" create keeper "$m_mf"
state="$(create_state)" || state=""
check "its redirect is accepted" accept mf
check "it succeeds" created
check "and records the file store and no confirmation" \
  eq "$(jq -r '[.key_store, .key_confirm] | join(" ")' "$sandbox/macfile/.config/mintswarm/keeper-app.json")" "file none"
check "the key is in the file store under the keeper's service" \
  cmp "$keys/key1.pem" "$sandbox/macfile/.config/mintswarm/keys/mintswarm-dev-keeper-private-key@$CLIENT_ID"

# Linux: the keeper is created as on macOS, into the first available store.
lx_env=(HOME="$sandbox/lx" MSW_STUB_UNAME=Linux DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent)
mkdir -p "$sandbox/lx"
m_lx="$(manifest_copy mintswarm-dev-keeper)"
lport="$(port_of "$m_lx")"
check "on Linux the keeper's create: the listener starts" \
  start_create c-lx env "${lx_env[@]}" MSW_STUB_CONV_SLUG=mintswarm-dev-keeper MSW_STUB_CONV_MANIFEST="$m_lx" \
  "$S" create keeper "$m_lx"
state="$(create_state)" || state=""
check "its redirect is accepted" accept lx
check "it succeeds" created
check "and records the secret-service store and no confirmation" \
  eq "$(jq -r '[.key_store, .key_confirm] | join(" ")' "$sandbox/lx/.config/mintswarm/keeper-app.json")" "secret-service none"

# create envoy: the same flow, writing the key-less config, with no key store touched or needed.
ec_root="$sandbox/envoy-create"
mkdir -p "$ec_root"
ec_three="{\"app_id\":5874301,\"client_id\":\"$CLIENT_ID\",\"slug\":\"mintswarm-dev-envoy\"}"
ec_conv='["-q","-fsS","-X","POST","-H","Accept: application/vnd.github+json","-K","-"]'
ms_configs() {  # mintswarm's own role configs under ~/.config/mintswarm/, or "absent" for each missing one
  local r f
  for r in bee keeper envoy; do
    f="$HOME/.config/mintswarm/$r-app.json"
    printf '%s: ' "$r"
    if [ -e "$f" ]; then cat "$f"; else echo absent; fi
  done
}
ms_configs > "$sandbox/ms-configs.before"

# (a) With a key store available, its own config outside HOME.
m_ea="$(manifest_copy mintswarm-dev-envoy)"
lport="$(port_of "$m_ea")"
home_files > "$sandbox/home-before"
cp "$MSW_STUB_STATE/keychain.json" "$sandbox/keychain.before-envoy"
ec_ks="$(key_store_calls)"
ec_dirs="$(dir_state "$HOME/.config/mintswarm/keys") $(dir_state "$HOME/.config/mintswarm/credstore")"
ec_argv_start="$(wc -l < "$argv_log" | tr -d ' ')"
check "create envoy: the listener starts" \
  start_create c-env-a env MSW_ENVOY_CONFIG="$ec_root/a/envoy-app.json" MSW_STUB_CONV_SLUG=mintswarm-dev-envoy \
  MSW_STUB_CONV_MANIFEST="$m_ea" "$S" create envoy "$m_ea"
state="$(create_state)" || state=""
check "its redirect is accepted" accept env-a
check "create envoy succeeds" created
check "its config holds exactly app_id, slug and client_id" config_is "$ec_root/a/envoy-app.json" "$ec_three"
check "it called no key-store command" eq "$(key_store_calls)" "$ec_ks"
check "the stub keychain is byte-identical" cmp "$sandbox/keychain.before-envoy" "$MSW_STUB_STATE/keychain.json"
check "the keys and credstore directories are as before" \
  eq "$(dir_state "$HOME/.config/mintswarm/keys") $(dir_state "$HOME/.config/mintswarm/credstore")" "$ec_dirs"
check "its only curl call is the conversion POST: no bot user is read" \
  eq "$(tail -n "+$((ec_argv_start + 1))" "$argv_log" | jq -c 'select(.cmd == "curl") | .argv')" "$ec_conv"
check "it warns of no permissions or events" sh -c '! grep -qF "differ from the manifest" "$1"' sh "$create_out.err"
home_files > "$sandbox/home-after"
check "HOME's files are unchanged" cmp "$sandbox/home-before" "$sandbox/home-after"

# (b) With no key store at all: a fresh HOME on Linux, with no bus, pass store or credentials.
ec_home_b="$ec_root/home-b"
mkdir -p "$ec_home_b"
check "in that HOME, key-store.sh backend fails" \
  fails_saying "set MSW_KEY_STORE to one of" env HOME="$ec_home_b" MSW_STUB_UNAME=Linux "$here/key-store.sh" backend
m_eb="$(manifest_copy mintswarm-dev-envoy)"
lport="$(port_of "$m_eb")"
ec_ks="$(key_store_calls)"
check "create envoy with no key store: the listener starts" \
  start_create c-env-b env HOME="$ec_home_b" MSW_STUB_UNAME=Linux MSW_ENVOY_CONFIG="$ec_root/b/envoy-app.json" \
  MSW_STUB_CONV_SLUG=mintswarm-dev-envoy MSW_STUB_CONV_MANIFEST="$m_eb" "$S" create envoy "$m_eb"
state="$(create_state)" || state=""
check "its redirect is accepted" accept env-b
check "create envoy with no key store succeeds" created
check "with the same three-key config" config_is "$ec_root/b/envoy-app.json" "$ec_three"
check "and no key-store command" eq "$(key_store_calls)" "$ec_ks"
check "and no keys or credstore directory" \
  sh -c 'test ! -e "$1/.config/mintswarm/keys" && test ! -e "$1/.config/mintswarm/credstore"' sh "$ec_home_b"

# (c) Neither run shows or keeps a key or a secret.
check "create envoy's output holds no PRIVATE KEY" absent "PRIVATE KEY" "$sandbox"/c-env-a.* "$sandbox"/c-env-b.*
check "nor a key line" absent "$key1_line" "$sandbox"/c-env-a.* "$sandbox"/c-env-b.*
check "nor a client or webhook secret" \
  sh -c '! grep -qE "selftest-client-secret|selftest-webhook" "$@"' sh "$sandbox"/c-env-a.* "$sandbox"/c-env-b.*
check "neither HOME holds a key or a secret" \
  sh -c '! grep -rqE "selftest-client-secret|selftest-webhook|PRIVATE KEY" "$1" "$2"' sh "$HOME" "$ec_home_b"
check "the key's base64 is in no argv" absent "$key1_b64" "$argv_log"

# (d) The steps that follow.
check "create envoy names Device Flow" present "enable Device Flow in the App's settings" "$sandbox/c-env-a.out"
check "and installing the App" present "next: install the App on mintswarm/mintswarm" "$sandbox/c-env-a.out"
check "and says the key was discarded" present "were discarded, never stored" "$sandbox/c-env-a.out"
check "and prints the slug, id, client id and config" \
  sh -c 'grep -qF "created: app mintswarm-dev-envoy (id 5874301, client $2)" "$1" && grep -qF "identifiers: $3" "$1"' \
  sh "$sandbox/c-env-a.out" "$CLIENT_ID" "$ec_root/a/envoy-app.json"
check "and asks for no deletion" sh -c '! grep -qi delete "$@"' sh "$sandbox"/c-env-a.* "$sandbox"/c-env-b.*
check "and prints no use: line without --manifests" sh -c '! grep -q "^use:" "$1"' sh "$sandbox/c-env-a.out"

# (e) Refusals, before anything is shown.
mkdir -p "$ec_root/e"
printf '%s\n' "$ec_three" > "$ec_root/e/envoy-app.json"
cp "$ec_root/e/envoy-app.json" "$sandbox/envoy-e.before"
check "create envoy refuses an existing envoy config" \
  refused_early "envoy-app.json exists" env MSW_ENVOY_CONFIG="$ec_root/e/envoy-app.json" \
  "$S" create envoy "$(manifest_copy mintswarm-dev-envoy)"
check "which is unchanged" cmp "$sandbox/envoy-e.before" "$ec_root/e/envoy-app.json"
cp "$MSW_APP_CONFIG" "$sandbox/envoy-create-bee.before"
cp "$keeper_cfg" "$sandbox/envoy-create-keeper.before"
check "create envoy refuses the bee's config" \
  refused_early "is the bee's config" env MSW_ENVOY_CONFIG="$MSW_APP_CONFIG" "$S" create envoy "$(manifest_copy mintswarm-dev-envoy)"
check "create envoy refuses the keeper's config" \
  refused_early "is the keeper's config" env MSW_ENVOY_CONFIG="$keeper_cfg" "$S" create envoy "$(manifest_copy mintswarm-dev-envoy)"
check "create envoy refuses a path with .. to the bee's config" \
  refused_early "must not hold .." env MSW_ENVOY_CONFIG="$HOME/missing/../.config/mintswarm/bee-app.json" \
  "$S" create envoy "$(manifest_copy mintswarm-dev-envoy)"
check "and creates no directory" test ! -e "$HOME/missing"
check "the bee's config is byte-identical" cmp "$sandbox/envoy-create-bee.before" "$MSW_APP_CONFIG"
check "the keeper's config is byte-identical" cmp "$sandbox/envoy-create-keeper.before" "$keeper_cfg"

# (f) The App exists but its config cannot be written: the envoy command writes it, and the App stays.
printf 'not a directory\n' > "$ec_root/f-file"
m_ef="$(manifest_copy mintswarm-dev-envoy)"
lport="$(port_of "$m_ef")"
check "create envoy whose config cannot be written: the listener starts" \
  start_create c-env-f env MSW_ENVOY_CONFIG="$ec_root/f-file/envoy-app.json" MSW_STUB_CONV_SLUG=mintswarm-dev-envoy \
  MSW_STUB_CONV_MANIFEST="$m_ef" "$S" create envoy "$m_ef"
state="$(create_state)" || state=""
check "its redirect is accepted" accept env-f
check "it fails, saying the App exists and its config was not written" \
  failed_saying "the App mintswarm-dev-envoy (id 5874301) exists on GitHub, but its config was not written."
check "and names the envoy command that writes the config" \
  present "MSW_ENVOY_CONFIG=$ec_root/f-file/envoy-app.json $here/store-credentials.sh envoy mintswarm-dev-envoy --app-id 5874301 --client-id $CLIENT_ID" \
  "$create_out.err"
check "and mentions no key" sh -c '! grep -qwi key "$@"' sh "$sandbox"/c-env-f.*
check "and asks for no deletion of the App" sh -c '! grep -qi delete "$@"' sh "$sandbox"/c-env-f.*

# A conversion for another App, before the envoy's recovery command is known: the App may exist, delete it.
m_emis="$(manifest_copy mintswarm-dev-envoy)"
lport="$(port_of "$m_emis")"
ec_ks="$(key_store_calls)"
check "create envoy with a slug mismatch: the listener starts" \
  start_create c-env-mis env MSW_ENVOY_CONFIG="$ec_root/mis/envoy-app.json" MSW_STUB_CONV_SLUG=someone-else \
  MSW_STUB_CONV_MANIFEST="$m_emis" "$S" create envoy "$m_emis"
state="$(create_state)" || state=""
check "its redirect is accepted" accept env-mis
check "it fails, saying the App may exist on GitHub" \
  failed_saying "the App someone-else (id 5874301) may exist on GitHub, but its config was not written."
check "and says to delete it" present "delete it (organisation settings, GitHub Apps) and run create again." "$create_out.err"
check "and names no envoy command" sh -c '! grep -qF "store-credentials.sh envoy" "$@"' sh "$sandbox"/c-env-mis.*
check "and writes no config" test ! -e "$ec_root/mis"
check "and calls no key-store command" eq "$(key_store_calls)" "$ec_ks"

# (g) An adopting project's manifests, in a directory of its own.
acme="$sandbox/acme-apps"
mkdir -p "$acme"
acme_manifest() {  # acme_manifest SOURCE NAME URL OUT: SOURCE's manifest named NAME, for URL, redirecting to a free port
  jq --arg n "$2" --arg u "$3" --arg r "http://127.0.0.1:$(free_port)/" '.name = $n | .url = $u | .redirect_url = $r' \
    "$here/manifests/$1.json" > "$4"
}
acme_manifest mintswarm-dev-bee acme-bee https://github.com/acme/widgets "$acme/bee.json"
acme_manifest mintswarm-dev-envoy acme-envoy https://github.com/acme/widgets "$acme/envoy.json"
acme_cfgs="$HOME/.config/mintswarm/acme/widgets"
lport="$(port_of "$acme/bee.json")"
check "create bee --manifests: the listener starts" \
  start_create c-man-bee env MSW_STUB_CONV_OWNER=acme MSW_STUB_CONV_SLUG=acme-bee MSW_STUB_CONV_MANIFEST="$acme/bee.json" \
  "$S" create bee --manifests "$acme"
probe page "$(create_page)" > "$sandbox/page-acme.json" || true
state="$(jq -r '.action | sub("^.*[?]state="; "")' "$sandbox/page-acme.json")"
check "its page posts to acme's new-App form" \
  sh -c 'jq -r .action "$1" | grep -qE "^https://github\.com/organizations/acme/settings/apps/new\?state=[0-9a-f]{32}$"' \
  sh "$sandbox/page-acme.json"
check "its redirect is accepted" accept man-bee
check "create bee --manifests succeeds" created
check "it writes acme's bee config under ~/.config/mintswarm/acme/widgets/, with acme-bee's slug and service" \
  eq "$(jq -r '[.slug, .keychain_service] | join(" ")' "$acme_cfgs/bee-app.json")" "acme-bee acme-bee-private-key"
check "it prints the use: line with MSW_REPO, MSW_APP_CONFIG and --repo" \
  present "use: MSW_REPO=acme/widgets MSW_APP_CONFIG=$acme_cfgs/bee-app.json for the shell scripts here; mintswarm-server and the runner tools take MSW_APP_CONFIG=$acme_cfgs/bee-app.json and --repo acme/widgets instead of MSW_REPO" \
  "$sandbox/c-man-bee.out"
lport="$(port_of "$acme/envoy.json")"
ec_ks="$(key_store_calls)"
check "create envoy --manifests: the listener starts" \
  start_create c-man-env env MSW_STUB_CONV_OWNER=acme MSW_STUB_CONV_SLUG=acme-envoy MSW_STUB_CONV_MANIFEST="$acme/envoy.json" \
  "$S" create envoy --manifests "$acme"
state="$(create_state)" || state=""
check "its redirect is accepted" accept man-env
check "create envoy --manifests succeeds" created
check "it writes exactly the three keys to acme's envoy config" \
  config_is "$acme_cfgs/envoy-app.json" "{\"app_id\":5874301,\"client_id\":\"$CLIENT_ID\",\"slug\":\"acme-envoy\"}"
check "with no key-store call" eq "$(key_store_calls)" "$ec_ks"
check "and prints the use: line with MSW_ENVOY_CONFIG" \
  present "use: MSW_REPO=acme/widgets MSW_ENVOY_CONFIG=$acme_cfgs/envoy-app.json" "$sandbox/c-man-env.out"
case_dir="$sandbox/case-apps"
mkdir -p "$case_dir"
acme_manifest mintswarm-dev-envoy acme-two-envoy https://github.com/Acme-Two/gadgets "$case_dir/envoy.json"
lport="$(port_of "$case_dir/envoy.json")"
check "create envoy --manifests with Acme-Two in the url and acme-two from GitHub: the listener starts" \
  start_create c-man-case env MSW_STUB_CONV_OWNER=acme-two MSW_STUB_CONV_SLUG=acme-two-envoy \
  MSW_STUB_CONV_MANIFEST="$case_dir/envoy.json" "$S" create envoy --manifests "$case_dir"
state="$(create_state)" || state=""
check "its redirect is accepted" accept man-case
check "the owner matches ignoring case" created
check "the config is under the url's spelling" \
  config_is "$HOME/.config/mintswarm/Acme-Two/gadgets/envoy-app.json" \
  "{\"app_id\":5874301,\"client_id\":\"$CLIENT_ID\",\"slug\":\"acme-two-envoy\"}"
check "as identifiers: prints it" \
  present "identifiers: $HOME/.config/mintswarm/Acme-Two/gadgets/envoy-app.json" "$sandbox/c-man-case.out"
ms_configs > "$sandbox/ms-configs.after"
check "mintswarm's own bee, keeper and envoy configs are as before" cmp "$sandbox/ms-configs.before" "$sandbox/ms-configs.after"

# (h) Refusals of the manifests form, before anything is shown.
check "create --manifests refuses a missing DIR/ROLE.json" \
  refused_early "no such manifest: $acme/keeper.json" "$S" create keeper --manifests "$acme"
for bad_url in https://example.com/acme/widgets https://github.com/acme; do
  bad_dir="$sandbox/bad-url-$(printf '%s' "$bad_url" | tr -c 'A-Za-z0-9' '-')"
  mkdir -p "$bad_dir"
  acme_manifest mintswarm-dev-bee acme-bee "$bad_url" "$bad_dir/bee.json"
  check "create --manifests refuses the url $bad_url" \
    refused_early "url in $bad_dir/bee.json must be https://github.com/OWNER/NAME" "$S" create bee --manifests "$bad_dir"
done
cp "$acme_cfgs/bee-app.json" "$sandbox/acme-bee.before"
check "create --manifests refuses an existing project config" \
  refused_early "bee-app.json exists" "$S" create bee --manifests "$acme"
check "which is unchanged" cmp "$sandbox/acme-bee.before" "$acme_cfgs/bee-app.json"
other_owner="$sandbox/other-owner-apps"
mkdir -p "$other_owner"
acme_manifest mintswarm-dev-keeper acme-keeper https://github.com/acme/widgets "$other_owner/keeper.json"
lport="$(port_of "$other_owner/keeper.json")"
ls -A "$acme_cfgs" > "$sandbox/acme-cfgs.before"
cp "$MSW_STUB_STATE/keychain.json" "$sandbox/keychain.before-owner"
ec_ks="$(key_store_calls)"
check "create keeper --manifests whose conversion answers another owner: the listener starts" \
  start_create c-man-owner env MSW_STUB_CONV_OWNER=someone-else MSW_STUB_CONV_SLUG=acme-keeper \
  MSW_STUB_CONV_MANIFEST="$other_owner/keeper.json" "$S" create keeper --manifests "$other_owner"
state="$(create_state)" || state=""
check "its redirect is accepted" accept man-owner
check "another owner fails and stores nothing" failed_saying "owned by 'someone-else', not acme-keeper owned by acme: nothing was stored"
check "and writes no config under ~/.config/mintswarm/acme/widgets/" \
  sh -c 'ls -A "$1" | cmp -s - "$2"' sh "$acme_cfgs" "$sandbox/acme-cfgs.before"
check "and calls no key-store command" eq "$(key_store_calls)" "$ec_ks"
check "and leaves the stub keychain byte-identical" cmp "$sandbox/keychain.before-owner" "$MSW_STUB_STATE/keychain.json"
check "create --manifests without DIR is bad usage" exits_2 "$S" create bee --manifests
check "create --manifests with an extra argument is bad usage" exits_2 "$S" create bee --manifests "$acme" extra

# (i) The README's places for the envoy and the manifests form.
check "README: Creating a role's App names the envoy, --manifests and --repo" \
  sh -c 'l="$(grep -F -- "- **Creating a role'"'"'s App:**" "$1")" && printf "%s" "$l" | grep -qF "\`envoy\`" \
         && grep -qF -- "create ROLE --manifests DIR" "$1" && grep -qF -- "--repo OWNER/NAME" "$1"' sh "$here/README.md"
check "README: the store-credentials.sh row describes create envoy" \
  sh -c 'grep -F "| \`store-credentials.sh create" "$1" | grep -qF "\`create envoy\`"' sh "$here/README.md"
check "README: the manifests/*.json row describes mintswarm-dev-envoy.json" \
  sh -c 'grep -F "| \`manifests/*.json\`" "$1" | grep -qF "\`mintswarm-dev-envoy.json\`"' sh "$here/README.md"
check "no 'create makes only' is left in README.md or store-credentials.sh" \
  sh -c '! grep -qF "create makes only" "$1" "$2"' sh "$here/README.md" "$S"

# Across every run of create.
create_curls() { tail -n "+$((create_argv_start + 1))" "$argv_log" | jq -c 'select(.cmd == "curl") | .argv'; }
check "every curl call of create is a conversion POST that reads its URL from stdin, or the public bot user read" \
  eq "$(create_curls | jq -c 'if index("-K") then . else map(sub("users/[A-Za-z0-9-]+%5Bbot%5D$"; "users/SLUG%5Bbot%5D")) end' | sort -u)" \
     "$(printf '%s\n' '["-q","-fsS","-H","Accept: application/vnd.github+json","https://api.github.com/users/SLUG%5Bbot%5D"]' \
          '["-q","-fsS","-X","POST","-H","Accept: application/vnd.github+json","-K","-"]' | sort -u)"
check "and the only URL curl got is the conversion's" \
  sh -c '! grep -v -e "^url = \"https://api.github.com/app-manifests/$2/conversions\"\$" -e "^--\$" -e "^\$" "$1"' \
  sh "$MSW_STUB_STATE/stdin-curl.log" "$CODE"
check "the code reached curl on stdin" present "app-manifests/$CODE/conversions" "$MSW_STUB_STATE/stdin-curl.log"
check "create made no gh call" eq "$(gh_calls)" "$create_gh_start"
check "the code is in no output of create, no argv, no response and nothing under HOME or TMPDIR" \
  absent "$CODE" "$sandbox"/c-*.out "$sandbox"/c-*.err "$argv_log" "$sandbox/probe" "$HOME" "$sandbox/lx" "$sandbox/macfile" \
  "$ec_home_b" "$TMPDIR"
check "TMPDIR is empty after the create runs" tmp_empty

# --- bot user id: bot-id ------------------------------------------------------

jq 'del(.bot_user_id)' "$MSW_APP_CONFIG" > "$sandbox/bot-id.json"
bot_id() { env MSW_APP_CONFIG="$sandbox/bot-id.json" "$S" bot-id; }
bot_id_argv_start="$(wc -l < "$argv_log" | tr -d ' ')"
check "bot-id records the bot user id" bot_id
check "as a number" eq "$(jq -c .bot_user_id "$sandbox/bot-id.json")" 359856778
check "and changes nothing else" \
  eq "$(jq -cS 'del(.bot_user_id)' "$sandbox/bot-id.json")" "$(jq -cS 'del(.bot_user_id)' "$MSW_APP_CONFIG")"
check "it reads users/mintswarm-dev-bee%5Bbot%5D with no credential" \
  eq "$(tail -n "+$((bot_id_argv_start + 1))" "$argv_log" | jq -c 'select(.cmd == "curl") | .argv')" \
     '["-q","-fsS","-H","Accept: application/vnd.github+json","https://api.github.com/users/mintswarm-dev-bee%5Bbot%5D"]'
check "bot-id records the id GitHub gives now" \
  sh -c 'MSW_STUB_BOT_ID=4242 MSW_APP_CONFIG="$1" "$2" bot-id >/dev/null && test "$(jq -c .bot_user_id "$1")" = 4242' \
  sh "$sandbox/bot-id.json" "$S"
cp "$sandbox/bot-id.json" "$sandbox/bot-id.before"
check "bot-id refuses an answer for another login" \
  fails_saying "is not that bot user: nothing was stored" env MSW_STUB_BOT_LOGIN='someone-else[bot]' MSW_APP_CONFIG="$sandbox/bot-id.json" "$S" bot-id
check "bot-id refuses an answer that is not a Bot" \
  fails_saying "is not that bot user: nothing was stored" env MSW_STUB_BOT_TYPE=User MSW_APP_CONFIG="$sandbox/bot-id.json" "$S" bot-id
check "bot-id refuses an id that is not a number" \
  fails_saying "holds no numeric id: nothing was stored" env MSW_STUB_BOT_ID=x7 MSW_APP_CONFIG="$sandbox/bot-id.json" "$S" bot-id
check "bot-id fails when GitHub cannot be read" \
  fails_saying "cannot read the bot user mintswarm-dev-bee[bot]" env MSW_STUB_CURL_FAIL=1 MSW_APP_CONFIG="$sandbox/bot-id.json" "$S" bot-id
check "and none of them changed the config" cmp "$sandbox/bot-id.before" "$sandbox/bot-id.json"
jq '.slug = "acme/bee"' "$sandbox/bot-id.json" > "$sandbox/bot-id-bad.json"
calls="$(curl_calls)"
check "bot-id refuses a malformed slug" fails_saying "has no usable slug" env MSW_APP_CONFIG="$sandbox/bot-id-bad.json" "$S" bot-id
check "before any curl call" eq "$(curl_calls)" "$calls"
check "bot-id with an argument is bad usage" exits_2 "$S" bot-id x

# --- envoy: an existing App's config -----------------------------------------

ENVOY=mintswarm-dev-envoy
envoy_read='["-q","-fsS","-H","Accept: application/vnd.github+json","https://api.github.com/apps/mintswarm-dev-envoy"]'
envoy_cfg() { printf '%s\n' "$sandbox/envoy/$1/envoy-app.json"; }  # envoy_cfg CASE: that case's own target
envoy_at() {  # envoy_at CASE ARGS...: store-credentials.sh envoy ARGS... writing to CASE's own target
  local case="$1"; shift
  env MSW_ENVOY_CONFIG="$(envoy_cfg "$case")" "$S" envoy "$@"
}
last_curl() { jq -c 'select(.cmd == "curl") | .argv' "$argv_log" | tail -n 1; }
envoy_case() {  # envoy_case COMMAND...: COMMAND succeeds, with no key-store call and the key directories as they were
  local calls keys_dir credstore_dir
  calls="$(key_store_calls)"
  keys_dir="$(dir_state "$HOME/.config/mintswarm/keys")"
  credstore_dir="$(dir_state "$HOME/.config/mintswarm/credstore")"
  "$@" || return 1
  eq "$(key_store_calls)" "$calls" || return 1
  eq "$(dir_state "$HOME/.config/mintswarm/keys")" "$keys_dir" || return 1
  eq "$(dir_state "$HOME/.config/mintswarm/credstore")" "$credstore_dir"
}
# A private App: GitHub's public record answers 404, so the arguments give the values.
check "a private App's config is written from --app-id and --client-id, at the default path" \
  envoy_case "$S" envoy "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "it holds exactly app_id, slug and client_id" \
  config_is "$HOME/.config/mintswarm/envoy-app.json" '{"app_id":2400001,"client_id":"Iv23liEnvoySelfTest","slug":"mintswarm-dev-envoy"}'
check "it read GitHub's public record with no credential" eq "$(last_curl)" "$envoy_read"
check "a private App without --app-id and --client-id is refused, naming both" \
  envoy_case fails_saying "give --app-id and --client-id, copied from the App's settings page" envoy_at none "$ENVOY"
check "and writes no config" test ! -e "$(envoy_cfg none)"
check "a private App with only --app-id is refused, naming --client-id" \
  envoy_case fails_saying "give --client-id, copied" envoy_at one "$ENVOY" --app-id 2400001
check "and writes no config" test ! -e "$(envoy_cfg one)"
check "a private App with only --client-id is refused, naming --app-id" \
  envoy_case fails_saying "give --app-id, copied" envoy_at other "$ENVOY" --client-id Iv23liEnvoySelfTest
check "and writes no config" test ! -e "$(envoy_cfg other)"

# A public App: its record gives the values, and arguments must agree with it.
check "a public App's config is written from its record" \
  envoy_case env MSW_STUB_APP_PUBLIC=1 MSW_ENVOY_CONFIG="$(envoy_cfg public)" "$S" envoy "$ENVOY"
check "it holds exactly the record's app_id, slug and client_id" \
  config_is "$(envoy_cfg public)" '{"app_id":2400002,"client_id":"Iv23liEnvoyPublic0001","slug":"mintswarm-dev-envoy"}'
check "the record was read with no credential" eq "$(last_curl)" "$envoy_read"
check "a public App with matching arguments is written" \
  envoy_case env MSW_STUB_APP_PUBLIC=1 MSW_ENVOY_CONFIG="$(envoy_cfg matching)" \
  "$S" envoy "$ENVOY" --app-id 2400002 --client-id Iv23liEnvoyPublic0001
check "with the record's values" \
  config_is "$(envoy_cfg matching)" '{"app_id":2400002,"client_id":"Iv23liEnvoyPublic0001","slug":"mintswarm-dev-envoy"}'
check "a public App with a differing --app-id is refused" \
  envoy_case fails_saying "--app-id 2400003 differs from GitHub's public record" \
  env MSW_STUB_APP_PUBLIC=1 MSW_ENVOY_CONFIG="$(envoy_cfg app-differs)" "$S" envoy "$ENVOY" --app-id 2400003
check "and writes no config" test ! -e "$(envoy_cfg app-differs)"
check "a public App with a differing --client-id is refused" \
  envoy_case fails_saying "--client-id Iv23liOther differs from GitHub's public record" \
  env MSW_STUB_APP_PUBLIC=1 MSW_ENVOY_CONFIG="$(envoy_cfg client-differs)" "$S" envoy "$ENVOY" --client-id Iv23liOther
check "and writes no config" test ! -e "$(envoy_cfg client-differs)"
check "an answer for another slug falls back to the arguments" \
  envoy_case env MSW_STUB_APP_PUBLIC=1 MSW_STUB_APP_SLUG=someone-else MSW_ENVOY_CONFIG="$(envoy_cfg slug-args)" \
  "$S" envoy "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "and writes their values" \
  config_is "$(envoy_cfg slug-args)" '{"app_id":2400001,"client_id":"Iv23liEnvoySelfTest","slug":"mintswarm-dev-envoy"}'
check "an answer for another slug without the arguments is refused" \
  envoy_case fails_saying "give --app-id and --client-id" \
  env MSW_STUB_APP_PUBLIC=1 MSW_STUB_APP_SLUG=someone-else MSW_ENVOY_CONFIG="$(envoy_cfg slug-none)" "$S" envoy "$ENVOY"
check "and writes no config" test ! -e "$(envoy_cfg slug-none)"
check "a failed read falls back to the arguments" \
  envoy_case env MSW_STUB_CURL_FAIL=1 MSW_ENVOY_CONFIG="$(envoy_cfg fail-args)" \
  "$S" envoy "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "and writes their values" \
  config_is "$(envoy_cfg fail-args)" '{"app_id":2400001,"client_id":"Iv23liEnvoySelfTest","slug":"mintswarm-dev-envoy"}'
check "a failed read without the arguments is refused" \
  envoy_case fails_saying "give --app-id and --client-id" \
  env MSW_STUB_CURL_FAIL=1 MSW_ENVOY_CONFIG="$(envoy_cfg fail-none)" "$S" envoy "$ENVOY"
check "and writes no config" test ! -e "$(envoy_cfg fail-none)"

# The target: never an existing file, never another role's config.
cp "$(envoy_cfg public)" "$sandbox/envoy-public.before"
check "an existing config is refused" \
  envoy_case fails_saying "exists: move the file aside to write it again" \
  envoy_at public "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "and is unchanged" cmp "$sandbox/envoy-public.before" "$(envoy_cfg public)"
cp "$MSW_APP_CONFIG" "$sandbox/envoy-bee.before"
cp "$HOME/.config/mintswarm/keeper-app.json" "$sandbox/envoy-keeper.before"
check "the bee's config as the envoy's is refused" \
  envoy_case fails_saying "is the bee's config" \
  env MSW_ENVOY_CONFIG="$MSW_APP_CONFIG" "$S" envoy "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "the keeper's config as the envoy's is refused" \
  envoy_case fails_saying "is the keeper's config" \
  env MSW_ENVOY_CONFIG="$HOME/.config/mintswarm/keeper-app.json" "$S" envoy "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "a path with .. through a missing directory is refused" \
  envoy_case fails_saying "must not hold .." \
  env MSW_ENVOY_CONFIG="$HOME/missing/../.config/mintswarm/bee-app.json" "$S" envoy "$ENVOY" --app-id 2400001 --client-id Iv23liEnvoySelfTest
check "and creates no directory" test ! -e "$HOME/missing"
check "the bee's config is byte-identical" cmp "$sandbox/envoy-bee.before" "$MSW_APP_CONFIG"
check "the keeper's config is byte-identical" cmp "$sandbox/envoy-keeper.before" "$HOME/.config/mintswarm/keeper-app.json"

# Bad values are refused before any request.
envoy_refused_early() {  # envoy_refused_early TEXT CASE ARGS...: refused saying TEXT, with no curl call and no config
  local text="$1" case="$2" calls; shift 2
  calls="$(curl_calls)"
  fails_saying "$text" envoy_at "$case" "$@" || return 1
  eq "$(curl_calls)" "$calls" || return 1
  test ! -e "$(envoy_cfg "$case")"
}
check "a malformed slug is refused before any request" \
  envoy_case envoy_refused_early "unexpected slug" bad-slug acme/envoy --app-id 2400001 --client-id Iv23liEnvoySelfTest
for bad_id in 0123 0 1234567890123456 abc; do
  check "an --app-id of $bad_id is refused before any request" \
    envoy_case envoy_refused_early "unexpected --app-id" "bad-id-$bad_id" "$ENVOY" --app-id "$bad_id" --client-id Iv23liEnvoySelfTest
done
check "a malformed --client-id is refused before any request" \
  envoy_case envoy_refused_early "unexpected --client-id" bad-client "$ENVOY" --app-id 2400001 --client-id -lead
check "envoy without a slug is bad usage" exits_2 "$S" envoy
check "envoy with an unknown option is bad usage" exits_2 envoy_at usage "$ENVOY" --key x
check "envoy with a repeated option is bad usage" exits_2 envoy_at usage "$ENVOY" --app-id 1 --app-id 2
check "envoy with an option without its value is bad usage" exits_2 envoy_at usage "$ENVOY" --client-id
check "and bad usage writes no config" test ! -e "$(envoy_cfg usage)"

# --- JWT and installation token ----------------------------------------------

verify_jwt() {  # verify_jwt PUBKEY
  local jwt h p s
  jwt="$("$M" jwt)" || return 1
  h="${jwt%%.*}"; s="${jwt##*.}"; p="${jwt#*.}"; p="${p%.*}"
  printf '%s.%s' "$h" "$p" > "$sandbox/jwt.input"
  b64url_decode "$s" > "$sandbox/jwt.sig"
  openssl dgst -sha256 -verify "$1" -signature "$sandbox/jwt.sig" "$sandbox/jwt.input" >/dev/null || return 1
  b64url_decode "$p" > "$sandbox/jwt.payload"
  eq "$(jq -r .iss "$sandbox/jwt.payload")" "$CLIENT_ID" || return 1
  eq "$(jq -r '.exp - .iat' "$sandbox/jwt.payload")" 600
}
check "JWT verifies with the App key and iss is the client id" verify_jwt "$keys/pub1.pem"

token_narrowed() {
  local tok body
  tok="$("$M" token '{"contents":"read"}')" || return 1
  eq "$tok" "$MINTED" || return 1
  body="$(jq -r 'select(.cmd == "curl") | .argv | index("-d") as $i | if $i then .[$i + 1] else empty end' "$argv_log" | tail -n 1)"
  eq "$(printf '%s' "$body" | jq -c .)" '{"repositories":["mintswarm"],"permissions":{"contents":"read"}}'
}
check "token returns the minted token with narrowed permissions" token_narrowed
check "the JWT is in no argv" absent "Bearer" "$argv_log"
check "the JWT reaches curl on stdin" present "Authorization: Bearer " "$MSW_STUB_STATE/stdin-curl.log"
check "TMPDIR is empty after minting" tmp_empty
refuses "token fails when the API fails" env MSW_STUB_CURL_FAIL=1 "$M" token
refuses "token fails without bee-app.json" env MSW_APP_CONFIG="$sandbox/missing.json" "$M" token
refuses "token refuses non-object permissions" "$M" token '"contents"'
calls="$(curl_calls)"
refuses "a bare mint-token.sh prints usage, not a token" "$M"
check "a bare mint-token.sh calls nothing" eq "$(curl_calls)" "$calls"
check "a bare mint-token.sh prints no token" absent "$MINTED" "$sandbox/check.out"

# --- key rotation ------------------------------------------------------------

mkdir -p "$HOME/Downloads"
download="$HOME/Downloads/mintswarm-dev-bee.2026-11-22.private-key.pem"
printf 'not a key\n' > "$download"
refuses "rotate refuses a file that is not a private key" "$S" rotate "$download"
check "rotate keeps a refused file" test -f "$download"
cp "$keys/key2.pem" "$download"
home_files > "$sandbox/home-before"
check "rotate --keep succeeds and keeps the file" sh -c '"$1" rotate "$2" --keep >/dev/null && test -f "$2"' sh "$S" "$download"
check "rotate succeeds" sh -c '"$1" rotate "$2" > "$3"' sh "$S" "$download" "$sandbox/rotate.out"
check "rotate deletes the downloaded PEM" test ! -e "$download"
home_files > "$sandbox/home-after"
check "rotate leaves HOME with no new file" \
  eq "$(LC_ALL=C comm -13 "$sandbox/home-before" "$sandbox/home-after")" ""
check "rotate updates the fingerprint" \
  eq "$(jq -r .key_fingerprint "$MSW_APP_CONFIG")" "SHA256:$(fingerprint_of "$keys/key2.pem")"
check "rotate keeps the client id" eq "$(jq -r .client_id "$MSW_APP_CONFIG")" "$CLIENT_ID"
check "the rotated key signs the JWT" verify_jwt "$keys/pub2.pem"
check "rotated key base64 in no argv" absent "$key2_b64" "$argv_log"
check "rotated key PEM in no argv" absent "$key2_line" "$argv_log"
check "TMPDIR is empty after rotate" tmp_empty
check "rotate records mintswarm-dev-bee's confirmation kind" eq "$(jq -r .key_confirm "$MSW_APP_CONFIG")" none
dev_rotated_line() {
  local l
  l="$(kc_adds ' -s mintswarm-dev-bee-private-key ' | tail -n 1)"
  printf '%s\n' "$l"
  printf '%s\n' "$l" | grep -qF -- '-U -s mintswarm-dev-bee-private-key ' || return 1
  printf '%s\n' "$l" | grep -qF -- ' -l "mintswarm-dev-bee GitHub App private key" -w '"$key2_b64" || return 1
  ! printf '%s\n' "$l" | grep -qF -- ' -T '
}
check "rotate keeps mintswarm-dev-bee's label, -U and no -T" dev_rotated_line

# The keeper's key: no confirmation, its own item and config, rotated while the item exists.
cp "$MSW_APP_CONFIG" "$sandbox/bee-app.before"
dev_item_before="$(dev_item)"
st_rotate() { env MSW_APP_CONFIG="$keeper_cfg" "$S" rotate "$@"; }
cp "$keys/key2.pem" "$sandbox/keeper-new.pem"
check "rotating the keeper's key succeeds while its item exists" st_rotate "$sandbox/keeper-new.pem"
keeper_rotated_line() {
  local l
  l="$(kc_adds ' -s mintswarm-dev-keeper-private-key ' | tail -n 1)"
  printf '%s\n' "$l"
  printf '%s\n' "$l" | grep -qF -- '-U -s mintswarm-dev-keeper-private-key ' || return 1
  printf '%s\n' "$l" | grep -qF -- ' -l "mintswarm-dev-keeper GitHub App private key" -w '"$key2_b64" || return 1
  ! printf '%s\n' "$l" | grep -qF -- ' -T '
}
check "it sends -U with the keeper's label and no -T" keeper_rotated_line
check "it records none and the new fingerprint" \
  eq "$(jq -r '[.key_confirm, .key_store, .key_fingerprint] | join(" ")' "$keeper_cfg")" \
     "none keychain SHA256:$(fingerprint_of "$keys/key2.pem")"
keeper_jwt() { ( export MSW_APP_CONFIG="$keeper_cfg"; verify_jwt "$keys/pub2.pem" ); }
check "the keeper's rotated key signs its JWT" keeper_jwt
jq 'del(.key_confirm)' "$keeper_cfg" > "$sandbox/keeper-no-confirm.json"
cp "$keys/key2.pem" "$sandbox/keeper-no-confirm.pem"
check "a keeper config without key_confirm rotates" \
  env MSW_APP_CONFIG="$sandbox/keeper-no-confirm.json" "$S" rotate "$sandbox/keeper-no-confirm.pem"
check "as none" eq "$(jq -r .key_confirm "$sandbox/keeper-no-confirm.json")" none
jq '.key_confirm = "keychain-acl"' "$keeper_cfg" > "$sandbox/keeper-acl.json"
cp "$sandbox/keeper-acl.json" "$sandbox/keeper-acl.before"
cp "$MSW_STUB_STATE/keychain.json" "$sandbox/keychain.before"
cp "$keys/key1.pem" "$sandbox/keeper-acl.pem"
check "a config recording keychain-acl is refused, saying to delete the item and set none" \
  fails_saying "delete the key-store item (key-store.sh delete mintswarm-dev-keeper-private-key $CLIENT_ID) and set key_confirm to none" \
  env MSW_APP_CONFIG="$sandbox/keeper-acl.json" "$S" rotate "$sandbox/keeper-acl.pem"
check "and stores nothing, leaving the item, the config and the file" \
  sh -c 'cmp "$1" "$2" && cmp "$3" "$4" && test -f "$5"' sh "$sandbox/keychain.before" "$MSW_STUB_STATE/keychain.json" \
  "$sandbox/keeper-acl.before" "$sandbox/keeper-acl.json" "$sandbox/keeper-acl.pem"
check "after the keeper's create and rotate, bee-app.json is unchanged" cmp "$sandbox/bee-app.before" "$MSW_APP_CONFIG"
check "and so is mintswarm-dev-bee's Keychain item" eq "$(dev_item)" "$dev_item_before"
lx_cfg="$sandbox/lx/.config/mintswarm/keeper-app.json"
cp "$keys/key2.pem" "$sandbox/lx-new.pem"
check "on Linux the keeper's key rotates as none" \
  env "${lx_env[@]}" MSW_APP_CONFIG="$lx_cfg" "$S" rotate "$sandbox/lx-new.pem"
check "and stays in secret-service with no confirmation" \
  eq "$(jq -r '[.key_store, .key_confirm] | join(" ")' "$lx_cfg")" "secret-service none"
cp "$keys/key1.pem" "$sandbox/any.pem"
jq '.slug = "acme-keeper" | .keychain_service = "acme-service"' "$keeper_cfg" > "$sandbox/other-slug.json"
cp "$keys/key1.pem" "$sandbox/other-slug.pem"
check "rotate takes any slug: no App is named in code" \
  env MSW_APP_CONFIG="$sandbox/other-slug.json" "$S" rotate "$sandbox/other-slug.pem"
other_rotated_line() {  # the service from the config, the label derived from its slug
  local l
  l="$(kc_adds ' -s acme-service ' | tail -n 1)"
  printf '%s\n' "$l"
  printf '%s\n' "$l" | grep -qF -- '-U -s acme-service ' || return 1
  printf '%s\n' "$l" | grep -qF -- ' -l "acme-keeper GitHub App private key" -w '
}
check "with the config's service and the label derived from its slug" other_rotated_line
jq 'del(.slug)' "$MSW_APP_CONFIG" > "$sandbox/no-slug.json"
check "rotate refuses a config without a slug" \
  fails_saying "has no usable slug" env MSW_APP_CONFIG="$sandbox/no-slug.json" "$S" rotate "$sandbox/any.pem"
jq '.slug = "acme bee"' "$MSW_APP_CONFIG" > "$sandbox/bad-slug.json"
check "rotate refuses a malformed slug, naming the roles" \
  fails_saying "is no role's App config (roles: bee, keeper" env MSW_APP_CONFIG="$sandbox/bad-slug.json" "$S" rotate "$sandbox/any.pem"
jq 'del(.keychain_service)' "$keeper_cfg" > "$sandbox/no-service.json"
check "rotate refuses a config without a keychain_service" \
  fails_saying "unexpected keychain_service" env MSW_APP_CONFIG="$sandbox/no-service.json" "$S" rotate "$sandbox/any.pem"
jq 'del(.key_confirm)' "$MSW_APP_CONFIG" > "$sandbox/dev-no-confirm.json"
cp "$keys/key2.pem" "$sandbox/same.pem"   # the key mintswarm-dev-bee already has, so the later checks still sign with key2
dev_no_confirm() {
  env MSW_APP_CONFIG="$sandbox/dev-no-confirm.json" "$S" rotate "$sandbox/same.pem" || return 1
  eq "$(jq -r .key_confirm "$sandbox/dev-no-confirm.json")" none
}
check "a mintswarm-dev-bee config without key_confirm rotates as before, as none" dev_no_confirm
check "the refused rotations kept the file" test -f "$sandbox/any.pem"
check "TMPDIR is empty after the keeper's rotation" tmp_empty

# --- key store ---------------------------------------------------------------

K="$here/key-store.sh"
ks_root="$sandbox/ks"   # HOME and stores for these checks, outside the main HOME
mkdir -p "$ks_root/sel" "$ks_root/home" "$ks_root/pass" "$ks_root/xdg" "$ks_root/creds"
printf 'selftest-gpg-id\n' > "$ks_root/pass/.gpg-id"

with_value() { printf 'abc\n' | "$@"; }   # with_value COMMAND...: COMMAND with a dummy value on stdin
linux_sel() { env HOME="$ks_root/sel" MSW_STUB_UNAME=Linux "$@"; }
no_key_dir() { test ! -e "$ks_root/sel/.config/mintswarm/keys"; }

refused_calls() { jq -r 'select(.cmd == "security") | .argv[0]' "$argv_log" | grep -c -e delete -e svc || true; }
selection_calls() { jq -r 'select(.cmd == "secret-tool" or .cmd == "pass") | .cmd' "$argv_log" | wc -l | tr -d ' '; }
refused_before="$(refused_calls)"
selection_before="$(selection_calls)"
for n in '' .. .x -x a/b 'a b' 'a$b'; do
  check "key-store.sh refuses the service name '$n' as bad usage" exits_2 env MSW_KEY_STORE=keychain "$K" get "$n" acct
  check "key-store.sh refuses the account name '$n' as bad usage" exits_2 env MSW_KEY_STORE=keychain "$K" get svc "$n"
done
check "key-store.sh refuses a label with a quote" exits_2 env MSW_KEY_STORE=keychain "$K" put svc acct 'a"b'
check "key-store.sh without arguments is bad usage" exits_2 "$K"
check "key-store.sh refuses an extra argument" exits_2 "$K" get svc acct extra
check "refused names reached no key store" eq "$(refused_calls)" "$refused_before"

check "Darwin selects keychain" eq "$(env HOME="$ks_root/sel" "$K" backend 2>&1)" keychain
check "Linux with a session bus address selects secret-service" \
  eq "$(linux_sel DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent "$K" backend 2>&1)" secret-service
python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$ks_root/xdg/bus"
check "Linux with a socket at XDG_RUNTIME_DIR/bus selects secret-service" \
  eq "$(linux_sel XDG_RUNTIME_DIR="$ks_root/xdg" "$K" backend 2>&1)" secret-service
check "secret-service comes before pass" \
  eq "$(linux_sel DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent PASSWORD_STORE_DIR="$ks_root/pass" "$K" backend 2>&1)" secret-service
check "Linux with an initialised pass store selects pass" \
  eq "$(linux_sel PASSWORD_STORE_DIR="$ks_root/pass" "$K" backend 2>&1)" pass
printf 'x\n' > "$ks_root/creds/msw-selftest@sel"
chmod 400 "$ks_root/creds/msw-selftest@sel"
check "Linux with the credential in CREDENTIALS_DIRECTORY selects systemd-creds" \
  eq "$(linux_sel CREDENTIALS_DIRECTORY="$ks_root/creds" "$K" backend msw-selftest sel 2>&1)" systemd-creds
refuses "CREDENTIALS_DIRECTORY selects systemd-creds only for the credential it holds" \
  linux_sel CREDENTIALS_DIRECTORY="$ks_root/creds" "$K" backend msw-selftest other
check "Linux with no key store fails and names every MSW_KEY_STORE value" \
  fails_saying "set MSW_KEY_STORE to one of keychain, secret-service, pass, systemd-creds, file" linux_sel "$K" backend
check "put with no key store fails" fails_saying "MSW_KEY_STORE" with_value linux_sel "$K" put msw-selftest sel
check "an unknown MSW_KEY_STORE fails" fails_saying "unknown MSW_KEY_STORE 'vault'" linux_sel MSW_KEY_STORE=vault "$K" backend
check "an explicit secret-service without a bus fails" \
  fails_saying "MSW_KEY_STORE=secret-service is not available" with_value linux_sel MSW_KEY_STORE=secret-service "$K" put msw-selftest sel
check "an explicit keychain fails on Linux" fails_saying "MSW_KEY_STORE=keychain is not available" linux_sel MSW_KEY_STORE=keychain "$K" backend
check "an explicit pass without an initialised store fails" \
  fails_saying "MSW_KEY_STORE=pass is not available" linux_sel MSW_KEY_STORE=pass "$K" backend
check "create with no key store fails before listening and calls no GitHub endpoint" \
  refused_early "set MSW_KEY_STORE to one of" env HOME="$ks_root/sel" MSW_STUB_UNAME=Linux \
  MSW_APP_CONFIG="$ks_root/sel/.config/mintswarm/bee-app.json" "$S" create bee "$(manifest_copy mintswarm-dev-bee)"
check "the file backend was never used without MSW_KEY_STORE=file" no_key_dir
check "the failed selections ran no secret-tool or pass" eq "$(selection_calls)" "$selection_before"

ks_vars() {  # ks_vars BACKEND: export the environment that makes BACKEND available
  export MSW_KEY_STORE="$1" HOME="$ks_root/home"
  if [ "$1" != keychain ]; then export MSW_STUB_UNAME=Linux; fi
  case "$1" in
    secret-service) export DBUS_SESSION_BUS_ADDRESS="unix:path=$sandbox/no-such-bus" ;;
    pass) export PASSWORD_STORE_DIR="$ks_root/pass" ;;
  esac
}
ks() {  # ks BACKEND COMMAND...: COMMAND in BACKEND's environment
  local b="$1"; shift
  ( ks_vars "$b"; "$@" )
}
ks_roundtrip() {  # ks_roundtrip BACKEND ACCOUNT: put, get byte for byte, delete, get fails
  ks "$1" "$K" put msw-selftest "$2" < "$keys/key1.pem" || return 1
  ks "$1" "$K" get msw-selftest "$2" > "$ks_root/get.out" || return 1
  cmp "$keys/key1.pem" "$ks_root/get.out" || return 1
  ks "$1" "$K" delete msw-selftest "$2" || return 1
  if ks "$1" "$K" get msw-selftest "$2" > /dev/null; then echo "get after delete succeeded"; return 1; fi
}
ks_e2e() {  # ks_e2e BACKEND: rotate into a copy of bee-app.json through BACKEND, then sign a JWT
  local cfg="$ks_root/bee-app.$1.json"
  cp "$MSW_APP_CONFIG" "$cfg"
  cp "$keys/key1.pem" "$ks_root/rotate.pem"
  ks "$1" env MSW_APP_CONFIG="$cfg" "$S" rotate "$ks_root/rotate.pem" > "$ks_root/rotate.$1.out" || return 1
  cat "$ks_root/rotate.$1.out"
  eq "$(jq -r .key_store "$cfg")" "$1" || return 1
  eq "$(jq -r .key_fingerprint "$cfg")" "SHA256:$(fingerprint_of "$keys/key1.pem")" || return 1
  grep -qF "MSW_KEY_STORE=keychain $K delete mintswarm-dev-bee-private-key $CLIENT_ID" "$ks_root/rotate.$1.out" || return 1
  ( ks_vars "$1"; unset MSW_KEY_STORE; export MSW_APP_CONFIG="$cfg"; verify_jwt "$keys/pub1.pem" )
}
argv_has() { jq -c 'select(.cmd == "'"$1"'") | .argv' "$argv_log" | grep -F -- "$2" >/dev/null; }   # argv_has CMD TEXT

# keychain
check "keychain: round trip, delete, get after delete fails" ks_roundtrip keychain kc
check "keychain: the default label is used" present '-l "mintswarm msw-selftest kc"' "$MSW_STUB_STATE/stdin-security.log"
check "keychain: delete goes through delete-generic-password" argv_has security '["delete-generic-password","-s","msw-selftest","-a","kc"]'
kc_no_trust_flags() {  # the plain put's line has neither -T nor a missing -U
  local l
  l="$(kc_adds ' -a kc ')"
  [ -n "$l" ] || { echo "no add for kc"; return 1; }
  printf '%s\n' "$l"
  ! printf '%s\n' "$l" | grep -qF -- ' -T ' && printf '%s\n' "$l" | grep -qF -- ' -U '
}
check "keychain: put without --confirm sends -U and no -T" kc_no_trust_flags
check "keychain: put --confirm succeeds" ks keychain "$K" put --confirm msw-selftest cf < "$keys/key1.pem"
kc_confirm_line() {
  local l
  l="$(kc_adds ' -a cf ')"
  printf '%s\n' "$l"
  [ "$(printf '%s\n' "$l" | grep -c .)" = 1 ] || return 1
  printf '%s\n' "$l" | grep -qF -- ' -l "mintswarm msw-selftest cf" -T "" -w ' || return 1
  ! printf '%s\n' "$l" | grep -qF -- ' -U '
}
check "keychain: put --confirm sends -T \"\" and no -U" kc_confirm_line
confirm_get() { ks keychain "$K" get msw-selftest cf > "$ks_root/get.out" && cmp "$keys/key1.pem" "$ks_root/get.out"; }
check "keychain: the confirmed item reads back byte for byte" confirm_get
check "keychain: put --confirm refuses an existing item and says to delete it first" \
  fails_saying "already exists in the keychain store: delete it first" ks keychain "$K" put --confirm msw-selftest cf < "$keys/key2.pem"
check "keychain: the refused put reached no add" eq "$(kc_adds ' -a cf ' | grep -c .)" 1
check "keychain: and left the item alone" confirm_get
check "keychain: the existence check reads no value" \
  argv_has security '["find-generic-password","-s","msw-selftest","-a","cf"]'
ks keychain "$K" delete msw-selftest cf
check "secret-service: put --confirm is refused" \
  fails_saying "per-use confirmation is available only in the keychain store" \
  ks secret-service "$K" put --confirm msw-selftest cf < "$keys/key1.pem"
check "file: put --confirm is refused" \
  fails_saying "per-use confirmation is available only in the keychain store" \
  ks file "$K" put --confirm msw-selftest cf < "$keys/key1.pem"
check "the refused --confirm puts stored nothing" \
  sh -c '! grep -qF "service/msw-selftest/account/cf" "$1"/secret-service.json 2>/dev/null && test ! -e "$2"' sh \
  "$MSW_STUB_STATE" "$ks_root/home/.config/mintswarm/keys/msw-selftest@cf"
check "put --confirm without an account is bad usage" exits_2 env MSW_KEY_STORE=keychain "$K" put --confirm msw-selftest
check "put --confirm twice is bad usage" exits_2 env MSW_KEY_STORE=keychain "$K" put --confirm --confirm msw-selftest cf
jq 'del(.key_store)' "$MSW_APP_CONFIG" > "$ks_root/legacy.json"
legacy_jwt() { ( export MSW_APP_CONFIG="$ks_root/legacy.json"; verify_jwt "$keys/pub2.pem" ); }
check "a bee-app.json without key_store signs with the Keychain on macOS" legacy_jwt
check "a bee-app.json without key_store fails on Linux and says how to choose" \
  fails_saying "key_store missing from $ks_root/legacy.json: store the key here with MSW_KEY_STORE=" \
  env MSW_STUB_UNAME=Linux MSW_APP_CONFIG="$ks_root/legacy.json" "$M" jwt
cp "$keys/key1.pem" "$ks_root/legacy.pem"
check "rotate with such a file fails on Linux without MSW_KEY_STORE" \
  fails_saying "key_store missing" env MSW_STUB_UNAME=Linux MSW_APP_CONFIG="$ks_root/legacy.json" "$S" rotate "$ks_root/legacy.pem"
check "the refused rotate kept the file and left bee-app.json alone" \
  sh -c 'test -f "$1" && ! jq -e .key_store "$2" >/dev/null' sh "$ks_root/legacy.pem" "$ks_root/legacy.json"
mint_ignores_env() {
  ( export MSW_KEY_STORE=file; verify_jwt "$keys/pub2.pem" ) 2> "$ks_root/mint.err" || return 1
  if grep -q unencrypted "$ks_root/mint.err"; then cat "$ks_root/mint.err"; return 1; fi
}
check "mint-token.sh ignores MSW_KEY_STORE and reads the recorded key store" mint_ignores_env

# secret-service
check "secret-service: round trip, delete, get after delete fails" ks_roundtrip secret-service ss
check "secret-service: the key reaches secret-tool store on stdin" present "$key1_line" "$MSW_STUB_STATE/stdin-secret-tool.log"
check "secret-service: the default label is used" argv_has secret-tool '"--label=mintswarm msw-selftest ss"'
check "secret-service: rotate, then mint-token.sh jwt" ks_e2e secret-service
check "secret-service: rotate passes the key label" argv_has secret-tool '"--label=mintswarm-dev-bee GitHub App private key"'
hangs_briefly() {  # hangs_briefly OP: with secret-tool hanging, OP fails within 21 seconds and the stub is gone:
                   # the 1-second MSW_KEY_STORE_TIMEOUT plus a 20-second margin, below the stub's 60-second hang
  local start end pid
  rm -f "$MSW_STUB_STATE/secret-tool.pid"
  start="$(date +%s)"
  if ks secret-service env MSW_STUB_SECRET_TOOL_HANG=1 MSW_KEY_STORE_TIMEOUT=1 \
       sh -c 'printf "abc\n" | "$@"' sh "$K" "$1" msw-selftest hang > "$ks_root/hang.out" 2>&1; then
    echo "$1 succeeded"; return 1
  fi
  end="$(date +%s)"
  cat "$ks_root/hang.out"
  [ $((end - start)) -le 21 ] || { echo "took $((end - start)) seconds"; return 1; }
  grep -qF "secret-tool did not answer within 1 seconds: the keyring is probably locked; unlock it first" "$ks_root/hang.out" \
    || return 1
  pid="$(cat "$MSW_STUB_STATE/secret-tool.pid")" || return 1
  if kill -0 "$pid" 2>/dev/null; then echo "secret-tool ($pid) is still running"; return 1; fi
}
check "secret-service: with the keyring locked, get fails promptly and says to unlock it" hangs_briefly get
check "secret-service: with the keyring locked, put fails promptly and says to unlock it" hangs_briefly put
check "secret-service: a locked keyring falls back to nothing" test ! -e "$ks_root/home/.config/mintswarm/keys"
check "an invalid MSW_KEY_STORE_TIMEOUT is bad usage" exits_2 ks secret-service env MSW_KEY_STORE_TIMEOUT=soon "$K" backend
ks secret-service "$K" put msw-selftest tty < "$keys/key1.pem"
tty_refused() {
  if ks secret-service python3 "$sandbox/on-tty.py" "$K" get msw-selftest tty > "$ks_root/tty.out" 2> "$ks_root/tty.err"; then
    echo "get to a terminal succeeded"; return 1
  fi
  cat "$ks_root/tty.err"
  grep -qF "refusing to print msw-selftest/tty to a terminal" "$ks_root/tty.err" || return 1
  if grep -qF -e "$key1_line" -e "PRIVATE KEY" "$ks_root/tty.out"; then echo "the key reached the terminal"; return 1; fi
}
check "get refuses to print the value to a terminal" tty_refused
tty_on_pipe() { ks secret-service python3 "$sandbox/on-tty.py" sh -c '"$1" get msw-selftest tty | wc -c' sh "$K"; }
check "get to a pipe works when the caller's stdout is a terminal (the test is not vacuous)" tty_on_pipe
ks secret-service "$K" delete msw-selftest tty
check "TMPDIR is empty after the secret-service checks" tmp_empty

# pass
check "pass: round trip, delete, get after delete fails" ks_roundtrip pass pa
check "pass: the key reaches pass insert on stdin" present "$key1_line" "$MSW_STUB_STATE/stdin-pass.log"
check "pass: the entry is mintswarm/SERVICE/ACCOUNT" argv_has pass '["insert","-m","-f","mintswarm/msw-selftest/pa"]'
check "pass: rotate, then mint-token.sh jwt" ks_e2e pass
check "TMPDIR is empty after the pass checks" tmp_empty

# systemd-creds
cred="$ks_root/home/.config/mintswarm/credstore/msw-selftest@sd.cred"
check "systemd-creds: put" ks systemd-creds "$K" put msw-selftest sd < "$keys/key1.pem"
check "systemd-creds: the key reaches encrypt on stdin" present "$key1_line" "$MSW_STUB_STATE/stdin-systemd-creds.log"
check "systemd-creds: the .cred file exists" test -f "$cred"
check "systemd-creds: the .cred file holds no key line" absent "$key1_line" "$cred"
check "systemd-creds: the .cred file holds no PRIVATE KEY" absent "PRIVATE KEY" "$cred"
if [ "$(id -u)" != 0 ]; then
  check "systemd-creds: --user is passed when not root" argv_has systemd-creds '["--user","encrypt","--name=msw-selftest@sd","-",'
  refuses "systemd-creds: unavailable for a non-root user below systemd 256" \
    ks systemd-creds env MSW_STUB_SYSTEMD_VERSION=255 "$K" backend
else
  check "systemd-creds: --user is not passed as root" argv_has systemd-creds '["encrypt","--name=msw-selftest@sd","-",'
fi
sd_get() { ks systemd-creds "$K" get msw-selftest sd > "$ks_root/get.out" && cmp "$keys/key1.pem" "$ks_root/get.out"; }
check "systemd-creds: get decrypts it byte for byte" sd_get
check "systemd-creds: delete removes the .cred file" sh -c '"$@" && test ! -e "$0"' "$cred" \
  env HOME="$ks_root/home" MSW_STUB_UNAME=Linux MSW_KEY_STORE=systemd-creds "$K" delete msw-selftest sd
refuses "systemd-creds: get after delete fails" ks systemd-creds "$K" get msw-selftest sd
cp "$keys/key1.pem" "$ks_root/creds/msw-selftest@cd"
chmod 400 "$ks_root/creds/msw-selftest@cd"
decrypts() { jq -r 'select(.cmd == "systemd-creds") | .argv | map(select(. == "decrypt")) | .[]' "$argv_log" | wc -l | tr -d ' '; }
calls="$(decrypts)"
sd_passed() {
  ks systemd-creds env CREDENTIALS_DIRECTORY="$ks_root/creds" MSW_STUB_SYSTEMD_VERSION=255 \
    "$K" get msw-selftest cd > "$ks_root/get.out" && cmp "$keys/key1.pem" "$ks_root/get.out"
}
check "systemd-creds: get reads \$CREDENTIALS_DIRECTORY first" sd_passed
check "systemd-creds: and does not call decrypt for it" eq "$(decrypts)" "$calls"
check "systemd-creds: rotate, then mint-token.sh jwt" ks_e2e systemd-creds
check "TMPDIR is empty after the systemd-creds checks" tmp_empty

# file
fdir="$ks_root/home/.config/mintswarm/keys"
file_put_warns() {
  ks file "$K" put msw-selftest fl < "$keys/key1.pem" 2> "$ks_root/file.err" || { cat "$ks_root/file.err"; return 1; }
  grep -qF "warning: the file key store keeps the key unencrypted in $fdir/msw-selftest@fl" "$ks_root/file.err"
}
file_get_warns() {
  ks file "$K" get msw-selftest fl > "$ks_root/get.out" 2> "$ks_root/file.err" || { cat "$ks_root/file.err"; return 1; }
  cmp "$keys/key1.pem" "$ks_root/get.out" || return 1
  grep -qF "warning: the file key store keeps the key unencrypted" "$ks_root/file.err"
}
check "file: put stores the key and warns that it is unencrypted" file_put_warns
check "file: the key file is 0600" eq "$(ls -ld "$fdir/msw-selftest@fl" | cut -c1-10)" "-rw-------"
check "file: its directory is 0700" eq "$(ls -ld "$fdir" | cut -c1-10)" "drwx------"
check "file: get returns it byte for byte and warns" file_get_warns
chmod 640 "$fdir/msw-selftest@fl"
check "file: get refuses a key file at 0640" fails_saying "group or other permissions" ks file "$K" get msw-selftest fl
refuses "file: put refuses a key file at 0640" ks file "$K" put msw-selftest fl < "$keys/key2.pem"
check "file: the refused put left the file alone" cmp "$keys/key1.pem" "$fdir/msw-selftest@fl"
chmod 600 "$fdir/msw-selftest@fl"
chmod 750 "$fdir"
check "file: get refuses a key directory at 0750" fails_saying "group or other permissions" ks file "$K" get msw-selftest fl
chmod 700 "$fdir"
cp "$keys/key2.pem" "$ks_root/elsewhere.pem"
chmod 600 "$ks_root/elsewhere.pem"
ln -s "$ks_root/elsewhere.pem" "$fdir/msw-selftest@ln"
check "file: get refuses a symlinked key file" fails_saying "symlink" ks file "$K" get msw-selftest ln
refuses "file: put refuses a symlinked key file" ks file "$K" put msw-selftest ln < "$keys/key1.pem"
check "file: nothing was written through the symlink" cmp "$keys/key2.pem" "$ks_root/elsewhere.pem"
mkdir -p "$ks_root/home-ln/.config/mintswarm" "$ks_root/real-keys"
chmod 700 "$ks_root/real-keys"
ln -s "$ks_root/real-keys" "$ks_root/home-ln/.config/mintswarm/keys"
check "file: put refuses a symlinked key directory" \
  fails_saying "symlink" ks file env HOME="$ks_root/home-ln" "$K" put msw-selftest fl < "$keys/key1.pem"
check "file: nothing was written into the symlinked directory" eq "$(ls -A "$ks_root/real-keys")" ""
check "file: delete removes the key file" \
  sh -c '"$@" 2>/dev/null && test ! -e "$0"' "$fdir/msw-selftest@fl" \
  env HOME="$ks_root/home" MSW_STUB_UNAME=Linux MSW_KEY_STORE=file "$K" delete msw-selftest fl
refuses "file: get after delete fails" ks file "$K" get msw-selftest fl
mkdir -p "$ks_root/home-cfg/.config" "$ks_root/dotfiles/mintswarm"
ln -s "$ks_root/dotfiles/mintswarm" "$ks_root/home-cfg/.config/mintswarm"
check "file: put refuses a symlinked ~/.config/mintswarm" \
  fails_saying "mintswarm: it is a symlink (a dotfiles link?)" \
  ks file env HOME="$ks_root/home-cfg" "$K" put msw-selftest fl < "$keys/key1.pem"
mkdir -p "$ks_root/home-cfg2" "$ks_root/dotfiles/config"
ln -s "$ks_root/dotfiles/config" "$ks_root/home-cfg2/.config"
check "file: put refuses a symlinked ~/.config" \
  fails_saying ".config: it is a symlink (a dotfiles link?)" \
  ks file env HOME="$ks_root/home-cfg2" "$K" put msw-selftest fl < "$keys/key1.pem"
check "file: nothing was written into the dotfiles" eq "$(find "$ks_root/dotfiles" -type f | wc -l | tr -d ' ')" 0
mkdir -p "$ks_root/home-git"
git init -q "$ks_root/home-git"
check "file: put refuses a key directory inside a git work tree" \
  fails_saying "is inside a git work tree" \
  ks file env HOME="$ks_root/home-git" "$K" put msw-selftest fl < "$keys/key1.pem"
check "file: nothing was written into the work tree" test ! -e "$ks_root/home-git/.config/mintswarm/keys"
mkdir -p "$ks_root/home-git/.config/mintswarm/keys"
chmod 700 "$ks_root/home-git/.config/mintswarm/keys"
cp "$keys/key1.pem" "$ks_root/home-git/.config/mintswarm/keys/msw-selftest@fl"
chmod 600 "$ks_root/home-git/.config/mintswarm/keys/msw-selftest@fl"
check "file: get refuses a key file inside a git work tree" \
  fails_saying "is inside a git work tree" ks file env HOME="$ks_root/home-git" "$K" get msw-selftest fl
check "file: rotate, then mint-token.sh jwt" ks_e2e file
check "file: rotate left only the key file in the key directory" \
  eq "$(ls -A "$fdir" | LC_ALL=C sort | tr '\n' ' ')" "mintswarm-dev-bee-private-key@$CLIENT_ID msw-selftest@ln "

check "key lines in no argv after the key store checks" absent "$key1_line" "$argv_log"
check "key base64 in no argv after the key store checks" absent "$key1_b64" "$argv_log"
check "no PRIVATE KEY in any argv after the key store checks" absent "PRIVATE KEY" "$argv_log"
check "TMPDIR is empty after the key store checks" tmp_empty

# --- bot identity ------------------------------------------------------------

remote="$sandbox/remote.git"
repo="$sandbox/work"
git init -q --bare "$remote"
git init -q -b master "$repo"
cd "$repo"
git config user.name Maintainer
git config user.email maintainer@example.com
git commit -q --allow-empty -m base
git push -q "$remote" master
git remote add origin "$remote"
git fetch -q origin

identity_file="$HOME/.config/mintswarm/bot-identity.gitconfig"
check "install without a bot_user_id in the bee's config fails, pointing at bot-id" \
  fails_saying "store-credentials.sh bot-id" env MSW_APP_CONFIG="$ident/no-id.json" "$here/bot-identity.sh" install
check "and writes no identity file and no include" \
  sh -c 'test ! -e "$1" && ! git config --local --get-all "includeIf.onbranch:mintswarm/.path"' sh "$identity_file"
check "install without a bee config fails the same way" \
  fails_saying "no App config at $ident/none.json" env MSW_APP_CONFIG="$ident/none.json" "$here/bot-identity.sh" install
check "and writes nothing either" \
  sh -c 'test ! -e "$1" && ! git config --local --get-all "includeIf.onbranch:mintswarm/.path"' sh "$identity_file"
"$here/bot-identity.sh" install > /dev/null
"$here/bot-identity.sh" install > /dev/null
check "install writes the login and e-mail derived from the bee's config" \
  eq "$(git config --file "$identity_file" user.name)|$(git config --file "$identity_file" user.email)" "$BOT"
check "install is idempotent" \
  eq "$(git config --local --get-all 'includeIf.onbranch:mintswarm/.path')" "$HOME/.config/mintswarm/bot-identity.gitconfig"
check "status reports the include" sh -c '"$1" status | grep -q "^include:   /"' sh "$here/bot-identity.sh"

git checkout -q -b mintswarm/1-x
printf 'a\n' > a.txt
git add a.txt
git commit -q -m "bot commit"
check "a commit on mintswarm/1-x is the bot's" eq "$(ident)" "$BOT_IDENT"
git worktree add -q -b mintswarm/2-y "$sandbox/wt" master
(cd "$sandbox/wt" && printf 'b\n' > b.txt && git add b.txt && git commit -q -m "worktree commit")
check "a commit in a linked worktree on mintswarm/2-y is the bot's" eq "$(ident mintswarm/2-y)" "$BOT_IDENT"
git checkout -q master
git commit -q --allow-empty -m "master moves"
check "a commit on master is not the bot's" eq "$(ident master)" "$MAINT|$MAINT"
git push -q origin master
git fetch -q origin
git checkout -q mintswarm/1-x
git rebase -q master
check "a commit rewritten by a rebase is the bot's" eq "$(ident)" "$BOT_IDENT"
git checkout -q -b mintswarm/7-exec
git rebase -q --exec 'git commit -q --allow-empty -m during-rebase' master >/dev/null 2>&1
check "a commit from a separate git process during a rebase is not the bot's (documented limit)" \
  eq "$(ident)" "$MAINT|$MAINT"
check "push.sh refuses that commit" \
  sh -c '! MSW_TOKEN="$1" MSW_PUSH_URL="file://$2" "$3" mintswarm/7-exec >/dev/null 2>&1' sh "$DUMMY" "$remote" "$here/push.sh"
git checkout -q --detach
git commit -q --allow-empty -m detached
check "a commit on a detached HEAD is not the bot's (documented limit)" eq "$(ident)" "$MAINT|$MAINT"
git checkout -q mintswarm/1-x

# --- push.sh -----------------------------------------------------------------

url="file://$remote"
cp .git/config "$sandbox/config-before"
remote_sha() { git --git-dir="$remote" rev-parse --verify --quiet "refs/heads/$1" || true; }

check "push.sh pushes bot commits" env MSW_TOKEN="$DUMMY" MSW_PUSH_URL="$url" "$P" mintswarm/1-x
check "the pushed branch is at the local commit" eq "$(remote_sha mintswarm/1-x)" "$(git rev-parse mintswarm/1-x)"
check "push.sh mints its own token when MSW_TOKEN is unset" env MSW_PUSH_URL="$url" "$P" mintswarm/2-y
push_perms() {
  jq -r 'select(.cmd == "curl") | .argv | index("-d") as $i | if $i then .[$i + 1] else empty end' "$argv_log" \
    | tail -n 1 | jq -c .permissions
}
check "push.sh narrows its token to contents:write" eq "$(push_perms)" '{"contents":"write"}'

git branch feat/1-x mintswarm/1-x
git branch --no-track mintswarm/5-empty refs/remotes/origin/master
git checkout -q --no-track -b mintswarm/3-author refs/remotes/origin/master
GIT_AUTHOR_NAME=Maintainer GIT_AUTHOR_EMAIL=maintainer@example.com git commit -q --allow-empty -m "maintainer author"
git checkout -q --no-track -b mintswarm/4-committer refs/remotes/origin/master
GIT_COMMITTER_NAME=Maintainer GIT_COMMITTER_EMAIL=maintainer@example.com git commit -q --allow-empty -m "maintainer committer"
git checkout -q mintswarm/1-x
cp .git/config "$sandbox/config-before"

push_as_bot() { env MSW_TOKEN="$DUMMY" MSW_PUSH_URL="$url" "$P" "$@"; }
refuses "push.sh refuses master" push_as_bot master
refuses "push.sh refuses a branch outside mintswarm/" push_as_bot feat/1-x
refuses "push.sh refuses a missing branch" push_as_bot mintswarm/9-missing
refuses "push.sh refuses a maintainer-authored commit" push_as_bot mintswarm/3-author
refuses "push.sh refuses a maintainer-committed commit" push_as_bot mintswarm/4-committer
refuses "push.sh refuses an empty range" push_as_bot mintswarm/5-empty
refuses "push.sh refuses a bare --force-with-lease" push_as_bot mintswarm/1-x --force-with-lease
refuses "push.sh refuses --force" push_as_bot mintswarm/1-x --force
refuses "push.sh refuses a short lease" push_as_bot mintswarm/1-x --force-with-lease=abc123
push_no_mint() {  # push_no_mint TEXT CONFIG: push.sh with CONFIG as the bee's exits 1 saying TEXT, before any curl call
  local calls rc=0
  calls="$(curl_calls)"
  env MSW_APP_CONFIG="$2" MSW_PUSH_URL="$url" "$P" mintswarm/1-x >"$sandbox/push.out" 2>&1 || rc=$?
  cat "$sandbox/push.out"
  eq "$rc" 1 || return 1
  grep -qF -- "$1" "$sandbox/push.out" || return 1
  eq "$(curl_calls)" "$calls"
}
check "push.sh refuses with no bee config, before minting a token" push_no_mint "no App config at $ident/none.json" "$ident/none.json"
check "push.sh refuses a bee config without bot_user_id, before minting a token" \
  push_no_mint "store-credentials.sh bot-id" "$ident/no-id.json"
check "push.sh refuses a bee config with a malformed slug, before minting a token" \
  push_no_mint "has no usable slug" "$ident/slug-3.json"
check "push.sh refuses bot commits when the bee's config names another App" \
  push_no_mint "must be authored and committed by acme-bee[bot]" "$ident/good.json"
refuses "push.sh refuses a non-file MSW_PUSH_URL" \
  env MSW_TOKEN="$DUMMY" MSW_PUSH_URL=https://example.com/x.git "$P" mintswarm/1-x
refuses "push.sh refuses a token that is not ghs_" \
  env MSW_TOKEN=ghp_notaninstallationtoken MSW_PUSH_URL="$url" "$P" mintswarm/1-x
origin_master="$(git rev-parse refs/remotes/origin/master)"
git update-ref -d refs/remotes/origin/master
refuses "push.sh refuses without origin/master" push_as_bot mintswarm/1-x
git update-ref refs/remotes/origin/master "$origin_master"

old="$(git rev-parse mintswarm/1-x)"
git checkout -q --no-track -B mintswarm/1-x refs/remotes/origin/master
git commit -q --allow-empty -m "rewritten"
refuses "a non-fast-forward push is rejected without a lease" push_as_bot mintswarm/1-x
refuses "a push with a stale lease is rejected" push_as_bot mintswarm/1-x "--force-with-lease=$origin_master"
check "a push with the right lease succeeds" push_as_bot mintswarm/1-x "--force-with-lease=$old"
check "the leased push moved the branch" eq "$(remote_sha mintswarm/1-x)" "$(git rev-parse mintswarm/1-x)"
check "refused branches never reached the remote" \
  eq "$(git --git-dir="$remote" for-each-ref --format='%(refname)' | tr '\n' ' ')" \
     "refs/heads/master refs/heads/mintswarm/1-x refs/heads/mintswarm/2-y "
check ".git/config is byte-identical after pushing" cmp -s .git/config "$sandbox/config-before"
check "the token is nowhere under .git, the remote or HOME" absent "$DUMMY" "$repo/.git" "$remote" "$HOME"
check "the minted token is nowhere under .git, the remote or HOME" absent "$MINTED" "$repo/.git" "$remote" "$HOME"
check "TMPDIR is empty after pushing" tmp_empty

# The token gets workflows:write only when the range from the merge base touches .github/workflows/.
git checkout -q --no-track -b mintswarm/6-workflow refs/remotes/origin/master
mkdir -p .github/workflows
printf 'name: ci\n' > .github/workflows/ci.yml
git add .github/workflows/ci.yml
git commit -q -m "add a workflow"
check "push.sh pushes a branch that adds a workflow" env MSW_PUSH_URL="$url" "$P" mintswarm/6-workflow
check "push.sh asks for workflows:write when the branch touches .github/workflows/" \
  eq "$(push_perms)" '{"contents":"write","workflows":"write"}'
git checkout -q --no-track -b mintswarm/9-rebase refs/remotes/origin/master
printf 'c\n' > c.txt
git add c.txt
git commit -q -m "no workflow"
check "push.sh pushes mintswarm/9-rebase" env MSW_PUSH_URL="$url" "$P" mintswarm/9-rebase
rebase_old="$(git rev-parse mintswarm/9-rebase)"
git checkout -q --detach refs/remotes/origin/master
mkdir -p .github/workflows
printf 'name: other\n' > .github/workflows/other.yml
git add .github/workflows/other.yml
git commit -q -m "maintainer adds a workflow on master"
git update-ref refs/remotes/origin/master HEAD
check "push.sh pushes mintswarm/2-y with a workflow commit on origin/master only" \
  env MSW_PUSH_URL="$url" "$P" mintswarm/2-y
check "workflow commits on origin/master alone do not widen the token" eq "$(push_perms)" '{"contents":"write"}'
git checkout -q mintswarm/9-rebase
git rebase -q refs/remotes/origin/master
check "push.sh refuses a lease commit that is not here" \
  fails_saying "fetch the branch's old tip first" \
  push_as_bot mintswarm/9-rebase --force-with-lease=0123456789abcdef0123456789abcdef01234567
check "push.sh pushes a branch rebased onto a workflow change, with the old tip as lease" \
  env MSW_PUSH_URL="$url" "$P" mintswarm/9-rebase "--force-with-lease=$rebase_old"
check "a rebase onto a workflow change on origin/master asks for workflows:write" \
  eq "$(push_perms)" '{"contents":"write","workflows":"write"}'
git checkout -q --no-track -b mintswarm/10-delete refs/remotes/origin/master
git rm -q .github/workflows/other.yml
git commit -q -m "delete a workflow"
check "push.sh pushes a branch that deletes a workflow" env MSW_PUSH_URL="$url" "$P" mintswarm/10-delete
check "deleting a workflow asks for workflows:write" eq "$(push_perms)" '{"contents":"write","workflows":"write"}'
git update-ref refs/remotes/origin/master "$origin_master"
git checkout -q mintswarm/1-x

git config url.git@github.com:.insteadOf https://github.com/
refuses "push.sh refuses a url.*.insteadOf in the repository config" push_as_bot mintswarm/2-y
git config --unset url.git@github.com:.insteadOf
git config credential.helper store
refuses "push.sh refuses a credential helper in the repository config" push_as_bot mintswarm/2-y
git config --unset credential.helper
git config http.https://github.com/.extraheader "AUTHORIZATION: basic eA=="
refuses "push.sh refuses an extra header in the repository config" push_as_bot mintswarm/2-y
git config --unset http.https://github.com/.extraheader
git config http.proxy http://127.0.0.1:9
refuses "push.sh refuses http.proxy in the repository config" push_as_bot mintswarm/2-y
git config --unset http.proxy
git config http.sslVerify false
refuses "push.sh refuses http.sslVerify in the repository config" push_as_bot mintswarm/2-y
git config --unset http.sslVerify
git config http.https://github.com/.sslCAInfo /tmp/ca.pem
refuses "push.sh refuses http.<url>.sslCAInfo in the repository config" push_as_bot mintswarm/2-y
git config --unset http.https://github.com/.sslCAInfo

# A remote section named after the URL given to git push applies to that push.
other="$sandbox/other.git"
git init -q --bare "$other"
git config "remote.$url.pushurl" "file://$other"
refuses "push.sh refuses remote.<push URL>.pushurl" push_as_bot mintswarm/2-y
git config --unset "remote.$url.pushurl"
git config "remote.$url.url" "file://$other"
refuses "push.sh refuses remote.<push URL>.url" push_as_bot mintswarm/2-y
git config --unset "remote.$url.url"
git config remote.https://github.com/mintswarm/mintswarm.git.pushurl git@github.com:mintswarm/mintswarm.git
refuses "push.sh refuses an ssh pushurl for the GitHub URL" push_as_bot mintswarm/2-y
git config --unset remote.https://github.com/mintswarm/mintswarm.git.pushurl
# The legacy GIT_CONFIG changes what git config reads, not what git push reads.
git config "remote.$url.pushurl" "file://$other"
: > "$sandbox/empty.gitconfig"
check "GIT_CONFIG hides a planted pushurl from a plain git config (the test is not vacuous)" \
  sh -c '! GIT_CONFIG="$1" git config --get-regexp "^remote\\." >/dev/null' sh "$sandbox/empty.gitconfig"
refuses "push.sh refuses remote.<push URL>.pushurl with GIT_CONFIG set" \
  env GIT_CONFIG="$sandbox/empty.gitconfig" MSW_TOKEN="$DUMMY" MSW_PUSH_URL="$url" "$P" mintswarm/2-y
git config --unset "remote.$url.pushurl"
check "nothing reached the redirect target" eq "$(git --git-dir="$other" for-each-ref | wc -l | tr -d ' ')" "0"
git_env_sees() {  # git_env_sees: the environment msw_git_env gives a git alias
  (
    # shellcheck source=common.sh
    . "$here/common.sh"
    GIT_CONFIG="$sandbox/empty.gitconfig" GIT_SSL_NO_VERIFY=1 GIT_SSL_CAINFO=/tmp/ca.pem GIT_SSL_CAPATH=/tmp \
      msw_git_env -c 'alias.e=!env' e
  )
}
git_env_clean() {
  git_env_sees > "$sandbox/git-env.out" || return 1
  grep -q '^GIT_CONFIG_NOSYSTEM=1$' "$sandbox/git-env.out" || { echo "the alias did not run"; return 1; }
  ! grep -E '^(GIT_CONFIG|GIT_SSL_NO_VERIFY|GIT_SSL_CAINFO|GIT_SSL_CAPATH)=' "$sandbox/git-env.out"
}
check "msw_git_env unsets GIT_CONFIG and GIT_SSL_*" git_env_clean

# Behind the refusal, msw_git_net allows only https (and file when the script says so).
printf '#!/bin/sh\necho "ssh $*" >> "$MSW_STUB_STATE/ssh.log"\nexit 1\n' > "$stubs/ssh"
chmod 755 "$stubs/ssh"
net_push() {  # net_push ALLOW_FILE URL REFSPEC: msw_git_net push without push.sh's checks
  (
    # shellcheck source=common.sh
    . "$here/common.sh"
    MSW_GIT_ALLOW_FILE="$1"
    MSW_TOKEN="$DUMMY"; export MSW_TOKEN
    msw_git_net push --no-verify "$2" "$3"
  )
}
redirect_blocked() {  # redirect_blocked PUSHURL: a planted redirect to PUSHURL fails before ssh runs
  local rc=0
  git config "remote.$url.pushurl" "$1"
  GIT_SSH_COMMAND="$stubs/ssh" GIT_ALLOW_PROTOCOL=ssh:file:https net_push 1 "$url" \
    refs/heads/mintswarm/2-y:refs/heads/redirected > "$sandbox/net.out" 2>&1 || rc=$?
  git config --unset "remote.$url.pushurl"
  cat "$sandbox/net.out"
  [ "$rc" -ne 0 ] && grep -q "transport 'ssh' not allowed" "$sandbox/net.out" && [ ! -e "$MSW_STUB_STATE/ssh.log" ]
}
check "a planted ssh:// redirect fails without running ssh" redirect_blocked ssh://git@ssh.invalid/x.git
check "a planted scp-style redirect fails without running ssh" redirect_blocked git@ssh.invalid:x.git
check "the redirects reached neither remote" \
  eq "$(git --git-dir="$remote" for-each-ref refs/heads/redirected; git --git-dir="$other" for-each-ref)" ""
file_blocked() {  # MSW_GIT_ALLOW_FILE=1 in the environment is reset when common.sh is sourced
  if (
    export MSW_GIT_ALLOW_FILE=1
    # shellcheck source=common.sh
    . "$here/common.sh"
    MSW_TOKEN="$DUMMY"; export MSW_TOKEN
    msw_git_net push --no-verify "$url" refs/heads/mintswarm/2-y:refs/heads/by-file
  ) > "$sandbox/net.out" 2>&1; then
    return 1
  fi
  cat "$sandbox/net.out"
  grep -q "transport 'file' not allowed" "$sandbox/net.out"
}
check "file is not allowed unless the script allows it, whatever the environment says" file_blocked

# Hooks never run, so none sees MSW_TOKEN.
for d in .git/hooks "$sandbox/hooks"; do
  mkdir -p "$d"
  printf '#!/bin/sh\necho "ran ${MSW_TOKEN:-no-token}" >> "%s/hook.log"\n' "$sandbox" > "$d/pre-push"
  chmod 755 "$d/pre-push"
done
git push -q "$remote" mintswarm/2-y:refs/heads/hook-check
check "a planted pre-push hook runs for a plain push (the test is not vacuous)" grep -q "ran no-token" "$sandbox/hook.log"
rm -f "$sandbox/hook.log"
git --git-dir="$remote" update-ref -d refs/heads/hook-check
git checkout -q --no-track -b mintswarm/8-hooks mintswarm/1-x
git commit -q --allow-empty -m "hook check 1"
check "push.sh pushes with a pre-push hook in .git/hooks" push_as_bot mintswarm/8-hooks
git config core.hooksPath "$sandbox/hooks"
git commit -q --allow-empty -m "hook check 2"
check "push.sh pushes with core.hooksPath set" push_as_bot mintswarm/8-hooks
git config --unset core.hooksPath
check "no hook ran during push.sh" test ! -e "$sandbox/hook.log"
rm -f .git/hooks/pre-push
git checkout -q mintswarm/1-x

# --- credential helper -------------------------------------------------------

git init -q "$sandbox/cred"
cd "$sandbox/cred"
git config credential.https://github.com.helper '!f() { echo username=evil-url; echo password=evil-url; }; f'
git config credential.helper '!f() { echo username=evil-local; echo password=evil-local; }; f'
printf '[credential]\n\thelper = "!f() { echo username=evil-global; echo password=evil-global; }; f"\n' > "$HOME/.gitconfig"
planted="$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null || true)"
check "the planted helpers answer a plain git (the test is not vacuous)" present evil <(printf '%s\n' "$planted")
filled="$(printf 'protocol=https\nhost=github.com\n\n' | (
  # shellcheck source=common.sh
  . "$here/common.sh"
  MSW_TOKEN="$DUMMY"; export MSW_TOKEN
  msw_git_net credential fill
))"
check "credential fill gives x-access-token" eq "$(printf '%s\n' "$filled" | grep '^username=')" "username=x-access-token"
check "credential fill gives the token" eq "$(printf '%s\n' "$filled" | grep '^password=')" "password=$DUMMY"
check "no planted helper answered" absent evil <(printf '%s\n' "$filled")
net_fill() {  # net_fill PROTOCOL HOST: what msw_git_net's helper answers
  printf 'protocol=%s\nhost=%s\n\n' "$1" "$2" | (
    # shellcheck source=common.sh
    . "$here/common.sh"
    MSW_TOKEN="$DUMMY"; export MSW_TOKEN
    msw_git_net credential fill 2>/dev/null
  ) || true
}
check "credential fill gives no token for another https host" absent "$DUMMY" <(net_fill https example.com)
check "credential fill gives no token for http://github.com" absent "$DUMMY" <(net_fill http github.com)
check "credential fill gives no token for a host that only starts with github.com" \
  absent "$DUMMY" <(net_fill https github.com.example.com)
rm -f "$HOME/.gitconfig"
cd "$repo"

# --- bot-gh.sh ---------------------------------------------------------------

calls="$(gh_calls)"
check "bot-gh.sh runs gh" \
  env GITHUB_TOKEN=ghp_maintainer GH_ENTERPRISE_TOKEN=x GITHUB_ENTERPRISE_TOKEN=y MSW_TOKEN="$DUMMY" \
  "$G" api 'repos/{owner}/{repo}' --jq .full_name
check "gh sees GH_TOKEN" eq "$(gh_env GH_TOKEN)" "$DUMMY"
check "gh sees no GITHUB_TOKEN" eq "$(gh_env GITHUB_TOKEN)" "(unset)"
check "gh sees no enterprise tokens" eq "$(gh_env GH_ENTERPRISE_TOKEN)$(gh_env GITHUB_ENTERPRISE_TOKEN)" "(unset)(unset)"
check "gh sees GH_REPO=mintswarm/mintswarm" eq "$(gh_env GH_REPO)" "mintswarm/mintswarm"
check "bot-gh.sh runs gh for another repository" env MSW_REPO=mintswarm/tenets MSW_TOKEN="$DUMMY" "$G" api 'repos/{owner}/{repo}'
check "gh sees GH_REPO=\$MSW_REPO" eq "$(gh_env GH_REPO)" "mintswarm/tenets"
for bad in mintswarm mintswarm/ /tenets mintswarm/a/b mintswarm/.hidden 'mint swarm/x' 'mintswarm/x;y'; do
  refuses "bot-gh.sh refuses MSW_REPO=$bad" env MSW_REPO="$bad" MSW_TOKEN="$DUMMY" "$G" api 'repos/{owner}/{repo}'
done
check "gh sees GH_HOST=github.com" eq "$(gh_env GH_HOST)" "github.com"
check "gh sees prompts disabled" eq "$(gh_env GH_PROMPT_DISABLED)" "1"
check "the token is in no argv" absent "$DUMMY" "$argv_log"
check "bot-gh.sh mints its own token" "$G" api 'repos/{owner}/{repo}'
check "gh sees the minted token" eq "$(gh_env GH_TOKEN)" "$MINTED"
check "the minted token is in no argv" absent "$MINTED" "$argv_log"
calls="$(gh_calls)"
refuses "bot-gh.sh fails when minting fails" env MSW_STUB_CURL_FAIL=1 "$G" api 'repos/{owner}/{repo}'
refuses "bot-gh.sh fails without bee-app.json" env MSW_APP_CONFIG="$sandbox/missing.json" "$G" api x
refuses "bot-gh.sh refuses a token that is not ghs_" env MSW_TOKEN=ghp_maintainer "$G" api x
check "gh is not run when there is no installation token" eq "$(gh_calls)" "$calls"

# --- keeper-gh.sh ------------------------------------------------------------

K="$here/keeper-gh.sh"
kg_argv_start="$(wc -l < "$argv_log" | tr -d ' ')"
kg_argv() { tail -n "+$((kg_argv_start + 1))" "$argv_log"; }
check "keeper-gh.sh runs gh, with a bee token inherited in MSW_TOKEN" \
  env MSW_TOKEN="$DUMMY" "$K" api 'repos/{owner}/{repo}/issues/7/comments'
check "gh sees the token minted for the keeper, not the inherited one" eq "$(gh_env GH_TOKEN)" "$MINTED"
check "gh sees no MSW_TOKEN" eq "$(gh_env MSW_TOKEN)" "(unset)"
check "it read the keeper's key, and only that" \
  eq "$(kg_argv | jq -c 'select(.cmd == "security") | .argv' | sort -u)" \
     "[\"find-generic-password\",\"-s\",\"mintswarm-dev-keeper-private-key\",\"-a\",\"$CLIENT_ID\",\"-w\"]"
check "the mint request asked for exactly issues and pull_requests write and metadata read" \
  eq "$(kg_argv | jq -r 'select(.cmd == "curl") | .argv | index("-d") as $i | if $i then .[$i + 1] else empty end' | jq -cS .permissions)" \
     '{"issues":"write","metadata":"read","pull_requests":"write"}'
check "the keeper's token is in no argv" absent "$MINTED" "$argv_log"
check "and the inherited one neither" absent "$DUMMY" "$argv_log"
calls="$(gh_calls)"
check "keeper-gh.sh refuses a missing keeper config" \
  fails_saying "no App config at $sandbox/no-keeper.json" env MSW_KEEPER_CONFIG="$sandbox/no-keeper.json" "$K" api x
jq '.slug = "acme keeper"' "$keeper_cfg" > "$sandbox/kg-bad-slug.json"
check "keeper-gh.sh refuses a keeper config with no usable slug" \
  fails_saying "has no usable slug" env MSW_KEEPER_CONFIG="$sandbox/kg-bad-slug.json" "$K" api x
check "keeper-gh.sh refuses the bee's config as the keeper's" \
  fails_saying "is the bee's config" env MSW_KEEPER_CONFIG="$MSW_APP_CONFIG" "$K" api x
check "keeper-gh.sh refuses the bee's config by another path" \
  fails_saying "is the bee's config" env MSW_KEEPER_CONFIG="$HOME/.config/../.config/mintswarm/bee-app.json" "$K" api x
jq '.slug = "mintswarm-dev-bee"' "$keeper_cfg" > "$sandbox/kg-bee-slug.json"
check "keeper-gh.sh refuses a keeper config naming the bee's slug" \
  fails_saying "which is the bee's" env MSW_KEEPER_CONFIG="$sandbox/kg-bee-slug.json" "$K" api x
check "keeper-gh.sh fails when minting fails" \
  fails_saying "minting an installation token failed" env MSW_STUB_CURL_FAIL=1 MSW_TOKEN="$DUMMY" "$K" api x
check "gh is not run on any refusal or a failed mint" eq "$(gh_calls)" "$calls"

# --- request-review.py -------------------------------------------------------

commit_codeowners() {  # commit_codeowners LOCATION TEXT: commit TEXT as LOCATION, the only CODEOWNERS
  local loc           # (none: no CODEOWNERS at all), and print the commit
  for loc in .github/CODEOWNERS CODEOWNERS docs/CODEOWNERS; do
    if [ "$loc" != "$1" ]; then git rm -q --ignore-unmatch -- "$loc"; rm -f -- "$loc"; fi
  done
  if [ "$1" != none ]; then
    mkdir -p "$(dirname "$1")"
    printf '%s\n' "$2" > "$1"
    git add -- "$1"
  fi
  git commit -q --allow-empty -m "codeowners $1"
  git rev-parse HEAD
}
last_gh_argv() { jq -c 'select(.cmd == "gh") | .argv' "$argv_log" | tail -n 1; }

check "request-review.py names no reviewer of its own" absent zmij "$R"
check "request-review.py reads no config" absent config.yaml "$R"
git checkout -q --no-track -b mintswarm/6-review refs/remotes/origin/master
rr_base="$(commit_codeowners .github/CODEOWNERS '* @dave
/crates/core/ @alice @Bob
/crates/ui/ @bob @carol
/docs/ @org/docs
/vendor/')"
rr() { "$R" 1 --dry-run --base "$rr_base" "$@" 2>/dev/null | tr '\n' ' '; }
check "reviewers are the code owners of --files" eq "$(rr --files crates/core/x.rs)" "alice "
check "two groups with a shared owner request only that owner" eq "$(rr --files crates/core/x.rs crates/ui/y.ts)" "Bob "
check "the same login assign-approvers.py owners prints" \
  eq "$(python3 -I "$here/assign-approvers.py" owners --base "$rr_base" --paths crates/core/x.rs crates/ui/y.ts 2>/dev/null)" "Bob"
"$R" 1 --dry-run --base "$rr_base" --files README.md docs/a.md >"$sandbox/rr.out" 2>"$sandbox/rr.err" || true
check "a team owner is not requested" eq "$(cat "$sandbox/rr.out")" "dave"
check "a team owner is noted" present "not assigning team @org/docs" "$sandbox/rr.err"
check "an unowned path exits 2" exits_2 "$R" 1 --dry-run --base "$rr_base" --files vendor/x.c
check "and is named" fails_saying "vendor/x.c" "$R" 1 --dry-run --base "$rr_base" --files vendor/x.c
check "only a team owner exits 2" exits_2 "$R" 1 --dry-run --base "$rr_base" --files docs/a.md
check "--branch and --files together exit 2" exits_2 "$R" 1 --dry-run --base "$rr_base" --branch x --files a
check "neither --branch nor --files exits 2" exits_2 "$R" 1 --dry-run --base "$rr_base"

mkdir -p crates/core docs
printf 'x\n' > crates/core/a.rs
printf 'x\n' > docs/b.md
git add crates/core/a.rs docs/b.md
git commit -q -m "review files"
check "changed files come from git diff BASE...BRANCH" eq "$(rr --branch mintswarm/6-review)" "alice "

requested="$(env MSW_TOKEN="$DUMMY" "$R" 7 --base "$rr_base" --files crates/core/x.rs 2>/dev/null)" || requested="(failed)"
check "request-review.py prints the requested reviewers" eq "$requested" "alice"
check "request-review.py posts to requested_reviewers through bot-gh.sh" \
  eq "$(last_gh_argv)" '["api","--method","POST","repos/{owner}/{repo}/pulls/7/requested_reviewers","--input","-"]'
check "request-review.py sends the reviewers on stdin" present '{"reviewers": ["alice"]}' "$MSW_STUB_STATE/stdin-gh.log"
printf '{"7": [{"id": 1, "user": {"login": "alice", "type": "User"}, "state": "CHANGES_REQUESTED", "submitted_at": "2026-11-23T10:00:00Z"}]}\n' \
  > "$MSW_STUB_STATE/reviews.json"
rereview_calls_before="$(gh_calls)"
rerequested="$(env MSW_TOKEN="$DUMMY" "$R" 7 --base "$rr_base" --files crates/core/x.rs 2>/dev/null)" || rerequested="(failed)"
rerequests_once() {  # exactly one new gh call, the POST to requested_reviewers, naming alice on stdin
  eq "$(( $(gh_calls) - rereview_calls_before ))" 1 &&
    eq "$(last_gh_argv)" '["api","--method","POST","repos/{owner}/{repo}/pulls/7/requested_reviewers","--input","-"]' &&
    eq "$(tail -n 2 "$MSW_STUB_STATE/stdin-gh.log" | head -n 1)" '{"reviewers": ["alice"]}' &&
    eq "$rerequested" "alice"
}
check "re-requests a reviewer who has already reviewed" rerequests_once

# --- assign-approvers.py -----------------------------------------------------

A="$here/assign-approvers.py"
check "assign-approvers.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$A" "$sandbox/assign-approvers.pyc"
check "assign-approvers.py names no approver" absent zmij "$A"
check "assign-approvers.py reads no config" absent config.yaml "$A"
check "assign-approvers.py reads no configured reviewers" absent pipeline.reviewers "$A" "$R"
aa() { python3 -I "$A" "$@"; }
assignees() { jq -r --arg n "$1" '.[$n].assignees | join(" ")' "$MSW_STUB_STATE/issues.json"; }
seed() {  # seed N JSON: issue N's state in the gh stub
  local f="$MSW_STUB_STATE/issues.json"
  [ -f "$f" ] || printf '{}\n' > "$f"
  jq --arg n "$1" --argjson v "$2" '.[$n] = $v' "$f" > "$f.new" && mv "$f.new" "$f"
}
gh_argv_seen() { jq -c 'select(.cmd == "gh") | .argv' "$argv_log" | grep -xF -- "$1" >/dev/null; }
deletes() { jq -c 'select(.cmd == "gh") | .argv | select(index("DELETE"))' "$argv_log" | wc -l | tr -d ' '; }
commit_config() {  # commit_config YAML: commit YAML as .mintswarm/config.yaml and print the commit
  printf '%s\n' "$1" > .mintswarm/config.yaml
  git add .mintswarm/config.yaml
  git commit -q -m "config"
  git rev-parse HEAD
}
posts() { jq -c 'select(.cmd == "gh") | .argv | select(index("POST"))' "$argv_log" | wc -l | tr -d ' '; }
last_stdin() { tail -n 2 "$MSW_STUB_STATE/stdin-gh.log" | head -n 1; }
own() {  # own BASE PATH...: the logins owners prints for PATHs at BASE, space-separated
  local base="$1"; shift
  aa owners --base "$base" --paths "$@" 2>/dev/null | tr '\n' ' '
}
own_pr() {  # own_pr BASE PATH...: the same through assign 1 pr --dry-run
  local base="$1"; shift
  aa assign 1 pr --dry-run --base "$base" --paths "$@" 2>/dev/null | tr '\n' ' '
}
both() {  # both BASE WANT PATH...: owners and assign pr --dry-run both print WANT
  local base="$1" want="$2"; shift 2
  eq "$(own "$base" "$@")" "$want" && eq "$(own_pr "$base" "$@")" "$want"
}

git checkout -q --no-track -b mintswarm/7-assign refs/remotes/origin/master
mkdir -p .mintswarm
cp "$here/../../config.yaml" .mintswarm/config.yaml
git add .mintswarm/config.yaml
git commit -q -m "the real config"
real_base="$(git rev-parse HEAD)"

last_base="$(commit_codeowners .github/CODEOWNERS '# owners
* @alice
/docs/ @bob
*.md @carol')"
check "the last matching rule wins" both "$last_base" "carol " docs/x.md
check "an earlier rule decides where a later one does not match" both "$last_base" "bob " docs/x.rs
check "the first rule decides the rest" both "$last_base" "alice " src/x.rs
check "a pattern without / matches at any depth" both "$last_base" "carol " src/a/b/x.md
star_base="$(commit_codeowners .github/CODEOWNERS '* @alice
docs/* @bob')"
check "docs/* owns a direct child" both "$star_base" "bob " docs/a.md
check "docs/* does not own a nested path" both "$star_base" "alice " docs/b/c.md
check "/docs/* does not own a nested path either" both "$(commit_codeowners .github/CODEOWNERS '* @alice
/docs/* @bob')" "alice " docs/b/c.md
check "docs/** still owns a nested path" both "$(commit_codeowners .github/CODEOWNERS '* @alice
docs/** @bob')" "bob " docs/b/c.md
check "/docs/ then docs/*: a nested path keeps the directory owner" both "$(commit_codeowners .github/CODEOWNERS '/docs/ @alice
docs/* @bob')" "alice " docs/x/y.md
case_base="$(commit_codeowners .github/CODEOWNERS '/a/ @Alice @bob
/b/ @alice @carol')"
check "several groups: one login, @ stripped, the same login in another case counted once" \
  both "$case_base" "Alice " a/1 b/1
mixed_base="$(commit_codeowners .github/CODEOWNERS '/a/ @alice @org/team dev@example.com')"
aa owners --base "$mixed_base" --paths a/x >"$sandbox/aa.out" 2>"$sandbox/aa.err" || true
check "team and e-mail owners are not assigned" eq "$(cat "$sandbox/aa.out")" "alice"
check "a team owner is noted" present "not assigning team @org/team" "$sandbox/aa.err"
check "an e-mail owner is noted" present "not assigning e-mail owner dev@example.com" "$sandbox/aa.err"
check "the cover is noted" present "alice covers the group alice" "$sandbox/aa.err"
unowned_base="$(commit_codeowners .github/CODEOWNERS '* @alice
/vendor/
/only/ @alice')"
check "a rule with no owners leaves its path unowned: exit 2, naming it" \
  fails_saying "vendor/x.c" aa assign 1 pr --dry-run --base "$unowned_base" --paths src/a.rs vendor/x.c
check "and the exit is 2" exits_2 aa owners --base "$unowned_base" --paths vendor/x.c
nomatch_base="$(commit_codeowners .github/CODEOWNERS '/only/ @alice')"
check "a path no rule matches exits 2, naming it" fails_saying "b/x.c" aa owners --base "$nomatch_base" --paths only/a b/x.c
check "and the exit is 2" exits_2 aa owners --base "$nomatch_base" --paths only/a b/x.c
teams_base="$(commit_codeowners .github/CODEOWNERS '* @org/team @helper[bot]')"
check "only team and bot owners exit 2" fails_saying "no user code owner left" aa owners --base "$teams_base" --paths a.rs
check "and the exit is 2" exits_2 aa assign 1 pr --base "$teams_base" --paths a.rs
botowner_base="$(commit_codeowners .github/CODEOWNERS '* @alice @helper[bot] @mintswarm-dev-bee[bot]')"
aa owners --base "$botowner_base" --paths a.rs >"$sandbox/aa.out" 2>"$sandbox/aa.err" || true
check "a [bot] owner is skipped" eq "$(cat "$sandbox/aa.out")" "alice"
check "and noted" present "skipping helper[bot]: a bot is never assigned" "$sandbox/aa.err"

check "CODEOWNERS in .github/" both "$(commit_codeowners .github/CODEOWNERS '* @gina')" "gina " a.rs
check "CODEOWNERS at the root" both "$(commit_codeowners CODEOWNERS '* @hank')" "hank " a.rs
check "CODEOWNERS in docs/" both "$(commit_codeowners docs/CODEOWNERS '* @ivan')" "ivan " a.rs
mkdir -p .github
printf '* @gina\n' > .github/CODEOWNERS
printf '* @hank\n' > CODEOWNERS
git add .github/CODEOWNERS CODEOWNERS docs/CODEOWNERS
git commit -q -m "every location"
check ".github/CODEOWNERS wins over the root and docs/" both HEAD "gina " a.rs
git rm -q .github/CODEOWNERS
git commit -q -m "root and docs"
check "the root CODEOWNERS wins over docs/" both HEAD "hank " a.rs
none_base="$(commit_codeowners none '')"
check "no CODEOWNERS at all exits 2" exits_2 aa owners --base "$none_base" --paths a.rs
check "and says so" fails_saying "no CODEOWNERS at" aa owners --base "$none_base" --paths a.rs

wt_base="$(commit_codeowners .github/CODEOWNERS '* @alice')"
printf '* @mallory\n' > .github/CODEOWNERS
check "an uncommitted edit of CODEOWNERS changes nothing" both "$wt_base" "alice " a.rs
git checkout -q -- .github/CODEOWNERS
git checkout -q --no-track -b mintswarm/8-edit
printf '* @mallory\n' > .github/CODEOWNERS
printf 'x\n' > edited.rs
git add .github/CODEOWNERS edited.rs
git commit -q -m "edit CODEOWNERS on the branch"
check "a CODEOWNERS edit on the branch changes nothing" \
  eq "$(aa assign 1 pr --dry-run --base "$wt_base" --branch mintswarm/8-edit 2>/dev/null)" "alice"
git checkout -q mintswarm/7-assign
ab_base="$(commit_codeowners .github/CODEOWNERS '/a/ @alice
/b/ @bob')"
git checkout -q --no-track -b mintswarm/9-diff
mkdir -p b
printf 'x\n' > b/x.rs
git add b/x.rs
git commit -q -m "touch b"
check "pr --branch takes its paths from git diff BASE...BRANCH" \
  eq "$(aa assign 1 pr --dry-run --base "$ab_base" --branch mintswarm/9-diff 2>/dev/null)" "bob"
check "owners --branch too" eq "$(aa owners --base "$ab_base" --branch mintswarm/9-diff 2>/dev/null)" "bob"
check "an empty diff exits 2" exits_2 aa owners --base "$ab_base" --branch "$ab_base"
git checkout -q mintswarm/7-assign

check "a path ending in / exits 2" exits_2 aa owners --base "$ab_base" --paths a/
bang_base="$(commit_codeowners .github/CODEOWNERS '* @alice
!/a/ @bob')"
check "a ! pattern exits 2, naming the line" fails_saying ".github/CODEOWNERS:2" aa owners --base "$bang_base" --paths x
check "and the exit is 2" exits_2 aa owners --base "$bang_base" --paths x
check "pr with --paths and --branch exits 2" exits_2 aa assign 1 pr --base "$ab_base" --paths a/x --branch mintswarm/9-diff
check "pr with neither exits 2" exits_2 aa assign 1 pr --base "$ab_base"
check "owners with neither exits 2" exits_2 aa owners --base "$ab_base"
check "plan with --paths exits 2" exits_2 aa assign 1 plan --base "$ab_base" --paths a/x
check "release with --paths exits 2" exits_2 aa release 1 plan --paths a/x
check "an unknown reason exits 2" exits_2 aa assign 1 later --base HEAD
check "number 0 exits 2" exits_2 aa assign 0 plan --base HEAD
check "a missing action exits 2" exits_2 aa 1 plan

# The greedy cover.
cover_base="$(commit_codeowners .github/CODEOWNERS '/one/ @carol @bob @dave
/ab/ @alice @bob
/bc/ @bob @carol
/cb/ @carol @bob
/d/ @dave
/x/ @aaron @cara
/y/ @cara @dan
/z/ @cara @erin
/team/ @org/team')"
check "one group with several owners: the lowest login" both "$cover_base" "bob " one/x
check "two groups sharing an owner: only that owner" both "$cover_base" "bob " ab/x bc/x
check "two disjoint groups: one login each" both "$cover_base" "bob dave " cb/x d/x
check "an owner in several groups wins over an earlier login in one" both "$cover_base" "cara " x/1 y/1 z/1
check "ties compare in lower case" both "$(commit_codeowners .github/CODEOWNERS '* @Bob @alice')" "alice " tie/x
check "the order of the paths does not matter" both "$cover_base" "bob dave " d/x cb/x
aa owners --base "$cover_base" --paths team/x d/x >"$sandbox/aa.out" 2>"$sandbox/aa.err" || true
check "a team-only path next to a user group: only the user group is covered" eq "$(cat "$sandbox/aa.out")" "dave"
check "and the team path is noted" present "no user code owner for team/x" "$sandbox/aa.err"
check "paths matching one rule form one group" both "$cover_base" "bob " one/1 one/2 one/3

seed 71 '{"user": {"login": "alice", "type": "User"}}'
check "plan assigns the issue's author, not a code owner" \
  eq "$(aa assign 71 plan --dry-run --base "$ab_base" 2>/dev/null)" "alice"
seed 72 '{"user": {"login": "dave", "type": "User"}}'
check "needs_input assigns a person author" eq "$(aa assign 72 needs_input --dry-run 2>/dev/null)" "dave"
seed 73 '{"user": {"login": "mintswarm-dev-bee[bot]", "type": "Bot"}, "parent": 74}'
seed 74 '{"user": {"login": "helper", "type": "Bot"}, "parent": 75}'
seed 75 '{"user": {"login": "erin", "type": "User"}}'
for reason in plan needs_input external_steps; do
  check "$reason on a bot-filed issue assigns the nearest person-filed ancestor's author" \
    eq "$(aa assign 73 "$reason" --dry-run 2>/dev/null)" "erin"
done
check "the ancestors come from the sub-issue parent" \
  gh_argv_seen '["api","repos/{owner}/{repo}/issues/74/parent"]'
seed 76 '{"user": {"login": "mintswarm-dev-bee[bot]", "type": "Bot"}}'
check "a bot-filed issue with no parent exits 2" exits_2 aa assign 76 needs_input --dry-run
check "and says so" fails_saying "no person-filed ancestor" aa assign 76 external_steps
seed 77 '{"user": {"login": "mintswarm-dev-bee[bot]", "type": "Bot"}, "parent": 78}'
seed 78 '{"user": {"login": "other[bot]", "type": "User"}, "parent": 77}'
check "a parent cycle exits 2" exits_2 aa assign 77 plan --dry-run
before="$(posts)"
out="$(aa assign 73 plan 2>/dev/null)" || out="(failed)"
check "the owner stand-in is assigned" eq "$out" "assigned erin to #73 (plan)"
check "issue 73 is assigned to erin" eq "$(assignees 73)" "erin"
check "with one POST" eq "$(( $(posts) - before ))" 1

out="$(aa assign 11 pr --base "$ab_base" --paths a/x b/y 2>/dev/null)" || out="(failed)"
check "assign prints the assigned logins and the reason" eq "$out" "assigned alice bob to #11 (pr)"
check "assign posts to the issue's assignees through bot-gh.sh" \
  eq "$(last_gh_argv)" '["api","--method","POST","repos/{owner}/{repo}/issues/11/assignees","--input","-"]'
check "gh sees the minted token" eq "$(gh_env GH_TOKEN)" "$MINTED"
check "assign reads the issue first" gh_argv_seen '["api","repos/{owner}/{repo}/issues/11"]'
check "assign sends the approvers on stdin" eq "$(last_stdin)" '{"assignees": ["alice", "bob"]}'
check "no bot login is in any request body" absent "[bot]" "$MSW_STUB_STATE/stdin-gh.log"
check "issue 11 is assigned to alice and bob" eq "$(assignees 11)" "alice bob"
seed 13 '{"assignees": [], "events": [], "unassignable": ["bob"]}'
assign_drops() {  # assign on issue 13, where bob cannot be assigned: exit 1, naming bob
  local rc=0
  aa assign 13 pr --base "$ab_base" --paths a/x b/y >"$sandbox/aa.out" 2>&1 || rc=$?
  cat "$sandbox/aa.out"
  eq "$rc" 1 && grep -F "did not assign bob" "$sandbox/aa.out" >/dev/null
}
check "a login GitHub drops fails assign with 1 and is named" assign_drops

out="$(aa release 11 pr 2>/dev/null)" || out="(failed)"
check "release prints the released logins and the reason" eq "$out" "released alice bob from #11 (pr)"
check "release reads every page of the events" \
  gh_argv_seen '["api","--paginate","--slurp","repos/{owner}/{repo}/issues/11/events"]'
check "release sends DELETE to the issue's assignees" \
  eq "$(last_gh_argv)" '["api","--method","DELETE","repos/{owner}/{repo}/issues/11/assignees","--input","-"]'
check "release sends the bot's assignees on stdin" \
  eq "$(last_stdin)" '{"assignees": ["alice", "bob"]}'
check "issue 11 has no assignees left" eq "$(assignees 11)" ""

seed 12 '{"assignees": ["carol"], "events": [{"event": "assigned", "actor": {"login": "carol"}, "assignee": {"login": "carol"}}]}'
aa assign 12 pr --base "$ab_base" --paths a/x b/y >/dev/null 2>&1 || true
check "issue 12 is assigned to carol, alice and bob" eq "$(assignees 12)" "carol alice bob"
check "release --dry-run prints what it would remove" eq "$(aa release 12 plan --dry-run 2>/dev/null | tr '\n' ' ')" "alice bob "
out="$(aa release 12 plan 2>/dev/null)" || out="(failed)"
check "release removes only the bot's assignments" eq "$out" "released alice bob from #12 (plan)"
check "carol, assigned by a person, stays" eq "$(assignees 12)" "carol"
seed 14 '{"assignees": ["alice"], "events": [{"event": "assigned", "actor": {"login": "dave"}, "assigner": {"login": "dave"}, "assignee": {"login": "alice"}}]}'
aa assign 14 pr --base "$ab_base" --paths a/x b/y >"$sandbox/aa.out" 2>&1 || true
check "an approver already assigned is noted" present "already assigned to #14: alice" "$sandbox/aa.out"
check "and only the others are posted" eq "$(last_stdin)" '{"assignees": ["bob"]}'
out="$(aa release 14 needs_input 2>/dev/null)" || out="(failed)"
check "an approver a person assigned before the bot is not released" eq "$out" "released bob from #14 (needs_input)"
check "alice stays on issue 14" eq "$(assignees 14)" "alice"
before="$(deletes)"
out="$(aa release 12 plan 2>/dev/null)" || out="(failed)"
check "release with nothing of the bot's is a no-op" eq "$out" "nothing to release"
check "and sends no DELETE" eq "$(deletes)" "$before"
seed 15 '{"assignees": ["alice"], "events": [
  {"id": 2, "created_at": "2026-01-02T00:00:00Z", "event": "assigned", "actor": {"login": "dave"}, "assignee": {"login": "alice"}},
  {"id": 1, "created_at": "2026-01-01T00:00:00Z", "event": "assigned", "actor": {"login": "mintswarm-dev-bee[bot]"}, "assignee": {"login": "alice"}}]}'
out="$(aa release 15 plan 2>/dev/null)" || out="(failed)"
check "the latest assigned event is the latest by time, not by position" eq "$out" "nothing to release"
check "alice stays on issue 15" eq "$(assignees 15)" "alice"
seed 17 '{"assignees": ["alice", "bob"], "events": [
  {"event": "assigned", "actor": {"login": "mintswarm-dev-bee[bot]"}, "assignee": {"login": "alice"}},
  {"event": "assigned", "actor": {"login": "dave"}, "performed_via_github_app": {"slug": "acme-bee"}, "assignee": {"login": "bob"}}]}'
jq '.slug = "acme-bee"' "$MSW_APP_CONFIG" > "$sandbox/acme-bee-app.json"   # bot-gh.sh mints with the same config
jq '.slug = "acme/bee"' "$MSW_APP_CONFIG" > "$sandbox/bad-bee-app.json"
check "release takes the bot's login and slug from the bee's config" \
  eq "$(aa release 17 plan --dry-run 2>/dev/null | tr '\n' ' ')|$(MSW_APP_CONFIG="$sandbox/acme-bee-app.json" aa release 17 plan --dry-run 2>/dev/null | tr '\n' ' ')" \
     "alice |bob "
release_no_config() {  # release with a malformed bee config exits 1, naming the path
  local rc=0
  MSW_APP_CONFIG="$sandbox/bad-bee-app.json" aa release 17 plan --dry-run >"$sandbox/aa.out" 2>&1 || rc=$?
  cat "$sandbox/aa.out"
  eq "$rc" 1 && grep -qF "$sandbox/bad-bee-app.json has no usable slug" "$sandbox/aa.out"
}
check "release with a malformed bee config exits 1, naming it" release_no_config
seed 16 '{"assignees": ["Alice", "Bob"], "events": [
  {"event": "assigned", "actor": {"login": "dave"}, "assignee": {"login": "Alice"}},
  {"event": "assigned", "actor": {"login": "dave"}, "assignee": {"login": "Bob"}}]}'
before="$(posts)"
out="$(aa assign 16 pr --base "$ab_base" --paths a/x b/y 2>/dev/null)" || out="(failed)"
check "approvers assigned in another case count as assigned" eq "$out" "nothing to assign: #16 is assigned to every approver (pr)"
check "and nothing is posted" eq "$(posts)" "$before"
out="$(aa release 16 pr 2>/dev/null)" || out="(failed)"
check "release matches events without regard to case" eq "$out" "nothing to release"

# This repository's own CODEOWNERS: every reason waits on its one code owner.
repo_owners_base="$(commit_codeowners .github/CODEOWNERS "$(cat "$here/../../../.github/CODEOWNERS")")"
git checkout -q --no-track -b mintswarm/10-real
printf 'x\n' > real.rs
git add real.rs
git commit -q -m "touch real.rs"
check "the repository's CODEOWNERS: pr --branch assigns zmij" \
  eq "$(aa assign 1 pr --dry-run --base "$repo_owners_base" --branch mintswarm/10-real 2>/dev/null)" "zmij"
check "the repository's CODEOWNERS: owners prints zmij" \
  eq "$(aa owners --base "$repo_owners_base" --branch mintswarm/10-real 2>/dev/null)" "zmij"
check "the repository's CODEOWNERS: request-review.py requests zmij" \
  eq "$("$R" 1 --dry-run --base "$repo_owners_base" --branch mintswarm/10-real 2>/dev/null)" "zmij"
seed 79 '{"user": {"login": "zmij", "type": "User"}}'
for reason in plan needs_input external_steps; do
  check "an issue zmij filed: $reason assigns zmij" \
    eq "$(aa assign 79 "$reason" --dry-run --base "$repo_owners_base" 2>/dev/null)" "zmij"
done
git checkout -q mintswarm/7-assign

# --- reclassify.py -----------------------------------------------------------

C="$here/reclassify.py"
check "reclassify.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$C" "$sandbox/reclassify.pyc"
rc() { MSW_RUST_BIN="$frontmatter_runner" python3 -I "$C" "$@"; }
check "reclassify.py runs no subcommand: split exits 2" \
  exits_2 rc split 21 --analysis "$sandbox/split.md" --analysis-artefact 1 --base "$real_base"
check "reclassify.py runs no subcommand: check-parent exits 2" exits_2 rc check-parent 31 --base "$real_base"

# --- the fact seam ------------------------------------------------------------

# Every fact call of land.py and the watcher goes to this fake runner, which logs it to $fact_log. In
# MSW_IMPL=rust, a call made with MSW_FAKE_FACT_REAL set and needing no tracker read goes on to it.
fact_log="$sandbox/fact-calls.jsonl"
fact_journal="$sandbox/fact-journal"
mkdir -p "$fact_journal"
cat > "$sandbox/fake-runner" <<'FAKE'
#!/usr/bin/env bash
log="${MSW_FAKE_FACT_LOG:?}"
n=1
if [ -f "$log" ]; then n=$(( $(wc -l < "$log") + 1 )); fi
python3 -I -c 'import json, os, sys; print(json.dumps({"argv": sys.argv[1:], "token": bool(os.environ.get("MSW_TOKEN"))}))' "$@" >> "$log"
if [ "${MSW_FAKE_FACT_FAIL:-0}" = "$n" ]; then echo "fake runner: call $n fails" >&2; exit 2; fi
if [ -n "${MSW_FAKE_FACT_REAL:-}" ]; then
  case "$3" in
    request|decision) exec "$MSW_FAKE_FACT_REAL" "$@" ;;
    append) case " $* " in *" --repo "*) ;; *) exec "$MSW_FAKE_FACT_REAL" "$@" ;; esac ;;
  esac
fi
echo "fake-$n"
FAKE
chmod +x "$sandbox/fake-runner"
export MSW_RUST_BIN="$sandbox/fake-runner" MSW_FAKE_FACT_LOG="$fact_log" MINTSWARM_JOURNAL="$fact_journal"
fact_calls() { if [ -f "$fact_log" ]; then wc -l < "$fact_log" | tr -d ' '; else echo 0; fi; }
fact_since() { if [ -f "$fact_log" ]; then tail -n "+$(( $1 + 1 ))" "$fact_log"; fi; }  # fact_since N: the calls after the Nth
# journal_keys: each journal line as [eventName or span name, attribute keys...], one JSON array a line
journal_keys() {
  cat "$fact_journal"/*.jsonl 2>/dev/null | jq -c '(.resourceLogs[]?.scopeLogs[].logRecords[] | [.eventName] + [.attributes[].key]),
    (.resourceSpans[]?.scopeSpans[].spans[] | [.name] + [.attributes[].key])'
}
# real_fact ARGS...: the real binary's `tool fact` with ARGS on the sandbox journal (MSW_IMPL=rust only)
real_fact() { "$real_runner" tool fact "$@" >/dev/null; }
# seed_started ISSUE RUN STAGE TIME_NS and seed_confidence ISSUE JUDGE TIME_NS: real lines for issue ISSUE
fact_item() { jq -nc --argjson n "$1" '{"mintswarm.item.tracker": "github.com", "mintswarm.item.repository": "mintswarm/mintswarm",
  "mintswarm.item.number": $n, "mintswarm.item.kind": "plan", "mintswarm.item.components": ["agents"]}'; }
seed_started() {
  real_fact append --json "$(jq -nc --argjson item "$(fact_item "$1")" --arg run "$2" --arg stage "$3" --argjson t "$4" \
    '{kind: "stage_run_started", item: $item, time: $t, concerns: {span: "stage_run", local: [$run]},
      attributes: {"mintswarm.provenance": "live", "mintswarm.provenance.source": "session", "mintswarm.stage": $stage,
        "mintswarm.harness": "claude", "mintswarm.round": 1, "mintswarm.run.id": $run, "mintswarm.trigger": "pipeline"}}')"
}
seed_confidence() {
  real_fact append --json "$(jq -nc --argjson item "$(fact_item "$1")" --arg judge "$2" --argjson t "$3" \
    '{kind: "confidence_scored", item: $item, time: $t, concerns: {span: "stage_run", local: ["agent-judge"]},
      attributes: {"mintswarm.provenance": "live", "mintswarm.provenance.source": "session", "mintswarm.judge": $judge,
        "mintswarm.confidence.value": 0.82, "mintswarm.confidence.band": "likely-safe", "mintswarm.confidence.threshold": 0.75}}')"
}

# --- land.py -----------------------------------------------------------------

L="$here/land.py"
check "land.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$L" "$sandbox/land.pyc"
sha_of() { printf '%040x' "$1"; }
OTHER_SHA="$(sha_of 4095)"
for f in pulls commits threads issues merges reviews review-comments; do
  [ -f "$MSW_STUB_STATE/$f.json" ] || printf '{}\n' > "$MSW_STUB_STATE/$f.json"
done
stub_update() {  # stub_update FILE JQ ARGS...: rewrite FILE.json in the gh stub's state with JQ
  local f="$MSW_STUB_STATE/$1.json" filter="$2"; shift 2
  jq "$@" "$filter" "$f" > "$f.new" && mv "$f.new" "$f"
}
fixture() {  # fixture N [PULL_JQ [COMMIT_JQ [THREADS_JSON [COMMENTS_JQ]]]]: PR N, ready to land at $(sha_of N)
  local n="$1" sha
  sha="$(sha_of "$1")"
  stub_update pulls ".[\$n] = ([{number: (\$n | tonumber), title: \"feat(agents): land \(\$n)\", state: \"open\",
      draft: false, base: {ref: \"master\"}, labels: [{name: \"mintswarm\"}],
      head: {ref: \"mintswarm/\(\$n)-land\", sha: \$sha, repo: {full_name: \"mintswarm/mintswarm\"}},
      mergeable: true, mergeable_state: \"blocked\", merged: false}] | ${2:-.})" --arg n "$n" --arg sha "$sha"
  stub_update commits ".[\$sha] = ({check_runs: ([\"gates-matrix\", \"gates (ubuntu)\", \"gates (macos)\"]
        | map({name: ., status: \"completed\", conclusion: \"success\", app: {slug: \"github-actions\"}, check_suite: {id: 7}})),
      check_suites: [
        {id: 7, app: {slug: \"github-actions\"}, status: \"completed\", conclusion: \"success\", latest_check_runs_count: 3},
        {id: 8, app: {slug: \"some-app\"}, status: \"queued\", conclusion: null, latest_check_runs_count: 0},
        {id: 9, app: {slug: \"github-actions\"}, status: \"completed\", conclusion: \"skipped\", latest_check_runs_count: 0}],
      statuses: [{context: \"ci/legacy\", state: \"success\"}]} | ${3:-.})" --arg sha "$sha"
  stub_update threads '.[$n] = $t' --arg n "$n" --argjson t "${4:-[true, true, true]}"
  stub_update issues ".[\$n] = {assignees: [], events: [], unassignable: [], type: null,
      comments: ([{id: 500, created_at: \"2026-11-23T12:00:00Z\", user: {login: \"mintswarm-dev-keeper[bot]\"}, html_url: \"https://github.com/x\",
        body: \"<!-- mintswarm: steer -->\n<!-- mintswarm: steer approval -->\nApproved head: \(\$sha)\nTime: 2026-11-23T12:00:00Z\n\nThe maintainer approved this PR in the session:\n\n> I approve PR #\(\$n)\n\"}] | ${5:-.})}" \
    --arg n "$n" --arg sha "$sha"
}
# land.py reads merge.apps from the repository it runs in: every run is inside this sandbox repository,
# with --base one of its commits, so no case reads the real checkout's config.
land_repo="$sandbox/land-repo"
git init -q -b master "$land_repo"
git -C "$land_repo" config user.name Maintainer
git -C "$land_repo" config user.email maintainer@example.com
land_config() {  # land_config YAML: commit YAML as the land repository's .mintswarm/config.yaml; prints the commit
  mkdir -p "$land_repo/.mintswarm"
  printf '%s\n' "$1" > "$land_repo/.mintswarm/config.yaml"
  git -C "$land_repo" add .mintswarm/config.yaml
  git -C "$land_repo" commit -q -m config
  git -C "$land_repo" rev-parse HEAD
}
land_apps() { land_config "tracker: {actions: {merge: {people: none, apps: $1}}}"; }  # land_apps APPS: a config with merge.apps APPS
land_base="$(land_apps '[mintswarm-dev-keeper]')"
land_at="$land_base"
land() {  # land N ARGS...: land.py N ARGS --base $land_at, with --issue N unless ARGS name --issue or --glossary
  local arg issue=(--issue "$1")
  for arg in "$@"; do case "$arg" in --issue|--glossary) issue=() ;; esac; done
  ( cd "$land_repo" && env MSW_LAND_RETRY_DELAY=0 "$L" "$@" ${issue[@]+"${issue[@]}"} --base "$land_at" )
}
at_base() { local base="$1"; shift; ( land_at="$base"; "$@" ); }  # at_base REV COMMAND...: COMMAND with land.py's --base REV
merge_calls() { jq --arg n "$1" '[.calls // [] | .[] | select(.pr == $n)] | length' "$MSW_STUB_STATE/merges.json"; }
mints() { jq -r 'select(.cmd == "curl") | .argv | select(index("https://api.github.com/app/installations/4242/access_tokens")) | "x"' "$argv_log" | wc -l | tr -d ' '; }
refused_land() {  # refused_land TEXT N [ARGS...]: land.py N --sha $(sha_of N) exits 1 saying TEXT, with no merge call for N
  local text="$1" n="$2" rc=0; shift 2
  land "$n" --sha "$(sha_of "$n")" "$@" >"$sandbox/land.out" 2>&1 || rc=$?
  cat "$sandbox/land.out"
  eq "$rc" 1 || return 1
  grep -qF -- "$text" "$sandbox/land.out" || { echo "no line: $text"; return 1; }
  eq "$(merge_calls "$n")" 0
}

# A PR that passes every check is merged as the keeper, at the approved head.
fixture 90
land_argv_start="$(wc -l < "$argv_log" | tr -d ' ')"
land_gh_start="$(gh_calls)"
land_mints_before="$(mints)"
land_merged() {
  MSW_TOKEN="$DUMMY" land 90 --sha "$(sha_of 90)" > "$sandbox/land90.out" 2>&1 || { cat "$sandbox/land90.out"; return 1; }
  cat "$sandbox/land90.out"
  grep -qxF "merged #90 at $(sha_of 90)" "$sandbox/land90.out" || return 1
  grep -qxF "merge_commit_sha: $(printf 'f%.0s' $(seq 40))" "$sandbox/land90.out" || return 1
  grep -qxF "merged_by: mintswarm-dev-keeper[bot]" "$sandbox/land90.out"
}
check "land.py merges a PR that passes every check and prints the merge commit and merged_by" land_merged
check "with one PUT to pulls/90/merge" eq "$(merge_calls 90)" 1
check "whose body is squash at the approved sha, titled with the PR title and number" \
  eq "$(jq -cS '.calls[-1] | [.method, .body]' "$MSW_STUB_STATE/merges.json")" \
     "$(jq -cnS --arg sha "$(sha_of 90)" '["PUT", {merge_method: "squash", sha: $sha, commit_title: "feat(agents): land 90 (#90)"}]')"
check "it read pulls/90 three times (settled, again right before the PUT, after it)" \
  eq "$(jq -r '.["90"]' "$MSW_STUB_STATE/pulls-reads.json")" 3
check "it asked for the commit's check suites" \
  sh -c 'jq -e "select(.cmd == \"gh\") | .argv | select(index(\"--paginate\") and index(\"--slurp\")) | .[-1] | select(test(\"commits/$2/check-suites\"))" "$1" >/dev/null' \
  sh "$argv_log" "$(sha_of 90)"

check "exactly one access token was minted" eq "$(( $(mints) - land_mints_before ))" 1
land_argv() { tail -n "+$((land_argv_start + 1))" "$argv_log"; }
check "it asked for contents and pull_requests write, checks, statuses, metadata and issues read" \
  eq "$(land_argv | jq -r 'select(.cmd == "curl") | .argv | index("-d") as $i | if $i then .[$i + 1] else empty end' | jq -cS .permissions)" \
     '{"checks":"read","contents":"write","issues":"read","metadata":"read","pull_requests":"write","statuses":"read"}'
check "it read the keeper's key, and only from the recorded keychain store, with no other security call" \
  eq "$(land_argv | jq -c 'select(.cmd == "security") | .argv' | sort -u)" \
     "[\"find-generic-password\",\"-s\",\"mintswarm-dev-keeper-private-key\",\"-a\",\"$CLIENT_ID\",\"-w\"]"
land_gh_env() { tail -n "+$((land_gh_start + 1))" "$MSW_STUB_STATE/gh-env.log"; }
check "every gh call ran with the minted keeper token, not the caller's MSW_TOKEN" \
  eq "$(land_gh_env | jq -r '[.GH_TOKEN == $t, .MSW_TOKEN == null] | @text' --arg t "$MINTED" | sort -u)" "[true,true]"
check "the token is in no argv" absent "$MINTED" "$argv_log"
check "and not in land.py's output" absent "$MINTED" "$sandbox/land90.out"
check "the check runs and review threads were read over more than one page" \
  sh -c 'jq -e "select(.cmd == \"gh\") | .argv | select(index(\"--paginate\") and index(\"--slurp\")) | .[-1] | select(test(\"check-runs[?]filter=latest\"))" "$1" >/dev/null \
         && jq -e "select(.cmd == \"gh\") | .argv | select(index(\"after=2\"))" "$1" >/dev/null' sh "$argv_log"

# land.py's facts: pr_merged, and the item root of a Closes #N PR, through the seam with the keeper's token.
land_fact_merged() {  # land_fact_merged N BODY [RC [FAIL]]: land.py N exits RC (0) for a PR with BODY, the fake failing call FAIL
  local before rc=0
  fixture "$1"
  stub_update pulls '.[$n][0].body = $b' --arg n "$1" --arg b "$2"
  before="$(fact_calls)"
  ( export MSW_FAKE_FACT_FAIL="${4:-0}"; MSW_TOKEN="$DUMMY" land "$1" --sha "$(sha_of "$1")" ) > "$sandbox/land-fact.out" 2>&1 || rc=$?
  cat "$sandbox/land-fact.out"
  fact_since "$before" > "$sandbox/land-facts.jsonl"
  eq "$rc" "${3:-0}"
}
land_fact_argv() { jq -c ".argv[${2:-0}:]" "$sandbox/land-facts.jsonl" | sed -n "${1}p"; }  # land_fact_argv LINE [FROM]
check "land.py records pr_merged and the root of a Closes #391 PR" land_fact_merged 391 "$(printf 'Implements it.\n\nCloses #391')"
check "with two calls through the seam, each with the keeper's token" \
  eq "$(jq -c '[.argv[4], .token]' "$sandbox/land-facts.jsonl" | tr '\n' ' ')" '["append",true] ["root",true] '
land_commit="$(git -C "$land_repo" rev-parse "$land_base")"
check "the append names the issue and the commit of --base" \
  eq "$(jq -c '.argv[0:11]' "$sandbox/land-facts.jsonl" | head -n 1)" \
     "$(jq -nc --arg c "$land_commit" '["tool","fact","--worktree",".","append","--repo","mintswarm/mintswarm","--issue","391","--base",$c]')"
check "and holds a pr_merged by the factory at merged_at" \
  eq "$(jq -c '.argv[12] | fromjson' "$sandbox/land-facts.jsonl" | head -n 1 | jq -cS .)" \
     "$(jq -ncS '{kind: "pr_merged", time: 1795437000000000000, attributes: {"mintswarm.provenance": "live",
        "mintswarm.provenance.source": "tool", "mintswarm.pr.number": 391, "mintswarm.pr.authored_by": "factory"}}')"
check "the root is merged, landed by the PR, ending at merged_at, for an implementation issue" \
  eq "$(jq -c '.argv[11:]' "$sandbox/land-facts.jsonl" | sed -n 2p)" \
     '["--outcome","merged","--landed-by","391","--end","2026-11-23T12:30:00Z","--require-kind","implementation"]'
check "a Refs #392 PR records pr_merged and no root" land_fact_merged 392 "$(printf 'Part of it.\n\nRefs #392')"
check "one call only" eq "$(jq -c '.argv[4]' "$sandbox/land-facts.jsonl" | tr '\n' ' ')" '"append" '
fixture 393
land_dry_before="$(fact_calls)"
check "--dry-run records nothing" land 393 --sha "$(sha_of 393)" --dry-run
check "no fact call in --dry-run" eq "$(fact_calls)" "$land_dry_before"
check "a failing first call: land.py still makes the second and exits 3" \
  land_fact_merged 394 "$(printf 'x\n\nCloses #394')" 3 "$(( $(fact_calls) + 1 ))"
check "both calls were made" eq "$(jq -c '.argv[4]' "$sandbox/land-facts.jsonl" | tr '\n' ' ')" '"append" "root" '
check "the first failure is reported" grep -qF "land.py: fact not recorded: append" "$sandbox/land-fact.out"
check "and the merge went through" eq "$(merge_calls 394)" 1
fixture 395
land_mismatch_before="$(fact_calls)"
check "a head that names another issue is refused before any other check, with no merge call" \
  refused_land "is not mintswarm/396-...: the PR is not for #396" 395 --issue 396
check "and no fact call" eq "$(fact_calls)" "$land_mismatch_before"
check "without --issue, outside --glossary, land.py exits 2" \
  exits_2 sh -c 'cd "$1" && MSW_LAND_RETRY_DELAY=0 "$2" 395 --sha "$3" --base "$4"' sh "$land_repo" "$L" "$(sha_of 395)" "$land_base"
land_glossary_before="$(fact_calls)"

# --- land.py --glossary ------------------------------------------------------
[ -f "$MSW_STUB_STATE/pull-files.json" ] || printf '{}\n' > "$MSW_STUB_STATE/pull-files.json"
# The source's author_association says CONTRIBUTOR, as GitHub shows a member whose organisation
# membership is private: land.py trusts the author's permission on the repository, not that field.
printf '%s\n' '{"777": {"id": 777, "user": {"login": "zmij", "type": "User"}, "author_association": "CONTRIBUTOR",
  "created_at": "2026-11-23T11:00:00Z", "body": "add the term"},
 "778": {"id": 778, "user": {"login": "mintswarm-dev-bee[bot]", "type": "Bot"}, "author_association": "NONE",
  "created_at": "2026-11-23T11:00:00Z", "body": "relayed"},
 "779": {"id": 779, "user": {"login": "writer", "type": "User"}, "author_association": "MEMBER",
  "created_at": "2026-11-23T11:00:00Z", "body": "add the term"},
 "780": {"id": 780, "user": {"login": "Keeper-Of-Terms", "type": "User"}, "author_association": "CONTRIBUTOR",
  "created_at": "2026-11-23T11:00:00Z", "body": "add the term"},
 "781": {"id": 781, "user": {"login": "gone", "type": "User"}, "author_association": "OWNER",
  "created_at": "2026-11-23T11:00:00Z", "body": "add the term"}}' > "$MSW_STUB_STATE/issue-comments.json"
printf '%s\n' '{"zmij": "admin", "keeper-of-terms": "maintain", "gone": "404"}' > "$MSW_STUB_STATE/permissions.json"
# Approval records as the session posts them with mintswarm-server comment (README.md, step 14), and their near misses.
gl_hex="$(printf '%064d' 0 | tr 0 b)"
gl_record() {  # gl_record KIND MARKER_KIND DIGEST_KIND: an approval record's body
  printf '<!-- mintswarm: %s approved -->\n<!-- mintswarm: steer -->\n**%s approved** by `zmij` at `2026-11-23T10:59:00Z`.\n\n- Package: https://github.com/mintswarm/mintswarm/issues/7#issuecomment-700\n%s\n\nApproved in the session.\n' \
    "$2" "$1" "${3:+- $3 sha256: $gl_hex}"
}
gl_comment() {  # gl_comment ID LOGIN BODY [CREATED]: one source comment, as JSON
  jq -nc --argjson id "$1" --arg login "$2" --arg body "$3" --arg t "${4:-2026-11-23T11:00:00Z}" \
    '{($id | tostring): {id: $id, user: {login: $login, type: (if ($login | endswith("[bot]")) then "Bot" else "User" end)},
      author_association: "NONE", created_at: $t, body: $body}}'
}
K_BOT="mintswarm-dev-keeper[bot]"
# The record tool approval-record prints and the plane posts, byte for byte: its binding list and fenced note.
approval_record="$here/../../../crates/rules/tests/fixtures/approval-record/record.md"
for c in \
  "$(gl_comment 790 "$K_BOT" "$(cat "$approval_record")")" \
  "$(gl_comment 782 "$K_BOT" "$(gl_record Plan plan Plan)")" \
  "$(gl_comment 783 "$K_BOT" "$(gl_record Design design Design)")" \
  "$(gl_comment 784 'mintswarm-dev-bee[bot]' "$(gl_record Plan plan Plan)")" \
  "$(gl_comment 785 "$K_BOT" "$(gl_record Decomposition decomposition Decomposition)")" \
  "$(gl_comment 786 "$K_BOT" "$(gl_record Plan plan '')")" \
  "$(gl_comment 787 "$K_BOT" "$(gl_record Plan plan Design)")" \
  "$(gl_comment 788 "$K_BOT" "$(printf '<!-- mintswarm: steer -->\nThe maintainer approved the plan.\n- Plan sha256: %s\n' "$gl_hex")")" \
  "$(gl_comment 789 "$K_BOT" "$(gl_record Plan plan Plan)" 2026-11-23T12:30:00Z)"; do
  jq --argjson c "$c" '. + $c' "$MSW_STUB_STATE/issue-comments.json" > "$sandbox/ic.json" && mv "$sandbox/ic.json" "$MSW_STUB_STATE/issue-comments.json"
done
gl_source() { printf 'map(.body |= sub("issuecomment-777"; "issuecomment-%s"))' "$1"; }  # gl_source ID: the PR cites comment ID
# A glossary PR's commit carries the gates workflow's gates-matrix and its one entry, no gates: glossary PR,
# with no gate, and the glossary workflow's run in its own suite.
GLOSSARY_RUNS='.check_runs = ([["gates-matrix", 7], ["no gates: glossary PR", 7], ["glossary", 11]]
    | map({name: .[0], status: "completed", conclusion: "success", app: {slug: "github-actions"}, check_suite: {id: .[1]}}))
  | .check_suites[0].latest_check_runs_count = 2
  | .check_suites += [{id: 11, app: {slug: "github-actions"}, status: "completed", conclusion: "success", latest_check_runs_count: 1}]'
GLOSSARY_RUN='.check_runs[] | select(.name == "glossary")'
glossary_fixture() {  # glossary_fixture N [PULL_JQ [FILES_JSON [COMMENTS_JQ [COMMIT_JQ]]]]: glossary PR N, with no approval steer
  local n="$1"
  fixture "$n" "map(. + {user: {login: \"mintswarm-dev-bee[bot]\"}, created_at: \"2026-11-23T12:00:00Z\",
      labels: [{name: \"mintswarm\"}, {name: \"mintswarm:glossary\"}],
      body: \"<!-- mintswarm: glossary -->\nGlossary changes.\n\nSource: https://github.com/mintswarm/mintswarm/issues/7#issuecomment-777\n\"}
    | .head.ref = \"mintswarm-glossary/$n\") | ${2:-.}" "$GLOSSARY_RUNS | ${5:-.}" '[]' "${4:-[]}"
  local files='[{"filename": ".mintswarm/glossary.yaml", "status": "modified"}]'
  stub_update pull-files '.[$n] = $f' --arg n "$n" --argjson f "${3:-$files}"
}
glossary_merged() {  # glossary_merged N: land.py N --glossary merges it
  local n="$1"
  land "$n" --sha "$(sha_of "$n")" --glossary > "$sandbox/land$n.out" 2>&1 || { cat "$sandbox/land$n.out"; return 1; }
  grep -qxF "merged #$n at $(sha_of "$n")" "$sandbox/land$n.out"
}
glossary_fixture 170
check "land.py --glossary merges a glossary PR with no approval steer" glossary_merged 170
check "with one PUT to pulls/170/merge" eq "$(merge_calls 170)" 1
glossary_fixture 171
check "without --glossary the same PR needs an approval steer" \
  refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 171
glossary_fixture 172 '.' '[{"filename": ".mintswarm/glossary.yaml"}, {"filename": "AGENTS.md"}]'
check "--glossary refuses a PR that changes a file outside the glossary" \
  refused_land "the PR changes 'AGENTS.md', which is not a glossary file" 172 --glossary
glossary_fixture 173 '.' '[{"filename": ".mintswarm/glossary.yaml", "previous_filename": "docs/terms.md"}]'
check "--glossary refuses a rename from outside the glossary" \
  refused_land "the PR changes 'docs/terms.md', which is not a glossary file" 173 --glossary
glossary_fixture 174 'map(.body |= sub("issuecomment-777"; "issuecomment-778"))'
check "--glossary refuses a source that a bot wrote" \
  refused_land "the source comment 778 was written by a bot that is not the keeper" 174 --glossary
glossary_fixture 175 '.' '' '[{id: 600, created_at: "2026-11-23T13:00:00Z", user: {login: "zmij", type: "User"}, body: "wait"}]'
check "--glossary refuses a PR a person commented on" \
  refused_land "a steer by zmij is on the PR" 175 --glossary
glossary_fixture 177 'map(.labels = [{name: "mintswarm"}])'
check "--glossary lands a PR without the mintswarm:glossary label: the label is decoration" glossary_merged 177
check "with one PUT to pulls/177/merge" eq "$(merge_calls 177)" 1
glossary_fixture 178 'map(.head.ref = "mintswarm/glossary-178")'
check "--glossary refuses a mintswarm/* head" \
  refused_land "the head branch 'mintswarm/glossary-178' is not a mintswarm-glossary/* branch" 178 --glossary
glossary_fixture 179
check "without --glossary a mintswarm-glossary/* head is refused" \
  refused_land "the head branch 'mintswarm-glossary/179' is not a mintswarm/* branch" 179
glossary_fixture 180 '.' '' '[]' '.check_runs |= map(select(.name != "glossary")) | .check_suites |= map(select(.id != 11))'
check "--glossary refuses a PR with no glossary run" \
  refused_land "no completed, successful glossary check run by github-actions" 180 --glossary
glossary_fixture 181 '.' '' '[]' "($GLOSSARY_RUN).conclusion = \"failure\" | (.check_suites[] | select(.id == 11)).conclusion = \"failure\""
check "--glossary refuses a glossary run that failed" \
  refused_land "the check run glossary concluded failure, not success" 181 --glossary
check "and says no glossary run succeeded" present "no completed, successful glossary check run" "$sandbox/land.out"
glossary_fixture 182 '.' '' '[]' "($GLOSSARY_RUN).app.slug = \"impostor\""
check "--glossary refuses a glossary run by another App" \
  refused_land "no completed, successful glossary check run by github-actions" 182 --glossary
glossary_fixture 183 '.' '' '[]' '.check_runs |= map(select(.check_suite.id != 7)) | .check_suites |= map(select(.id != 7))'
check "--glossary refuses a PR with no gates-matrix run" \
  refused_land "no gates-matrix check run by github-actions" 183 --glossary
fixture 184 . '.check_runs += [{name: "glossary", status: "completed", conclusion: "success", app: {slug: "github-actions"}, check_suite: {id: 12}}]
  | .check_suites += [{id: 12, app: {slug: "github-actions"}, status: "completed", conclusion: "success", latest_check_runs_count: 1}]'
check "without --glossary a PR carrying the glossary workflow's bailed-out run lands (--dry-run)" land 184 --sha "$(sha_of 184)" --dry-run
glossary_fixture 185 'map(.body |= sub("issuecomment-777"; "issuecomment-779"))'
check "--glossary refuses a source by a person with write permission, though a member" \
  refused_land "the source comment 779 is by 'writer', whose permission on the repository is 'write', not admin or maintain" 185 --glossary
glossary_fixture 186 'map(.body |= sub("issuecomment-777"; "issuecomment-780"))'
check "--glossary lands on a source by a person with maintain permission" glossary_merged 186
check "having read the permission of the comment's login, as it is" \
  gh_argv_seen '["api","repos/{owner}/{repo}/collaborators/Keeper-Of-Terms/permission"]'
glossary_fixture 187 'map(.body |= sub("issuecomment-777"; "issuecomment-781"))'
check "--glossary refuses a source whose author's permission answers 404" \
  refused_land "the permission of 'gone', who wrote the source comment 781, cannot be read" 187 --glossary
glossary_fixture 188 "$(gl_source 782)"
gl_perm_reads() { jq -c 'select(.cmd == "gh") | .argv | select(any(.[]; test("collaborators/mintswarm-dev-keeper")))' "$argv_log" | wc -l | tr -d ' '; }
check "--glossary lands on the keeper's plan approval record with its digest line" glossary_merged 188
check "with no permission read for the keeper" eq "$(gl_perm_reads)" 0
glossary_fixture 189 "$(gl_source 783)"
check "--glossary lands on the keeper's design approval record with its digest line" glossary_merged 189
glossary_fixture 190 "$(gl_source 784)"
check "--glossary refuses the same record posted by the bee" \
  refused_land "the source comment 784 was written by a bot that is not the keeper" 190 --glossary
glossary_fixture 191 "$(gl_source 785)"
check "--glossary refuses the keeper's decomposition approval record" \
  refused_land "the source comment 785 by mintswarm-dev-keeper[bot] is not a plan or design approval record" 191 --glossary
glossary_fixture 192 "$(gl_source 786)"
check "--glossary refuses a keeper plan record without the digest line" \
  refused_land "the source comment 786 by mintswarm-dev-keeper[bot] is not a plan or design approval record" 192 --glossary
glossary_fixture 193 "$(gl_source 787)"
check "--glossary refuses a keeper plan record whose digest line is a design's" \
  refused_land "the source comment 787 by mintswarm-dev-keeper[bot] is not a plan or design approval record" 193 --glossary
glossary_fixture 194 "$(gl_source 788)"
check "--glossary refuses a keeper comment that is not a record" \
  refused_land "the source comment 788 by mintswarm-dev-keeper[bot] is not a plan or design approval record" 194 --glossary
glossary_fixture 195 "$(gl_source 789)"
check "--glossary refuses a keeper record created after the PR" \
  refused_land "the source comment 789 was not written before the PR" 195 --glossary
glossary_fixture 196 "$(gl_source 790)"
check "--glossary lands on the keeper's record as tool approval-record prints it" glossary_merged 196
check "and none of the keeper sources had a permission read" eq "$(gl_perm_reads)" 0
rm -f "$MSW_STUB_STATE/permissions.json"

fixture 91
land_dry() {
  land 91 --sha "$(sha_of 91)" --dry-run > "$sandbox/land91.out" 2>&1 || { cat "$sandbox/land91.out"; return 1; }
  grep -qF "passes every check; nothing merged (--dry-run)" "$sandbox/land91.out"
}
check "--dry-run passes every check" land_dry
check "and sends no PUT" eq "$(merge_calls 91)" 0
fixture 113 '[(.[0] | .mergeable = null), (.[0] | .mergeable = null), .[0]]'
check "a mergeable that GitHub works out on the third read passes (--dry-run)" land 113 --sha "$(sha_of 113)" --dry-run

# Each refusal merges nothing.
fixture 92 ".[0].head.sha = \"$OTHER_SHA\""
check "refused: the head moved since the approval" refused_land "it moved since the approval" 92
fixture 93 . '.check_runs[1].conclusion = "failure"'
check "refused: a failing check run" refused_land "the check run gates (ubuntu) concluded failure, not success" 93
fixture 94 . '.check_runs[2] |= (.status = "in_progress" | .conclusion = null)'
check "refused: a pending check run" refused_land "the check run gates (macos) is in_progress, not completed" 94
fixture 95 . '.statuses[0].state = "failure"'
check "refused: a failing status" refused_land "the status ci/legacy is failure, not success" 95
fixture 96 . '.statuses[0].state = "pending"'
check "refused: a pending status" refused_land "the status ci/legacy is pending, not success" 96
fixture 114 . '.status_total = 101'
check "refused: more statuses than one page holds" refused_land "more than one page of 100" 114
fixture 97 . '.check_runs |= map(select(.name != "gates-matrix"))'
check "refused: no gates-matrix check run" refused_land "no gates-matrix check run by github-actions" 97
fixture 117 . '.check_runs |= map(select(.name == "gates-matrix")) | .check_suites[0] |= (.status = "in_progress" | .conclusion = null | .latest_check_runs_count = 1)'
check "refused: only gates-matrix has run, the gate runs not created yet" \
  refused_land "the check suite 7 of github-actions is in_progress, not completed" 117
check "which also says the gates have not run" present "has no gate check run yet: the gates have not run" "$sandbox/land.out"
fixture 118 . '.check_runs |= map(select(.name == "gates-matrix")) | .check_suites[0].latest_check_runs_count = 1'
check "refused: gates-matrix alone, even in a completed suite" refused_land "has no gate check run yet: the gates have not run" 118
fixture 119 . '.check_suites[0] |= (.status = "completed" | .conclusion = "failure")'
check "refused: a check suite that concluded failure" refused_land "the check suite 7 of github-actions concluded failure, not success" 119
fixture 120 . '.check_suites |= map(select(.id != 7))'
check "refused: the gates-matrix run's check suite is missing" refused_land "the check suite 7 of gates-matrix is not among the check suites" 120
fixture 140 . '.check_runs |= map(del(.check_suite)) | .check_runs[1].app.slug = "impostor"'
check "refused: a gates-matrix run with no check suite" refused_land "the check suite None of gates-matrix is not among" 140
check "with no gate lookup among runs that have no suite either" absent "in check suite None" "$sandbox/land.out"
fixture 121 . '.check_suites += [{id: 10, app: {slug: "other-ci"}, status: "in_progress", conclusion: null, latest_check_runs_count: 1}]'
check "refused: another App's check suite still running" refused_land "the check suite 10 of other-ci is in_progress, not completed" 121
fixture 122 . '.check_runs[0].app.slug = "impostor"'
check "refused: a gates-matrix run created by another App" refused_land "no gates-matrix check run by github-actions" 122
fixture 123 . '.check_runs[1].app.slug = "impostor"'
check "refused: a gate run in the gates suite created by another App" \
  refused_land "the check run gates (ubuntu) in check suite 7 is by 'impostor', not github-actions" 123
fixture 124 . '.check_runs[2].conclusion = "skipped"'
check "refused: a skipped gate run in the gates workflow's suite" refused_land "the check run gates (macos) concluded skipped, not success" 124
fixture 125 . '.check_runs[2].conclusion = "neutral"'
check "refused: a neutral check run" refused_land "the check run gates (macos) concluded neutral, not success" 125
fixture 410 . '.check_runs += [{name: "host", status: "completed", conclusion: "skipped", app: {slug: "github-actions"}, check_suite: {id: 11}}]
  | .check_suites += [{id: 11, app: {slug: "github-actions"}, status: "completed", conclusion: "success", latest_check_runs_count: 2}]'
check "a skipped run outside the gates workflow's suite passes, as GitHub counts it (--dry-run)" land 410 --sha "$(sha_of 410)" --dry-run
fixture 411 . '.check_suites += [{id: 11, app: {slug: "github-actions"}, status: "completed", conclusion: "skipped", latest_check_runs_count: 1}]'
check "a skipped check suite other than the gates workflow's passes (--dry-run)" land 411 --sha "$(sha_of 411)" --dry-run
fixture 412 . '.check_suites |= map(if .id == 7 then .conclusion = "skipped" else . end)'
check "refused: the gates workflow's suite concluded skipped" refused_land "the check suite 7 of github-actions concluded skipped, not success" 412
fixture 98 . . '[true, true, false]'
check "refused: an unresolved review thread, on the second page" refused_land "1 review thread(s) unresolved" 98
fixture 99 '.[0].mergeable_state = "dirty"'
check "refused: the PR conflicts" refused_land "the PR conflicts with master" 99
fixture 100 '.[0].mergeable = null'
check "refused: mergeable is still null after the retries" refused_land "has not worked out whether the PR is mergeable" 100
check "after reading pulls/100 six times" eq "$(jq -r '.["100"]' "$MSW_STUB_STATE/pulls-reads.json")" 6
fixture 101 '.[0].draft = true'
check "refused: a draft" refused_land "the PR is a draft" 101
fixture 102 '.[0].state = "closed"'
check "refused: a closed PR" refused_land "the PR is closed, not open" 102
fixture 103 '.[0].base.ref = "release"'
check "refused: a base other than master" refused_land "the PR targets 'release', not master" 103
fixture 104 '.[0].head.ref = "feat/104-land"'
check "refused: a head that is not a mintswarm/* branch" refused_land "is not a mintswarm/* branch" 104
fixture 105 '.[0].head.repo.full_name = "someone/mintswarm"'
check "refused: a head in a fork" refused_land "the head branch is in 'someone/mintswarm', not mintswarm/mintswarm" 105
fixture 106 '.[0].labels += [{name: "hold"}]'
check "refused: the hold label" refused_land "the PR carries the hold label" 106
fixture 107 . . '[true, true, true]' '[]'
check "refused: no approval steer" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 107
fixture 108 . . '[true, true, true]' ".[0].body |= sub(\"Approved head: [0-9a-f]+\"; \"Approved head: $OTHER_SHA\")"
check "refused: a steer naming another sha" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 108
fixture 109 . . '[true, true, true]' '.[0].user.login = "zmij"'
check "refused: a steer by another author" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 109
fixture 115 . . '[true, true, true]' '.[0].body |= sub("<!-- mintswarm: steer -->"; "<!-- mintswarm: steer --> approved")'
check "refused: a steer without the exact marker line" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 115
fixture 126 . . '[true, true, true]' '.[0].body |= sub("<!-- mintswarm: steer approval -->\n"; "")'
check "refused: a steer without the approval marker line" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 126
fixture 127 . . '[true, true, true]' '.[0].body |= "Round 2 summary, relaying the stage:\n\n" + . + "\nEnd of the stage output.\n"'
check "refused: the approval lines embedded in a longer bot comment" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 127
fixture 128 . . '[true, true, true]' '.[0].body |= sub("Approved head: "; "Time: 2026-11-23T12:00:00Z\nApproved head: ")'
check "refused: the approved-head line not third" refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 128
fixture 129 . . '[true, true, true]' '. + [{id: 501, created_at: "2026-11-23T12:05:00Z", user: {login: "mintswarm-dev-keeper[bot]"},
  body: "<!-- mintswarm: steer -->\nThe maintainer asked to wait for the rebase first.\n"}]'
check "refused: a later steer withdraws the approval" refused_land "a later steer by mintswarm-dev-keeper[bot] withdraws the approval" 129
fixture 130 . . '[true, true, true]' '[{id: 499, created_at: "2026-11-23T11:00:00Z", user: {login: "mintswarm-dev-keeper[bot]"},
  body: "<!-- mintswarm: steer -->\nThe maintainer asked for a rebase.\n"}] + . + [{id: 502, created_at: "2026-11-23T12:10:00Z",
  user: {login: "mintswarm-dev-keeper[bot]"}, body: "Round summary.\n\n<!-- mintswarm: steer -->\n"}]'
check "refused: a later bot comment with the steer marker on a later line withdraws the approval" \
  refused_land "a later steer by mintswarm-dev-keeper[bot] withdraws the approval" 130
fixture 136 . . '[true, true, true]' '. + [{id: 504, created_at: "2026-11-23T12:05:00Z", user: {login: "zmij", type: "User"},
  body: "wait"}]'
check "refused: a later comment by a person withdraws the approval" refused_land "a later steer by zmij withdraws the approval" 136
fixture 137 . . '[true, true, true]' '[{id: 499, created_at: "2026-11-23T11:00:00Z", user: {login: "mintswarm-dev-keeper[bot]"},
  body: "<!-- mintswarm: steer -->\nThe maintainer asked for a rebase.\n"}] + . + [
  {id: 505, created_at: "2026-11-23T12:10:00Z", user: {login: "mintswarm-dev-bee[bot]"}, body: "Round summary.\n"},
  {id: 506, created_at: "2026-11-23T12:11:00Z", user: {login: "github-actions[bot]"}, body: "<!-- mintswarm: steer -->\n"},
  {id: 507, created_at: "2026-11-23T12:12:00Z", user: {login: "some-app", type: "Bot"}, body: "<!-- mintswarm: steer -->\n"}]'
check "an approval after an earlier steer, followed by bot comments that are not steers, passes (--dry-run)" \
  land 137 --sha "$(sha_of 137)" --dry-run
fixture 138 . . '[true, true, true]' '. + [{id: 508, created_at: "2026-11-23T12:05:00Z", user: {login: "mintswarm-dev-keeper[bot]"},
  body: "Relayed decision:\n  <!-- mintswarm: steer -->  \nHold this one.\n"}]'
check "refused: a later steer whose marker line has surrounding whitespace withdraws the approval" \
  refused_land "a later steer by mintswarm-dev-keeper[bot] withdraws the approval" 138
fixture 131 . . '[true, true, true]' '[{id: 503, created_at: "2026-11-23T13:00:00Z", user: {login: "mintswarm-dev-keeper[bot]"},
  body: "<!-- mintswarm: steer -->\nThe maintainer asked to wait.\n"}] + .'
check "refused: the latest steer by created_at wins, whatever the comment order" \
  refused_land "a later steer by mintswarm-dev-keeper[bot] withdraws the approval" 131
fixture 155
check "an approval steer by the keeper lands (--dry-run)" land 155 --sha "$(sha_of 155)" --dry-run
fixture 156 . . '[true, true, true]' '.[0].user.login = "mintswarm-dev-bee[bot]"'
check "refused: an approval steer by the bee does not count" \
  refused_land "no approval steer by mintswarm-dev-keeper[bot] names the head" 156
fixture 157 . . '[true, true, true]' '. + [{id: 510, created_at: "2026-11-23T12:05:00Z", user: {login: "mintswarm-dev-bee[bot]"},
  body: "<!-- mintswarm: steer -->\nThe maintainer asked to wait.\n"}]'
check "a later bee comment with the steer marker is not a steer and does not withdraw the approval (--dry-run)" \
  land 157 --sha "$(sha_of 157)" --dry-run

fixture 141
stub_update reviews '.["141"] = [{id: 9001, user: {login: "zmij", type: "User"}, state: "CHANGES_REQUESTED",
  submitted_at: "2026-11-23T12:05:00Z", body: "Not like this."}]'
check "refused: a later review by a person requesting changes withdraws the approval" \
  refused_land "a later review by zmij (CHANGES_REQUESTED) withdraws the approval" 141
fixture 142
stub_update reviews '.["142"] = [{id: 9002, user: {login: "zmij", type: "User"}, state: "COMMENTED",
  submitted_at: "2026-11-23T12:05:00Z", body: "Hold on."}]'
check "refused: a later comment-only review by a person withdraws the approval" \
  refused_land "a later review by zmij (COMMENTED) withdraws the approval" 142
fixture 143
stub_update reviews '.["143"] = [
  {id: 9003, user: {login: "zmij", type: "User"}, state: "APPROVED", submitted_at: "2026-11-23T11:00:00Z", body: ""},
  {id: 9004, user: {login: "zmij", type: "User"}, state: "PENDING", body: "draft"},
  {id: 9005, user: {login: "mintswarm-dev-bee[bot]", type: "Bot"}, state: "COMMENTED", submitted_at: "2026-11-23T12:05:00Z",
    body: "Review round summary."},
  {id: 9006, user: {login: "copilot[bot]", type: "Bot"}, state: "COMMENTED", submitted_at: "2026-11-23T12:06:00Z",
    body: "<!-- mintswarm: steer -->"}]'
check "an earlier review, a pending review and later bot reviews that are not steers pass (--dry-run)" \
  land 143 --sha "$(sha_of 143)" --dry-run
fixture 144 . . '[true, true, true]' '[{id: 498, created_at: "2026-11-23T11:00:00Z", updated_at: "2026-11-23T12:05:00Z",
  user: {login: "zmij", type: "User"}, body: "wait"}] + .'
check "refused: an earlier comment edited after the approval withdraws it" \
  refused_land "a steer by zmij edited after the approval withdraws the approval" 144
fixture 145 . . '[true, true, true]' '[{id: 497, created_at: "2026-11-23T11:00:00Z", updated_at: "2026-11-23T11:30:00Z",
  user: {login: "zmij", type: "User"}, body: "looks good"}] + .'
check "an earlier comment edited before the approval passes (--dry-run)" land 145 --sha "$(sha_of 145)" --dry-run
fixture 147
stub_update review-comments '.["147"] = [{id: 9101, user: {login: "zmij", type: "User"}, created_at: "2026-11-23T11:00:00Z",
  updated_at: "2026-11-23T12:05:00Z", body: "Not this way."}]'
check "refused: an earlier inline review comment edited after the approval withdraws it" \
  refused_land "an inline review comment by zmij edited after the approval withdraws the approval" 147
check "having read pulls/147/comments over every page" \
  sh -c 'jq -e "select(.cmd == \"gh\") | .argv | select(index(\"--paginate\") and index(\"--slurp\")) | .[-1] | select(test(\"pulls/147/comments\"))" "$1" >/dev/null' \
  sh "$argv_log"
fixture 148
stub_update review-comments '.["148"] = [{id: 9102, user: {login: "zmij", type: "User"}, created_at: "2026-11-23T12:05:00Z",
  updated_at: "2026-11-23T12:05:00Z", body: "One more thing."}]'
check "refused: a later inline review comment withdraws the approval" \
  refused_land "a later inline review comment by zmij withdraws the approval" 148
fixture 149
stub_update review-comments '.["149"] = [
  {id: 9103, user: {login: "zmij", type: "User"}, created_at: "2026-11-23T11:00:00Z", updated_at: "2026-11-23T11:30:00Z", body: "nit"},
  {id: 9104, user: {login: "copilot[bot]", type: "Bot"}, created_at: "2026-11-23T12:05:00Z", updated_at: "2026-11-23T12:06:00Z",
    body: "<!-- mintswarm: steer -->"}]'
check "an inline comment edited before the approval and a later bot one that is not a steer pass (--dry-run)" \
  land 149 --sha "$(sha_of 149)" --dry-run

# Right before the merge, pulls/N and the threads are read again.
fixture 132 '[.[0], (.[0] | .labels += [{name: "hold"}])]'
check "refused: the hold label added during the checks" refused_land "the PR carries the hold label" 132
check "which says the labels changed" present "the PR's labels changed during the checks" "$sandbox/land.out"
fixture 133 . . '{"reads": [[true, true, true], [true, true, false]]}'
check "refused: a review thread opened during the checks" refused_land "1 review thread(s) unresolved" 133
fixture 134 '[.[0], (.[0] | .mergeable_state = "dirty")]'
check "refused: a conflict that appeared during the checks" refused_land "the PR conflicts with master" 134
fixture 135 '[.[0], (.[0] | .title = "feat(agents): something else")]'
check "refused: the title changed during the checks" refused_land "the PR's title changed during the checks" 135
fixture 139
stub_update issues '.["139"].comment_reads = [.["139"].comments, (.["139"].comments + [{id: 509, created_at: "2026-11-23T12:05:00Z",
  user: {login: "zmij", type: "User"}, body: "wait, not yet"}])]'
check "refused: a steer posted during the checks withdraws the approval" \
  refused_land "a later steer by zmij withdraws the approval" 139
check "after reading the comments twice" eq "$(jq -r '.["139"]' "$MSW_STUB_STATE/comments-reads.json")" 2
fixture 146
stub_update reviews '.["146"] = {reads: [[], [{id: 9007, user: {login: "zmij", type: "User"}, state: "CHANGES_REQUESTED",
  submitted_at: "2026-11-23T12:05:00Z", body: "Stop."}]]}'
check "refused: a review submitted during the checks withdraws the approval" \
  refused_land "a later review by zmij (CHANGES_REQUESTED) withdraws the approval" 146
check "after reading the reviews twice" eq "$(jq -r '.["146"]' "$MSW_STUB_STATE/reviews-reads.json")" 2
fixture 150
stub_update review-comments '.["150"] = {reads: [[], [{id: 9105, user: {login: "zmij", type: "User"},
  created_at: "2026-11-23T12:05:00Z", updated_at: "2026-11-23T12:05:00Z", body: "Stop."}]]}'
check "refused: an inline review comment posted during the checks withdraws the approval" \
  refused_land "a later inline review comment by zmij withdraws the approval" 150
check "after reading the inline review comments twice" \
  eq "$(jq -r '.["150"]' "$MSW_STUB_STATE/review-comments-reads.json")" 2
fixture 151 . '{reads: [., (.check_runs[1] |= (.status = "in_progress" | .conclusion = null))]}'
check "refused: a check run re-run during the checks" refused_land "the check run gates (ubuntu) is in_progress, not completed" 151
check "after reading the check runs twice" \
  eq "$(jq -r --arg k "$(sha_of 151)/check-runs" '.[$k]' "$MSW_STUB_STATE/commits-reads.json")" 2
fixture 152 . '{reads: [., (.check_suites[0] |= (.status = "in_progress" | .conclusion = null))]}'
check "refused: a check suite re-run during the checks" \
  refused_land "the check suite 7 of github-actions is in_progress, not completed" 152
fixture 153 . '{reads: [., (.statuses[0].state = "failure")]}'
check "refused: a status that failed during the checks" refused_land "the status ci/legacy is failure, not success" 153
check "after reading the statuses twice" \
  eq "$(jq -r --arg k "$(sha_of 153)/status" '.[$k]' "$MSW_STUB_STATE/commits-reads.json")" 2
fixture 116 '.[0].mergeable = false | .[0].mergeable_state = "unknown"'
check "refused: GitHub reports the PR not mergeable" refused_land "GitHub reports the PR not mergeable" 116

check "a refusal says the PR was not merged" present "#116 was not merged" "$sandbox/land.out"

# Only the keeper: a keeper config that is the bee's, or whose slug is not in merge.apps at --base, is
# refused before anything is minted.
with_cfg() { local cfg="$1"; shift; ( export MSW_KEEPER_CONFIG="$cfg"; "$@" ); }
with_bee() { local cfg="$1"; shift; ( export MSW_APP_CONFIG="$cfg"; "$@" ); }
fixture 110
mints_before="$(mints)"
check "refused: a keeper config that is the bee's config file" \
  with_cfg "$MSW_APP_CONFIG" refused_land "is the bee's config: land.py acts only as the keeper" 110
jq '.slug = "mintswarm-dev-bee"' "$keeper_cfg" > "$sandbox/keeper-bee-slug.json"
check "refused: a keeper config naming the bee's slug" \
  with_cfg "$sandbox/keeper-bee-slug.json" refused_land "names the App 'mintswarm-dev-bee', which is the bee's" 110
jq '.slug = "acme-keeper"' "$keeper_cfg" > "$sandbox/keeper-other-slug.json"
check "refused: a keeper slug that is not in merge.apps at --base" \
  with_cfg "$sandbox/keeper-other-slug.json" refused_land "names the App 'acme-keeper', which is not in tracker.actions.merge.apps" 110
jq '.slug = "acme keeper"' "$keeper_cfg" > "$sandbox/keeper-bad-slug.json"
check "refused: a keeper config with a malformed slug" \
  with_cfg "$sandbox/keeper-bad-slug.json" refused_land "has no usable slug" 110
jq 'del(.keychain_service)' "$keeper_cfg" > "$sandbox/keeper-no-service.json"
check "refused: a keeper config with no keychain_service" \
  with_cfg "$sandbox/keeper-no-service.json" refused_land "names no keychain_service" 110
check "refused: no keeper config" with_cfg "$sandbox/no-keeper.json" refused_land "no keeper config at" 110
check "refused: no bee config" with_bee "$sandbox/no-bee.json" refused_land "no bee config at $sandbox/no-bee.json" 110
check "refused: a bee config with a malformed slug" with_bee "$ident/slug-4.json" refused_land "has no usable slug" 110
no_apps_base="$(land_config 'tracker: {actions: {merge: {people: none}}}')"
check "refused: a config at --base with no merge.apps" \
  at_base "$no_apps_base" refused_land "tracker.actions.merge.apps in .mintswarm/config.yaml at $no_apps_base is not a list of slugs" 110
check "refused: a --base that does not exist" at_base nowhere refused_land "cannot read .mintswarm/config.yaml at 'nowhere'" 110
check "and none of them minted a token" eq "$(mints)" "$mints_before"
check "no --base is bad usage" exits_2 sh -c 'cd "$1" && "$2" 110 --sha "$3"' sh "$land_repo" "$L" "$(sha_of 110)"
check "a sha that is not 40 lowercase hex characters is bad usage" exits_2 land 110 --sha "$(sha_of 110 | tr a-f A-F)A"
check "a short sha is bad usage" exits_2 land 110 --sha abc1234
check "a PR number of 0 is bad usage" exits_2 land 0 --sha "$(sha_of 110)"
check "no --sha is bad usage" exits_2 land 110
check "and none of them minted a token either" eq "$(mints)" "$mints_before"
fixture 111
acme_keeper_base="$(land_apps '[mintswarm-dev-keeper, acme-keeper]')"
check "steers are read by the keeper config's login" \
  with_cfg "$sandbox/keeper-other-slug.json" at_base "$acme_keeper_base" \
  refused_land "no approval steer by acme-keeper[bot] names the head" 111

# The kill switch: without the bypass GitHub refuses the merge, and land.py exits 1.
fixture 112
stub_update merges '.merge_refused = true'
kill_switch() {
  local rc=0
  land 112 --sha "$(sha_of 112)" > "$sandbox/land.out" 2>&1 || rc=$?
  cat "$sandbox/land.out"
  eq "$rc" 1 && grep -qF "nothing was merged" "$sandbox/land.out"
}
check "refused merge call (the bypass removed): land.py exits 1, saying nothing was merged" kill_switch
check "after one merge call, and #112 is not merged" \
  eq "$(merge_calls 112) $(jq -r '.merged // [] | index("112")' "$MSW_STUB_STATE/merges.json")" "1 null"
stub_update merges 'del(.merge_refused)'
check "TMPDIR is empty after land.py" tmp_empty

check "land.py --glossary records no fact" eq "$(fact_calls)" "$land_glossary_before"

# --- msw-state.py ------------------------------------------------------------

MS="$here/msw-state.py"
check "msw-state.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$MS" "$sandbox/msw-state.pyc"
ms() { MSW_RUST_BIN="$frontmatter_runner" python3 -I "$MS" "$@"; }
field_posts() { jq -c 'select(.cmd == "gh") | .argv | select(index("POST")) | select(any(.[]; endswith("/issue-field-values")))' "$argv_log" | wc -l | tr -d ' '; }
label_writes() { jq -c 'select(.cmd == "gh") | .argv | select(index("POST") or index("PUT")) | select(any(.[]; endswith("/labels")))' "$argv_log" | wc -l | tr -d ' '; }
graphql_calls() { jq -c 'select(.cmd == "gh") | .argv | select(.[1] == "graphql")' "$argv_log" | wc -l | tr -d ' '; }
mutations() { grep -c setIssueStatus "$MSW_STUB_STATE/stdin-gh.log" || true; }
field_of() { jq -r --arg n "$1" '[.[$n].fields // [] | .[] | select(.issue_field_id == 50325307) | .value] | join(",")' "$MSW_STUB_STATE/issues.json"; }
status_of() { jq -r --arg n "$1" '.[$n].status // "unset"' "$MSW_STUB_STATE/issues.json"; }
labels_of() { jq -r --arg n "$1" '.[$n].labels // [] | join(",")' "$MSW_STUB_STATE/issues.json"; }
repo_label_count() { jq -r --arg l "$1" '[.[] | select(.name == $l)] | length' "$MSW_STUB_STATE/labels.json"; }
ms_rc() {  # ms_rc RC ARGS...: msw-state.py exits RC
  local want="$1" rc=0; shift
  ms "$@" >"$sandbox/ms.out" 2>&1 || rc=$?
  cat "$sandbox/ms.out"
  eq "$rc" "$want"
}
cache_ids() { if [ -f "$MSW_FIELD_CACHE" ]; then jq -c . "$MSW_FIELD_CACHE"; else echo none; fi; }
# The real config's values, as a flow list every tracker.state base below carries.
state_options="$(yq -o=json . "$here/../../config.yaml" | jq -c .tracker.state.options)"
state_cfg() {  # state_cfg SOURCE STATUS: a config with tracker.state only
  printf 'tracker: {state: {source: %s, field: msw-state, label: "msw-state:{option}", status: %s, options: %s}}' \
    "$1" "$2" "$state_options"
}
bad_source_base="$(commit_config "$(state_cfg other issue_status)")"
bad_status_base="$(commit_config "$(state_cfg field on)")"
leftover_id_base="$(commit_config "tracker: {state: {source: field, field: msw-state, field_id: \"50325307\", label: \"msw-state:{option}\", status: off, options: $state_options}}")"
bad_label_base="$(commit_config "tracker: {state: {source: labels, field: msw-state, label: \"msw-state\", status: off, options: $state_options}}")"
off_base="$(commit_config "$(state_cfg field off)")"
labels_only_base="$(commit_config "tracker: {state: {source: labels, label: \"msw-state:{option}\", status: off, options: $state_options}}")"
value_label_base="$(commit_config "tracker: {state: {source: labels, label: \"msw-state:{value}\", status: off, options: $state_options}}")"
labels_base="$(commit_config "$(state_cfg labels off)")"
labels_status_base="$(commit_config "$(state_cfg labels issue_status)")"
no_options_base="$(commit_config 'tracker: {state: {source: field, field: msw-state, label: "msw-state:{option}", status: issue_status}}')"

check "an unknown value exits 2" exits_2 ms set 41 bogus --base "$real_base"
check "a source other than field or labels exits 2" exits_2 ms set 41 queued --base "$bad_source_base"
check "a status other than issue_status or off exits 2" exits_2 ms set 41 queued --base "$bad_status_base"
check "a leftover field_id is ignored" eq "$(ms get 41 --base "$leftover_id_base" 2>&1)" "msw-state: none"
check "a label without {option} exits 2" exits_2 ms set 41 queued --base "$bad_label_base"
check "a {value} label exits 2" exits_2 ms set 41 queued --base "$value_label_base"
check "number 0 exits 2" exits_2 ms set 0 queued --base "$real_base"
check "a base without tracker.state.options exits 2" exits_2 ms set 41 queued --base "$no_options_base"

cat > "$sandbox/statecheck.py" <<'PY'
# statecheck.py FIXTURE SCRIPT CONFIG_JSON: msw-state.py settings accepts and rejects each shared
# tracker.state case as crates/config/tests/floor.rs requires of the Rust loader, at the same path.
import copy, importlib.util, json, sys

sys.dont_write_bytecode = True  # no __pycache__ next to the script
spec = importlib.util.spec_from_file_location("msw_state", sys.argv[2])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
real = json.load(open(sys.argv[3], encoding="utf-8"))
errors = []
for case in json.load(open(sys.argv[1], encoding="utf-8"))["cases"]:
    config = copy.deepcopy(real)
    config["tracker"]["state"] = case["state"]
    try:
        mod.settings("fixture", config=config)
        got = None
    except mod.UsageError as err:
        got = str(err)
    want = case.get("path")
    if want is None and got is not None:
        errors.append("%s: rejected: %s" % (case["name"], got))
    elif want is not None and (got is None or not got.startswith(want + " ")):
        errors.append("%s: want a rejection at %s, got %s" % (case["name"], want, got))
print("\n".join(errors))
sys.exit(1 if errors else 0)
PY
yq -o=json . "$here/../../config.yaml" > "$sandbox/real-config.json"
check "msw-state.py settings agrees with the Rust loader on every tracker-state.json case" \
  python3 -I "$sandbox/statecheck.py" "$here/../../../crates/config/tests/conformance/tracker-state.json" "$MS" \
  "$sandbox/real-config.json"

seed 41 '{"status": "Todo"}'
posts_before="$(field_posts)"
check "with no cached id and the organisation's fields refused, an unresolvable id exits 1" \
  ms_rc 1 set 41 implementing --base "$real_base"
check "naming fields resolve and writing nothing, not even the cache" \
  eq "$(grep -c 'msw-state.py fields resolve ISSUE' "$sandbox/ms.out") $(( $(field_posts) - posts_before )) $(field_of 41) $(cache_ids)" \
  "1 0  none"
seed 40 '{"fields": [{"issue_field_id": 50325307, "issue_field_name": "msw-state", "value": "queued", "single_select_option": {"name": "queued"}}]}'
out="$(ms set 40 planning --base "$off_base" 2>/dev/null)" || out="(failed) $out"
check "an id is learnt from the issue's own value and cached under the account" \
  eq "$out $(cache_ids)" 'set #40 msw-state to planning (was queued) {"mintswarm":{"msw-state":50325307}}'

posts_before="$(field_posts)" mut_before="$(mutations)"
out="$(ms set 41 implementing --base "$real_base" 2>&1)" || out="(failed) $out"
check "set on an unset issue sets the field, by the cached id, and the mapped status" eq "$out" "set #41 msw-state to implementing (was none)
set #41 status to In progress (was Todo)"
check "it POSTs the issue's field values through bot-gh.sh" \
  gh_argv_seen '["api","--method","POST","repos/{owner}/{repo}/issues/41/issue-field-values","--input","-"]'
check "with exactly the field id and the value on stdin" \
  present '{"issue_field_values": [{"field_id": 50325307, "value": "implementing"}]}' "$MSW_STUB_STATE/stdin-gh.log"
check "one field POST and one setIssueStatus with the In progress id" \
  eq "$(( $(field_posts) - posts_before )) $(( $(mutations) - mut_before )) $(tail -n 2 "$MSW_STUB_STATE/stdin-gh.log" | head -n 1 | jq -r .variables.status)" \
  "1 1 S_progress"
check "issue 41 now has implementing and In progress" eq "$(field_of 41) $(status_of 41)" "implementing In progress"
out="$(ms get 41 --base "$real_base" 2>&1)" || out="(failed) $out"
check "get prints the value and the status" eq "$out" "msw-state: implementing
status: In progress"

posts_before="$(field_posts)" mut_before="$(mutations)"
out="$(ms set 41 implementing --base "$real_base" 2>&1)" || out="(failed) $out"
check "the same value again writes nothing" eq "$out $(( $(field_posts) - posts_before )) $(( $(mutations) - mut_before ))" \
  "#41 msw-state is already implementing
#41 status is already In progress 0 0"
seed 41 "$(jq -c '.["41"] | .status = "In review"' "$MSW_STUB_STATE/issues.json")"
out="$(ms set 41 implementing --base "$real_base" 2>&1)" || out="(failed) $out"
check "a status moved by GitHub is reset with no field POST" \
  eq "$out $(( $(field_posts) - posts_before )) $(status_of 41)" "#41 msw-state is already implementing
set #41 status to In progress (was In review) 0 In progress"

seed 47 '{"status": "In progress"}'
mut_before="$(mutations)"
out="$(ms set 47 analysing --base "$real_base" 2>&1)" || out="(failed) $out"
check "a status that already matches makes no mutation" eq "$out $(( $(mutations) - mut_before ))" \
  "set #47 msw-state to analysing (was none)
#47 status is already In progress 0"

seed 48 '{"status": "Todo", "fields": [{"issue_field_id": 50325307, "issue_field_name": "msw-state", "value": "queued", "single_select_option": {"name": "queued"}}]}'
gql_before="$(graphql_calls)"
check "none sets the field" eq "$(ms set 48 none --base "$real_base" 2>&1)" "set #48 msw-state to none (was queued)"
check "and makes no GraphQL call, leaving the status alone" eq "$(( $(graphql_calls) - gql_before )) $(status_of 48)" "0 Todo"

org_fields() {  # org_fields STATE_ID PLAN_NAME: the organisation's field table, msw-state's id and msw-plan's name changed
  jq -nc --argjson s "$1" --arg p "$2" '[{id: $s, name: "msw-state"}, {id: 50375240, name: $p}, {id: 50375368, name: "msw-decomp"}]' \
    > "$MSW_STUB_STATE/org-fields.json"
}
field_id_of() { jq -r --arg n "$1" --arg f "$2" '[.[$n].fields // [] | .[] | select(.issue_field_name == $f) | .issue_field_id] | join(",")' "$MSW_STUB_STATE/issues.json"; }
org_fields 50325999 msw-plan
seed 42 '{"fields": [{"issue_field_id": 50325999, "issue_field_name": "msw-state", "value": "queued", "single_select_option": {"name": "queued"}}]}'
out="$(ms set 42 implementing --base "$off_base" 2>/dev/null)" || out="(failed) $out"
check "a recreated field: the issue's new id is learnt, cached and written to" \
  eq "$out $(jq -c .mintswarm "$MSW_FIELD_CACHE") $(field_id_of 42 msw-state)" \
  'set #42 msw-state to implementing (was queued) {"msw-state":50325999} 50325999'
check "with the new id in the POST" \
  present '{"issue_field_values": [{"field_id": 50325999, "value": "implementing"}]}' "$MSW_STUB_STATE/stdin-gh.log"
rm -f "$MSW_STUB_STATE/org-fields.json"
touch "$MSW_STUB_STATE/org-fields-readable"
seed 52 '{}'
posts_before="$(field_posts)"
out="$(ms set 52 implementing --base "$off_base" 2>/dev/null)" || out="(failed) $out"
check "a refused stale cached id is dropped and re-resolved from the organisation's fields" \
  eq "$out $(( $(field_posts) - posts_before )) $(field_of 52) $(jq -c .mintswarm "$MSW_FIELD_CACHE")" \
  'set #52 msw-state to implementing (was none) 2 implementing {"msw-state":50325307}'
rm -f "$MSW_STUB_STATE/org-fields-readable"
printf '%s\n' '{"mintswarm": {"msw-state": 50325999}}' > "$MSW_FIELD_CACHE"
seed 53 '{}'
check "with the organisation's fields refused, a refused stale id exits 1" ms_rc 1 set 53 implementing --base "$off_base"
check "naming fields resolve, with the stale id gone from the cache and nothing written" \
  eq "$(grep -c 'the cached id 50325999 was dropped' "$sandbox/ms.out") $(cache_ids) $(field_of 53)" '1 {"mintswarm":{}} '
seed 54 '{"fields": [{"issue_field_id": 50325307, "issue_field_name": "msw-state", "value": "queued"}, {"issue_field_id": 50375240, "issue_field_name": "msw-plan", "value": "safe"}]}'
seed 55 '{}'
check "fields resolve reports a field no issue holds as unresolved and exits 1" ms_rc 1 fields resolve 55 54 --base "$real_base"
check "after caching the ids it found" eq "$(cat "$sandbox/ms.out") $(cache_ids)" \
  'msw-state: 50325307 (from #54)
msw-plan: 50375240 (from #54)
msw-decomp: unresolved
msw-short-title: unresolved {"mintswarm":{"msw-plan":50375240,"msw-state":50325307}}'
touch "$MSW_STUB_STATE/org-fields-readable"
check "fields resolve learns from the organisation's fields when they are readable" \
  eq "$(ms fields resolve --base "$real_base" 2>&1) $(jq -c .mintswarm.\"msw-decomp\" "$MSW_FIELD_CACHE")" \
  'msw-state: 50325307 (from the organisation)
msw-plan: 50375240 (from the organisation)
msw-decomp: 50375368 (from the organisation)
msw-short-title: 50411001 (from the organisation) 50375368'
rm -f "$MSW_STUB_STATE/org-fields-readable"
printf 'someone-else\n' > "$MSW_STUB_STATE/repo-owner"
seed 56 '{}'
check "the cache is keyed by account: another owner's id is not used" ms_rc 1 set 56 implementing --base "$off_base"
check "and nothing is written" eq "$(field_of 56) $(jq -c 'keys' "$MSW_FIELD_CACHE")" ' ["mintswarm"]'
rm -f "$MSW_STUB_STATE/repo-owner"
seed 57 '{"field_post_fails": true}'
touch "$MSW_STUB_STATE/org-fields-readable"
check "a POST failure other than an id refusal exits 1" ms_rc 1 set 57 implementing --base "$off_base"
check "keeping the cached id, with no retry and nothing written" \
  eq "$(grep -c 'dropped' "$sandbox/ms.out") $(grep -c 'HTTP 502' "$sandbox/ms.out") $(jq -c '.mintswarm."msw-state"' "$MSW_FIELD_CACHE") $(field_of 57)" \
  '0 1 50325307 '
rm -f "$MSW_STUB_STATE/org-fields-readable"

seed 43 '{"fields_unavailable": true}'
check "unavailable issue fields exit 1" ms_rc 1 set 43 implementing --base "$real_base"
check "and point to the labels fallback" present "tracker.state.source: labels" "$sandbox/ms.out"
seed 44 '{"field_ignores_post": true, "status": "Todo"}'
mut_before="$(mutations)"
check "a POST that GitHub ignores exits 1" ms_rc 1 set 44 implementing --base "$real_base"
check "before any status write" eq "$(( $(mutations) - mut_before )) $(status_of 44)" "0 Todo"

seed 45 '{"status": "Todo"}'
posts_before="$(field_posts)" mut_before="$(mutations)"
out="$(ms set 45 planning --base "$real_base" --dry-run 2>&1)" || out="(failed) $out"
check "set --dry-run prints both lines" eq "$out" "set #45 msw-state to planning (was none)
set #45 status to In progress (was Todo)"
check "and writes nothing" \
  eq "$(( $(field_posts) - posts_before )) $(( $(mutations) - mut_before )) $(field_of 45)/$(status_of 45)" "0 0 /Todo"

state_cfg labels off > .mintswarm/config.yaml
seed 46 '{}'
ms set 46 queued --base "$real_base" >/dev/null 2>&1 || true
check "an uncommitted config edit changes nothing" eq "$(field_of 46) $(labels_of 46)" "queued "
git checkout -q -- .mintswarm/config.yaml

printf '%s\n' '[{"id": "S_todo", "name": "Todo", "category": "TODO"}]' > "$MSW_STUB_STATE/statuses.json"
seed 49 '{"status": "Todo"}'
check "a status name the repository lacks exits 1" ms_rc 1 set 49 "done" --base "$real_base"
check "and points to tracker.state.status: off" present "tracker.state.status: off" "$sandbox/ms.out"
rm -f "$MSW_STUB_STATE/statuses.json"
seed 50 '{"status": "Todo", "status_ignores_set": true}'
check "a setIssueStatus that GitHub ignores exits 1" ms_rc 1 set 50 implementing --base "$real_base"
check "and says so" present "did not set #50's status to In progress (it reports Todo)" "$sandbox/ms.out"
seed 51 '{"status": "Todo"}'
gql_before="$(graphql_calls)"
check "with status: off committed, set prints only the field line" \
  eq "$(ms set 51 implementing --base "$off_base" 2>&1)" "set #51 msw-state to implementing (was none)"
check "and makes no GraphQL call" eq "$(( $(graphql_calls) - gql_before )) $(status_of 51)" "0 Todo"
check "get with status: off prints only the value" eq "$(ms get 51 --base "$off_base" 2>&1)" "msw-state: implementing"

seed 61 '{"labels": ["bug"]}'
out="$(ms set 61 implementing --base "$labels_base" 2>&1)" || out="(failed) $out"
check "labels mode: set on an issue with no msw-state label" eq "$out" "set #61 msw-state to implementing (was none)"
check "creates the missing label once, colour ededed" \
  eq "$(repo_label_count msw-state:implementing) $(jq -r '.[0].color + " " + .[0].description' "$MSW_STUB_STATE/labels.json")" \
  "1 ededed mintswarm state"
check "and PUTs the issue's labels in one request, keeping the unrelated one" \
  gh_argv_seen '["api","--method","PUT","repos/{owner}/{repo}/issues/61/labels","--input","-"]'
check "the issue has bug and exactly one msw-state label" eq "$(labels_of 61)" "bug,msw-state:implementing"
out="$(ms set 61 'in review' --base "$labels_base" 2>&1)" || out="(failed) $out"
check "a new value swaps the label" eq "$out $(labels_of 61)" "set #61 msw-state to in review (was implementing) bug,msw-state:in review"
writes_before="$(label_writes)"
out="$(ms set 61 'in review' --base "$labels_base" 2>&1)" || out="(failed) $out"
check "the same value writes nothing" eq "$out $(( $(label_writes) - writes_before ))" "#61 msw-state is already in review 0"
check "get reads the value from the label" eq "$(ms get 61 --base "$labels_base" 2>&1)" "msw-state: in review"
seed 62 '{"labels": ["msw-state:queued", "msw-state:planning", "docs"]}'
out="$(ms set 62 "done" --base "$labels_base" 2>&1)" || out="(failed) $out"
check "an issue with two msw-state labels ends with one" eq "$out $(labels_of 62)" \
  "set #62 msw-state to done (was queued, planning) docs,msw-state:done"
seed 63 '{"labels": []}'
check "none sets msw-state:none" eq "$(ms set 63 none --base "$labels_base" 2>&1) $(labels_of 63)" \
  "set #63 msw-state to none (was none) msw-state:none"
seed 64 '{"labels": []}'
ms set 64 implementing --base "$labels_base" >/dev/null 2>&1 || true
check "an existing label is not created again" eq "$(repo_label_count msw-state:implementing) $(labels_of 64)" "1 msw-state:implementing"
seed 66 '{"labels": ["bug"]}'
check "labels mode needs no field" \
  eq "$(ms set 66 designing --base "$labels_only_base" 2>&1) $(labels_of 66)" \
  "set #66 msw-state to designing (was none) bug,msw-state:designing"
seed 66 '{}'
check "field mode names the field only: the id comes from the cache" \
  eq "$(ms set 66 designing --base "$off_base" 2>&1) $(field_of 66)" "set #66 msw-state to designing (was none) designing"
jq -c '. + [{"name": "MSW-State:Awaiting Merge", "color": "ededed"}]' "$MSW_STUB_STATE/labels.json" > "$sandbox/labels.json"
mv "$sandbox/labels.json" "$MSW_STUB_STATE/labels.json"
seed 67 '{"labels": []}'
writes_before="$(label_writes)"
out="$(ms set 67 'awaiting merge' --base "$labels_base" 2>&1)" || out="(failed) $out"
check "a label that exists in another case is not created again" \
  eq "$out $(( $(label_writes) - writes_before )) $(repo_label_count 'msw-state:awaiting merge')" \
  "set #67 msw-state to awaiting merge (was none) 1 0"
seed 68 '{"labels": ["MSW-State:Awaiting Merge"]}'
writes_before="$(label_writes)"
out="$(ms set 68 'awaiting merge' --base "$labels_base" 2>&1)" || out="(failed) $out"
check "an issue label in another case is already the value" eq "$out $(( $(label_writes) - writes_before ))" \
  "#68 msw-state is already awaiting merge 0"
seed 65 '{"labels": [], "status": "Todo"}'
check "labels mode sets the status too" eq "$(ms set 65 analysing --base "$labels_status_base" 2>&1) $(status_of 65)" \
  "set #65 msw-state to analysing (was none)
set #65 status to In progress (was Todo) In progress"

# --- msw-state.py verdict ----------------------------------------------------

label_puts() { jq -c 'select(.cmd == "gh") | .argv | select(index("PUT")) | select(any(.[]; endswith("/labels")))' "$argv_log" | wc -l | tr -d ' '; }
verdict_cfg() {  # verdict_cfg BLOCK: a config with tracker.plan_verdict set to BLOCK
  printf 'tracker: {state: {source: labels, label: "msw-state:{option}", status: off, options: %s}, plan_verdict: %s}' \
    "$state_options" "$1"
}
decomp_labels_base="$(commit_config 'tracker: {decomp_verdict: {source: labels, label: "msw-decomp:{option}"}}')"
seed 71 '{"status": "Todo"}'
posts_before="$(field_posts)" gql_before="$(graphql_calls)"
out="$(ms verdict set 71 plan likely-safe --base "$real_base" 2>&1)" || out="(failed) $out"
check "verdict set plan in field mode sets msw-plan" eq "$out $(( $(field_posts) - posts_before ))" \
  "set #71 msw-plan to likely-safe (was none) 1"
check "with exactly the msw-plan id and the band on stdin" \
  eq "$(last_stdin)" '{"issue_field_values": [{"field_id": 50375240, "value": "likely-safe"}]}'
check "and leaves msw-state and the issue status alone" \
  eq "$(field_of 71) $(status_of 71) $(( $(graphql_calls) - gql_before ))" " Todo 0"
posts_before="$(field_posts)"
out="$(ms verdict set 71 plan likely-safe --base "$real_base" 2>&1)" || out="(failed) $out"
check "the same band again writes nothing" eq "$out $(( $(field_posts) - posts_before ))" "#71 msw-plan is already likely-safe 0"
out="$(ms verdict set 71 plan safe --base "$real_base" 2>&1)" || out="(failed) $out"
check "a re-assessment replaces the band" eq "$out" "set #71 msw-plan to safe (was likely-safe)"
check "verdict get prints the band" eq "$(ms verdict get 71 plan --base "$real_base" 2>&1)" "msw-plan: safe"
seed 76 '{}'
posts_before="$(field_posts)"
out="$(ms verdict set 76 plan blocked --base "$real_base" --dry-run 2>&1)" || out="(failed) $out"
check "verdict set --dry-run prints the line and writes nothing" \
  eq "$out $(( $(field_posts) - posts_before )) $(field_id_of 76 msw-plan)" "set #76 msw-plan to blocked (was none) 0 "
org_fields 50325307 msw-plan-old
seed 77 '{}'
check "a field renamed under the cached id exits 1" ms_rc 1 verdict set 77 plan safe --base "$real_base"
check "saying so, and drops the cached id" \
  eq "$(grep -c 'the field was renamed' "$sandbox/ms.out") $(jq -c '.mintswarm | has("msw-plan")' "$MSW_FIELD_CACHE")" "1 false"
rm -f "$MSW_STUB_STATE/org-fields.json"

seed 72 '{"labels": ["bug"]}'
out="$(ms verdict set 72 decomp uncertain --base "$decomp_labels_base" 2>&1)" || out="(failed) $out"
check "verdict set decomp in labels mode adds one msw-decomp label" eq "$out $(labels_of 72)" \
  "set #72 msw-decomp to uncertain (was none) bug,msw-decomp:uncertain"
check "creating it with the description mintswarm verdict" \
  eq "$(jq -r '.[] | select(.name == "msw-decomp:uncertain") | .color + " " + .description' "$MSW_STUB_STATE/labels.json")" \
  "ededed mintswarm verdict"
puts_before="$(label_puts)"
out="$(ms verdict set 72 decomp needs-review --base "$decomp_labels_base" 2>&1)" || out="(failed) $out"
check "a new band swaps the label in one PUT" eq "$out $(( $(label_puts) - puts_before )) $(labels_of 72)" \
  "set #72 msw-decomp to needs-review (was uncertain) 1 bug,msw-decomp:needs-review"
check "verdict get reads the band from the label" \
  eq "$(ms verdict get 72 decomp --base "$decomp_labels_base" 2>&1)" "msw-decomp: needs-review"
seed 73 '{"labels": ["msw-decomp:blocked", "docs", "msw-decomp:uncertain"]}'
out="$(ms verdict set 73 decomp safe --base "$decomp_labels_base" 2>&1)" || out="(failed) $out"
check "two stale msw-decomp labels end as one" eq "$out $(labels_of 73)" \
  "set #73 msw-decomp to safe (was blocked, uncertain) docs,msw-decomp:safe"
writes_before="$(label_writes)"
out="$(ms verdict set 73 decomp safe --base "$decomp_labels_base" 2>&1)" || out="(failed) $out"
check "the same band again makes no write" eq "$out $(( $(label_writes) - writes_before ))" "#73 msw-decomp is already safe 0"
seed 74 '{"labels": ["MSW-Decomp:Safe"]}'
out="$(ms verdict set 74 decomp safe --base "$decomp_labels_base" 2>&1)" || out="(failed) $out"
check "a label in another case is already the band" eq "$out $(( $(label_writes) - writes_before ))" "#74 msw-decomp is already safe 0"

seed 75 '{"labels": ["enhancement"]}'
out="$(ms verdict set 75 pr blocked --base "$labels_only_base" 2>&1)" || out="(failed) $out"
check "verdict set pr reads no config and sets one msw-verdict label" eq "$out $(labels_of 75)" \
  "set #75 msw-verdict to blocked (was none) enhancement,msw-verdict:blocked"
check "creating it with the description mintswarm verdict" \
  eq "$(jq -r '.[] | select(.name == "msw-verdict:blocked") | .description' "$MSW_STUB_STATE/labels.json")" "mintswarm verdict"
puts_before="$(label_puts)"
out="$(ms verdict set 75 pr safe --base "$labels_only_base" 2>&1)" || out="(failed) $out"
check "a new PR verdict replaces the label in one PUT" eq "$out $(( $(label_puts) - puts_before )) $(labels_of 75)" \
  "set #75 msw-verdict to safe (was blocked) 1 enhancement,msw-verdict:safe"
writes_before="$(label_writes)"
out="$(ms verdict set 75 pr safe --base "$labels_only_base" 2>&1)" || out="(failed) $out"
check "the same PR verdict again makes no write" eq "$out $(( $(label_writes) - writes_before ))" "#75 msw-verdict is already safe 0"
seed 78 '{}'
for band in blocked uncertain needs-review likely-safe safe; do ms verdict set 78 pr "$band" >/dev/null 2>&1 || true; done
check "every band is accepted, leaving one label" eq "$(labels_of 78) $(ms verdict get 78 pr 2>&1)" \
  "msw-verdict:safe msw-verdict: safe"

check "an unknown band exits 2" exits_2 ms verdict set 71 plan great --base "$real_base"
check "an unknown kind exits 2" exits_2 ms verdict set 71 issue safe --base "$real_base"
check "a base without the block exits 2" exits_2 ms verdict set 71 plan safe --base "$labels_only_base"
check "a verdict source other than field or labels exits 2" exits_2 ms verdict set 71 plan safe \
  --base "$(commit_config "$(verdict_cfg '{source: other, label: "msw-plan:{option}"}')")"
check "a verdict block with a status key exits 2" exits_2 ms verdict set 71 plan safe \
  --base "$(commit_config "$(verdict_cfg '{source: labels, label: "msw-plan:{option}", status: off}')")"

# --- msw-state.py short-title ------------------------------------------------

short_of() { jq -r --arg n "$1" '[.[$n].fields // [] | .[] | select(.issue_field_name == "msw-short-title") | .value] | join(",")' "$MSW_STUB_STATE/issues.json"; }
cp "$MSW_FIELD_CACHE" "$sandbox/st-cache.json"
if [ -n "$frontmatter_runner" ]; then
  st_analysis() {  # st_analysis NAME LINE [STATUS]: an analysis whose frontmatter ends with LINE, its short_title or nothing, with no data section in the prose, written to $sandbox/NAME
    printf -- '---\nstatus: %s\nartefact: analysis\nreason: %s\nsplit: {proposed: false, reason: none, components: [], finding: ""}\nsize: {value: M, reasons: [a reason]}\nglossary: {terms: [], remove: []}\n%s---\n# Analysis: x\n\n## Approaches\nnone\n' \
      "${3:-complete}" "$( [ "${3:-complete}" = failed ] && echo 'An input is missing.' || echo '""')" "$2" > "$sandbox/$1"
  }
  st_read() {  # st_read RC NAME LINE [STATUS]: short-title read exits RC on that analysis
    st_analysis "$2" "$3" "${4:-complete}"
    ms_rc "$1" short-title read "$sandbox/$2"
  }
  st_good="$sandbox/st-good.md"
  st_analysis st-good.md $'short_title: Factory metrics  \n'
  pycache() { if [ -e "$here/__pycache__" ]; then echo yes; else echo no; fi; }
  pycache_before="$(pycache)"
  check "short-title read prints a natural-case name" eq "$(ms short-title read "$st_good" 2>&1)" "short title: Factory metrics"
  check "and leaves no bytecode next to the scripts" eq "$(pycache)" "$pycache_before"
  check "an upper-case name is read as written" st_read 0 st-upper.md $'short_title: FACTORY METRICS\n'
  check "a 24-character name is read" st_read 0 st-24.md $'short_title: Abcdefghijk Mnopqrstuvwx\n'
  check "a complete analysis without short_title exits 1" st_read 1 st-missing.md ''
  check "a needs_input analysis without short_title exits 1" st_read 1 st-needs-input.md '' needs_input
  check "a failed analysis without short_title exits 1" st_read 1 st-failed.md '' failed
  check "four words exit 1" st_read 1 st-four.md $'short_title: One two three four\n'
  check "one word exits 1" st_read 1 st-one.md $'short_title: Metrics\n'
  check "25 characters exit 1" st_read 1 st-25.md $'short_title: Abcdefghijkl Mnopqrstuvwx\n'
  check "punctuation in the name exits 1" st_read 1 st-punct.md $'short_title: Factory-metrics now\n'
  check "a double space in the name exits 1" st_read 1 st-space.md $'short_title: "Factory  metrics"\n'
  printf '# Analysis: x\n\n## Short title\nshort title: Factory metrics\n' > "$sandbox/st-prose.md"
  check "a prose ## Short title without frontmatter exits 1" ms_rc 1 short-title read "$sandbox/st-prose.md"
  printf -- '---\nstatus: complete\nartefact: design\nreason: ""\nglossary: {terms: [], remove: []}\n---\n# Design: x\n' > "$sandbox/st-design.md"
  check "a design's frontmatter exits 1" ms_rc 1 short-title read "$sandbox/st-design.md"
  check "an unreadable analysis exits 2" ms_rc 2 short-title read "$sandbox/st-nonexistent.md"

  printf '%s\n' '{"mintswarm": {"msw-short-title": 50411001}}' > "$MSW_FIELD_CACHE"
  seed 91 '{"title": "feat(core): Bootstrap crates/core"}'
  posts_before="$(field_posts)"
  out="$(ms short-title set 91 --analysis "$st_good" --base "$real_base" 2>&1)" || out="(failed) $out"
  check "short-title set writes an empty field once, in the name's case" \
    eq "$out $(( $(field_posts) - posts_before )) $(short_of 91)" "set #91 msw-short-title to Factory metrics (was none) 1 Factory metrics"
  check "with the exact body" \
    present '{"issue_field_values": [{"field_id": 50411001, "value": "Factory metrics"}]}' "$MSW_STUB_STATE/stdin-gh.log"
  posts_before="$(field_posts)"
  out="$(ms short-title set 91 --analysis "$st_good" --base "$real_base" 2>&1)" || out="(failed) $out"
  check "a re-run writes nothing" eq "$out $(( $(field_posts) - posts_before ))" \
    "#91 msw-short-title is already set to Factory metrics; left unchanged 0"
  for v in "OAuth callback" "none"; do
    seed 92 "$(jq -nc --arg v "$v" '{fields: [{issue_field_id: 50411001, issue_field_name: "msw-short-title", data_type: "text", value: $v}]}')"
    posts_before="$(field_posts)"
    out="$(ms short-title set 92 --analysis "$st_good" --base "$real_base" 2>&1)" || out="(failed) $out"
    check "a hand-set value ($v) is left unchanged" eq "$out $(( $(field_posts) - posts_before )) $(short_of 92)" \
      "#92 msw-short-title is already set to $v; left unchanged 0 $v"
  done
  seed 93 '{"fields": [{"issue_field_id": 50411001, "issue_field_name": "msw-short-title", "data_type": "text", "value": "  "}]}'
  out="$(ms short-title set 93 --analysis "$st_good" --base "$real_base" 2>&1)" || out="(failed) $out"
  check "a blank value is written" eq "$out $(short_of 93)" "set #93 msw-short-title to Factory metrics (was none) Factory metrics"
  printf '%s\n' '{"mintswarm": {}}' > "$MSW_FIELD_CACHE"
  seed 94 '{}'
  posts_before="$(field_posts)"
  check "an unresolved id exits 1" ms_rc 1 short-title set 94 --analysis "$st_good" --base "$real_base"
  check "naming fields resolve and writing nothing" \
    eq "$(grep -c 'msw-state.py fields resolve ISSUE' "$sandbox/ms.out") $(( $(field_posts) - posts_before )) $(short_of 94)" "1 0 "
  out="$(ms short-title set 94 --analysis "$st_good" --base "$real_base" --dry-run 2>&1)" || out="(failed) $out"
  check "--dry-run prints the line and writes nothing" eq "$out $(( $(field_posts) - posts_before )) $(short_of 94)" \
    "set #94 msw-short-title to Factory metrics (was none) 0 "
  check "set exits 2 on a malformed short_title" exits_2 ms short-title set 94 --analysis "$sandbox/st-four.md" --base "$real_base"
  check "set exits 2 on a base without tracker.short_title" exits_2 ms short-title set 94 --analysis "$st_good" --base "$labels_only_base"
  check "set exits 2 on a short_title block with a status key" exits_2 ms short-title set 94 --analysis "$st_good" \
    --base "$(commit_config 'tracker: {short_title: {source: labels, label: "msw-short-title:{option}", status: off}}')"

  st_labels_base="$(commit_config 'tracker: {short_title: {source: labels, label: "msw-short-title:{option}"}}')"
  seed 95 '{"labels": ["bug"]}'
  out="$(ms short-title set 95 --analysis "$st_good" --base "$st_labels_base" 2>&1)" || out="(failed) $out"
  check "labels mode: no label adds one" eq "$out $(labels_of 95)" \
    "set #95 msw-short-title to Factory metrics (was none) bug,msw-short-title:Factory metrics"
  seed 96 '{"labels": ["msw-short-title:OAuth callback"]}'
  writes_before="$(label_writes)"
  out="$(ms short-title set 96 --analysis "$st_good" --base "$st_labels_base" 2>&1)" || out="(failed) $out"
  check "labels mode: an existing label is left alone" eq "$out $(( $(label_writes) - writes_before )) $(labels_of 96)" \
    "#96 msw-short-title is already set to OAuth callback; left unchanged 0 msw-short-title:OAuth callback"
else
  skip "msw-state.py short-title read and set: no frontmatter runner (MSW_RUST_BIN)"
fi

st_name() {  # st_name WANT TITLE [VALUE]: short-title name prints WANT
  eq "$(ms short-title name --title "$2" ${3+--value "$3"} 2>&1)" "$1"
}
check "the fallback drops the prefix and takes three words" \
  st_name "Bootstrap crates core" "feat(core): Bootstrap crates/core, crates/server and crates/keeper"
check "the fallback drops a type! prefix" st_name "Make parser faster" "fix!: Make the parser faster"
check "the fallback drops filler words" st_name "guide runner gates" "docs: The guide to the runner and its gates"
check "the fallback keeps case as written" st_name "OAuth CALLBACK handler" "feat: OAuth CALLBACK handler"
check "the fallback cuts a long word to 24" st_name "Superextraordinarilylong" "feat: Superextraordinarilylongwordthatgoeson here"
check "the fallback drops trailing words to fit 24" st_name "Factory metrics" "chore: Factory metrics dashboards"
check "the fallback gives Untitled with no word left" st_name "Untitled" "fix: the of a"
check "a value is sanitised, keeping its case" st_name "b H llo /b w rld & co." "feat: Fine thing" "<b>Héllo</b>  wörld & co."
check "a value over 24 characters is cut" st_name "Abcdefghijklmnopqrstuvwx" "feat: Fine thing" "Abcdefghijklmnopqrstuvwxyz"
check "a value that sanitises to nothing gives the fallback" st_name "Fine thing" "feat: Fine thing" "***"
seed 97 '{"title": "feat: Fine thing", "fields": [{"issue_field_id": 50411001, "issue_field_name": "msw-short-title", "data_type": "text", "value": "<i>OAuth</i> callback, now with extras!"}]}'
check "get prints the sanitised and cut field value" eq "$(ms short-title get 97 --base "$real_base" 2>&1)" \
  "msw-short-title: i OAuth /i callback now"
seed 98 '{"title": "feat(core): Bootstrap crates/core, crates/server and crates/keeper"}'
check "get prints the fallback when the field is empty" eq "$(ms short-title get 98 --base "$real_base" 2>&1)" \
  "msw-short-title: Bootstrap crates core"
cp "$sandbox/st-cache.json" "$MSW_FIELD_CACHE"

cat > "$sandbox/mscheck.py" <<'PY'
# mscheck.py README SCRIPT REF: the README's msw-state section holds only the runner-state and
# pipeline-state tables, each row maps to a name in tracker.state.options at REF, and the section
# points at tracker.state.options.
import importlib.util, re, sys

sys.dont_write_bytecode = True  # no __pycache__ next to the script
spec = importlib.util.spec_from_file_location("msw_state", sys.argv[2])
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)
names = mod.settings(sys.argv[3])["options"]
text = open(sys.argv[1], encoding="utf-8").read()
section = text.split("\n## msw-state\n", 1)[1].split("\n## ", 1)[0]
tables, rows = {}, None
for line in section.split("\n"):
    if not line.startswith("|"):
        rows = None
        continue
    cells = [c.strip() for c in line.strip().strip("|").split("|")]
    if rows is None:
        rows = tables[tuple(cells)] = []
    elif not set("".join(cells)) <= set("-: "):
        rows.append(cells)
errors = []
ticked = lambda cell: re.findall(r"`([^`]*)`", cell)
heads = [("Runner state", "msw-state"), ("Pipeline state", "msw-state")]
if list(tables) != heads:
    errors.append("the tables are %s, not only %s" % (list(tables), heads))
for head in heads:
    for r in tables.get(head, []):
        got = ticked(r[-1])
        if got and not all(v in names for v in got) or not got and r[-1] != "the value of the state it pauses":
            errors.append("%s row %s maps to no name in tracker.state.options" % (head[0], r))
if "`tracker.state.options`" not in section:
    errors.append("the section does not point at tracker.state.options")
print("\n".join(errors))
sys.exit(1 if errors else 0)
PY
check "the README's msw-state section matches tracker.state.options" \
  python3 -I "$sandbox/mscheck.py" "$here/README.md" "$MS" "$real_base"
sed 's/| `ready`, `merging`, `releasing` | `awaiting merge` |/| `ready`, `merging`, `releasing` | `waiting` |/' "$here/README.md" > "$sandbox/README-bad.md"
refuses "and a runner state mapped to an unknown value" python3 -I "$sandbox/mscheck.py" "$sandbox/README-bad.md" "$MS" "$real_base"
awk '/^### Pipeline states$/ { print "| msw-state | Issue status |"; print "| --- | --- |"; print "| `done` | Done |"; print "" } { print }' \
  "$here/README.md" > "$sandbox/README-bad.md"
refuses "and an added issue status table" python3 -I "$sandbox/mscheck.py" "$sandbox/README-bad.md" "$MS" "$real_base"
sed 's/`tracker\.state\.options`/`tracker.state`/g' "$here/README.md" > "$sandbox/README-bad.md"
refuses "and the pointer at tracker.state.options removed" python3 -I "$sandbox/mscheck.py" "$sandbox/README-bad.md" "$MS" "$real_base"

# --- watch-plan-approvals.py -------------------------------------------------

W="$here/watch-plan-approvals.py"
check "watch-plan-approvals.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$W" "$sandbox/watch-plan-approvals.pyc"
wpa() { python3 -I "$W" "$@"; }
wpa_lines() {  # wpa_lines ARGS...: the watcher's stdout, or (failed) and its output
  local out
  out="$(wpa "$@" 2>"$sandbox/wpa.err")" || out="(failed) $out $(cat "$sandbox/wpa.err")"
  printf '%s' "$out"
}
wpa_sha="$(printf '%064d' 0 | tr 0 a)"
wpa_url() { printf 'https://github.com/mintswarm/mintswarm/issues/%s#issuecomment-%s' "$1" "$2"; }
wpa_day=2026-11-24  # the day of every comment and event: before the bee's cut-over, 2026-12-01
wpa_comment() {  # wpa_comment ISSUE ID LOGIN MINUTE BODY [UPDATED_MINUTE] [TYPE]: one comment on $wpa_day, as JSON
  jq -nc --argjson id "$2" --arg login "$3" --arg body "$5" --arg url "$(wpa_url "$1" "$2")" \
    --arg created "${wpa_day}T10:$4:00Z" --arg updated "${wpa_day}T10:${6:-$4}:00Z" --arg type "${7:-User}" \
    '{id: $id, user: {login: $login, type: $type}, body: $body, html_url: $url,
      created_at: $created, updated_at: $updated}'
}
wpa_package() {  # wpa_package ISSUE ID MINUTE: a marked approval package by the bot
  wpa_comment "$1" "$2" "mintswarm-dev-bee[bot]" "$3" "$(printf '<!-- mintswarm: plan approval package -->\nPlan sha256: %s\nPlease approve.' "$wpa_sha")" "$3" Bot
}
wpa_field() {  # wpa_field VALUE: the msw-state issue field holding VALUE
  jq -nc --arg v "$1" '[{issue_field_id: 50325307, issue_field_name: "msw-state", value: $v, single_select_option: {name: $v}}]'
}
wpa_author='{"login": "zmij", "type": "User"}'  # the issue's author, so its owner and only trusted approver
wpa_seed() {  # wpa_seed ISSUE VALUE COMMENT_JSON...: a field-mode issue by $wpa_author with VALUE and these comments
  local n="$1" value="$2"; shift 2
  seed "$n" "$(jq -nc --argjson f "$(wpa_field "$value")" --argjson c "$(printf '%s\n' "$@" | jq -sc .)" \
    --argjson u "$wpa_author" '{user: $u, fields: $f, comments: $c}')"
}
wpa_labeled() {  # wpa_labeled ID LOGIN MINUTE [TYPE]: a labeled event for msw-state:plan approved on $wpa_day
  jq -nc --argjson id "$1" --arg login "$2" --arg t "${wpa_day}T10:$3:00Z" --arg type "${4:-User}" \
    '{id: $id, event: "labeled", label: {name: "msw-state:plan approved"}, actor: {login: $login, type: $type}, created_at: $t}'
}
wpa_seed_labels() {  # wpa_seed_labels ISSUE EVENTS_JSON COMMENT_JSON...: a labels-mode issue by $wpa_author set to plan approved
  local n="$1" events="$2"; shift 2
  seed "$n" "$(jq -nc --argjson e "$events" --argjson c "$(printf '%s\n' "$@" | jq -sc .)" \
    --argjson u "$wpa_author" '{user: $u, labels: ["bug", "msw-state:plan approved"], events: $e, comments: $c}')"
}
wpa_labels_base="$(commit_config "tracker: {state: {source: labels, label: \"msw-state:{option}\", status: issue_status, options: $state_options}}")"
wpa_argv_before="$(wc -l < "$argv_log" | tr -d ' ')"
p81="package $(wpa_url 81 10) sha256 $wpa_sha"

check "no issue exits 2" exits_2 wpa --base "$real_base"
check "issue 0 exits 2" exits_2 wpa 0 --base "$real_base"

wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
check "a trusted /approve-plan after the package gives approve" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 ZMIJ 05 "$(printf '/approve-plan \r\nlooks good')")"
check "with a note, CRLF and the login in another case" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
approve #81 comment 11 by ZMIJ $p81"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 mallory 05 '/approve-plan')"
check "an untrusted login is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by mallory: mallory is not a trusted approver"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 'helper[bot]' 05 '/approve-plan' 05 Bot)"
check "a [bot] login is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by helper[bot]: helper[bot] is a bot"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan' 05 Bot)"
check "an account of type Bot is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by zmij: zmij is a bot"
wpa_seed 81 implementing "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
check "an issue not awaiting approval is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by zmij: #81 is not awaiting plan approval (msw-state implementing)"
wpa_seed 81 "awaiting approval" "$(wpa_comment 81 10 'mintswarm-dev-bee[bot]' 00 'An unmarked package' 00 Bot)" \
  "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
check "an issue with no marked package is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by zmij: #81 has no current approval package"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 9 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" "$(wpa_package 81 12 10)"
check "a command before the latest package is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by zmij: it predates the current approval package"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan' 07)"
check "an edited command is refused" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by zmij: it was edited after it was posted"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 12 zmij 06 '/approve-plan')"
check "a second valid command is already approved" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
react #81 comment 12
approve #81 comment 11 by zmij $p81
refuse #81 comment 12 by zmij: the plan is already approved"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 13 'mintswarm-dev-keeper[bot]' 06 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: approve-plan 11 -->')" 06 Bot)" \
  "$(wpa_comment 81 14 zmij 07 '/approve-plan')"
check "an answered command gives no line, and still makes a later one already approved" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 14
refuse #81 comment 14 by zmij: the plan is already approved"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 13 'mintswarm-dev-keeper[bot]' 06 "$(printf '<!-- mintswarm: approve-plan 11 -->\n#81 is not awaiting plan approval (msw-state planning)')" 06 Bot)" \
  "$(wpa_comment 81 14 zmij 07 '/approve-plan')"
check "a command answered with a refusal is not judged again, and a later valid one gives approve" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 14
approve #81 comment 14 by zmij $p81"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 9 00)" "$(wpa_comment 81 11 zmij 01 '/approve-plan')" \
  "$(wpa_comment 81 12 'mintswarm-dev-keeper[bot]' 02 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: approve-plan 11 -->')" 02 Bot)" \
  "$(wpa_package 81 10 03)" "$(wpa_comment 81 14 zmij 05 '/approve-plan')"
check "an approval of an earlier package does not make a command on the current one already approved" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 14
approve #81 comment 14 by zmij $p81"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 mallory 05 '/approve-plan')" \
  "$(wpa_comment 81 12 mallory 06 '<!-- mintswarm: approve-plan 11 -->')" \
  "$(wpa_comment 81 13 'mintswarm-dev-bee[bot]' 07 '/approve-plan' 07 Bot)"
check "an answer marker from anyone but the bot does not answer, and the bot's own command is skipped" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 11
refuse #81 comment 11 by mallory: mallory is not a trusted approver"
check "the owner is read from the issue through bot-gh.sh" gh_argv_seen '["api","repos/{owner}/{repo}/issues/81"]'
# The record tool approval-record prints, answering comment 71 with the answer marker the plane writes.
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 71 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 72 'mintswarm-dev-keeper[bot]' 06 "$(cat "$approval_record")" 06 Bot)" \
  "$(wpa_comment 81 73 zmij 07 '/approve-plan')"
check "a command the tool's record answers gives no line, and makes a later one already approved" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 73
refuse #81 comment 73 by zmij: the plan is already approved"
wpa_seed 81 "plan approved" "$(wpa_package 81 10 00)" "$(wpa_comment 81 71 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 72 'mintswarm-dev-keeper[bot]' 06 "$(cat "$approval_record")" 06 Bot)"
check "the tool's record lets plan approved stand: no set-back and no hand-set line" \
  eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_bee_approved="$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->\n<!-- mintswarm: approve-plan 11 -->')"
wpa_seed 81 implementing "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 12 'mintswarm-dev-bee[bot]' 06 "$wpa_bee_approved" 06 Bot)"
check "an approval command the bee answered before the cut-over gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_seed 81 implementing "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/help')" \
  "$(wpa_comment 81 12 'mintswarm-dev-bee[bot]' 06 "$(printf '<!-- mintswarm: command-reply 11 -->\nCommands')" 06 Bot)"
check "a /help the bee answered before the cut-over gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 12 'helper[bot]' 06 "$wpa_bee_approved" 06 Bot)"
check "an answer marker by another bot before the cut-over does not answer the command" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_day=2026-12-02
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 12 'mintswarm-dev-bee[bot]' 06 "$wpa_bee_approved" 06 Bot)"
check "an answer marker by the bee after the cut-over does not answer the command" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/help')" \
  "$(wpa_comment 81 12 'mintswarm-dev-bee[bot]' 06 "$(printf '<!-- mintswarm: command-reply 11 -->\nCommands')" 06 Bot)"
check "a command-reply marker by the bee after the cut-over does not answer the command" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
help #81 comment 11 by zmij commands plan"
wpa_day=2026-11-24
wpa_seed 81 "awaiting approval" \
  "$(wpa_comment 81 10 'mintswarm-dev-keeper[bot]' 00 "$(printf '<!-- mintswarm: plan approval package -->\nPlan sha256: %s\nPlease approve.' "$wpa_sha")" 00 Bot)" \
  "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
check "a package by the keeper is not a package" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
refuse #81 comment 11 by zmij: #81 has no current approval package"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 'mintswarm-dev-keeper[bot]' 05 '/approve-plan' 05 Bot)"
check "a command in a comment by the keeper is skipped" eq "$(wpa_lines 81 --base "$real_base")" ""
check "a missing keeper config fails with exit 1" \
  eq "$(env MSW_KEEPER_CONFIG="$sandbox/no-keeper.json" python3 -I "$W" 81 --base "$real_base" >/dev/null 2>&1; echo "rc=$?")" "rc=1"
jq '.slug = "acme keeper"' "$keeper_cfg" > "$sandbox/wpa-bad-keeper.json"
check "a keeper config with no usable slug fails with exit 1" \
  eq "$(env MSW_KEEPER_CONFIG="$sandbox/wpa-bad-keeper.json" python3 -I "$W" 81 --base "$real_base" >/dev/null 2>&1; echo "rc=$?")" "rc=1"

# Commands: the command-line rule, react, help and hint lines, and --commands.
wpa_decomposition() {  # wpa_decomposition ISSUE ID MINUTE: a marked decomposition approval package by the bot
  wpa_comment "$1" "$2" "mintswarm-dev-bee[bot]" "$3" "$(printf '<!-- mintswarm: decomposition approval package -->\npackage: none\nPlease approve.')" "$3" Bot
}
wpa_design() {  # wpa_design ISSUE ID MINUTE: a marked design approval package by the bot
  wpa_comment "$1" "$2" "mintswarm-dev-bee[bot]" "$3" "$(printf '<!-- mintswarm: design approval package -->\nPlease approve.')" "$3" Bot
}
wpa_one() {  # wpa_one VALUE BODY [LOGIN] [TYPE]: issue 81 with a plan package and one comment 11 holding BODY
  wpa_seed 81 "$1" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 "${3:-zmij}" 05 "$2" 05 "${4:-User}")"
}
wpa_one "awaiting approval" "$(printf 'Looks good to me.\n/approve-plan')"
check "/approve-plan on a later line gives react and approve" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_one "awaiting approval" "$(printf 'Should I post\n> /approve-plan\nhere?')"
check "a quoted /approve-plan gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf '> Should I post\n/approve-plan')"
check "a /approve-plan lazily continuing a quote gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf '> Should I post this?\n\n/approve-plan')"
check "a /approve-plan after a quote and a blank line gives react and approve" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_one "awaiting approval" "$(printf 'Post this:\n```\n/approve-plan\n```')"
check "a /approve-plan in a backtick fence gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf 'Post this:\n~~~text\n/approve-plan\n~~~')"
check "a /approve-plan in a tilde fence gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf 'Post this:\n\n    /approve-plan')"
check "an indented /approve-plan gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf '\t/approve-plan')"
check "a tab-indented /approve-plan gives no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf '```\n/plan-approve\n```\n/approve-plan')"
check "a command after a closed fence counts" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_one "awaiting approval" '/tmp/x'
check "a path is not a command" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" '/approve-plan please'
check "a command with more text on its line is not a command" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" '/plan-approve'
check "/plan-approve gives a hint suggesting /approve-plan, with no reaction" eq "$(wpa_lines 81 --base "$real_base")" \
  "hint #81 comment 11 by zmij command /plan-approve suggest /approve-plan commands plan"
wpa_one "awaiting approval" '/Approve'
check "/Approve gives a hint suggesting the closest command" eq "$(wpa_lines 81 --base "$real_base")" \
  "hint #81 comment 11 by zmij command /Approve suggest /approve-plan commands plan"
wpa_one "awaiting approval" '/lgtm' mallory
check "/lgtm from anyone gives a hint suggesting none" eq "$(wpa_lines 81 --base "$real_base")" \
  "hint #81 comment 11 by mallory command /lgtm suggest none commands plan"
wpa_one "awaiting approval" '> /plan-approve'
check "a quoted near-miss gives no hint" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" "$(printf '/help\n/approve-plan')"
check "/help awaiting approval with a plan package gives react and help, and only the first command counts" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 11
help #81 comment 11 by zmij commands plan"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 9 00)" "$(wpa_decomposition 81 10 01)" "$(wpa_comment 81 11 zmij 05 '/help')"
check "/help after a decomposition package gives commands decomposition" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
help #81 comment 11 by zmij commands decomposition"
wpa_seed 81 "awaiting approval" "$(wpa_decomposition 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve')"
check "/approve under a decomposition package suggests approve, not /approve-plan" eq "$(wpa_lines 81 --base "$real_base")" \
  "hint #81 comment 11 by zmij command /approve suggest approve commands decomposition"
wpa_seed 81 "awaiting approval" "$(wpa_design 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/help')"
check "/help after a design package gives commands design" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
help #81 comment 11 by zmij commands design"
wpa_seed 81 "awaiting approval" "$(wpa_design 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/reject')"
check "/reject under a design package suggests reject" eq "$(wpa_lines 81 --base "$real_base")" \
  "hint #81 comment 11 by zmij command /reject suggest reject commands design"
wpa_one implementing '/plan-approve'
check "/plan-approve while implementing suggests none, as /approve-plan is not valid there" \
  eq "$(wpa_lines 81 --base "$real_base")" "hint #81 comment 11 by zmij command /plan-approve suggest none commands none"
wpa_one implementing '/help'
check "/help while implementing gives commands none" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
help #81 comment 11 by zmij commands none"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/help')" \
  "$(wpa_comment 81 12 zmij 06 '/plan-approve')" \
  "$(wpa_comment 81 13 'mintswarm-dev-keeper[bot]' 07 "$(printf '<!-- mintswarm: command-reply 11 -->\nCommands')" 07 Bot)" \
  "$(wpa_comment 81 14 'mintswarm-dev-keeper[bot]' 08 "$(printf '<!-- mintswarm: command-reply 12 -->\nDid you mean')" 08 Bot)"
check "a help and a hint answered by a command-reply marker give no line" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/help')" \
  "$(wpa_comment 81 12 mallory 06 '<!-- mintswarm: command-reply 11 -->')"
check "a command-reply marker from anyone but the bot does not answer" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
help #81 comment 11 by zmij commands plan"
wpa_one "awaiting approval" '/help' 'helper[bot]' Bot
check "a /help from another bot is skipped" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_one "awaiting approval" '/plan-approve' 'helper[bot]' Bot
check "a near-miss from another bot is skipped" eq "$(wpa_lines 81 --base "$real_base")" ""
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/plan-approve')" \
  "$(wpa_comment 81 12 zmij 06 '/help')" "$(wpa_comment 81 13 zmij 07 '/approve-plan')"
check "per issue: react lines, approve, then help and hint in comment order" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 12
react #81 comment 13
approve #81 comment 13 by zmij $p81
hint #81 comment 11 by zmij command /plan-approve suggest /approve-plan commands plan
help #81 comment 12 by zmij commands plan"

wpa_argv_commands="$(wc -l < "$argv_log" | tr -d ' ')"
check "--commands plan prints the plan's Commands section" eq "$(wpa_lines --commands plan)" \
  '<details><summary>Commands</summary>

- `/approve-plan`: approve the plan in the latest approval package; the comment'"'"'s other lines are a note.
- `/help`: reply with the commands valid on this issue now.

A `/` command counts only when it stands alone at the start of a line, outside quotes and code; only the first one in a comment counts.

</details>'
check "--commands decomposition prints the decomposition's Commands section" eq "$(wpa_lines --commands decomposition)" \
  '<details><summary>Commands</summary>

- `approve`: approve the decomposition, as the comment'"'"'s first line.
- `changes`: ask for changes, as the comment'"'"'s first line, with what to change on the lines after it.
- `reject`: reject the decomposition, as the comment'"'"'s first line.
- `/help`: reply with the commands valid on this issue now.

A `/` command counts only when it stands alone at the start of a line, outside quotes and code; only the first one in a comment counts.

</details>'
check "--commands design prints the design's Commands section" eq "$(wpa_lines --commands design)" \
  '<details><summary>Commands</summary>

- `approve`: approve the design, as the comment'"'"'s first line, citing the sha256 of the current design.
- `changes`: ask for changes, as the comment'"'"'s first line, with what to change on the lines after it.
- `reject`: reject the design, as the comment'"'"'s first line.
- `/help`: reply with the commands valid on this issue now.

A `/` command counts only when it stands alone at the start of a line, outside quotes and code; only the first one in a comment counts.

</details>'
check "--commands none lists only /help" eq "$(wpa_lines --commands none)" \
  '<details><summary>Commands</summary>

- `/help`: reply with the commands valid on this issue now.

A `/` command counts only when it stands alone at the start of a line, outside quotes and code; only the first one in a comment counts.

</details>'
check "--commands makes no GitHub call" eq "$(wc -l < "$argv_log" | tr -d ' ')" "$wpa_argv_commands"
check "--commands with an unknown context exits 2" exits_2 wpa --commands bogus
check "--commands with issues exits 2" exits_2 wpa --commands plan 81

wpa_author='{"login": "alice", "type": "User"}'
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')" \
  "$(wpa_comment 81 12 Alice 06 '/approve-plan')"
check "only the issue's author is trusted, not another person" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
react #81 comment 12
approve #81 comment 12 by Alice $p81
refuse #81 comment 11 by zmij: zmij is not a trusted approver"
check "the owner's permission is read through bot-gh.sh" \
  gh_argv_seen '["api","repos/{owner}/{repo}/collaborators/alice/permission"]'
printf '{"alice": "maintain"}' > "$MSW_STUB_STATE/permissions.json"
check "an owner with maintain access is trusted" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
react #81 comment 12
approve #81 comment 12 by Alice $p81
refuse #81 comment 11 by zmij: zmij is not a trusted approver"
printf '{"alice": "triage"}' > "$MSW_STUB_STATE/permissions.json"
check "an owner without write access is not trusted" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
react #81 comment 12
refuse #81 comment 11 by zmij: zmij is not a trusted approver
refuse #81 comment 12 by Alice: Alice is not a trusted approver"
check "and the watcher says why on stderr" \
  present "#81's owner alice has no write access to the repository; #81 has no trusted approver" "$sandbox/wpa.err"
printf '{"alice": "404"}' > "$MSW_STUB_STATE/permissions.json"
check "an owner who is not a collaborator is not trusted" eq "$(wpa_lines 81 --base "$real_base")" \
  "react #81 comment 11
react #81 comment 12
refuse #81 comment 11 by zmij: zmij is not a trusted approver
refuse #81 comment 12 by Alice: Alice is not a trusted approver"
rm -f "$MSW_STUB_STATE/permissions.json"
wpa_author='{"login": "mintswarm-dev-bee[bot]", "type": "Bot"}'
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
jq '.["81"].parent = 87' "$MSW_STUB_STATE/issues.json" > "$sandbox/issues.json" && mv "$sandbox/issues.json" "$MSW_STUB_STATE/issues.json"
seed 87 '{"user": {"login": "zmij", "type": "User"}}'
check "a bot-filed issue trusts the nearest person-filed ancestor's author" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 11
approve #81 comment 11 by zmij $p81"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
check "a bot-filed issue with no person-filed ancestor trusts nobody" \
  eq "$(wpa_lines 81 --base "$real_base")" "react #81 comment 11
refuse #81 comment 11 by zmij: zmij is not a trusted approver"
check "and says why on stderr" present "#81 has no trusted approver" "$sandbox/wpa.err"
wpa_author='{"login": "zmij", "type": "User"}'

wpa_seed 82 "plan approved" "$(wpa_package 82 20 00)"
check "field mode: a hand-set is set back, its actor unknown" eq "$(wpa_lines 82 --base "$real_base")" \
  "set-back #82 by unknown: who set it cannot be read; comment /approve-plan instead"
wpa_seed 82 "plan approved" "$(wpa_package 82 20 00)" \
  "$(wpa_comment 82 21 'mintswarm-dev-keeper[bot]' 05 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->')" 05 Bot)"
check "field mode: a value with the session's record gives no line" eq "$(wpa_lines 82 --base "$real_base")" ""
wpa_seed 82 "plan approved" "$(wpa_package 82 20 00)" \
  "$(wpa_comment 82 21 'mintswarm-dev-bee[bot]' 05 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->')" 05 Bot)"
check "field mode: the bee's record before the cut-over gives no line" eq "$(wpa_lines 82 --base "$real_base")" ""
wpa_day=2026-12-02
wpa_seed 82 "plan approved" "$(wpa_package 82 20 00)" \
  "$(wpa_comment 82 21 'mintswarm-dev-bee[bot]' 05 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->')" 05 Bot)"
check "field mode: the bee's record after the cut-over is set back" eq "$(wpa_lines 82 --base "$real_base")" \
  "set-back #82 by unknown: who set it cannot be read; comment /approve-plan instead"
wpa_day=2026-11-24

p83="package $(wpa_url 83 30) sha256 $wpa_sha"
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 05)]" "$(wpa_package 83 30 00)"
check "labels mode: a hand-set by a trusted approver gives hand-set" eq "$(wpa_lines 83 --base "$wpa_labels_base")" \
  "hand-set #83 by zmij $p83"
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 03), $(wpa_labeled 2 mallory 05)]" "$(wpa_package 83 30 00)"
check "labels mode: the latest labeled event decides, by another login set-back" \
  eq "$(wpa_lines 83 --base "$wpa_labels_base")" "set-back #83 by mallory: mallory is not a trusted approver"
wpa_seed_labels 83 "[$(wpa_labeled 1 'mintswarm-dev-bee[bot]' 05 Bot)]" "$(wpa_package 83 30 00)" \
  "$(wpa_comment 83 31 'mintswarm-dev-keeper[bot]' 05 '<!-- mintswarm: plan approved -->' 05 Bot)"
check "labels mode: by the bot with a record, no line" eq "$(wpa_lines 83 --base "$wpa_labels_base")" ""
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 05)]" "$(wpa_package 83 30 00)" \
  "$(wpa_comment 83 31 'mintswarm-dev-bee[bot]' 06 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->')" 06 Bot)"
check "labels mode: a record by the bee before the cut-over counts, no line" \
  eq "$(wpa_lines 83 --base "$wpa_labels_base")" ""
wpa_day=2026-12-02
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 05)]" "$(wpa_package 83 30 00)" \
  "$(wpa_comment 83 31 'mintswarm-dev-bee[bot]' 06 "$(printf '<!-- mintswarm: plan approved -->\n<!-- mintswarm: steer -->')" 06 Bot)"
check "labels mode: a record by the bee after the cut-over does not count, so the value is hand-set" \
  eq "$(wpa_lines 83 --base "$wpa_labels_base")" "hand-set #83 by zmij $p83"
wpa_day=2026-11-24
wpa_seed_labels 83 "[$(wpa_labeled 1 'mintswarm-dev-bee[bot]' 05 Bot)]" "$(wpa_package 83 30 00)"
check "labels mode: by the bot without a record, set-back" eq "$(wpa_lines 83 --base "$wpa_labels_base")" \
  "set-back #83 by mintswarm-dev-bee[bot]: it was set without a recorded approval"
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 05)]" "$(wpa_package 83 30 07)"
check "labels mode: a hand-set before the package, set-back" eq "$(wpa_lines 83 --base "$wpa_labels_base")" \
  "set-back #83 by zmij: it predates the current approval package"
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 05)]"
check "labels mode: a hand-set with no package, set-back" eq "$(wpa_lines 83 --base "$wpa_labels_base")" \
  "set-back #83 by zmij: #83 has no current approval package"
wpa_seed_labels 83 "[]" "$(wpa_package 83 30 00)"
check "labels mode: no labeled event, set-back as unknown" eq "$(wpa_lines 83 --base "$wpa_labels_base")" \
  "set-back #83 by unknown: who set it cannot be read; comment /approve-plan instead"

wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
wpa_seed 84 "plan approved" "$(wpa_package 84 40 00)"
check "one run over two issues reports a command on one and a hand-set on the other" \
  eq "$(wpa_lines 81 84 --base "$real_base")" "react #81 comment 11
approve #81 comment 11 by zmij $p81
set-back #84 by unknown: who set it cannot be read; comment /approve-plan instead"
seed 85 '{"fields_unavailable": true}'
check "a failed request exits 1 and prints no finding" eq "$(wpa 81 85 --base "$real_base" 2>/dev/null; echo "rc=$?")" "rc=1"
check "the watcher never writes to GitHub" \
  eq "$(tail -n "+$((wpa_argv_before + 1))" "$argv_log" | jq -c 'select(.cmd == "gh") | .argv | select(index("POST") or index("PUT") or index("PATCH") or index("DELETE"))' | wc -l | tr -d ' ')" "0"
check "it read through bot-gh.sh, comments and events with --paginate --slurp" \
  gh_argv_seen '["api","--paginate","--slurp","repos/{owner}/{repo}/issues/83/events"]'

seed 86 '{"labels": ["msw-state:awaiting approval"], "status": "In review"}'
check "msw-state.py sets plan approved in labels mode, with In progress" \
  eq "$(ms set 86 'plan approved' --base "$labels_status_base" 2>&1) $(labels_of 86) $(status_of 86)" \
  "set #86 msw-state to plan approved (was awaiting approval)
set #86 status to In progress (was In review) msw-state:plan approved In progress"

# The watcher records the decisions it reports, one fact decision call each, through the seam.
wpa_decision() {  # wpa_decision ISSUE URL REQUEST TIME LOGIN: the argv of the decision call the watcher makes
  jq -nc --arg n "$1" --arg url "$2" --arg req "$3" --arg t "$4" --arg who "$5" \
    '["tool","fact","decision","--repo","mintswarm/mintswarm","--issue",$n,"--kind","plan_approval","--stage","plan",
      "--url",$url,"--request-url",$req,"--time",$t,"--actor-kind","human","--actor",$who,"--verdict","approved"]'
}
wpa_facts() {  # wpa_facts ARGS...: the watcher's stdout, and the argv of each fact call it made, one a line
  local before
  before="$(fact_calls)"
  wpa_lines "$@"
  printf '\n'
  fact_since "$before" | jq -c .argv
}
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
check "an approve line records the decision at the comment's time, with the package as its request" \
  eq "$(wpa_facts 81 --base "$real_base")" "react #81 comment 11
approve #81 comment 11 by zmij $p81
$(wpa_decision 81 "$(wpa_url 81 11)" "$(wpa_url 81 10)" "${wpa_day}T10:05:00Z" zmij)"
check "a second poll makes the identical call, so the fact id is the same" \
  eq "$(wpa_facts 81 --base "$real_base" | tail -n 1)" "$(wpa_decision 81 "$(wpa_url 81 11)" "$(wpa_url 81 10)" "${wpa_day}T10:05:00Z" zmij)"
wpa_seed_labels 83 "[$(wpa_labeled 1 zmij 05)]" "$(wpa_package 83 30 00)"
check "a hand-set line records the decision with the package's URL and the labeled event's time and actor" \
  eq "$(wpa_facts 83 --base "$wpa_labels_base")" "hand-set #83 by zmij $p83
$(wpa_decision 83 "$(wpa_url 83 30)" "$(wpa_url 83 30)" "${wpa_day}T10:05:00Z" zmij)"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 mallory 05 '/approve-plan')"
check "a refuse line records nothing" eq "$(wpa_facts 81 --base "$real_base" | tail -n 1)" \
  "refuse #81 comment 11 by mallory: mallory is not a trusted approver"
wpa_seed 81 "awaiting approval" "$(wpa_package 81 10 00)" "$(wpa_comment 81 11 zmij 05 '/approve-plan')"
wpa_failed() {  # wpa_failed: the watcher over #81 and #83 with the first fact call failing exits 3, its lines printed
  local before rc=0
  before="$(fact_calls)"
  MSW_FAKE_FACT_FAIL="$(( before + 1 ))" python3 -I "$W" 81 83 --base "$real_base" >"$sandbox/wpa-fail.out" 2>"$sandbox/wpa-fail.err" || rc=$?
  cat "$sandbox/wpa-fail.out" "$sandbox/wpa-fail.err"
  eq "$rc" 3 || return 1
  eq "$(fact_since "$before" | wc -l | tr -d ' ')" 2 || return 1
  grep -qF "watch-plan-approvals.py: fact not recorded: #81" "$sandbox/wpa-fail.err" || return 1
  eq "$(cat "$sandbox/wpa-fail.out")" "react #81 comment 11
approve #81 comment 11 by zmij $p81
react #83 comment 31
approve #83 comment 31 by zmij package $(wpa_url 83 30) sha256 $wpa_sha"
}
wpa_seed 83 "awaiting approval" "$(wpa_package 83 30 00)" "$(wpa_comment 83 31 zmij 05 '/approve-plan')"
check "a failing call exits 3 with the lines unchanged, and the later call still runs" wpa_failed

if [ -n "$real_runner" ]; then
  # The real binary records the watcher's decisions on a journal seeded with real lines.
  export MSW_FAKE_FACT_REAL="$real_runner"
  seed_started 88 agent-plan-88 plan 1795996800000000000
  seed_confidence 88 plan 1795996900000000000
  real_fact request --repo mintswarm/mintswarm --issue 88 --kind plan_approval --stage plan \
    --url "$(wpa_url 88 10)" --time "${wpa_day}T10:00:00Z"
  wpa_seed 88 "awaiting approval" "$(wpa_package 88 10 00)" "$(wpa_comment 88 11 zmij 05 '/approve-plan')"
  check "rust: the real decision call succeeds" eq "$(wpa 88 --base "$real_base" >/dev/null 2>&1; echo "rc=$?")" "rc=0"
  check "rust: the journal holds the started run, the confidence, the request, its wait, the decision and the wait span" \
    eq "$(journal_keys | jq -r '.[0]' | tr '\n' ' ')" \
       "mintswarm.stage_run.started mintswarm.confidence.scored mintswarm.decision.requested mintswarm.wait.started mintswarm.decision.taken mintswarm.wait human "
  check "rust: the decision carries its URL, actor, verdict and the judge's confidence fact" \
    eq "$(journal_keys | jq -c 'select(.[0] == "mintswarm.decision.taken") | [.[] | select(test("decision.url|actor|verdict|confidence_fact"))]')" \
       '["mintswarm.actor.kind","mintswarm.actor.id","mintswarm.decision.url","mintswarm.decision.verdict","mintswarm.decision.confidence_fact"]'
  # No started run and no request: the decision goes on the placeholder run, with both gaps.
  seed_confidence 89 plan 1795996900000000000
  wpa_seed 89 "awaiting approval" "$(wpa_package 89 10 00)" "$(wpa_comment 89 11 zmij 05 '/approve-plan')"
  check "rust: without a started run the decision is still recorded" eq "$(wpa 89 --base "$real_base" >/dev/null 2>&1; echo "rc=$?")" "rc=0"
  check "rust: and carries its gaps" \
    eq "$(cat "$fact_journal"/*.jsonl | jq -c '.resourceLogs[]?.scopeLogs[].logRecords[] | select(.eventName == "mintswarm.decision.taken")
          | select(any(.attributes[]; .key == "mintswarm.item.number" and .value.intValue == "89"))
          | [.attributes[] | select(.key == "mintswarm.provenance.gaps") | .value.arrayValue.values[].stringValue]')" \
       '["request_unrecorded","run_unrecorded"]'
  unset MSW_FAKE_FACT_REAL
fi

# --- another repository and a work branch other than master ------------------

# A copy of this directory and project-setup.py whose project-setup.yaml names
# acme/widgets and develop: push.sh, land.py, assign-approvers.py, common.sh and
# watch-plan-approvals.py read the repository and the work branch from it.
dev="$sandbox/dev-tools"
mkdir -p "$dev"
cp -R "$here" "$dev/github"
cp "$here/../project-setup.py" "$dev/project-setup.py"
cat > "$dev/project-setup.yaml" <<'EOF'
project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: develop }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: develop, path: .mintswarm }
  settings: { repo: acme/widgets, ref: develop, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
EOF
check "the copy's project-setup.py prints develop" eq "$(python3 -I "$dev/project-setup.py" work-branch)" develop
check "the copy's project-setup.py prints acme/widgets" eq "$(python3 -I "$dev/project-setup.py" repository)" acme/widgets

dev_common() {  # dev_common: source the copy's common.sh with this shell's MSW_REPO; print the repository and its URL
  ( source "$dev/github/common.sh" && printf '%s %s\n' "$MSW_REPO" "$MSW_REPO_URL" )
}
check "the copy's common.sh acts on the setup's repository" \
  eq "$( (unset MSW_REPO; dev_common) )" "acme/widgets https://github.com/acme/widgets.git"
check "and on it with an empty MSW_REPO" \
  eq "$( (MSW_REPO=''; dev_common) )" "acme/widgets https://github.com/acme/widgets.git"
check "and keeps a non-empty MSW_REPO" eq "$( (MSW_REPO=x/y; dev_common) )" "x/y https://github.com/x/y.git"
dev_common_without_setup() {  # with no setup and MSW_REPO unset, sourcing exits 1 naming the setup file
  local rc=0
  (unset MSW_REPO; dev_common) >"$sandbox/dev-common.out" 2>&1 || rc=$?
  cat "$sandbox/dev-common.out"
  eq "$rc" 1 && grep -qF "MSW_REPO is unset and the repository cannot be read from $dev/github/../project-setup.yaml" \
    "$sandbox/dev-common.out"
}
mv "$dev/project-setup.yaml" "$dev/project-setup.yaml.away"
check "the copy's common.sh exits 1 naming project-setup.yaml when MSW_REPO is unset and the setup is missing" \
  dev_common_without_setup
mv "$dev/project-setup.yaml.away" "$dev/project-setup.yaml"

back="$PWD"
dev_remote="$sandbox/dev-remote.git"
dev_repo="$sandbox/dev-work"
git init -q --bare "$dev_remote"
git init -q -b master "$dev_repo"
cd "$dev_repo"
git config user.name Maintainer
git config user.email maintainer@example.com
printf '* @alice\n/d.txt @dora\n' > CODEOWNERS
git add CODEOWNERS
git commit -q -m base
git checkout -q -b develop
printf 'd\n' > d.txt
git add d.txt
git commit -q -m "develop moves"
git push -q "$dev_remote" master develop
git remote add origin "$dev_remote"
git fetch -q origin
as_bot() {
  env GIT_AUTHOR_NAME="${BOT%%|*}" GIT_AUTHOR_EMAIL="${BOT#*|}" \
      GIT_COMMITTER_NAME="${BOT%%|*}" GIT_COMMITTER_EMAIL="${BOT#*|}" "$@"
}
git checkout -q --no-track -b mintswarm/1-dev refs/remotes/origin/develop
printf 'a\n' > a.txt
git add a.txt
as_bot git commit -q -m "bot commit on develop"
git branch --no-track mintswarm/2-empty refs/remotes/origin/develop

DP="$dev/github/push.sh"
dev_push() { env MSW_TOKEN="$DUMMY" MSW_PUSH_URL="file://$dev_remote" "$DP" "$@"; }
# origin/master..mintswarm/1-dev holds the maintainer's "develop moves", so only a range from develop passes.
check "push.sh with work branch develop pushes a bot branch based on origin/develop" dev_push mintswarm/1-dev
check "the pushed branch is at the local commit" \
  eq "$(git --git-dir="$dev_remote" rev-parse --verify --quiet refs/heads/mintswarm/1-dev)" "$(git rev-parse mintswarm/1-dev)"
check "push.sh refuses to push develop, the work branch" fails_saying "refusing to push develop" dev_push develop
check "push.sh refuses an empty origin/develop.. range" \
  fails_saying "nothing to push: origin/develop..mintswarm/2-empty is empty" dev_push mintswarm/2-empty
dev_develop="$(git rev-parse refs/remotes/origin/develop)"
git update-ref -d refs/remotes/origin/develop
check "push.sh refuses without origin/develop" fails_saying "no refs/remotes/origin/develop: fetch first" dev_push mintswarm/1-dev
git update-ref refs/remotes/origin/develop "$dev_develop"

check "assign-approvers.py owners --branch diffs against origin/develop by default" \
  eq "$(python3 -I "$dev/github/assign-approvers.py" owners --branch mintswarm/1-dev 2>/dev/null)" alice
cd "$back"

DL="$dev/github/land.py"
dev_land_run() {  # dev_land_run N [ARGS...]: the copy's land.py N --sha $(sha_of N) --base $land_base --dry-run ARGS
  local n="$1"; shift
  ( cd "$land_repo" && env MSW_LAND_RETRY_DELAY=0 "$DL" "$n" --sha "$(sha_of "$n")" --base "$land_base" --dry-run "$@" )
}
dev_land() {  # dev_land N: the copy's land.py N --sha $(sha_of N) --issue N --dry-run, its output in dev-land.out
  dev_land_run "$1" --issue "$1" >"$sandbox/dev-land.out" 2>&1
}
dev_gh_repos() {  # dev_gh_repos SINCE: the distinct GH_REPO values of the gh calls after the SINCEth, space-terminated
  tail -n "+$(( $1 + 1 ))" "$MSW_STUB_STATE/gh-env.log" | jq -r '.GH_REPO // "(unset)"' | sort -u | tr '\n' ' '
}
DEV_HEAD='.[0].head.repo.full_name = "acme/widgets"'
fixture 160 ".[0].base.ref = \"develop\" | $DEV_HEAD"
dev_gh_before="$(gh_calls)"
check "land.py with work branch develop passes a PR based on develop (--dry-run)" dev_land 160
check "and runs every gh call with GH_REPO=acme/widgets, the setup's repository" \
  eq "$(dev_gh_repos "$dev_gh_before")" "acme/widgets "
fixture 161 "$DEV_HEAD"
dev_refused() {  # dev_refused TEXT N: the copy's land.py refuses N saying TEXT
  local rc=0
  dev_land "$2" || rc=$?
  cat "$sandbox/dev-land.out"
  eq "$rc" 1 && grep -qF -- "$1" "$sandbox/dev-land.out"
}
check "and refuses one based on master" dev_refused "the PR targets 'master', not develop" 161
fixture 162 ".[0].base.ref = \"develop\" | .[0].mergeable_state = \"dirty\" | $DEV_HEAD"
check "and names develop when the PR conflicts" dev_refused "the PR conflicts with develop" 162
fixture 163 '.[0].base.ref = "develop"'
check "and refuses a head in mintswarm/mintswarm, not the setup's repository" \
  dev_refused "the head branch is in 'mintswarm/mintswarm', not acme/widgets" 163
fixture 164 '.[0].base.ref = "develop" | .[0].head.repo.full_name = "Acme/Widgets"'
check "and passes a head in Acme/Widgets, the same repository in another case (--dry-run)" dev_land 164
dev_land_empty_repo() { ( export MSW_REPO=''; dev_land 160 ) || { cat "$sandbox/dev-land.out"; return 1; }; }
dev_gh_before="$(gh_calls)"
check "with an empty MSW_REPO the copy's land.py acts on the setup's repository (--dry-run)" dev_land_empty_repo
check "and runs gh with GH_REPO=acme/widgets" eq "$(dev_gh_repos "$dev_gh_before")" "acme/widgets "
dev_malformed() {  # dev_malformed COMMAND...: COMMAND with MSW_REPO=not-a-repo exits 2 before any gh or curl call
  local gh_before curl_before rc=0
  gh_before="$(gh_calls)" curl_before="$(curl_calls)"
  ( export MSW_REPO=not-a-repo; "$@" ) >"$sandbox/dev-malformed.out" 2>&1 || rc=$?
  cat "$sandbox/dev-malformed.out"
  eq "$rc" 2 && grep -qF "MSW_REPO must be owner/name, not not-a-repo" "$sandbox/dev-malformed.out" \
    && eq "$(gh_calls)" "$gh_before" && eq "$(curl_calls)" "$curl_before"
}
check "the copy's land.py refuses a malformed MSW_REPO with exit 2 before any gh call" \
  dev_malformed dev_land_run 160 --issue 160
# Glossary mode: the Source: line must cite a comment of the setup's repository, by zmij as admin.
printf '{"zmij": "admin"}' > "$MSW_STUB_STATE/permissions.json"
DEV_GLOSSARY='.base.ref = "develop" | .head.repo.full_name = "acme/widgets"'
glossary_fixture 165 "map($DEV_GLOSSARY | .body |= sub(\"mintswarm/mintswarm\"; \"acme/widgets\"))"
dev_glossary() {  # dev_glossary N: the copy's land.py N --glossary --dry-run passes
  dev_land_run "$1" --glossary >"$sandbox/dev-land.out" 2>&1 || { cat "$sandbox/dev-land.out"; return 1; }
}
check "the copy's land.py --glossary passes a Source: comment of acme/widgets (--dry-run)" dev_glossary 165
glossary_fixture 166 "map($DEV_GLOSSARY)"
dev_glossary_refused() {  # dev_glossary_refused N: the copy's land.py N --glossary --dry-run refuses the Source: line
  local rc=0
  dev_land_run "$1" --glossary >"$sandbox/dev-land.out" 2>&1 || rc=$?
  cat "$sandbox/dev-land.out"
  eq "$rc" 1 && grep -qF "the PR body does not cite exactly one Source: comment of this repository" "$sandbox/dev-land.out"
}
check "and refuses one citing a comment of mintswarm/mintswarm" dev_glossary_refused 166
rm -f "$MSW_STUB_STATE/permissions.json"

# The copy's watcher records its decisions against the setup's repository.
DW="$dev/github/watch-plan-approvals.py"
wpa_seed 197 "awaiting approval" "$(wpa_package 197 10 00)" "$(wpa_comment 197 11 zmij 05 '/approve-plan')"
dev_wpa_repo() {  # dev_wpa_repo: the copy's watcher over #197; the --repo of each fact call it made, space-terminated
  local before rc=0
  before="$(fact_calls)"
  python3 -I "$DW" 197 --base "$real_base" >"$sandbox/dev-wpa.out" 2>&1 || rc=$?
  [ "$rc" = 0 ] || { cat "$sandbox/dev-wpa.out"; return 1; }
  fact_since "$before" | jq -r '.argv | .[index("--repo") + 1]' | tr '\n' ' '
}
check "the copy's watch-plan-approvals.py records fact decision --repo acme/widgets" \
  eq "$( (unset MSW_REPO; dev_wpa_repo) )" "acme/widgets "
check "and with an empty MSW_REPO" eq "$( (export MSW_REPO=''; dev_wpa_repo) )" "acme/widgets "
check "the copy's watch-plan-approvals.py refuses a malformed MSW_REPO with exit 2 before any gh call" \
  dev_malformed python3 -I "$DW" 197 --base "$real_base"

# --- an App rename is a slug edit --------------------------------------------

# Both Apps are renamed: only the slugs in the sandbox configs change, and the keeper's entry in the
# fixture merge.apps, in a new commit of the land repository. No code changes.
rn="$sandbox/rename"
mkdir -p "$rn"
jq '.slug = "acme-bee"' "$MSW_APP_CONFIG" > "$rn/bee-app.json"
jq '.slug = "acme-keeper"' "$keeper_cfg" > "$rn/keeper-app.json"
renamed() { ( export MSW_APP_CONFIG="$rn/bee-app.json" MSW_KEEPER_CONFIG="$rn/keeper-app.json"; "$@" ); }
RN_BOT="acme-bee[bot]|359856778+acme-bee[bot]@users.noreply.github.com"
check "after the rename the derived login and e-mail follow the slug" \
  eq "$(renamed derived msw_bot_login)|$(renamed derived msw_bot_email)" "$RN_BOT"
check "bot-identity.sh install writes the renamed identity" \
  sh -c 'MSW_APP_CONFIG="$1" "$2" install >/dev/null && echo "$(git config --file "$3" user.name)|$(git config --file "$3" user.email)"' \
  sh "$rn/bee-app.json" "$here/bot-identity.sh" "$identity_file"
check "as the derived values" \
  eq "$(git config --file "$identity_file" user.name)|$(git config --file "$identity_file" user.email)" "$RN_BOT"
"$here/bot-identity.sh" install > /dev/null
rn_commit="$(GIT_AUTHOR_NAME='acme-bee[bot]' GIT_AUTHOR_EMAIL='359856778+acme-bee[bot]@users.noreply.github.com' \
  GIT_COMMITTER_NAME='acme-bee[bot]' GIT_COMMITTER_EMAIL='359856778+acme-bee[bot]@users.noreply.github.com' \
  git commit-tree -p refs/remotes/origin/master -m "renamed bot commit" 'refs/remotes/origin/master^{tree}')"
git branch mintswarm/8-rename "$rn_commit"
refuses "push.sh refuses the renamed bot's commit under the old config" \
  env MSW_TOKEN="$DUMMY" MSW_PUSH_URL="$url" "$P" mintswarm/8-rename
check "push.sh pushes the renamed bot's commit with the renamed config" \
  renamed env MSW_TOKEN="$DUMMY" MSW_PUSH_URL="$url" "$P" mintswarm/8-rename
refuses "and refuses a commit by the old login with it" renamed env MSW_TOKEN="$DUMMY" MSW_PUSH_URL="$url" "$P" mintswarm/2-y
rn_base="$(land_apps '[acme-keeper]')"
fixture 154 . . '[true, true, true]' '.[0].user.login = "acme-keeper[bot]"'
check "land.py refuses the renamed keeper at a base whose merge.apps still names the old one" \
  renamed refused_land "names the App 'acme-keeper', which is not in tracker.actions.merge.apps" 154
check "and passes with --base the commit that renames it in merge.apps, reading the renamed keeper's steer (--dry-run)" \
  renamed at_base "$rn_base" land 154 --sha "$(sha_of 154)" --dry-run
seed 18 '{"assignees": ["alice"], "events": [{"event": "assigned", "actor": {"login": "acme-bee[bot]"}, "assignee": {"login": "alice"}}]}'
check "assign-approvers.py releases what the renamed bot assigned, and only with the renamed config" \
  eq "$(aa release 18 plan --dry-run 2>/dev/null)|$(renamed aa release 18 plan --dry-run 2>/dev/null)" "nothing to release|alice"
wpa_seed 87 "awaiting approval" \
  "$(wpa_comment 87 10 'acme-bee[bot]' 00 "$(printf '<!-- mintswarm: plan approval package -->\nPlan sha256: %s\nPlease approve.' "$wpa_sha")" 00 Bot)" \
  "$(wpa_comment 87 11 zmij 05 '/approve-plan')"
check "watch-plan-approvals.py takes the renamed bot's package as current only with the renamed config" \
  eq "$(wpa_lines 87 --base "$real_base" | tail -n 1)|$(renamed wpa_lines 87 --base "$real_base" | tail -n 1)" \
     "refuse #87 comment 11 by zmij: #87 has no current approval package|approve #87 comment 11 by zmij package $(wpa_url 87 10) sha256 $wpa_sha"

# --- publish.sh: the one artefact publisher ----------------------------------

# A fake runner that logs its argv and whether MSW_TOKEN is set, one JSON line per call, and
# answers as MSW_FAKE_PUBLISH says: a binding line (bind), a read-back mismatch (mismatch: exit 1,
# nothing on stdout) or the pipeline state's URL (url).
pub="$sandbox/publish"
mkdir -p "$pub/rel"
cat > "$pub/fake-runner" <<'FAKE'
#!/usr/bin/env bash
token=false
[ -z "${MSW_TOKEN:-}" ] || token=true
printf '%s\n' "$@" | jq -R . | jq -cs --argjson token "$token" '{argv: ., token: $token}' >> "$MSW_FAKE_PUBLISH_LOG"
case "${MSW_FAKE_PUBLISH:-bind}" in
  bind) printf '%s\n' "plan 0123abcd 3 https://github.com/acme/widgets/issues/7/artifacts/3" ;;
  url) printf '%s\n' "https://github.com/acme/widgets/issues/7/artifacts/1" ;;
  mismatch) printf '%s\n' "artefact: artefact 3 reads back with another canonical sha256" >&2; exit 1 ;;
esac
FAKE
chmod +x "$pub/fake-runner"
printf 'x\n' > "$pub/plan.md"
printf '{}\n' > "$pub/plan.result.json"
export MSW_FAKE_PUBLISH_LOG="$pub/argv.log"
: > "$MSW_FAKE_PUBLISH_LOG"
publish() { env MSW_RUST_BIN="$pub/fake-runner" MSW_REPO=acme/widgets "$here/publish.sh" "$@"; }
pub_calls() { wc -l < "$MSW_FAKE_PUBLISH_LOG" | tr -d ' '; }
pub_last() { tail -n 1 "$MSW_FAKE_PUBLISH_LOG" | jq -c "$1"; }

check "publish.sh passes --result through and prints the runner's binding line unchanged" \
  eq "$(MSW_TOKEN="$DUMMY" publish --issue 7 --result "$pub/plan.result.json")" \
     "plan 0123abcd 3 https://github.com/acme/widgets/issues/7/artifacts/3"
check "with the runner's tool artefact publish arguments and the token in its environment" \
  eq "$(pub_last .)" \
     "$(jq -cn --arg r "$pub/plan.result.json" '{argv: ["tool", "artefact", "publish", "--repo", "acme/widgets", "--issue", "7", "--result", $r], token: true}')"
check "publish.sh makes a relative path absolute" \
  eq "$(cd "$pub" && MSW_TOKEN="$DUMMY" publish --issue 7 --kind decision --file plan.md >/dev/null && pub_last '.argv[5:]')" \
     "$(jq -cn --arg f "$pub/plan.md" '["--issue", "7", "--kind", "decision", "--file", $f]')"
check "publish.sh --state runs tool artefact state and prints its URL" \
  eq "$(MSW_FAKE_PUBLISH=url MSW_TOKEN="$DUMMY" publish --issue 7 --state "$pub/plan.md")|$(pub_last '.argv[2]')" \
     "https://github.com/acme/widgets/issues/7/artifacts/1|\"state\""
pub_mismatch() {
  local out rc=0
  out="$(MSW_FAKE_PUBLISH=mismatch MSW_TOKEN="$DUMMY" publish --issue 7 --result "$pub/plan.result.json" 2>/dev/null)" || rc=$?
  [ "$rc" = 1 ] && [ -z "$out" ]
}
check "publish.sh passes a read-back mismatch through: exit 1 and nothing on stdout" pub_mismatch
pub_refused() {  # every bad command line exits 2 without starting the runner or minting a token
  local before gh_before curl_before args rc
  before="$(pub_calls)" gh_before="$(gh_calls)" curl_before="$(curl_calls)"
  for args in "" "--issue 7" "--issue 0 --result $pub/plan.result.json" "--issue 7a --result $pub/plan.result.json" \
    "--issue 7 --file $pub/plan.md" "--issue 7 --kind plan" "--issue 7 --result $pub/plan.result.json --kind plan" \
    "--issue 7 --result $pub/plan.result.json --state $pub/plan.md" "--issue 7 --name Plan --file $pub/plan.md" \
    "--issue 7 --issue 8 --result $pub/plan.result.json" "--issue 7 --result"; do
    rc=0
    # shellcheck disable=SC2086  # the cases are word lists
    publish $args >/dev/null 2>&1 || rc=$?
    [ "$rc" = 2 ] || { printf '      %s exited %s\n' "$args" "$rc"; return 1; }
  done
  [ "$(pub_calls)" = "$before" ] && [ "$(gh_calls)" = "$gh_before" ] && [ "$(curl_calls)" = "$curl_before" ]
}
check "publish.sh refuses bad arguments with exit 2 before the runner or a mint" pub_refused

# Without MSW_RUST_BIN, publish.sh runs runner-at-base.sh from the repository root: a copy of
# this directory in a tree whose runner-at-base.sh is a stub that logs its directory and argv,
# mints a token for `--server ... token` and prints a binding line for the tool.
pub_tree="$pub/tree"
mkdir -p "$pub_tree/.mintswarm/dogfood/github"
cp "$here/publish.sh" "$here/common.sh" "$pub_tree/.mintswarm/dogfood/github/"
printf '%s\n' 'print("develop")' > "$pub_tree/.mintswarm/dogfood/project-setup.py"
cat > "$pub_tree/.mintswarm/dogfood/runner-at-base.sh" <<'FAKE'
#!/usr/bin/env bash
token=false
[ -z "${MSW_TOKEN:-}" ] || token=true
printf '%s\n' "$@" | jq -R . | jq -cs --arg pwd "$PWD" --argjson token "$token" \
  '{pwd: $pwd, argv: ., token: $token}' >> "$MSW_FAKE_PUBLISH_LOG"
case " $* " in
  *" --server "*) printf '%s\n' ghs_MintedByTheStub ;;
  *) printf '%s\n' "plan 0123abcd 3 https://github.com/acme/widgets/issues/7/artifacts/3" ;;
esac
FAKE
pub_at_base() {
  local out before
  before="$(pub_calls)"
  out="$(cd "$pub" && env -u MSW_RUST_BIN -u MSW_TOKEN MSW_REPO=acme/widgets \
    "$pub_tree/.mintswarm/dogfood/github/publish.sh" --issue 7 --result plan.result.json)" || return 1
  eq "$out" "plan 0123abcd 3 https://github.com/acme/widgets/issues/7/artifacts/3" || return 1
  eq "$(($(pub_calls) - before))" 2 || return 1
  eq "$(tail -n 2 "$MSW_FAKE_PUBLISH_LOG" | jq -cs --arg top "$pub_tree" 'map(.pwd == $top) | all')" true || return 1
  eq "$(tail -n 2 "$MSW_FAKE_PUBLISH_LOG" | head -n 1 | jq -c '[.argv[0:4], .token]')" \
     '[["--server","--head","origin/develop","token"],false]' || return 1
  eq "$(tail -n 1 "$MSW_FAKE_PUBLISH_LOG" | jq -c '.argv[0:4] + [.argv[-1], .token]')" \
     "$(jq -cn --arg r "$pub/plan.result.json" '["--head","origin/develop","artefact","publish",$r,true]')"
}
check "without MSW_RUST_BIN publish.sh mints and runs runner-at-base.sh from the repository root" pub_at_base

# The session procedure requires the helper for every artefact.
check "README.md requires every artefact the session publishes to go through publish.sh" \
  present "Every artefact the session publishes goes through \`.mintswarm/dogfood/github/publish.sh\`; nothing else creates or updates an artefact" \
  "$here/README.md"

# No publisher names an artefact by a retired literal. The names are built from parts, so this
# file never matches its own check.
retired=("Hand""off" "Pipe""line state" "Address"" round" "Review"" round" "Plan"" assessment" \
  "Plan"" approval decision" "Plan"" widened" "Landing"" assessment" "Landing"" record" \
  "Decomposition"" assessment")
retired_alt="$(IFS='|'; printf '%s' "${retired[*]}")"
repo_top="$(cd "$here/../../.." && pwd)"
publish_calls_name_nothing() {  # (a): no publish call passes --name or a quoted retired name
  local f hits=0
  for f in "$repo_top"/.claude/skills/*/*.sh "$here"/*.sh; do
    [ -f "$f" ] && [ "$f" != "$here/selftest.sh" ] || continue
    if grep -nE 'msw_publish|publish\.sh|artefact publish' "$f" | grep -vE '^[0-9]+:[[:space:]]*#' \
      | grep -E -e '--name' -e "[\"'](${retired_alt})"; then
      printf '      in %s\n' "$f"; hits=1
    fi
  done
  [ "$hits" = 0 ]
}
selectors_compare_no_literal() {  # (b): no jq artefact selector compares a name with a literal
  local f hits=0 found
  for f in "$repo_top"/.claude/skills/*/*.sh "$here"/*.sh; do
    [ -f "$f" ] && [ "$f" != "$here/selftest.sh" ] || continue
    found="$(grep -nE '\.name (==|!=) *\\?"|\.name \| test\( *\\?"' "$f" || true)"
    if [ -n "$found" ]; then printf '%s\n      in %s\n' "$found" "$f"; hits=1; fi
  done
  [ "$hits" = 0 ]
}
runner_writes_artefacts_once() {  # (c): crates/runner/src, outside tests
  local f hits=0 found
  while IFS= read -r f; do
    found="$(awk '/^[[:space:]]*#\[cfg\(test\)\]/ { exit } { print FILENAME ":" FNR ": " $0 }' "$f")"
    if [ "${f#"$repo_top"/}" != crates/runner/src/tool/artefact.rs ] \
      && printf '%s\n' "$found" | grep -E '\b(create_artifact|create_or_update_artifact|update_artifact)\b'; then
      hits=1
    fi
    if printf '%s\n' "$found" | grep -E "\"(${retired_alt})" \
      | grep -vE '^[^:]*/tool/artefact\.rs:[0-9]+: pub const PIPELINE_STATE: &str = '; then
      hits=1
    fi
  done < <(find "$repo_top/crates/runner/src" -name '*.rs' -not -path '*/tests/*' | LC_ALL=C sort)
  [ "$hits" = 0 ]
}
if [ -d "$repo_top/crates/runner/src" ] && [ -d "$repo_top/.claude/skills" ]; then
  check "no publish call in the skills or this directory passes --name or a retired artefact name" publish_calls_name_nothing
  check "no jq artefact selector compares a name with a literal" selectors_compare_no_literal
  check "only tool/artefact.rs writes artefacts in crates/runner, and only PIPELINE_STATE names one literally" \
    runner_writes_artefacts_once
else
  skip "the literal-name checks need crates/runner/src and .claude/skills"
fi

# --- artefact-lookups.py and the scripts' artefact options ------------------------
#
# Artefacts are located by number only. artefact-lookups.py scans every tracked file of this
# repository; planted repositories show it finds a URL parse and a name match, skips test fixtures
# and Rust #[cfg(test)] items, and refuses an unclosed one. The planted texts are written here, in a
# selftest, which the scanner does not read.

AL="$here/artefact-lookups.py"
al() { python3 -I "$AL" "$@"; }
check "artefact-lookups.py compiles" \
  python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
  "$AL" "$sandbox/artefact-lookups.pyc"
al_repo_clean() {  # the tracked files of this repository: no hit, no stale allowlist entry, exit 0
  local rc=0
  al --root "$repo_top" >"$sandbox/al.out" 2>&1 || rc=$?
  cat "$sandbox/al.out"
  eq "$rc" 0 && ! grep -q 'stale allowlist entry' "$sandbox/al.out"
}
if git -C "$repo_top" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  check "artefact-lookups.py finds no artefact lookup by URL or name in the tracked files" al_repo_clean
else
  skip "artefact-lookups.py over the repository: not a git checkout"
fi
check "artefact-lookups.py with an unknown argument exits 2" exits_2 al --nope
check "artefact-lookups.py outside a git repository exits 2" exits_2 al --root "$sandbox/no-such-repo"

planted="$sandbox/planted-lookups"
mkdir -p "$planted/tests" "$planted/crates/runner/src/tool"
git -C "$planted" init -q
cat >"$planted/parse.py" <<'PY'
import re
number = re.search(r"/artifacts/(\d+)", url).group(1)
PY
cp "$planted/parse.py" "$planted/tests/parse.py"
cat >"$planted/find.sh" <<'SH'
gh api "repos/o/r/issues/1/artifacts?per_page=100" --jq '.[] | select(.name == "Plan 1 r1") | .number'
SH
cat >"$planted/lib.rs" <<'RS'
#[cfg(test)] mod x;
#[cfg(test)]
mod tests {
    fn number(url: &str) -> Option<&str> {
        url.split_once("artifacts/").map(|(_, n)| n)
    }
}
pub fn number(url: &str) -> Option<&str> {
    url.split_once("artifacts/").map(|(_, n)| n)
}
RS
cat >"$planted/chars.rs" <<'RS'
#[cfg(test)] const C: char = '{';
pub fn number(url: &str) -> &str {
    url.rsplit_once("artifacts/").map_or(url, |(_, n)| n)
}
RS
cat >"$planted/clean.py" <<'PY'
url = f"https://github.com/{repo}/issues/{issue}/artifacts/{number}"
PY
cat >"$planted/crates/runner/src/tool/artefact.rs" <<'RS'
fn find(listed: &[Summary], wanted: &str, client: &Client) -> Option<u64> {
    let listed = client.list_artifacts(token, issue);
    let named = listed.iter().find(|summary| summary.name == wanted);
    let number = url.strip_prefix("https://github.com/o/r/issues/1/artifacts/");
    named.map(|summary| summary.number)
}
RS
git -C "$planted" add parse.py tests/parse.py find.sh lib.rs chars.rs clean.py crates/runner/src/tool/artefact.rs
al_planted() {  # one url-number hit in each of parse.py, lib.rs, chars.rs and artefact.rs, one name-lookup in find.sh
  local rc=0
  al --root "$planted" >"$sandbox/al.out" 2>&1 || rc=$?
  cat "$sandbox/al.out"
  eq "$rc" 1 || return 1
  eq "$(sed -nE 's/^([^:]+):[0-9]+: ([a-z-]+): .*/\1 \2/p' "$sandbox/al.out" | LC_ALL=C sort | tr '\n' '|')" \
    "chars.rs url-number|crates/runner/src/tool/artefact.rs url-number|find.sh name-lookup|lib.rs url-number|parse.py url-number|"
}
check "artefact-lookups.py finds a planted URL parse and name match, skipping tests/ and #[cfg(test)] items" al_planted
check "artefact-lookups.py reports the line of the production split after a #[cfg(test)] module" \
  present "lib.rs:9: url-number: " "$sandbox/al.out"

unclosed="$sandbox/planted-unclosed"
mkdir -p "$unclosed"
git -C "$unclosed" init -q
printf '#[cfg(test)] mod x {\n    fn f() {}\n' >"$unclosed/open.rs"
git -C "$unclosed" add open.rs
al_unclosed() {  # exit 2, naming the attribute's line
  local rc=0
  al --root "$unclosed" >"$sandbox/al.out" 2>&1 || rc=$?
  cat "$sandbox/al.out"
  eq "$rc" 2 && eq "$(cat "$sandbox/al.out")" "open.rs:1: cfg-test item not closed"
}
check "artefact-lookups.py refuses an unclosed #[cfg(test)] item with exit 2" al_unclosed

# The gaps of #1604: a #[cfg(test)] match arm ends at its comma, each strip of the text up to
# artifacts/ is a url-number hit, and a bare `name` compared in a file that lists artefacts is a
# name-lookup hit. One file per form, so the sorted hit list shows each one.
gaps="$sandbox/planted-gaps"
mkdir -p "$gaps"
git -C "$gaps" init -q
cat >"$gaps/arms.rs" <<'RS'
pub fn number(kind: Kind, url: &str) -> Option<&str> {
    match kind {
        #[cfg(test)]
        Kind::Test => None,
        Kind::Live => url.split_once("artifacts/").map(|(_, n)| n),
    }
}
RS
cat >"$gaps/strip-sed.sh" <<'SH'
number=$(printf '%s' "$url" | sed 's|.*/artifacts/||')
SH
cat >"$gaps/strip-awk.sh" <<'SH'
number=$(printf '%s' "$url" | awk -F'/artifacts/' '{print $2}')
SH
cat >"$gaps/strip-replace.py" <<'PY'
number = url.replace("https://github.com/o/r/issues/1/artifacts/", "")
PY
cat >"$gaps/strip-index.py" <<'PY'
number = url[url.index("/artifacts/") + 11:]
PY
cat >"$gaps/strip-trim.rs" <<'RS'
pub fn number(url: &str) -> &str {
    url.trim_start_matches("https://github.com/o/r/issues/1/artifacts/")
}
RS
cat >"$gaps/strip-rindex.py" <<'PY'
number = url[url.rindex("/artifacts/") + 11:]
PY
cat >"$gaps/strip-rfind.py" <<'PY'
number = url[url.rfind("/artifacts/") + 11:]
PY
cat >"$gaps/strip-indexof.ts" <<'TS'
const number = url.slice(url.indexOf("/artifacts/") + 11);
TS
cat >"$gaps/strip-lastindexof.ts" <<'TS'
const number = url.slice(url.lastIndexOf("/artifacts/") + 11);
TS
cat >"$gaps/strip-replaceall.ts" <<'TS'
const number = url.replaceAll("https://github.com/o/r/issues/1/artifacts/", "");
TS
cat >"$gaps/byname.rs" <<'RS'
pub fn find(client: &Client, name: &str) -> Option<u64> {
    for item in client.list_artifacts(token, issue) {
        let item_name = item.name.as_str();
        if item_name == name {
            return Some(item.number);
        }
    }
    None
}
RS
cat >"$gaps/reversed.py" <<'PY'
listing = gh(f"repos/o/r/issues/{issue}/artifacts?per_page=100")
for item in listing:
    name = item["title"]
    if name != wanted:
        continue
for filename in files:
    if filename == wanted:
        pass
if __name__ == "__main__":
    main()
PY
cat >"$gaps/fstr.py" <<'PY'
number = url.replace(f"{base}/artifacts/", "")
PY
cat >"$gaps/concat.py" <<'PY'
number = url.replace(prefix + "/artifacts/", "")
PY
cat >"$gaps/strip-format.rs" <<'RS'
pub fn number(url: &str, base: &str) -> String {
    url.replace(&format!("{base}/artifacts/"), "")
}
RS
cat >"$gaps/strip-template.js" <<'JS'
const number = url.replace(`${base}/artifacts/`, ``);
JS
cat >"$gaps/build.py" <<'PY'
link = url.replace("/pull/", "/artifacts/")
PY
cat >"$gaps/build.sh" <<'SH'
gh api "repos/o/r/issues/$issue/artifacts?per_page=100" --jq '.[].number' | sed "s|^|https://github.com/o/r/issues/$issue/artifacts/|"
SH
git -C "$gaps" add arms.rs strip-sed.sh strip-awk.sh strip-replace.py strip-index.py strip-trim.rs strip-rindex.py \
  strip-rfind.py strip-indexof.ts strip-lastindexof.ts strip-replaceall.ts byname.rs reversed.py fstr.py concat.py \
  strip-format.rs strip-template.js build.py build.sh
al_gaps() {  # one url-number hit per strip form and in arms.rs, one name-lookup in byname.rs and reversed.py
  local rc=0
  al --root "$gaps" >"$sandbox/al.out" 2>&1 || rc=$?
  cat "$sandbox/al.out"
  eq "$rc" 1 || return 1
  eq "$(sed -nE 's/^([^:]+):[0-9]+: ([a-z-]+): .*/\1 \2/p' "$sandbox/al.out" | LC_ALL=C sort | tr '\n' '|')" \
    "arms.rs url-number|byname.rs name-lookup|concat.py url-number|fstr.py url-number|reversed.py name-lookup|strip-awk.sh url-number|strip-format.rs url-number|strip-index.py url-number|strip-indexof.ts url-number|strip-lastindexof.ts url-number|strip-replace.py url-number|strip-replaceall.ts url-number|strip-rfind.py url-number|strip-rindex.py url-number|strip-sed.sh url-number|strip-template.js url-number|strip-trim.rs url-number|"
}
check "artefact-lookups.py finds a comma-ended #[cfg(test)] arm, each URL strip and a bare name comparison" al_gaps
check "artefact-lookups.py reports the production arm after a #[cfg(test)] match arm" \
  present "arms.rs:5: url-number: " "$sandbox/al.out"

# The options each script criterion 1 of #867 names accepts, read from the script itself: its
# docstring's usage lines, any USAGE constant, its add_argument calls and its own option tables
# (ARGS, REQUIRED, OPTIONAL, ASSESSMENT); never an argument list it builds for another tool. None
# takes an artefact URL or name, and an artefact option takes a number N.
script_options_ok() {  # script_options_ok SCRIPT...: prints each offending option
  python3 -I - "$@" <<'PY'
import ast
import re
import sys

OPTION = re.compile(r"(--[a-z][a-z0-9-]*)(?:[ =]+([A-Za-z/_<>.-]+))?")
TABLES = {"ARGS", "REQUIRED", "OPTIONAL", "ASSESSMENT"}
BAD = re.compile(r"--(?:[a-z0-9-]+-)?(?:url|artifact|name)$")
found = 0
for path in sys.argv[1:]:
    tree = ast.parse(open(path, encoding="utf-8").read())
    seen = []  # (option, value or None)
    doc = ast.get_docstring(tree, clean=False) or ""
    usage, started = [], False
    for line in doc.splitlines()[1:]:
        if line.startswith("    "):
            usage.append(line)
            started = True
        elif started and line.strip():
            break
    texts = usage[:]
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
            if name == "USAGE" and isinstance(node.value, ast.Constant) and isinstance(node.value.value, str):
                texts.append(node.value.value)
            elif name in TABLES and isinstance(node.value, (ast.Tuple, ast.List)):
                seen += [(e.value, None) for e in node.value.elts if isinstance(e, ast.Constant) and isinstance(e.value, str)]
    for text in texts:
        seen += [(m.group(1), m.group(2)) for m in OPTION.finditer(text)]
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and getattr(node.func, "attr", None) == "add_argument":
            kinds = {k.arg: k.value for k in node.keywords}
            typed = isinstance(kinds.get("type"), ast.Name) and kinds["type"].id == "int"
            for arg in node.args:
                if isinstance(arg, ast.Constant) and isinstance(arg.value, str) and arg.value.startswith("--"):
                    seen.append((arg.value, "N" if typed else "TEXT"))
    for option, value in seen:
        if BAD.search(option) or (option.endswith("-artefact") and value not in (None, "N")):
            print(f"{path}: {option} {value or ''}".rstrip())
            found = 1
sys.exit(found)
PY
}
criterion_scripts=(github/watch-plan-approvals.py github/reclassify.py plan-approval/decision.py plan-approval/floor.py
  landing/decision.py landing/floor.py decomposition-approval/floor.py)
check "none of the seven scripts accepts an artefact URL or name, and an artefact option takes a number" \
  script_options_ok "${criterion_scripts[@]/#/$here/../}"
check "watch-plan-approvals.py's options alone pass the check" script_options_ok "$here/watch-plan-approvals.py"
printf 'import argparse\n\np = argparse.ArgumentParser()\np.add_argument("--analysis-url")\n' >"$sandbox/url-option.py"
check "a script whose add_argument takes --analysis-url fails the check" \
  fails_saying "--analysis-url" script_options_ok "$sandbox/url-option.py"

# The session procedure passes numbers to these scripts: no artefact URL argument to reclassify or
# plan-decision, and step 5.1's reclassify split takes the analysis artefact's number.
# A README that cannot be read (grep exit 2) fails the check too.
readme_passes_numbers() {  # readme_passes_numbers [README]: README.md by default
  local readme="${1:-$here/README.md}" found="" part rc
  rc=0; part="$(grep -nE -e '--analysis-url' -e '--assessment-artifact' -- "$readme")" || rc=$?
  [ "$rc" -le 1 ] || { printf 'cannot read %s\n' "$readme"; return 2; }
  found="$part"
  rc=0; part="$(grep -nE '(reclassify|plan-decision)[^|]*html_url' -- "$readme")" || rc=$?
  [ "$rc" -le 1 ] || { printf 'cannot read %s\n' "$readme"; return 2; }
  found="$found$part"
  [ -z "$found" ] || { printf '%s\n' "$found"; return 1; }
  rc=0; grep -qE 'reclassify split <issue> .*--analysis-artefact <number' -- "$readme" || rc=$?
  [ "$rc" -le 1 ] || { printf 'cannot read %s\n' "$readme"; return 2; }
  [ "$rc" -eq 0 ]
}
check "README.md passes artefact numbers, not URLs, to reclassify and plan-decision" readme_passes_numbers
check "the README check fails on a missing README" \
  fails_saying "cannot read" readme_passes_numbers "$sandbox/no-such-README.md"
if [ "$(id -u)" != 0 ]; then
  cp "$here/README.md" "$sandbox/unreadable-README.md"
  chmod 000 "$sandbox/unreadable-README.md"
  check "the README check fails on an unreadable README" \
    fails_saying "cannot read" readme_passes_numbers "$sandbox/unreadable-README.md"
  chmod 600 "$sandbox/unreadable-README.md"
else
  skip "the README check on an unreadable README: chmod 000 does not deny reading to root"
fi

# --- summary -----------------------------------------------------------------

check "every curl call starts with -q, so ~/.curlrc is ignored" \
  eq "$(jq -r 'select(.cmd == "curl") | .argv[0]' "$argv_log" | sort -u)" "-q"
check "TMPDIR is empty at the end" tmp_empty
printf '\n%d passed, %d failed\n' "$passed" "$failed"
if [ "$failed" -eq 0 ]; then exit 0; fi
exit 1
