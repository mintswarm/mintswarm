# Dogfooding tools

The scripts here run mintswarm's pipeline by hand while the Rust runner is being built. Most are transient stand-ins for a `mintswarm-runner tool <name>` command or a `mintswarm-server` subcommand, some retire without a port, and a few are not stand-ins at all: "Ported tools" lists the runner tools, and "Plane-side scripts" maps every entry under `github/`.

## Project setup

`project-setup.yaml` stands in for the project record the plane will store (design #892 §4, §5.7): the project's repositories, trackers, factory definitions and settings locations, memory store and decision tracker. Each repository's `work_branch` is the branch the factory integrates into (`master` here). The session scripts read the file from the checkout. The runner tools never read the checkout's copy, so a job's own changes to it never decide how a tool reads the job: they read it from git, at the commit they read the config at, or from a file they are given. Ship's and address's `base-config` and `commit` steps, the `msw-commit` skill's `tool commit` and the pre-commit hook's `tool commit` read it at `origin/<work branch>`, `tool gate-select` and `tool gate-launch` at the change's merge base, `tool field` at `--base` and `tool pr` at `--config-commit`, the commit each reads the config at, which ship's `pr` and `state` steps and address's `state` step give as the work branch's head, `tool related write` at `--config-commit` for its fact items' config, while it still reads its source trackers from the `--project-setup FILE` it is given, the floors (`tool plan-floor`, `tool plan-decision`, `tool decomposition-floor`, `tool landing-floor` and `tool landing-decision`), `tool pr-labels`, `tool cla check`, `tool ancestor-decisions`, `tool new-packages`, `tool landing-facts`, `tool issue file` and `tool decision` at `--base`, and `tool readiness` at `--ref`. `tool gate-paths`, `tool check config` and `tool corpus sync` read the setup file they are given. It is not part of `.mintswarm/config.yaml`, which itself lives on the work branch.

- `project-setup.py` is its one reader outside Rust. Its `work-branch` prints the work branch and its `repository` the repository as `owner/name`, both of the checkout's entry under `repositories`; `github/common.sh` acts on that repository unless `MSW_REPO` is set. The `whitespace` and `packs-check` gates run its `diff-check` and `packs-check` subcommands, which check against `origin/<work branch>`, `github/common.sh` wraps it as `msw_work_branch` for `push.sh`, and the Python tools in `github/` load it by path for their `--base` defaults. `load_setup()` returns the checked document.
- `load_project_setup` in `crates/config` is its schema and returns a `ProjectDraft`, every part of the record checked; `ProjectDraft::into_record` makes the `ProjectRecord` once the file names a settings location, and refuses with `SettingsLocationMissing` otherwise. The root is a mapping with six keys, each required and checked in this order, and any other key is refused as `unknown key` at its path:
  - `project`: a non-empty string, the project's id and name.
  - `repositories`: a non-empty list of `{repo_key, repo, work_branch, required_ci}`, of which `required_ci` is optional: the check names github-actions posts on every pull request into the work branch, `[gates]` when absent and `[]` when no particular CI check is required. After `work_branch` it is refused when it is not a list, then item by item at `required_ci[i]` when the item is not a string or is empty.
  - `trackers`: a non-empty list of `{tracker_key, repo, role, mapping, target}`, of which `role` (`tracking` or `source`, `tracking` when absent), `mapping` (a mapping name, `default` when absent) and `target` (a tracker key) are optional and checked in that order after `repo`.
  - `locations`: `definitions`, required, and `settings`, optional until setup proposes it, each `{repo, ref, path}`. The Python reader resolves no settings document.
  - `memories`: `{backend: github-branch, repo, branch}`.
  - `decision_tracker`: the `tracker_key` of one of the trackers.
- A repo key, tracker key or mapping name is one path component: not empty, not starting with `.`, with no `/` or NUL. A `repo` is `owner/name`. A location `path` is empty or `/`-separated segments none of which is empty, `.` or `..`. A branch name (`work_branch`, `ref`, `branch`) must be valid: `git check-ref-format refs/heads/<name>` accepts it, it does not start with `-` and it is not `HEAD`. A repo key, tracker key or `repo` already given in its list, the `repo` compared in ASCII lower case, is refused at the later entry. After `decision_tracker`'s key, `trackers` is refused when none has the tracking role, `decision_tracker` when it is not one of the trackers and then when it is a source tracker, and then, tracker by tracker, `trackers[i].target` when it is missing on a source tracker, given on a tracking tracker, not one of the trackers, or a source tracker. Every refusal names the key path it is at, such as `repositories[1].repo_key` or `decision_tracker`.
- The file names none of the record's other fields, and the Rust reader fills them in as dogfood stand-ins, not settings: no owner, mode `owned`, weight 1, every host `github`, no field account on any tracker, and no installations.
- The work branch and repository `project-setup.py` reports are those of the repository whose remote is the checkout's. With one repository it is that one, without asking git. With several, it is the one whose `repo` matches the `owner/name` of `origin` in the setup file's directory, ignoring ASCII case; no origin or no match is refused at `repositories`.
- Both readers run the case table `crates/config/tests/conformance/project-setup.json`: the Rust one in `crates/config/tests/setup.rs`, the Python one in `github/selftest.sh`.

## Lockstep with Rust

Every ported tool is switched: the session and the skills call its Rust command, never its Python script, and no tool is switched back. The Switched column of the table below records it, one row per tool.

- A tool is switched once its gate passes: its self-test's `-rust` gate, or `rust-test` for a tool that has none. The skills switch in the same PR that adds the tests of the Rust commands they call, so no skill calls a command whose gate has not passed.
- The Python scripts of switched tools are uncalled and no longer change with Rust: Rust's behaviour and wording are the reference. They stay only until #1150 deletes them, with the Python-only self-tests that still test them.
- The self-test switch and the `-rust` gates stay as tests of the Rust commands.
- A tool's self-test runs against either implementation. Unset, it runs the Python script; with `MSW_IMPL=rust` and `MSW_RUST_BIN=<path of mintswarm-runner>`, it runs `<path> tool <name>`. Any other `MSW_IMPL`, or a `MSW_RUST_BIN` that is not an executable file, exits 2.
- The gate is the self-test's gate name followed by `-rust` in `pipeline.gates.run`, so one gate can serve two tools. It builds `mintswarm-runner` into `build/target` and runs the self-test with the switch on. Only tools whose gate is named in the table below have one.
- Under the switch, a case or wording that only the Python has is skipped, and the self-test prints the Rust test that mirrors it: `skip <check>: under Rust, <test> in <path> covers it`, or `skip <check>: under Rust, <test> and <test> in <path> cover it` when two tests in one file mirror it. The self-test fails unless each named `#[test]` fn exists in that file.
- A tool whose gate is `rust-test` is tested by its own Rust tests alone.

Ported tools:

| Tool | Python | Rust | Gate | Switched |
| --- | --- | --- | --- | --- |
| `save-output` | `save-output.py` | `mintswarm-runner tool save-output` | `save-output-selftest-rust` | yes |
| `msw-vcs` | `msw-vcs` | `mintswarm-runner tool msw-vcs` | `msw-vcs-selftest-rust` | yes |
| `plan-floor` | `plan-approval/floor.py` | `mintswarm-runner tool plan-floor` | `plan-approval-selftest-rust` | yes |
| `plan-decision` | `plan-approval/decision.py` | `mintswarm-runner tool plan-decision` | `plan-approval-selftest-rust` | yes |
| `decomposition-floor` | `decomposition-approval/floor.py` | `mintswarm-runner tool decomposition-floor` | `rust-test` | yes |
| `run-gates` | `run-gates.py` | `mintswarm-runner tool run-gates` | `rust-test` | yes |
| `commit` | `commit.py` | `mintswarm-runner tool commit` | `rust-test` | yes |
| `report-gates` | `report-gates.py` | `mintswarm-runner tool report-gates` | `rust-test` | yes |
| `ctrf-to-junit` | `reporters/ctrf-to-junit.py` | `mintswarm-runner tool report-gates` (the built-in `junit`) | `rust-test` | yes |
| `keep-round` | `landing/keep-round.py` | `mintswarm-runner tool keep-round` | `rust-test` | yes |
| `landing-facts` | `landing/collect-facts.py fetch`, `assemble` | `mintswarm-runner tool landing-facts fetch`, `mintswarm-runner tool landing-facts assemble` | `rust-test` | yes |
| `landing-floor` | `landing/floor.py` | `mintswarm-runner tool landing-floor` | `rust-test` | yes |
| `landing-decision` | `landing/decision.py` | `mintswarm-runner tool landing-decision` | `rust-test` | yes |
| `landing-judgement` | `landing/judgement.py` | the judgement layer of `mintswarm-runner tool landing-decision` | `rust-test` | yes |
| `artefact`, `pr` | `bot-gh.sh api` (artefacts and PRs) | `mintswarm-runner tool artefact publish` and `state`, `mintswarm-runner tool artefact-name`, `mintswarm-runner tool pr open` | `rust-test` | yes |
| `approval-record` | the approval record's hand-written layout, now the plane's record (`docs/architecture/approvals.md`) | `mintswarm-runner tool approval-record` | `rust-test` | yes |
| `push` | `github/push.sh` | `mintswarm-runner tool push` | `rust-test` | yes |
| `field` | `github/msw-state.py set`, `github/msw-state.py short-title set` | `mintswarm-runner tool field` | `rust-test` | yes |
| `issue file` | `bot-gh.sh api` (issue filing) | `mintswarm-runner tool issue file` | `rust-test` | yes |
| `decision` | none (no script) | `mintswarm-runner tool decision` | `rust-test` | yes |
| `ship` | the session's ship wrapper | `mintswarm-runner tool ship` | `rust-test` | yes |
| `ancestor-decisions` | `github/ancestor-decisions.py fetch`, `github/ancestor-decisions.py assemble` | `mintswarm-runner tool ancestor-decisions fetch`, `mintswarm-runner tool ancestor-decisions assemble` | `rust-test` | yes |
| `render-agents` | `render-agents.py` | `mintswarm-runner tool render-agents` | `rust-test` | yes |
| `size` | `plan-approval/size.py` | `mintswarm-runner tool size` | `rust-test` | yes |
| `new-packages` | `dependencies/new-packages.py` | `mintswarm-runner tool new-packages` | `dependencies-selftest-rust` | yes |
| `prefetch` | `dependencies/prefetch.py` | `mintswarm-runner tool prefetch` | `rust-test` | yes |
| `screen` | `dependencies/screen.py plan`, `dependencies/screen.py review` | `mintswarm-runner tool screen plan`, `mintswarm-runner tool screen review` | `rust-test` | yes |
| `advisories` | `dependencies/advisories.py` | `mintswarm-runner tool screen` (the built-in OSV source) | `rust-test` | yes |
| `address` | the session's address wrapper | `mintswarm-runner tool address` | `rust-test` | yes |
| `readiness` | `readiness/check.py` | `mintswarm-runner tool readiness` | `rust-test` | yes |
| `guideline-pack` | `packs/pack.py check`, `packs/pack.py render` | `mintswarm-runner tool guideline-pack check`, `mintswarm-runner tool guideline-pack render` | `rust-test` | yes |
| `fact` | none | `mintswarm-runner tool fact append`, `mintswarm-runner tool fact end`, `mintswarm-runner tool fact sweep`, `mintswarm-runner tool fact backfill`, `mintswarm-runner tool fact request`, `mintswarm-runner tool fact decision`, `mintswarm-runner tool fact root` | `rust-test` | yes |
| `metrics` | none | `mintswarm-runner tool metrics report` | `rust-test` | yes |
| `job-inputs` | none | `mintswarm-runner tool job-inputs` | `rust-test` | yes |
| `identities` | `preconditions.py identities`, loading `bee_login` of `github/assign-approvers.py` and `keeper_login` and `BEE_CUTOVER` of `github/ancestor-decisions.py` | `mintswarm-runner tool identities` | `rust-test` | yes |
| `verdict-subjects` | `preconditions.py`, loading `matching` and `gate_words` of `plan-approval/floor.py` | `mintswarm-runner tool verdict-subjects protected`, `mintswarm-runner tool verdict-subjects gate-words` | `rust-test` | yes |
| `glossary changes` | `package.py`, loading the glossary readers of `plan-approval/decision.py` (`glossary_data`) | `mintswarm-runner tool glossary changes` | `rust-test` | yes |
| `screen packages` | `package.py`, loading `parse_screen` of `plan-approval/floor.py` (`screen_data`) | `mintswarm-runner tool screen packages` | `rust-test` | yes |

`tool metrics report` reads only the journal. The session's metrics reports go through `mintswarm-server facts import` and then `mintswarm facts report`, the plane's report over the facts table (`github/README.md`, "Session procedure", step 19).

`save-output.py` keeps its operands but holds no rules of its own: it runs `$MSW_RUST_BIN tool save-output`, or `runner-at-base.sh save-output` beside it when `MSW_RUST_BIN` is unset, and passes stdout, stderr and the exit code through. Its self-test therefore needs `MSW_RUST_BIN` under both settings of `MSW_IMPL`.

## Plane-side scripts

The table maps every entry under `github/` to the subcommand that replaces it, with the issue that brings it, or to the issue or condition that retires it, or says why it is not a stand-in for the plane. Switched is `yes` when the session procedures (`github/README.md`, `landing/README.md`, `plan-approval/README.md`) call the replacement for every use, `no` otherwise, and `—` for an entry that is not a stand-in. Whichever change ports, switches or retires an entry under `github/` updates its row in the same PR, and a change that adds or ports a runner tool updates both this table and "Ported tools".

| Script | Replacement | Switched |
| --- | --- | --- |
| `ancestor-decisions.py assemble` | `mintswarm-runner tool ancestor-decisions assemble` (#948, landed in #1082) | yes |
| `ancestor-decisions.py fetch` | `mintswarm-runner tool ancestor-decisions fetch` (#949) | yes |
| `ancestor-decisions-selftest.py` | retires with `ancestor-decisions.py` under #1150 | no |
| `artefact-lookups.py` | not a plane stand-in: a repository check that artefacts are located by number, run by `selftest.sh` (github-selftest) | — |
| `assign-approvers.py assign … pr`, `owners` | #358, which also routes `mintswarm-server assign pr\|merge` through its choice; the review request's choice is `mintswarm-server request-review` (#1095) | no |
| `assign-approvers.py release … pr` | `mintswarm-server release` (#1094) | yes |
| `assign-approvers.py assign … plan`, `release … plan` (plan, design and decomposition waits) | `mintswarm-server assign\|release` (#1094) | yes |
| `assign-approvers.py assign … needs_input`, `assign … external_steps`, `release … needs_input`, `release … external_steps` | `mintswarm-server assign\|release` (#1094) | yes |
| `bot-gh.sh` | retired with no port, once its last caller is Rust (#839 and #840) | no |
| `bot-identity.sh` | retired with no port, once no commit on a `mintswarm/*` branch is made outside `tool commit` (#936 already commits as the bee) | no |
| `common.sh` | retired with the last shell tool that sources it | no |
| `keeper-gh.sh` comments | `mintswarm-server comment` (#1093) | yes |
| `keeper-gh.sh` +1 reaction on command comments | the plane's approvals module in `mintswarm-server serve` (#570) | yes |
| `key-store.sh` | #246 | no |
| `linux/` | not a plane stand-in: repository tooling for `linux-check.sh` | — |
| `linux-check.sh` | not a plane stand-in: a recorded manual check of the key stores | — |
| `manifest-listener.py` | #675 and #750 | no |
| `manifests/` | not a plane stand-in: App manifests, data for #675 | — |
| `mint-token.sh token` | `mintswarm-server token` (#1092), with the key source moving to #246 | yes |
| `mint-token.sh jwt` | retired under #246, with `key-store.sh` and the shell key-store checks that call it (`selftest.sh`, `linux/check.sh`) | no |
| `msw-state.py set`, `short-title set` | `mintswarm-runner tool field` (#942, landed in #1059) | yes |
| `msw-state.py get`, `short-title read\|get\|name` | the runner tools of #839; `short-title read` already reads the analysis's `short_title` through #885's frontmatter reader, `mintswarm-runner tool frontmatter show` | no |
| `msw-state.py verdict set\|get`, `fields resolve` | #1097 (verdicts, after #900's mapping) | no |
| `push.sh` | `mintswarm-runner tool push` (#940, landed in #1057) | yes |
| `README.md` | not a plane stand-in: documentation | — |
| `reclassify.py` | not a plane stand-in: the frontmatter reader `msw-state.py` loads; `split` and `check-parent` are `mintswarm-server reclassify split\|check-parent` (#1096), and the children are filed by `mintswarm-server tool file-tickets` | — |
| `request-review.py` | `mintswarm-server request-review` (#1095) | yes |
| `selftest.sh` | not a plane stand-in: the directory's self-test | — |
| `store-credentials.sh create`, `bot-id` | #675 and #750 | no |
| `store-credentials.sh rotate` | #1098 (rotation) | no |

## Artefacts and PRs

`tool artefact` and `tool pr open` are the tracker writes, over `crates/github`, with no Python counterpart; the session calls them in place of `bot-gh.sh api` (`github/README.md`, "Session procedure", steps 2 and 5), `tool artefact` only through `github/publish.sh`. Each reads its token from `MSW_TOKEN` only, a bee installation token the session mints, and never mints one; an empty one is no token. Each checks its arguments and files before it reads the token, and sends nothing before all of these pass. Neither runs a script.

- `mintswarm-runner tool artefact-name --kind KIND --issue N --round R` prints the name a KIND artefact of issue N carries at round R, `<Label> <issue> r<round>` from `crates/rules`' renderer, such as `Decision 850 r2`; KIND is an artefact kind by its serde name. It reads no file and sends nothing; an unknown kind, an issue or round that is not a positive decimal integer, or a missing or repeated flag exits 2 with one `artefact-name: ` line and nothing on stdout.
- `mintswarm-runner tool approval-record --repo OWNER/NAME --issue N --package PATH --package-url URL --ruling approved|changes_requested|rejected --approver LOGIN --time TIME [--answer ID] [--command PATH | --note TEXT] [--definitions DIR]` prints the keeper's approval, changes or rejection record exactly as the control plane posts it, from `crates/rules`' `decision::record`, its stable line `<!-- mintswarm: decided {…} -->` with `policy` `null` included (`docs/architecture/approvals.md`, "Stable lines"): PATH holds the current package comment's body; `--answer ID` names the command comment it answers, and without it the record answers no command; `--command PATH` holds that comment's body, whose command must be the ruling's (`approve`, `changes`, or a `reject` naming no target), and the note is the one the plane reads from it, while `--note TEXT` gives the note itself; with neither the note is blank. For an approval it reads every artefact in the package's binding list by number with `MSW_TOKEN` (`issues` read) and compares its canonical sha256 with the listed one; a changed or missing artefact exits 1 with one `approval-record: ` line and nothing on stdout. A changes request or a rejection reads nothing. Bad arguments, an unreadable file, a package with no usable binding list for an approval, a command that is not the ruling's, a missing token or a failed read exit 2. It stores nothing. `mintswarm-runner tool approval-record --policy judged-80 --data PATH [--definitions DIR]` prints the keeper's judged-80 record of a plan or a decomposition from `decision::judged_record`, reading nothing on GitHub; `--policy` comes first, since the first argument chooses the form: PATH is a JSON object with `kind` (`plan` or `decomposition`), `keeper`, `time`, `package_url`, `sha256`, `confidence`, `assessment_url`, `shadow_url` (a plan's only) and `exemption` (a plan's experimental exemption, `false` for a decomposition); a value that is empty or not one line, a sha256 other than 64 lowercase hexadecimal characters, a URL with white space or a missing or unknown key exits 2. In either form `--definitions DIR` names a definitions directory, the session checkout's `.mintswarm`, whose edited `record.md` or `judged-record.md` under `pipelines/templates/messages/` it reads at each call (`docs/architecture/approvals.md`, "Templates"); a missing one gives the default, and one that cannot be read, does not parse, does not render or drops or moves a line code reads back gives the default with one `approval-record: ` line on stderr naming it, and the exit stays 0. A default that does not render exits 2.
- `mintswarm-runner tool artefact publish --repo OWNER/NAME --issue N --result PATH` publishes a saved output: PATH ends in `.result.json` and lists exactly one output, and the body is the bytes of the `.md` beside it, sent unchanged, whose sha256 must equal the output's. `--kind KIND --file PATH` in place of `--result` publishes an output no saver records, sending PATH's canonical form and binding its sha256. The artefact is named by the renderer `tool artefact-name` prints, its round counted per issue and kind: the issue's artefacts are listed once, a round already holding the bound canonical sha256 is reused with no write, and otherwise the artefact is created under the first rendered name no artefact carries; nothing is overwritten. A created artefact is read back by number, and on a canonical sha256 equal to the bound one the tool prints the binding line `<kind> <sha256> <number> <html_url>` and exits 0. A read-back that differs exits 1 with one `artefact: ` line naming both digests and the number, and nothing on stdout. `MSW_TOKEN` needs `issues` write.
- `mintswarm-runner tool artefact state --repo OWNER/NAME --issue N --file PATH` creates or updates, in place, the issue's `Pipeline state` artefact, the one artefact named without a kind, with the UTF-8 text of PATH, and prints its URL.
- `mintswarm-runner tool pr --worktree DIR open --repo OWNER/NAME --head BRANCH --base BRANCH --title TITLE --body-file PATH --issue N --config-commit COMMIT [--labels NAMES]` opens a draft PR from the head branch into the base, with the title and the UTF-8 text of PATH as its body, adds the comma-separated labels, each trimmed of surrounding whitespace, and prints the PR's number alone. When the head already has an open PR, it opens none: it labels that one and prints its number. Both branches must be valid branch names and differ, and no label may be empty once trimmed. Then it reads issue N and records `pr_opened` for it in the fact journal, its item from the repository config at COMMIT, read through `project-setup.yaml` as `tool field` reads its mapping; a PR found open records the same fact id again. `MSW_TOKEN` needs `pull_requests` and `issues` write. `tool ship` records the same fact at its pr step, at the work branch's head.

Both exit 0 on success, including a PR found open, and 2, with one `artefact: ` or `pr: ` line on stderr, after any warnings of [the runner's log](../../docs/architecture/metrics.md#the-runners-log), on a usage error, an unreadable or inconsistent file or record, a missing token, a name that two artefacts carry, or any GitHub or transport failure. `tool artefact publish` exits 1 only on a read-back mismatch; `pr open` has no verdict and exits 1 only once the PR is open: a `pr_opened` it cannot record exits 2 with `PR #N is open but pr_opened was not recorded: …`.

`tool field state set` records `state_changed` (from the value it replaced, `none` when the issue held no single state value: none, several, or one not among the options; to the value written) after a write that changed the state, and nothing when the value was already set; a write it cannot record exits 1 with `wrote VALUE but state_changed was not recorded: …`. Its `MSW_TOKEN` reads the issue too.

The fact subcommands write the fact journal (`docs/architecture/metrics.md`, "Who records what"), each fact's item taken from the journal or read from the tracker:

- `tool fact request --repo OWNER/NAME --issue N --kind K --stage S [--stage S ...] [--url U] [--time RFC3339] [--where github|session]` records a `decision_requested` and the `wait_started` it opens, on the latest started run of the stages named.
- `tool fact decision` takes the same flags, with `--time` required, `[--request-url R]`, `--actor-kind A --actor LOGIN --verdict V`, and records the `decision_taken`, with the judge's latest `confidence_scored` for a plan, decomposition or landing approval, and the human wait span from the request to the decision. With no started run it goes on a placeholder run (`unrecorded-<stage>`, gap `run_unrecorded`); with no recorded request it carries the gap `request_unrecorded`.
- `tool fact --worktree DIR root --repo OWNER/NAME --issue N --base COMMIT --outcome merged|decomposed|closed --end RFC3339 [--landed-by PR] [--require-kind KIND]` records the item's root span, from the issue's creation to `--end`, with a parent link when the issue has one.
- `tool fact --worktree DIR append --repo OWNER/NAME --issue N --base COMMIT [--json TEXT]` fills a fact's `item` from the issue, then appends it as plain `append` does.
- `tool fact --worktree DIR sweep --repo OWNER/NAME --base COMMIT [--since DATE]` is the fact sweep: it writes a reconstructed stage run for each finished subagent transcript with no end in the journal, closing started runs with outcome `unknown` and rebuilding runs with no started record from their dispatch label, their item read from the tracker (`docs/architecture/metrics.md`, "Fact sweep"). It skips a run it cannot build with one `fact sweep: <id>: skipped <reason>` line and still exits 0.
- `tool fact --worktree DIR backfill --repo OWNER/NAME --base COMMIT --since DATE --transcripts DIR [--transcripts DIR ...] [--jobs DIR ...] [--rounds DIR ...]` is the fact backfill: it writes reconstructed stage runs from the transcripts under each Claude Code config root, with the outcomes and rounds of the result records under `--jobs` and the kept rounds under `--rounds` whose document sha256 equals the run's, and judges' `confidence_scored` from the decision records under `--jobs` (`docs/architecture/metrics.md`, "Fact backfill"). It writes a run only when the journal holds none, or only a reconstructed one with `outcome_unknown` it can fill, and a score only when the journal holds none, so a second pass writes nothing. It skips what it cannot read or match with one `fact backfill: <what>: skipped <reason>` line and still exits 0.

`request` and `decision` read only the journal and need no token, and exit 1 when the journal holds no fact for the item; `root`, `append --repo`, `sweep` and `backfill` read the issue with `issues` read in `MSW_TOKEN`, and the repository config at COMMIT in the checkout `--worktree` names, which `request`, `decision` and plain `append` refuse. Each exits 2 with one `fact <subcommand>: ` line on stderr, after any warnings of that log, for input it cannot use.

## Intake trust

`mintswarm-runner tool intake-trust --worktree DIR --issue N --base COMMIT --repo OWNER/NAME --issue-text FILE [--parent-text FILE]` says whether issue N is eligible for work, by the rule the plane applies ([Intake trust](../../docs/architecture/project-trackers.md#intake-trust)): it carries a label of `tracker.ingest.trusted.labels` that a listed person or one of mintswarm's own Apps set. It also says whether its title and body are accepted text, every edit since that label was set being a trusted actor's ("The text" there), and with `--parent-text` judges the parent's text the same way, from the parent's creation by a trusted actor when it carries no such label. It reads the config at COMMIT, never the worktree's, the keeper's and the bee's logins from `MSW_KEEPER_CONFIG` and `MSW_APP_CONFIG` or their files under `HOME`, and each issue's text, labels and history in one GraphQL query, and the parent with `GET issues/N/parent`, a 404 being none, with `MSW_TOKEN`, which needs `issues: read`. It writes nothing on GitHub. It removes FILE and the parent's file first, and once everything asked for is accepted writes the judged issue to FILE as `{"number", "title", "body", "labels", "components"}`, `components` being the declared components its labels name through `tracker.components` of the config at COMMIT, in label order, and empty unless the components are read from labels, and the parent's text in that form, or `null` without a parent; a run that does not accept leaves neither. Exit 0 prints the label and who set it, or that a trusted actor wrote the parent. Exit 1 prints `refused: issue-not-eligible` or `refused: issue-text-not-accepted` and the reason on stderr; the second names the issue, the editor and the time for an edit that does not count, and the issue and the remedy for an event GitHub does not show after a parent was created. Exit 2 is a failure, with one `intake-trust: ` line and no refusal: an App config that cannot be read is one, whoever set the label, and the line names it, and so are a history that does not account for the text and a labels-mode `tracker.components` block that does not resolve. No line holds an issue's text. `msw-new-job` runs it before it creates a job, with both files, and before it refreshes `inputs/issue.md`, with the issue's alone.

## Ship

`tool ship` is a job's first push in one process: it runs the single-step tools in order under the step record `.mintswarm/job/steps/ship.json`, and replaces the session's ship wrapper. Run it from the job worktree through `runner-at-base.sh` (`github/README.md`, "Session procedure", **First push (ship)**), with `--work-dir <work-branch checkout>/build/runner`, the runner directory whose `run/tools.sock` the session's daemon serves, so its push reports the shape of the pushed head to the plane:

```sh
mintswarm-runner tool ship --worktree DIR --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --body-file PATH --handoff PATH [--round N] [--refs] [--local-gates --rounds DIR] [--workflows-write]
```

- Each flag is given at most once. `--handoff` is a saved stage document, whose first bytes are `---` followed by LF, or a harness transcript, whose reply is captured as `save-output --round N` captures it (`--round` is 1 when absent). `--rounds DIR` goes with `--local-gates`, and only with it.
- Ship writes the closing line, `Closes #N`, or `Refs #N` with `--refs`, after the body in the commit message and the PR body, so a body file that already holds a `Closes`, `Fixes` or `Resolves #N` line is refused.
- Before any step it checks the arguments, the token, that HEAD is the symbolic ref `refs/heads/<branch>`, and the body file.

The steps, in order, with the names the record and the `step <name>: ` lines on stdout give them:

1. `worktree`: refuses an unstaged change, an unmerged path, and an untracked file outside `.mintswarm/job/` with no `__pycache__` component. Global git config is not read, so only `.gitignore` files and `info/exclude` hide a path; a file hidden only by a global `core.excludesFile` is refused.
2. `commit`: commits the staged work as the bot with `tool commit`, the title, the body and the closing line; with nothing staged it does nothing.
3. `fetch`: fetches the work branch and sets `refs/remotes/origin/<work branch>` to it. Ship never rebases; a real conflict with the work branch goes to a separate rebase round.
4. `vcs-json`: writes `inputs/vcs.json` with the merge base of HEAD and `origin/<work branch>`.
5. `handoff`: saves the handoff to `outputs/handoff.md`, a transcript's with its result record, only once it reads as a handoff with its `verification` list; otherwise the run stops and nothing is written there.
6. `base-config`: writes the project config's source document at `origin/<work branch>` to `inputs/base-config.yaml`, and the config's `pipeline.gates.run` to `inputs/gates.json`.
7. `gates`: `report-gates --clean`, `run-gates`, the verdict, and `report-gates --config` with the base config.
8. `keep-gates`: writes `outputs/gates.md` from the CTRF report and keeps the round under `--rounds` as the next `gates-K` at HEAD.
9. `push`: `tool push` of the branch.
10. `pr`: opens the draft PR, or finds the branch's open one.
11. `handoff-artefact`: publishes the handoff as the issue's `handoff` artefact through `tool artefact`'s core, from its result record when step 5 saved one and with its kind given otherwise, and prints the binding line in its step summary.
12. `review-inputs`: moves `inputs/artefacts` to `held/`, and writes `inputs/diff.patch` from `msw-vcs diff --job`.
13. `pipeline-state`: rewrites the first `**Status:** …;` of the pipeline state artefact to `Reviewing, round 1 (PR #N);` and appends one history row dated today in UTC, unless it is there already.
14. `state`: `tool field state set "in review"`.

Steps 7 and 8 run only with `--local-gates`; without it they complete at once and the gates are left to CI.

**Exits.** 0 when every step completed; 1 only for a failing verdict, which stops the run before the push; 2 for any other failure, the composed tools' refusals included. The failing step is named on stderr as `ship: stopped at step <name> (exit N)`.

**Resume.** A rerun with HEAD unchanged and nothing staged resumes at the failed step, so a run that failed on authentication is rerun with a freshly minted token and picks up there. A rerun with staged work, for example a fix after a failing verdict, drops the record and starts from the first step, committing the fix. A completed run leaves no record. Every step is safe to repeat.

**Token.** One `MSW_TOKEN`, a bee installation token with `contents`, `pull_requests` and `issues` write, plus `workflows` with `--workflows-write`, serves every network step. Ship never mints one.

The tool's own logic runs no script under `.mintswarm/dogfood/`. The configured commands it runs through the tools it calls, the `pipeline.gates.format` commands `commit` runs, the gate commands and the report converters, are configuration, not its own logic.

Dependency inputs are a session step after `tool ship` finishes: ship neither produces nor reads them.

## Address

`tool address --worktree DIR N` is one address round of a job whose branch ship has already pushed, in one process: it runs the single-step tools in order under the step record `.mintswarm/job/steps/address-N.json`, and replaces the session's address wrapper. Run it from the job worktree through `runner-at-base.sh` (`github/README.md`, "Session procedure", **Address round (address)**), with `--work-dir <work-branch checkout>/build/runner`, the runner directory whose `run/tools.sock` the session's daemon serves, so its push reports the shape of the pushed head to the plane:

```sh
mintswarm-runner tool address --worktree DIR N --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --address PATH [--local-gates --rounds DIR] [--force-with-lease=SHA] [--workflows-write]
```

- N, the round, is a positive integer. Each flag is given at most once. `--address` is a saved address document, whose first bytes are `---` followed by LF, or a harness transcript, whose reply is captured as `save-output --round N` captures it. `--rounds DIR` goes with `--local-gates`, and only with it. `--force-with-lease` takes its commit only as `--force-with-lease=SHA`; a bare flag, an empty SHA or a repeat is a usage error.
- The commit message is the title, a blank line and `Refs #<issue>`.
- Before any step it checks the arguments, the token, and that HEAD is the symbolic ref `refs/heads/<branch>`.

The steps, in order, with the names the record and the `step <name>: ` lines on stdout give them:

1. `worktree`: the same refusal as ship's.
2. `commit`: commits the staged work as the bot with `tool commit`, the title and the Refs line; with nothing staged it does nothing.
3. `address`: saves the address document to `outputs/address.md`, a transcript's with its result record, only once it reads as an address document with its `responses` list; otherwise the run stops and nothing is written there. A document that answers a finding `fixed` must be titled `# Address round N:` with this round's N: one titled with another round, or with none, stops the run here, before anything is written.
4. `base-config`: writes the project config's source document at `origin/<work branch>` to `inputs/base-config.yaml`, and the config's `pipeline.gates.run` to `inputs/gates.json`.
5. `gates`: `report-gates --clean`, `run-gates`, the verdict, and `report-gates --config` with the base config.
6. `keep-gates`: writes `outputs/gates.md` from the CTRF report and keeps the round under `--rounds` as the next `gates-K` at HEAD.
7. `vcs-json`: writes `inputs/vcs.json` with the merge base of HEAD and `origin/<work branch>`.
8. `push`: `tool push` of the branch, with `--force-with-lease=SHA` when it is given, and no force otherwise.
9. `threads`: when the address document answers a finding `fixed`, reads the bee's login from its App config (`MSW_APP_CONFIG`, else `$HOME/.config/mintswarm/bee-app.json`), finds the branch's open pull request and its review threads, and replies `Fixed in SHA (address round N).` to each open bee thread of round N whose finding is answered `fixed`, then resolves it; SHA is the response's `commit`, else HEAD. Threads of disputed and left findings stay open with no reply. With nothing fixed, or no open pull request, it sends nothing more.
10. `address-artefact`: publishes the address document as the issue's `address` artefact through `tool artefact`'s core, from its result record when step 3 saved one and with its kind given otherwise, its round counted per issue and kind, and prints the binding line in its step summary.
11. `review-inputs`: writes `inputs/diff.patch` from `msw-vcs diff --job`, and copies the address document to `inputs/address.md`.
12. `state`: `tool field state set "in review"`.

Steps 5 and 6 run only with `--local-gates`; without it they complete at once and the gates are left to CI. Address never fetches: steps 4 and 7 read the local `origin/<work branch>`, which the caller fetches first. It never rebases either; a rebase is a separate round.

**Exits.** 0 when every step completed; 1 only for a failing verdict, which stops the run before the push; 2 for any other failure, the composed tools' refusals included, among them step 3's refusal of a document titled with another round and a failed `threads` step. The failing step is named on stderr as `address-N: stopped at step <name> (exit N)`.

**Resume.** Each round has its own record, independent of ship's and of other rounds'. A rerun of round N with HEAD unchanged and nothing staged resumes at the failed step, so a round that failed on authentication is rerun with a freshly minted token and picks up there. A rerun with staged work, for example a fix after a failing verdict, drops `address-N.json` and starts from `worktree`, committing the fix. A document refused for its title round is corrected and the round rerun, which resumes at step 3. A rerun at `threads` never replies twice: a resolved thread is skipped, and one whose reply is posted but that is still open is only resolved. A completed round leaves no record. Every step is safe to repeat.

**Token.** One `MSW_TOKEN`, a bee installation token with `contents`, `pull_requests` and `issues` write, plus `workflows` with `--workflows-write`, serves every network step; its `contents` write also covers resolving the review threads at step 9. Address never mints one.

**Force.** After a separate rebase round the caller gives `--force-with-lease=<sha the branch has on GitHub>`, and the push succeeds only while the branch on GitHub is still at that commit; without it, address never forces. This is a recorded departure from #152 §8, which never force-pushes a job branch after its first push, for the dogfood tools only: the maintainer's Q&A record "force-pushes on job branches" on #839 selected "Allow force-with-lease" (https://github.com/mintswarm/mintswarm/issues/839#issuecomment-7288237262).

The tool's own logic runs no script under `.mintswarm/dogfood/`. The configured commands it runs through the tools it calls, the `pipeline.gates.format` commands `commit` runs, the gate commands and the report converters, are configuration, not its own logic.

Dependency inputs are a session step after `tool address` finishes: address neither produces nor reads them.

## Running a ported tool

The session runs a ported tool from a `mintswarm-runner` built at the work branch, never at the job's own branch, so a change cannot rewrite the tools that judge it:

```sh
bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh [--base REF] [--head REF] [--work-dir DIR] [--checkout] <tool> [--worktree DIR] [ARGS...]
bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh --server --head origin/<work branch> <subcommand> [ARGS...]
```

- Every `mintswarm-runner` command runs as `mintswarm-runner [--work-dir DIR] <subcommand>`. The work directory, the current directory unless `--work-dir` names another, is the runner directory: the runner reads its config and runner-wide data from there, `runner.yaml` and the tracker corpus among them. The helper passes its own `--work-dir DIR` before `tool`, and none without it. The session's work directory is `build/corpus` of the main checkout, which holds the tracker corpus (step 20 of the [GitHub README](github/README.md)).
- A worker tool works on one job's checkout, which it is given as `--worktree DIR`, the first argument after the tool's name; it never takes the current directory as its checkout, and its relative paths resolve against DIR, as `git -C` does. Run from the job worktree, a call passes `--worktree .`. The worker tools are msw-vcs, plan-floor, decomposition-floor, plan-decision, pr-labels, cla, gate-select, gate-launch, glossary, gate-paths, run-gates, commit, report-gates, keep-round, job-inputs, new-packages, landing-facts, landing-floor, landing-decision, pr, push, field, issue, ship, address, ancestor-decisions, render-agents, job-agent, intake-trust, readiness and guideline-pack. The path-only tools, save-output, artefact, artefact-name, approval-record, size, frontmatter, check, prefetch, screen, metrics, wall-clock, identities and verdict-subjects, refuse it. corpus seed, fact end, fact sweep, fact backfill, fact root, fact append with `--repo` and related write require it, and corpus sync, fact request, fact decision, plain fact append and related check refuse it. `tool tracker` takes it optionally, to log the call in that job's served-results log.
- It runs from the job worktree as its working directory, using the work-branch checkout's copy of `runner-at-base.sh`, never the job worktree's own copy.
- The session's skills (`.claude/skills/`, through `msw_tool` in `msw-new-job/common.sh`) pass `--head origin/<work branch>` on every call they make from a job worktree, so the merge base is the work branch's tip and the binary is built at the work branch, never at the job's own branch or its older fork point. The skills and the binary then always come from the same reviewed commit: a job cut before a tool or a flag landed, such as `--worktree`, still gets a binary that has it, without a rebase. The ancestor decisions (step 17 of the [GitHub README](github/README.md)) and landing steps 2, 3 and 5 run the work-branch checkout's copy that way too, and the gates stage runs the job worktree's own copy the same way, as does `hooks/pre-commit`. Without `--head`, a call builds at the job's merge base, as `gate-select.sh` does, pairing with that merge base's own scripts.
- `--base` defaults to `origin/<work branch>`, read by `project-setup.py`, and `--head` to `HEAD`. The helper never fetches, so callers fetch `origin/<work branch>` first; a stale ref gives an older merge base, and a missing one a refusal, never a build from `HEAD`.
- The binary is built at the one merge base of `--base` and `--head`, under `build/runner-at-base/<merge-base>/` of the main checkout (the parent of git's common directory, even when run from a job's linked worktree), with one cargo target per package (`target/mintswarm-runner`, `target/mintswarm-server`), shared by merge bases (each build first removes anything else in `target/`), and `flock` locks under `build/runner-at-base/`; only the most recent merge base is kept. When `cargo-sweep` is on `PATH`, each build is swept in its package's own target, so the runner's build never removes what only the server's reads: that target's `.fingerprint` access times are reset and a stamp recorded before the build, and `cargo sweep` removes what the build did not read after it. `MSW_RUNNER_AT_BASE_BACKSTOP`, `MSW_RUNNER_AT_BASE_RUSTUP_CAP` and `MSW_RUNNER_AT_BASE_BUILD_CAP` bound the lock waits, `rustup` and `cargo`.
- Everything after the tool name goes to `mintswarm-runner tool <tool>` unchanged, and stdout belongs to the tool alone. The helper exits with the tool's own code, and with 2 and one `runner-at-base.sh: ` line on stderr for any failure of its own: usage, setup, merge base, lock, build or cap.
- The helper's own commands run without git's repository-local variables, those `git rev-parse --local-env-vars` lists (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_PREFIX` and the rest); those that were set, even if empty, reach the tool unchanged. `hooks/pre-commit` runs the helper beside it with `--head origin/<work branch> commit --worktree . --work-branch <work branch> --hook`, so the tool works on the commit's index while the helper reads and builds its own worktrees.
- With `--checkout`, the helper also makes sure `build/runner-at-base/<merge-base>/src` is a clean worktree of the merge base, with no modified tracked file and no untracked file that is not ignored, adding it again under the merge base's lock without rebuilding, and passes `--checkout <src>` to the tool after ARGS.
- With `--server`, the helper builds and installs `mintswarm-server` in place of the runner, beside it under the same merge base, and runs `mintswarm-server <subcommand> ARGS` without the `tool` word; locks, caps, `MSW_TOKEN` and pruning are the same. The session mints its tokens this way, with `token` (`github/README.md`, Session procedure), and always passes `--head origin/<work branch>`, so the minter is built at the work branch's tip whatever the job branch's fork point. `--checkout` and `--work-dir` are refused with it.
- An early adopter, who runs the released binaries and has no mintswarm source to build, sets `MSW_BIN_DIR` to the absolute path of the directory that holds them, `mintswarm-runner` and `mintswarm-server`. The helper then still resolves the merge base, the work branch and `--work-dir`, and runs `$MSW_BIN_DIR/mintswarm-runner [--work-dir DIR] tool <tool> ARGS`, or with `--server` `$MSW_BIN_DIR/mintswarm-server <subcommand> ARGS`, passing stdout, stderr and the exit code through, with `MSW_TOKEN` and git's local variables as above. It builds, sweeps and installs nothing, takes no build lock and needs no `rustup` or `cargo`; without `--checkout` it creates nothing under `build/runner-at-base/`. `--checkout` still prepares `build/runner-at-base/<merge-base>/src` under the merge base's lock, and pruning follows it as usual. An empty `MSW_BIN_DIR`, or a binary there that is missing or not executable, is refused with exit 2. With `MSW_BIN_DIR` unset, everything above applies unchanged.
- No dogfood script records facts; the session skills do, through `msw_fact` in `.claude/skills/msw-new-job/common.sh`, which runs `runner-at-base.sh fact ...`, reports a failure and lets the later calls run, and refuse `fact-not-recorded` at the end.
- `gate-select.sh` is a caller of the helper: it keeps its `--protocol` handshake, which speaks `1 2`. Protocol 1 runs `runner-at-base.sh --base B --head H gate-select --worktree "$PWD" ARGS`, and protocol 2 the same with `--checkout`, so the tool reads the merge base's crate graph there; `--cache DIR` and `--no-cache` reach the tool unchanged. `gate-select-selftest` covers both.
- `tool gate-launch` is the local entry to gate selection: it copies the merge base's `gate-select.sh` with its siblings `runner-at-base.sh`, `project-setup.py` and `project-setup.yaml` into `build/runner-at-base/launch/<merge-base>/` and calls it there, at the highest protocol both speak, or selects every gate when the merge base has no compatible `gate-select.sh`. `run-gates.py`, whose local round carries no trust, calls the job worktree's own copy of `runner-at-base.sh` with `--checkout` to run it: `runner-at-base.sh --base B --head HEAD --checkout gate-launch --worktree . --base B --head HEAD`, so `src` is clean before a protocol-2 `gate-select.sh` nested under it needs it. The copies under `launch/` are never pruned. The gates stage runs `tool run-gates`, which selects in-process with the gate selection rule on the job's base and `HEAD` and runs no script; `run-gates.py` keeps its own `gate-launch` call.

## Session plugin

The `mintswarm-session` plugin lives in `mcp/packages/session-plugin/`. Its session listener, the Node process that subscribes to the plane's watch feed and writes each message as one JSON line, runs from a bundle. Build it from the repository root:

```sh
bash .mintswarm/dogfood/web-install.sh
pnpm --dir mcp build
```

The build writes `build/mcp/session-plugin/listener.mjs`, beside the console MCP's bundle. The gate `rust-test-listener-interop` builds the same bundle and runs it against the watch service, so it needs `node` and `pnpm` on `PATH`.

### The session MCP

The plugin declares the session MCP as its `mintswarm-session` server, run as `node ${CLAUDE_PLUGIN_ROOT}/launch.mjs build/mcp/session-mcp/index.mjs ${CLAUDE_PROJECT_DIR}`, and the console MCP as its `mintswarm-console` server, run the same way with `build/mcp/console-mcp/console-mcp.mjs` and `MSW_PLANE_URL` set to the plugin's `plane_watch_url` option. The launcher runs the bundle at that path under the plugin's own root when it is there, and otherwise falls back to the checkout's, so in a checkout the build above must have written both bundles. The repository's `.claude/settings.json` registers the `mintswarm` marketplace from GitHub (`mintswarm/mintswarm`) and enables `mintswarm-session@mintswarm` at project scope, so every session started in the main checkout has the plugin once the folder is trusted, with nothing to install by hand. A session that is already running picks it up with `/reload-plugins`.

An early adopter installs it from the release's plugin archive instead, as section 7 of the early adopter guide (`docs/guides/early-adopter.md` in mintswarm's repository) describes.

1. Start the session and open `/mcp`. Claude Code names the server `plugin:mintswarm-session:mintswarm-session` and its tools `mcp__plugin_mintswarm-session_mintswarm-session__<tool>`.
2. Trust the folder when Claude Code first asks: the server needs no approval of its own beyond that. Check that `/mcp` shows it connected with its seven tools.
3. Ask Claude to call the tool, for example "call the mintswarm-session runner_status tool", and check that it answers. `runner_status` is a tool of the server, not a slash command.
4. After a rebuild of the bundle, reconnect the server from `/mcp`.

### Event delivery

Events reach the session only through the `mintswarm-session` plugin.

- A session opts in with `/msw-events toasts|prompts|directives on|off`, or with `MSW_SESSION_EVENTS` in headless and SDK runs.
- The plugin's rules decide what each event becomes, a toast for the person, a prompt for the agent or nothing. `docs/architecture/session-plugin.md` describes the rules.
- A gap notice, a toast for the person and, with prompts on, a prompt line for the agent, means events were lost. The session then sweeps GitHub for the period the notice names.

### Job agents

A stage agent reaches the memory tools of its own job and step through a per-job agent, `.claude/agents/msw-job-<job id>--<stage>.md`, which `tool job-agent` writes under the directory its `--worktree` names. The file is git-ignored, and `tool render-agents` and `tool check sync` leave it alone. Render the committed agents with the Rust `tool render-agents` while a job is bound: `render-agents.py` would report the per-job files as orphans, or delete them.

1. Build the job MCP once, and again after it changes: `pnpm --dir mcp build` writes `build/mcp/job-mcp/index.mjs`.
2. The runner directory is `build/runner/` of the main checkout, where the runner daemon runs and serves its job tools socket, `build/runner/run/tools.sock`.
3. Before each stage, bind it from the main checkout, with the job worktree's directory name as the job id:

   ```sh
   bash .mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> --work-dir build/runner job-agent --worktree . --job <job id> --stage <stage>
   ```

   Job ids and stages must match `[a-z0-9]+(-[a-z0-9]+)*`. The tool prints the job's memory pin and the file it wrote.
4. Launch the `msw-job-<job id>--<stage>` subagent in place of `msw-<stage>`. It has the stage's tools and instructions, plus `save_memory` and `recall` bound to the job and stage; the `memories` fragment tells it when to use them.
5. A later round of the same stage binds the stage again with the same command: an identical file is kept, and the job keeps its pin. When the file differs, because the stage's sources changed since the last round, the tool refuses: delete that one file, as the refusal names it, and bind again, which keeps the job and its pin, never `--remove`.
6. When the job ends, remove it, which ends the job on the daemon and deletes its per-job agents:

   ```sh
   bash .mintswarm/dogfood/runner-at-base.sh --head origin/<work branch> --work-dir build/runner job-agent --worktree . --job <job id> --remove
   ```
