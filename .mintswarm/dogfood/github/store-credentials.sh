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
#       Before anything is shown it checks the manifest (a plain name, public
#       false, redirect_url http://127.0.0.1:PORT/ with PORT from 1024 to
#       65535), that the role's config does not exist yet and is not another
#       role's, that MSW_MANIFEST_TIMEOUT (seconds, default 600) is valid and,
#       for the bee and the keeper, that a key store is available. It then writes
#       ~/.config/mintswarm/create-NAME.html (removed on exit), which posts the
#       manifest to GitHub with a random state, and starts manifest-listener.py
#       on 127.0.0.1:PORT. Once the listener says it is listening, open the page
#       it names in a browser signed in as an owner of the organisation. The
#       listener takes the first redirect whose state matches and hands the code over on a pipe; curl
#       exchanges it for the App's credentials, reading the URL from its stdin
#       (-K -). The App must come back with the manifest's name as slug and
#       the organisation as owner, or nothing is stored. For the bee and the
#       keeper, the private key goes
#       first to the App's own key-store item (key-store.sh put:
#       $MSW_KEY_STORE, or the first available), without per-use
#       confirmation. Then the App's bot user id is looked up as bot-id does,
#       and then the public identifiers are written to the role's config, with
#       key_confirm none and the id as bot_user_id. When the lookup fails, the
#       config is written without bot_user_id, create warns and prints the
#       bot-id command to run next, and still exits 0, since the key and the
#       config are stored and usable. The client secret and webhook secret are
#       discarded. For the envoy, no key store is checked or touched and no bot
#       user is looked up: the private key, client secret and webhook secret
#       are discarded unread (the key stays registered on the App, held by
#       nobody), the config gets app_id, slug and client_id only,
#       as envoy writes it, and create prints the steps that follow (enabling
#       Device Flow, installing the App). When that config cannot be written,
#       create names the envoy command that writes it for the App it made.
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
import_key() {  # import_key SERVICE CLIENT_ID PEM STORE LABEL; sets KEY_FINGERPRINT
  local service="$1" client_id="$2" pem="$3" store="$4" label="$5" stored
  check_word "keychain service" "$service"
  check_word "client id" "$client_id"
  printf '%s\n' "$pem" | openssl pkey -passin pass: -noout 2>/dev/null \
    || msw_die "not an unencrypted private key"
  KEY_FINGERPRINT="$(printf '%s\n' "$pem" | fingerprint)"
  printf '%s\n' "$pem" | MSW_KEY_STORE="$store" "$MSW_HERE/key-store.sh" put "$service" "$client_id" "$label" \
    || msw_die "storing the key in the $store key store failed"
  KEY_PUT="MSW_KEY_STORE=$store $MSW_HERE/key-store.sh delete $service $client_id"
  stored="$(MSW_KEY_STORE="$store" "$MSW_HERE/key-store.sh" get "$service" "$client_id" | fingerprint)" \
    || msw_die "reading the key back from the $store key store failed"
  [ "$stored" = "$KEY_FINGERPRINT" ] \
    || msw_die "the key in the $store key store does not match the one stored"
}

# --- create ------------------------------------------------------------------

PAGE=""
PENDING=""  # set while an App exists on GitHub and create has not finished
CREATE_ROLE=""
ENVOY_RECOVERY=""  # for the envoy, once its App is known: the envoy command that writes its config
FROM_MANIFESTS=""  # set by create ROLE --manifests DIR
on_exit() {
  if [ -n "$PAGE" ]; then rm -f "$PAGE"; fi
  [ -n "$PENDING" ] || return 0
  if [ "$CREATE_ROLE" = envoy ]; then
    if [ -n "$ENVOY_RECOVERY" ]; then
      printf '%s\n' "store-credentials.sh: $PENDING exists on GitHub, but its config was not written." >&2
      printf '%s\n' "store-credentials.sh: keep the App: fix the config path, then write its config with: $ENVOY_RECOVERY" >&2
    else
      printf '%s\n' "store-credentials.sh: $PENDING may exist on GitHub, but its config was not written." >&2
      printf '%s\n' "store-credentials.sh: delete it (organisation settings, GitHub Apps) and run create again." >&2
    fi
  elif [ -n "$KEY_PUT" ]; then
    printf '%s\n' "store-credentials.sh: $PENDING exists on GitHub and its key is in the key store, but create did not finish." >&2
    printf '%s\n' "store-credentials.sh: delete the App (organisation settings, GitHub Apps) and the key ($KEY_PUT), then run create again." >&2
  else
    printf '%s\n' "store-credentials.sh: $PENDING exists on GitHub, but its key was not stored." >&2
    printf '%s\n' "store-credentials.sh: delete it (organisation settings, GitHub Apps) and run create again." >&2
  fi
}

create() {
  local role="$1" manifest="$2"
  local name redirect port cfg other timeout state compact service label
  local code conv id slug owner client_id pem perms_ok events_ok store owner_ok

  # Everything that can fail before GitHub is involved fails here.
  case "$role" in
    bee|keeper|envoy) msw_app_profile "$role" ;;
    *) msw_die "no profile for the role '$role' (known: bee, keeper, envoy)" ;;
  esac
  CREATE_ROLE="$role"
  [ -f "$manifest" ] || msw_die "no such manifest: $manifest"
  jq -e 'type == "object"' "$manifest" >/dev/null 2>&1 || msw_die "$manifest is not a JSON object"
  name="$(jq -r '.name // empty | strings' "$manifest")"
  case "$name" in
    ''|*[!A-Za-z0-9-]*) msw_die "unexpected App name in $manifest: '$name' (a slug: letters, digits and -)" ;;
  esac
  service="$name-private-key"
  label="$(key_label "$name")"
  redirect="$(jq -r '.redirect_url // empty | strings' "$manifest")"
  case "$redirect" in
    http://127.0.0.1:*/) port="${redirect#http://127.0.0.1:}"; port="${port%/}" ;;
    *) msw_die "redirect_url in $manifest must be http://127.0.0.1:PORT/" ;;
  esac
  case "$port" in
    ''|0*|*[!0-9]*) msw_die "redirect_url in $manifest must be http://127.0.0.1:PORT/" ;;
  esac
  { [ "${#port}" -le 5 ] && [ "$port" -ge 1024 ] && [ "$port" -le 65535 ]; } \
    || msw_die "the redirect port in $manifest must be from 1024 to 65535"
  jq -e '.public == false' "$manifest" >/dev/null || msw_die "$manifest must say \"public\": false"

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

  # A code works once: fail before asking for one when there is nowhere to keep the key.
  # The envoy has no key, so it needs no key store.
  if [ "$role" != envoy ]; then
    "$MSW_HERE/key-store.sh" backend >/dev/null || exit 1
  fi

  # The page that posts the manifest, with a state held only here and in it.
  state="$(openssl rand -hex 16)"
  case "$state" in
    ????????????????????????????????) ;;
    *) msw_die "openssl rand gave no state" ;;
  esac
  case "$state" in *[!0-9a-f]*) msw_die "openssl rand gave no state" ;; esac
  compact="$(jq -c . "$manifest")"
  mkdir -p "$MSW_CONFIG_DIR"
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
    "<script>document.getElementById(\"f\").submit();</script>"' > "$PAGE"
  chmod 600 "$PAGE"

  printf '%s\n' "creating $name: once the listener says it is listening, open the page it names in a browser"
  printf '%s\n' "signed in as an owner of the $MSW_REPO_OWNER organisation; it waits up to $timeout seconds for GitHub's redirect to $redirect"
  code="$(printf '%s\n' "$state" | python3 -I "$MSW_HERE/manifest-listener.py" "$port" "$timeout" "$PAGE")" \
    || msw_die "no code was received, so no App was converted (if GitHub created $name anyway, delete it and run create again)"
  state=""
  rm -f "$PAGE"
  PAGE=""
  # Checked again here, without showing it.
  case "$code" in
    ''|*[!A-Za-z0-9._-]*) code=""; msw_die "the listener returned a malformed code" ;;
  esac
  [ "${#code}" -le 256 ] || { code=""; msw_die "the listener returned a malformed code"; }

  PENDING="the App $name (its id is unknown until the conversion answers)"
  conv="$(printf 'url = "https://api.github.com/app-manifests/%s/conversions"\n' "$code" \
          | curl -q -fsS -X POST -H "Accept: application/vnd.github+json" -K -)" \
    || { code=""; msw_die "the manifest conversion failed (codes expire after an hour and work once)"; }
  code=""
  id="$(printf '%s' "$conv" | jq -r '.id // empty')"
  slug="$(printf '%s' "$conv" | jq -r '.slug // empty')"
  owner="$(printf '%s' "$conv" | jq -r '.owner.login // empty')"
  client_id="$(printf '%s' "$conv" | jq -r '.client_id // empty')"
  # The envoy has no key: its private key is never read out of the conversion.
  pem=""
  if [ "$role" != envoy ]; then
    pem="$(printf '%s' "$conv" | jq -r '.pem // empty')"
  fi
  perms_ok="$(printf '%s' "$conv" | jq --slurpfile m "$manifest" '(.permissions // null) == $m[0].default_permissions')"
  events_ok="$(printf '%s' "$conv" | jq --slurpfile m "$manifest" '(.events // null) == $m[0].default_events')"
  conv=""
  case "$id" in ''|*[!0-9]*) msw_die "the conversion response held no App id" ;; esac
  check_word "slug" "$slug"
  PENDING="the App $slug (id $id)"
  if [ -n "$FROM_MANIFESTS" ]; then
    # GitHub logins are case-insensitive, and the url is written by hand.
    [ "$(printf '%s' "$owner" | tr '[:upper:]' '[:lower:]')" = "$(printf '%s' "$MSW_REPO_OWNER" | tr '[:upper:]' '[:lower:]')" ] \
      && owner_ok=1 || owner_ok=0
  else
    [ "$owner" = "$MSW_REPO_OWNER" ] && owner_ok=1 || owner_ok=0
  fi
  if [ "$slug" != "$name" ] || [ "$owner_ok" != 1 ]; then
    pem=""
    msw_die "GitHub created the App $slug (id $id) owned by '$owner', not $name owned by $MSW_REPO_OWNER: nothing was stored"
  fi
  if [ "$role" != envoy ]; then
    [ -n "$pem" ] || msw_die "the conversion response held no private key"
  fi
  check_word "client id" "$client_id"
  [ "$perms_ok" = true ] \
    || printf '%s\n' "warning: $slug's permissions differ from the manifest's; check them in the App's settings" >&2
  [ "$events_ok" = true ] \
    || printf '%s\n' "warning: $slug's events differ from the manifest's; check them in the App's settings" >&2

  if [ "$role" = envoy ]; then
    ENVOY_RECOVERY="MSW_ENVOY_CONFIG=$cfg $MSW_HERE/store-credentials.sh envoy $slug --app-id $id --client-id $client_id"
    write_envoy_config "$cfg" "$id" "$slug" "$client_id"
    PENDING=""
    printf '%s\n' "created: app $slug (id $id, client $client_id)"
    printf '%s\n' "identifiers: $cfg"
    printf '%s\n' "the private key, client secret and webhook secret GitHub returned were discarded, never stored: the key stays registered on the App, but nobody holds it, and GitHub keeps at least one key per App"
    printf '%s\n' "next: enable Device Flow in the App's settings (organisation settings, Developer settings, GitHub Apps, $slug, General): the envoy signs in only through it"
    printf '%s\n' "next: install the App on $MSW_REPO, with its administration write ($MSW_HERE/README.md, Roles)"
    print_use "$role" "$cfg"
    return 0
  fi

  store="$("$MSW_HERE/key-store.sh" backend "$service" "$client_id")" || exit 1
  import_key "$service" "$client_id" "$pem" "$store" "$label"
  pem=""

  # The key and the config are stored whatever the lookup gives: a missing id is recorded later with bot-id.
  lookup_bot_id "$slug" || true

  mkdir -p "$(dirname "$cfg")"
  # noclobber: the config was checked to be absent before the flow started.
  ( set -C
    jq -n --arg id "$id" --arg slug "$slug" --arg client_id "$client_id" \
          --arg keychain_service "$service" --arg key_store "$store" \
          --arg fingerprint "SHA256:$KEY_FINGERPRINT" --arg key_confirm none --arg bot_user_id "$BOT_USER_ID" \
          '{app_id: ($id|tonumber), slug: $slug, client_id: $client_id, keychain_service: $keychain_service, key_store: $key_store, key_fingerprint: $fingerprint}
           + (if $bot_user_id == "" then {} else {bot_user_id: ($bot_user_id|tonumber)} end) + {key_confirm: $key_confirm}' \
      > "$cfg"
  ) || msw_die "cannot write $cfg"
  PENDING=""

  if [ -n "$BOT_USER_ID" ]; then
    printf '%s\n' "created: app $slug (id $id, client $client_id, bot user $BOT_USER_ID)"
  else
    printf '%s\n' "created: app $slug (id $id, client $client_id, no bot user id)"
  fi
  printf '%s\n' "key in the $store key store, confirmation: none"
  printf '%s\n' "key fingerprint SHA256:$KEY_FINGERPRINT (compare with the App's settings page)"
  printf '%s\n' "identifiers: $cfg"
  if [ -z "$BOT_USER_ID" ]; then
    printf '%s\n' "warning: $LOOKUP_ERROR, so $cfg has no bot_user_id and the bot's e-mail cannot be derived yet" >&2
    printf '%s\n' "next: MSW_APP_CONFIG=$cfg $MSW_HERE/store-credentials.sh bot-id"
  fi
  case "$role" in
    keeper)
      printf '%s\n' "next: the maintainer's admin steps in $MSW_HERE/README.md, Keeper (install it; the bypass on the work branch)" ;;
    *)
      printf '%s\n' "next: install the App ($MSW_HERE/README.md, Setup)" ;;
  esac
  print_use "$role" "$cfg"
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

  import_key "$service" "$client_id" "$pem" "$store" "$label"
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
