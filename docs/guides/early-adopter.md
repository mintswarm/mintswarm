# Early adopter guide

This guide takes you from an empty Linux host to a mintswarm session running on your own GitHub repository, from mintswarm's published releases rather than its source. It describes the pre-release `v0.1.0-rc.3`. Every command, flag and path below is that tag's: when you install another tag, read this guide as that tag has it.

You run the same session process that mintswarm uses to develop itself (dogfooding), without a control plane: a Claude Code session stands in for it and drives the stages, and two GitHub Apps of your own, the bee and the keeper, act on GitHub.

The examples use these values. Replace each with your own wherever it appears:

| Example | What it is |
| --- | --- |
| `acme/widgets` | your organisation and repository, `OWNER/NAME` |
| `main` | the repository's work branch, the branch mintswarm integrates into |
| `alice` | the maintainer: the person who approves plans and PRs |
| `acme-mintswarm-bee`, `acme-mintswarm-keeper` | your two GitHub Apps |
| `~/src/widgets` | your main checkout of the repository |

## 1. What you get

The release [`v0.1.0-rc.3`](https://github.com/mintswarm/mintswarm/releases/tag/v0.1.0-rc.3) holds these assets:

| Asset | Holds |
| --- | --- |
| `mintswarm-runner-<target>.tar.xz` | `mintswarm-runner`, with `msw-vcs` and `msw-tracker` beside it |
| `mintswarm-server-<target>.tar.xz` | `mintswarm-server`: token minting, keeper comments, `tool land`, which lands a PR as the keeper, and `serve`, the webhook receiver |
| `mintswarm-glossary-<target>.tar.xz` | `mintswarm-glossary`, the glossary checker |
| `mintswarm-tenets-<target>.tar.xz` | `mintswarm-tenets`, the tenet pack checker |
| `mintswarm-tooling.tar.xz` | the session tooling: `tree/`, the files to copy into your repository, with `LICENSE.md` and the model pins `bge-small-en-v1.5.tsv` beside it |
| `mintswarm-session-plugin.tar.xz` | the session plugin: `mintswarm-session/`, the plugin with its built bundles, a `.claude-plugin/marketplace.json` that names it, and `LICENSE.md` |
| `sha256.sum`, `source.tar.gz`, `dist-manifest.json` | the combined checksums of the binary archives and the source, the source, and the release's manifest |

`<target>` is `x86_64-unknown-linux-gnu` or `aarch64-unknown-linux-gnu`. Every archive has its own `<archive>.sha256` beside it. Each binary archive unpacks into one directory, `<package>-<target>/`, holding its binaries, a `README.md` and `LICENSE.md`. The tooling archive has no top-level directory.

`tree/` holds, at their repository paths:

- the session skills, `.claude/skills/msw-*/`;
- the stage sources and pipelines, `.mintswarm/stages.md` and `.mintswarm/pipelines/`;
- the session scripts, `.mintswarm/dogfood/`, without mintswarm's own project setup file;
- `defaults/dependencies/popular-names.json`, which the session script `.mintswarm/dogfood/dependencies/screen.py` and its self-test read (the plan's dependency screen, `mintswarm-runner tool screen plan`, carries its own copy built into the binary);
- two workflows, `.github/workflows/mintswarm-gates.yml` and `.github/workflows/mintswarm-glossary.yml`, with the yq action they use, `.github/actions/mintswarm-yq/`.

**What runs where:**

- **On your host:** the binaries, from a version directory on `PATH`, Claude Code, which runs the session, and the session plugin, installed from the plugin archive (section 7).
- **In your repository:** the tooling, committed like any other file, and your own config, project setup file, glossary, gate setup action and `.claude/settings.json`, which no release ships.
- **On GitHub Actions:** the two workflows, which produce the checks the keeper requires before it merges.
- **Behind your tunnel:** `mintswarm-server serve`, your minimal control plane (section 7): the webhook receiver, which takes the keeper App's webhook into a local Postgres, the watch the session plugin reads, and the development runner, which hands your runner its project facts and mints its tokens.

Set these once in the shell you install from; the later commands use them:

```sh
VERSION=v0.1.0-rc.3
TARGET=x86_64-unknown-linux-gnu        # or aarch64-unknown-linux-gnu
REPO=acme/widgets
```

## 2. Host prerequisites

- **Linux** on either target, with **glibc 2.39 or newer**. The binaries are built on Ubuntu 24.04 (`ubuntu-24.04` and `ubuntu-24.04-arm` in `dist-workspace.toml`), because the statically linked onnxruntime needs its newer libstdc++. Ubuntu 24.04, Debian 13 and Fedora 40 or later qualify. Check with:

  ```sh
  ldd --version | head -n 1
  ```

- **bash, git, `gh`, jq, openssl, curl and python3**, which the session scripts use.
- **xz** (`xz-utils` on Debian and Ubuntu), to unpack the `.tar.xz` archives.
- **yq** (mikefarah's, v4), which `project-setup.py` and `msw-state.py` use.
- **node 24**, the version the session plugin targets (`node24` in `mcp/packages/session-plugin/build.mjs`).
- **Docker or Podman**, for Postgres (section 7).
- **A key store** that `.mintswarm/dogfood/github/linux-check.sh` exercises: `secret-service` (GNOME Keyring or KeePassXC on a D-Bus session bus, with `secret-tool` from `libsecret-tools`), `pass` with an initialised store, or `systemd-creds` (systemd 256 or later for a non-root user). The `file` store also works, but keeps keys unencrypted; it is never chosen automatically. "Key store" in the [GitHub README](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/.mintswarm/dogfood/github/README.md#key-store) says what each needs.
- **Claude Code.**
- **An organisation-owned GitHub repository.** The Apps, the issue types and the organisation issue fields the config uses all belong to an organisation; a repository under a personal account is not supported. You need to be an owner of the organisation for the setup steps.

## 3. Install

### Download and check

Download the four binary archives for your target and the tooling archive, each with its `.sha256`, into a directory of their own, and check every one before you unpack anything:

```sh
mkdir -p ~/.cache/mintswarm/$VERSION && cd ~/.cache/mintswarm/$VERSION
base=https://github.com/mintswarm/mintswarm/releases/download/$VERSION
for a in mintswarm-{runner,server,glossary,tenets}-$TARGET.tar.xz mintswarm-tooling.tar.xz; do
  curl -fsSLO "$base/$a" && curl -fsSLO "$base/$a.sha256"
done
sha256sum -c mintswarm-{runner,server,glossary,tenets}-$TARGET.tar.xz.sha256 mintswarm-tooling.tar.xz.sha256
```

The last line must print `OK` for all five archives. Stop on anything else. The binary archives' `.sha256` files mark the file as binary (`<hash> *<archive>`) and the tooling's does not; `sha256sum -c` reads both. `sha256.sum` does not cover the tooling archive, so check each `.sha256` as above.

### Unpack the binaries

Unpack the binaries into a directory named after the version, so that two versions never mix:

```sh
dest=~/.local/lib/mintswarm/$VERSION
mkdir -p "$dest"
for p in runner server glossary tenets; do
  tar -xJf mintswarm-$p-$TARGET.tar.xz -C "$dest" --strip-components=1 --exclude='*/README.md'
done
ls "$dest"   # LICENSE.md mintswarm-glossary mintswarm-runner mintswarm-server mintswarm-tenets msw-tracker msw-vcs
```

Then write an environment file that every shell you start the session from sources. It sets `MSW_BIN_DIR`, which makes `.mintswarm/dogfood/runner-at-base.sh` run the installed binaries instead of building mintswarm from source, and puts the same directory first on `PATH`. It also sets `MSW_REPO`, the repository the session scripts act on: they read it from the project setup file when it is unset, and that file does not exist until section 5, so `store-credentials.sh` in section 4 needs it here:

```sh
mkdir -p ~/.config/mintswarm/acme/widgets
cat > ~/.config/mintswarm/acme/widgets/env <<'EOF'
export MSW_BIN_DIR="$HOME/.local/lib/mintswarm/v0.1.0-rc.3"
export PATH="$MSW_BIN_DIR:$PATH"
export MSW_REPO=acme/widgets
EOF
. ~/.config/mintswarm/acme/widgets/env
command -v mintswarm-runner   # ~/.local/lib/mintswarm/v0.1.0-rc.3/mintswarm-runner
```

Section 4 adds the App configs to the same file.

### Unpack the tooling

Unpack the tooling outside your repository, then copy `tree/` over your main checkout's root, on a new topic branch:

```sh
tooling=~/.cache/mintswarm/$VERSION/tooling
mkdir -p "$tooling" && tar -xJf ~/.cache/mintswarm/$VERSION/mintswarm-tooling.tar.xz -C "$tooling"
cd ~/src/widgets
git switch -c chore/mintswarm-tooling
cp -R "$tooling/tree/." .
```

`LICENSE.md` and `bge-small-en-v1.5.tsv` stay outside: copying `tree/` never replaces your own licence.

### Ignore the build and job directories

The tooling ships no `.gitignore`. Add these lines to yours:

```gitignore
/build/
.mintswarm/job/
.mintswarm/worktrees/
.claude/worktrees/
.claude/agents/msw-job-*.md
.claude/settings.local.json
```

`build/` holds the runner directories, for the tracker corpus (section 3) and the session's runner (section 7), and the job MCP link (section 7); `.mintswarm/worktrees/` the jobs' worktrees; `.mintswarm/job/` a job's inputs and outputs.

### Fetch the embedding model

The stages search your issues and PRs through the tracker corpus, which embeds text with the `bge-small-en-v1.5` model. Its work directory is `build/corpus/` of your main checkout, and its `runner.yaml` names the model directory, `embedding_model_dir`. Fetch each file the tooling's `bge-small-en-v1.5.tsv` pins, one `curl` per row after the header, and check each against its pinned SHA-256:

```sh
cd ~/src/widgets
model=build/corpus/models/bge-small-en-v1.5
mkdir -p "$model"
printf 'embedding_model_dir: models/bge-small-en-v1.5\n' > build/corpus/runner.yaml
tail -n +2 "$tooling/bge-small-en-v1.5.tsv" | while IFS=$'\t' read -r file url sha; do
  curl -fsSL --retry 3 -o "$model/$file" "$url" &&
    printf '%s  %s\n' "$sha" "$model/$file" | sha256sum -c - || exit 1
done
```

It must print `OK` for five files: `model.onnx`, `tokenizer.json`, `config.json`, `special_tokens_map.json` and `tokenizer_config.json`.

### Render the stage agents

The stage agents, `.claude/agents/msw-*.md`, are derived from the stage sources, so they are not shipped. Render them with the installed runner, from the repository root:

```sh
mintswarm-runner tool render-agents --worktree .
```

It writes fourteen agents, from `msw-analyse.md` to `msw-review.md`. `--check` reports drift instead of writing.

### Write the gate setup action

Every gate job of `mintswarm-gates.yml` runs `./.github/actions/mintswarm-gate-setup` before the gate's command, to install what your gates need. It is your own file and no release ships it; a gate job without it fails. Write `.github/actions/mintswarm-gate-setup/action.yml` as a composite action with at least one step. When your gates need nothing beyond the runner image, one no-op step is enough:

```yaml
name: mintswarm gate setup
description: Installs what this repository's gates run.
runs:
  using: composite
  steps:
    - name: Nothing to install
      run: "true"
      shell: bash
```

Section 6 shows one that installs a toolchain.

### Allow the session skills

Write `.claude/settings.json`, which pre-approves the session skills and nothing else. The skills' own `allowed-tools` lets each run its one script; no standing `Bash` rule is written for them. This generates the file from the skills you copied:

```sh
ls -d .claude/skills/msw-*/ | xargs -n 1 basename | jq -R . | jq -s '
  {permissions: {allow: map("Skill(\(.))", "Skill(\(.) *)")}}' > .claude/settings.json
```

It lists `Skill(<name>)` and `Skill(<name> *)` for each of the eighteen skills and no `Bash` rule, as mintswarm's own `.claude/settings.json` does.

### Commit and push

Commit everything on the topic branch. Do not open the PR yet: section 5 adds the config to the same branch first.

```sh
git add .gitignore .claude .mintswarm .github defaults
git commit -m "chore: add the mintswarm $VERSION tooling"
```

Push over HTTPS with your own `gh` login. The branch adds files under `.github/workflows/`, and GitHub refuses such a push from a token without the `workflow` scope, so add the scope first:

```sh
gh auth refresh -s workflow
git push -u origin chore/mintswarm-tooling
```

**The first PR** is opened once section 5's files are on the branch. You merge it yourself: the keeper lands only `mintswarm/*` branches with an approval, and nothing is set up for that yet. Its `gates-matrix` runs every gate, since the base has no `gate-match.py` yet.

## 4. Apps

The session acts on GitHub as two Apps that you create in your organisation:

- **the bee**, the runner's App: it pushes `mintswarm/*` and `mintswarm-glossary/*` branches, opens PRs and writes issues and artefacts;
- **the keeper**, the control plane's App: it lands PRs, receives the webhook and posts the comments that count as evidence, such as approval records and steers.

### Derive the manifests

Copy the shipped manifests into a directory of your own, as `bee.json` and `keeper.json`:

```sh
mkdir -p ~/.config/mintswarm/acme/widgets/manifests && cd ~/.config/mintswarm/acme/widgets/manifests
cp ~/src/widgets/.mintswarm/dogfood/github/manifests/mintswarm-dev-bee.json bee.json
cp ~/src/widgets/.mintswarm/dogfood/github/manifests/mintswarm-dev-keeper.json keeper.json
```

In each, change three keys and nothing else:

- `name`: your App's name, such as `acme-mintswarm-bee` and `acme-mintswarm-keeper`. GitHub must accept it as the App's slug, so use lower-case letters, digits and `-`.
- `url`: `https://github.com/acme/widgets`. `create` reads the organisation and repository from it.
- `description`: your own.

Keep the permissions. Keep the bee's `default_events: []`: the bee has no events and no webhook. Neither manifest has a `hook_attributes` key, so both Apps are created without a webhook; section 7 sets the keeper's once the tunnel exists.

### Create the Apps

Create each with `store-credentials.sh create ROLE --manifests DIR`, from your checkout:

```sh
cd ~/src/widgets
.mintswarm/dogfood/github/store-credentials.sh create bee --manifests ~/.config/mintswarm/acme/widgets/manifests
.mintswarm/dogfood/github/store-credentials.sh create keeper --manifests ~/.config/mintswarm/acme/widgets/manifests
```

Each run checks the manifest and that a key store is available, then prints a local page to open in a browser signed in as an owner of the organisation. GitHub creates the App and redirects back to `127.0.0.1:8765`. The script stores the App's private key in the key store, under the service `<slug>-private-key`, and writes the App's config to `~/.config/mintswarm/acme/widgets/bee-app.json` or `keeper-app.json`. Set `MSW_KEY_STORE` to choose a store; otherwise the first available one is used. Compare the fingerprint it prints with the App's settings page.

Each run prints a report for every step, the same reports `mintswarm-server setup apps` prints: done and waiting on stdout, and a failure on stderr as its reason, what exists on GitHub, what is stored here and the next safe action. The script gets them from `$MSW_BIN_DIR/mintswarm-server setup app-report`, so the binaries in `MSW_BIN_DIR` must be a release that has `setup app-report`; without it the first report fails and the run stops before the page, with nothing created. If the `bot-user` report says the bot user id could not be read, run the `bot-id` command it names. If a run fails after GitHub created the App, as its report says (a spent or refused conversion, a key that could not be stored), delete the App at its settings page and create it again.

Then install both Apps on the repository only: organisation settings, GitHub Apps, the App, Configure, "Only select repositories", `acme/widgets`.

### Add the App variables

Add the two configs to the environment file, beside `MSW_REPO`:

```sh
cat >> ~/.config/mintswarm/acme/widgets/env <<'EOF'
export MSW_APP_CONFIG="$HOME/.config/mintswarm/acme/widgets/bee-app.json"
export MSW_KEEPER_CONFIG="$HOME/.config/mintswarm/acme/widgets/keeper-app.json"
EOF
. ~/.config/mintswarm/acme/widgets/env
```

The shell scripts read `MSW_REPO`, `MSW_APP_CONFIG` and `MSW_KEEPER_CONFIG`. `mintswarm-server`'s subcommands other than `serve`, and the runner tools, read the two config variables too, but take the repository as `--repo acme/widgets`, since they do not read `MSW_REPO`; `serve` reads the Apps from `apps` in its settings instead.

### Repository and organisation settings

These need the organisation's admin rights, so no script runs them. The "Keeper" and "Setup" sections of the [GitHub README](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/.mintswarm/dogfood/github/README.md#keeper) give the API form of each ruleset.

1. **The work branch's pull-request ruleset.** In the repository's settings, Rules, Rulesets, have a ruleset that targets `main` and requires a pull request. Add the keeper to its bypass list, set to "For pull requests only": that is what lets the keeper's `mintswarm-server tool land` merge. Removing the keeper from the bypass lists of both work-branch rulesets, this one and `mintswarm-landing` (step 7), is the kill switch: it stops at once the landings that need the keeper's bypass. A PR a person approved can still merge without it, so uninstalling the keeper App is the hard stop.
2. **Pull requests.** Allow squash merging, which `mintswarm-server tool land` uses, and turn on automatic deletion of head branches.
3. **`mintswarm-glossary-branches`.** A ruleset that targets `refs/heads/mintswarm-glossary/**`, with the rules creation, update and non_fast_forward, and the bee as its only bypass actor, set to "Always". `mintswarm-server tool land --glossary` trusts a glossary PR because only the bee can write its branch. Never add the keeper.
4. **The `mintswarm/**` ruleset.** A ruleset that targets `refs/heads/mintswarm/**` in the same way, with the bee as its only bypass actor, so that only the bee writes factory branches. Never add the keeper: it lands PRs and never writes branches.
5. **`mintswarm-branch-deletion`.** A ruleset that targets both `refs/heads/mintswarm/**` and `refs/heads/mintswarm-glossary/**` with the deletion rule only, and the bee and the keeper as its bypass actors, set to "Always". GitHub deletes a merged PR's head branch as the actor that merged it, and a ruleset's bypass list covers every rule in it, so deletion sits apart: the keeper may delete the branches of the PRs it merges, and still cannot create or push one. `mintswarm-server tool land` prints `head_branch: deleted` once GitHub has deleted it.
6. **Code owners.** `mintswarm-server request-review` and `assign-approvers.py` choose reviewers from CODEOWNERS. `mintswarm-server request-review` requests the others when a changed path has no user code owner, since anyone it chose can approve a path no rule owns, and exits 1 when nobody is left to ask; `assign-approvers.py` exits 2 when a changed path has no user code owner. Commit a `.github/CODEOWNERS` that covers every path, such as `* @alice`.
7. **`mintswarm-landing`, later.** This ruleset makes `mintswarm/landing` from the keeper App, and the CI checks your `required_ci` lists from github-actions, required checks on `main`.
   - **The wait.** Wait until the keeper has completed a `mintswarm/landing` on a PR into `main`, and until github-actions has completed a run of each `required_ci` name. Then create the ruleset within seven days of those runs: GitHub offers a check tied to an App only after a recent run of it.
   - **The form.** In the repository's settings, Rules, Rulesets, New branch ruleset:
     - the name is `mintswarm-landing`, and Enforcement is "Active";
     - Target branches is "Include by pattern" `main`, with no exclusions. Never "Include default branch", which GitHub stores as `~DEFAULT_BRANCH`, and never "All branches";
     - "Require status checks to pass" is the only rule. Untick "Restrict deletions" and "Block force pushes", which the form ticks by default: the setup step compares the ruleset's rules and refuses on any extra one;
     - its checks are `mintswarm/landing`, with the keeper App chosen as its source, and each name your `required_ci` lists (`gates` when the key is absent, none for `required_ci: []`), with GitHub Actions chosen as its source. Never "any source", which stores no App id;
     - "Require branches to be up to date before merging" and "Do not require status checks on creation" are both off;
     - its one bypass actor is the keeper, set to "For pull requests only".
   - **The CI names.** Each must be a check that runs on every PR into `main`. For a matrix workflow that is its aggregate job, `gates` in `mintswarm-gates.yml`. Never a matrix job's own check, such as a gate's name, and never a check of a path-filtered or conditional workflow: a PR that does not select them never gets them, and they would hold it pending for ever.
   - **The API form.** `POST repos/acme/widgets/rulesets`, with one `required_status_checks` entry for `mintswarm/landing` and one for each `required_ci` name:

     ```
     {"name": "mintswarm-landing", "target": "branch", "enforcement": "active",
      "conditions": {"ref_name": {"include": ["refs/heads/main"], "exclude": []}},
      "rules": [{"type": "required_status_checks", "parameters": {
        "required_status_checks": [{"context": "mintswarm/landing", "integration_id": <keeper app id>},
                                   {"context": "gates", "integration_id": <github-actions app id>}],
        "strict_required_status_checks_policy": false, "do_not_enforce_on_create": false}}],
      "bypass_actors": [{"actor_type": "Integration", "actor_id": <keeper app id>, "bypass_mode": "pull_request"}]}
     ```

     `<keeper app id>` is the `app_id` of `keeper-app.json`. `<github-actions app id>` is the `app.id` of a recent github-actions run of that check.
   - **The keeper's posts.** `serve` must be running with `apps.bee` in its settings (section 7), so that it prints no `skipped_poster_off` line. The keeper's skipped poster then sets `mintswarm/landing` to `skipped` on every PR into `main` that is not a pipeline PR: people's, glossary and fork PRs. On a pipeline PR a person approved, the keeper sets it to `success` on the head right before its squash merge, and sets it back when the merge lands nothing. Without the skipped poster every such PR stays pending.
   - **With an envoy.** A project that has an envoy App runs the setup step `mintswarm-server project setup landing --setup .mintswarm/dogfood/project-setup.yaml --repo acme/widgets` instead, while an admin signs in through the envoy. It reads `required_ci` from the project setup file, checks the recent runs itself and makes the same ruleset, and reports `already present` for one made by hand as above. Its check reads only PRs updated within the seven days, and posting a check does not update a PR, so it does not see a recent run on a PR last updated before them; a fresh push to a PR into `main` brings fresh runs and clears this.

### Bot identity

Make every commit on a `mintswarm/*` branch the bee's, then check that a bee token works:

```sh
.mintswarm/dogfood/github/bot-identity.sh install
.mintswarm/dogfood/github/bot-gh.sh api repos/{owner}/{repo} --jq .full_name   # acme/widgets
```

`bot-identity.sh status` on a `mintswarm/*` branch shows the identity git uses there.

**Not now:**

- The keeper's webhook URL and secret are set in section 7, once the tunnel exists.
- No envoy App is created: the development runner of section 7 mints the runner's tokens as the bee, for the code repository and the memory store. Without an envoy, step 7's `mintswarm-landing` is created by hand.

## 5. Project setup, config and gates

Add the files of this section to the same topic branch as the tooling.

### The project setup file

`.mintswarm/dogfood/project-setup.yaml` stands in for the project record while a session runs without a control plane. The session scripts, `runner-at-base.sh` and the runner tools read your repository, its work branch and your tracker from it. Its schema is `load_project_setup` in [`crates/config/src/setup.rs`](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/crates/config/src/setup.rs): six keys, each required.

```yaml
project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
  settings:    { repo: acme/widgets, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
```

- `repositories`: your organisation repository and its work branch, with an optional `required_ci`: the CI checks `github-actions` posts on every PR into the work branch, which the keeper requires (section 6). Without it the keeper requires `[gates]`, and `required_ci: []` requires no particular CI check.
- `trackers`: the repository whose issues are your tracker, with the tracking role by default.
- `locations`: your own repository, where `.mintswarm/` holds the definitions and settings.
- `memories`: where the memory store will live. Nothing creates the branch yet (section 8).
- `decision_tracker`: the tracker key of the tracker above.

### The config

`.mintswarm/config.yaml` is the repository config every stage and script reads. Take mintswarm's own file at the tag, [`.mintswarm/config.yaml` at `v0.1.0-rc.3`](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/.mintswarm/config.yaml), as the reference; its comments explain each key.

- **Keep** the `tracker` and `pipeline` structure: the blocks and keys the reference has. The values are yours to choose; the points below say which to keep and which to replace, and the example below shows one choice.
- **Keep the organisation issue fields at `source: field`:** `tracker.state` (`msw-state`), `tracker.plan_verdict` (`msw-plan`), `tracker.decomp_verdict` (`msw-decomp`), `tracker.short_title` (`msw-short-title`) and `tracker.fields.size` (`Effort`). Create them in your organisation (below).
- **Replace `components`** with your own: one entry per part of your repository, each with a `description` and its `paths`. Keep an `agents` component that covers the tooling's paths: the stages treat its paths as protected.
- **Replace `shared`** with the files any component may touch.
- **Name your component labels** in `tracker.components`, with the labels your tracker already uses. `label` is a template that holds `{name}` exactly once, with any prefix or suffix or none: `component:{name}`, `area/{name}` and a bare `{name}` all work. `labels`, optional, maps a component to its exact label, for labels no one template builds, such as `station: "svc:station"` beside a bare `{name}` for `infra`. A label may hold any character GitHub allows, `:` included. Only the labels built for your declared components count as component labels, so `bug` is never read as one; the one label a template or `labels` must not build is mintswarm's own `msw-<family>:<value>`. In `source: labels` mode `label` is required; in `source: field` mode it names the labels put on pull requests, `component:{name}` when absent.
- **Replace each mintswarm value:**
  - `tracker.ingest.trusted.authors`: your maintainers' logins, the people who may set the trusted label. An issue enters work only when it carries a label of `tracker.ingest.trusted.labels` that one of them, or one of your own Apps, the keeper and the bee, set; an issue one of them wrote without the label does not. Leave the Apps out of the list, since their logins come from their App configs. A `match` key in `tracker.ingest` is accepted and not read, so even `match: all` counts no author as a reporter;
  - `tracker.actions.merge.apps`: your keeper's slug. `mintswarm-server tool land` acts only as a keeper whose slug is listed there;
  - `tracker.actions.merge.required_checks`: the keeper checks, check runs by your keeper, that must succeed for a merge (mintswarm's own config lists `mintswarm/cla`). It is optional, empty when absent, and no other row may hold it;
  - `pipeline.reviewers`: your default reviewers;
  - `pipeline.non_production`: globs for your own tests, fixtures, lockfiles and generated files, whose lines are not production lines;
  - `pipeline.experimental_folders`: literal folders of experimental code, named with letters, digits and `_-./@` only; leave the key out when you have none. A plan or a PR wholly inside them needs no person's approval. For a PR that needs `approval.landing` in `judged` mode; in any other mode a person still approves it. Add a gate that runs `mintswarm-runner tool check experimental --worktree . --config .mintswarm/config.yaml` on every change, so that nothing outside comes to depend on them. It skips Markdown: pass `--markdown PATH` for each file or directory whose Markdown holds commands that are run, such as your skills. Ignore files and `exclude` lists may name the folders;
- **Drop** `contributions` and `tenets`: they are mintswarm's CLA and its own tenet packs.
- **Choose the modes.** `pipeline.plan.approval.mode` and `pipeline.landing.mode` take `human`, `shadow`, `judged` or `dangerously-auto`; start with `human`, where a person approves every plan and PR. `approval.memory.mode` takes `shadow` or `judged`, and is judged at 25 when absent.
- **Choose your own settings** where the reference holds mintswarm's:
  - `pipeline.clear`, the lowest severity of review finding that must be cleared before a PR is ready: `blocker`, `major`, `minor` or `nit` (the reference has `nit`; the example `major`, the default when absent);
  - `pipeline.gates.tests`, the name of your test kind (the reference's `selftests`; the example's `unit`). Only `none` forces plan approval;
  - `tracker.fields.size.options`: keep `XS` to `4XL`. The reference's `Low`, `Medium` and `High` entries (`write: false`) are options a person may choose that mintswarm reads as a range but never writes; keep them only if your `Effort` field has those options.

A config for a TypeScript service:

```yaml
tracker:
  kind: github
  kinds:
    source: issue_types
    design:         { issue_type: Design }
    plan:           { issue_type: Plan }
    implementation: { issue_type: Task }
  components:
    source: labels
    label: "{name}"
    labels:
      app: "svc:widgets"
  state:
    source: field
    field: msw-state
    label: "msw-state:{option}"
    status: issue_status
    options:
      - { name: none }
      - { name: queued, status: Todo }
      - { name: blocked, status: Todo }
      - { name: analysing, status: In progress }
      - { name: designing, status: In progress }
      - { name: planning, status: In progress }
      - { name: awaiting approval, status: In review }
      - { name: plan approved, status: In progress }
      - { name: implementing, status: In progress }
      - { name: in review, status: In review }
      - { name: awaiting merge, status: In review }
      - { name: escalated, status: In review }
      - { name: done, status: Done }
  plan_verdict:   { source: field, field: msw-plan, label: "msw-plan:{option}" }
  decomp_verdict: { source: field, field: msw-decomp, label: "msw-decomp:{option}" }
  short_title:    { source: field, field: msw-short-title, label: "msw-short-title:{option}" }
  fields:
    size:
      source: field
      field: Effort
      label: "effort:{option}"
      default: M
      options:
        XS:  { range: XS }
        S:   { range: S }
        M:   { range: M }
        L:   { range: L }
        XL:  { range: XL }
        2XL: { range: 2XL }
        3XL: { range: 3XL }
        4XL: { range: 4XL }
  ingest:
    trusted:
      labels: [mintswarm]
      authors: [alice]
  actions:
    approve_plan:          { people: issue_owner, apps: [] }
    approve_design:        { people: issue_owner, apps: [] }
    approve_decomposition: { people: issue_owner, apps: [] }
    approve_pr:            { people: codeowners,  apps: [] }
    merge:                 { people: none,        apps: [acme-mintswarm-keeper] }

components:
  app:
    description: "the widgets service and its tests"
    paths: ["src/**", "test/**", "package.json", "package-lock.json"]
    system: { lang: ["typescript"] }
  docs:
    description: "the README and the guides"
    paths: ["docs/**", "README.md"]
  ci:
    description: "the workflows and the gate setup action"
    paths: [".github/**"]
  agents:
    description: "the mintswarm tooling: stages, session scripts, skills, agents and the glossary"
    paths: [".claude/agents/**", ".mintswarm/stages.md", ".mintswarm/pipelines/**",
            ".mintswarm/glossary.yaml", ".mintswarm/dogfood/**", "defaults/dependencies/**",
            ".claude/skills/**", ".claude/settings.json"]

shared:
  - .gitignore
  - .mintswarm/config.yaml
  - tsconfig.json

pipeline:
  agent: { harness: claude, model: opus, effort: high }
  clear: major
  reviewers: [alice]
  non_production: ["test/**", "**/*.test.*", "**/package-lock.json", ".claude/agents/msw-*.md"]
  design:
    store: issue_artifacts
  plan:
    approval:
      mode: human
  assess:
    agent: { model: sonnet }
  gates:
    agent: { model: sonnet, effort: low }
    tests: unit
    run_all: ["Makefile", "package.json", "package-lock.json", "tsconfig.json", ".github/actions/mintswarm-gate-setup/**"]
    toolchain: ["node --version", "npm --version", "python3 -V"]
    run:
      - name: whitespace
        command: "python3 -I .mintswarm/dogfood/project-setup.py diff-check"
      - name: typecheck
        command: "make typecheck"
        paths: ["src/**", "test/**", "tsconfig.json"]
      - name: lint
        command: "make lint"
        paths: ["src/**", "test/**", "eslint.config.mjs"]
      - name: test
        command: "make test"
        paths: ["src/**", "test/**"]
    format:
      - name: prettier
        command: "make format"
        paths: ["src/**", "test/**"]
        gate: lint
    report:
      formats: [ctrf]
  merge-triage:
    agent: { model: haiku }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review:
    max_rounds: 5
    dependencies: agent
  landing:
    agent: { model: sonnet }
    mode: human
    footprint: { lines_factor: 1.5 }
```

Leave out all five of `require_human`, `limits` and `limits_by_component` of `pipeline.plan.approval` and `require_human` and `waived_floor_rules` of `pipeline.landing`: no rule reads them, and the loader refuses them.

`plan-review`, `design-review` and `decomposition-review` apply, and are required.

Check the two files with the installed runner. It prints the trust and setup it resolved, and exits 0 when it finds nothing:

```sh
mintswarm-runner tool check config --config .mintswarm/config.yaml --setup .mintswarm/dogfood/project-setup.yaml
```

It reports, as `activity:` findings, a gate whose command the runner's default activity rules do not classify; they know programs such as `make`, `bash`, `python3`, `git` and `cargo`, but not `npm`, `npx` or `node`, so start each gate's command with a program they know, as the `make` targets above do. The full list is [`defaults/activity/rules.yaml` at the tag](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/defaults/activity/rules.yaml).

### Organisation and repository setup for the tracker

- **Issue types.** The organisation's issue types include `Design`, `Plan` and `Task`, the names `tracker.kinds` uses. `Goal` and `Idea` are optional types, named by `tracker.kinds.goal` and `tracker.kinds.idea`: a Goal is a milestone-tracking issue that is not work, and using goals as targets and in the UI is planned; an Idea is not work.
- **Issue fields.** An organisation admin creates the organisation issue fields once: `msw-state`, a single select whose options are the names in `tracker.state.options`, `plan approved` included; `msw-plan` and `msw-decomp`, single selects with the options `blocked`, `uncertain`, `needs-review`, `likely-safe` and `safe`, in that order; `msw-short-title`, free text; and `Effort`, a single select with the options in `tracker.fields.size.options`. When the bot can read neither the repository's issue fields nor the organisation's, once the first issue exists, set each field on it in GitHub and run `python3 .mintswarm/dogfood/github/msw-state.py fields resolve <issue> --base origin/main`, which learns their ids into `~/.config/mintswarm/issue-fields.json`. Where issue fields are not available, every block takes `source: labels` instead.
- **Issue status.** `tracker.state.status: issue_status` sets GitHub's issue status from the state's `status`: the repository's statuses must include `Todo`, `In progress`, `In review` and `Done`, or set `status: off`.
- **Labels.** Create `mintswarm`, the trusted label in `tracker.ingest.trusted.labels`, and use your own existing labels for the components, as `tracker.components` names them; create only those that do not exist yet. To hand an issue to mintswarm, a maintainer sets `mintswarm` on it. When someone else set the label first, remove it and set it again, since only who set it last counts.
- **Conventions.** The stages follow your `AGENTS.md` and `CONTRIBUTING.md`. Write them, with your language, style and commit rules.

### Gates

Gates are the commands that check a change, run locally by the gates stage and on GitHub Actions by `mintswarm-gates.yml`. Each entry under `pipeline.gates.run` has:

- `name`, the gate's check name;
- `command`, a command for your own stack, run with `bash -c` from the repository root;
- `paths`, the globs whose change selects the gate.

Give no `crates` and no `crate_inputs`: those select mintswarm's Rust gates through its Cargo workspace, and the shipped workflow ignores them. Selection is by path alone. `run_all` lists the files whose change runs every gate, such as your build files and lockfiles, and `toolchain` the probe commands whose output keys the local gate result cache, such as `node --version`.

Keep one gate without `paths`, such as `whitespace` above, which runs `git diff --check` against the work branch with the shipped `project-setup.py`. A gate without `paths` runs on every PR, so every change is checked by at least one gate. The keeper requires only the checks the repository's `required_ci` names, the `gates` aggregate by default (section 6), which succeeds also when no gate was selected.

### Glossary

Start with an empty glossary, `.mintswarm/glossary.yaml`:

```yaml
terms: []
```

No `.mintswarm/glossary/` directory is needed. `mintswarm-glossary check --glossary .mintswarm/glossary.yaml --glossary .mintswarm/glossary --root .` passes on it. Terms then arrive through glossary PRs (section 8).

### Open the first PR

Commit these files on the topic branch, with your `AGENTS.md` and `CONTRIBUTING.md` if they are new, push, and open the PR with your own `gh` login:

```sh
git add .mintswarm/dogfood/project-setup.yaml .mintswarm/config.yaml .mintswarm/glossary.yaml .github/CODEOWNERS
git commit -m "chore: configure mintswarm"
git push
gh pr create --fill
```

Merge it once its checks pass.

## 6. CI

The tooling ships two workflows. Both run on every `pull_request` and name no branch. Neither builds anything of mintswarm.

### `mintswarm-gates.yml`

- **`gates-matrix`** reads `pipeline.gates` from `.mintswarm/config.yaml` with yq, through `./.github/actions/mintswarm-yq`, and chooses the gates the change affects with `.mintswarm/dogfood/gate-match.py`.
  - `pipeline.gates.run` is read from the PR's merge ref, so a PR that changes the gates runs its own list. Only `gate-match.py` is taken from the PR's base commit, so a change never decides its own selection.
  - Every gate runs, with the cause in the job summary, when the base has no `gate-match.py`, as on the first tooling PR, or when the selection fails or selects nothing.
  - A PR from a `mintswarm-glossary/*` branch gets one entry, `no gates: glossary PR`, whose job skips every step and succeeds.
- **One job per selected gate**, named after the gate. It checks out the PR, runs `./.github/actions/mintswarm-gate-setup`, then the gate's command, within the gate's `timeout` (1800 seconds by default).
- **`gates`** runs on every PR and succeeds only when `gates-matrix` and every gate job succeeded.

No job has a job-level condition that could leave it skipped, so no job ends `skipped`. A gate the matrix does not select makes no check run at all.

### `mintswarm-glossary.yml`

Its one job, `glossary`, runs on every PR. On a PR that is not from a `mintswarm-glossary/*` branch, its first step finds nothing to check, every later step is skipped and the job succeeds. On a glossary PR it checks that the change touches only `.mintswarm/glossary.yaml` or `.mintswarm/glossary/`, downloads `mintswarm-glossary` for the runner's architecture from the mintswarm release named in its `RELEASE_TAG` (`v0.1.0-rc.3`, written by the release), checks the archive's SHA-256, and runs `mintswarm-glossary check`.

### The checks the keeper requires

The keeper's land operation, `mintswarm-server tool land`, merges only when the PR's head commit has:

- a check run by `github-actions` for each name the repository's `required_ci` lists in the project setup file, `[gates]` when it lists none: the CI aggregate check `gates`, which succeeds only when every gate CI selected for the change passed; the keeper requires no check per gate and reads no gate selection;
- every run in those runs' check suites made by `github-actions`;
- for a glossary PR (`tool land --glossary`), a `glossary` check run by `github-actions`.

Each of these must end in `success`, and so must every other check run, check suite and status on the head. It refuses `neutral` and every other conclusion, and refuses while any check is pending or failing. A `skipped` run or suite passes only outside the suites of the runs `required_ci` names, as GitHub counts a skipped check as passing. With `required_ci: []` no particular CI check is required, and every check present must still succeed.

The keeper checks are left out: the check suites of the Apps `tracker.actions.merge.apps` lists, and their check runs, except the runs `tracker.actions.merge.required_checks` names. A named run must end in `success` when it is there; a named check with no run does not hold the merge back. Check runs by any other App are judged as above.

### The gate setup action

You write `.github/actions/mintswarm-gate-setup/` to install your stack; section 3 shows the no-op form. Every gate job runs it after the checkout and before the gate's command. For the TypeScript example in section 5:

```yaml
name: mintswarm gate setup
description: Installs node and the dependencies this repository's gates run.
runs:
  using: composite
  steps:
    - uses: actions/setup-node@v4
      with:
        node-version: 24
        cache: npm
    - name: Install the dependencies
      run: npm ci
      shell: bash
```

The `whitespace` gate needs python3, git and yq, which GitHub's `ubuntu-latest` image already has. List the action's directory in `run_all`, so that changing it runs every gate.

## 7. Events

One `mintswarm-server serve` is your minimal control plane. It is the webhook receiver, which stores the keeper App's webhook in a local watch log; the watch, which the session plugin reads to bring those events into the session; and the development runner, which hands the runner its project facts and mints its tokens as the bee. The steps below set up `serve`, join the runner to it, and install the session plugin.

### Postgres

Run Postgres 17 in a container, with its port published on `127.0.0.1` only and its data in a named volume:

```sh
umask 077
openssl rand -hex 24 > ~/.config/mintswarm/acme/widgets/db-password
docker volume create mintswarm-pgdata
docker run -d --name mintswarm-postgres --restart unless-stopped \
  -e POSTGRES_USER=mintswarm -e POSTGRES_DB=mintswarm \
  -e POSTGRES_PASSWORD="$(cat ~/.config/mintswarm/acme/widgets/db-password)" \
  -p 127.0.0.1:5432:5432 -v mintswarm-pgdata:/var/lib/postgresql/data postgres:17
```

With Podman, the same command works with `podman` in place of `docker`. `serve` needs Postgres 16 or later, built with ICU (the default from 16 on).

### The webhook secret

Generate a secret and store it in your key store with `key-store.sh put`, under a service and account of your choosing. Keep the secret at hand for the keeper's settings below:

```sh
cd ~/src/widgets
secret=$(openssl rand -hex 32)
printf '%s' "$secret" | .mintswarm/dogfood/github/key-store.sh put mintswarm-webhook acme-widgets
.mintswarm/dogfood/github/key-store.sh backend   # the store it used, for --key-store below
```

`key-store.sh` needs `MSW_REPO` from the environment file.

### The settings

Write `~/.config/mintswarm/acme/widgets/serve.yaml`, with a loopback `listen`, the database, one project with the same values as your project setup file and the bee's installation, and the development runner for that project:

```yaml
listen: 127.0.0.1:8080
database:
  url: postgres://mintswarm@127.0.0.1:5432/mintswarm
projects:
  - project_id: widgets
    installations:
      - { installation_id: 12345678, account: acme, role: bee }
    repositories:
      - { repo_key: acme--widgets, repo: acme/widgets, work_branch: main, installation_id: 12345678 }
    trackers:
      - { tracker_key: acme--widgets, repo: acme/widgets, mapping: default }
    locations:
      definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
      settings:    { repo: acme/widgets, ref: main, path: .mintswarm }
    memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories, installation_id: 12345678 }
    decision_tracker: acme--widgets
development_runner:
  listen: 127.0.0.1:7443
  project_id: widgets
```

Replace `12345678` with the bee's installation id: in the organisation's settings, GitHub Apps, the bee's **Configure** page, whose URL ends in `/installations/<id>`. `serve` mints bee tokens from that installation for the code repository and the memory store, as the App id `apps.bee.id`, with the key from the SecretStore entry `apps.bee.private_key` names (see "Load the Apps' keys into the SecretStore" below).

`serve.yaml` also needs `secret_store.key`, the key-store entry the SecretStore's key is kept in, with `store`, `service` and `account`, such as `secret_store: { key: { store: secret-service, service: mintswarm-secret-store, account: acme-widgets } }`; or set `MINTSWARM_SECRET_STORE_KEY`, or its `_FILE` form, in the unit below, which gives the key itself. Without either, `serve` refuses to start, naming `secret_store.key`. The key, whether in the entry or in `MINTSWARM_SECRET_STORE_KEY`, is the base64 of exactly 32 random bytes, which `head -c 32 /dev/urandom | base64` makes. `serve` opens the SecretStore with it at start, and exits 1, naming `secret_store.key`, when the key cannot be read or does not decode to 32 bytes. [App roles and the secret_store settings](../architecture/authentication.md#app-roles-and-the-secret_store-settings) describes it.

Keep `listen`, `--api-listen` and `development_runner.listen` on loopback: nothing checks who calls them, and anyone who reaches the development runner can mint the project's tokens. The database password comes from `MINTSWARM_DATABASE_PASSWORD_FILE` in the unit below, so it is not in the file. [The settings](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/crates/server/README.md#the-settings) in `crates/server/README.md` lists every key.

### Load the Apps' keys into the SecretStore

As with `secret_store`, add the bee's and the keeper's `apps` entries to `serve.yaml`, each naming the SecretStore entry its private key goes in:

```yaml
apps:
  bee:
    slug: acme-mintswarm-bee      # the bee's slug, `slug` in bee-app.json
    id: 101                       # the bee's app id, `app_id` in bee-app.json
    private_key: bee-private-key
  keeper:
    slug: acme-mintswarm-keeper   # `slug` in keeper-app.json
    id: 102                       # `app_id` in keeper-app.json
    private_key: keeper-private-key
```

`jq -r '.slug, .app_id' "$MSW_APP_CONFIG"` and `jq -r '.slug, .app_id' "$MSW_KEEPER_CONFIG"` print each App's values. Then, from your checkout with the environment file sourced, apply the migrations and load each key from your key store with `mintswarm-server secret set`, under the name its `private_key` gives:

```sh
MINTSWARM_DATABASE_PASSWORD_FILE=~/.config/mintswarm/acme/widgets/db-password \
  mintswarm-server migrate --config ~/.config/mintswarm/acme/widgets/serve.yaml
MINTSWARM_DATABASE_PASSWORD_FILE=~/.config/mintswarm/acme/widgets/db-password \
  mintswarm-server secret set bee-private-key --config ~/.config/mintswarm/acme/widgets/serve.yaml \
  --from-file <(MSW_KEY_STORE="$(jq -r .key_store "$MSW_APP_CONFIG")" .mintswarm/dogfood/github/key-store.sh get \
    "$(jq -r .keychain_service "$MSW_APP_CONFIG")" "$(jq -r .client_id "$MSW_APP_CONFIG")")
MINTSWARM_DATABASE_PASSWORD_FILE=~/.config/mintswarm/acme/widgets/db-password \
  mintswarm-server secret set keeper-private-key --config ~/.config/mintswarm/acme/widgets/serve.yaml \
  --from-file <(MSW_KEY_STORE="$(jq -r .key_store "$MSW_KEEPER_CONFIG")" .mintswarm/dogfood/github/key-store.sh get \
    "$(jq -r .keychain_service "$MSW_KEEPER_CONFIG")" "$(jq -r .client_id "$MSW_KEEPER_CONFIG")")
```

- The process substitution, `<(…)`, needs bash or zsh. The key goes from the key store to `secret set` through a pipe and never touches the disk.
- If you give the SecretStore's key through `MINTSWARM_SECRET_STORE_KEY` or its `_FILE` form in the unit, rather than `secret_store.key`, set the same variable for these commands too; otherwise `secret set` refuses, naming `secret_store.key`.
- A `get` that fails gives an empty file, which `secret set` refuses with exit 2, writing nothing.
- Each run prints `set <name> version <uuid>`, never the key. Running it again only adds a newer version, so a failed or repeated run is safe to retry.
- `serve` reads these entries once at start, in one transaction, before it binds anything: the keeper's when a project has a code repository or `apps.keeper` is set, and the bee's when `development_runner` is set. It reads no App key from a key store, and neither `MSW_APP_CONFIG` nor `MSW_KEEPER_CONFIG`; `token`, `comment` and the other subcommands that run without a database still do. So migrate and load the keys before you start `serve`.

[Loading a secret with `secret set`](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/crates/server/README.md#loading-a-secret-with-secret-set) in `crates/server/README.md` describes the command.

### The systemd user unit

`serve` exits 1 when it loses its leader lock, so it runs under a supervisor that restarts it. Write `~/.config/systemd/user/mintswarm-serve.service`, with your key store in `--key-store` and your keeper's bot login, `<slug>[bot]`, in `--self-login`:

```ini
[Unit]
Description=mintswarm-server serve for acme/widgets
After=network-online.target

[Service]
Environment=MINTSWARM_DATABASE_PASSWORD_FILE=%h/.config/mintswarm/acme/widgets/db-password
ExecStart=%h/.local/lib/mintswarm/v0.1.0-rc.3/mintswarm-server serve \
  --config %h/.config/mintswarm/acme/widgets/serve.yaml \
  --api-listen 127.0.0.1:8788 \
  --self-login acme-mintswarm-keeper[bot] \
  --key-store secret-service --key-service mintswarm-webhook --key-account acme-widgets
Restart=always
RestartSec=5

[Install]
WantedBy=default.target
```

```sh
jq -r '.slug + "[bot]"' "$MSW_KEEPER_CONFIG"   # the keeper's bot login
systemctl --user daemon-reload
systemctl --user enable --now mintswarm-serve
journalctl --user -u mintswarm-serve -f
```

- `serve` acts as the keeper App of `apps.keeper`, with the key from its SecretStore entry, to read `tracker.ingest.trusted.authors` from your work branch, and tells the keeper's own events, classed SELF, from a person's. The keeper is the plane's App, so its bot login, `apps.keeper.slug` and `[bot]`, is the plane's own. The issues that the keeper or the bee labels are trusted too, the bee's, `apps.bee.slug` and `[bot]`, only when `serve.yaml` has `apps.bee`. While it serves a project with a code repository, `serve` does not start without `apps.keeper`, and once the database answers, exits 1, naming the keeper's entry, when that entry has no version or does not hold a key that signs; while the database cannot be reached, it waits before it binds anything.
- The `--key-store`, `--key-service` and `--key-account` flags must match the `put` above. Without them `serve` reads the secret from `MSW_WEBHOOK_SECRET`, and exits 1 when that is unset.
- A key store that needs a session, such as a locked GNOME Keyring, must be unlocked before the unit starts.
- On start it prints `listening on http://127.0.0.1:8080` and `serving the API on http://127.0.0.1:8788`. `curl -s http://127.0.0.1:8080/readyz` answers `ready` once it holds the lock and has applied its migrations.

Besides the watch log, `serve` migrates the database, prunes the log to seven days or 10000 events by default, and polls GitHub's status page into the same database.

### The tunnel and the keeper's webhook

GitHub must reach `listen` over HTTPS. Point your own tunnel at it, such as `ngrok http 127.0.0.1:8080` or a Cloudflare Tunnel to `http://127.0.0.1:8080`, and note its public address.

Add the tunnel's address to `serve.yaml` as `installation.public_origin`:

```yaml
installation:
  public_origin: https://<tunnel address>
```

Then restart `mintswarm-serve`. The keeper's webhook URL is then the tunnel address followed by `/github/webhook/keeper`, the **Webhook URL** set below, and `serve` logs no webhook warning at start. The single repository of this guide's `serve.yaml` needs no `config_repository`. [Forwarding GitHub webhooks to a local plane](../architecture/authentication.md#forwarding-github-webhooks-to-a-local-plane) describes the settings and the forwarders.

Then, in the keeper App's settings (organisation settings, Developer settings, GitHub Apps, the keeper, General):

1. Tick **Active** under **Webhook**.
2. Set **Webhook URL** to the tunnel's address followed by `/github/webhook/keeper`, such as `https://widgets-hooks.example.com/github/webhook/keeper`.
3. Set **Webhook secret** by hand to the secret you stored, then `unset secret`.
4. Check that **Subscribe to events** lists the events of `keeper.json`'s `default_events`.

GitHub sends a `ping` at once; the App's **Advanced**, **Recent Deliveries** shows it answered `202`. The bee keeps no webhook.

### Choose the ownership policy

The plane trusts the owners that `CODEOWNERS` names for `.mintswarm/config.yaml` only at an accepted state, which the host operator records once. From your checkout with the environment file sourced, run:

```sh
MINTSWARM_DATABASE_PASSWORD_FILE=~/.config/mintswarm/acme/widgets/db-password \
  mintswarm-server setup ownership --config ~/.config/mintswarm/acme/widgets/serve.yaml
```

It shows the rules of `main` read from its rulesets as the keeper, or asks whether `main` requires Code Owners review and dismisses stale approvals when they cannot be read; classic branch protection is never read. It then asks `changes`, `github` or `reviewed`, and `bypass_by_owner` under `reviewed`, and shows the config owners at the head of `main`. Only `yes` records that head as the first accepted state and writes `installation.ownership` into `serve.yaml`; anything else writes nothing. Then `systemctl --user restart mintswarm-serve`, since `serve` reads the policy at start. [Setting up ownership](../architecture/authentication.md#setting-up-ownership-setup-ownership) describes the prompts, the writes and what a failed write leaves.

### The runner directory

The session runs its runner daemon in `build/runner` of your main checkout, joined to the development runner. Join it, then write its plane into its `runner.yaml`, replacing the empty config `join` wrote:

```sh
cd ~/src/widgets
mintswarm-runner --work-dir build/runner join
printf 'plane_address: http://127.0.0.1:7443\n' > build/runner/runner.yaml
```

The daemon asks the Claude Code and the Codex CLI on its `PATH` how much of their accounts' usage limits is used, at its start and then every 15 minutes, without a model turn. Two optional keys of `runner.yaml` change that: `harnesses` names the CLIs to ask, such as `harnesses: {claude: }`, and `usage_poll_interval` the seconds between two polls, from 60 to 86400. `harnesses: {}` turns the polling off. [The usage poll](../architecture/runner-protocol.md#the-usage-poll) says which logins are polled and how the CLIs run.

### The session plugin

The session plugin brings the watch's events into the session and runs the session MCP, which starts and stops the runner daemon, and beside it the console MCP, which gives the session the plane's login, observe, directive and ticket tools. Its archive must be the same tag as the binaries in `MSW_BIN_DIR`. Download and check it, then unpack it beside the binaries:

```sh
cd ~/.cache/mintswarm/$VERSION
base=https://github.com/mintswarm/mintswarm/releases/download/$VERSION
curl -fsSLO "$base/mintswarm-session-plugin.tar.xz" && curl -fsSLO "$base/mintswarm-session-plugin.tar.xz.sha256"
sha256sum -c mintswarm-session-plugin.tar.xz.sha256
mkdir -p "$MSW_BIN_DIR/plugin" && tar -xJf mintswarm-session-plugin.tar.xz -C "$MSW_BIN_DIR/plugin"
```

Add the unpacked directory as a marketplace, then install the plugin at local scope in your main checkout:

```sh
claude plugin marketplace add "$MSW_BIN_DIR/plugin"
cd ~/src/widgets
claude plugin install mintswarm-session@mintswarm --scope local
```

- **`plane_watch_url`** is the plugin's one option: the watch it reads, and also the Control API address the bundled `mintswarm-console` server gets as `MSW_PLANE_URL`. Set it in the plugin's options in `/plugin`, which stores it under `pluginConfigs`. Its default, `http://127.0.0.1:8788`, already matches the unit's `--api-listen`, which serves the watch.
- **The job MCP.** The per-job agents (section 8) run the job MCP from `build/mcp/job-mcp/` of your main checkout. Link it to the plugin's bundle:

  ```sh
  mkdir -p build/mcp && ln -sfn "$MSW_BIN_DIR/plugin/mintswarm-session/build/mcp/job-mcp" build/mcp/job-mcp
  ```

- **The runner.** The session MCP starts `$MSW_BIN_DIR/mintswarm-runner`, so start `claude` from a shell that sourced the environment file. The runner keeps running after the session ends, with the environment it was started in, and `runner_stop` stops it. After a change to the environment file, start `claude` from a shell that sourced it and call `runner_restart`.

## 8. Running the session

Start Claude Code in your main checkout, on the work branch, from a shell that sourced the environment file:

```sh
cd ~/src/widgets && git switch main && git pull
. ~/.config/mintswarm/acme/widgets/env
claude
```

The session follows the session procedure, "Session procedure" in `.mintswarm/dogfood/github/README.md`, now in your own tree ([the same file at the tag](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/.mintswarm/dogfood/github/README.md#session-procedure)). It runs the procedure through the `msw-*` skills and dispatches the `msw-<stage>` agents you rendered. The procedure is written for mintswarm's own repository. Read each mintswarm value it names as yours:

| The procedure names | Read it as |
| --- | --- |
| `mintswarm/mintswarm`, as `--repo` and in `git` URLs | `acme/widgets`: `$MSW_REPO`, the repository in your project setup file |
| `<repo>` | `acme/widgets` |
| `master`, `origin/master`, `--into master`, "(`master` here)" | `main`, `origin/main`: the `work_branch` in your project setup file |
| `<work branch>` | `main` |
| `<work-branch checkout>`, `<main checkout>` | `~/src/widgets`, your main checkout on `main` |
| `~/.config/mintswarm/bee-app.json` | `~/.config/mintswarm/acme/widgets/bee-app.json`, through `MSW_APP_CONFIG` |
| `~/.config/mintswarm/keeper-app.json` | `~/.config/mintswarm/acme/widgets/keeper-app.json`, through `MSW_KEEPER_CONFIG` |
| `build/runner-at-base/<origin/work branch sha>/mintswarm-runner`, in the dispatch's tracker command | `$MSW_BIN_DIR/mintswarm-runner` |
| `runner-at-base.sh` building the runner or the server at the merge base | the same calls; with `MSW_BIN_DIR` set it runs the installed binaries and builds nothing |
| `mintswarm-runner tool glossary` in step 18 | the same, from `PATH` |
| `build/corpus/`, the corpus directory | `build/corpus/` of `~/src/widgets`, set up in section 3 |
| `cargo xtask model-fetch --pins crates/runner/tests/fixtures/bge-small-en-v1.5.tsv --dir build/corpus` | the model fetch of section 3, from the tooling's `bge-small-en-v1.5.tsv` |
| `.github/workflows/glossary.yml` and the gates workflow | `.github/workflows/mintswarm-glossary.yml` and `.github/workflows/mintswarm-gates.yml` |
| `AGENTS.md`, `CONTRIBUTING.md`, `docs/conventions/` in the merge triage's `work-branch.patch` | your own convention documents |
| the repository setting that deletes head branches (`CONTRIBUTING.md`) | the same setting on your repository (section 4) |
| `crates/server/README.md`, `crates/core/src/item_dag/trigger.rs`, `crates/domain/src/decision.rs`, `crates/github/src/filing.rs`, `crates/proto/src/job/planner.rs`, `crates/rules/src/render/decision.rs`, `crates/runner/src/tool/decision.rs`, `crates/runner/src/tool/field.rs`, `crates/runner/src/tool/issue.rs`, `docs/architecture/approvals.md`, `docs/architecture/metrics.md`, `docs/architecture/session-plugin.md`, `docs/architecture/state-sync.md`, `docs/architecture/tracker-corpus.md` | not in your tree: read them at `https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/<path>` |

The procedure's mints, comments and other server calls run `runner-at-base.sh --server --head origin/main …` with `--repo acme/widgets`, and each command that takes [the record options](https://github.com/mintswarm/mintswarm/blob/v0.1.0-rc.3/crates/server/README.md#the-record-options) also with `--project-setup ~/src/widgets/.mintswarm/dogfood/project-setup.yaml`, your project setup file. The memory tools work once the session MCP's `runner_start` has run. Each stage is bound with

```sh
bash .mintswarm/dogfood/runner-at-base.sh --head origin/main --work-dir build/runner job-agent --worktree . --job <job id> --stage <stage>
```

and then `msw-job-<job id>--<stage>` is dispatched. When the job ends, landed or closed, end it on the runner daemon and delete its per-job agents:

```sh
bash .mintswarm/dogfood/runner-at-base.sh --head origin/main --work-dir build/runner job-agent --worktree . --job <job id> --remove
```

The stage sources are mintswarm's, and some of their text speaks of its Rust stack. Your `AGENTS.md`, `CONTRIBUTING.md` and config steer the stages towards your own; adapting the stage text itself is yours to do, and an upgrade overwrites it (section 9).

## 9. Upgrading

Install a new tag's binaries and tooling together, never one without the other: the scripts, skills and stages of one tag expect that tag's binaries.

1. **Binaries.** Download and check the new tag's archives as in section 3, and unpack them into a new version directory, `~/.local/lib/mintswarm/<new tag>`. Move `MSW_BIN_DIR` and `PATH` in the environment file, and the `ExecStart` path of the systemd unit, to it; then `systemctl --user daemon-reload` and `systemctl --user restart mintswarm-serve`. Keep the old directory until the upgrade has landed, to go back to.
2. **Tooling, in one PR.** On a topic branch, unpack the same tag's tooling and copy its `tree/.` over your checkout, then render the agents again with `mintswarm-runner tool render-agents --worktree .`. Review the diff: it overwrites any local edit you made to the shipped files, such as stage text you adapted. Merge the PR before the session runs on the new binaries.
3. **The model.** Compare the new tooling's `bge-small-en-v1.5.tsv` with the old; fetch again only when it changed.
4. **Plugin.** Move the plugin to the new tag's archive:
   1. run `claude plugin marketplace remove mintswarm`;
   2. download and check the new tag's plugin archive as in section 7, and unpack it into the new `$MSW_BIN_DIR/plugin`;
   3. run `claude plugin marketplace add "$MSW_BIN_DIR/plugin"`;
   4. in your main checkout, run `claude plugin install mintswarm-session@mintswarm --scope local`;
   5. relink `build/mcp/job-mcp` to the new plugin's bundle, as in section 7;
   6. restart the session.

Your own files are never in the tooling, so an upgrade never overwrites them: the gate setup action, `.gitignore`, `.mintswarm/config.yaml`, the project setup file, the glossary, `.claude/settings.json` and `.github/CODEOWNERS`. After the copy, check that `.claude/settings.json` still lists every skill the new tooling has and holds no `Bash` rule; regenerate it as in section 3 when either is not so.
