# GitHub identity for the dogfooding session

While mintswarm is dogfooded, the session acting as the runner pushes, opens PRs and writes issues and artifacts as the `mintswarm-dev-bee` GitHub App (id 5874301), whose bot user is `mintswarm-dev-bee[bot]` (user id 359856778). These scripts are how it does that without using the maintainer's SSH key or `gh` login, without ever writing a token to disk, and without writing the App's key to disk unencrypted unless the file key store is chosen explicitly.

The App's private key lives in a key store: the macOS login Keychain, Secret Service, `pass`, `systemd-creds` or a plain file (see [Key store](#key-store)). Every store keeps it under the service the config names as `keychain_service`, with the App's client id as account: `<slug>-private-key` for a bee or keeper App that `store-credentials.sh create` made (the envoy's App has no key), and for ours the service they were created with, which a rename does not change. In the commands below, `<service>` stands for it: `"$(jq -r .keychain_service ~/.config/mintswarm/bee-app.json)"` for the bee, and the same on `keeper-app.json` for the keeper. The public identifiers and the name of the key store in use (`key_store`) live in `~/.config/mintswarm/bee-app.json`. Installation tokens (`ghs_…`, one hour) are minted on demand and only ever held in shell variables and the environment of the process that needs them.

A second App, `mintswarm-dev-keeper` (id 5934949), is the landing identity and the control plane's App, and receives the webhook: it has its own key, under its own service, and its own config, `~/.config/mintswarm/keeper-app.json` (see [Keeper](#keeper)). The plane posts the approval and rejection records, the reactions to commands and the answers to them as the keeper (`mintswarm-server serve`, Session procedure step 14). The session posts its own comments that are evidence as the keeper too, with `mintswarm-server comment` (`crates/server/README.md`): steers, in-flight decisions, Q&A records and the judged skills' records. Only the keeper's or a person's such comments count; the bee's never do. `keeper-gh.sh` is left with one use, `msw_keeper` in `.claude/skills/msw-new-job/common.sh`.

This README is the only document that names our Apps. The scripts name roles, never an App: each reads its role's App from that role's config file (see [Roles](#roles)).

## Roles

Each of mintswarm's GitHub Apps plays one role, and a self-hosted setup chooses its own App names (slugs). No script holds a slug, a bot login or an e-mail: they are read from the role's config file when a script first needs them, never when it is loaded, so a run with only `MSW_TOKEN` set needs no config.

| Role | What it does | Config file | Override | Our App |
| --- | --- | --- | --- | --- |
| bee | the runner: pushes `mintswarm/*`, `mintswarm-glossary/*` and `mintswarm-memory-change/<12 hex>` branches, opens PRs, writes issues, the comments and artifacts that are not evidence (approval packages, pipeline state, TL;DRs, shadow records), mints with `mintswarm-server token` (the session's minter), and with `mint-token.sh` inside `bot-gh.sh` and `push.sh` | `~/.config/mintswarm/bee-app.json` | `MSW_APP_CONFIG` | `mintswarm-dev-bee`, id 5874301 |
| keeper | the control plane: reacts to, records and answers the approval commands and labels on the tracker and squash-merges the job PRs a person approved (`mintswarm-server serve`, `docs/architecture/approvals.md`), lands glossary and judged PRs (`mintswarm-server tool land`), receives the webhook, posts the steers and the session's other evidence (`mintswarm-server comment`), assigns and releases the owner for every wait (`mintswarm-server assign\|release`, and the PR assign with `assign-approvers.py` run as the keeper), requests a PR's review from its code owners (`mintswarm-server request-review`), and writes every `msw-state` value but the pick-up `queued`, the short title (`tool field` with a `token --role keeper` token) and the verdicts (`msw-state.py verdict set` run as the keeper; Session procedure, step 5) | `~/.config/mintswarm/keeper-app.json` | `MSW_KEEPER_CONFIG`, never derived from `MSW_APP_CONFIG` | `mintswarm-dev-keeper`, id 5934949 |
| envoy | the user-facing sign-in App, acting on a user's behalf; the face name, without a suffix; installed with `administration` write, so that an admin signed in through it creates the memory store's rulesets (`mintswarm-server project setup memories`) | `~/.config/mintswarm/envoy-app.json`, key-less | `MSW_ENVOY_CONFIG`, never derived from `MSW_APP_CONFIG` or `MSW_KEEPER_CONFIG` | `mintswarm-dev-envoy`, private, its id in `envoy-app.json` |

A role's config holds no secret:

| Field | Meaning |
| --- | --- |
| `app_id` | the App's numeric id |
| `slug` | the App's slug, as GitHub names it; letters, digits and `-` only, or every script refuses the config |
| `client_id` | the JWT's issuer and the key's account in every key store; for the envoy, the device flow's client id |
| `keychain_service` | the key's service in every key store; `create` sets it to `<slug>-private-key` |
| `key_store`, `key_fingerprint`, `key_confirm` | where the key is, its fingerprint, and `none` (see [Key store](#key-store)) |
| `bot_user_id` | the App's bot user id, recorded by `store-credentials.sh` (`create`, or `bot-id` for an existing config) |

The envoy's config holds only `app_id`, `slug` and `client_id`: the device flow signs nothing, so the envoy has no key, and `crates/github`'s `EnvoyConfig` reads it.

From those, `common.sh` derives the bot login, `<slug>[bot]` (`msw_bot_login [CONFIG]`), and the noreply e-mail, `<bot_user_id>+<slug>[bot]@users.noreply.github.com` (`msw_bot_email [CONFIG]`), with `CONFIG` the bee's by default; `push.sh`, `tool push` and `bot-identity.sh` refuse, writing nothing, when the bee's config has no usable slug or `bot_user_id`. The Python tools derive the same login from the bee's config, and the keeper's from the keeper's config where they count its records and steers, and `crates/github`'s `AppConfig` gives `bot_login()` and `noreply_email()`.

- **Creating a role's App:** `store-credentials.sh create ROLE MANIFEST`, with `ROLE` `bee`, `keeper` or `envoy`. The role picks the config file; the key's service and label are derived from the manifest's name, which GitHub must return as the slug. For the bee and the keeper, `create` stores the key first, then reads the bot user id from `https://api.github.com/users/<slug>%5Bbot%5D`, a public endpoint, with no credential, then writes the config with it. When that read fails, the config is written without `bot_user_id`: `create` warns, prints `MSW_APP_CONFIG=<config> store-credentials.sh bot-id` as the next step and still exits 0. For the envoy, no key store is needed or touched: the private key GitHub returns is discarded and never stored, and no bot user id is read. The key stays registered on the App, but nobody holds it, and GitHub keeps at least one key per App, so there is no deletion step. `create envoy` writes the three-key config (`app_id`, `slug`, `client_id`), then prints the steps that follow: enable Device Flow in the App's settings, the envoy's only way to sign in, and install the App. When that config cannot be written, it names the `store-credentials.sh envoy` command that writes it for the App it made.
  - **Another project's Apps:** `store-credentials.sh create ROLE --manifests DIR` reads `DIR/ROLE.json` (`bee.json`, `keeper.json`, `envoy.json`) from a directory the adopting project chooses, with its own App names. The manifest's `url` must be `https://github.com/OWNER/NAME`, and the organisation is `OWNER`, matched against GitHub's answer ignoring case. The role's config goes under `~/.config/mintswarm/OWNER/NAME/`, as the url spells it, whatever `MSW_APP_CONFIG`, `MSW_KEEPER_CONFIG` or `MSW_ENVOY_CONFIG` say, so mintswarm's own configs are untouched. The other tools reach those configs through the overrides, as `create`'s last `use:` line says: the shell scripts here take `MSW_REPO=OWNER/NAME` and `MSW_APP_CONFIG`, `MSW_KEEPER_CONFIG` or `MSW_ENVOY_CONFIG`; `mintswarm-server` and the runner tools take the config variable and the repository as `--repo OWNER/NAME`, since they do not read `MSW_REPO`. mintswarm's own manifests, named after their Apps in `manifests/`, are passed by path with `create ROLE MANIFEST`.
- **Writing the envoy's config** for its existing App: `store-credentials.sh envoy SLUG [--app-id ID] [--client-id ID]`, to the file `MSW_ENVOY_CONFIG` names (default `~/.config/mintswarm/envoy-app.json`). It reads GitHub's public record of the App, `https://api.github.com/apps/<slug>`, with no credential, and takes `app_id` and `client_id` from it, refusing a given `--app-id` or `--client-id` that differs. A private App's record answers 404, as `mintswarm-dev-envoy`'s does, so it then needs both `--app-id` and `--client-id`, copied from the App's settings page (organisation settings, Developer settings, GitHub Apps, the App's General page), and without them it exits 1 naming the missing ones. It refuses a malformed slug, id or client id before any request, and an existing config, a path with a `..` component and the bee's or the keeper's config before it writes; nothing is written on a refusal. It touches no key store. It is also the envoy's recovery after an unfinished `create envoy`, whose App exists but whose config was not written.
- **Recording the bot user id** in an existing config: `store-credentials.sh bot-id`, for the config `MSW_APP_CONFIG` names (for the keeper, `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json store-credentials.sh bot-id`). It keeps GitHub's answer only when its type is `Bot` and its login `<slug>[bot]`, and changes no other field.
- **Renaming an App** is a slug edit: rename it in GitHub's settings, which keeps its id, key, installations and bot user id, then set the new `slug` in its role's config. For the bee, run `bot-identity.sh install` again so that new commits carry the new login and e-mail; `tool push` and `push.sh` then refuse commits authored under the old login. For the keeper, change its entry in `tracker.actions.merge.apps` in `.mintswarm/config.yaml` too: `mintswarm-server tool land` acts only as a keeper whose slug is listed there at `--base`. The key's service keeps its old name, which is only a label.

## Scripts

| Script | What it does | Secrets it touches |
| --- | --- | --- |
| `common.sh` | Sourced by the others. Holds the repository (`MSW_REPO`, `owner/name`: the project setup's repository, read by `../project-setup.py repository`, unless `MSW_REPO` is set; a malformed value, or an unset `MSW_REPO` with a setup that cannot be read, is refused) and the config paths; `msw_app_profile ROLE`, the per-role table of config files; `msw_bot_login` and `msw_bot_email`, which derive the bot's login and e-mail from a role's config (see [Roles](#roles)); `msw_token`; `msw_recorded_key_store`; and `msw_git_net`, which runs git with only the repository's config and an inline credential helper fed from `$MSW_TOKEN` that answers only for `https://github.com`. | the token, from the environment |
| `key-store.sh backend\|put\|get\|delete` | Keeps a value in a key store, with the value on stdin and stdout only (see [Key store](#key-store)). `backend` prints the store `put` would use; `put --confirm` makes every later read of a Keychain item ask for confirmation, a capability no App uses (see [Per-use confirmation](#per-use-confirmation)). `get` refuses to write to a terminal; never run `get` for the App's key in the session, not even into `cat` or a pager: it prints the private key into the transcript. | the key, on stdin or stdout, to and from the store |
| `mint-token.sh` | `jwt` prints an App JWT; `token [PERMS_JSON]` prints an installation token for `$MSW_REPO`, optionally with narrower permissions. Reads the key only from the key store recorded in `bee-app.json`. Used by the other scripts; the session's minter is `mintswarm-server token` (switched, #1092), run through `runner-at-base.sh --server --head origin/<work branch>` as in the Session procedure. Never run either minter bare. | the key (key store to `openssl` on a pipe), the JWT (to `curl` on stdin), the token (stdout) |
| `push.sh BRANCH [--force-with-lease=SHA]` | Pushes a `mintswarm/*` branch to `https://github.com/$MSW_REPO.git` as the bot, after checking every commit in `origin/<work branch>..BRANCH` is the bot's; the work branch is read from `.mintswarm/dogfood/project-setup.yaml`, and the work branch itself is refused. | the token, unless `MSW_TOKEN` is set: minted with `contents: write`, plus `workflows: write` when `.github/workflows/` changes from the merge base with `origin/<work branch>` to `BRANCH` or, with a lease, from the lease commit to `BRANCH` (a rebase onto a work branch that gained a workflow change); with a lease, the lease commit must be present locally. A branch that differs from the work branch under `.github/workflows/` asks for it on every push, for as long as it differs |
| `bot-gh.sh ARGS…` | Runs `gh` as the App `$MSW_APP_CONFIG` names, the bee by default, with a fresh installation token as `GH_TOKEN`, `GH_REPO=$MSW_REPO` and the maintainer's tokens removed from the environment; does not run `gh` at all if minting fails. The session sets `MSW_APP_CONFIG` to the keeper's config for the PR assign and the verdicts (`msw_as_keeper`, step 5). | the token, as `GH_TOKEN` |
| `keeper-gh.sh ARGS…` | Runs `bot-gh.sh` as the keeper: unsets any inherited `MSW_TOKEN`, refuses a keeper config that is missing, has no usable slug, is the bee's file or names the bee's slug, mints a keeper token from `keeper-app.json` with `issues` and `pull_requests` write and `metadata` read on every call, and passes it to `bot-gh.sh` as `MSW_TOKEN` in its environment only; does not run `gh` if minting fails. Its one caller is `msw_keeper` in `.claude/skills/msw-new-job/common.sh`, through which `msw_keeper_comment` posts the session's keeper comments; the plane reacts to commands itself, and the keeper's other session writes go through `mintswarm-server` or through `bot-gh.sh` under `msw_as_keeper`. | the keeper's token, as `MSW_TOKEN` in `bot-gh.sh`'s environment only |
| `request-review.py PR --branch B\|--files F… [--base B]` | Switched to `mintswarm-server request-review` (#1095), which the session runs instead, and kept as the reference. Requests review through `bot-gh.sh` from a minimal covering set of the user code owners of the PR's changed paths, read from CODEOWNERS at `--base` (default `origin/<work branch>`): one owner for each approval group, as `assign-approvers.py owners` chooses them. Team code owners are left to GitHub, which requests them when the PR opens. Exits 2 when a path has no code owner or no user is left to request. `--dry-run` only prints them. | none directly |
| `assign-approvers.py assign\|release NUMBER REASON`, `assign-approvers.py owners` | Assigns an issue or PR while a human is waited on, and `release` removes only the assignments the bot made, judged from the item's events. REASON is `plan`, `needs_input`, `pr` or `external_steps`. The session uses it only for the PR assign, run as the keeper (step 5); every other wait and every release go through `mintswarm-server assign\|release` (steps 6 to 9 and 11). `pr` takes `--paths P…` or `--branch B` and assigns a greedy cover of user code owners, read from the first of `.github/CODEOWNERS`, `CODEOWNERS` and `docs/CODEOWNERS` at `--base` (default `origin/<work branch>`), never the worktree's or the branch's copy. Unlike `mintswarm-server request-review`, it does not drop the picks the others already cover, and it does not leave out the PR's author or owners without write access, so the people it assigns can differ from those requested. The last matching rule decides each path, and team and e-mail owners are noted, not assigned. `plan`, `needs_input` and `external_steps` assign the item's owner: the issue's author, or, when a bot filed it, the author of the nearest sub-issue ancestor a person filed. `owners --base B --paths P…\|--branch B` prints the covering set and calls no GitHub API. Never assigns a `[bot]` login and posts only logins not already assigned. Exits 2 when a path has no code owner, no user code owner is left, CODEOWNERS uses syntax it does not support, or no person-filed ancestor is found. `--dry-run` only prints the logins. | none directly |
| `msw-state.py set\|get` | `set ISSUE VALUE` sets the issue's `msw-state` value (see [msw-state](#msw-state)) as `tracker.state` in `.mintswarm/config.yaml` at `--base` (default `origin/<work branch>`) chooses: the organisation issue field `msw-state`, found by name with its id resolved, not recorded (see [Field ids](#field-ids)), or exactly one `msw-state:<value>` label, swapped in one `PUT` of the issue's labels. It writes only when the value differs and checks GitHub's answer. Then, unless the value has no status or `tracker.state.status` is `off`, it sets the issue status the value maps to through GraphQL `setIssueStatus`, whenever the status differs, even if the value was already current. `get ISSUE` prints the value and the status. `set --dry-run` changes nothing. The session now writes the value with `tool field state set` (Session procedure, step 12) and keeps `get` here; `set` stays as the switch-back. | none directly |
| `msw-state.py short-title read\|set\|get\|name` | The item's short name (see [Short titles](#short-titles)): `read ANALYSIS` prints the `short_title` of the analysis's frontmatter, read through `mintswarm-runner tool frontmatter show`, exit 1 when the frontmatter is refused or holds none; `set ISSUE --analysis PATH` writes that name to the `msw-short-title` field, or one `msw-short-title:<name>` label, as `tracker.short_title` at `--base` chooses, only when the issue holds none; `get ISSUE` prints the display name; `name --title TITLE [--value VALUE]` prints it offline. `set --dry-run` changes nothing. The session now writes the name with `tool field short-title set` (Session procedure, step 12) and keeps `read` and `get` here; `set` stays as the switch-back. | none directly |
| `msw-state.py verdict set\|get`, `msw-state.py fields resolve` | `verdict set NUMBER plan\|decomp\|pr BAND` records an approval stage's band (see [Verdicts](#verdicts)): `plan` and `decomp` as `tracker.plan_verdict` and `tracker.decomp_verdict` at `--base` choose, the `msw-plan` or `msw-decomp` issue field or one `msw-plan:<band>` or `msw-decomp:<band>` label; `pr` exactly one `msw-verdict:<band>` label on the PR. It writes only when the band differs and never touches the issue status. `verdict get NUMBER KIND` prints the band. The session runs `verdict set` as the keeper (step 5). `fields resolve [ISSUE…]` learns the ids of the configured fields into the per-account cache (see [Field ids](#field-ids)). | none directly |
| `ancestor-decisions.py fetch\|assemble` | `fetch --issue N` reads (REST with GET only, plus one read-only GraphQL `query` per ancestor for its body's `lastEditedAt`) the sub-issue parent chain of an issue, each ancestor, its comments and the repository permission of each person who filed one, and saves the responses under `.mintswarm/job/ancestors/responses`. `assemble --responses DIR --issue N --base B` writes `.mintswarm/job/inputs/ancestors.md`: per ancestor, nearest first, the comments of `tracker.ingest.trusted.authors` and of the ancestor's trusted owner, the keeper's comments with the steer marker (and the bee's created before 2026-12-01, when the keeper took them over) and the owner's `Decision` body sections, each with its author, time, edit time and URL, quoted. The stages that judge acceptance criteria read it (step 17); no decision is copied into a child. The session runs `mintswarm-runner tool ancestor-decisions` for both halves; the script stays for its self-test and for the logins `preconditions.py identities` reads. | none directly |
| `bot-identity.sh install\|status\|uninstall` | Makes every commit on a `mintswarm/*` branch authored and committed by the bee, with the login and e-mail derived from its config, through a conditional include in the repository's shared git config. | none |
| `store-credentials.sh create\|bot-id\|rotate\|envoy` | `create ROLE MANIFEST` runs the whole manifest flow for the role's App: it writes a page that posts the manifest to GitHub, catches the redirect on `127.0.0.1` with `manifest-listener.py`, converts the code, stores the key in that App's own key-store item, reads the App's bot user id, then writes the identifiers to the role's config, without `bot_user_id` and with a warning and the `bot-id` command to run next when that read fails. `create envoy` runs the same flow with no key store: it discards the key, writes the envoy's key-less config and prints the Device Flow and installation steps. `create ROLE --manifests DIR` takes `DIR/ROLE.json` from an adopting project and writes under `~/.config/mintswarm/OWNER/NAME/`, from the manifest's url (see [Roles](#roles)). `bot-id` records the bot user id in the config `MSW_APP_CONFIG` names. `rotate PEM_PATH [--keep]` stores a new key for the App whose config `MSW_APP_CONFIG` names, under the config's `keychain_service`. `envoy SLUG [--app-id ID] [--client-id ID]` writes the envoy's key-less config from GitHub's public record of the App, or from the arguments for a private App (see [Roles](#roles)). | the code, from the listener to `curl` on stdin; the key, from GitHub or the downloaded PEM to `key-store.sh` on stdin; for `create envoy`, the key is received from GitHub and discarded, never stored |
| `manifests/*.json` | One manifest per App. `mintswarm-dev-bee.json`: `contents`, `pull_requests`, `issues` and `workflows` write; `checks`, `statuses` and `metadata` read. `workflows` is there because agents author the CI files and GitHub refuses a whole push from an App that adds, edits or deletes a file under `.github/workflows/` without it; once it is accepted (Setup, step 2), `bot-gh.sh`'s unnarrowed tokens carry `workflows: write` too. `mintswarm-dev-keeper.json`: no `workflows` (it never pushes); `contents`, `pull_requests`, `issues`, `issue_types` and `issue_fields` write; `checks` write, for the keeper's `mintswarm/*` check runs such as `mintswarm/cla`; `actions` write, to approve a fork pull request's pending workflow runs; `statuses` and `metadata` read; organisation `members` read ([Keeper](#keeper)); with the webhook receiver's events. `mintswarm-dev-envoy.json`: `administration` write, so that an admin signed in through it creates the memory store's rulesets, and `metadata` read. All three private, with no `hook_attributes` (the keeper's webhook URL and secret are set by hand in its settings; the bee and the envoy have no events and no webhook), redirecting to `http://127.0.0.1:8765/`. Another project keeps its own manifests, named `ROLE.json`, in a directory given to `create --manifests`. | none |
| `manifest-listener.py PORT TIMEOUT_SECS PAGE` | Run by `create`. Listens on `127.0.0.1:PORT` only, accepts the first redirect whose `state` (given on stdin) matches, rejects every other request, prints the code on stdout and exits; gives up after the timeout, an absolute bound that no slow client can stretch (each connection gets at most 10 seconds). Logs no request. | the code, on stdout to `create` |
| `artefact-lookups.py [--root DIR]` | Reads every file `git ls-files` lists and reports code that takes an artefact's number out of a URL or finds an artefact by its GitHub name, one `path:line: rule: text` line each; test fixtures and Rust `#[cfg(test)]` items are not read. Artefacts are located by number only, from the publish helper's binding line or an approval record's binding list; the publish helper's own name matching and the `Pipeline state` lookup are allowed. Exit 0 clean, 1 with findings, 2 for a usage or git failure or an unclosed `#[cfg(test)]` item. `selftest.sh` runs it over this repository. | none |
| `selftest.sh` | Offline test of all of the above against stubs of `security`, `secret-tool`, `pass`, `systemd-creds`, `uname`, `curl` and `gh` in a temporary sandbox; the file backend is tested for real inside the sandbox. Reaches no real key store and not GitHub. | throwaway keys and dummy tokens only |
| `linux-check.sh` | Runs `selftest.sh` and the real Linux backends in a throwaway Debian container (see [Linux check](#linux-check)). `linux/` holds its image and in-container script. | throwaway keys generated in the container only |

The scripts need bash (3.2 is enough), `jq`, `openssl`, `curl`, `git`, `gh` and, for `request-review.py`, `assign-approvers.py`, `msw-state.py` and the re-classification stand-in it loads and `ancestor-decisions.py`, `python3`, with `yq` for `msw-state.py`, its re-classification stand-in and `ancestor-decisions.py`. `selftest.sh` also needs `shellcheck`, which it runs at severity `warning`: info and style notes differ between shellcheck versions (0.10 on Debian, 0.11 on Homebrew), so they do not fail it. Each key store needs its own tool:

| Key store | Needs |
| --- | --- |
| `keychain` | macOS `security` |
| `secret-service` | `secret-tool` (Debian and Ubuntu: `libsecret-tools`), a D-Bus session bus and a Secret Service provider such as GNOME Keyring or KeePassXC |
| `pass` | `pass` and `gnupg`, with an initialised store |
| `systemd-creds` | `systemd-creds`; systemd 256 or later for a non-root user |
| `file` | nothing beyond coreutils and `find` |

`linux-check.sh` needs Docker.

## Key store

`key-store.sh` keeps the key in one of five backends. Each takes the value on stdin and gives it back on stdout, so the key is never in argv or a temporary file.

| `MSW_KEY_STORE` | Where the key is kept | Chosen |
| --- | --- | --- |
| `keychain` | the login Keychain: a generic password with service `<service>`, the client id as account and the label `<slug> GitHub App private key`, base64-encoded (the keeper's: its own service and label) | automatically on macOS |
| `secret-service` | the default Secret Service collection: an item with attributes `service` and `account` | automatically when `secret-tool` is on `PATH` and there is a session bus (`DBUS_SESSION_BUS_ADDRESS`, or a socket at `$XDG_RUNTIME_DIR/bus`) |
| `pass` | the entry `mintswarm/<service>/<client id>` in the password store | automatically when `pass` is on `PATH` and `${PASSWORD_STORE_DIR:-~/.password-store}/.gpg-id` exists |
| `systemd-creds` | `~/.config/mintswarm/credstore/<service>@<client id>.cred`, encrypted with the host key (and the TPM2 when there is one; `--user` for a non-root user); read from `$CREDENTIALS_DIRECTORY/<service>@<client id>` first | only when set explicitly, or when `$CREDENTIALS_DIRECTORY` already holds the credential |
| `file` | `~/.config/mintswarm/keys/<service>@<client id>`, **unencrypted**, mode 0600 in a 0700 directory | only when set explicitly |

**Which store is used.** `create` and `rotate` choose the store and record it as `key_store` in `bee-app.json`; after that, `mint-token.sh` reads the key only from the recorded store and ignores `MSW_KEY_STORE`, so it never reads from a different store than the one written to. The choice is `MSW_KEY_STORE` when set, and fails if that store is not available here. Otherwise it is the first available in the order of the table above, without `systemd-creds` unless `$CREDENTIALS_DIRECTORY` holds the credential, and never `file`. When nothing is available the command fails and lists the values of `MSW_KEY_STORE`; it never falls back to the file. A `bee-app.json` without `key_store`, as written before key stores existed, means `keychain` on macOS and is an error elsewhere.

- `key-store.sh backend` prints the store that would be chosen here; `jq -r .key_store ~/.config/mintswarm/bee-app.json` shows the one in use.
- To choose one: `MSW_KEY_STORE=<name> store-credentials.sh rotate PEM_PATH` (or `create`).
- **Moving to another store:** run `rotate` with the new `MSW_KEY_STORE`; once a token mints with the new key, delete the old item, as `rotate` prints: `MSW_KEY_STORE=<old> key-store.sh delete "$(jq -r .keychain_service "$MSW_APP_CONFIG")" "$(jq -r .client_id "$MSW_APP_CONFIG")"`. `rotate` leaves the old item where it is.
- **A systemd user service** can take the key without decrypting it itself: `LoadCredentialEncrypted=<service>@<client id>:%h/.config/mintswarm/credstore/<service>@<client id>.cred` in the unit, with the config's `keychain_service` and `client_id` written out (a unit file runs no shell), puts it in `$CREDENTIALS_DIRECTORY`, which `key-store.sh` reads first.
- **The file store is the weakest:** the key is plain text on disk, protected only by its mode. It is never picked automatically and every use prints a warning. It refuses the key file or the `keys` directory when either is a symlink, is not yours, or has any group or other permission. It also refuses when `~/.config` or `~/.config/mintswarm` is a symlink, the usual layout of a dotfiles manager, and when the `keys` directory is inside a git work tree, such as a home directory kept in git. It cannot tell whether `~/.config` is synced, for example by a cloud drive; keep `~/.config/mintswarm/keys` out of any sync.
- **`pass` commits** each change when the password store is a git repository; the entry is encrypted, but the commit is pushed wherever that store is pushed.
- **Unlock first.** Reading from a locked keyring needs an unlock prompt: on the desktop a dialogue opens; with no display the prompt may fail at once or wait for an answer that never comes. `key-store.sh` stops every `secret-tool` call after `MSW_KEY_STORE_TIMEOUT` seconds (default 10) and then fails with "the keyring is probably locked; unlock it first"; when the prompt fails at once, `get` fails at once. Either way it never falls back to another store. `pass` may start `pinentry`, which is not bounded the same way. Unlock the keyring or the gpg key before the session starts. Choosing a store never runs the store's tool, so `key-store.sh backend` never prompts.

**What has been verified where.** The Keychain backend on macOS (#14, with `security -i`; and the maintainer's existing item and `bee-app.json` with `key-store.sh`, minting a token and pushing with `push.sh`). Every backend against stubs in `selftest.sh`, including a `secret-tool` that never answers. In the [Linux check](#linux-check), whose runs are recorded on PR #40, against the real tools:

- GNOME Keyring in a D-Bus session: selection, a byte-exact round trip, `delete`, `rotate` then `mint-token.sh jwt`, and failing without the bus with no fallback.
- `pass` with a throwaway gpg key.
- `systemd-creds` as root with the host key, with the null key ruled out.
- The file store with GNU coreutils, including a file owned by another user.
- No key in any traced argv and no plaintext copy on disk.

A locked collection is checked against a stub `secret-tool` that never answers (`get` and `put` fail within the bound and the stub is stopped). Against GNOME Keyring it counts as verified only for a recorded run whose phase B shows `ok` for the locked step; a `skip` there means that run reached no locked collection, and the `note` line shows how `get` failed. Not verified yet, on a real Linux host:

- Secret Service: GNOME Keyring unlocked at login through PAM; KeePassXC's Secret Service integration (access prompts, a locked database); the desktop prompt on a locked collection; an SSH session without the desktop's bus (expected: a clear error, no fallback).
- `pass`: a real `gpg-agent` and `pinentry`, hardware keys, and the commit to a git-backed store.
- `systemd-creds`: `--user` as a non-root user on systemd 256 or later; a real user service reading `$CREDENTIALS_DIRECTORY` through `LoadCredentialEncrypted=`; TPM2 binding on a machine with a TPM, including PCR changes after firmware updates.

### Per-use confirmation

No App's key needs per-use confirmation: the keeper, like `mintswarm-dev-bee`, runs on a remote runner where nobody is at a dialogue to answer it. `create` and `rotate` store every key with plain `put`, without `--confirm`, and record `key_confirm` `none` in the App's config, on every platform and in every key store. A config without `key_confirm` means `none`; `rotate` refuses any other value, such as `keychain-acl`, storing nothing: delete the key-store item and set `key_confirm` to `none`, then rotate again.

`key-store.sh put --confirm SERVICE ACCOUNT [LABEL]` remains a capability of the keychain store that no App uses. It creates the Keychain item with no trusted application (`-T ""` on the stdin of `security -i`, and no `-U`), so every read of the value asks for confirmation in a dialogue, and a read with no GUI session, such as over SSH, fails. It refuses an item that exists already, rather than update it with an access list it cannot see; the check reads attributes only, so it never asks. Every other store refuses `put --confirm`. Answer such a dialogue with "Allow", never "Always Allow", which silently adds `security` to the item's trusted applications. Anyone who relies on it can check once, with a dummy item, that the real `security` behaves as described; `selftest.sh` checks it only against a stub:

```
printf 'abc\n' | key-store.sh put --confirm msw-selftest t
key-store.sh get msw-selftest t | cat          # asks; answer Allow; prints abc
key-store.sh get msw-selftest t | cat          # asks again; answer Deny; get fails
key-store.sh delete msw-selftest t
```

## Setup

The App already exists and is installed on `mintswarm/mintswarm`. On another machine, copy `bee-app.json` over, give the machine its own key (Rotation, steps 1 and 2) and then follow steps 3 to 5. On Linux the copied file names no key store, so choose one in step 2, for example `MSW_KEY_STORE=secret-service store-credentials.sh rotate ~/Downloads/mintswarm-dev-bee.<date>.private-key.pem`.

1. **Re-creating the App**, only if it is gone: `store-credentials.sh create bee .mintswarm/dogfood/github/manifests/mintswarm-dev-bee.json` (with `MSW_KEY_STORE` set to choose a key store). `create` refuses to overwrite an existing `bee-app.json`: move it aside first.
   1. Before anything else it checks the manifest, that `bee-app.json` does not exist and that a key store is available.
   2. It writes `~/.config/mintswarm/create-mintswarm-dev-bee.html` and starts listening on `127.0.0.1:8765`; when the port is taken it stops there and removes the page. Once it prints `listening on 127.0.0.1:8765; open … in the browser`, open the page in a browser signed in as an owner of the `mintswarm` organisation; it posts the manifest to GitHub, where you confirm the App's name.
   3. GitHub redirects to `http://127.0.0.1:8765/?code=…&state=…`, where `create` is listening. It accepts only a redirect with its own `state`, then converts the code, stores the key, writes `bee-app.json`, adds `bot_user_id` to it (or, when GitHub's bot user cannot be read, warns and prints the `bot-id` command to run next) and prints the key's fingerprint; compare it with the App's settings page. The client secret and webhook secret are discarded. With no matching redirect within `MSW_MANIFEST_TIMEOUT` seconds (default 600) it gives up; Ctrl-C stops it at once.
2. **Install the App** on `mintswarm/mintswarm` only (organisation settings, GitHub Apps, `mintswarm-dev-bee`, Configure).
   1. **Workflows permission**, the maintainer's step on GitHub, for an App created before its manifest asked for `workflows`, such as App 5874301: in the App's settings (organisation settings, Developer settings, GitHub Apps, `mintswarm-dev-bee`, Edit, Permissions & events, Repository permissions), set *Workflows* to *Read and write* and save. Then an owner of the `mintswarm` organisation accepts the updated permissions on the installation (organisation settings, GitHub Apps, `mintswarm-dev-bee`, Configure: review and accept the requested permissions; owners are also emailed); until then the installation lacks the permission and minting a token that asks for it fails.
   2. Check it, without printing the token, after `git fetch origin <work branch>`: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo mintswarm/mintswarm --permissions '{"contents":"write","workflows":"write"}' >/dev/null && echo ok`. Do this before the first push that touches `.github/workflows/`; ordinary pushes ask only for `contents: write` and do not depend on it.
3. **Bot commit identity:** from any worktree of the repository, `bot-identity.sh install`. It needs `bot_user_id` in `bee-app.json`; a copied file without it gets it with `store-credentials.sh bot-id`. Check with `bot-identity.sh status` on a `mintswarm/*` branch.
4. **Check the token works:** `bot-gh.sh api repos/{owner}/{repo} --jq .full_name` prints `mintswarm/mintswarm`.
5. **Run the self-test** after changing any script: `selftest.sh`. Its re-classification `split` cases and its `msw-state.py short-title read` and `set` cases read the analysis frontmatter, so they need `MSW_RUST_BIN` set to a built `mintswarm-runner` (`make -f Makefile cargo-build -- -p mintswarm-runner`, then `MSW_RUST_BIN=build/target/debug/mintswarm-runner`, as the `github-selftest` gate runs it); without it they print `skip`.

The include from step 3 makes every commit on a checked-out `mintswarm/*` branch the bot's, including the maintainer's own: those branches are reserved for the factory. It does not apply where `HEAD` is detached: on a detached checkout, and in commands run by a separate git process during a rebase, such as `rebase --exec` or `rebase --continue` after a conflict. The commits the rebase itself rewrites are the bot's. For the other cases, give the identity explicitly:

```
git -c user.name='mintswarm-dev-bee[bot]' -c user.email='359856778+mintswarm-dev-bee[bot]@users.noreply.github.com' rebase --continue
```

`tool push` refuses any commit that is not the bot's, so a slip is caught before it leaves the machine.

## Rotation

1. In the App's settings on GitHub, generate a new private key. The browser downloads `mintswarm-dev-bee.<date>.private-key.pem`.
2. `store-credentials.sh rotate ~/Downloads/mintswarm-dev-bee.<date>.private-key.pem`. It stores the key under the same service and account in the recorded key store (or in `MSW_KEY_STORE` when set), reads it back to compare fingerprints, updates `key_fingerprint`, `key_store` and `key_confirm` in `bee-app.json`, deletes the downloaded file (`--keep` keeps it) and prints the fingerprint.
3. Mint a token with the new key: `bot-gh.sh api repos/{owner}/{repo} --jq .full_name`.
4. Only then delete the old key in the App's settings, matching it by fingerprint.

Before the first `create` or `rotate` on a machine, check once that the key store works, with a dummy item (add `MSW_KEY_STORE=<name>` to each line to check a store other than the one chosen automatically):

```
key-store.sh backend                                   # the store that will be used
printf 'abc\n' | key-store.sh put msw-selftest t
key-store.sh get msw-selftest t | cat                  # prints abc; get refuses a terminal
key-store.sh delete msw-selftest t
```

## Keeper

The keeper, `mintswarm-dev-keeper` (id 5934949) here, is the landing identity of #29, the App that merges pull requests into the work branch (`master` here), and the control plane's App: it receives the repository's webhook (`crates/server/README.md`). It is a separate App so that its key, the only one allowed to bypass the rulesets on the work branch, the pull-request ruleset and `mintswarm-landing`, is never the runner's. The plane's keeper squash-merges the job PRs a person approved itself, in `serve` (Session procedure, step 13; `docs/architecture/approvals.md`, "The keeper's merge"). Glossary PRs and judged landings stay with `mintswarm-server tool land` (Session procedure, step 18, and `msw-judged-land`; `crates/server/README.md`, "Landing a pull request as the keeper"), the keeper's land operation: with a token minted per kind of call from the keeper's config, it refuses unless the PR is open, not a draft, into the work branch, from a `mintswarm/<issue>-*` head (`mintswarm-glossary/*` with `--glossary`) in the repository (compared ignoring ASCII case), at the approved sha, with no `hold` label in any case, mergeable without conflict, with each check `required_ci` names (`gates` here) by `github-actions` on the head, every check run, check suite and status passed (`skipped` passing only outside those checks' suites) but the keeper checks (the suites of the Apps in `tracker.actions.merge.apps`, and their runs other than those `tracker.actions.merge.required_checks` names, here `mintswarm/cla`, which must pass when present), no unresolved review thread, and the approval steer naming the sha with no later steer, or for a glossary PR the glossary workflow's conditions (step 18). Before the thread check it resolves the bee's threads that an address round answered `fixed` or a later passing review round accepted, read from the job's artefacts by number. It reads every fact again right before the squash merge, refusing if any changed. `mintswarm-server comment`, which posts the session's keeper comments, `mintswarm-server assign|release`, which assign and release the owner for every wait, the PR assign aside, which runs `assign-approvers.py` as the keeper (Session procedure, step 5), `mintswarm-server request-review`, which requests a PR's review from its code owners (Session procedure, steps 3, 4 and 10), and `mintswarm-server token --role keeper`, the session's minter, act as it with the config `MSW_KEEPER_CONFIG` names (default `~/.config/mintswarm/keeper-app.json`) and refuse the bee's; `mint-token.sh` and `bot-gh.sh` can act as it with `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json`.

| | |
| --- | --- |
| Permissions | `contents`, `pull_requests`, `issues`, `issue_types` and `issue_fields` write; `checks` write, for its `mintswarm/*` check runs such as `mintswarm/cla`; `actions` write, to approve a fork pull request's pending workflow runs (`POST /repos/{owner}/{repo}/actions/runs/{run_id}/approve`); `statuses` and `metadata` read; organisation `members` read, so that the keeper sees private organisation membership, without which GitHub shows a member's `author_association` as `CONTRIBUTOR`; the webhook receiver's events; a webhook URL and secret set by hand in the App's settings; private (`manifests/mintswarm-dev-keeper.json`) |
| Config | `~/.config/mintswarm/keeper-app.json` (`MSW_KEEPER_CONFIG`), never `bee-app.json`; its slug must be in `tracker.actions.merge.apps` |
| Key | the service `keeper-app.json` names as `keychain_service` (`<slug>-private-key` when `create` made it; ours keeps the service it was created with), the client id as account, label `<slug> GitHub App private key`; stored without per-use confirmation (`key_confirm` `none`), in the same key stores as the bee's but under its own service, and never in the bee's item or config |

**Creating it**, on the maintainer's machine:

```
.mintswarm/dogfood/github/store-credentials.sh create keeper .mintswarm/dogfood/github/manifests/mintswarm-dev-keeper.json
```

It runs as for `mintswarm-dev-bee` (Setup, step 1), with a browser signed in as an owner of the `mintswarm` organisation, and stores the key in `MSW_KEY_STORE` when set, otherwise in the first available store. It refuses to start when `keeper-app.json` exists and when `MSW_KEEPER_CONFIG` points at the bee's config. If GitHub answers for another App, nothing is stored. If only the bot user lookup fails, the key and `keeper-app.json` are stored without `bot_user_id`, and `create` prints the `bot-id` command that records it. Whenever it fails after the code was used, the App exists on GitHub without a usable setup here: it prints the App's id and says to delete that App and run `create` again, and, when the key had been stored already, the `key-store.sh delete` command for its item. Compare the printed fingerprint with the App's settings page.

**Rotation:** generate a new key in the App's settings, then rotate; the item is replaced in place:

```
MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json store-credentials.sh rotate ~/Downloads/mintswarm-dev-keeper.<date>.private-key.pem
```

**The maintainer's admin steps:** steps 1 to 6 are needed before the first landing in the session, and step 7 after the keeper's first `mintswarm/landing`. They need the organisation's admin rights, so the scripts never run them:

1. **Create** the App, as above.
2. **Install** `mintswarm-dev-keeper` on `mintswarm/mintswarm` only: organisation settings, GitHub Apps, `mintswarm-dev-keeper`, Configure, "Only select repositories".
3. **Allow it to bypass the pull-request ruleset on the work branch (`master` here), for pull requests only.** In the repository settings, Rules, Rulesets, the ruleset that targets the work branch and requires a pull request: under Bypass list, add `mintswarm-dev-keeper` and set it to "For pull requests only". Through the API this is one entry in the ruleset's `bypass_actors`, with the keeper's App id from `keeper-app.json`:

   ```
   {"actor_type": "Integration", "actor_id": <app id>, "bypass_mode": "pull_request"}
   ```
4. **Create the ruleset `mintswarm-glossary-branches`** (id 28353558 here), before the first glossary PR (Session procedure, step 18). It targets `refs/heads/mintswarm-glossary/**`, with the rules creation, update and non_fast_forward, and its only bypass actor is the bee, `mintswarm-dev-bee` (id 5874301 here, the `app_id` of `bee-app.json`), set to "Always". Only the bee can then write a glossary branch, which is what lets `mintswarm-server tool land --glossary` trust the head branch rather than a label. Through the API, `POST repos/mintswarm/mintswarm/rulesets` with:

   ```
   {"name": "mintswarm-glossary-branches", "target": "branch", "enforcement": "active",
    "conditions": {"ref_name": {"include": ["refs/heads/mintswarm-glossary/**"], "exclude": []}},
    "rules": [{"type": "creation"}, {"type": "update"}, {"type": "non_fast_forward"}],
    "bypass_actors": [{"actor_type": "Integration", "actor_id": <bee app id>, "bypass_mode": "always"}]}
   ```

5. **Create the ruleset `mintswarm-branch-deletion`** (id 28353954 here). GitHub deletes a merged PR's head branch as the actor that merged it, and a ruleset's bypass list covers every rule in it, so the deletion of factory and glossary branches sits in a ruleset of its own. It targets `refs/heads/mintswarm/**` and `refs/heads/mintswarm-glossary/**`, with the deletion rule only, and its bypass actors are the bee and the keeper, both set to "Always". GitHub then deletes the head branch of a PR the keeper merged, as it does for the bee, and the keeper still cannot create, update or force-push one. `mintswarm-factory-branches` and `mintswarm-glossary-branches` keep creation, update and non_fast_forward with the bee alone. Through the API, `POST repos/mintswarm/mintswarm/rulesets` with:

   ```
   {"name": "mintswarm-branch-deletion", "target": "branch", "enforcement": "active",
    "conditions": {"ref_name": {"include": ["refs/heads/mintswarm/**", "refs/heads/mintswarm-glossary/**"], "exclude": []}},
    "rules": [{"type": "deletion"}],
    "bypass_actors": [{"actor_type": "Integration", "actor_id": <bee app id>, "bypass_mode": "always"},
                      {"actor_type": "Integration", "actor_id": <keeper app id>, "bypass_mode": "always"}]}
   ```

6. **The memory store's ruleset `mintswarm-memory-store`** names the keeper as its only bypass actor, in pull-request mode, so that only the keeper merges into `mintswarm-memories`, through PRs. `mintswarm-server project setup memories` creates it, with `mintswarm-memory-change-branches` for the bee, while the maintainer signs in through the envoy (see `crates/server/README.md`).
7. **Later, the ruleset `mintswarm-landing`.** After the keeper's first completed `mintswarm/landing` on a PR into the work branch, and within seven days of it, the maintainer runs the setup step, signing in through the envoy:

   ```
   mintswarm-server project setup landing --setup .mintswarm/dogfood/project-setup.yaml --repo mintswarm/mintswarm
   ```

   It creates `mintswarm-landing` on `refs/heads/master`, with "Require status checks to pass" as its only rule. That rule requires `mintswarm/landing` from the keeper and each name the repository's `required_ci` lists (`gates` here) from github-actions, and the keeper is the ruleset's one bypass actor, in pull-request mode. It needs the keeper's skipped poster running in `serve`, or every PR into the work branch that is not a pipeline PR stays pending (Keeper checks, below; `crates/server/README.md`, "Requiring the landing check on the work branch").

**Never add it to `mintswarm-factory-branches`**, the ruleset on `mintswarm/**`: the keeper lands pull requests and never writes factory branches. **Never add the keeper to `mintswarm-glossary-branches`** either: it lands glossary PRs and never writes their branches. Its one bypass on those branches is delete-only, through `mintswarm-branch-deletion` (step 5), so that GitHub can delete the branch of a PR it merged.

**Kill switch:** remove the keeper from the bypass lists of both work-branch rulesets, the pull-request ruleset and `mintswarm-landing`, to stop at once the landings that need its bypass: GitHub then refuses those merge calls, so the judged and glossary landings of `mintswarm-server tool land` exit 1 and merge nothing. A PR a person approved can still merge without the bypass, since it meets both rulesets once the keeper sets `mintswarm/landing` to `success`, so uninstall the App from `mintswarm/mintswarm` as the hard stop. Neither needs its key.

## Session procedure

The session runs these procedures through its session skills under `.claude/skills/`, one Claude Code skill per procedure, each user- and model-invoked (`/msw-<procedure>`), with an `allowed-tools` entry naming exactly the one script it runs:

| Skill | Steps it runs | Entry script |
| --- | --- | --- |
| `msw-new-job` | a job's worktree, `inputs/issue.md` (and `--refresh`), Pipeline state, steps 5, 12 and 17; with `--review`, the review job of an artefact review round, step 23 | `new-job.sh` |
| `msw-save-output` | saving an analysis, plan, design or decomposition and handing it over (**Job inputs**); with `plan-floor`, the plan floor's first run, once the plan has left the artefact review rounds (step 23); step 12 | `save-output.sh` |
| `msw-commit` | step 15 | `commit.sh` |
| `msw-plan-package` | the plan decision, shadow record, TL;DR and approval package (`.mintswarm/dogfood/plan-approval/README.md`), steps 9 and 16 | `plan-package.sh` |
| `msw-judged-plan` | a judged-80 plan approval, steps 14 and 16 | `judged-plan.sh` |
| `msw-record-approval` | step 14, the facts of the plane's approval and rejection records of plans, designs and decompositions | `record-approval.sh` |
| `msw-ship` | **First push (ship)**, then the dependency inputs; posts `mintswarm/gates` `success` or `failure` on the pushed head from the gates round kept there | `ship.sh` |
| `msw-address` | **Address round (address)**, then the dependency inputs; posts `mintswarm/gates` as `msw-ship` does, and `mintswarm/address` `success` on the reviewed commit, titled with the new commit, for a round that answers a kept review round | `address.sh` |
| `msw-post-review` | a review round's artefact, PR review and inline findings, and keeping the round; posts `mintswarm/review` `success` or `failure` on the reviewed commit, with the findings as annotations, and marks the round the next address round answers | `post-review.sh` |
| `msw-pr-ready` | steps 3 and 4; posts `mintswarm/landing` `success` or `action_required` on the landing head from the judged landing's dry run | `pr-ready.sh` |
| `msw-landing-pre` | landing steps 2 and 3 (`.mintswarm/dogfood/landing/decision.py`); posts `mintswarm/landing` `in_progress` on the candidate head | `landing-pre.sh` |
| `msw-landing-post` | landing steps 5 and 6, step 16; posts `mintswarm/landing` `failure` on the landing head on an unwaived floor hit, and otherwise, on a PR no longer a draft, `success` or `action_required` from the judged landing's dry run | `landing-post.sh` |
| `msw-check` | right before a review or address stage is dispatched: posts `mintswarm/review` `in_progress` on the commit under review, or `mintswarm/address` `in_progress` on the reviewed commit for a round that answers a kept review round | `check.sh` |
| `msw-judged-land` | a judged landing through `mintswarm-server tool land --judged`, steps 6 and 13 | `judged-land.sh` |
| `msw-land` | step 14 for a PR the keeper merged, step 18's landing with `--glossary`, and step 6 | `land.sh` |
| `msw-judged-decomposition` | a judged-80 decomposition approval and the children, step 11 | `judged-decomposition.sh` |

**Keeper checks.** The session posts the PR's keeper stage checks, `mintswarm/gates`, `mintswarm/review`, `mintswarm/address` and `mintswarm/landing`, at the steps the table names, all through `msw_check_run` of `msw-new-job/common.sh`, which runs `mintswarm-server check-run` as the keeper. The titles, and the review's summary, are the templates under `.mintswarm/pipelines/templates/checks/`, rendered with `tool template render --strict` over the stage's record and a session-data JSON (the job, the round, `pipeline.review.max_rounds` and the state); the other checks' summary is the title and the details URL. The landing verdict, `success` or `action_required` from the judged landing's dry run, is posted by `msw-pr-ready` on the first landing pass, when the PR goes ready, and by `msw-landing-post` on each later pass, when the PR is no longer a draft. The external id is `mintswarm-<issue>-<slug>/gates-K`, `/review-N`, `/address-N` or `/landing`; the details URL is the round's published artefact (none for gates and the review's `in_progress`); and the text of each conclusion is the stage record's JSON (the CTRF report, the review or address frontmatter, `landing.json`), replaced by one line naming where it is when it is over GitHub's 65,535 characters. `mintswarm/address` is posted only for an address round that answers a kept bee review round: `msw-post-review` writes the round to `.mintswarm/job/address-due` when it keeps it without `--no-address`, and `msw-check` and `msw-address` post only while that file holds the round and the newest kept round is that review round with its `review.md`; gate-fix, human-review and rebase rounds post none. A post that fails prints `check not posted: …` and never stops the job.

`mintswarm/landing` is a required check on the work branch once admin step 7 (Keeper) has created `mintswarm-landing`. The keeper's skipped poster, in `serve`, posts it `skipped` on every PR into the work branch that is not a pipeline PR: people's, glossary and fork PRs. On a pipeline PR a person approved, the keeper sets it to `success` on the head right before its squash merge, and sets it back when the merge lands nothing (`docs/architecture/approvals.md`, "The keeper module").

A helper several skills share lives in the directory of one owner skill, listed once in `MSW_HELPERS` of `msw-new-job/common.sh`; the others reach it through `msw_helper`:

| Helper | Owner skill | Callers |
| --- | --- | --- |
| `common.sh` | `msw-new-job` | every skill script, sourced first |
| `pipeline-state.py` | `msw-new-job` | new-job, and through `msw_pipeline_state` save-output, plan-package, judged-plan, record-approval, pr-ready, judged-decomposition, finish |
| `deps.sh` | `msw-ship` | ship, address |
| `keep.sh` | `msw-post-review` | post-review |
| `plan-record.sh` | `msw-plan-package` | plan-package, judged-plan |
| `package.py` | `msw-plan-package` | plan-record, plan-package, judged-plan, judged-decomposition |
| `finish.sh` | `msw-land` | land, judged-land |
| `preconditions.py` | `msw-judged-land` | judged-plan, judged-decomposition, landing-pre, and its `identities` record-approval and land |

Every refusal prints a `refused: <code>` line to stderr, then a human message, and exits 1. The code is the contract: callers and tests match only the code, and the wording beside it may change. Any other failure exits 2; `landing-pre.sh` exits 3 while a check in the assembled landing facts is still running, a wait rather than a refusal. `judged-land.sh` passes the refusals of `mintswarm-server tool land --judged` through instead: their `refused:` lines name the keeper's reasons, and the script exits with the subcommand's code, 1 for a refusal or a failure reaching GitHub and 2 for a usage or config refusal, such as a base config that gives no judged landing policy.

| Code | Meaning | Printed by |
| --- | --- | --- |
| `factory-branch` | the script's checkout is on a `mintswarm/*` or `mintswarm-glossary/*` branch, or its branch cannot be read | `common.sh`, for the five merge and approval scripts |
| `no-job-dir` | the job has no `.mintswarm/job/` under the main checkout's `.mintswarm/worktrees/` | `common.sh` |
| `unknown-helper` | a helper name not in `MSW_HELPERS` | `common.sh` |
| `document-invalid` | a document is neither a saved stage document, which opens with its frontmatter, nor a transcript, or `tool save-output` refuses it | `common.sh`, for save-output, plan-package, judged-plan and judged-decomposition |
| `job-exists` | the job's worktree is there already | new-job |
| `round-mismatch` | `outputs/review.md` is not the round given | post-review |
| `no-result-record` | `outputs/review.result.json` is missing beside the saved review | post-review |
| `pr-not-found` | no PR has the job's head branch | pr-ready, post-review, landing-pre, landing-post, judged-land |
| `no-landing-record` | `outputs/landing-record.binding` is missing or holds no artefact number | judged-land |
| `no-plan-approval` | the issue has no keeper `plan approved` record naming its approver | landing-pre |
| `not-a-record` | the comment is not a keeper approval or rejection record on the issue | record-approval |
| `pr-not-merged` | the PR is not merged, or has no keeper merge-ready record at its head | land |
| `branch-not-deleted` | the merged PR's head branch is still there after the bee's DELETE | land, also `--glossary` |
| `review-partial` | an approval group's own code owners could not be asked for review; the tracker writes stand, and the skill is not run again for it | pr-ready |
| `digest-mismatch` | the approved file is not the record's digest; the record was made from another judge's document, or at another head; or the job has a newer head than its landing | `preconditions.py`, and pr-ready for the newer head |
| `record-tool` | the decision record is not the expected tool and version | `preconditions.py` |
| `base-mismatch` | the plan decision read another base than the job's | `preconditions.py` |
| `floor-hit` | a floor rule outside the waived ones hit, or the floor layer is unusable | `preconditions.py` |
| `floor-failed` | the decomposition floor did not exit 0 | `preconditions.py` |
| `low-confidence` | the judgement is unusable, or its confidence is not an integer of at least 80 | `preconditions.py` |
| `hard-trigger` | a hard trigger other than `credentials` | `preconditions.py` |
| `unsafe-verdict` | the judge gives an unsafe safety verdict, or the return of an earlier one is not answered yet | `preconditions.py`, for judged-plan, plan-package, landing-post and pr-ready; an open return also for save-output `plan-floor` and landing-pre |
| `missing-verdict` | a protected path, one a glob of `pipeline.landing.protected_paths` matches, or a listed waived hard trigger has no safety verdict | `preconditions.py`, for judged-plan, plan-package, landing-post and pr-ready |
| `unanswered-question` | a `blocking-questions` hit no keeper Q&A record answers word for word | `preconditions.py` |
| `related-stop` | the plan's or the decomposition's related list holds a `duplicate` or `contradicts` row, whether or not a question names it | `preconditions.py` |
| `unreadable-input` | an input the check cannot read; every check fails closed on it | `preconditions.py`, and `msw_check` when a check printed no code |
| `usage` | the check's arguments are wrong | `preconditions.py` |

- **Which copy runs.** A session uses the skills of the checkout or worktree it runs in, as the maintainer decided (https://github.com/mintswarm/mintswarm/issues/1113#issuecomment-7351833985), so skills can be tried out in a worktree. Every script resolves its root from its own location (`git -C <its directory> rev-parse --show-toplevel`) and reaches its helpers and the dogfood scripts by absolute path from there, never from the shell's directory. The twelve non-merging skills run `bash .claude/skills/<skill>/<script>` from the checkout's root.
- **The five merge and approval skills** (judged-land, land, record-approval, judged-plan and judged-decomposition) name their script through `${CLAUDE_SKILL_DIR}`, so the copy beside the skill Claude Code loaded runs, whatever the shell's directory. If a Claude Code version does not substitute it, they fall back together to the relative form, with an instruction to `cd` first to the checkout the skill was loaded from. Their scripts refuse with `factory-branch` before any write when their checkout is on a factory branch, which catches an accidental run of a job's copy but not an edited copy.
- **Residual risk.** No check proves a copy is unedited: if Claude Code loads a job worktree's skills, an edited merge or approval script there runs under its skill's one-turn grant, and a person's own worktree or the main checkout runs whatever it holds. Stage subagents have no `Skill` tool and there is no standing `Bash` rule, so no subagent gets a pre-approved script. The remaining guards are review and the safety verdict: every change to `.claude/skills/` and `.claude/settings.json` is a protected path of `pipeline.landing.protected_paths`, which the keeper lands on the judged path only with a safe verdict of the landing judge, so it can land with no person reading it.
- **Settings.** `.claude/settings.json` holds only `Skill(<name>)` and `Skill(<name> *)` rules for the seventeen skills. A skill's `allowed-tools` lets its script run during the turn that invokes it, and no script's steps cross turns: each finishes within its invoking call, and a resume re-invokes the skill. A standing relative `Bash` rule would pre-approve whatever a job worktree holds at that path for every agent with `Bash`, so none is written, and the five merge and approval scripts never get one.
- **The judged checks.** A judged landing's policy is the base config's: the threshold of `approval.landing`, and the waived floor rules, waived hard triggers and protected paths (the globs of the files the judged paths run or trust) of `pipeline.landing`, which `mintswarm-server tool land --judged` reads at `--base`. The plan and decomposition paths' judged-80 policy (threshold 80, the waived `credentials` trigger, the waived floor rules `require-human-paths`, `require-human-components`, `component-scope`, `no-component`, `limit-files`, `limit-lines`, `limit-new-files` and `gate-changes`, and a plan's blocking questions answered by a keeper Q&A record) are constants of `.claude/skills/msw-judged-land/preconditions.py`, whose plan check matches the footprint against the same protected globs, read from the config at the job base. On both paths a protected path, and a waived hard trigger the judge lists, needs the judge's safe safety verdict ("Returned verdicts" below). Its `selftest.py` is the `session-skills-selftest` gate.
- **Glossary PRs.** Proposing a glossary PR stays the documented `tool glossary propose` command of step 18; `msw-land --glossary` lands it.

Every push, PR, issue and artifact the session makes as the runner goes through these scripts, or through the runner tools `mintswarm-runner tool ship`, `tool address` and `tool pr open`, with every artefact through `publish.sh` (step 5; `.mintswarm/dogfood/README.md`, "Ship", "Address" and "Artefacts and PRs"); plain `git push` and plain `gh` are never used for factory work.

The session mints its bee tokens with `mintswarm-server token` (`crates/server/README.md`), run after `git fetch origin <work branch>` through the work-branch checkout's `runner-at-base.sh --server --head origin/<work branch>` (`.mintswarm/dogfood/README.md`, "Running a ported tool"), so the minter is built at the work branch's tip. Each mint captures the token into `msw_token` and chains its command with `&&`, so a failed mint runs nothing rather than the command with an empty token.

**First push (ship):** a job's first push, draft PR, handoff artefact, Pipeline state and `in review` state are one `tool ship` run (`.mintswarm/dogfood/README.md`, "Ship"). After `git fetch origin <work branch>`, with the job worktree as the working directory and the staged work in its index, run it through the work-branch checkout's runner-at-base.sh, with one token:

```
msw_token="$(bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo <repo> \
  --permissions '{"contents":"write","pull_requests":"write","issues":"write"}')" && MSW_TOKEN="$msw_token" \
  bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --work-dir <work-branch checkout>/build/runner ship --worktree . --repo <repo> --issue <issue> \
  --branch mintswarm/<id>-<slug> --work-branch <work branch> --title 'feat(<components>): …' \
  --body-file <file> --handoff <saved document or transcript> [--round N] [--refs]
```

The body file is written as step 2 says: the session saves the implement reply first, renders the handoff's verification rows from that saved handoff onto the PR description, and passes the same saved handoff to `--handoff`. When the change touches `.github/workflows/`, add `"workflows":"write"` to the token and `--workflows-write`; with external steps (step 8), add `--refs`. Then run the dependency-inputs step, which ship neither produces nor reads. Steps 1, 2 and 12 stay the forms for pushes, PRs and state writes outside ship and address. A ship that fails on authentication is rerun with a freshly minted token and resumes at the failed step.

**Address round (address):** each address round's commit, review inputs, push, the review threads of the findings it fixed resolved, the round's `address` artefact and `in review` state are one `tool address --worktree . N` run (`.mintswarm/dogfood/README.md`, "Address"). After `git fetch origin <work branch>`, with the job worktree as the working directory and the round's staged work in its index, run it through the work-branch checkout's runner-at-base.sh, with one token:

```
MSW_TOKEN="$(<work-branch checkout>/.mintswarm/dogfood/github/mint-token.sh token '{"contents":"write","pull_requests":"write","issues":"write"}')" \
  bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --work-dir <work-branch checkout>/build/runner address --worktree . N --repo <repo> --issue <issue> \
  --branch mintswarm/<id>-<slug> --work-branch <work branch> --title 'feat(<components>): …' \
  --address <saved document or transcript>
```

After a rebase round, fetch the branch's old tip and add `--force-with-lease=<sha the branch has on GitHub>`; without it address never forces (`.mintswarm/dogfood/README.md`, "Address", **Force**). When the change touches `.github/workflows/`, add `"workflows":"write"` to the token and `--workflows-write`. Then run the dependency-inputs step, which address neither produces nor reads. An address round that fails on authentication is rerun with a freshly minted token and resumes at the failed step.

**Merge triage:** after a merge or rebase round that resolved conflicts with the work branch (step 15), the re-review starts with a merge triage on the cheap model, never with a full review. Gates still run on the merge as on any push. With the job worktree as the working directory:

1. Write the inputs under `.mintswarm/job/inputs/`: `merge.patch`, the merge's `git show --cc <merge commit>` or, for a rebase round, the range-diff of the old and new branch; `resolutions.md`, one entry per conflicted path and how it was resolved; `work-branch.patch`, `git diff <old merge base> <new merge base>` limited to the paths the change touches and to `AGENTS.md`, `CONTRIBUTING.md`, `docs/conventions/` and `.mintswarm/config.yaml`; with `issue.md` and `vcs.json` as for review.
2. Dispatch `msw-merge-triage`.
3. Save its reply with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh save-output --round N <transcript> .mintswarm/job/outputs/merge-triage.md`, N being the next review round.
4. Publish it with `publish.sh --issue <issue> --result .mintswarm/job/outputs/merge-triage.result.json` (step 5).
5. Keep it as review round N: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> keep-round --worktree . review N --head SHA --rounds DIR --merge-triage`, SHA being the merge head.

Then route on its frontmatter's `verdict`:

- `clean`: the re-review has passed; the kept round reads as a passed review round on the merge head (`.mintswarm/dogfood/landing/README.md`, "Collect the facts").
- `investigate`: lay the triage out with `tool job-inputs` (**Job inputs**) on `.mintswarm/job/outputs/merge-triage.result.json`, which puts it at `.mintswarm/job/inputs/artefacts/merge-triage.md`, write `.mintswarm/job/inputs/merge-review.md` holding the one line `Points: artefacts/merge-triage.md`, and dispatch `msw-review` as review round N+1. It judges only the triage's points, never the whole change, and its findings go through the usual post-review and address loop; each later review round of that loop gets the same `merge-review.md`.
- `failed`: re-run the triage once with the failure named. When it fails again, write `merge-review.md` holding `Points: resolutions.md` and dispatch `msw-review` scoped to the resolutions, each listed resolution a point, and keep no triage round.

The scoped review is keyed on `merge-review.md` alone: a review round without it reviews the whole change. When the merge re-review ends, on a `clean` triage kept or on a scoped review round that passes and is kept, remove `merge.patch`, `resolutions.md`, `work-branch.patch` and `merge-review.md` from `.mintswarm/job/inputs/`, and `merge-triage.md` with its `merge-triage.result.json` from `.mintswarm/job/inputs/artefacts/`, so no leftover input reaches a later round.

A kept merge triage round takes a review round number but does not count against `pipeline.review.max_rounds`: the cap covers the rounds of the review stage only, those whose kept directory holds `review.md`, and after a landing return only those numbered above the `review_round` in the newest landing return's `return.json` (**Returned verdicts**). The scoped review rounds after it count as any review round.

**Returned verdicts:** the assess and landing judges give a safety verdict, `safe` or `unsafe`, on each protected path (`pipeline.landing.protected_paths`) and on each waived hard trigger they list. An unsafe one returns the work to the stage that made it, and no person is asked. The scripts keep the return beside the job's kept rounds, as `returns/<stage>-<k>/` with `<stage>` being `plan` or `landing`, lay the judge's document out as `inputs/return-<stage>.md`, and refuse `unsafe-verdict` with the return's number. Until it is answered, every later script of that stage refuses with the same number, whatever a second judge run says.

- **A returned PR:**
  1. Dispatch `msw-implement`, which answers `inputs/return-landing.md` and nothing else.
  2. Run `msw-address` with the number of the review round in `inputs/artefacts/review.md`; a merge triage round does not change that number. `msw-check address` is not run for this round.
  3. Run an ordinary review round, unless nothing was committed, as after a dispute: the last review is then still current.
  4. Run `msw-landing-pre`, the landing judge and `msw-landing-post`.
- **A returned plan:**
  1. Dispatch `msw-plan`, which answers `inputs/return-plan.md` and nothing else.
  2. Save the revision with `msw-save-output plan`, and take it through the plan review rounds of step 23 from round 1.
  3. Run `msw-save-output plan-floor` and assess again, as for any plan.
- **The limit:** a plan is returned at most 3 times, and so is a PR, each counted on its own. The next unsafe verdict goes to a person. The count is never reset.
- **The review caps start afresh** after each return, so no review cap ends the loop first.
- **A missing verdict** refuses `missing-verdict` and names the subjects. Run the same judge once more, naming them in its dispatch. When the new document still lacks one, the work goes to a person, because the judge failed and not because of the path.

**Job inputs:** a job receives the documents earlier stages saved from their result records, through `tool job-inputs` (`.mintswarm/dogfood/README.md`, "Ported tools"); no step copies an artefact file by hand. Every skill save writes a result record beside the document it saves, and `msw-save-output` runs the tool on the record it saves. After `git fetch origin <work branch>`, with the receiving job's worktree as the working directory, run it through the work-branch checkout's runner-at-base.sh on the result record of each upstream document the stage reads, for a new job and again on a refresh, after an upstream document is saved again:

```
bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> job-inputs --worktree . \
  <upstream worktree>/.mintswarm/job/outputs/<name>.result.json ...
```

For each record it copies the one document the record lists, checked against the record's sha256, into `.mintswarm/job/inputs/artefacts/` under the document's file name, with the record beside it. It is all or none: a sha256 mismatch, a record that does not list exactly one output, a relative recorded path with no upstream worktree, two records naming one file, or a target named `parent` or `rounds` exits 1; usage, a working directory without `.mintswarm/job`, or a record or document it cannot read exits 2; neither writes anything. It replaces only the files it writes. `issue.md`, `ancestors.md`, parent artefacts and the per-round inputs under `inputs/rounds/` keep their own steps.

1. **Push:** with the job worktree as the working directory, run `tool push` through the work-branch checkout's runner-at-base.sh:

   ```
   msw_token="$(bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo <repo> \
     --permissions '{"contents":"write"}')" && MSW_TOKEN="$msw_token" \
     bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --work-dir <work-branch checkout>/build/runner push --worktree . mintswarm/<id>-<slug> \
     --repo <repo> --work-branch <work branch>
   ```

   `<repo>` and `<work branch>` come from `.mintswarm/dogfood/project-setup.yaml`, and the token is never printed. `--work-dir` names the runner directory whose `run/tools.sock` the session's daemon serves, so the push reports its shape to the plane (`.mintswarm/dogfood/README.md`, "Ship"); ship and address pass it for the same reason. After a rebase, add `--force-with-lease=<sha the branch has on GitHub>`. On exit 2 with a `workflows: write` line, mint with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo <repo> --permissions '{"contents":"write","workflows":"write"}'` and add `--workflows-write`. No script runs from the job worktree's copy: the job branch is what is being pushed, and its scripts are not trusted. The token is minted before runner-at-base.sh may build the tool at the base, and a cold build can outlast it, so a push that fails for authentication is retried with a freshly minted token.
2. **Open the PR** as a draft with `tool pr open`, never with `gh pr create`, run through `runner-at-base.sh` (`.mintswarm/dogfood/README.md`, "Running a ported tool") with a bee token minted into `MSW_TOKEN` in the same shell:

   ```
   msw_token="$(bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo <repo> \
     --permissions '{"pull_requests":"write","issues":"write"}')" && MSW_TOKEN="$msw_token" \
     bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh pr --worktree . open --repo mintswarm/mintswarm \
     --head mintswarm/<id>-<slug> --base <work branch> --title 'feat(<components>): …' --body-file <file> \
     --issue <id> --config-commit "$(git rev-parse origin/<work branch>)" [--labels NAMES]
   ```

   `<components>` is the issue's components, comma-separated in the issue's order with no spaces, for example `feat(domain,agents): …`.

   `<file>` is the PR description followed by the `## Verification` section the saved handoff's frontmatter renders to. When the implement stage's reply is still a transcript, the session saves it first, with the job worktree as the working directory, N being the implement round that produced the reply, the same N ship takes as `--round`, and renders from that saved handoff:

   ```
   bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh save-output --round N <transcript> .mintswarm/job/outputs/handoff.md
   bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render .mintswarm/job/outputs/handoff.md --key verification >><file>
   ```

   The handoff's prose holds no verification table, so the rows reach people only through this section. The same saved handoff is the file passed to `tool ship --worktree . --handoff` (First push).

   The tool prints the PR's number. A rerun for a branch that already has an open PR opens no second one: it labels that PR and prints its number. It records `pr_opened` for the issue, its item read with the repository config at `--config-commit`, through `project-setup.yaml` at that commit; exit 2 after the number names a PR that is open with the fact not recorded, which the session reports, opening nothing again.
3. **Request review:** `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> request-review --repo <repo> <number> --base <base commit>`, run as in step 5; it requests as the keeper and prints the logins requested. The reviewers are the code owners it chooses: user code owners of the approval groups of the paths the PR changes, none of whom can be dropped, from CODEOWNERS at the base, with the PR's author, bots and owners without write access left out. GitHub requests team code owners itself. On exit 3 the others were requested, but an approval group's own code owners could not be asked, and running it again does not change that: go on, report the group its note names to the maintainer, and do not retry (`crates/server/README.md`, "Requesting review as the keeper").
4. **Ready for review:** the PR is marked ready only after `msw-landing-post` has completed on its current head without refusing a return or a rerun (**Returned verdicts** above), which `msw-pr-ready` checks. This step runs when the draft step 2 opened becomes ready, after `bot-gh.sh pr ready <number>` and the request of step 3 run again, with exit 3 handled as there. Post one comment on the PR asking for approval, stating the plan and landing modes (`pipeline.plan.approval.mode` and `pipeline.landing.mode` at the base), with the full URLs of the plan artifact, the plan's `assessment` artifact when one ran (under plan `shadow` and `judged`), the approval package comment (or the auto-approval comment), in `shadow` mode of `pipeline.plan.approval` the plan's shadow-record comment, and, in `shadow` mode of `pipeline.landing`, the landing shadow-record comment. Under landing `human` no landing floor, stage or decision runs, and this comment is the change's package record. The landing sequence that posts it once review has passed (keep the round, collect the facts and, with `tool ancestor-decisions`, the ancestor decisions, run the landing floor, the landing stage and the landing decision, post the comment) is in the docstring of `.mintswarm/dogfood/landing/decision.py`. Then assign the PR, as the keeper (step 5), to the code owners `assign-approvers.py` chooses, which can differ from those requested: `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json assign-approvers.py assign <number> pr --base <base commit> --branch mintswarm/<id>-<slug>`, and add the PR to the attention list (step 21). A draft PR is not assigned until it is marked ready.
5. **Issues, comments and artifacts:** `bot-gh.sh api …` or `bot-gh.sh issue …`, except the comments that are evidence: approval records, steers, in-flight decisions, Q&A records and command answers (steps 11, 13, 14 and `.mintswarm/dogfood/plan-approval/README.md`). Each is posted as the keeper after `git fetch origin <work branch>`, with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> comment --repo <repo> --issue <number> --body-file <file> [--marker steer]`, `<repo>` as in the token passages; it mints the keeper's token itself and prints the comment's URL. Approval records carry their own marker lines and go without `--marker`. On exit 1 with a line saying the comment was posted, do not post it again (`crates/server/README.md`). A Python script that the step says to run as the keeper, the PR assign of `assign-approvers.py` and `msw-state.py verdict set`, runs with `MSW_APP_CONFIG` set to the keeper's config (`$MSW_KEEPER_CONFIG`, or `~/.config/mintswarm/keeper-app.json`) and `MSW_TOKEN` unset, so `bot-gh.sh` mints as the keeper; the skills do this with `msw_as_keeper` in `.claude/skills/msw-new-job/common.sh`, which first makes `keeper-gh.sh`'s checks and runs nothing when the keeper's config is missing, has no usable slug, is the bee's file or names the bee's slug. Every artefact the session publishes goes through `.mintswarm/dogfood/github/publish.sh`; nothing else creates or updates an artefact. It publishes as the bee, with `$MSW_TOKEN` or a token it mints with `'{"issues":"write"}'`, through `tool artefact` built at the work branch, in one of three forms:

   - `publish.sh --issue <issue> --result <path>.result.json`: a saved output, its kind and sha256 from the result record and its bytes, sent unchanged, from the `.md` beside it;
   - `publish.sh --issue <issue> --kind <kind> --file <file>`: an output no saver records, such as the plan-approval `decision.json`, the landing decision record `landing.json` or the landing stage's `landing.md`, sent in its canonical form;
   - `publish.sh --issue <issue> --state <file>`: the issue's pipeline state, updated in place.

   The helper names a published artefact by the rendered rule, `mintswarm-runner tool artefact-name --kind <kind> --issue <issue> --round <round>` (for example `Decision 850 r2`), never by a name the session types. The round is counted per issue and kind by the helper: it reuses the round already holding the same canonical bytes, so identical bytes are never published twice, and otherwise takes the first round no artefact carries; an artefact is never overwritten. It reads the artefact back by number and prints one binding line, `<kind> <sha256> <artefact number> <html_url>`, when the canonical sha256 of GitHub's body equals the bound one; on a mismatch it exits 1 with nothing on stdout, and the artefact it created stays as an unbound round. The pipeline state is the one exemption from rendered names: it has no artefact kind, keeps its one name, `Pipeline state`, and is updated in place by `--state`. The skills reach the helper through `msw_publish`, `msw_publish_kind` and `msw_publish_state` in `.claude/skills/msw-new-job/common.sh`; `tool ship` and `tool address` publish the handoff and address artefacts through the same core in the runner.
6. **Merged or closed:** `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> release --repo <repo> <number> pr`, run as in step 5, which removes the assignments the keeper or the bee made, then remove the PR from the attention list (step 21). An escalation after the last review round needs no new assignment, because the PR has been assigned since it became ready (step 4); the escalation comment gives the full URL of the last review round's artefact, and the PR's item on the attention list is replaced with the escalation (step 21).
7. **`needs_input`:** post one comment on the issue with the blocking questions and the full URL of the artefact that raised them, the questions rendered from the saved artefact's frontmatter with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <artefact path> --key questions`, then `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> --base <full commit id of origin/<work branch>> <issue> needs_input`, run as in step 5, which assigns the issue's owner as the keeper: its author, or the author of the nearest ancestor a person filed when a bot filed it, and prints that login. An issue with neither is unowned, and the assign assigns its root code owners instead, the individual logins of the last CODEOWNERS rule whose pattern covers every path, read at the `--base` commit, and prints theirs. When the maintainer has answered and the session resumes the job, run `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> release --repo <repo> <issue> needs_input` likewise. The assign adds the issue to the attention list and the release removes it (step 21). Exit 1 on an unowned issue whose CODEOWNERS at the base names no root code owners, on an owner walk that loops or ends at a login that is not valid, or with GitHub leaving the assignee unchanged, is reported to the maintainer and not retried (`crates/server/README.md`). On an implement reply that is `failed` for a missing component, add the component's label as the bee or the keeper, refresh `inputs/issue.md` with `new-job.sh --refresh`, and dispatch implement again, with no comment and no assignment.
8. **External steps:** when the plan's footprint has a non-empty `external_steps`, the PR body links the issue with `Refs #<issue>` instead of `Closes #<issue>`, so the merge leaves the issue open and it shows under "Assigned to me". After the merge, post one comment on the issue listing the steps, with the full URLs of the merged PR and the plan artifact, then `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> --base <full commit id of origin/<work branch>> <issue> external_steps`, run as in step 5, which assigns the issue's owner, as in step 7, with exit 1 handled as there. When the maintainer reports the steps done, run `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> release --repo <repo> <issue> external_steps` likewise, then `bot-gh.sh issue close <issue>`. The assign adds the issue to the attention list and the release removes it (step 21).
9. **Plan approval:** the issue's owner, as in step 7, is assigned when the plan's approval package is posted and released when the maintainer decides, as `.mintswarm/dogfood/plan-approval/README.md` describes, and the issue is added to the attention list and removed from it with them (step 21). The maintainer decides on the issue, with a command comment or the `plan approved` label, which the plane judges and records (step 14); a decision given in the session is posted on the issue as step 13 describes.
10. **Address round answering a human review:** when an address round that answers a human reviewer's `CHANGES_REQUESTED` review has been pushed with `tool address`, re-request review from that reviewer with the request of step 3, `runner-at-base.sh --server --head origin/<work branch> request-review --repo <repo> <number> --base <base commit>`, and check that the printed logins include them. It never skips a reviewer who has already reviewed. A printed reviewer was requested again whatever the exit code, 0 or 3; on exit 3 report the noted group as in step 3, and do not retry. For a reviewer it did not choose, such as one who is not a code owner, use instead:

    ```
    bot-gh.sh api --method POST repos/{owner}/{repo}/pulls/<number>/requested_reviewers -f 'reviewers[]=<login>'
    ```

    Then post one comment on the PR with the round's summary and the full URL of the address artefact, ending with the `## Responses` section the saved address document's frontmatter renders to, `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <saved address document> --key responses`, and assign the PR as the keeper with `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json assign-approvers.py assign <number> pr --base <base commit> --branch mintswarm/<id>-<slug>`, as in step 4, adding the PR to the attention list again (step 21). This step follows `CHANGES_REQUESTED` only, not a `COMMENTED` review. While a re-requested reviewer is still in the PR's `requested_reviewers`, their earlier approval or change request is not current: the PR is not merged, and the landing floor's `review-requests` rule is a hit. A first request, from step 3, is not a re-request and does not make it a hit.

11. **Decomposition:** an issue is split into children in this order.
    1. When the analysis of an implementation issue is published, run `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> reclassify split <issue> --repo <repo> --setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --analysis <path> --analysis-artefact <number from the analysis's binding line> --base <base commit>`, run as in step 5, with the analysis as published. It acts as the keeper and takes the types from the `kinds` of the tracker mapping at the base commit (`crates/server/README.md`). An exit of 1 or 2 is handled as `needs_input` (step 7). `kind: implementation` means no split: the issue goes on to plan.
    2. Update the `<!-- mintswarm: state -->` comment to the printed `state:` text, when one is printed.
    3. Dispatch decompose as a new job whose `issue.md` has the printed `kind:`, and hand it the analysis with the **Job inputs** step, on the analysis's result record. The analyse job's inputs are never edited. Once decompose's decomposition has passed the artefact review rounds (step 23), and before assess-decomposition runs, apply the decomposition floor from the decompose job's worktree: `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh decomposition-floor --worktree . --decomposition <path> --issue-document <issue.md path> --base <base commit>`. Exit 1 reruns decompose once, with the floor's reasons as a steer, and its revision goes through the rounds of step 23 again, the round count going on; a second hit, or exit 2, is handled as `needs_input` (step 7). A clean result goes on to the assessment, dispatched after step 20 gives it its tracker inputs and seed, and the decomposition approval package (item 4) states the floor's `floor: clean` line.
    4. The comment that asks the maintainer to approve the decomposition (the decomposition approval package) opens with the line `<!-- mintswarm: decomposition approval package -->`, then `Decomposition sha256: <sha256 from the decomposition's binding line>`, then, from the third line with no blank line before it, the binding list with the `decomposition` and `analysis` entries, both approved, each the kind, sha256 and artefact number of the binding line the publish helper prints for it (the analysis's got by publishing its result record again, which reuses its round), as "The approval package" in `.mintswarm/dogfood/plan-approval/README.md` lays the list out and `judged-decomposition.sh` writes it, then the printed `package:` line, when there is one, and ends with the Commands section `mintswarm-server approvals commands decomposition` prints. Once it is posted, run the `msw-package-request` skill with the issue, `decomposition` and the package's URL, which records the request, and add the issue to the attention list (step 21). Once the decomposition's assessment is saved and published, and before the package is posted, run `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json msw-state.py verdict set <issue> decomp <band> --base <base commit>`, as the keeper (step 5), with the band of the assessment's envelope: the `envelope.band` that `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter show <assessment path>` prints (step 16). The package's assessment and doubt lines are the output of `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <assessment path> --key envelope`. After its list items, the package holds the decomposition's related list, each overlaps, depends_on, blocks, supersedes, duplicate and contradicts row with its evidence, or `None.`: the output of `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter render <decomposition path> --key related`, as `judged-decomposition.sh` puts it in its package.
    5. Decompositions are always approved by a human. The maintainer answers the package with a comment whose first line is the command; each release below is followed by removing the issue from the attention list (step 21):
       - `approve`: the plane reacts to the command, posts the keeper's `decomposition approved` record and releases the issue (step 14). Once the plane-facts pass finds the record, file the children, as in the next item, with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> tool file-tickets <issue> --repo <repo> --setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --base <base commit> --record-url <the record's URL> --artefact <the decomposition artefact's number>`, run as in step 5. It runs the plane's `file_tickets` built-in as the keeper (`crates/server/README.md`), so no token goes in `MSW_TOKEN`. Record each `fact <issue> <json>` line it prints with `tool fact append --issue <issue> --json <json>`, whatever its exit. Its exit 3 (`outcome: partial`) means a write failed part-way: run it again, three rounds in all, as the pipeline's `partial: restart` does; a re-run files nothing twice. The `msw-record-approval` skill, run by the plane-facts pass, records the decision and the decomposed root. A decomposition the maintainer approves in the session is posted on the issue as their own `approve` comment (step 13), and the plane records it the same way. A filing that stops with any other non-zero exit, or after a third partial round, leaves the issue `escalated` (steps 7 and 12). Once every child is filed, set `implementing` with `field state set implementing`, as step 12 defines the write: a decomposed parent stays `implementing` until all its children are done, and `blocked` means open blocked-by dependencies only.
       - `changes`: release the issue with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> release --repo <repo> <issue> decomposition`, run as in step 5, apply the comment as a steer under "Decisions and notes" in a new decompose job's `issue.md` (with the line `<!-- mintswarm: steer -->`, as in `.mintswarm/dogfood/plan-approval/README.md`), hand it the previous decomposition with the **Job inputs** step, on that decomposition's result record, and run decompose again. The revision goes through the rounds of step 23 from round 1, then gets a new package, from item 4.
       - `reject`: the plane posts the keeper's `decomposition rejected` record and releases the issue; nothing more runs for it until the maintainer says otherwise.
    6. Before filing any child, the parent's type is checked. `tool file-tickets` (item 5) applies check-parent's rule itself, before any write, and exits 1 for a parent that is neither a plan nor a design issue. A child filed any other way is checked with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> reclassify check-parent <issue> --repo <repo> --setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --base <base commit>`, run as in step 5. On a refusal of either check, file nothing more and stop the job for a human as in step 7: post the refusal and run `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> assign --repo <repo> --base <full commit id of origin/<work branch>> <issue> needs_input`, run as in step 5, which assigns the issue's owner, with exit 1 handled as in step 7, and add the issue to the attention list (step 21). Each implementation child is filed with one `component:<name>` label per name in its `components` list. A child with `existing` set is not filed: it gets no sub-issue link, and its blocked-by links are written on the issue `existing` names.

12. **`msw-state`:** the session writes an issue's `msw-state` value, and its short title, with `tool field` (`.mintswarm/dogfood/README.md`, "Ported tools"), run through `runner-at-base.sh` with a keeper token minted with `'{"issues":"write"}'` into `MSW_TOKEN` in the same shell:

    ```
    msw_token="$(bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role keeper --repo <repo> \
      --permissions '{"issues":"write"}')" && MSW_TOKEN="$msw_token" \
      bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh field --worktree . state set <value> \
      --issue <issue> --base <base commit> --repo mintswarm/mintswarm
    ```

    The one exception is the pick-up `queued`, which takes a `token --role bee` token instead: `serve` plans its evaluation only for a `queued` the keeper did not write (`crates/core/src/state_sync/trigger.rs`), as the maintainer decided on #564 (https://github.com/mintswarm/mintswarm/issues/564#issuecomment-7650736638). `msw_state` in `.claude/skills/msw-new-job/common.sh` picks the role the same way.

    `--base` is a full commit id; where an older base needs the work branch's config, as below, pass `--base "$(git rev-parse origin/<work branch>)"` after `git fetch origin <work branch>`. `field short-title set "<name>"` writes a short title the same way. The tool checks the value against `tracker.state.options` at the base, or a short title's shape, sets the issue status the value maps to when it is another and reads it back, and exits 2 on a refused argument, value or missing token before any request and 1 on any failure once requests started. Its contract is in `crates/runner/src/tool/field.rs`. The Python writes stay as the switch-back ([Scripts](#scripts)), and `get`, `short-title read`, `verdict` and `fields resolve` stay with `msw-state.py`.

    Whenever the session writes a new Status line to an issue's Pipeline state artifact or updates its `<!-- mintswarm: state -->` comment, it runs `field state set <value>`, with the value the tables in [msw-state](#msw-state) map the state to, except for the Done line, whose value the plane sets when the issue closes. It does the same when a job stops for `needs_input` (step 7) or waits on external steps (step 8), both `escalated`, and runs `field state set none` when a job is dropped. Once a plan is approved, the plane posts the approval record and sets `plan approved`, and `msw-record-approval`, run by the plane-facts pass (step 14), then sets `implementing`. When it picks up an issue whose job it has not yet started, it sets only `queued`; `serve` then applies the state rule from that write's delivery, setting `blocked` when the issue has open blockers, with no `state-sync` run by the session (`crates/server/README.md`, "State-sync"). The session never sets `blocked` or `done`: the plane sets them, and releases an issue to `queued` when its last blocker closes. It also runs `field state set` again with the current value after every assignment on the issue (steps 7, 8 and 9) and after opening the PR (step 2): GitHub sets Todo when an issue is assigned and In review when a PR is linked, and the re-run puts the mapped status back. `msw-state.py get <issue> --base <base commit>` shows the current value and status. An exit 1 that names `fields resolve` is handled as in [Field ids](#field-ids): reported to the operator, and the job goes on. A job whose base commit predates `tracker.state` or `tracker.state.options` in `.mintswarm/config.yaml` has no settings or no values there, and one whose `tracker.state.label` still holds `{value}` rather than `{option}` has settings `msw-state.py` rejects, so in each case `tool field`, `msw-state.py get`, and `msw-state.py fields resolve` would exit 2: for such a job, run `git fetch origin <work branch>` and pass `--base origin/<work branch>` to each instead, as a full commit id to `tool field`. The same holds for a job whose base commit predates the move of the stage settings into `pipeline.<stage>` blocks: such a base has no `pipeline.plan.approval`, so `plan-approval/floor.py`, `landing/floor.py`, both `decision.py` scripts, `tool new-packages` and the readiness check fail on it (exit 2, or `plan-approval-config` failing), naming `pipeline.plan.approval` as missing, and none of them reads the old paths. For such a job, too, run `git fetch origin <work branch>` and pass `--base origin/<work branch>` to each, which `tool new-packages` takes as a ref name and resolves without fetching; the floors then judge against the work branch's settings. The same holds for a job whose base commit predates the review caps, the `max_rounds` of `pipeline.plan-review`, `pipeline.design-review`, `pipeline.decomposition-review` and `pipeline.review`: the Rust tools that load the whole config at such a base exit 2, naming the first cap as missing, until they are given `--base origin/<work branch>` the same way, as a full commit id to `tool field`. A tool that reads the job's own tree instead needs the work branch merged into the job branch. In every case the work branch is the repository's `work_branch` in `.mintswarm/dogfood/project-setup.yaml`. The analysis save step in `.mintswarm/dogfood/plan-approval/README.md` ("Sizes") sets `msw-short-title` with `field short-title set`, so no separate session step writes it.
13. **Approval in the session:** on the maintainer's explicit word only, the session posts their decision on GitHub as the maintainer, with the maintainer's own GitHub token (`GH_TOKEN="$(gh auth token -u <maintainer>)"`), and the plane judges it like any other, as `#548` decision 9 requires (https://github.com/mintswarm/mintswarm/issues/548#issuecomment-7190465526): a comment whose first line is `Approve` or `reject` on the issue for a plan, a design or a decomposition, and an approving review (`gh pr review <number> --approve`) for a job PR. No relayed steer form remains.
    1. The plane judges the comment or the review as it judges one the maintainer posted themselves (step 14).
    2. For a job PR, the keeper merges it itself (`docs/architecture/approvals.md`): on a person's approving review of a ready PR whose checks, threads and steers hold, it posts the merge-ready record at the head and squash-merges the PR; when a check does not hold, it posts its `merge refused` comment at the head, and the session holding the job learns of it from its `merge-refused` prompt line, a `plane.merge_refused` plane event naming the PR, the head and every reason, delivered by the `mintswarm-session` plugin: report it to the maintainer rather than wait on the merge.
    3. Once the plane-facts pass (step 14) finds the merged PR, it runs `msw-land`, which records the merge's facts and follows step 6; follow step 8 when external steps are pending.
    4. GitHub deletes the head branch after the merge (a repository setting, `CONTRIBUTING.md`), as the keeper through `mintswarm-branch-deletion` ([Keeper](#keeper), step 5). This applies to any head branch that ruleset covers, `mintswarm/*` and `mintswarm-glossary/*` alike. `land.sh` reads the head branch itself, after `finish.sh`: it reads `git/ref/heads/<branch>` through `bot-gh.sh api` once and, while the branch is still there, up to five more times 2 s apart, and prints `head_branch: deleted`, `head_branch: kept at <sha>` or `head_branch: unknown (<reason>)`. For a kept or unknown branch it falls back to deleting it as the bee, `bot-gh.sh api --method DELETE repos/{owner}/{repo}/git/refs/heads/<head branch>`; a DELETE answered 422 "Reference does not exist", or a ref that reads 404 after it, is deleted. A deletion that fails is printed with the PR's link and refuses `branch-not-deleted`: report it to the maintainer.
14. **Plane facts:** the plane (`mintswarm-server serve`) judges every approval command and `plan approved` label on the tracker and merges the job PRs a person approved: it reacts to each command, posts the keeper's approval and rejection records and the answers, sets `msw-state`, releases the issue and, for a plan, writes the shadow line and the decision artefact (`docs/architecture/approvals.md`). Commands created before `approvals.since` in the plane's config are left alone. The facts stay with the session, which finds them in one pass over the tracker:
    1. **The listing.** `bot-gh.sh api --paginate 'repos/{owner}/{repo}/issues/comments?since=<mark>&sort=updated'` lists every conversation comment on the repository's issues and PRs updated since the mark.
    2. **What it takes.** The keeper's comments that open with a decision marker (`<!-- mintswarm: <kind> approved -->` or `<!-- mintswarm: <kind> rejected -->`), its approval and rejection records, and its merge-ready records (`<!-- mintswarm: merge ready -->`) on PRs that `bot-gh.sh pr view <number> --json state` shows `MERGED`. It skips the records `msw-judged-plan` and `msw-judged-decomposition` post themselves, whose ruling line ends `under the maintainer's standing judged-80 policy.`: those skills record their facts already. `msw-record-approval` given one prints `skipped:` and records nothing.
    3. **Once only.** For each record, `msw-record-approval` with the issue, the job's slug and the record's URL, once per record id; for each merged PR, `msw-land` with the PR's number, once per PR number. The mark, the ids done and the pending merge-ready records, each kept as its comment id and PR number, live in the git-ignored `build/session-tools/plane-facts/`. Every pass checks each pending record again with `bot-gh.sh pr view`: it runs `msw-land` once the PR is merged and drops the record once the PR is closed unmerged, so a record the mark has passed is still handled. When `build/session-tools/plane-facts/` is lost, the mark starts again from the time of the latest item recorded, the newest `decision_taken` or `pr_merged` in the journal, not from the redeploy, so nothing is recorded twice.
    4. **When it runs.** On the session's polling interval and on each event the `mintswarm-session` plugin delivers. The mark starts at the redeploy that switched approvals on in `serve`, so nothing the plane does after it is missed.

    The plane renders each record with `record()` (`crates/rules/src/render/decision.rs`): the opening `<!-- mintswarm: <kind> <ruling> -->` and steer markers, the answer marker `<!-- mintswarm: answer ID -->` when it answers a command, the `**<Kind> <ruling>** by` line, the package and `- <Kind> sha256:` lines, the package's binding list repeated, and the note, which is the command's own. The `- <Kind> sha256:` line is what lets `mintswarm-server tool land --glossary` take a plan or design record as a glossary PR's source (step 18).

    Records, steers and answers the bee posted count only when created before the cut-over, 2026-12-01 (`BEE_CUTOVER` in `mintswarm-runner tool ancestor-decisions`, and in `ancestor-decisions.py`), as ancestor decisions (step 17). Elsewhere, in the keeper's land operation and `collect-facts.py`, they no longer count.
15. **Commits and merges:** the session makes its own commits on a job branch, including a stage's work that the permission classifier refused to commit, with the `msw-commit` skill, `bash .claude/skills/msw-commit/commit.sh ISSUE SLUG [-m <msg>]... -- <paths>`, never with plain `git commit`. The skill runs `tool commit` through `runner-at-base.sh --head origin/<work branch>` with `--work-branch <work branch>`, so the project setup is read at `origin/<work branch>`, never the job's own copy. It concludes a merge of the work branch (`master` here) into a job branch the same way: it stages the conflict resolutions by name and runs the tool without `-m`, which keeps git's merge message. The tool runs the `pipeline.gates.format` formatters whose `paths` match a staged path, re-stages only the staged paths and commits them formatted; it refuses a partially staged or unmerged path and stops when a formatter fails, committing nothing. Any other file a formatter changed is put back and named on stderr. The commit's author and committer are the bot identity, from the bee's App config (`MSW_APP_CONFIG` or `~/.config/mintswarm/bee-app.json`); without that config the tool exits 2 and commits nothing.
16. **Verdicts:** the session records each approval stage's band with `msw-state.py verdict set` as the keeper (step 5; see [Verdicts](#verdicts)):
    - the plan assessment: `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json msw-state.py verdict set <issue> plan <band> --base <base commit>`, after the plan-approval decision is recorded (`.mintswarm/dogfood/plan-approval/README.md`, step 10), and again after a re-assessment;
    - the decomposition assessment: `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json msw-state.py verdict set <issue> decomp <band> --base <base commit>`, as step 11, item 4 says;
    - the landing decision: `MSW_APP_CONFIG=~/.config/mintswarm/keeper-app.json msw-state.py verdict set <PR> pr <band> --base <base commit>`, after the landing decision is recorded (`.mintswarm/dogfood/landing/README.md`, "Record the verdict").

    The band is the band of the usable judgement in the decision record (`plan-approval/decision.py` or `tool landing-decision`), or, for the decomposition assessment, the `envelope.band` that `runner-at-base.sh frontmatter show <assessment path>` prints; an unusable judgement, an assessment frontmatter that `show` refuses and one without an envelope write nothing. A job whose base commit predates the verdict blocks, or whose verdict labels still hold `{value}` rather than `{option}`, gets exit 2 for `plan` and `decomp`: as in step 12, run `git fetch origin <work branch>` and pass `--base origin/<work branch>` instead. An exit 1 that names `fields resolve` is reported to the operator, who does the step in [Field ids](#field-ids); the job goes on.

17. **Ancestor decisions:** right before it dispatches each analyse, plan, assess, implement, review, plan-review, design-review, decomposition-review and landing stage, the session runs `tool ancestor-decisions fetch` then `tool ancestor-decisions assemble` with the job's worktree as the working directory, so each stage sees the decisions on the issue's ancestors as they stand. After `git fetch origin <work branch>`, both run through the work-branch checkout's runner-at-base.sh with `--head origin/<work branch>`, so the binary is built at the work branch's tip, as the gates stage builds it: a job cut before the tool landed still has the tool.

    ```
    MSW_TOKEN="$(<work-branch checkout>/.mintswarm/dogfood/github/mint-token.sh token '{"issues":"read","metadata":"read"}')" \
      bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> \
      ancestor-decisions --worktree . fetch --repo <repo> --issue <issue>
    bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> \
      ancestor-decisions --worktree . assemble --responses .mintswarm/job/ancestors/responses --issue <issue> --base <base commit>
    ```

    A non-zero exit stops the job until the cause is fixed. No decision is ever copied into a child issue or into a job input by hand: the ancestor is the single source.

18. **Glossary changes:** glossary changes reach `master` only as glossary PRs, never inside a code PR. The session proposes one in two cases, and the keeper lands it with no approval steer, since its source is the approval:
    - after a design approval or a plan approval whose approved artefact, the design document or the plan, has glossary changes under the `glossary` key of its frontmatter (`.mintswarm/stages/fragments/glossary.md`, "Glossary changes"): the changes come from that artefact, with `--changes-from`, and the source is the keeper's approval record of it (step 14), whose `- Plan sha256:` or `- Design sha256:` line names the approved artefact, or the maintainer's approving comment on the issue, such as the plan or design `approve` comment, also when the session posted it for them (step 13);
    - when the maintainer decides a glossary change in a comment: the changes come from a changes file the session writes, with `--changes`, and the source is that comment.

    The source is a comment by a person with admin or maintain permission on the repository, which `mintswarm-server tool land --glossary` verifies with GitHub, or a keeper `plan approved` or `design approved` record with its digest line, created before the PR.
    1. For an approved artefact, use the saved file whose sha256 is the one the approval cited, such as the job's `.mintswarm/job/outputs/plan.md` or `design.md`, by its absolute path; check the sha256 first, and propose nothing from a file that does not match. For a decision in a comment, write a changes file: `terms:`, the entries to add or to replace (matched by term, ignoring case), and `remove:`, the terms to delete.

       ```yaml
       terms:
         - term: "keeper"
           definition: "…"
           kind: "project"
       remove: ["steward"]
       ```

    2. From the main checkout, after `git fetch origin`, mint a bee token into `MSW_TOKEN` and run the tool, in the same shell:

       ```
       msw_token="$(bash .mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo mintswarm/mintswarm \
         --permissions '{"contents":"write","pull_requests":"write","issues":"write"}')" && MSW_TOKEN="$msw_token" \
         mintswarm-runner tool glossary --worktree . propose --changes-from <the approved artefact file> --base "$(git rev-parse origin/master)" \
         --into master --branch mintswarm-glossary/<slug> --repo mintswarm/mintswarm --source <URL of the approval record or the approving comment>
       ```

       For a decision in a comment, pass `--changes <file>` in place of `--changes-from`, and the comment's URL as `--source`. With `--changes-from` the tool reads the artefact's frontmatter first, through the frontmatter reader: when the `glossary` key's `terms` and `remove` are both empty, the tool prints that there is nothing to propose and exits 0 with nothing committed or pushed, and the step ends there; a frontmatter the reader refuses, a kind that carries no `glossary` key, or a document without the key exits 2 naming the problem. It applies the changes to `.mintswarm/glossary.yaml` at the base, checks the result, commits it as the bee without touching the working tree, pushes the branch and opens a ready PR labelled `mintswarm:glossary`, printing its URL. The branch, which only the bee can write, is what qualifies the PR for this workflow; the label only lets people tell it apart. A result that fails the glossary checks prints the problems and exits 1 with nothing committed. Both workflows run on every PR, and each bails out on the other kind: `glossary` in its first step, `gates` in the gate list it builds. On this PR the `gates` workflow runs no gate: its `gates-matrix` lists one entry, `no gates: glossary PR`, whose job runs no step and succeeds. The `glossary` workflow (`.github/workflows/glossary.yml`) checks it instead: its one check, `glossary`, fails when the change touches anything but `.mintswarm/glossary.yaml`, or touches nothing, or when `mintswarm-glossary check` finds problems in the glossary.
    3. Once the PR's checks are green, run `land.sh --glossary <number>` of the `msw-land` skill, which runs `runner-at-base.sh --server --head origin/master tool land <number> --repo <owner/name> --setup .mintswarm/dogfood/project-setup.yaml --base origin/master --sha <head> --glossary` with no approval steer, and acts on its `head_branch:` line as step 13.4 does. `tool land --glossary` refuses a head whose checks are pending, failing or missing through merge guard 5, which skips keeper checks outside `tracker.actions.merge.required_checks`; on that refusal the session runs `land.sh --glossary` again once the checks are green, and does not propose again. A comment or review by a person on the PR takes it out of this workflow, and nothing lands it as it is: `tool land --glossary` refuses it. The session then, in this order:
       1. proposes again by item 2, on a fresh `mintswarm-glossary/<slug>`;
       2. closes the old PR as the bee, `bot-gh.sh pr close <old number> --comment "Proposed again as <new PR URL>."`;
       3. deletes the old branch, `bot-gh.sh api --method DELETE repos/<repo>/git/refs/heads/<old branch>`.

       The new PR lands by this item once its checks are green. What it proposes:
       - When the maintainer's comment decides an amendment, the changes file holds the closed PR's whole changes, every term and removal it carried, with that amendment applied. It is passed as `--changes`, with that comment as `--source`, so no approved term is dropped.
       - Otherwise the closed PR's changes are proposed unchanged on its old source, `--changes-from` its artefact or the same `--changes`.
       - Only a conversation comment on the issue or the PR, an `#issuecomment-` URL, can be a source. When the maintainer decides a change in a review body or an inline review comment, the session asks them to restate it as such a comment, and proposes the amendment only from that restatement.

19. **Facts:** the session records the facts no script records, each through `runner-at-base.sh --head origin/<work branch>`, the way `msw_fact` in `.claude/skills/msw-new-job/common.sh` runs them, and reports a failure without stopping the job (`docs/architecture/metrics.md`, "Who records what"):
    - at each dispatch, `tool fact append` of a `stage_run_started` with the agent's id as the run id, and, when the agent returns, `tool fact --worktree <job worktree> end --run <agent id> --outcome <name>.result.json`, which `msw_fact` does not run;
    - `confidence_scored` from each judge's result;
    - `tool fact request --kind question_round --where session|github` when it asks a question round, which records the `decision_requested` and the `wait_started` it opens, and `tool fact decision --kind question_round --verdict answered` on the answer, which records the `decision_taken` and the `human` `wait` span from the question round to the answer;
    - any other decision given in the session, such as `round_cap` answers (`continue` or `accept`), with `tool fact decision`, before acting on it; an approval given in the session is posted on GitHub (step 13), and its fact is the plane-facts pass's;
    - an `intervention` when it relays a steer, overrules an assumption or relays a human review, and `picked_up` at an item's first dispatch;
    - `regression_linked` at triage;
    - the root of a `Refs` issue, with `tool fact --worktree . root --outcome merged`, when it closes after its external steps (step 8).

    A design approval package and the decomposition package of step 11, item 4, are followed by the `msw-package-request` skill with the package's URL; the skills of steps 4 and 14 record their own facts. A dispatch the session did not record leaves its decision on a placeholder run, `unrecorded-<stage>`, with the gap `run_unrecorded`.

20. **Tracker corpus:** right before it dispatches each analyse, design, plan and decompose stage, each review of their artefacts, and assess and assess-decomposition, the session syncs the tracker corpus and writes the job's tracker seed, so the stage reads the seed and searches with `tool tracker` (`.mintswarm/stages/fragments/tracker.md`, `.mintswarm/stages/fragments/tracker-review.md`, `docs/architecture/tracker-corpus.md`).
    - **The corpus directory:** `build/corpus/` of the main checkout is the session's corpus directory, and the work directory, `--work-dir`, of every runner call that reads the corpus: it holds `runner.yaml`, which sets `embedding_model_dir: models/bge-small-en-v1.5`, the model files and the corpus files. The session sets it up once, writing `runner.yaml` and fetching the model with `cargo xtask model-fetch --pins crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build/corpus`; the first sync then fills the corpus. It is never `join`ed. There is one per checkout, the corpus of the project that checkout belongs to, and it never serves two project setups: a session that dogfoods a second project syncs into that project's checkout's own `build/corpus/`.
    - **Sync:** from the main checkout, after `git fetch origin <work branch>`, with a bee token minted for reads only, the way every session mint goes (`mintswarm-server token` through `runner-at-base.sh --server`, captured into `msw_token` and chained with `&&`), run `corpus sync` through runner-at-base.sh with `--head origin/<work branch>` and `--work-dir build/corpus`. Syncing just before dispatch is what keeps the seed and the searches fresh.
    - **Review and assessment inputs:** before a review or an assessment is seeded, the session gives it the judged stage's tracker work, the seed first and then the log:
      - it copies the judged stage's seed, `.mintswarm/job/inputs/tracker.md` of that stage's worktree, to the judge's `.mintswarm/job/inputs/tracker-seed.md`;
      - it copies the judged stage's served-results log for the round whose artefact is judged, `.mintswarm/job/records/tracker-<stage>-r<round>.jsonl` of that stage's worktree, to the judge's `.mintswarm/job/inputs/tracker-calls.jsonl`;
      - the copy comes before the judge's own seed, because that seed rewrites `.mintswarm/job/inputs/tracker.md`;
      - nothing is copied when the judged stage had no seed or no log, and the judge then judges without them, as its stage says.

      The seed then runs with `--stage assess` or `--stage assess-decomposition`, or the review stage's own name.
    - **Seed:** with the job's worktree as the working directory, run `corpus --worktree . seed` for the issue, with the main checkout's `build/corpus` as the helper's `--work-dir` and the stage and round being dispatched. It writes `.mintswarm/job/inputs/tracker.md` and `.mintswarm/job/inputs/attempt.json`, which names the stage and round that `tool tracker` logs its calls under.

    ```
    cd <main checkout> && \
      msw_token="$(bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role bee --repo <repo> \
      --permissions '{"issues":"read","pull_requests":"read","metadata":"read"}')" && MSW_TOKEN="$msw_token" \
      bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> --work-dir build/corpus \
      corpus sync --project-setup .mintswarm/dogfood/project-setup.yaml
    cd <job worktree> && \
      bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> --work-dir <main checkout>/build/corpus \
      corpus --worktree . seed --issue <issue> --stage <stage> --round <round>
    ```

    A non-zero exit of either stops the dispatch until the cause is fixed.
    - **Dispatch:** each dispatch names the stage's tracker command as a prefix to put `search` or `view` after, the binary the seed ran, built at `origin/<work branch>`, with the corpus as its work directory and the job's worktree as its `--worktree`:

    ```
    <job worktree>/build/runner-at-base/<origin/work branch sha>/mintswarm-runner --work-dir <main checkout>/build/corpus tool tracker --worktree <job worktree>
    ```

    Each call it serves is logged under that worktree's `.mintswarm/job/records/`, for the stage and round `attempt.json` names.
    - **Session searches:** the orchestration session searches the corpus itself with `tool tracker search`, from the main checkout with `--work-dir build/corpus` and without `--worktree`, so its calls are served the same and logged nowhere, before it files, groups or orders work.
    - **Sandbox fallback:** when the stage sandbox refuses reads of `build/corpus/`, the session copies the corpus into the job's worktree before dispatch, after the sync and with no writer running: `corpus.sqlite`, with its `corpus.sqlite-wal` when there is one, and `runner.yaml` go into `.mintswarm/job/corpus/`, and the model files are hard-linked into `.mintswarm/job/corpus/models/bge-small-en-v1.5/`. It then runs seed with `--work-dir .mintswarm/job/corpus`, naming the copy, and the dispatch names `<job worktree>/.mintswarm/job/corpus` as the tracker command's `--work-dir`. Once the stage's run ends, the session removes `.mintswarm/job/corpus/`, so the copy never reaches the job archive; the `tool tracker` log is under `records/` and stays, and the next dispatch copies and seeds afresh. If the sandbox also refuses to run the runner binary the dispatch names, this fallback does not cover it, and the session reports that rather than dispatching.
    - **Archive:** every `tool tracker` call of a stage is logged under `.mintswarm/job/records/` of the job's worktree, and that log is kept with the job. For a merged job, `.claude/skills/msw-land/finish.sh` archives `.mintswarm/job/`, `records/` included, to `build/job-archive/<issue>/` of the main checkout. For a job that ends without a PR, such as a design or plan issue that is decomposed, the session copies `.mintswarm/job/` to `build/job-archive/<issue>/` of the main checkout itself before it removes the worktree, and does the same for each of its artefact review jobs (step 23): it copies the review job's `.mintswarm/job/` to `build/job-archive/<issue>/<kind>-review/`, then removes that worktree and its branch `mintswarm/<issue>-<slug>-<kind>-review`.
    - **Relation write:** after a design, plan or decomposition approval (step 14), the session records the approved artefact's related list as tracker links by running `tool related write` as the keeper, design §14 step 5 of #848. After `git fetch origin <work branch>`, with a keeper token minted with issues write and metadata read in `MSW_TOKEN`, it runs the tool through runner-at-base.sh from the main checkout, naming the approved artefact, the repository, the approved issue, the project setup file and the job's base commit as `--config-commit`. It writes `depends_on` rows as blocked-by links on the issue, `blocks` rows as blocked-by links on the other issue, and a decomposition's parentless `existing` children as sub-issues of the issue; it reads every link first, writes only the missing ones, never reparents an issue and never writes to a source tracker, and records one `link_changed` per link it adds. A second run writes nothing. The links of a decomposition's filed children, from their `depends_on` and `external_waits`, stay with the `file_tickets` built-in that `tool file-tickets` runs (step 11, item 5).

    ```
    cd <main checkout> && \
      msw_token="$(bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> token --role keeper --repo <repo> \
      --permissions '{"issues":"write","metadata":"read"}')" && MSW_TOKEN="$msw_token" \
      bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> \
      related --worktree . write --artefact <approved artefact> --repo <repo> --issue <issue> \
      --project-setup .mintswarm/dogfood/project-setup.yaml --config-commit <base commit>
    ```

    A non-zero exit is reported to the maintainer with the tool's `related: ` line; the links written before a failure stand, and a re-run after the cause is fixed writes only what is still missing.

21. **Attention list:** the session keeps its session attention list, the items waiting on the maintainer, through the session plugin's two tools ([docs/architecture/session-plugin.md](../../../docs/architecture/session-plugin.md#attention-list)), each with the item's full URL. Each call comes right after the assign or release it follows succeeds:
    - **Assign points:** `mcp__mintswarm-session__attention_add`, with `why` saying in one line what is asked of the maintainer:
      - the plan wait, once the issue is assigned for plan approval (step 9, through `msw-plan-package`'s `plan-package.sh`, and `.mintswarm/dogfood/plan-approval/README.md`), with the issue's URL and `plan approval`;
      - the design wait (`.mintswarm/dogfood/design-approval/README.md`, step 4), with `design approval`;
      - the decomposition wait, once the decomposition approval package is posted (step 11, item 4), with `decomposition approval`;
      - the ready PR, once it is assigned (step 4, through `msw-pr-ready`), and again once step 10 assigns it after an address round answering a human review, with the PR's URL and `PR approval`;
      - `needs_input`, once the issue is assigned (step 7, and step 11, item 6), with `needs input`;
      - external steps, once the issue is assigned (step 8), with `external steps`.
    - **Escalations:** when the session escalates an item, such as a PR after its last review round (step 6) or an issue left `escalated` (step 12), it calls `mcp__mintswarm-session__attention_add` again on the same URL with the escalation as `why`, which replaces the item.
    - **Release points:** `mcp__mintswarm-session__attention_remove`:
      - the merged or closed PR, once it is released (step 6, including `msw-land`'s `finish.sh` and `msw-judged-land`'s judged landing);
      - the release of `needs_input` (step 7) and of external steps (step 8);
      - the decomposition's `approve`, `changes` and `reject` releases (step 11, item 5, `msw-judged-decomposition`, and `msw-record-approval`'s `record-approval.sh`);
      - the plan release, once the maintainer decides (`.mintswarm/dogfood/plan-approval/README.md`, and `msw-record-approval`'s `record-approval.sh`);
      - the design's `approve`, `changes` and `reject` releases (`.mintswarm/dogfood/design-approval/README.md`, step 5, and `msw-record-approval`'s `record-approval.sh`).

    A call the tool denies is reported to the maintainer and changes nothing on the tracker; the maintainer can dismiss a stale item in the `msw-attention` pane.

22. **Close as delivered or replaced:** after the session posts a keeper Q&A record (step 5) whose answer closes a work issue as delivered by a merged PR, which landed without a closing reference, or as superseded by another issue, it runs `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> tool close-issue <issue> --repo <repo> --setup <work-branch checkout>/.mintswarm/dogfood/project-setup.yaml --record-url <the record's URL>` with `--delivered-by <PR>` or `--superseded-by <issue>`, run as in step 5. The keeper checks the record and the PR or issue, posts its closing note and closes the issue, as completed or as not planned (`crates/server/README.md`). Exit 0 needs nothing more, since the plane sets `done` on a completed close; exit 1 or 2 is reported to the maintainer and not retried. A Decision issue is never closed this way.

23. **Artefact review rounds:** every `complete` plan, design and decomposition goes through review rounds by its review stage before anything else judges it or a person sees it. A `needs_input` result goes to step 7 with no review: reviews run only after the questions are answered (`#621` decision 1, https://github.com/mintswarm/mintswarm/issues/621#issuecomment-7214193156).
    - **When:** after every `complete` plan, design or decomposition, which covers first runs, address-round revisions, `changes` and steer revisions, `--widened` plan revisions, reruns after a floor or related-check hit, route-back reruns, and the revision that answers a plan returned for an unsafe verdict (**Returned verdicts**). The rounds come before `msw-save-output plan-floor`, `tool decomposition-floor` (step 11, item 3), design approval's `related check` (`.mintswarm/dogfood/design-approval/README.md`, step 2), assess, assess-decomposition and any approval package.
    - **The jobs:** the author's job is the job of the stage that wrote the artefact: `mintswarm-<issue>-<slug>`. Each review runs in its own review job, `mintswarm-<issue>-<slug>-<kind>-review`, with `<kind>` being `plan`, `design` or `decomposition`, which `msw-new-job --review` cuts at the author job's base, so the reviewer reads the repository, the config and the glossary at that base and never sees the author's outputs. `pipeline.clear` and the cap are read from `.mintswarm/config.yaml` at the author job's base too.
    - **Each round n:**
      1. Save the revision with `msw-save-output <kind> ISSUE SLUG DOCUMENT` in the author's job.
      2. Run `msw-new-job --review ISSUE SLUG <kind> n`. It makes the review job in round 1 or refreshes it, and writes the Pipeline state `<Kind> review round n` with its state (`planning`, or `designing` for a design).
      3. Publish the revision with `publish.sh --issue <issue> --result <author job>/.mintswarm/job/outputs/<kind>.result.json` (step 5), and keep the binding line it prints.
      4. Lay out the review job:
         - **Job inputs** on the analysis's result record and the revision's, and from round 2 on the previous round's `review.result.json` of the review job. In round 1, first remove any earlier `inputs/artefacts/review.md` and its `review.result.json` from the review job.
         - `inputs/review-round.md`, written fresh each round, which holds two lines, `Round: <n>` and `Reviewed: <the revision's binding line>`.
         - For a decomposition, the decompose job's `inputs/parent/design.md` when it has one, placed as `.mintswarm/dogfood/design-approval/README.md` step 5 places it.
         - Steps 17 and 20: the ancestor decisions (which `msw-new-job --review` has run), then the author stage's seed and log copied as "Review and assessment inputs" says, and the seed run with `--stage <kind>-review --round <n>`.
      5. Dispatch `msw-plan-review`, `msw-design-review` or `msw-decomposition-review`, and only that agent. When the agent is missing, the rounds stop and the session tells the maintainer; no other agent stands in as the reviewer (`#621` decision 2, https://github.com/mintswarm/mintswarm/issues/621#issuecomment-7259743065).
      6. Save the reply in the review job with `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh save-output --round <n> <transcript> .mintswarm/job/outputs/review.md`. A `failed` review is dispatched once more; a second failure is reported to the maintainer.
      7. Publish it with `publish.sh --issue <issue> --result <review job>/.mintswarm/job/outputs/review.result.json` (step 5). The review's title, `# <Kind> review round <n>: <issue title>`, and its `Reviewed:` line name the round and the revision it reviewed. The round is never kept in the rounds directory of a job's code review rounds (`msw_rounds_dir`), and `msw-post-review` and `msw-check` do not run: they serve code rounds.
      8. Route on the verdict, computed from the review's frontmatter as `bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh frontmatter show <review job>/.mintswarm/job/outputs/review.md` prints it: `route_back` when any finding has a `route`; otherwise `changes_required` when a finding is at or above `pipeline.clear` (`major` when absent); otherwise `pass`.
    - **`pass`:** remove `inputs/artefacts/review.md` and its record from the author's job, if there, then go on: a plan to `msw-save-output plan-floor ISSUE SLUG` and plan approval (`.mintswarm/dogfood/plan-approval/README.md`), a design to design approval step 1 (`.mintswarm/dogfood/design-approval/README.md`), and a decomposition to step 11, item 3's floor.
    - **`changes_required`, below the cap:** the cap is `max_rounds` of `pipeline.plan-review`, `pipeline.design-review` or `pipeline.decomposition-review`. It is reached when the round just reviewed is at or above `max_rounds`; route backs, floor hits and related-check hits do not reset the count, so it can pass `max_rounds`. Below it, lay the review out in the author's job with **Job inputs** on the review job's `outputs/review.result.json`, run steps 17 and 20, and dispatch `msw-plan`, `msw-design` or `msw-decompose` as an address round. Its revision is reviewed as the next round.
    - **`changes_required` at the cap:** no address round runs, and the session stops as step 7 does. A revision whose next round would be past `max_rounds`, such as a rerun after a floor hit, a related-check hit or a route back once the cap is reached, is not reviewed and stops the same way, naming the last reviewed round:
      1. Post one comment on the issue naming the cap and giving the full URL of the last round's artefact.
      2. Run the `assign … <issue> needs_input` of step 7, which also adds the attention item (step 21).
      3. Write the Pipeline state `Stopped at the <kind> review cap, round N`.
      4. Once the maintainer has answered, run the `release … needs_input` of step 7. The answer is a maintainer decision, recorded as step 7 records it, and resets the count.
    - **`route_back`:** the routed stage is the earliest of the findings' routes, in the order `analysis`, `design`, then `plan` or `decompose`. It runs in the job that ran it: the analysis's job, the design issue's design job, or the author's job for `plan` and `decompose`.
      1. Write `inputs/review-route.md` in that job, built from the review's frontmatter, keeping only the findings whose `route` names that stage:

         ```text
         Route: <analysis|design|plan|decompose>
         Review: <the full URL of the review round's artefact>
         Reviewed: <the reviewed revision's binding line>

         ### <finding id>
         - Severity: <severity>
         - Location: <location>
         - Claim: <claim>
         - Evidence: <evidence>
         - Suggested fix: <suggested_fix>
         ```
      2. Remove `inputs/artefacts/review.md` and its record from that job, so the stage runs in normal mode, never as an address round.
      3. Run steps 17 and 20, then dispatch `msw-analyse`, `msw-design`, `msw-plan` or `msw-decompose`.
      4. A `needs_input` result goes to step 7. That stage's question flow is the only way a question from a route back reaches the maintainer; the session raises none itself.
      5. A `complete` result goes on as that stage's result always does. A routed design revision goes through its own design rounds and a new design approval package before decompose runs again. Otherwise the author stage runs again in normal mode: when the routed stage ran in another job, first remove `inputs/artefacts/review.md` and its record from the author's job too, as the `pass` branch does, so the rerun is never an address round. Its revision is reviewed as the next round.
      6. Remove `inputs/review-route.md` once the stage's result is saved.
    - **The count:** the next round's number is the `Round:` of the review job's `inputs/review-round.md` plus one, or 1 when the file is absent. A maintainer decision deletes that file, so the next revision is reviewed from round 1: an `approve` of the artefact (step 14, and design approval step 5), so that a design routed back after its approval starts its rounds afresh, a `changes` (step 11, item 5, and design approval step 5), an answer recorded in a Q&A record (step 7), the cap's answer included, and a steer ("Decisions while a job is in flight" in `.mintswarm/dogfood/plan-approval/README.md`). The one other event that deletes it is a plan returned for an unsafe verdict, where the script that keeps the return does so. Route backs, floor hits and related-check hits do not reset the count.
    - **The end:** `finish.sh` archives the review jobs of a merged job to `build/job-archive/<issue>/<kind>-review/` and removes their worktrees and branches (`msw-land`). For a job that ends without a PR, step 20's **Archive** does the same.

A full URL is the `https://github.com/…` URL GitHub returned for the artifact or comment (its `html_url`), never `#N` or a relative link. `<base commit>` is the job's base commit, the one plan approval reads the config at; without `--base`, `assign-approvers.py assign` reads the local `origin/<work branch>`, which the session does not fetch. `mintswarm-server release` removes every assignment the keeper's or a bee's bot made on the item, whatever its reason, and leaves those a person made.

Each Bash call in the session is a fresh shell, so the scripts mint a token per call; that stays far inside the rate limits below.

## External contributions

An external pull request is one whose head branch lives in a fork and which targets the work branch, whoever opened it (#1418, decision 10). Nothing else runs on it until everyone it names has signed the CLA. Until the plane runs the CLA pipelines itself (#1441), the session runs them from the watch log, from the main checkout, after `git fetch origin <work branch>`, and keeps each PR's files under the main checkout's `build/cla/<PR>/`.

| Event | Action | Pipeline |
| --- | --- | --- |
| `pull_request` | `opened`, `reopened` or `synchronize` | `cla` |
| `pull_request` | `edited`, with `changes.body` | `cla_on_edit` |
| `issue_comment` on an open external PR | `created` | `cla_on_comment` |
| `issue_comment` on an open external PR | `edited` | `cla_on_comment` |

**`cla`** removes the `cla-signed` label, marks the `mintswarm/cla` check run in progress, then runs the CLA round:

```
bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> label remove --repo <repo> <PR> cla-signed
bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> check-run --repo <repo> <PR> \
  --name mintswarm/cla --state in_progress --summary-file build/cla/<PR>/in-progress.md
```

The summary file holds one line, such as `Checking the CLA signatures.`

**`cla_on_edit`** and **`cla_on_comment`** run the CLA round only.

**The CLA round** (`cla_round`). Below, `server` stands for `bash <main checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch>`, `runner` for the same helper without `--server`, and `D` for `build/cla/<PR>`. The `cla` subcommands read the plane's database through `--config <plane settings>`, `mintswarm.yaml` in the current directory when it is left out.

1. Read the PR: `server pr snapshot --repo <repo> <PR> > D/snapshot.json`.
2. Read the recorded rows: `server cla rows --repo <repo> <PR> signatures > D/signatures.json` and `server cla rows --repo <repo> <PR> commits > D/commits.json`.
3. Check: `runner cla --worktree . check --base "$(git rev-parse origin/<work branch>)" --pr D/snapshot.json --signatures D/signatures.json --commits D/commits.json > D/check.json`.
4. Record: `server cla record --repo <repo> <PR> --from D/check.json > D/record.json`.
5. **`post_cla_evidence`**, when `record.json`'s `signatures` is not empty:
   1. `runner template render --definitions .mintswarm --template pipelines/templates/cla-evidence.md --with pr=D/snapshot.json --path pr=pull_request --with signatures=D/record.json --strict > D/evidence.md`;
   2. `server comment --repo <repo> --issue <PR> --body-file D/evidence.md --external`, which prints the comment's URL;
   3. `server cla mark-evidence --repo <repo> --from D/record.json --url <that URL>`.
6. **`post_cla_state`**:
   1. render `cla-signed.md` when `check.json`'s `cla_status.complete` is true, and `cla-request.md` otherwise: `runner template render --definitions .mintswarm --template pipelines/templates/<template> --with pr=D/snapshot.json --path pr=pull_request --with status=D/check.json --path status=cla_status --strict > D/state.md`;
   2. `server comment --repo <repo> --issue <PR> --body-file D/state.md --key cla --external`, which edits the keeper's earlier `cla` comment in place;
   3. `server check-run --repo <repo> <PR> --name mintswarm/cla --state success --summary-file D/state.md` when complete, and `--state action_required` otherwise.
7. The labels: when complete, `server label remove --repo <repo> <PR> cla-pending`, then `server label add --repo <repo> <PR> cla-signed`; otherwise `server label remove --repo <repo> <PR> cla-signed`, then `server label add --repo <repo> <PR> cla-pending`.

- **Order.** The steps follow design §10's `cla`, `cla_round`, `post_cla_state` and `post_cla_evidence`, with one departure: the check runs once, before `cla record`, because `record` reads the check's output, and that output's `cla_status` already counts the signatures it found.
- **Samples.** The templates' sample data sit beside them, as `pipelines/templates/cla-*.example.json`, in the data shapes themselves, so a render over a sample needs no `--path`; a real snapshot or check output does.
- **Exits.** A step that exits non-zero ends the round, and the session reports its line. The next event runs a full round again. A `comment` that exits 1 with a line saying the comment was posted is not posted again (`crates/server/README.md`).
- **The check run.** The keeper installation accepted `checks` write on 2026-12-07, so the round always sets `mintswarm/cla`. It is required by neither work-branch ruleset.
- **Rerun.** Removing `cla-signed`, or adding it by hand, makes the next CLA round (a push, a description edit or a comment) set the label again as the keeper, and the keeper's `labeled` event starts the external_pr path (#1440), which reruns its triage and review.

## msw-state

Every open `mintswarm` issue the session works on carries one `msw-state` value, its coarse phase in the pipeline, so issues can be filtered by where they are. The plane's `serve` sets `blocked` and `done` and releases issues to `queued` ([state-sync](../../../docs/architecture/state-sync.md)); the session sets `queued` at pick-up, as the bee, and every other active value as the keeper, with `tool field state set` (Session procedure, step 12). The value changes only when the phase changes.

`tracker.state.source` in `.mintswarm/config.yaml` chooses where the value lives:

- `field`: the organisation-level single-select issue field `msw-state`, whose options are the names in `tracker.state.options`, matched by exact name, not by position. An organisation admin defines it once (it needs `admin:org`, which the bot does not have and does not get); the bot only sets values on issues. The field must hold every value in `tracker.state.options`, `plan approved` included: when a value is added there, an organisation admin adds its option to the field, an external step of the change that adds it, and until then `tool field state set` with that value exits 1, since GitHub does not report the value back. The config names the field (`field`, read in this mode only); `tool field` resolves its id (see [Field ids](#field-ids)) and sets the option by name.
- `labels`, where issue fields are unavailable (a personal account, or the feature off): one `msw-state:<value>` label (`tracker.state.label`), for example `msw-state:implementing`; `field` may be left out. Label names are compared case-insensitively, as GitHub compares them. `tool field state set` adds the target label, then removes the role's other labels, leaving every other label alone, so every issue it has touched carries exactly one; an issue it has never touched carries none, which reads as `none`. A label it creates gets GitHub's default colour and no description. `msw-state.py set`, the switch-back, creates a missing label with its own colour and description and swaps the old one for the new in a single `PUT` of the issue's labels.

### Values

The values, what each one means and the issue status each one sets are `tracker.state.options` in `.mintswarm/config.yaml`, in lifecycle order, one entry per value with its meaning as a comment. `msw-state.py` reads them at `--base` and refuses any other value. Every value either side sets must be listed there: the plane sets `blocked` and `done` and releases issues to `queued`, and the session sets `queued` at pick-up and the other active values, `none`, `planning`, `awaiting approval`, `plan approved` and `awaiting merge` among them.

### Runner states

Each fine state of the runner ([#152](https://github.com/mintswarm/mintswarm/issues/152) design, §6) maps to one value. The plane writes `blocked` and `done`, as it does for the session; the runner writes neither.

| Runner state | msw-state |
| --- | --- |
| `queued`, with the blocked flag | `blocked` |
| `queued`, without it | `queued` |
| `preparing`, `analysing` | `analysing` |
| `designing` | `designing` |
| `reclassifying`, `decomposing`, `filing_children`, `planning`, `plan_floor`, `assessing`, `deciding` | `planning` |
| `awaiting_design_approval`, `awaiting_decomposition_approval`, `awaiting_plan_approval` | `awaiting approval` |
| `awaiting_children` | `implementing` |
| `implementing`, `committing`, `gating`, `summarising_gates`, `pushing` | `implementing` |
| `reviewing`, `addressing`, `landing_floor`, `landing_judging`, `landing_deciding` | `in review` |
| `ready`, `merging`, `releasing` | `awaiting merge` |
| `awaiting_input`, `awaiting_external_steps`, `escalated` | `escalated` |
| `done` | `done` |
| `rejected`, `cancelled` | `none` |
| `paused` | the value of the state it pauses |

### Pipeline states

Each Status wording the session writes to the Pipeline state artifact or the `<!-- mintswarm: state -->` comment maps to one value.

| Pipeline state | msw-state |
| --- | --- |
| Analysing | `analysing` |
| Planning | `planning` |
| Plan review round N, or Decomposition review round N (Session procedure, step 23) | `planning` |
| Design review round N (Session procedure, step 23) | `designing` |
| Decomposing (re-classified as plan) | `planning` |
| Awaiting plan approval, or awaiting approval for a decomposition or a design | `awaiting approval` |
| Plan approved (from the tracker or the session) | `plan approved` |
| Implementing | `implementing` |
| Reviewing, round N (PR #M) | `in review` |
| Awaiting approval, PR #N | `awaiting merge` |
| Decomposed into #a, #b, … (tracked through its children) | `implementing` |
| Done (merged and closed; the plane sets the value when the issue closes, and the session writes none) | `done` |
| Stopped for `needs_input` (Session procedure, step 7) | `escalated` |
| Stopped at the plan, design or decomposition review cap, round N (Session procedure, step 23) | `escalated` |
| Waiting on external steps after the merge (Session procedure, step 8) | `escalated` |

### Issue status

With `tracker.state.status: issue_status`, `tool field state set` also sets GitHub's issue status from the value, whatever the source: the `status` of the value's entry in `tracker.state.options`. A value without `status`, such as `none`, leaves the issue status alone. The status names are resolved to ids through the repository's `planningStatuses`; a repository without one of the configured names makes the write exit 1 until `tracker.state.status` is `off`. `tool field` reads the status on every run, even when the value was already current, so a rerun repairs a status GitHub moved; it sets the status only when it is another, and then reads it back.

GitHub's own automations move statuses too: assigning someone sets Todo, and linking a PR sets In review. `set` therefore compares and repairs the status even when the value is already current, and the session runs it after each of its assignments and after opening the PR. An assignment made by a person is repaired only at the next `set`.

### Field ids

Configuration names issue fields and never holds their ids: an id belongs to an account, and a field that is deleted and created again gets a new one. `tool field` and `msw-state.py` resolve the id from the name when they write, in this order:

1. the issue's own value for the field, from `issues/N/issue-field-values`, whose `issue_field_id` is authoritative;
2. the per-account cache, `~/.config/mintswarm/issue-fields.json` (or `MSW_FIELD_CACHE`), outside the repository, keyed by the repository owner's login and then by field name; only `msw-state.py` writes it, and `tool field` only reads it, matching the owner of `--repo` in any case;
3. the organisation's fields, `orgs/{owner}/issue-fields`, which the bot normally cannot read, because it lacks `read:org`.

When none yields an id, the write exits 1 and writes nothing; `tool field` names `fields resolve`. The operator step, once for each account and again after a field is recreated: set each field (`msw-state`, `msw-plan`, `msw-decomp`, `msw-short-title`) to any option or, for a text field, any value on one issue in GitHub, then run `msw-state.py fields resolve <issue> --base <base commit>` (with `--base origin/<work branch>`, after `git fetch origin <work branch>`, when the base commit predates `tracker.state.options`, as Session procedure step 12 says), which learns the ids from that issue into the cache and prints one line per field, `unresolved` for a field it could not find. An issue that already holds a field resolves it on first contact. This holds for every write, `tool field` and `msw-state.py verdict set` alike: an exit 1 that names `fields resolve` is reported to the operator, who does this step; the job goes on, and the session runs the write again once the step is done.

`tool field` resolves the id once more in a fresh pass when GitHub rejects a write, or shows the field under another id, skipping the id that failed, repeats its check before the write and retries once; when no other id is found, or the retry is rejected too, it exits 1 naming both causes: an option the field lacks, which an organisation admin adds, and a recreated field, which `fields resolve` fixes. In `msw-state.py`, a cached id is resolved again when GitHub refuses a write over the id (HTTP 422 or 404): the entry is dropped and the organisation's fields are read, and when that is refused too, `set` exits 1 naming the operator step. Any other failure, such as a 5xx or a rate limit, exits 1 and keeps the cache. When GitHub's answer lists the written id under another name, the field was renamed: the entry is dropped and `set` exits 1; rename the field back or change `field` in the config. The control plane will later own this mapping per account and send it to runners.

## Verdicts

The approval stages' bands are recorded on the tracker, so issues and PRs can be filtered by verdict (Session procedure, step 16). The values are the five band identifiers, `blocked`, `uncertain`, `needs-review`, `likely-safe` and `safe`.

- **Plan and decomposition**, on the issue: `tracker.plan_verdict` and `tracker.decomp_verdict` choose the source, as `tracker.state` does. In `field` mode the value is the organisation single-select issue field `msw-plan` or `msw-decomp`, whose options must be named exactly as the band identifiers, in band order; otherwise `verdict set` exits 1, since GitHub does not report the value back. In `labels` mode it is exactly one `msw-plan:<band>` or `msw-decomp:<band>` label, swapped in one `PUT`. The blocks have `source`, `field` and `label`, and no `status`: a verdict never touches the issue status.
- **PR**, from the landing decision: PRs have no issue fields, so the verdict is always exactly one `msw-verdict:<band>` label, from a fixed template that is not configured. `msw-state.py` creates a missing verdict label on first use, colour `ededed`, description `mintswarm verdict`.

A re-assessment replaces the value; the same band again writes nothing.

## Short titles

Every work item has a short name of two or three words, for displays with little room, such as dependency graph nodes and status boards. `tracker.short_title` chooses where it is kept, as `tracker.state` does, with `source`, `field` and `label` and no `status`:

- `field`: the organisation free-text issue field `msw-short-title`, defined once by an organisation admin, as for `msw-state`;
- `labels`: one `msw-short-title:<name>` label; GitHub compares label names case-insensitively, so the first label created keeps its case.

The analyse stage proposes the name under `short_title` in its frontmatter, in natural case, and the analysis save step ("Sizes" in `.mintswarm/dogfood/plan-approval/README.md`) runs `short-title read` before publishing and `tool field short-title set` straight after. The write happens only when the field is absent or blank, or no matching label exists, so a name a person set, the literal `none` included, is never overwritten.

Field values are untrusted text, and items analysed before the field existed have none, so every display shows the name through one rule, which keeps the case of the words it is given:

- **Sanitising:** each character other than ASCII letters, digits, space and `- . / &` becomes a space, runs of spaces collapse, and the result is cut to 24 characters.
- **Fallback:** when that leaves nothing, the name comes from the title: a Conventional Commits prefix such as `feat(core):` or `fix!:` is dropped, filler words are dropped, and the first three words are kept, fewer when they exceed 24 characters, or `Untitled` when no word is left. "feat(core): Bootstrap crates/core, crates/server and crates/keeper" gives `Bootstrap crates core`.

`msw-state.py` is the only home of the rule: every display calls `short-title get ISSUE` or, offline, `short-title name --title TITLE --value VALUE`, rather than reimplementing it.

## Pitfalls

- **Never push to `origin` or any SSH remote.** In this repository `origin` is `git@github.com:mintswarm/mintswarm.git`. A push to it authenticates with the maintainer's SSH key, so GitHub records the push as the maintainer's, whatever the commits say. `tool push` always pushes to the HTTPS URL and never through a named remote.
- **Never put a token in a remote URL** (`https://x-access-token:…@github.com/…`): it ends up in `.git/config` and the transcript.
- **Never run `gh` without `GH_TOKEN`**, that is, never plain `gh`: it falls back to the maintainer's stored login. Use `bot-gh.sh`.
- **Never let `gh pr create` push the branch:** it may push through `origin`. Push with `tool push`, open the PR with `mintswarm-runner tool pr open` (step 2).
- **Never print a token or the key:** no bare run of either minter, `mintswarm-server token` or `mint-token.sh` in either mode (`token` or `jwt`): capture the output into a variable or send it to `/dev/null`; no `key-store.sh get "$(jq -r .keychain_service ~/.config/mintswarm/bee-app.json)" …` (it refuses a terminal, but not a pipe into `cat`, and the session's output is a pipe), no `set -x`, no `curl -v`, no `GIT_TRACE_REDACT=0`, no `GIT_CURL_VERBOSE`. The session transcript is kept on disk.
- **Never store a token** in a git or `gh` credential store; `tool push` uses an inline helper, which answers only for `https://github.com`, and `GIT_CONFIG_GLOBAL=/dev/null`, so `osxkeychain`, `libsecret` and `store` never see it. To check after a push: on macOS `security find-internet-password -s github.com -a x-access-token` finds nothing; on Linux with `git-credential-libsecret`, `secret-tool search protocol https server github.com user x-access-token` finds nothing; and `~/.git-credentials` has no `x-access-token` line.
- **Do not set `url.*`, `credential.*`, `http.*` or `remote.<URL>.*` in the repository's git config;** `tool push` refuses to push while they are set. A remote section named after a URL, such as `remote.https://github.com/mintswarm/mintswarm.git.pushurl`, applies to a push to that URL and would redirect it. Independently, `tool push` lets git use only the https transport, so no redirect can reach ssh and the maintainer's key, its credential helper gives the token only to `github.com`, and it runs no hooks, so none sees the token. `GIT_CONFIG`, `GIT_SSL_NO_VERIFY`, `GIT_SSL_CAINFO` and `GIT_SSL_CAPATH` are removed from git's environment.
- **Do not count on `~/.curlrc`:** `mint-token.sh` and `store-credentials.sh` run `curl -q`, so a curlrc with `--trace` or `-v` cannot record the JWT, the token or the private key. `GIT_AUTHOR_*` or `GIT_COMMITTER_*` in the environment override the bot identity; `tool push` refuses the resulting commits.
- **The manifest code reaches `curl` only on stdin** (`-K -`), never in argv, a file or the output; `manifest-listener.py` logs no request, so the code is not in the transcript either. It still stays in the browser's history: it works once and expires within an hour, so this matters only when `create` did not convert it.
- **Do not rely on the token's length;** it varies (390 characters has been seen). Only the `ghs_` prefix is checked.
- **`@me` and `gh pr status` do not work** with an installation token (`GET /user` is 403). Name logins explicitly.

## Limits

- GitHub's secondary rate limits for content-creating requests: 80 per minute and 500 per hour.
- An installation token lasts one hour and reaches only `mintswarm/mintswarm`.

## Linux check

```
.mintswarm/dogfood/github/linux-check.sh
```

Builds a Debian image from `linux/Dockerfile` (`debian:trixie-slim` unless `MSW_LINUX_BASE` is set; the build needs the network) and prints the base image's digest, the commit and, from inside the container, the package versions. It then streams the tracked files under `.mintswarm/` into a container and runs `linux/check.sh` as root:

- **A:** the whole `selftest.sh` as a non-root user.
- **B:** `secret-service` against GNOME Keyring in a D-Bus session: selection, a byte-exact round trip, `rotate` then `mint-token.sh jwt`; without the bus `get` fails. Then the keyring daemon is restarted without unlocking, so the login collection loads locked, which is confirmed over D-Bus (`Locked` is true; a bounded `secret-tool lock` is the fallback). `get` of the stored key must fail within 20 seconds, however the prompt behaves, with nothing falling back to the file; a `note` line records the error. Restarted unlocked, `get` must return the key again, which shows the failure came from the lock. When no locked collection can be reached, the step says `skip` with the reason.
- **C:** `pass` with a throwaway gpg key: round trip, `rotate` then `jwt`.
- **D:** the file store: modes, the warning, refusing a symlink, a wide mode and a file owned by another user; `rotate` then `jwt`.
- **E:** `systemd-creds` as root with the host key, which is then moved aside to show that `get` fails, so the null key was not used.
- **F:** no key line in any `execve` argv traced with `strace` during B to E, every `TMPDIR` empty, and no key line in any file under `/home`, `/root`, `/tmp`, `/run`, `/dev/shm` or `/var` except the file store's own.

It prints one `ok`, `FAIL` or `skip` line per check and the totals, and exits with the container's status. `linux/check.sh` runs only in a container with the marker `/etc/mintswarm-linux-check`, which only `linux/Dockerfile` writes, and its per-user steps only as that image's `msw` user, so it never touches the keyring or files of a toolbox or distrobox that shares the host's home. The container runs with `--network none` and gets no volume, no variable, no socket and no SSH agent from the host, so the Keychain, `~/.config/mintswarm`, `~/.gnupg` and `~/.password-store` never reach it; every key it uses is generated inside it. `yq` in the image is a stand-in (`linux/yq`, on PyYAML) that accepts only `yq -o=json . FILE`, the form `msw-state.py` and its re-classification stand-in (with `FILE` `/dev/stdin`) and `project-setup.py` (with `FILE` its `project-setup.yaml`) use. The container holds no git repository and no `crates/`, so `selftest.sh` prints `skip` there for its grep against hard-coded branch names and for the shared `project-setup.json` cases; it has no `mintswarm-runner` either, so it prints `skip` for the re-classification `split` cases and the `msw-state.py short-title read` and `set` cases too. It is a recorded manual check, not a gate: run it after changing `key-store.sh` and post its output on the issue or PR. The items listed under "What has been verified where" still need a real Linux host.

## Not covered

- Verified (signed) commits: bot commits are unsigned; squash merges are signed by GitHub.
- The pull-request ruleset on the work branch (`master` here), the rulesets on `mintswarm/*` (#18), on `mintswarm-glossary/*` (`mintswarm-glossary-branches`) and the deletion of both (`mintswarm-branch-deletion`): all four exist on GitHub and are not managed by these scripts. `mintswarm-landing`, the second ruleset on the work branch, is created by `mintswarm-server project setup landing` (Keeper, admin step 7). The memory store's two rulesets, `mintswarm-memory-store` on `mintswarm-memories` and `mintswarm-memory-change-branches` on `mintswarm-memory-change/*`, are created by `mintswarm-server project setup memories`, not by these scripts. Creating the keeper, installing it and adding it to the bypass lists of both work-branch rulesets are the maintainer's steps ([Keeper](#keeper)).
