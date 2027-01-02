#!/usr/bin/env bash
# Create a GitHub App from its manifest, record its bot user id, rotate an App's
# private key, or write the envoy's config for its existing App.
#
#   store-credentials.sh create ROLE MANIFEST
#   store-credentials.sh create ROLE --manifests DIR
#       Run the whole manifest flow for the App of ROLE (bee, keeper or envoy;
#       see README.md, Roles) that MANIFEST (a JSON file, see manifests/)
#       describes. ROLE picks the profile in common.sh (msw_app_profile): the
#       role's own config file. The key's service and label are derived from
#       the manifest's name, which GitHub must return as the slug:
#       <slug>-private-key and "<slug> GitHub App private key".
#       With --manifests, the manifest is DIR/ROLE.json, in a directory the
#       adopting project chooses. Its url must be https://github.com/OWNER/NAME
#       (OWNER/NAME as MSW_REPO takes it), or nothing is shown. OWNER is the
#       organisation, compared with GitHub's answer ignoring case, and the
#       role's config is ~/.config/mintswarm/OWNER/NAME/ROLE-app.json, as the
#       url spells it, whatever MSW_APP_CONFIG, MSW_KEEPER_CONFIG or
#       MSW_ENVOY_CONFIG say, so mintswarm's own configs are untouched. The
#       output then ends with a use: line naming MSW_REPO and the role's config
#       variable for the shell scripts, and --repo OWNER/NAME for
#       mintswarm-server and the runner tools.
#       Every step prints its report (done, waiting or failed; a failure
#       names the reason, what exists on GitHub and here, and the next safe
#       action), from the step-report model mintswarm-server setup apps
#       renders too: mintswarm-server setup app-report STEP STATE prints it.
#       That binary is $MSW_SERVER_BIN, else $MSW_BIN_DIR/mintswarm-server
#       (refused when it is not an executable file), else mintswarm-server
#       built at origin/<work branch> by runner-at-base.sh --server, run from
#       the repository root. Done and waiting reports go to stdout, failed ones
#       to stderr. The first report, manifest, comes before the page for every
#       role: a reporter that cannot run there stops create with exit 2 and one
#       line naming it.
#       The role, the config path and MSW_MANIFEST_TIMEOUT are refused with
#       their own lines: the role's config must not exist yet and must not be
#       another role's, and MSW_MANIFEST_TIMEOUT (seconds, default 600) must be
#       valid. Before anything is shown it then checks the manifest with
#       mintswarm-server setup app-fields manifest, the Rust check (a name of at
#       most 34 letters, digits and -, absolute URLs, public false, redirect_url
#       http://127.0.0.1:PORT/ with PORT from 1024 to 65535; manifest invalid,
#       exit 2, names each field as that check gives it), for the bee
#       and the keeper that a key store is available, and, with GET
#       /apps/NAME and no credential, that no public App holds the name (name
#       taken, exit 2; a private App cannot be seen). It then writes
#       ~/.config/mintswarm/create-NAME.html (removed on exit), which posts the
#       manifest to GitHub with a random state, and starts manifest-listener.py
#       on 127.0.0.1:PORT; the port is checked first (manifest-listener.py
#       --check-port), before the page is shown, and a port it cannot bind
#       (exit 3) is page not-served, exit 2, with nothing created. The
#       envoy's permissions report says only its key-less config is stored. Once the listener says it is
#       listening, open the page it names in a browser signed in as an owner of
#       the organisation. The
#       listener takes the first redirect whose state matches and hands the code over on a pipe; curl
#       exchanges it, once, for the App's credentials, reading the URL from its
#       stdin (-K -): a code is never sent again, and a 404 (conversion spent),
#       another status (refused) or no answer (unreachable) stores nothing. The
#       App must come back with the manifest's name as slug and the
#       organisation as owner, or nothing is stored. An App GitHub created but
#       whose credentials were not stored is deleted at its settings page and
#       created again, as each failed report's next step says. For the bee and the
#       keeper, the private key goes
#       first to the App's own key-store item (key-store.sh put:
#       $MSW_KEY_STORE, or the first available), without per-use
#       confirmation. Then the App's bot user id is looked up as bot-id does,
#       and then the public identifiers are written to the role's config, with
#       key_confirm none and the id as bot_user_id. When the lookup fails, the
#       config is written without bot_user_id, create reports bot-user
#       not-found with the bot-id command to run next, and still exits 0, since
#       the key and the config are stored and usable. Permissions or events
#       GitHub created other than the manifest's are reported as permissions
#       differ, naming each as setup app-fields differences compares them from
#       the answer's permissions and events alone, or as permissions
#       uncompared when the answer lists them in another shape; create still
#       exits 0. A stop after the page
#       prints the current step's stopped report. The client secret and webhook secret are
#       discarded. For the envoy, no key store is checked or touched and no bot
#       user is looked up: the private key, client secret and webhook secret
#       are discarded unread (the key stays registered on the App, held by
#       nobody), the config gets app_id, slug and client_id only,
#       as envoy writes it, and create prints the steps that follow (enabling
#       Device Flow, installing the App). When that config cannot be written,
#       its settings write-failed report names the envoy command that writes it
#       for the App it made.
#   store-credentials.sh bot-id
#       Record the bot user id of the App whose config $MSW_APP_CONFIG names
#       (default ~/.config/mintswarm/bee-app.json) as bot_user_id in that
#       config, changing nothing else. The id is read from the public
#       https://api.github.com/users/<slug>%5Bbot%5D, with no credential, and
#       kept only when the answer's type is Bot, its login <slug>[bot] and its
#       id all digits; otherwise nothing is stored. The bot's noreply e-mail
#       is derived from it (common.sh, msw_bot_email).
#   store-credentials.sh rotate PEM_PATH [--keep]
#       Store a private key downloaded from the App's settings under the same
#       service and account, for the App whose config $MSW_APP_CONFIG names
#       (default ~/.config/mintswarm/bee-app.json), in $MSW_KEY_STORE when set
#       and otherwise in the key store recorded there; update key_fingerprint,
#       key_store and key_confirm (none) and delete the downloaded file unless
#       --keep. The service is the config's keychain_service, and the label
#       is derived from the config's slug. The key is stored without per-use
#       confirmation; a config whose key_confirm is neither none nor absent is
#       refused, storing nothing.
#       Moving to another key store leaves the old item where it is.
#   store-credentials.sh envoy SLUG [--app-id ID] [--client-id ID]
#       Write the envoy's config ($MSW_ENVOY_CONFIG, default
#       ~/.config/mintswarm/envoy-app.json; common.sh, msw_app_profile envoy)
#       for the existing App SLUG, the user-facing sign-in App. A missing slug,
#       an unknown option and a repeated or valueless option exit 2. Before any
#       request it refuses a slug outside [A-Za-z0-9-]+, an --app-id outside
#       [1-9][0-9]* or longer than 15 digits, a --client-id outside
#       [A-Za-z0-9][A-Za-z0-9._-]*, a config path with a .. component, the
#       bee's or the keeper's config, and an existing config. It then reads
#       GitHub's public record of the App, https://api.github.com/apps/SLUG,
#       with no credential. A record that is an object with SLUG as its slug,
#       a usable numeric id and a usable client_id gives the values, and a
#       given --app-id or --client-id that differs from it is refused. Any
#       other answer, the 404 a private App gives among them, needs both
#       --app-id and --client-id, copied from the App's settings page; without
#       them it exits 1 naming the missing ones. Nothing is written on any
#       refusal, and no key store is touched: the envoy has no key.
#
# The code passes only through a pipe, a shell variable and curl's stdin; it is
# never in argv, a file or the output. The key passes only through shell
# variables and pipes: it reaches key-store.sh on stdin, never in argv, a
# temporary file or a here-string, and is read back to compare fingerprints.
# curl runs with -q first, so ~/.curlrc cannot trace the conversion response.
# An App's config holds no secret: app_id, slug, client_id, keychain_service
# (the key's service name in every key store), key_store, key_fingerprint,
# bot_user_id (the number in the bot's noreply e-mail), key_confirm (always
# none: no App's key needs per-use confirmation; a config without it means
# none). The envoy's config holds only app_id, slug and client_id.
set -euo pipefail

# shellcheck source=common.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

umask 077

usage() {
  printf '%s\n' "usage: store-credentials.sh create ROLE MANIFEST | create ROLE --manifests DIR | bot-id | rotate PEM_PATH [--keep] | envoy SLUG [--app-id ID] [--client-id ID]" >&2
  exit 2
}

check_word() {  # check_word WHAT VALUE: VALUE must be a plain word
  case "$2" in
    ''|*[!A-Za-z0-9._-]*) msw_die "unexpected $1: '$2'" ;;
  esac
}

key_label() { printf '%s GitHub App private key\n' "$1"; }  # key_label SLUG

BOT_USER_ID=""
LOOKUP_ERROR=""
lookup_bot_id() {  # lookup_bot_id SLUG: BOT_USER_ID from GitHub's public answer for SLUG[bot], or 1 with LOOKUP_ERROR
  local slug="$1" answer id
  BOT_USER_ID=""
  LOOKUP_ERROR=""
  check_word "slug" "$slug"
  answer="$(curl -q -fsS -H "Accept: application/vnd.github+json" "https://api.github.com/users/$slug%5Bbot%5D")" || {
    LOOKUP_ERROR="cannot read the bot user ${slug}[bot] from GitHub"
    return 1
  }
  printf '%s' "$answer" | jq -e --arg login "${slug}[bot]" \
      'type == "object" and .login == $login and .type == "Bot"' >/dev/null 2>&1 || {
    LOOKUP_ERROR="GitHub's answer for ${slug}[bot] is not that bot user"
    return 1
  }
  id="$(printf '%s' "$answer" | jq -r '.id | numbers | tostring' 2>/dev/null)" || id=""
  case "$id" in
    ''|*[!0-9]*)
      LOOKUP_ERROR="GitHub's answer for ${slug}[bot] holds no numeric id"
      return 1 ;;
  esac
  BOT_USER_ID="$id"
}

fingerprint() {  # stdin: a PEM private key; stdout: base64 SHA-256 of its DER public key
  openssl pkey -passin pass: -pubout -outform DER | openssl sha256 -binary | openssl base64
}

canon() {  # canon PATH: PATH with its existing directories resolved, for comparing config paths
  local d rest p
  d="$(dirname "$1")"
  rest="$(basename "$1")"
  while [ ! -d "$d" ]; do
    rest="$(basename "$d")/$rest"
    d="$(dirname "$d")"
  done
  p="$(cd "$d" && pwd -P)"
  printf '%s/%s\n' "${p%/}" "$rest"
}

KEY_FINGERPRINT=""
KEY_PUT=""  # after a successful put: the command that deletes the item again
IMPORT_ERROR=""
import_key() {  # import_key SERVICE CLIENT_ID PEM STORE LABEL; sets KEY_FINGERPRINT, or returns 1 with IMPORT_ERROR
  local service="$1" client_id="$2" pem="$3" store="$4" label="$5" stored
  IMPORT_ERROR=""
  check_word "keychain service" "$service"
  check_word "client id" "$client_id"
  printf '%s\n' "$pem" | openssl pkey -passin pass: -noout 2>/dev/null \
    || { IMPORT_ERROR="not an unencrypted private key"; return 1; }
  KEY_FINGERPRINT="$(printf '%s\n' "$pem" | fingerprint)"
  printf '%s\n' "$pem" | MSW_KEY_STORE="$store" "$MSW_HERE/key-store.sh" put "$service" "$client_id" "$label" \
    || { IMPORT_ERROR="storing the key in the $store key store failed"; return 1; }
  KEY_PUT="MSW_KEY_STORE=$store $MSW_HERE/key-store.sh delete $service $client_id"
  stored="$(MSW_KEY_STORE="$store" "$MSW_HERE/key-store.sh" get "$service" "$client_id" | fingerprint)" \
    || { IMPORT_ERROR="reading the key back from the $store key store failed"; return 1; }
  [ "$stored" = "$KEY_FINGERPRINT" ] \
    || { IMPORT_ERROR="the key in the $store key store does not match the one stored"; return 1; }
}

# --- the step reports ---------------------------------------------------------

# Every report create prints comes from mintswarm-server setup app-report, the
# step-report model setup apps renders too, found as msw_reporter says.
REPORT_NAME=""      # the App's name, every report's --name
REPORTER_BIN=""     # the mintswarm-server that prints the reports, or empty for runner-at-base.sh
REPORTER_WORK=""    # with runner-at-base.sh: the work branch it builds at
REPORTER_TRIED=""   # what msw_report runs, for its failure line
REPORTED=0          # set once a report has been printed
msw_reporter() {  # msw_reporter: finds the reporter: $MSW_SERVER_BIN, $MSW_BIN_DIR/mintswarm-server, or runner-at-base.sh --server
  if [ -n "${MSW_SERVER_BIN:-}" ]; then
    REPORTER_BIN="$MSW_SERVER_BIN"
    REPORTER_TRIED="$MSW_SERVER_BIN"
  elif [ -n "${MSW_BIN_DIR:-}" ]; then
    REPORTER_BIN="$MSW_BIN_DIR/mintswarm-server"
    REPORTER_TRIED="$REPORTER_BIN"
    if ! { [ -f "$REPORTER_BIN" ] && [ -x "$REPORTER_BIN" ]; }; then
      printf '%s\n' "store-credentials.sh: cannot print the step reports: $REPORTER_BIN is not an executable file" >&2
      exit 2
    fi
  else
    REPORTER_WORK="$(msw_work_branch)" || exit 2
    REPORTER_TRIED="runner-at-base.sh --server --head origin/$REPORTER_WORK"
  fi
}

report_run() {  # report_run ARGS...: mintswarm-server ARGS, through the reporter msw_reporter found
  if [ -n "$REPORTER_BIN" ]; then
    "$REPORTER_BIN" "$@"
  else
    (cd "$MSW_HERE/../../.." && bash .mintswarm/dogfood/runner-at-base.sh --server --head "origin/$REPORTER_WORK" "$@")
  fi
}

reporter_failed() {  # reporter_failed STEP SUBCOMMAND RC: the reporter's failure; before any report, exit 2
  if [ "$REPORTED" = 0 ]; then
    printf '%s\n' "store-credentials.sh: cannot print the step reports: $REPORTER_TRIED setup $2 exited $3; nothing was created" >&2
    exit 2
  fi
  printf '%s\n' "store-credentials.sh: the $1 report could not be printed: setup $2 exited $3" >&2
}

msw_report() {  # msw_report STEP STATE [FACTS...]: STEP's report, done and waiting on stdout, failed on stderr
  local step="$1" state="$2" out rc=0
  shift 2
  out="$(report_run setup app-report "$step" "$state" --name "$REPORT_NAME" --owner "$MSW_REPO_OWNER" "$@" </dev/null)" || rc=$?
  if [ "$rc" -ne 0 ]; then
    reporter_failed "$step" app-report "$rc"
    return 0
  fi
  REPORTED=1
  case "$state" in
    done|waiting) printf '%s\n' "$out" ;;
    *) printf '%s\n' "$out" >&2 ;;
  esac
}

# --- create ------------------------------------------------------------------

PAGE=""
PENDING=""  # set while an App may exist on GitHub and create has not finished
STEP=""     # the step create is at, whose stopped report on_exit prints while PENDING is set
STEP_FACTS=()
FROM_MANIFESTS=""  # set by create ROLE --manifests DIR
at_step() {  # at_step STEP [FACTS...]: create is at STEP, with the facts its stopped report needs
  STEP="$1"
  shift
  STEP_FACTS=("$@")
}
fail_step() {  # fail_step CODE STEP OUTCOME [FACTS...]: STEP's failed report, then exit CODE
  local code="$1"
  shift
  PENDING=""
  msw_report "$@"
  exit "$code"
}
on_exit() {
  if [ -n "$PAGE" ]; then rm -f "$PAGE"; fi
  [ -n "$PENDING" ] || return 0
  PENDING=""
  case "$STEP" in
    redirect) msw_report redirect no-redirect ${STEP_FACTS[@]+"${STEP_FACTS[@]}"} ;;
    key-store)
      if [ -n "$KEY_PUT" ]; then
        msw_report key-store stopped ${STEP_FACTS[@]+"${STEP_FACTS[@]}"} --cleanup "$KEY_PUT"
      else
        msw_report key-store stopped ${STEP_FACTS[@]+"${STEP_FACTS[@]}"}
      fi ;;
    *) msw_report "$STEP" stopped ${STEP_FACTS[@]+"${STEP_FACTS[@]}"} ;;
  esac
}

create() {
  local role="$1" manifest="$2"
  local name redirect port cfg other timeout state compact service label status field
  local code conv id slug owner client_id pem differ differ_rc store owner_ok recover rc fields
  local -a facts

  # Everything that can fail before GitHub is involved fails here.
  case "$role" in
    bee|keeper|envoy) msw_app_profile "$role" ;;
    *) msw_die "no profile for the role '$role' (known: bee, keeper, envoy)" ;;
  esac
  [ -f "$manifest" ] || msw_die "no such manifest: $manifest"
  jq -e 'type == "object"' "$manifest" >/dev/null 2>&1 || msw_die "$manifest is not a JSON object"
  # Absolute, since the reporter may run from the repository root (runner-at-base.sh --server).
  manifest="$(cd "$(dirname "$manifest")" && pwd -P)/$(basename "$manifest")"

  name="$(jq -r '.name // empty | strings' "$manifest")"

  cfg="$MSW_PROFILE_CONFIG"
  case "$role" in
    keeper)
      for other in "$MSW_APP_CONFIG" "$MSW_CONFIG_DIR/bee-app.json"; do
        [ "$(canon "$cfg")" != "$(canon "$other")" ] \
          || msw_die "the keeper's config $cfg is the bee's config: set MSW_KEEPER_CONFIG to a file of its own"
      done ;;
    envoy)
      envoy_config_guard "$cfg" ;;
    *)
      [ "$(canon "$cfg")" != "$(canon "$MSW_KEEPER_CONFIG")" ] \
        || msw_die "the bee's config $cfg is the keeper's config: set MSW_APP_CONFIG to a file of its own" ;;
  esac
  if [ -e "$cfg" ] || [ -L "$cfg" ]; then
    msw_die "$cfg exists: the $role's App has been created already (move the file aside to create it again)"
  fi

  timeout="${MSW_MANIFEST_TIMEOUT:-600}"
  case "$timeout" in
    ''|0*|*[!0-9]*) msw_die "MSW_MANIFEST_TIMEOUT must be a whole number of seconds above 0" ;;
  esac

  # The manifest step, before the page and before any code exists: its fields come from the
  # Rust check (setup app-fields manifest), and a reporter that cannot run stops create here.
  REPORT_NAME="${name:-$(basename "$manifest" .json)}"
  msw_reporter
  rc=0
  fields="$(report_run setup app-fields manifest "$manifest" </dev/null)" || rc=$?
  [ "$rc" = 0 ] || reporter_failed manifest app-fields "$rc"
  if [ -n "$fields" ]; then
    facts=()
    while [ -n "$fields" ]; do
      field="${fields%%$'\n'*}"
      fields="${fields#"$field"}"
      fields="${fields#$'\n'}"
      facts+=(--field "$field")
    done
    fail_step 2 manifest invalid "${facts[@]}"
  fi
  msw_report manifest "done"
  # The check passed, so redirect_url is http://127.0.0.1:PORT/.
  redirect="$(jq -r .redirect_url "$manifest")"
  port="${redirect#http://127.0.0.1:}"
  port="${port%/}"
  service="$name-private-key"
  label="$(key_label "$name")"

  # A code works once: fail before asking for one when there is nowhere to keep the key.
  # The envoy has no key, so it needs no key store.
  if [ "$role" != envoy ]; then
    "$MSW_HERE/key-store.sh" backend >/dev/null \
      || fail_step 1 key-store unavailable --detail "key-store.sh backend found no key store"
    msw_report key-store "done"
  fi
  msw_report settings "done"

  # A public App that holds the name makes GitHub's form refuse it; a private one cannot be seen.
  status="$(curl -q -sS -o /dev/null -w '%{http_code}' -H "Accept: application/vnd.github+json" \
    "https://api.github.com/apps/$name" 2>/dev/null)" || status=""
  case "$status" in
    200) fail_step 2 name taken ;;
    [1-9][0-9][0-9]) msw_report name waiting --status "$status" ;;
    *) msw_report name waiting ;;
  esac

  # The listener's port, checked before the page is shown, as setup apps binds first.
  rc=0
  python3 -I "$MSW_HERE/manifest-listener.py" --check-port "$port" || rc=$?
  [ "$rc" = 0 ] || fail_step 2 page not-served --detail "cannot listen on 127.0.0.1:$port"

  # The page that posts the manifest, with a state held only here and in it.
  state="$(openssl rand -hex 16)"
  case "$state" in
    ????????????????????????????????) ;;
    *) fail_step 2 page not-served --detail "openssl rand gave no state" ;;
  esac
  case "$state" in *[!0-9a-f]*) fail_step 2 page not-served --detail "openssl rand gave no state" ;; esac
  compact="$(jq -c . "$manifest")"
  mkdir -p "$MSW_CONFIG_DIR" || fail_step 2 page not-served --detail "cannot create $MSW_CONFIG_DIR"
  PAGE="$MSW_CONFIG_DIR/create-$name.html"
  jq -rn --arg action "https://github.com/organizations/$MSW_REPO_OWNER/settings/apps/new?state=$state" \
         --arg manifest "$compact" --arg name "$name" '
    "<!doctype html>",
    "<meta charset=\"utf-8\">",
    "<title>Create the \($name | @html) GitHub App</title>",
    "<form id=\"f\" method=\"post\" action=\"\($action | @html)\">",
    "<input type=\"hidden\" name=\"manifest\" value=\"\($manifest | @html)\">",
    "<p>Sending the manifest to GitHub. If nothing happens, press the button.</p>",
    "<button type=\"submit\">Create \($name | @html) on GitHub</button>",
    "</form>",
    "<script>document.getElementById(\"f\").submit();</script>"' > "$PAGE" \
    || fail_step 2 page not-served --detail "cannot write the page"
  chmod 600 "$PAGE"
  msw_report page "done"
  msw_report form waiting
  printf '%s\n' "it waits up to $timeout seconds for GitHub's redirect to $redirect"

  # From here GitHub may hold the App: an exit reports the step create is at.
  PENDING=1
  at_step redirect
  rc=0
  code="$(printf '%s\n' "$state" | python3 -I "$MSW_HERE/manifest-listener.py" "$port" "$timeout" "$PAGE")" || rc=$?
  case "$rc" in
    0) ;;
    3) fail_step 2 page not-served --detail "cannot listen on 127.0.0.1:$port" ;;
    *) fail_step 1 redirect no-redirect --detail "the listener stopped without a code" ;;
  esac
  state=""
  rm -f "$PAGE"
  PAGE=""
  msw_report redirect "done"
  # Checked again here, without showing it.
  at_step code
  case "$code" in
    ''|*[!A-Za-z0-9._-]*) code=""; fail_step 1 code malformed ;;
  esac
  [ "${#code}" -le 256 ] || { code=""; fail_step 1 code malformed; }
  msw_report code "done"

  at_step conversion
  conv="$(printf 'url = "https://api.github.com/app-manifests/%s/conversions"\n' "$code" \
          | curl -q -sS -X POST -H "Accept: application/vnd.github+json" -w '\n%{http_code}' -K -)" \
    || { code=""; fail_step 1 conversion unreachable; }
  code=""
  status="${conv##*$'\n'}"
  conv="${conv%$'\n'*}"
  case "$status" in
    2[0-9][0-9]) ;;
    404) conv=""; fail_step 1 conversion spent ;;
    [1-9][0-9][0-9]) conv=""; fail_step 1 conversion refused --status "$status" ;;
    *) conv=""; fail_step 1 conversion unreachable ;;
  esac
  id="$(printf '%s' "$conv" | jq -r '.id // empty' 2>/dev/null)" || id=""
  slug="$(printf '%s' "$conv" | jq -r '.slug // empty' 2>/dev/null)" || slug=""
  owner="$(printf '%s' "$conv" | jq -r '.owner.login // empty' 2>/dev/null)" || owner=""
  client_id="$(printf '%s' "$conv" | jq -r '.client_id // empty' 2>/dev/null)" || client_id=""
  # The envoy has no key: its private key is never read out of the conversion.
  pem=""
  if [ "$role" != envoy ]; then
    pem="$(printf '%s' "$conv" | jq -r '.pem // empty' 2>/dev/null)" || pem=""
  fi
  # The permissions and events GitHub created that differ from the manifest's, from the Rust
  # comparison (setup app-fields differences), which is given only those two parts of the answer.
  differ_rc=0
  differ="$(printf '%s' "$conv" | jq -c '{permissions, events}' 2>/dev/null \
    | report_run setup app-fields differences "$manifest")" || differ_rc=$?
  conv=""
  case "$id" in ''|*[!0-9]*) pem=""; fail_step 1 conversion malformed-answer ;; esac
  case "$slug" in ''|*[!A-Za-z0-9._-]*) pem=""; fail_step 1 conversion malformed-answer --id "$id" ;; esac
  if [ -n "$FROM_MANIFESTS" ]; then
    # GitHub logins are case-insensitive, and the url is written by hand.
    [ "$(printf '%s' "$owner" | tr '[:upper:]' '[:lower:]')" = "$(printf '%s' "$MSW_REPO_OWNER" | tr '[:upper:]' '[:lower:]')" ] \
      && owner_ok=1 || owner_ok=0
  else
    [ "$owner" = "$MSW_REPO_OWNER" ] && owner_ok=1 || owner_ok=0
  fi
  if [ "$slug" != "$name" ] || [ "$owner_ok" != 1 ]; then
    pem=""
    fail_step 1 conversion other-app --id "$id" --field "slug:$slug" --field "owner:$owner"
  fi
  if [ "$role" != envoy ]; then
    [ -n "$pem" ] || fail_step 1 conversion malformed-answer --id "$id"
  fi
  case "$client_id" in ''|*[!A-Za-z0-9._-]*) pem=""; fail_step 1 conversion malformed-answer --id "$id" ;; esac
  msw_report conversion "done" --id "$id"

  if [ "$role" = envoy ]; then
    recover="MSW_ENVOY_CONFIG=$cfg $MSW_HERE/store-credentials.sh envoy $slug --app-id $id --client-id $client_id"
    at_step settings --id "$id" --recover "$recover"
    if ! ( write_envoy_config "$cfg" "$id" "$slug" "$client_id" ) 2>/dev/null; then
      fail_step 1 settings write-failed --id "$id" --recover "$recover" --detail "cannot write $cfg"
    fi
    PENDING=""
    msw_report settings "done" --id "$id"
    report_permissions "$id" "$differ" "$differ_rc" --keyless
    printf '%s\n' "created: app $slug (id $id, client $client_id)"
    printf '%s\n' "identifiers: $cfg"
    printf '%s\n' "the private key, client secret and webhook secret GitHub returned were discarded, never stored: the key stays registered on the App, but nobody holds it, and GitHub keeps at least one key per App"
    printf '%s\n' "next: enable Device Flow in the App's settings (organisation settings, Developer settings, GitHub Apps, $slug, General): the envoy signs in only through it"
    printf '%s\n' "next: install the App on $MSW_REPO, with its administration write ($MSW_HERE/README.md, Roles)"
    print_use "$role" "$cfg"
    return 0
  fi

  at_step key-store --id "$id"
  store="$("$MSW_HERE/key-store.sh" backend "$service" "$client_id")" \
    || { pem=""; fail_step 1 key-store write-failed --id "$id" --detail "key-store.sh backend found no key store"; }
  if ! import_key "$service" "$client_id" "$pem" "$store" "$label"; then
    pem=""
    if [ -n "$KEY_PUT" ]; then
      fail_step 1 key-store write-failed --id "$id" --detail "$IMPORT_ERROR" --cleanup "$KEY_PUT"
    fi
    fail_step 1 key-store write-failed --id "$id" --detail "$IMPORT_ERROR"
  fi
  pem=""
  msw_report key-store "done" --id "$id"

  # The key and the config are stored whatever the lookup gives: a missing id is recorded later with bot-id.
  lookup_bot_id "$slug" || true

  at_step settings --id "$id" --cleanup "$KEY_PUT"
  # noclobber: the config was checked to be absent before the flow started.
  if ! { mkdir -p "$(dirname "$cfg")" && ( set -C
    jq -n --arg id "$id" --arg slug "$slug" --arg client_id "$client_id" \
          --arg keychain_service "$service" --arg key_store "$store" \
          --arg fingerprint "SHA256:$KEY_FINGERPRINT" --arg key_confirm none --arg bot_user_id "$BOT_USER_ID" \
          '{app_id: ($id|tonumber), slug: $slug, client_id: $client_id, keychain_service: $keychain_service, key_store: $key_store, key_fingerprint: $fingerprint}
           + (if $bot_user_id == "" then {} else {bot_user_id: ($bot_user_id|tonumber)} end) + {key_confirm: $key_confirm}' \
      > "$cfg"
  ) 2>/dev/null; }; then
    fail_step 1 settings write-failed --id "$id" --cleanup "$KEY_PUT" --detail "cannot write $cfg"
  fi
  PENDING=""
  msw_report settings "done" --id "$id"
  report_permissions "$id" "$differ" "$differ_rc"
  if [ -n "$BOT_USER_ID" ]; then
    msw_report bot-user "done" --id "$id"
  else
    msw_report bot-user not-found --id "$id" --detail "$LOOKUP_ERROR" \
      --rerun "MSW_APP_CONFIG=$cfg $MSW_HERE/store-credentials.sh bot-id"
  fi

  if [ -n "$BOT_USER_ID" ]; then
    printf '%s\n' "created: app $slug (id $id, client $client_id, bot user $BOT_USER_ID)"
  else
    printf '%s\n' "created: app $slug (id $id, client $client_id, no bot user id)"
  fi
  printf '%s\n' "key in the $store key store, confirmation: none"
  printf '%s\n' "key fingerprint SHA256:$KEY_FINGERPRINT (compare with the App's settings page)"
  printf '%s\n' "identifiers: $cfg"
  case "$role" in
    keeper)
      printf '%s\n' "next: the maintainer's admin steps in $MSW_HERE/README.md, Keeper (install it; the bypass on the work branch)" ;;
    *)
      printf '%s\n' "next: install the App ($MSW_HERE/README.md, Setup)" ;;
  esac
  print_use "$role" "$cfg"
}

report_permissions() {  # report_permissions ID DIFFER RC [--keyless]: the permissions report, from setup app-fields
                         # differences' newline-separated fields DIFFER and its exit code RC (3: they cannot be
                         # compared); --keyless for an App kept without its key and secrets (the envoy's)
  local id="$1" rest="$2" field rc="$3"
  local -a facts=()
  shift 3
  case "$rc" in
    0) ;;
    3) msw_report permissions uncompared --id "$id" "$@"; return 0 ;;
    *) reporter_failed permissions app-fields "$rc"; return 0 ;;
  esac
  while [ -n "$rest" ]; do
    field="${rest%%$'\n'*}"
    rest="${rest#"$field"}"
    rest="${rest#$'\n'}"
    [ -z "$field" ] || facts+=(--field "$field")
  done
  if [ "${#facts[@]}" -eq 0 ]; then
    msw_report permissions "done" --id "$id" "$@"
  else
    msw_report permissions differ --id "$id" "${facts[@]}" "$@"
  fi
}

print_use() {  # print_use ROLE CFG: in the manifests form, how the other tools reach this project's config
  local var
  [ -n "$FROM_MANIFESTS" ] || return 0
  case "$1" in
    bee) var=MSW_APP_CONFIG ;;
    keeper) var=MSW_KEEPER_CONFIG ;;
    *) var=MSW_ENVOY_CONFIG ;;
  esac
  printf '%s\n' "use: MSW_REPO=$MSW_REPO $var=$2 for the shell scripts here; mintswarm-server and the runner tools take $var=$2 and --repo $MSW_REPO instead of MSW_REPO"
}

create_from_manifests() {  # create_from_manifests ROLE DIR: DIR/ROLE.json, with the project's repository and configs
  local role="$1" dir="$2" manifest url owner repo_name base
  case "$role" in
    bee|keeper|envoy) ;;
    *) msw_die "no profile for the role '$role' (known: bee, keeper, envoy)" ;;
  esac
  manifest="${dir%/}/$role.json"
  [ -f "$manifest" ] || msw_die "no such manifest: $manifest"
  jq -e 'type == "object"' "$manifest" >/dev/null 2>&1 || msw_die "$manifest is not a JSON object"
  url="$(jq -r '.url // empty | strings' "$manifest")"
  if ! [[ "$url" =~ ^https://github\.com/([A-Za-z0-9][A-Za-z0-9-]*)/([A-Za-z0-9_-][A-Za-z0-9._-]*)$ ]]; then
    msw_die "url in $manifest must be https://github.com/OWNER/NAME"
  fi
  owner="${BASH_REMATCH[1]}"
  repo_name="${BASH_REMATCH[2]}"
  MSW_REPO="$owner/$repo_name"
  MSW_REPO_OWNER="$owner"
  base="$MSW_CONFIG_DIR/$owner/$repo_name"
  MSW_APP_CONFIG="$base/bee-app.json"
  MSW_KEEPER_CONFIG="$base/keeper-app.json"
  MSW_ENVOY_CONFIG="$base/envoy-app.json"
  FROM_MANIFESTS=1
  create "$role" "$manifest"
}

# --- bot-id ------------------------------------------------------------------

bot_id() {
  local slug updated
  slug="$(msw_config_slug "$MSW_APP_CONFIG")" || exit 1
  lookup_bot_id "$slug" || msw_die "$LOOKUP_ERROR: nothing was stored"
  updated="$(jq --arg id "$BOT_USER_ID" '.bot_user_id = ($id|tonumber)' "$MSW_APP_CONFIG")" \
    || msw_die "cannot read $MSW_APP_CONFIG"
  printf '%s\n' "$updated" > "$MSW_APP_CONFIG"
  printf '%s\n' "recorded: ${slug}[bot] is bot user $BOT_USER_ID in $MSW_APP_CONFIG"
}

# --- rotate ------------------------------------------------------------------

rotate() {
  local path="$1" keep="$2" pem service client_id slug confirm updated store old label
  [ -f "$path" ] || msw_die "no such file: $path"
  [ -f "$MSW_APP_CONFIG" ] || msw_die "no App config at $MSW_APP_CONFIG: rotate needs an existing App"
  slug="$(msw_config_slug "$MSW_APP_CONFIG")" \
    || msw_die "$MSW_APP_CONFIG is no role's App config (roles: bee, keeper; see README.md, Roles)"
  label="$(key_label "$slug")"
  service="$(jq -r '.keychain_service // empty | strings' "$MSW_APP_CONFIG")"
  check_word "keychain_service in $MSW_APP_CONFIG" "$service"
  client_id="$(jq -r '.client_id // empty' "$MSW_APP_CONFIG")"
  confirm="$(jq -r '.key_confirm // empty' "$MSW_APP_CONFIG")"
  case "$confirm" in
    ''|none) ;;
    *) msw_die "$MSW_APP_CONFIG records key_confirm '$confirm', but no App's key needs per-use confirmation any more: delete the key-store item (key-store.sh delete $service $client_id) and set key_confirm to none in $MSW_APP_CONFIG, then rotate again" ;;
  esac
  old="$(msw_recorded_key_store 2>/dev/null)" || old=""
  store="${MSW_KEY_STORE:-}"
  if [ -z "$store" ]; then
    store="$(msw_recorded_key_store)" || exit 1
  fi
  pem="$(cat "$path")"

  import_key "$service" "$client_id" "$pem" "$store" "$label" || msw_die "$IMPORT_ERROR"
  pem=""

  updated="$(jq --arg fp "SHA256:$KEY_FINGERPRINT" --arg ks "$store" --arg kc none \
    '.key_fingerprint = $fp | .key_store = $ks | .key_confirm = $kc' "$MSW_APP_CONFIG")"
  printf '%s\n' "$updated" > "$MSW_APP_CONFIG"
  printf '%s\n' "key stored in the $store key store, confirmation: none"
  if [ -n "$old" ] && [ "$old" != "$store" ]; then
    printf '%s\n' "the previous key is still in the $old key store; once the new one works, delete it with:"
    printf '%s\n' "  MSW_KEY_STORE=$old $MSW_HERE/key-store.sh delete $service $client_id"
  fi
  if [ "$keep" = 1 ]; then
    printf '%s\n' "kept $path: delete it once the new key works"
  else
    rm -f "$path"
    printf '%s\n' "deleted $path"
  fi
  printf '%s\n' "key fingerprint SHA256:$KEY_FINGERPRINT (compare with the App's settings page)"
  printf '%s\n' "next: mint a token (for example bot-gh.sh api repos/{owner}/{repo} --jq .full_name),"
  printf '%s\n' "then delete the old key in the App's settings on GitHub"
}

# --- envoy -------------------------------------------------------------------

valid_app_id() {  # valid_app_id ID: [1-9][0-9]*, at most 15 digits (exact in jq, within u64)
  case "$1" in
    ''|0*|*[!0-9]*) return 1 ;;
  esac
  [ "${#1}" -le 15 ]
}

valid_client_id() {  # valid_client_id ID: [A-Za-z0-9][A-Za-z0-9._-]*
  case "$1" in
    ''|[!A-Za-z0-9]*|*[!A-Za-z0-9._-]*) return 1 ;;
  esac
}

envoy_config_guard() {  # envoy_config_guard CFG: CFG holds no .. and is neither the bee's nor the keeper's config
  local cfg="$1" other
  # canon resolves only directories that exist, so a .. after a missing one could reach another file.
  case "/$cfg/" in
    */../*) msw_die "the envoy's config path $cfg must not hold .." ;;
  esac
  for other in "$MSW_APP_CONFIG" "$MSW_CONFIG_DIR/bee-app.json"; do
    [ "$(canon "$cfg")" != "$(canon "$other")" ] \
      || msw_die "the envoy's config $cfg is the bee's config: set MSW_ENVOY_CONFIG to a file of its own"
  done
  for other in "$MSW_KEEPER_CONFIG" "$MSW_CONFIG_DIR/keeper-app.json"; do
    [ "$(canon "$cfg")" != "$(canon "$other")" ] \
      || msw_die "the envoy's config $cfg is the keeper's config: set MSW_ENVOY_CONFIG to a file of its own"
  done
}

write_envoy_config() {  # write_envoy_config CFG ID SLUG CLIENT_ID: the key-less three-key config, never over an existing file
  local cfg="$1"
  mkdir -p "$(dirname "$cfg")" || msw_die "cannot write $cfg"
  # noclobber: the config was checked to be absent before.
  ( set -C
    jq -n --arg id "$2" --arg slug "$3" --arg client_id "$4" \
          '{app_id: ($id|tonumber), slug: $slug, client_id: $client_id}' > "$cfg"
  ) || msw_die "cannot write $cfg"
}

envoy() {
  local slug="" app_id="" client_id="" have_app_id=0 have_client_id=0
  local cfg answer record_id="" record_client_id="" source missing

  [ $# -ge 1 ] || usage
  slug="$1"
  shift
  while [ $# -gt 0 ]; do
    case "$1" in
      --app-id)
        { [ $# -ge 2 ] && [ "$have_app_id" = 0 ]; } || usage
        app_id="$2"; have_app_id=1; shift 2 ;;
      --client-id)
        { [ $# -ge 2 ] && [ "$have_client_id" = 0 ]; } || usage
        client_id="$2"; have_client_id=1; shift 2 ;;
      *) usage ;;
    esac
  done

  case "$slug" in
    ''|*[!A-Za-z0-9-]*) msw_die "unexpected slug: '$slug' (letters, digits and -)" ;;
  esac
  if [ "$have_app_id" = 1 ] && ! valid_app_id "$app_id"; then
    msw_die "unexpected --app-id: '$app_id' (digits, no leading 0, at most 15)"
  fi
  if [ "$have_client_id" = 1 ] && ! valid_client_id "$client_id"; then
    msw_die "unexpected --client-id: '$client_id' ([A-Za-z0-9][A-Za-z0-9._-]*)"
  fi

  msw_app_profile envoy
  cfg="$MSW_PROFILE_CONFIG"
  envoy_config_guard "$cfg"
  if [ -e "$cfg" ] || [ -L "$cfg" ]; then
    msw_die "$cfg exists: move the file aside to write it again"
  fi

  # GitHub's public record of the App, read with no credential; a private App's answers 404.
  if answer="$(curl -q -fsS -H "Accept: application/vnd.github+json" "https://api.github.com/apps/$slug" 2>/dev/null)" \
     && printf '%s' "$answer" | jq -e --arg slug "$slug" \
          'type == "object" and .slug == $slug and (.id | type) == "number" and (.client_id | type) == "string"' \
          >/dev/null 2>&1; then
    record_id="$(printf '%s' "$answer" | jq -r '.id | tostring' 2>/dev/null)" || record_id=""
    record_client_id="$(printf '%s' "$answer" | jq -r '.client_id' 2>/dev/null)" || record_client_id=""
    if ! valid_app_id "$record_id" || ! valid_client_id "$record_client_id"; then
      record_id=""
      record_client_id=""
    fi
  fi
  answer=""

  if [ -n "$record_id" ]; then
    if [ "$have_app_id" = 1 ] && ! [ "$app_id" -eq "$record_id" ]; then
      msw_die "--app-id $app_id differs from GitHub's public record of $slug ($record_id): nothing was written"
    fi
    if [ "$have_client_id" = 1 ] && [ "$client_id" != "$record_client_id" ]; then
      msw_die "--client-id $client_id differs from GitHub's public record of $slug ($record_client_id): nothing was written"
    fi
    app_id="$record_id"
    client_id="$record_client_id"
    source="GitHub's public record"
  else
    missing=""
    [ "$have_app_id" = 1 ] || missing="--app-id"
    if [ "$have_client_id" = 0 ]; then
      missing="${missing:+$missing and }--client-id"
    fi
    [ -z "$missing" ] \
      || msw_die "GitHub gave no usable public record of $slug (a private App's answers 404): give $missing, copied from the App's settings page; nothing was written"
    source="the given arguments"
  fi

  write_envoy_config "$cfg" "$app_id" "$slug" "$client_id"
  printf '%s\n' "envoy: app $slug (id $app_id, client $client_id), from $source"
  printf '%s\n' "identifiers: $cfg"
}

case "${1:-}" in
  envoy)
    shift
    envoy "$@" ;;
  create)
    case "$#:${3:-}" in
      3:--manifests) usage ;;
      3:*)
        trap on_exit EXIT
        create "$2" "$3" ;;
      4:--manifests)
        trap on_exit EXIT
        create_from_manifests "$2" "$4" ;;
      *) usage ;;
    esac ;;
  bot-id)
    [ $# -eq 1 ] || usage
    bot_id ;;
  rotate)
    case "$#:${3:-}" in
      2:) rotate "$2" 0 ;;
      3:--keep) rotate "$2" 1 ;;
      *) usage ;;
    esac ;;
  *)
    usage ;;
esac
