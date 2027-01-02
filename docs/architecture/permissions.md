# Permissions

Each pipeline agent declares agent capabilities within a ceiling that the maintainers own at the definitions location. Permission grants refine those capabilities, one file per rule, at the settings location. The runner decides every tool call against the policy built from them. A shell use that no rule settles becomes a permission request, an interaction job that suspends the attempt until a person answers it. mintswarm changes a location only through PRs bound to a person: the keeper reports the advisory settings check on every PR into a branch that holds a location, and never merges its own PRs while that check fails, so mintswarm cannot change the ceiling. People's own merges are never blocked. This document describes the homes, agent capabilities, the ceiling, permission grants and their matchers, the effective policy, the pinned policy, interception for Claude Code and Codex, permission requests, change authorisations and the two change flows, the settings check, the keeper's merge rule, the post-merge check and protection. The design is [#630](https://github.com/mintswarm/mintswarm/issues/630), §§1–13; the locations themselves are described in [The project record](projects.md#the-record) and [The project's trackers](project-trackers.md#the-settings-location), and the loader in [Pipelines](pipelines.md).

**Status.** The four capability names, the shell lexer, the matchers, the ceiling, rule and policy documents, the policy build and the decision on a tool call are built, in [`crates/domain/src/permissions.rs`](../../crates/domain/src/permissions.rs); nothing runs the decision yet. The [homes](#homes) of the ceiling and the permission tree, the loading of the ceiling and `LocationReader::list` are built, in [`crates/config/src/homes.rs`](../../crates/config/src/homes.rs) and [`crates/config/src/project_config.rs`](../../crates/config/src/project_config.rs). The pin and the gate read the permission tree and run the policy build, through [`crates/config/src/permission_sources.rs`](../../crates/config/src/permission_sources.rs), and the pin stores the policy ([The pinned policy](#the-pinned-policy)). What each harness version does where interception relies on it is recorded, in [`recorded/claude.toml`](../../crates/runner/src/harness/recorded/claude.toml) and [`recorded/codex.toml`](../../crates/runner/src/harness/recorded/codex.toml), and `harness_inputs` in [`recorded.rs`](../../crates/runner/src/harness/recorded.rs) turns an entry into the harness inputs of one attempt; nothing calls it yet. A pipeline agent's `capabilities` key and the loader's check of it against the ceiling are built, in [`crates/domain/src/pipeline/`](../../crates/domain/src/pipeline/). The `capabilities` key of a stage file's frontmatter and the runner's mapping of capabilities to Claude Code tools are built, in [`crates/config/src/stage_definition.rs`](../../crates/config/src/stage_definition.rs) and [`crates/runner/src/harness/claude.rs`](../../crates/runner/src/harness/claude.rs). The Claude Code launch without the hook and the prompt tool is built, in the Claude Code adapter ([Harness adapters](harness-adapters.md)); nothing in the job loop starts it yet. The plane's side of [permission requests](#permission-requests) is built: the shell parser, the answer table, narrowing and the raw-allow test in `domain::permissions`, `scrub_tokens` in `domain::scrub`, and the item rules, the answer and the policy blob download in [`crates/core/src/permissions.rs`](../../crates/core/src/permissions.rs) and [`crates/core/src/runner_link/permission.rs`](../../crates/core/src/runner_link/permission.rs); the runner sends no request yet ([The runner protocol](runner-protocol.md#permission-requests)). Everything else is planned, and each section names the issue that builds it.

## Where it lives

Built:

- [`crates/domain/src/permissions.rs`](../../crates/domain/src/permissions.rs), `domain::permissions`: `Capability`, the shell lexer, matchers, canonical forms, cover and rule file names; the ceiling, rule and policy types, `build_policy` and `Policy::decide`.
- [`crates/domain/src/permissions/parse.rs`](../../crates/domain/src/permissions/parse.rs) and [`parse/word.rs`](../../crates/domain/src/permissions/parse/word.rs): `parse`, the fail-safe shell parser the raw-allow test reads an unclassified command with.
- [`crates/domain/src/permissions/answer.rs`](../../crates/domain/src/permissions/answer.rs): the asked command, `offers` and `answer_rule`, the [answer table](#permission-requests); [`narrow.rs`](../../crates/domain/src/permissions/narrow.rs): `narrow`; [`raw_allow.rs`](../../crates/domain/src/permissions/raw_allow.rs): `RAW_ALLOW_COMMANDS` and `raw_allow_refusal`.
- [`crates/domain/src/scrub.rs`](../../crates/domain/src/scrub.rs): `scrub_tokens`, which the memory check's token detectors use too.
- [`crates/core/src/permissions.rs`](../../crates/core/src/permissions.rs): `PgItemRules`, the item rules in `item_permission_rules`, the answer, revocation and `end_item`.
- [`crates/core/src/runner_link/permission.rs`](../../crates/core/src/runner_link/permission.rs): `RunnerLink::permission_request` and `RunnerLink::get_blob`.
- [`api/schemas/permissions/v1/`](../../api/schemas/permissions/v1/): the generated schemas of the ceiling, a rule file and the policy.
- [`crates/config/src/homes.rs`](../../crates/config/src/homes.rs): the homes of the ceiling, `DocumentKind::Ceiling`, and of the permission tree, `TREE_HOMES`.
- [`crates/config/src/project_config.rs`](../../crates/config/src/project_config.rs): the loading of the ceiling, and `LocationReader::list`, which lists a path of a location.
- [`crates/config/src/permission_sources.rs`](../../crates/config/src/permission_sources.rs): the reading of the permission tree, `read_grants` and, on disk, `read_disk_grants`; `refused_stage_files`; and `project_policy`, the policy build from the stage files, the ceiling and the grants.
- [`crates/config/src/disk.rs`](../../crates/config/src/disk.rs): `list_disk`, the [listing](#homes) of a path on disk.
- [`crates/core/src/pins.rs`](../../crates/core/src/pins.rs): the policy build at pin, and the storing of the [pinned policy](#the-pinned-policy).
- [`crates/config/src/stage_definition.rs`](../../crates/config/src/stage_definition.rs): the stage frontmatter reader, and `stage_capabilities`, which gives the capabilities each stage file declares, by stage name.
- [`crates/runner/src/harness/claude.rs`](../../crates/runner/src/harness/claude.rs): `tools`, the mapping of each capability to Claude Code tools.
- [`crates/runner/src/harness/recorded.rs`](../../crates/runner/src/harness/recorded.rs): `recording`, the recorded facts of a harness version on a platform, and `harness_inputs`, the [harness inputs](#the-effective-policy) of one attempt; the facts are in [`recorded/`](../../crates/runner/src/harness/recorded/).
- [`crates/runner/tests/harness/experiments/`](../../crates/runner/tests/harness/experiments/): the [harness experiments](#interception) that write them.
- [`api/proto/mintswarm/job/v1/permission.proto`](../../api/proto/mintswarm/job/v1/permission.proto): the permission request, its acknowledgement and answers, and the item rule, as messages; [The runner protocol](runner-protocol.md#permission-requests) describes them.

Planned:

- `domain::permissions::settings_check`, with its fact gathering beside `crates/core/src/keeper/checks.rs` ([#1862](https://github.com/mintswarm/mintswarm/issues/1862)).
- `mintswarm-runner tool permission-hook` and the job MCP's `permission_prompt` ([#1870](https://github.com/mintswarm/mintswarm/issues/1870)).
- The change authorisation type in `crates/domain` ([#1872](https://github.com/mintswarm/mintswarm/issues/1872)).

## Homes

**Status.** The homes of the ceiling, the permission tree and the installation document, the loading of the ceiling, the installation document's reader and `LocationReader::list` are built. Only the policy build reads the permission tree, at pin and in the gate. The agent key is built, and so is the reader of the interim stage-file source, in [`crates/config/src/stage_definition.rs`](../../crates/config/src/stage_definition.rs), from which the policy build takes the capabilities.

| Content | Location | Path under the location | Owner (CODEOWNERS) |
| --- | --- | --- | --- |
| The ceiling | definitions | `ceiling.yaml` | maintainers only |
| Agent capabilities (the agent key and the interim stage-file source) | definitions | `pipelines/**` (agent `capabilities`), a pipeline pack, or until [#1415](https://github.com/mintswarm/mintswarm/issues/1415) `stages.md` | as those files |
| Permission grants | settings | `permissions/<agent>/<capability>/<name>.yaml` | maintainers |
| The installation document (`providers`, later installation-wide plane options) | settings, of the config repository only | `installation.yaml`; config ownership at the settings location is tested at this path, `installation_path` (`.mintswarm/installation.yaml` for this project), and on the default branch at `.mintswarm/config.yaml` | maintainers |
| Other factory settings | settings | `settings.yaml`, `mappings/`, `trust.yaml`, `repository-settings/`; for this project the transitional `config.yaml` | as those files |

**The ceiling's home.** `crates/config/src/homes.rs` has `DocumentKind::Ceiling`, one of the eight entries of `ALL`: its template is `ceiling.yaml`, its location `Definitions`, its scope `Project` and its prefix `["ceiling"]`, with the rows `ceiling.version`, `ceiling.capabilities`, `ceiling.deny`, `ceiling.credentials` and `ceiling.network`. The ceiling is a loader document: `load_project_config` loads it as an `OptionalDocument`, and `pin_item` records it in `job_config` like every other document. It is read from its own file beside the transitional `config.yaml` too. The load lists its path first. Nothing there is the open ceiling, and its content is not read. A directory, a symbolic link or a submodule there, or on the way to it, fails the load (`ProjectConfigError::NotPlainFile`), and so does a listing that fails, or a listed file that is absent when read, so a ceiling is never taken for an open one. A `ceiling:` block in any document, an empty one included, is refused, and the error names its home. `split` and `Transitional::new` refuse a `ceiling` or a `permissions` key in the transitional `config.yaml`.

**The installation document's home.** `crates/config/src/homes.rs` has `DocumentKind::Installation`, the last of the eight entries of `ALL`: its template is `INSTALLATION_FILE`, `installation.yaml`, its location `Settings`, its scope `Project` and no prefix, with the one row `providers`, in the grammar of `providers` in `mintswarm.yaml`, except that an oidc entry's `client_secret` must name an entry under `oidc-clients/` in the store of secrets and a proxy entry is refused at `providers.<id>.kind`, since trusted proxy addresses are the host's setting. Only `read_installation` reads it, from the text, the location it was found at and the config repository's settings location, which `PlaneConfig::config_settings_location` gives. It refuses the document, naming its home, anywhere but that location, the same host, the repository ignoring case, the same ref and the same path. `installation_path` gives its path from the repository's root, the path the settings location's config-owner test uses. `split` refuses `providers` in the transitional `config.yaml`, naming `installation.yaml` as its home. `definitions.yaml`, the repository file and `settings.yaml`, the documents without a prefix, refuse it naming `installation.yaml` as its home, while a document with a prefix reads it under that prefix, as `tracker.providers` or `ceiling.providers`, and refuses it as an unknown key. It is not a loader document: the plane's reader of the installation document's login providers reads it at the settings location's accepted commit ([Login providers from the installation document](authentication.md#login-providers-from-the-installation-document)).

**The permission tree** is not a loader document. It is a file-tree home, the one entry of `TREE_HOMES`: its key is `permissions`, its location `Settings` and its template `permissions/<agent>/<capability>/<name>.yaml`. Only the policy build reads it ([The pinned policy](#the-pinned-policy)), and it is not recorded in `job_config`. A `permissions` key in any document is refused, with an empty block too, and the error names its home.

**Listing.** `LocationReader::list(location, commit, path) -> Listing` says what is at a path at a commit, and what is below it at any depth, with sorted paths from the repository's root:

- `found`: the entry at the path, or the first entry on the way to it that is no directory, with its `EntryKind`; none when nothing is there;
- `files`: the regular files below the path;
- `others`: every entry below that is neither a regular file nor a directory, with its kind.

A kind is a regular file, a directory, a symbolic link, a submodule, a nested repository, an empty directory, or another entry such as a socket. Git modes and GitHub's modes and types tell the first four apart; only a listing on disk finds a nested repository or an empty directory. No link is followed. `Listing::refused` gives what a reader of the permission tree has to refuse: what is found at or on the way to the path when it is no directory, then `others`.

An empty listing means one thing only: the reader serves the path, and nothing is there. A reader that is asked for a location, a commit or a path it does not serve gives an error.

| Implementor | Where | How it lists |
| --- | --- | --- |
| `GitLocationReader` | `crates/runner/src/exec/git/location.rs` | `git ls-tree -r` |
| `WorkingTreeReader` | `crates/runner/src/tool/project_setup/working_tree.rs` | `list_disk`, from the top of the working tree |
| `KeeperLocations` | `crates/core/src/keeper_client.rs` | `list_tree_at`, beside `read_file_at` |
| `HostedLocations` | `crates/core/src/pins.rs` | through `PinHost::list_files` |
| `PinnedLocations` | `crates/core/src/field_maps.rs` | only a path with a settings row at the commit: a regular file, or nothing for a row with a null sha256; every other path, the ceiling and the permission tree among them, is `OutOfRepository`, since the rows do not say what a directory holds |
| Test fakes | `crates/config/tests/project_config.rs`, `crates/runner/src/harness/tests/mod.rs`, `crates/server/tests/setup.rs`, `crates/server/tests/keeper_external.rs` | their own files |

On GitHub, listing the permission tree reads only the `permissions/` subtree, recursively; when the result is truncated, it walks the tree's three fixed levels instead. The walk refuses, as too large, a directory at the third level and a truncated answer of its own, so a listing is never cut short.

On disk, `list_disk(base, path)` checks every segment below the base and never judges the base itself: a `.git` entry in it and links above it are accepted. A directory below it that holds a `.git` entry is a nested repository, and is not entered.

The policy build refuses every entry that is neither a regular file nor a directory at, under or on the way to `permissions/`, all named at once, a link to a README among them: skipping one could lose a deny. Likewise it refuses anything but a regular file in a stage file's place, or on the way to one, since an agent left out would make its denies tolerated errors.

**This project** keeps both locations at `.mintswarm` on `master`, so its ceiling is `.mintswarm/ceiling.yaml` and its permission grants are under `.mintswarm/permissions/`. Elsewhere the separate settings location stays the default, and onboarding offers it.

## Agent capabilities

**Status.** The four capability names `read`, `search`, `shell` and `edit` are built, and so is the policy's use of them. A pipeline agent declares them under its agent key, which the loader checks against the ceiling, and, for the interim source, in its stage file's frontmatter `capabilities`, a `[ ]` list that the reader refuses when it is not a list, is empty or names an unknown capability. The runner maps each capability to Claude Code's tools: `read` to `Read`, `search` to `Grep` and `Glob`, `shell` to `Bash`, and `edit` to `Edit` and `Write`. The reader of the interim source, `stage_capabilities`, is built too. The rest of this section is planned, each part with its issue, except where a part says it is built.

| Capability | Claude Code tools | Codex |
| --- | --- | --- |
| `read` | `Read` | known-safe read commands ([Codex](#codex)) |
| `search` | `Grep`, `Glob` | known-safe search commands ([Codex](#codex)) |
| `shell` | `Bash`, `BashOutput`, `KillShell` | every command |
| `edit` | `Edit`, `Write`, `MultiEdit` | `apply_patch` file changes |

The tools `BashOutput`, `KillShell` and `MultiEdit` are planned with [#1870](https://github.com/mintswarm/mintswarm/issues/1870), and the Codex column with [#1871](https://github.com/mintswarm/mintswarm/issues/1871). On Codex, `read` and `search` are in effect for every agent when the version's recorded entry lists known-safe commands ([Codex](#codex)). The recorded version of Claude Code, 2.1.348, offers no `BashOutput`, `KillShell` or `MultiEdit`.

- **The agent key.** `agents.<name>.capabilities` is a list of capability names, empty when absent; an unknown name or a duplicate is a phase 1 schema error, and a capability outside the ceiling a phase 9 error ([The `check` tool](pipelines.md#the-check-tool)). The key is checked and compiled, and the policy does not read it yet: [#2089](https://github.com/mintswarm/mintswarm/issues/2089) makes it the only source and switches the policy to it, once [#1415](https://github.com/mintswarm/mintswarm/issues/1415) lands.
- **The interim source.** Until then, the policy takes, at pin and in the gate, an agent's capabilities from its stage file's frontmatter, with the stage name as the agent name. The reader is `stage_capabilities` in [`crates/config/src/stage_definition.rs`](../../crates/config/src/stage_definition.rs), and goes away with `STAGE_FILES`.
- **One type.** `Capability` in `domain::permissions` is the one type of the four names.
- **The policy** gives each agent only the tools of the capabilities it declares, within the ceiling ([The effective policy](#the-effective-policy)).

## The ceiling

The ceiling, `ceiling.yaml` at the definitions location, holds the capabilities any agent may declare, the denies that win over every permission grant and item rule, the credential targets stages may reach, and the network grant. The example below is illustrative, and is no project's ceiling:

```yaml
version: 1
capabilities: [read, search, shell, edit]   # what any agent may declare; all four when absent
deny:                                        # per capability, in its matcher form
  shell: ["git push", "ssh"]
  edit: [".mintswarm/ceiling.yaml", ".mintswarm/permissions/**"]
  read: ["**/.env"]
credentials: []                              # credential targets stages may reach
network: { hosts: ["index.crates.io", "static.crates.io"] }   # the network grant
```

- Every key is optional, and an absent ceiling is open: all four capabilities, no denies, no credential targets and no network. An empty `capabilities` list allows none.
- An unknown key, a version other than 1, a capability listed twice, an empty credential target or host, a key or a file without a value, and a list in place of a mapping are refused, so no limit in the file's content is lost unnoticed. A shell deny is a prefix. A deny whose matcher does not parse is a load error that names the capability and the text.
- Only a regular file is a ceiling. Anything else at its path, or on the way to it, is refused, at every load ([Homes](#homes)) and by the `check` tool, which reports it as `bad_ceiling`: a link's target may lie outside the path only the maintainers own.
- The edit denies cover `agents` paths on purpose: the keeper never merges job PRs that change them ([The keeper's merge rule](#the-keepers-merge-rule)).
- The credential targets and the network grant are enforced by [#550](https://github.com/mintswarm/mintswarm/issues/550).
- The schemas `api/schemas/permissions/v1/ceiling.schema.yaml`, `rule.schema.yaml` and `policy.schema.yaml` are generated from the serde types, and the `schemas-drift` gate keeps them equal to the types.

## Permission grants

A permission grant is one file at `permissions/<agent>/<capability>/<name>.yaml` at the settings location, and its path is its identity. It refines a capability its agent declares; a capability needs no grant. `version`, `effect` and `match` are required, and an unknown key is refused.

```yaml
version: 1
effect: allow          # allow | deny; read, search and edit take deny only
match: "cargo test"    # one matcher, in the capability's language
exact: false           # shell only: true matches the whole command, not a prefix
note: "gates run unit tests"
```

Deny wins: a deny from the ceiling, a deny grant or a deny item rule settles a use before any allow is considered.

## Matchers

The matcher language is built in [`domain::permissions`](../../crates/domain/src/permissions.rs). What it refuses in a matcher's text is a `BadMatcher`.

**File names.** A grant's file name is `<slug>--<hash>.yaml`:

- the slug is the canonical matcher, lower-cased, with each run of characters outside `[a-z0-9]` replaced by `-`, the ends trimmed, and then cut to 48 characters;
- the hash is the first 12 hex digits of the sha256 of the canonical matcher, with `=` before the digits when exact.

The prefix `git push` is in `git-push--c32f2b1a66f8.yaml`, and the exact `git push` in `git-push--=c32f2b1a66f8.yaml`.

A file whose name does not match its matcher is refused. An allow and a deny for one matcher share a path.

**The shell lexer** in `domain::permissions` reads a command as bash and zsh do, from POSIX Shell Command Language §2.3 and §2.10, and returns either simple commands or `Unclassified`:

- **continuations:** a backslash-newline is dropped outside single quotes, unless the backslash is itself quoted;
- **quoting:** single quotes, double quotes and backslash, with a quoted flag per character;
- **operators:** `;`, `&`, `|`, `&&`, `||` and newline split simple commands, and a newline with no command before it is skipped;
- **redirections:** `<`, `>`, `>>`, `<&`, `>&`, `<>` and `>|`, each with an optional fd of one digit, are recorded per command;
- **`Unclassified`** covers any unquoted or double-quoted `$` and backticks; `&>`, `&>>`, `|&`, `<(`, `>(` and `=(`; here-documents; `(`, `)`, `{`, `}`, `[[`, `]]` and `((`; brace expansion in a word; an unquoted `!`, and `~` or `#` at a word's start; a reserved word in command position and a leading assignment; an argv[0] containing `/`; a wrapper as argv[0] (`env`, `command`, `exec`, `builtin`, `eval`, `nohup`, `nice`, `time`, `timeout`, `xargs`, `sudo`, `doas`, or `sh`, `bash`, `zsh` or `dash` with `-c`, also in a group such as `-lc`), in any letter case, because macOS finds `env` as `ENV` too; every form that bash and zsh read differently; and anything the lexer cannot parse.

Forms the two shells read differently include text glued to `>&-`, a number of two digits before a redirection, a number between two redirections as in `2>&1>f`, a subscript in the first word, zsh's `=ls`, `<1-5>` and `noglob`, and a continuation inside an operator. The lexer assumes the shells' default options, and no alias or function that replaces a command name ([Interception](#interception)).

**Shell matching.**

- Matcher text is read by its own rules: tokens separated by spaces and tabs, quoted as in a shell, and each taken literally. An unquoted glob character, operator, redirection, newline, parenthesis, brace or `!`, a `$` or backtick that is not literal, a continuation, an unfinished quote and a control character other than a quoted tab or newline are each a `BadMatcher`.
- A command word with an unquoted `*`, `?` or `[` equals no token.
- A prefix matcher matches a simple command whose argv starts with its tokens, and an exact matcher one whose argv equals them.
- An allow matches only a command that is exactly one simple command, without redirections and without an unquoted glob character in any word.
- A deny matches when any simple command matches, whatever its redirections. Glob words after a prefix's tokens do not matter either: a deny on `git push` matches `git push 2>&1` and `git push origin *`.
- Neither matches an `Unclassified` command. A matcher that names such a form, such as `sudo` or `bash -c`, is valid but matches no command. As a ceiling deny it still counts in the raw-allow test ([Permission requests](#permission-requests)).

**Path globs** (`read`, `search`, `edit`) are relative to the worktree root. `**` is a whole segment matching zero or more segments, and `*` and `?` match within one segment, a leading dot included. So `src/**` also matches `src`, and `**/.env` matches `.env`. There are no classes, braces, backslashes, control characters, empty, `.` or `..` segments, leading `/`, or `**` as part of a segment. A glob is matched against a normalised path. Path grants are deny only. In tree, the permission tree's own files match `<L>/permissions/**/*.yaml`, where `<L>` is the location path.

**Canonical forms.**

- **Shell tokens:** a token is written bare when every character is in `[A-Za-z0-9_@%+=:,./-]`; otherwise it is single-quoted, with `'` written `'\''`, and an empty token is `''`. Tokens are joined by single spaces.
- **Globs:** repeated `**` segments collapse into one.
- **Hashing:** a policy, a ceiling or a grant set is hashed in its RFC 8785 form.

**Cover.** A covers B when every use B matches is matched by A. For prefixes, A's tokens are a prefix of B's; an exact matcher is covered by every prefix of its tokens; two prefixes overlap when one covers the other. For globs, B's language is included in A's, decided on their automata over characters with `/` as the separator. The decision follows at most 1,000,000 automaton states, and past that the answer is not covered. A shell and a path matcher never cover each other.

**What a shell allow grants.** An allow for `cargo test` runs whatever `cargo test` executes. A deny stops only the forms it names: `git -C . push` gets past a deny on `git push`. Containment is [#550](https://github.com/mintswarm/mintswarm/issues/550)'s.

## The effective policy

The policy for agent X is the pinned policy blob ([The pinned policy](#the-pinned-policy)) plus the work item's item rules for X. `Policy::decide` judges each call in the order below, and every decision carries a trace. The runner and the plane decide only through it: the runner calls `decide`, and the plane, which has no worktree and no harness values, calls `decide_shell`, which judges a received command by the same shell rules.

**Tool classes.**

- **Always allowed**, whatever the harness's table says: the job MCP's tools other than `permission_prompt` (`save_memory`, `recall`, and the ask tools of [#360](https://github.com/mintswarm/mintswarm/issues/360) and [#926](https://github.com/mintswarm/mintswarm/issues/926)); Claude Code's `TodoWrite`; and `BashOutput` and `KillShell` for an agent with `shell`.
- **Always denied**, whatever the table says: direct calls to `mcp__mintswarm-job__permission_prompt`; `Task`, `WebFetch`, `WebSearch` and `NotebookEdit`; other MCP servers' tools, a name such as `mcp__mintswarm-job__x__tool` or `mcp__mintswarm-job___x` included, because it can belong to a server whose name starts like the job MCP's; and any tool name missing from the harness's tool-name table.
- **Denied for lack of facts:** any other tool of an agent the policy does not hold, and an input that cannot be read, cannot be resolved or does not fit the tool's capability.
- **Capability tools:** denied with "no capability" when X lacks the capability, and otherwise judged as below.

**Harness inputs.** `Policy::decide` takes three inputs from the harness: its tool-name table, which gives each tool's capability; its output directories; and its credential files, Claude Code's `.credentials.json` and Codex's `auth.json`. Their values are recorded per harness version and platform, and `harness_inputs` in [`recorded.rs`](../../crates/runner/src/harness/recorded.rs) fills them in from the attempt's directories and session; [Interception](#interception) passes them in. Credential files belong outside the worktree: one inside it would deny every search from the worktree root.

**Path uses.** `Policy::decide` judges a resolved path and stays pure; [Interception](#interception) resolves it. Paths are compared in their exact letter case, by whole segments. In order:

1. A harness credential file is denied for every use.
2. Outside the worktree, a path in a harness output directory is readable and never editable. Anything else there is denied, the main repository's git directory included.
3. In the worktree, the worktree's own rules win over an output directory that overlaps it. `edit` is denied in an output directory below the worktree root, and the steps below still apply to the other uses there. An output directory that is the worktree or contains it changes nothing for the worktree's paths.
4. `edit` on `.git` or `.git/**` is denied.
5. A path matched by a ceiling deny or a deny grant of the use's capability is denied.
6. Otherwise the use is allowed.

Path capabilities never ask.

**Search uses** (`Grep`, `Glob`).

- A `Glob` pattern, or a `Grep` `glob`, that may leave the search root is denied: one with a brace expansion that holds `..` or starts with `/` or `~`, such as `.{.,x}/*` or `{/etc/*,x}`. A pattern with a backslash is denied too, because it can hide a separator (`\/etc/*`) or a brace. A character class is allowed only when it is closed and holds nothing but ASCII letters, digits, `_` and `-`, as in `app/[id]/page.tsx`. A negated class and one with `--` in it are denied, because they can stand for a separator or a dot (`[!a]etc/*`, `[--9]etc/*`). An alternative that starts with `/` or `~` is denied wherever it is, so a few patterns that stay inside, such as `src/{a,/b}`, are denied as well.
- The search root is judged as a read path, and both the read denies and the search denies guard it.
- A search whose root is above a harness credential file is denied, for `Grep` and `Glob` alike.
- A search whose root is above the worktree is denied, also in an output directory that contains the worktree.
- Read denies do not filter search results.

**Shell uses**, in order:

1. A ceiling deny, a deny grant or a deny item rule denies the command; a raw deny matches by digest. Without `shell`, every command is denied with "no capability" first.
2. A raw allow item rule allows the command by digest, unless a deny item rule cannot be judged on the command as the plane received it; then the command is asked (see below).
3. An `Unclassified` command, and one received redacted, is asked.
4. An allow grant, or a prefix or exact allow item rule, allows the command.
5. Otherwise the command is asked, as a [permission request](#permission-requests).

**Commands received by the plane.** A [permission request](#permission-requests) says only whether some word of a simple command holds an unquoted glob character, so the plane marks every word of such a command, and no prefix or exact allow matches it. Denies can be missed in the same way, and no matcher judges a redacted command. `decide_shell` therefore has a precondition: the runner has already judged the command with `decide` against the same pinned policy, and asked. The runner meets it, because it sends no request for a denied command and judges the command again when the agent issues it again. Without it, a raw allow could allow a command that a deny of the policy names.

The precondition does not cover the item rules, because one may have been added since the attempt's assignment, and the runner has not judged the command against it. A raw allow therefore does not settle a command that a prefix or exact deny item rule may match: a redacted command when there is any such rule, and a command with marked words when such a rule matches it without the marks. `decide_shell` asks for the command instead. In `decide` the raw allow settles it, because the runner reads each word's own marks and has judged every deny.

**Traces.** A trace names what settled the call: a ceiling deny or a grant with its capability, matcher and source path; an item rule's effect and kind, without its matcher or digest; or the step that decided, such as "no capability". Only a ceiling deny and a grant have a source path. No trace holds the call's path, command, search glob or tool name.

| Decision | Where its trace goes |
| --- | --- |
| allow | nowhere |
| deny | to the harness as the hook's answer, and so to the agent |
| ask | to the plane in the permission request, and to the person who answers it; it holds only the reason for asking |

**Denies are not a security boundary.** A shell allow runs whatever the program executes, and read denies do not filter search results. On a file system that ignores letter case, a path deny does not stop the creation of a file that does not exist yet under another case: with an `edit` deny of `.claude/**` and no `.claude` directory, an edit of `.CLAUDE/settings.json` is allowed, and creates what the system then finds as `.claude`. A part that exists is judged in its stored case, so its deny holds. The boundary for credentials and the network is [#550](https://github.com/mintswarm/mintswarm/issues/550)'s.

## The pinned policy

**Status.** The policy build, its run at pin and in the gate, and the policy blob are built. The plane reads the blob. Its run in the settings check is planned ([#1862](https://github.com/mintswarm/mintswarm/issues/1862)), and so is the runner's reading of the blob ([#1870](https://github.com/mintswarm/mintswarm/issues/1870)).

Phase 9 of the loader keeps its checks on the definitions, `CapabilityBeyondCeiling` (`capability_beyond_ceiling`) and `BadCeiling` (`bad_ceiling`) among them ([The `check` tool](pipelines.md#the-check-tool)), and the compiled program stays definitions-only. At pin a malformed ceiling is refused earlier, by `load_project_config`, so `bad_ceiling` comes only from the `check` tool. The policy build, `domain::permissions::build_policy(capabilities, ceiling, grants)`, is not part of compilation. It runs at pin, in the gate when given `--settings`, and in the settings check (planned, [#1862](https://github.com/mintswarm/mintswarm/issues/1862)). The pin and the gate call it through `project_policy` in `crates/config`, which takes each agent's capabilities from the stage files with `stage_capabilities`, so they give an error the same weight. Its errors name the file and the agent:

| Error | When |
| --- | --- |
| `CapabilityBeyondCeiling` | a capability from any source, the interim stage files included, is outside `ceiling.capabilities` |
| `UnreadableRule` | a file under `permissions/` does not read as a rule, or its path is not `permissions/<agent>/<capability>/<name>.yaml` relative to the settings location |
| `UnknownAgent`, `UnknownCapability` | a grant names an agent or a capability that does not exist |
| `UndeclaredCapability` | a grant names a capability its agent does not declare |
| `BadMatcher` | a matcher does not parse |
| `MisnamedRule` | a file name does not match its matcher |
| `PathAllow` | an allow for a path capability |
| `DenyShadowed` | an allow is covered by a ceiling deny or a deny grant |
| `DenyOverlap` | an allow overlaps a deny without being covered by it, such as `git` against `git push` |
| `Redundant` | an allow covered by another allow, where only allows without another error count, or a deny covered by a ceiling deny |

**Tolerated grant errors** are:

- any allow error, an unreadable file whose `effect` reads `allow` included;
- `UnknownAgent` and `UnknownCapability`, whatever the file holds;
- a deny that is `UndeclaredCapability`, `MisnamedRule` or `Redundant`;
- an `UnreadableRule` for a file directly in `permissions/`, whatever it holds: a README, and also a rule whose effect is `deny`.

Not tolerated are `CapabilityBeyondCeiling`, a `BadMatcher` deny, an `UnreadableRule` of a known agent whose effect is `deny` or cannot be read, and any grant path outside `permissions/`, which only a caller's mistake produces: the caller strips the settings location's prefix from each path first.

**Severity.** C, D and P are the settings check's path classes ([The settings check](#the-settings-check)).

- **The gate** has no diff, so tolerated grant errors are warnings there. Every other error is an error.
- **The settings check** (planned) has the diff. Tolerated grant errors are errors on a PR that changes P, and warnings on a PR that changes only C or D. A merged C or D change that leaves them raises a [clean-up proposal](#clean-up-proposals).
- **At pin:** `CapabilityBeyondCeiling` fails the pin permanently, as `policy_invalid`. Like the other errors that fail the pin here, it is retried every five minutes rather than refused, so the item stays `queued` and pins itself once the source is fixed. Tolerated allows, and tolerated denies for unknown agents and capabilities, are dropped, each with a `grant_dropped` job-log event. So are unreadable allows and files directly in `permissions/`. `UndeclaredCapability`, `MisnamedRule` and `Redundant` denies are kept: a read deny guards search roots even when its agent declares only `search`. Of the grants, these fail the pin: a `BadMatcher` deny, an unreadable file of a known agent that may be a deny, and a grant path outside `permissions/`. A deny directly in `permissions/` does not, although it is lost: its path names no agent, so it is dropped and reported like any other file there. A merge that the settings check did not pass reaches the pin under these same rules.

**The policy blob.** `pin_item` loads the definitions and the ceiling through `load_project_config`, checks the stage files' places, compiles the definitions, then reads the permission tree at the settings commit and builds the policy. A stage file that does not parse fails it as `stage_invalid`, and an entry that is no plain file in a stage file's place or in the permission tree as `not_plain_file`. Nothing is stored until all of it passes. It stores the policy in `mintswarm.blobs` under its RFC 8785 sha256, recorded with the item's pins in `work_item_pins.policy_sha256`. A null there, on an item pinned before there was a policy, means that it has no policy, never that the policy is open. The `grant_dropped` events of the dropped grants are appended in the transaction that writes the pins, so they are neither lost nor repeated. The policy has a `version`, and holds per agent its capabilities; its denies and allows, each with its source path and blob, the ceiling's citing its `job_config` row; and the ceiling's network grant and credential targets. This blob is the only pinned form of the grants: they get no `job_config` row and no blob of their own. The plane reads the policy from it to answer [permission requests](#permission-requests), and serves it to the runner under the job's fence; the runner's reading is planned ([#1870](https://github.com/mintswarm/mintswarm/issues/1870)).

**The gate.** The `check` tool's command line is in [The `check` tool](pipelines.md#the-check-tool). For this project the `pipelines-check` gate passes `--settings .mintswarm`, so the policy build runs on the permission tree. The gate reads the disk and the pin a commit, so they differ in a few cases: only the gate sees a nested repository, an empty directory or a special file in the permission tree, and only the pin refuses a link inside the repository above a location's directory, a location's directory that is a submodule, or a file above GitHub's 1 MB inline limit. In none of them is a limit lost, since one of the two gives an error. The pin reads names in their exact letter case. Where a disk that ignores case finds a stage file, the `ceiling.yaml` or the permission tree only under another one, such as `pipelines/Agents/plan.md`, the gate gives a `wrong_case` error that names both spellings; on a disk that respects case the source is absent for the gate as it is for the pin.

## Interception

**Status** (planned, [#1870](https://github.com/mintswarm/mintswarm/issues/1870)).

**Invariant.** `Policy::decide` decides every tool call before it runs, except a command that Codex's recorded entry lists as known-safe ([Codex](#codex)).

**What `Policy::decide` is given.** Interception calls `harness_inputs` in [`recorded.rs`](../../crates/runner/src/harness/recorded.rs) for the tool-name table, the output directories and the credential files that the [harness experiments](#interception) recorded, and passes them in. A version or platform without an entry has no values. It also resolves each path before it asks: made absolute from the worktree root, lexically normalised, then realpath on its longest existing prefix with the rest appended, which gives existing parts the letter case stored on disk. The worktree, the output directories and the credential files are resolved in the same way. A path it cannot resolve is passed as an unreadable input, which is denied.

**The hook.** A `PreToolUse` hook for Claude Code, or the approval handler for Codex, runs `mintswarm-runner tool permission-hook --job <id> --step <step> --socket <runner dir>/run/tools.sock`. It calls the daemon method `DecidePermission`, and returns `allow`, `deny` with the trace, or `ask`. An unreachable socket means `deny`. The daemon methods and the suspension's wire messages are defined in [The runner protocol](runner-protocol.md#permission-requests). The hook and the methods' behaviour are planned ([#1870](https://github.com/mintswarm/mintswarm/issues/1870)); until then the methods answer `UNIMPLEMENTED` ([The job tools service](job-tools.md#the-methods)).

**The Claude Code launch.** The launch without the hook and the prompt tool is built in the Claude Code adapter ([Harness adapters](harness-adapters.md#the-claude-code-launch)).

- `--permission-mode default`;
- `--settings <attempt>/settings.json`, holding the hook and no `permissions.allow`, with setting sources limited to that file (planned, [#1870](https://github.com/mintswarm/mintswarm/issues/1870); until then `--setting-sources` is empty, so no settings load);
- no `--allowedTools` and no `--dangerously-skip-permissions`: the tools are offered with `--tools`; and `disableBypassPermissionsMode` in that settings file (planned, [#1870](https://github.com/mintswarm/mintswarm/issues/1870));
- `--mcp-config <attempt>/mcp.json --strict-mcp-config`, for the job MCP only (the job MCP entry planned, [#197](https://github.com/mintswarm/mintswarm/issues/197); until then `mcp.json` holds no server);
- `--permission-prompt-tool mcp__mintswarm-job__permission_prompt`, a tool left out of the agent's tool list (planned, [#1870](https://github.com/mintswarm/mintswarm/issues/1870));
- `--agents` with the agent inline and `--agent` naming it, and `--append-system-prompt` with the project instructions.

**Recorded behaviour**, Claude Code 2.1.348 on Linux arm64 ([`claude.toml`](../../crates/runner/src/harness/recorded/claude.toml), which has each check with its control). These settings do not do what the launch above needs, and [#1870](https://github.com/mintswarm/mintswarm/issues/1870) acts on them:

- A hook that crashes, times out or whose program is missing does not deny: a `Read` runs, and a `Write` goes to the prompt tool, as they do without a hook (`hook-failures`).
- `--agents` defines the inline agent and does not run the session as it; `--agent <name>` beside it does (`agents-flag`).
- `Grep` and `Glob` in the inline agent's tools are offered only when `--tools` names them too (`agent-tools`).
- Machine-wide managed settings, `/etc/claude-code/managed-settings.json`, load whatever the launch says (`managed-settings`).
- Whether a search glob can leave the root through braces, `~` or a backslash is not shown. None of those tried did. But a control found nothing either: `../*` for `Glob` (`brace-glob-glob`), and both `../*` and the absolute glob for `Grep` (`brace-glob-grep`). `Policy::decide` denies every such glob ([The effective policy](#the-effective-policy)).

**The shell's state.** Either harness's shell starts with default options, and with no alias or function that replaces a command name, as the lexer assumes ([Matchers](#matchers)).

Per-attempt launches come with [#1019](https://github.com/mintswarm/mintswarm/issues/1019). Until then, this project's per-job subagents run inside the maintainer's session, under its own settings.

**Asking and suspending.** `permission_prompt` is a job-MCP tool. It receives only asks, and calls the daemon method `RequestPermission`, which sends the [permission request](#permission-requests) and waits for the plane's acknowledgement.

- **An immediate answer** from an item rule is returned to the prompt tool, and the attempt goes on.
- **"Job opened"** makes the runner suspend, as for blocking questions ([#360](https://github.com/mintswarm/mintswarm/issues/360)): it answers the prompt tool with a suspend outcome that ends the turn, ends the session, and sends `AttemptSuspended` (`needs_input`) with its `Checkpoint`.
- The runner keeps the unredacted pending command in the Checkpoint's job-directory files. It never goes through the plane.

**Resuming.** On resume, on any runner, the resume input gives the agent the pending command from those files, and the answer: the allow, the reject with its message, or the allow similar with its rule. The agent re-issues the command if it still needs it, and the new item rule settles it at once. A kept worker (`suspended_kept`) may hold the prompt call open for up to 10 minutes after "job opened", then falls back to suspending. An allow returns without `updatedPermissions`, and a reject returns its message.

**Suggestions.** Only shell prefixes map: Claude Code's `Bash(<prefix>:*)` in `addRules`, and Codex's command-prefix amendments.

**The request.** The runner builds the permission request from the lexer's result (one simple command's argv, a compound command's simple commands and redirections, or an `Unclassified` command's raw text), the raw command's sha256, the mapped suggestion and the trace, with the attempt and the agent. A span-returning scrubber, `scrub_tokens`, shared with `crates/runner/src/memory/check.rs` and limited to its token rules (GitHub tokens, AWS keys and private keys), redacts what the plane receives: matches become `[redacted]`, and the environment is never sent. The runner computes digests and exact argvs from the unredacted command, and the plane stores and matches only those, never the redacted text.

**Harness experiments.** The example `harness-experiments` of `mintswarm-runner`, in [`crates/runner/tests/harness/experiments/`](../../crates/runner/tests/harness/experiments/), drives the real harnesses against a scripted model, in a container that has no network and nothing of the host in it, with no login. It is run by hand, never by a gate: `record` writes the entry of a harness version, and `check` compares one with a new run. The entries are for Linux on arm64. macOS has none, and nothing recorded is proven for it. Each entry records:

- the tool-name table;
- whether every call reaches the hook or an approval request, and which commands Codex runs without one;
- the suspend outcome and the resume input;
- whether `ask` reaches the prompt tool in headless mode, for the inline agent;
- whether an outside setting source or MCP server loads, and whether the agent and the instructions do;
- for Claude Code, which search globs leave the search root;
- the harness output directories and credential files;
- Codex's file-change asks, writable roots and `apply_patch` switch, under its default sandbox.

### Codex

**Status** (planned, [#1871](https://github.com/mintswarm/mintswarm/issues/1871)). The Codex adapter is [#197](https://github.com/mintswarm/mintswarm/issues/197).

**The Codex launch.**

- `approval_policy = "untrusted"` and `sandbox_mode = "workspace-write"`.
- Extra writable roots: the worktree's git admin and common directories, and the repository's `build/`. `CARGO_HOME` is per attempt.
- `item/commandExecution/requestApproval` goes through `DecidePermission`, and its asks through `RequestPermission`. An allow is answered `accept`, never a session-wide accept, and the command runs in the same sandbox.
- `item/fileChange/requestApproval` goes through `DecidePermission` only, answered `accept` or `decline`.
- `apply_patch` is disabled for agents without `edit`. If it cannot be disabled, Codex runs no such agent.
- Exec-policy amendments are suggestions only.

**Recorded behaviour**, Codex 0.172.0 on Linux arm64 with its default sandbox ([`codex.toml`](../../crates/runner/src/harness/recorded/codex.toml), which has each check with its control, and how each command was settled under each policy). These settings do not do what the launch above needs, and [#1871](https://github.com/mintswarm/mintswarm/issues/1871) acts on them:

- `approval_policy = "untrusted"` in `config.toml` stops the server from starting. `thread/start` takes it as `approvalPolicy`, and every command and file change tried then asks first (`approval-policy`).
- None of the 42 commands tried is known-safe: `ls`, `cat`, `rg`, `head` and `git status` ask as the others do (`known-safe`).
- A command answered `accept` runs outside the sandbox. Under `on-request`, a command that a trusted hook allows stays inside it (`accept-in-sandbox`).
- `write_stdin`, `view_image` and the goal and resource tools ask nothing, and `view_image` reads files outside the worktree. The job MCP's tools ask nothing when their server has `default_tools_approval_mode = "approve"`, as in the experiments; without it, a call asks as `mcpServer/elicitation/request`. `web_search` is offered unless `web_search = "disabled"`, and no call of it was tried (`other-tools-ask`).
- A `PreToolUse` hook saw each call tried before it ran, but for `write_stdin`; `web_search` was not tried (`hook`). It runs only once `hooks.state` holds its hash, and is ignored until then (`hook-trust`). One that crashes, times out or whose program is missing does not deny (`hook-failures`).
- The hook gets the job MCP's tools as `mcp__mintswarm_job__<tool>`, which `Policy::decide` takes for another server's (`job-tool-names`).
- `thread/start` with `workspace-write` marks the project as trusted, so its `.codex/` loads: an MCP server starts, and a rule lets commands run unasked. `trust_level = "untrusted"` for the project alone keeps both out (`outside-settings`).
- The working directory's `AGENTS.md` loads. Either `project_doc_max_bytes = 0` or `trust_level = "untrusted"` alone keeps it out (`outside-instructions`).

**Known exceptions**, accepted because denies are not a boundary:

- **Known-safe commands.** The exception covers only the commands that the version's recorded entry lists as known-safe, because Codex was seen to run them without asking; the entry of 0.172.0 lists none. A deny that matches one is reported at launch as unenforced for Codex, and with such a list every Codex agent has `read` and `search` in effect.
- **File changes.** If file changes do not ask under `workspace-write`, edit denies are reported as unenforced for Codex.
- **Anything else** that runs without asking means the Codex adapter gives no agent `shell` or `edit` until a Codex setting or an upstream change closes the gap.

## Permission requests

**Status.** The plane's side is built, in [`crates/core/src/permissions.rs`](../../crates/core/src/permissions.rs) and [`crates/core/src/runner_link/permission.rs`](../../crates/core/src/runner_link/permission.rs), over the domain's answer table, narrowing and raw-allow test. Interception, which sends the requests, is planned ([#1870](https://github.com/mintswarm/mintswarm/issues/1870)). The Control API's `AttentionService` answers them with `AnswerPermission`, through `PgItemRules` ([Writes](control-api.md#writes)); the web UI and console MCP surfaces that call it are planned ([#1877](https://github.com/mintswarm/mintswarm/issues/1877)).

**The interaction kind.** A permission request that the plane does not answer at once is an interaction job in the item's DAG, of the kind `INTERACTION_KIND_PERMISSION` on [#926](https://github.com/mintswarm/mintswarm/issues/926)'s interaction job. Its [record](job-queue.md#interaction-records) outlives the job and keeps the request, in its `serde_naming` JSON, and how it ended. Its subject holds the offers and the runner's trace. The kind and the exchange's messages are in [The runner protocol](runner-protocol.md#permission-requests). A person answers it in the UI or the console MCP. The request's contents and its redaction are in [Interception](#interception) (planned, [#1870](https://github.com/mintswarm/mintswarm/issues/1870)).

**The plane's answer.** `RunnerLink::permission_request` runs in one locked transaction. It locks the runner's row `FOR SHARE` after the queue's lock and before any read, as a take does, so a revoked runner fails with `RunnerLinkError::Revoked` and nothing is written.

- It reads the job the request's fence names, which must be leased by that runner. It refuses a request whose `job_id` is not that job's, or whose `agent` is not the job's stage.
- It runs `decide_shell` over the item's unrevoked rules of the agent, in the order they were made. When an item rule decides, the row that settled it is the first one equal to the traced rule. When that row was made after the attempt's lease was granted, the plane answers at once, with the rule's decision: allow similar for a prefix allow, allow for an exact or raw allow, and reject for a deny, carrying its message. A rule made before the grant came with the assignment, so it gets no answer at once.
- Otherwise it gives the interaction already open for the job and the request id, if there is one, and else opens a new one, which blocks the asking job, and acknowledges "job opened" with its `interaction_id`.
- An item with no pinned policy gets no answer and no interaction.

An answer is `{decision: allow | reject | allow_similar, message?, rule?}`. Each answer becomes an item rule for the work item and the asking agent, by `answer_rule`:

| Answer | One simple command, no redirections, no unquoted glob word, nothing redacted | Any other command |
| --- | --- | --- |
| allow | exact allow of the argv | raw allow of the sha256 |
| reject | exact deny of the argv, with the person's message | raw deny of the sha256, with the person's message |
| allow similar | allow with the narrowed prefix | not offered |

**The deny message.** A reject's message, when the person gives one, is kept on the deny rule (`ItemRule.message`, set only on a deny), and every later answer that rule settles carries it.

**Answering.** `PgItemRules::answer(interaction, answer, answerer, source_url)` runs in one locked transaction. The surface checks the person's write access first. It refuses an interaction that is not a permission request or does not take an answer, reads the ask and the item's pinned policy, makes the rule by `answer_rule` and stores it at the locked clock, and ends the interaction through the queue's `answer_in`, with the outcome `allow`, `reject` or `allow_similar`. In the same transaction it ends every other open permission request of the same item and agent that the new rule settles, the new rule's row being the settling one, with the same decision and message. A refusal writes nothing. A surface may also pass the interaction's project and the subject digest it served: an interaction of another project is refused as not found, whatever its state, and a digest other than `served_sha256` of the record's subject is refused as a stale subject, both before anything is written. `AnswerPermission` passes both, and wraps the answer in the Control API's replay and action record in the same transaction. A surface ends a permission interaction only through `PgItemRules`: the generic answer of the queue makes no rule.

**The raw-allow test.** `raw_allow_refusal` applies only under a ceiling shell deny. Without one there is no ceiling deny a raw allow could get past. Under one, a raw allow is refused, and only reject is offered, when any of the following holds; the refusal names the ceiling rule.

- **Redacted.** Every redacted request is refused: a private-key span can hide any words, and the plane cannot read the hidden text.
- **The received forms.**
  - An unclassified command's text is parsed by `parse` as bash and zsh both read it. The parser refuses what the two shells read differently, what can run code its tree cannot show, and what does not parse: unfinished quotes or substitutions, control characters, a `$'…'` decoding to a control character, redirections with no command word, reserved words and compound commands, `!`, `[[`, `((` and `coproc`, arithmetic beyond digits and operators, an unquoted parenthesis in a word, a bracket in command position, a comment, `$"…"`, odd `$` forms and zsh subscripts, a `${…}` body other than a name, digits or a special parameter, the lexer's descriptor and split-operator cases, zsh's numeric glob, and more than 8 levels of nesting. A refusal refuses the raw allow.
  - A classified command's received `ShellCommands` are walked as they stand: the lexer has refused assignments, substitutions and here-documents already. Its `unquoted_glob` flag makes every word after the name a run-time word.
- **The commands reached.** In a parse, every simple command of every list, pipeline, subshell and group, and of every inner script: in a word, an assignment, a redirection target, a here-string, or an unquoted here-document's body.
- **Assignments.** A simple command with any assignment is refused.
- **`RAW_ALLOW_COMMANDS`.** A command whose name is not on the list is refused. The list is `basename`, `cat`, `cmp`, `comm`, `cut`, `date`, `dirname`, `echo`, `false`, `grep`, `head`, `ls`, `nl`, `od`, `pwd`, `realpath`, `rev`, `stat`, `tac`, `tail`, `tr`, `uniq` and `wc`. A command is listed only when, whatever its arguments, environment and configuration files, it starts no other process, evaluates no text as code or as an expression with side effects, and reads no file that names a program to run, in its GNU, BSD and macOS forms and in a default bash's or zsh's builtin. So run-time words are harmless to a listed command. The list does not judge writes: every listed command can write a file through a redirection, and `date` can set the clock; the person sees those in the raw command. Left off on purpose, each because some argument or configuration runs or evaluates something: `sort` (`--compress-program`), `diff` (`-l`) and `file` (libmagic's decompressors); `sed` (`e`), `awk` (`system()`) and `find` (`-exec`); `xargs`, `env`, `nice`, `nohup`, `timeout`, `time`, `sudo` and every other wrapper; `printf`, `test` and `[` (`-v` evaluates a subscript); `less`, `more` and `rg` (`--pre`); `git`, `cargo`, `npm`, `pnpm`, `node` and `make`; every shell, `eval`, `trap`, `source`, `jobs`, `compgen`, `mapfile`, `readarray`, `let` and every reserved word. `tee`, `cp`, `mv` and `rm` would meet the rule, and are left off only to keep the list short.
- **Names** are compared exactly, in lowercase and with no `/`, so `/usr/bin/ls`, `./ls` and `LS` are not on the list.
- **The match.** Every command reached is matched against the ceiling shell denies: a deny's words refuse when they can be the command's first words, a literal word equal to the deny's and a run-time word standing for any number of words, none included.

Among the forms this refuses under a ceiling deny of `git push`: `bash -c "git push"` and `bash -c "g'it' push"`, `echo "git push" | bash`, `echo push | xargs git`, `env -- git push`, `jobs -x git push; ls`, `$'git\0x' push`, `PS4='$(git push)' nohup bash -xc true`, `git pus[h]`, `{git,push}`, `` echo `git push` ``, `(ls) > $(git push)`, `cat <<<$(git push)`, `cat < <(git push)`, and `cat <<EOF` with a `$(git push)` body. It accepts `ls; echo push`, `ls *.rs`, `cat x | wc -l` and `ls $(pwd) > out`.

**What the test does not see.** The person sees the raw command before allowing it, and reject is always offered.

- **A simple command offered an exact allow**, which the lexer reads and this test never sees: a builtin that runs or evaluates its operand, such as `trap 'git push' EXIT`, `jobs -x git push` and the quoted subscript in `printf -v 'a[$(git push)]' x`; and a name in another letter case that a case-insensitive file system runs as a denied command, such as `GIT push`.
- **A listed name pointed elsewhere** by something set outside the command: `PATH`, an alias, a function, or a builtin loaded outside it (zsh's `zmodload`, bash's `enable -f`).
- **More than one request.** A listed command's redirection can write a script, hook or startup file, such as `echo 'git push' >> ~/.zshenv`, which a later command, allowed separately, runs.

**The over-refusal it accepts.** Under a ceiling shell deny, a raw allow is refused for every command off the list, shells, wrappers, `git`, `make`, `sort`, `sed`, `find` and `xargs` among them, and for every assignment. Reject stays offered, and a simple command still gets an exact allow.

**Narrowing.** A narrowed prefix must be covered by the suggestion, cover the request, and pass `DenyShadowed` and `DenyOverlap` against the item's policy and its item rules; `narrow` refuses an exact matcher too.

**Storage.** Item rules live in `item_permission_rules`: the work item and the agent; the capability, always `shell`; the kind, `prefix`, `exact` or `raw`; the matcher or digest, the effect, and a deny's message; and the interaction, by the id of its record, the person and the time. The plane stores and matches them only by digest and argv, never by a request's redacted text.

**Lifecycle.** Every `StageJob` carries the item's pinned policy sha256 and the stage agent's unrevoked item rules; a stage job whose item has no pinned policy fails its attempt at the take. A rule references its item's pins row, so clearing the pins or deleting the item ends it, and an item pinned again after a clear starts with none; `PgItemRules::end_item` ends them when the item closes. A repin (`PgPins::repin`) updates the pins row in place and keeps the item's rules: only clearing the pins, deleting the item or `end_item` ends them. A rule made under the old pins then goes on answering under the new policy, even one the new ceiling would refuse, such as a raw allow of `bash -c "git push"` made when no ceiling shell deny applied. So the planned caller of `repin`, the stale-plan check, must end or re-judge the item's rules when the ceiling changes. `PgItemRules::revoke` stops a rule's answers at once, and the next assignment leaves it out. A wider scope than the work item goes through a [promotion](#promotion-of-item-rules); the harness never persists a rule itself.

## Change authorisations

**Status** (planned, [#1872](https://github.com/mintswarm/mintswarm/issues/1872)).

A change authorisation is a plane row. It holds:

- its id, a UUIDv7;
- the project, the location and the kind: `permission`, `settings` or `onboarding`;
- the change, as a list of (path, base blob or none, new content sha256 or delete);
- the person's GitHub login and mintswarm identity;
- the time and the source;
- the state: open, merged, withdrawn or superseded.

Any person with write access to the location's repository may authorise a `permission` or a `settings` change; the keeper's merge still needs cover ([The settings check](#the-settings-check)). An `onboarding` authorisation names the initial commit's tree of a new location branch, and is accepted only from a repository admin ([Protection](#protection)) (planned, [#1876](https://github.com/mintswarm/mintswarm/issues/1876)).

### The permission-change flow

**Status** (planned, [#1872](https://github.com/mintswarm/mintswarm/issues/1872)).

1. The plane records the change authorisation and orders a runner.
2. The runner, as the bee, renders the files from the record onto the branch's head as `mintswarm-permission-change/<id>`, and opens the permission-change PR, titled `(permissions change) authorised by @user`. Runners never hold a user token.
3. The person approves, in the plane, which submits their review with their own token only when they ask ([#634](https://github.com/mintswarm/mintswarm/issues/634)), or on GitHub.
4. The keeper merges once the settings check passes on the current base ([The keeper's merge rule](#the-keepers-merge-rule)).

**Rules for both flows:**

- **Revocation** of a permission grant is a permission-change PR that deletes its file.
- **Compare-and-swap:** an edit whose path's blob has moved is refused.
- **Re-render:** a stale PR is rendered again from its record on the current head, in place. If a re-render finds a recorded blob has moved, the change authorisation is superseded, the PR is closed, and the person gets an attention item to edit again. A person is asked again only when what they approved has changed.
- **One open PR per path**, counting change PRs only. When a job PR and a change PR touch one path, the second to merge is handled as usual: re-render and compare-and-swap for the change PR, a landing conflict for the job PR.

### The settings-change flow

**Status** (planned, [#1873](https://github.com/mintswarm/mintswarm/issues/1873)).

A factory settings edit made in the UI or the console follows the permission-change flow with the keeper as author: the keeper opens the settings-change PR on `mintswarm-settings-change/<id>`, titled `(settings change) authorised by @user`, under the same rules.

### Promotion of item rules

**Status** (planned, [#1873](https://github.com/mintswarm/mintswarm/issues/1873)).

A `prefix` or `exact` item rule has a permission grant's form. Promoting it creates a change authorisation and a permission-change PR, which adds the grant and deletes the allow grants of the same agent and capability that the new grant covers. Raw rules cannot be promoted.

### Clean-up proposals

**Status** (planned, [#1874](https://github.com/mintswarm/mintswarm/issues/1874)).

When a merged change to the ceiling or the definitions leaves tolerated grant errors ([The pinned policy](#the-pinned-policy)), the plane raises a proposal: an attention item to the owners of those grants' paths, carrying the computed change that deletes them. The first owner who accepts it creates the `permission` change authorisation as its person, and the permission-change flow follows.

## The settings check

**Status** (planned, [#1863](https://github.com/mintswarm/mintswarm/issues/1863)).

The settings check, `mintswarm/settings-check`, is advisory. The keeper App reports it from the control plane on every PR into a branch that holds a project location.

- No ruleset requires `mintswarm/settings-check` on any branch, this repository's `master` included.
- The keeper never merges its own PRs while the check fails. That is how mintswarm stays unable to change the ceiling.
- People's own merges are not blocked by the check. A merge into a location branch that the check did not pass raises an attention item ([The post-merge check](#the-post-merge-check)).

**Path classes.** Paths are classified under the location path L:

| Class | Paths | Mintswarm-authored PR | Person's PR |
| --- | --- | --- | --- |
| C, ceiling | `L/ceiling.yaml` (definitions) | refused | cover; phase 9 and the policy build against the settings head |
| D, definitions | `L/pipelines/**`, pack imports, and until [#1415](https://github.com/mintswarm/mintswarm/issues/1415) `L/stages.md` | phase 9 and the policy build against the settings head; out of tree, also a covering person's approval | the same; out of tree, also cover |
| P, permissions | `L/permissions/**` (settings) | only as a permission-change PR: an open change authorisation approved by its person, a diff equal to the record, and cover; then the policy build against the definitions head | cover; the policy build |
| S, settings | the other settings documents, and for this project `L/config.yaml` as a whole until [#917](https://github.com/mintswarm/mintswarm/issues/917) | a settings-change PR held to its change authorisation, as for P; in tree, also a `mintswarm/*` job PR whose head a person owning the paths approved, never counting the keeper; then the home check and schemas | cover; the home check and schemas |
| O, ownership | `.github/CODEOWNERS`, `CODEOWNERS`, `docs/CODEOWNERS` at the location repository's root | only with an approving review from a repository admin | the same; self-cover only for an admin author |

**Out of tree, every path is guarded.** Cover applies to every changed path. Mintswarm-authored PRs are judged by path class, not by location, also when both locations are one branch: P and S paths pass only as change PRs held to their change authorisation; C is refused; O needs an approving review from a repository admin; and every other definitions path (the glossary, tenets and D) passes once a person who covers the changed paths has approved the head, never counting the keeper. Glossary PRs follow this rule.

**In tree,** paths outside these classes are code, and the check passes them.

**Mintswarm-authored** means any of:

- the PR was opened by the bee, the keeper or the envoy;
- its `performed_via_github_app` names one of them;
- any of its commits has as author or committer an App's bot identity (`<slug>[bot]`, `<id>+<slug>[bot]@users.noreply.github.com`) or the runner's `mintswarm-runner <mintswarm-runner@noreply.invalid>`.

The envoy only submits a person's review.

**Cover.** Approvals must cover, per approval group, the CODEOWNERS owners of every guarded changed path at the base, using the approval groups of `crates/core/src/keeper/checks.rs`.

- **Self-cover:** on a person's own PR, the author covers each group they belong to, directly or through a team, except on class O.
- **Carried approvals** (planned, [#1875](https://github.com/mintswarm/mintswarm/issues/1875)): on a change PR, every approval of an earlier head counts while the diff still equals the record.

The comparison of a change PR with its change authorisation, the open authorisation approved by its person and the diff equal to the record, is planned with [#1875](https://github.com/mintswarm/mintswarm/issues/1875).

**Re-checks.** When a location branch's head moves, the keeper re-runs the check on the open PRs that touch C, D or P in either location.

## The keeper's merge rule

**Status** (planned, [#1864](https://github.com/mintswarm/mintswarm/issues/1864)).

mintswarm merges only through the keeper; the plane never uses the bee or the envoy to merge. The keeper merges a PR into a location branch only when it has re-run the settings check on that PR's head against the branch's current head, and that run passed.

- The merge call passes the expected head sha, so a head that moved in between fails the merge.
- The rule applies to every PR the keeper merges: change PRs, job PRs and glossary PRs.
- The keeper merges one PR at a time.
- In tree, the keeper withholds its own approval on `master`, or dismisses it, while the check fails, so `master`'s review requirement still holds as a GitHub-side layer.

## The post-merge check

**Status** (planned, [#1865](https://github.com/mintswarm/mintswarm/issues/1865)).

When a location branch's head moves by a merge with no passing run of the settings check on that exact head and base, the keeper evaluates the merged change. This applies whoever merged: a person, an App, or a merge during a plane outage or a race. If the change fails, the keeper raises an attention item to the owners of the failing paths, naming the PR, its author class, its merger and the failed rules. A merge by an App, the keeper's included, is marked as an incident.

A person may merge any PR; the check never blocks them. What merged reaches pins under [The pinned policy](#the-pinned-policy)'s rules: grants are dropped or kept, and a `CapabilityBeyondCeiling` or a `BadMatcher` deny fails the pin.

**Guarantees for mintswarm-authored changes:**

- **No direct writes.** No App writes a location branch except by a merged PR. Location branches require a PR, with no bypass for the Apps ([Protection](#protection)), and this project's `master` requires one.
- **Merge discipline.** mintswarm merges only through the keeper, and only after a passing run on the exact head and base. So mintswarm never merges a change to C, merges a change to P or S only with its change authorisation and cover, and merges a change to O only with an admin's approval.
- **No GitHub-side block against an App.** Nothing on GitHub blocks an App's merge, because runners hold the bee's token. Until [#550](https://github.com/mintswarm/mintswarm/issues/550), the ceiling guarantee rests on the keeper's merge rule plus detection: the post-merge check raises any App merge that the check did not pass as an incident.
- **People decide their own merges.** A merge past a failing check is theirs, and the post-merge check reports it.

## Protection

**Status** (planned, [#1876](https://github.com/mintswarm/mintswarm/issues/1876)).

**Out of tree.** The rulesets are created as the envoy's signed-in user, and none of them requires `mintswarm/settings-check`:

- **The location ruleset** requires a PR, with `deletion` and `non_fast_forward` rules and no bypass. Stale-approval dismissal is off. GitHub's code-owner rule is offered only when every guarded path has two or more owners.
- **`mintswarm-permission-change-branches`** restricts creating `mintswarm-permission-change/*`. Only the bee bypasses it.
- **`mintswarm-settings-change-branches`** does the same for `mintswarm-settings-change/*`. Only the keeper bypasses it.

**In tree.** The work branch's protection is left as it is, and only the change-branch rulesets are added. This project's `master` requires an approving review and dismisses stale ones on push. After a re-render, the keeper re-approves the new head once the carried cover holds and the check passes (planned, [#1875](https://github.com/mintswarm/mintswarm/issues/1875)). The keeper's approval never counts towards cover.

**CODEOWNERS** gives `L/ceiling.yaml` and `L/permissions/` to the maintainers, which feeds the settings check's cover. A CODEOWNERS change needs an admin's approval for mintswarm's merges, and branch protection needs an admin, by GitHub's design.

**Onboarding** ([#62](https://github.com/mintswarm/mintswarm/issues/62), [#1184](https://github.com/mintswarm/mintswarm/issues/1184)) offers the separate settings location. If a repository admin accepts, onboarding records an `onboarding` change authorisation naming the initial commit's tree, which holds the proposed CODEOWNERS and the first ceiling; creates the orphan branch with that commit, as the bee; and adds the rulesets above. The onboarding report shows the change authorisation and the admin check, and a non-admin cannot accept. In tree, onboarding proposes the ceiling and the CODEOWNERS lines for a maintainer's own PR. It never adds the settings check to any ruleset. It detects rulesets that would block it, and reports the free-plan gap.

**Known gaps.** Private repositories on GitHub's free plan have no rulesets, and admins can bypass every ruleset.

**This project.**

- `.github/CODEOWNERS` gives `/.mintswarm/ceiling.yaml` and `/.mintswarm/permissions/` to the maintainers, and the `agents` component's paths include `.mintswarm/ceiling.yaml` and `.mintswarm/permissions/**` (planned, [#1863](https://github.com/mintswarm/mintswarm/issues/1863)).
- The first ceiling and the per-agent permission grants come from the maintainer's own PR, and this repository's two change-branch rulesets from the maintainer's own steps: one lets only the bee create `mintswarm-permission-change/*`, and one lets only the keeper create `mintswarm-settings-change/*`, while `master`'s protection is left as it is (planned, [#1868](https://github.com/mintswarm/mintswarm/issues/1868)).

## Surfaces

The web and console MCP views of permission requests, permission grants, effective policies, item rules and change authorisations are planned with [#1877](https://github.com/mintswarm/mintswarm/issues/1877).
