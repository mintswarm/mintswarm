#!/usr/bin/env bash
# Run gh as the keeper, the control plane's App, against $MSW_REPO (owner/name; the project setup's repository unless MSW_REPO is set).
#
#   keeper-gh.sh ARGS...   for example: keeper-gh.sh api repos/{owner}/{repo}/issues/comments/ID/reactions -f content=+1
#
# Its one use is still the +1 reaction the session adds to a command comment
# (README.md, Session procedure step 14), until #570. Every comment that is
# evidence is posted as the keeper with mintswarm-server comment instead
# (README.md, Roles). The keeper's other session writes go through
# mintswarm-server (token --role keeper, assign, release), or through
# bot-gh.sh under msw_as_keeper, the skills' common.sh helper.
#
# The keeper's config is $MSW_KEEPER_CONFIG, or ~/.config/mintswarm/keeper-app.json
# when that is unset (common.sh, msw_app_profile keeper). It is refused, and gh is
# not run, when it is missing, has no usable slug, is the bee's config file or
# names the bee's slug. An inherited $MSW_TOKEN is never used: it may be the
# bee's. A fresh installation token is minted on every call from the keeper's
# config, narrowed to issues and pull_requests write and metadata read, and it
# reaches bot-gh.sh only as MSW_TOKEN in its environment, never in any argv.
# gh is not run when minting fails.
set -euo pipefail

# shellcheck source=common.sh
. "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/common.sh"

KEEPER_PERMISSIONS='{"issues":"write","pull_requests":"write","metadata":"read"}'

unset MSW_TOKEN
msw_app_profile keeper || exit 1
keeper_cfg="$MSW_PROFILE_CONFIG"

keeper_slug=""
keeper_slug="$(msw_config_slug "$keeper_cfg")" || exit 1
if [ "$keeper_cfg" -ef "$MSW_APP_CONFIG" ]; then
  msw_die "the keeper's config $keeper_cfg is the bee's config: keeper-gh.sh posts only as the keeper"
fi
bee_slug=""
bee_slug="$(msw_config_slug "$MSW_APP_CONFIG")" || exit 1
if [ "$keeper_slug" = "$bee_slug" ]; then
  msw_die "$keeper_cfg names the App '$keeper_slug', which is the bee's: keeper-gh.sh posts only as the keeper"
fi

tok=""
tok="$(export MSW_APP_CONFIG="$keeper_cfg"; msw_token "$KEEPER_PERMISSIONS")" || exit 1

MSW_TOKEN="$tok" exec "$MSW_HERE/bot-gh.sh" "$@"
