# Pipeline definitions

A project defines its pipelines in a definition language: agents, actions and the call sites that use them, written as YAML documents under the `pipelines/` directory of the project's definitions location (see [Pins](projects.md#pins)). This document fixes the language's spelling and states its semantics as rules, for the types, the loader, the engine's store and the pipeline pack to build to. The design is in [#952](https://github.com/mintswarm/mintswarm/issues/952).

**Status.** The language is built, apart from the parts marked planned: its loader and checker in `domain::pipeline::load`, and the `mintswarm-runner tool check pipelines` tool ([The `check` tool](#the-check-tool)). The engine that runs it is planned ([pipeline-engine.md](pipeline-engine.md)); its state tables exist, written and read by `PgRuns`, and only the Control API's `ListReviewLog` reads them live, empty until the engine writes them ([The Postgres store](job-queue.md#the-postgres-store), the engine planned until [#1253](https://github.com/mintswarm/mintswarm/issues/1253); [The review log](control-api.md#the-review-log)). mintswarm's own pipelines are written in [`.mintswarm/pipelines/definitions.yaml`](../../.mintswarm/pipelines/definitions.yaml), checked by the `pipelines-check` gate and not yet run by any engine. The work-item flow that is built is the pipeline table and the planner that [the job queue](job-queue.md#the-pipeline-table-and-the-planner) describes, which the engine replaces.

The document has these parts:

- [Documents and names](#documents-and-names)
- [References](#references)
- [Reserved words](#reserved-words)
- [Discriminated positions](#discriminated-positions)
- [Action kinds](#action-kinds)
- [Check runs of a call site](#check-runs-of-a-call-site)
- [Load-time parameters](#load-time-parameters)
- [Interpolation](#interpolation)
- [Templates](#templates)
- [Durations](#durations)
- [Exit codes](#exit-codes)
- [Lifecycle state](#lifecycle-state)
- [Semantics](#semantics): [6.1](#61-actions-and-results) to [6.10](#610-room-for-forks-and-joins)
- [The `check` tool](#the-check-tool)

## Documents and names

- **Documents.** A document's top-level keys are `version`, `agents`, `artefacts`, `actions`, `pipelines` and `imports`. The document set is every `.yaml` file under `pipelines/` outside any `templates/` directory and outside `pipelines/overrides/`: the files there are templates and overrides ([Templates](#templates)), not pipeline documents. Names are unique within each category (agents, kinds, actions and pipelines), and a duplicate is a load error, one per definition; a project entry that replaces a pipeline pack's entry is not a duplicate (see One namespace below). File order never matters, because names resolve late. Built-in kinds, providers and actions are only named in a document, never defined.

  ```yaml
  version: 1
  agents:
    analyst: { model: opus, fragments: ["@mintswarm/pipeline/agents/analyse.md"] }
  actions:
    analyse:
      impl: { kind: agent, agent: analyst }
      inputs: { issue: issue }
      outputs: { analysis: analysis }
  ```

- **Lengths.** Every name (entries, call sites, `as:` names, outcomes, parameters, inputs and outputs) holds at most 100 characters, and so does each of the two words of a pack's name (`@<owner>/<name>`). A document's path holds at most 1,000 characters; a longer one is `invalid_entry` in phase 1, before the document is read.
- **Agent and kind keys.** Every key of an agent and of a custom kind is optional:
  - an agent, under `agents`, takes `model`, `effort` and `harness`, each a string; `fragments`, a list of file references ([References](#references)), empty when absent; and `capabilities`, a list of the agent capabilities it declares, empty when absent. A capability is `read`, `search`, `shell` or `edit`, the same four names a stage file's frontmatter `capabilities` takes, in any order and none twice: an unknown name or a duplicate is a phase 1 error. Phase 9 refuses one outside the project's ceiling ([The `check` tool](#the-check-tool), [Permissions](permissions.md#agent-capabilities)); and `inject`, a list of provider names ([Reserved words](#reserved-words)), the providers whose inputs the agent's jobs receive, in order, empty when absent. A name listed twice is a phase 1 error, and a name that is no provider is `unknown_provider` in phase 4. Delivering the inputs is planned with [#1248](https://github.com/mintswarm/mintswarm/issues/1248);
  - a custom kind, under `artefacts`, takes:
    - `format`, `markdown` or `html`, and `markdown` when absent;
    - `frontmatter`, what checks its frontmatter: either `{ builtin: <data-only kind> }`, naming a built-in data-only kind ([Reserved words](#reserved-words)), such as `plan_data`, whose data message checks it, or `{ schema: <file reference> }`, naming a JSON Schema 2020-12 file. Absent, the frontmatter holds no data keys. The loader refuses a `builtin` that names no built-in data-only kind (`unknown_kind`), and types an `any<X>` input by the data message the `builtin` names ([6.5](#65-binding-and-definite-assignment)). A `schema` file must be a valid JSON Schema 2020-12 document: its `$schema`, when given, is `https://json-schema.org/draft/2020-12/schema`, and every `$ref` and `$dynamicRef` starts with `#`, so it refers only inside itself. The loader never retrieves a reference, and `format` is an annotation only ([The `check` tool](#the-check-tool), phase 2);
    - `outcome`, the top-level frontmatter field whose value is the action's outcome. A kind never declares outcomes: they belong to actions ([6.1](#61-actions-and-results)). A kind with an `outcome` field has a `schema` frontmatter whose root gives the field an enum of strings, `properties.<field>.enum`; every value of that enum is an outcome of each agent, command or human action that outputs the kind, and an action has at most one required output whose kind has an outcome field (phase 4);
    - `template` and `instructions`, each a file reference.

  The merge triage's kind in [6.6](#66-passes-revisions-and-evidence) uses each of them.

- **Imports.** A document imports a pipeline pack under `imports`, a list of `{ pack, from, tag }` entries, each key required:
  - `pack` is the pipeline pack, `"@<owner>/<pack>"`, the first two segments of its pack references;
  - `from` is its repository, a URL starting with `https://`, `git+https://` or `git+ssh://`;
  - `tag` is the release it is pinned to, `<pack>/vX.Y.Z`, each part a decimal integer without a leading zero.

  ```yaml
  imports:
    - { pack: "@mintswarm/pipeline", from: "git+https://github.com/mintswarm/pipelines", tag: "pipeline/v0.1.0" }
  ```

- **`pack.yaml`.** A pipeline pack holds a `pack.yaml` at its root, with `name`, `version` and `format` required:
  - `name` is the pack's own word, the second segment of `@<owner>/<pack>`;
  - `version` is its release, `X.Y.Z`;
  - `format` is the format version, `1`;
  - `documents` lists its definitions documents and `files` its other files, such as fragments and templates. Each is a path inside the pack, with non-empty segments, none of them `.` or `..`, and each list is empty when absent.

  ```yaml
  name: pipeline
  version: 0.1.0
  format: 1
  documents: [definitions.yaml]
  files: [agents/analyse.md, templates/plan.md]
  ```

- **One namespace.** Each category of named entries (agents, actions, kinds and pipelines) is one namespace, which the project and its imported pipeline packs share. A project entry with the same name as a pipeline pack's entry replaces it whole, and every pipeline pack call site that calls that name then calls the project's entry. A replaced entry is still type-checked at every call site that uses it: an override that changes a signature fails at load, and the error names the call sites. Imports and packs follow these rules:
  - only imported pipeline packs join the namespace: a given pack that no import matches is ignored, and phase 2 checks nothing in it;
  - the same name in the same category in two imported pipeline packs is a duplicate;
  - an import matches a given pack by three fields: the pack's owner, its `pack.yaml` `name` and its `version`, against the import's `pack` and the tag's version. The tag's pack word must equal the import's pack;
  - two identical given packs for one import, or two imports of one pack with different tags, are a load error (`duplicate_pack`), so at most one version of a pack joins;
  - a pipeline pack's document holds no `imports`.

- **Names.** A name matches `[a-z][a-z0-9_]*` and is none of `true`, `false` and `null`, which the YAML reader turns into a boolean or a null as a value. The rule covers agents, actions, kinds, pipelines, call sites, `as:` names, outcomes, parameters, inputs and outputs. A name therefore never holds `:`, `/`, `.`, `@`, `$`, `{` or `}`.

  ```yaml
  - call: review
    as: review_plan
    outcome: { change_request: [{ restart: write_plan }] }
  ```

## References

Each reference form is spelled once:

- **Artefact reference:** `<call>:<output>`, where `<call>` is a call-site name in the same sequence (its `as:`, else its action name).

  ```yaml
  with: { subject: write_plan:plan }
  ```

- **Sequence input:** `$in.<name>`, a sequence's own input. Inside an action's own fields (its hooks, a human action's `prompt`), `$in.<name>` names that action's own input.

  ```yaml
  with: { analysis: $in.analysis }
  ```

- **Provider:** `{ provided: <name> }`, from the closed list of [6.5](#65-binding-and-definite-assignment).

  ```yaml
  with: { issue: { provided: issue } }
  ```

- **Provider with ref:** `{ provided: origin_run, ref: <call path>:<output> }`, and the same for `previous_run`.

  ```yaml
  with: { plan: { provided: origin_run, ref: plan:plan } }
  ```

- **Binding with a path** (planned, under `format_template`'s `with` only): `{ ref: <artefact reference or $in.<name>>, path: <value path> }`, and `{ provided: <name>, path: <value path> }`, with `ref` beside `provided` for `previous_run` and `origin_run`. In the first form, `ref:` takes an artefact reference or `$in.<name>`, read in the current sequence, never `$param.`; beside `provided`, it takes a call path, as in Provider with ref. The value path is spelled in [Values and paths](#values-and-paths).

  ```yaml
  with: { findings: { ref: review_external:findings, path: findings } }
  ```

- **Call path:** call-site names joined by `/`. In a cross-run ref it is relative, read from the origin pipeline's root: `plan:plan` names the output `plan` of the root call site `plan`, and `implement/write_code:handoff` names the output `handoff` of `write_code` inside the root call site `implement`. The absolute form starts with the pipeline name, as in `implementation/implement/write_code`. `/` separates segments, and only the last `:` comes before the output name. The site names of one call list are unique, so every call path is; a repeated name is the load error `duplicate_call_path`.

- **Pack reference:** `"@<owner>/<pack>/<path>"`, always quoted, because YAML reserves a leading `@`. A pipeline pack name is always exactly two segments, so the third segment starts the path inside the pipeline pack.

  ```yaml
  fragments: ["@mintswarm/pipeline/agents/analyse.md"]
  ```

- **Local reference:** a path relative to the definitions location, which never starts with `@`.

  ```yaml
  template: pipelines/templates/plan.md
  ```

No string reads as two forms:

- a pack reference starts with `@`, which no other form can hold, because names never hold `@` and a local reference never starts with it;
- an artefact reference holds exactly one `:` and no `@` or `/`, because names hold neither;
- a call path with an output appears only under a `ref` beside `provided`, read in the origin run, where `/` separates segments and the one `:` precedes the output. Under a `ref` with no `provided` (planned, `format_template` only), the value is an artefact reference or `$in.<name>`, read in the current sequence. So `plan:plan` reads by whether `provided` stands beside it;
- `$in.`, `$param.` and `$setting.` are prefixes no name can take, because a name never holds `$` or `.`;
- a local reference never starts with `@` and appears only in file positions (`fragments`, `template`, `instructions`, `frontmatter.schema`, and, planned with [#1418](https://github.com/mintswarm/mintswarm/issues/1418), `format_template`'s `params.template`).

**Parameters in file positions** (planned). A string parameter substituted into a file position, such as a sequence's `params: { template: $param.template }` on a `format_template` call, resolves as a file reference after parameter substitution, and the checker resolves it per call site.

**Which syntax a file uses** (planned). The files at `format_template`'s `params.template` are templates, rendered under the rules of [Templates](#templates), and are not read for `{ref}` placeholders ([Interpolation](#interpolation)). The `template`, `fragments` and `instructions` positions of agents and artefacts keep the placeholders. A `frontmatter.schema` file is a JSON Schema document and is not read for `{ref}` placeholders.

## Reserved words

The pipeline language has one list of reserved words, kept in code in [`crates/domain/src/pipeline/reserved.rs`](../../crates/domain/src/pipeline/reserved.rs), its single source. The loader refuses each one at phase 2 ([The `check` tool](#the-check-tool)) as an entry name (an agent, a kind, an action or a pipeline) and as an `as:` name. The list holds:

- **Control and state words:** `do_step`, `skip`, `skip_to`, `restart`, `exit`, `stop`, `rematch`, `reset` and `default`. `default` is a routing key and never an outcome.
- **Built-in actions,** the catalogue of the [#952](https://github.com/mintswarm/mintswarm/issues/952) design, which includes `post_review`, with `add_label`, planned in [#1418](https://github.com/mintswarm/mintswarm/issues/1418) ([Built-in actions](#built-in-actions)): `add_label`, `assign`, `await_children`, `await_event` (planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)), `build_package`, `check_external_steps`, `check_review`, `check_verdict`, `close_issue`, `commit`, `decomposition_floor`, `escalate`, `file_tickets`, `index_corpus`, `land_glossary`, `landing_floor`, `mark_pr_ready`, `merge`, `merge_work_branch`, `open_draft_pr`, `plan_floor`, `post_comment`, `post_review`, `propose_glossary`, `publish`, `push`, `record_decisions`, `release_assignments`, `request_review`, `resolve_threads` and `set_issue_type`.
- **Built-in kinds,** the data-only artefact kinds: `access_request`, `address_data`, `analysis_data`, `approval_package`, `approval_record`, `assumptions`, `candidate`, `decomposition_data`, `design_data`, `floor_record`, `gate_report`, `glossary_changes`, `plan_data`, `pr_ref`, `questions`, `refusal`, `result`, `review_result`, `steer`, `ticket_refs` and `verdict`.
- **Providers** ([6.5](#65-binding-and-definite-assignment)): `issue`, `glossary`, `ancestor_decisions`, `tenets`, `memories`, `corpus_seed`, `memory_index`, `pr_diff`, `pr_delta`, `kept_rounds`, `comment`, `previous_run` and `origin_run`, and `refusal`, which shares its name with the built-in kind listed above.
- **Provided kinds,** the kinds a provider supplies that no artefact kind registers: `decisions`, which `ancestor_decisions` supplies, and `corpus_seed`, `glossary`, `issue`, `kept_rounds`, `memories`, `memory_index`, `pr_delta`, `pr_diff` and `tenets`, which share their names with their providers.

The other built-in actions and the `pr` provider that [#1418](https://github.com/mintswarm/mintswarm/issues/1418) plans join the list with #1418.

The control expressions and the state action are spelled once:

| Form | Spelling |
| --- | --- |
| `do_step`, `skip`, `stop`, `rematch` | the bare string |
| `restart` | `{ restart: <call> }` |
| `skip_to` | `{ skip_to: <call> }` |
| `exit` | `{ exit: <outcome> }` |
| `reset` (state action) | `{ reset: { call: <guarded call>, rounds: <from> } }`, where `rounds` names the `from` call site of the counter |

A bare `restart`, `skip_to`, `exit`, `reset` or `default` string in a chain is refused, and so is a mapping keyed by `do_step`, `skip`, `stop` or `rematch`.

## Discriminated positions

Every position that takes more than one form names what tells its forms apart, so the types need no untagged choice:

| Position | Forms and discriminant |
| --- | --- |
| Call-list entry | A mapping with the key `call` is a call site. A mapping with the key `parallel` is the reserved fork entry of [6.10](#610-room-for-forks-and-joins), which the first loader refuses. Anything else is refused. |
| Chain entry | A bare string that is `do_step`, `skip`, `stop` or `rematch` is that control expression; any other bare string is a call of that action with no arguments. A mapping with `call` is a call site. A one-key mapping whose key is `restart`, `skip_to`, `exit` or `reset` is that control expression or state action. No other mapping is a chain entry. |
| Input binding | A string starting `$in.` is a sequence input, one starting `$param.` is a load-time parameter, and any other string is an artefact reference. A mapping's form is told by its keys, in this order ([References](#references)): a mapping with `provided` is a provider binding, with optional `ref` and, under `format_template`'s `with`, optional `path`; without `provided`, a mapping with `ref` is a ref binding and needs `path` (planned, `format_template` only); any other mapping is a template binding, holding only `template` (a composed text, see [Interpolation](#interpolation)). |
| Input declaration | A string is a kind, and a list is a kind list. A mapping has `kind` (a kind or a kind list) and optional `optional`. |
| Output declaration | A string is a kind. A mapping has `kind` and at most one of `optional` and `required_when`, plus `from` (an artefact reference) on a sequence's outputs. |
| Kind `frontmatter` | A mapping with exactly one key, `builtin` (a built-in data-only kind) or `schema` (a file reference). |
| Evidence `subject` | A string names one of the action's inputs. A mapping is a provider `{ provided: <name> }`. |
| Call arguments, built-ins included | `params` holds only load-time values (strings, action names, `$setting.<path>` references, an integer at a built-in's threshold parameter, and a list of event names at `await_event`'s `events` parameter, planned with [#2409](https://github.com/mintswarm/mintswarm/issues/2409)), and `with` holds only input bindings. The one-key shorthand `{ <action>: { … } }` is refused. |
| Trigger | Exactly one of `issue`, `comment` and `pr`, beside optional `limit` and `concurrency`. A `comment` trigger's subject is exactly one of the keys `issue` and `pr` (planned, [#1418](https://github.com/mintswarm/mintswarm/issues/1418); [6.8](#68-triggers)). |
| `comment.kind` (planned) | The bare string `review` or `any` is that kind. A mapping has exactly the key `command`, whose value is the command word. |
| `comment.author` (planned) | A mapping with the key `action` names a `tracker.actions` entry. The bare string `any` or `pr_author` is that author. A list holds any of these forms, and is told apart from them by being a sequence. |
| `pr.sender` | A list whose entries are the bare string `keeper` or a mapping with the key `action`, naming a `tracker.actions` entry. With check events, `keeper` is refused. |

```yaml
before:
  - call: post_comment
    with: { body: $in.package }
  - call: assign
    params: { reason: escalation }
after: [commit]
```

**Every outcome-map entry is a list.** `reject: [stop]` and `change: [{ restart: write_plan }]` are entries, and `[]` falls through explicitly. These are spelled like outcome-map entries, as lists of chain entries:

- `before` and `after` hooks;
- an action's `rewind` chain;
- `on_status` handlers;
- `rounds` `exceeded` chains;
- timeout `then` chains;
- the trigger `limit` `exceeded` chain.

**Call-site keys.** A call site holds `call` and optionally:

- `as`, its name in the sequence when it is not the action's name;
- `with`, its input bindings, and `params`, its load-time values;
- `outcome`, its outcome map, and `on_status`, its status handlers;
- `rounds`, a list of `{ from, max, exceeded }` guard entries;
- `timeouts` on a human call or an event wait (the latter planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)), or `timeout` on an agent or `command` call;
- `check`, the keeper check run posted for the call (planned, [Check runs of a call site](#check-runs-of-a-call-site));
- `before` and `after` hooks.

## Action kinds

Every action has an `impl` block, internally tagged on `kind`. A document may define four action kinds:

| `kind` | Fields |
| --- | --- |
| `agent` | `agent`, the agent it runs, and optional `fragments`, agent fragments that append after the agent's own |
| `command` | `argv` and `exit_codes` (see [Exit codes](#exit-codes)) |
| `human` | `who: { action: <tracker action> }`, the `tracker.actions` entry whose holders may answer, `prompt`, and optional `approves`, the outcomes that approve |
| `sequence` | `calls`, the call list |

A human action's `approves` lists which of its outcomes approve what the person judged; the pipeline pack's `approve` and `approve_pr` declare `approves: [approve]`. Each entry is one of the action's known outcomes ([6.1](#61-actions-and-results)), or the loader refuses it as `approves_outcome`, naming the action and the entry. At least one known outcome stays out of the list, so that a held approval has a way on; an action whose every known outcome is listed is refused as `approves_all`. Both rules run in phase 4, whether or not the action is called. An empty list is the same as none, and only the `human` form takes the key. The behaviour that reads the key is planned: ending a human call by its outcome ([#1960](https://github.com/mintswarm/mintswarm/issues/1960)) and the overrule rules ([#508](https://github.com/mintswarm/mintswarm/issues/508)).

`builtin` is the action kind of the code-defined catalogue: documents call built-ins by name and never define them, and an `impl` block with `kind: builtin` is refused. The block key is `impl`, never `executor`, because an executor is who takes a job.

An action's other keys are `inputs`, `outputs`, `outcomes`, `evidence`, `params`, `outcome`, `on_status`, `before`, `after`, `rewind` and `state`. `evidence: { subject, pass }` declares which of its outcomes are review evidence: `subject` is one of its inputs or a provider, and `pass` is a non-empty list of its outcomes ([6.6](#66-passes-revisions-and-evidence)).

```yaml
run_gates:
  impl:
    kind: command
    argv: ["mintswarm-runner", "tool", "run-gates", "--worktree", ".", "--cache", "build/gate-cache"]
    exit_codes: { 0: pass, 1: fail }
  outputs: { report: gate_report }
```

A pipeline is a top-level sequence with a trigger: an entry under `pipelines` has `trigger` and `calls`, and may declare `state` as a sequence does.

### Built-in actions

The built-in catalogue is closed in code. The signatures of the built-ins in the catalogue today, and the provider table, are kept in [`crates/domain/src/pipeline/builtins.rs`](../../crates/domain/src/pipeline/builtins.rs). `add_label`'s signature is one of them already, while the job that runs it is planned ([#1249](https://github.com/mintswarm/mintswarm/issues/1249)). The other rows of the table list the built-ins and extensions that join them with [#1418](https://github.com/mintswarm/mintswarm/issues/1418), as does the planned `pr` provider: the other GitHub label actions, the check-run, PR, review and comment actions, the formatting built-in and the CLA record built-ins. Each is usable by any pipeline; the external-contribution pipelines are the first that use them. The `await_event` row is planned too ([#2409](https://github.com/mintswarm/mintswarm/issues/2409)): it waits for external events, which the [Event sources](#event-sources) part below lists. `file_tickets` is described below the table. The other built-ins (`merge`, `publish`, `open_draft_pr`, `assign`, `escalate`, `check_verdict`, `check_review`, `await_children` and `land_glossary`) are described where this document uses them. When no input names the PR, what a built-in acts on depends on what it is made for. One made for a PR, such as `post_review`, `resolve_threads`, `mark_pr_ready` or `request_review`, acts on the run's PR. One that can act on an issue or a PR, such as `add_label`, acts on the work item's issue in a run that owns a work item, the landing recovery runs (`fix_checks`, `resolve_conflict` and `address_changes`) included although a `pr` trigger starts them, and on the PR in a run that owns only a PR; a `reason` that names the item, such as `assign`'s `pr`, decides instead. Every one returns [6.1](#61-actions-and-results)'s result.

| Built-in | Params | Inputs | Outputs | Outcomes | Identity | Lifetime |
| --- | --- | --- | --- | --- | --- | --- |
| `add_label` | `label` | | | `done` | keeper | persistent |
| `remove_label` | `label` | | | `done` | keeper | persistent |
| `check_label` | `label` | | | `present`, `absent` | keeper (read) | none |
| `set_check_run` | `name` (starts `mintswarm/`), `state` (`in_progress`, `success`, `failure`, `action_required`, `neutral` or `skipped`) | `pr: pull_request`, `title: text` (optional), `summary: text` (optional) | | `done` | keeper | persistent |
| `close_pr` | | | | `done` | keeper | persistent |
| `reopen_pr` | | | | `reopened`, `refused` | keeper | persistent |
| `approve_workflow_runs` | | `pr: pull_request` | `runs: workflow_runs` | `approved`, `none` | keeper | persistent |
| `record_cla_signatures` | | `pr: pull_request` | `signatures: cla_signatures` | `recorded`, `none` | keeper (reads), plane (record) | persistent |
| `mark_cla_evidence` | | `signatures: cla_signatures`, `comment: comment_ref` | | `done` | plane | persistent |
| `check_cla` | | `pr: pull_request` | `status: cla_status` | `signed`, `pending` | keeper (reads), plane | persistent (the commit rows) |
| `post_review` | | `pr: pull_request`, `findings: review_result`, `report: text`, `lines: texts` (optional) | | `comment`, `request_changes` | keeper | persistent |
| `format_template` | `template` (a file position), `each` (optional, a path), `missing` (optional, `show` or `fail`, default `show`; [Missing values](#missing-values)) | the names the call site binds under `with`, each of kind `any` and each optionally narrowed by `path:`; they are not checked against the template | `text: text`; with `each`, `texts: texts` instead, a list of texts, each tagged with its element's index | `done` | plane | none |
| `post_comment` (extended) | `key` (optional) | `body` (kind `any`, as today) | `comment: comment_ref` | `done` | bee; the keeper on a PR from a fork | persistent |
| `await_event` | `events`, a non-empty list of event names | `pr: pr_ref` (optional) | `refusal: refusal` (optional) | the events of the [catalogue](#event-sources) | plane (keeper reads) | none |

- **Label built-ins.**
  - Removing a label that is absent writes nothing and raises no event.
  - Adding a label that is present writes nothing when the identity was its last adder, as the subject's timeline `labeled` events show. When another sender added it last, `add_label` removes it and adds it again, so the `labeled` event that a `sender: [keeper]` trigger trusts is raised ([6.8](#68-triggers)).
  - Labels are the keeper's on every subject, because label triggers trust only the senders they name.
  - `check_label` reads the subject's current labels, not the `pr` read at admission.
- **`set_check_run`** creates or updates the check run named `name` on `pr.head.sha`. Its summary is the rendered text. Its title is the `title` text when the call binds it, and a fixed line per state otherwise. A second call with the same name, head and state, and an equal title and summary, writes nothing. A call site's `check` key posts through the engine, not through this built-in ([Check runs of a call site](#check-runs-of-a-call-site)).
- **`reopen_pr`** returns `refused` when GitHub refuses the reopen: the branch was force-pushed or deleted while the PR was closed, or the fork is gone.
- **`approve_workflow_runs`** lists the workflow runs of `pr.head.sha` that wait for approval (`action_required`) and approves each. It returns `none` when none waits.
- **The CLA rows.**
  - `record_cla_signatures` reads the PR's commits, body and comments, and inserts a signature row for each required signer whose sign-off is found and who has no row for their required version. Its output lists every row of this PR's signers whose `evidence_url` is still null, new or left over from an earlier run whose post failed, and it returns `recorded` when that list is not empty. The output is always present, `[]` with `none`.
  - `mark_cla_evidence` sets `evidence_url` from the posted comment on each listed row whose `evidence_url` is still null. A post that fails leaves the rows unmarked, so the next run lists them again.
  - `check_cla` computes `cla_status` from the PR's author, its commits, the exempt lists, the versions and the records. On the way it inserts the first-seen row of every commit it has not seen before.
  - Rows are insert-only apart from `evidence_url`, and a rewind never deletes them.
- **`format_template` with `each`.** `each` names a list in the bound data, as a value path ([Values and paths](#values-and-paths)) starting at a binding's name. The built-in renders the template once per element, with the element bound as `item` and its index as `index` beside the call's own bindings, and outputs the texts in element order, each tagged with its element's index, as its output `texts` of kind `texts`.
  - `item` and `index` are reserved under `with` on a call with `each`: binding either is a load error.
  - An `each` path that is missing, or that does not name a list, makes the call `failed`. An empty list gives an empty `texts`.
  - It is a format-time loop only: the pipeline language gains no fan-out and no collections.
- **`post_review`** posts one review at `pr.head.sha`, with the `report` text as its body. The report template lists every finding.
  - `lines`, when bound, is rendered with `each` over the `findings` artefact's `findings` list. Without it the review has no line comments.
  - Each text in `lines` becomes a line comment. Its position (`path`, `line`, `side`) is read in data from the finding at the text's index in the `findings` artefact (`findings[i]`), never from the text. An index with no finding makes `post_review` `failed`.
  - It posts a line comment only where that position is in the PR's diff at `pr.head.sha`. A finding outside the diff appears only in the report.
  - The event is `REQUEST_CHANGES` when an open finding's severity is at or above `pipeline.clear`, read at the base, and `COMMENT` otherwise, also with no findings; the outcome names the event. `APPROVE` cannot be expressed. Before a `COMMENT` review, the keeper dismisses its own earlier `REQUEST_CHANGES` reviews on the PR. `post_review` renders nothing.
- **`file_tickets`** files the children of the approved `decomposition` (a `decomposition_data` artefact) as tracker issues, as the keeper ([`crates/core/src/file_tickets.rs`](../../crates/core/src/file_tickets.rs)). It is built; its dispatch from a pipeline is planned with the job queue ([#753](https://github.com/mintswarm/mintswarm/issues/753)), and until then `mintswarm-server tool file-tickets` runs it for one parent.
  - Before any write it refuses a decomposition whose keys, sibling dependencies, external waits or `### <key>` sections do not hold, a parent that is neither a plan nor a design issue, and an approval record that is not the keeper's `decomposition approved` record binding the decomposition's sha256.
  - Each child is filed with its title, a body that opens with ``Child of #P, key `k`, after: …`` and the record's approval sentence and goes on with its `### <key>` section, its kind's issue type, and the trusted and component labels. It is linked as a sub-issue of the parent and blocked by its `depends_on` siblings and `external_waits` issues. A child with `existing` is filed as none, and its blocked-by links go on that issue.
  - It is idempotent: it finds the children an earlier round filed by their first body line, among the parent's sub-issues and the keeper's issues updated since the approval record, reading the keeper's listing up to three times, 5 s and 10 s apart, while a child is unaccounted for, since GitHub's listing lags behind a create. It files, links and edges only what is missing. Two issues for one key, or a found child whose type or labels differ, are refused for a person.
  - Its `tickets` output lists every child that has an issue, in decomposition order, whichever round filed it or when it is `existing`. It returns `done` when every child has its issue and links, and `partial` when a tracker write failed part-way, with what it did before; `partial: restart` runs it again.
- **`post_comment`** keeps its `body` and template bindings, and outputs the `comment_ref` it wrote.
  - Its `key` param adds the marker line `<!-- mintswarm: <key> -->` in code, never in a template. With a key, it edits the identity's existing comment that carries the marker on the subject, or posts one when there is none. An equal body writes nothing. Without a key, it posts as today.
  - Its identity is fixed in code: the bee on the factory's own subjects, and the keeper on a PR from a fork.
- **The marker guard.**
  - **Where it applies.** Only where untrusted text can reach a body: any text `format_template` produced, each text of an `each` list included, every keeper post on a PR from a fork, and the body a submit files for a ticket draft ([control-api.md](control-api.md#submitticket)), which may hold no marker line but the steer marker of its attribution line.
  - **What it refuses.** There, a posting built-in (`post_comment`, `post_review` or `set_check_run`) refuses, as `failed`, a body, line comment or summary text holding a line that opens `<!-- mintswarm:`, other than the marker the built-in adds itself. Fenced blocks are no exception.
  - **Where it does not apply.** Records, packages and steers that the factory posts on its own subjects carry their own marker lines and are not formatted from untrusted data, so `post_comment` posts them as today.
  - It is the backstop behind [escaping on entry](#escaping-and-printing).
- **`await_event`** waits inside the run until one of the external events its `events` param names holds for its PR, and ends with that event as its outcome. The language is planned with [#2409](https://github.com/mintswarm/mintswarm/issues/2409) and the call's planning with [#2411](https://github.com/mintswarm/mintswarm/issues/2411).
  - Its executor is `External`, as for an observed fact, with no worktree and no fixed state. The call is carried out as an event wait job that no one leases ([The engine's calls](job-queue.md#work-items-and-jobs)), and the invocation waits at it as `suspended` ([6.1](#61-actions-and-results)).
  - A bound `pr` must name the run's own PR. When `pr` is unbound, the call acts on the run's PR, as a built-in made for a PR does.
  - At planning, a run with no PR records the call `failed` with the cause `no_subject`, and a call naming an event that the PR's [event source](#event-sources) does not give records it `failed` with the cause `unsupported_event`. Its `on_status` routing applies to both (planned, [#2411](https://github.com/mintswarm/mintswarm/issues/2411)).
  - The loader refuses (planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)), in phase 4, `events` missing or empty (`no_events`), a name outside the catalogue (`unknown_event`), a name given twice (`duplicate_event`), an outcome-map key of the call site that the call's `events` does not name (`unnamed_event`), and a `timeout:` on the call site (`timeout_form`; [6.9](#69-timeouts-and-interpolation)).
  - Its known outcomes are the events it names ([6.1](#61-actions-and-results)). A named event that the call site does not route falls through to the next call site, which is the happy path.
  - `refusal` is present only on `checks_failed`, `conflict` and `changes_requested`, and absent on every other outcome ([6.5](#65-binding-and-definite-assignment)). It is the artefact that the refusal trigger's `{ provided: refusal }` gives for the same event ([6.8](#68-triggers)), so a mitigation reads it as a recovery pipeline does (planned, [#2414](https://github.com/mintswarm/mintswarm/issues/2414)).
  - When several named events hold in one read, the first in call-site order wins.

**Formatting and composition** (planned, [#1418](https://github.com/mintswarm/mintswarm/issues/1418)).

- **Rendering.** `format_template` renders under the rules of [Templates](#templates), which fix how values are read by path, escaping on entry, the `raw`, `prose` and `code` filters, missing values and purity. A render fault makes the call `failed`.
- **Iteration.** A template may loop over its data, and `each` renders one text per element. No posting built-in renders anything.
- **Composition.** A format-then-post pair is composed as a `sequence` action: `format_template`, then the posting built-in that takes `format_template:text`. A sequence's inputs are declared, so there is one sequence per reply, and the template is a load-time string param where one sequence serves two templates. Pipelines stay uncallable: a pipeline is a top-level sequence with a trigger, and no call site calls it.

```yaml
# planned (#1418)
post_cla_state:
  params: { template: { type: string }, check: { type: string } }
  inputs: { pr: pull_request, status: cla_status }
  impl:
    kind: sequence
    calls:
      - call: format_template
        params: { template: $param.template }
        with: { pr: $in.pr, status: $in.status }
      - call: post_comment
        params: { key: cla }
        with: { body: format_template:text }
      - call: set_check_run
        params: { name: mintswarm/cla, state: $param.check }
        with: { pr: $in.pr, summary: format_template:text }
```

A review is a report `format_template`, a line `format_template` with `each`, and `post_review`:

```yaml
# planned (#1418)
- call: format_template
  as: review_report
  params: { template: "@mintswarm/pipeline/templates/external-review.md" }
  with: { pr: { provided: pr }, review: review_external:findings }
- call: format_template
  as: review_lines
  params: { template: "@mintswarm/pipeline/templates/review-finding.md", each: review.findings }
  with: { pr: { provided: pr }, review: review_external:findings }
- call: post_review
  with: { pr: { provided: pr }, findings: review_external:findings, report: review_report:text, lines: review_lines:texts }
  outcome: { comment: [], request_changes: [] }
```

#### Event sources

**Status** (planned: the catalogue and its predicates with [#2409](https://github.com/mintswarm/mintswarm/issues/2409), the wake-ups and the reads with [#2413](https://github.com/mintswarm/mintswarm/issues/2413)). Nothing gives an external event yet.

An event source is the code-defined adapter of one tracker kind that gives external events for its subjects, closed in code as the built-in catalogue is. Each source has:

- **a tracker kind:** the host of the subject's code repository, `github` first, as the project record lists it ([projects.md](projects.md));
- **a subject kind:** a pull request;
- **its events:** the names it gives, from one closed catalogue of event names in `crates/domain/src/pipeline/`, beside the built-in signatures. A name means the same whatever source gives it;
- **its predicates:** for each event, a pure rule over the source's state snapshot of the subject and the event listener, in `crates/domain`;
- **its wake-ups:** the stored deliveries that make the plane read the subject's state again;
- **its reader:** the job that reads that state and ends the waits, `reconcile_pull` for GitHub ([Pull request reconciliation](item-dag.md#pull-request-reconciliation)).

The pipeline language names events, never sources. A new event name joins the closed catalogue in code, as a built-in does, and the loader takes it with no change to the language. A wait's subject is known only at run time, so a named event that the subject's source does not give is found when the call is planned (`unsupported_event`), never at load.

The GitHub source judges every state event at the PR's current head and base, as `reconcile_pull` reads them, never by a delivery's content. It judges review events against the listener's `known_reviews` ([The Postgres store](job-queue.md#the-postgres-store)).

| Event | Holds when | Woken by |
| --- | --- | --- |
| `checks_passed` | The keeper's check guard, guard 5 ([The keeper's merge](approvals.md#the-keepers-merge)), passes at the head: every `required_ci` name has a successful run, and every other counted run and suite succeeded | `check_suite` `completed`; `pull_request` `synchronize` |
| `checks_failed` | A counted run or suite at the head completed with a failing conclusion, counted as [6.8](#68-triggers) counts the keeper's part of `checks_failed` | Same |
| `conflict` | GitHub reports the PR not mergeable with `mergeable_state` `dirty` at the read head and base | `push` to the PR's base branch; `synchronize` |
| `mergeable` | GitHub reports the PR mergeable at the read head and base | Same |
| `approved` | A review with state `APPROVED` whose id is not in the listener's `known_reviews`, by an account that is not one of the factory's Apps | `pull_request_review` `submitted` |
| `changes_requested` | Likewise with `CHANGES_REQUESTED` | Same |
| `commented` | Likewise with `COMMENTED` | Same |
| `merged` | The PR is merged | `pull_request` `closed` |
| `closed` | The PR is closed without a merge | Same |

- **State, not edges.** A state event that already holds when the wait begins fires at once: a wait on `[checks_passed]` at a head whose checks have passed goes straight on. Review events are occurrences, so only a review the wait did not know counts.
- **Pending checks.** While the guard neither passes nor finds a failure, as when runs are in progress, neither checks event holds.
- **Failed runs are seen when their suite completes.** A completed `check_run` delivery carries neither `head_sha` nor `pull_requests`, so it wakes nothing. A failed run is seen when its suite completes, or at the next `synchronize` or sweep.
- **Mergeability not worked out.** GitHub computes mergeability lazily, and reports `mergeable` null, or a transient not-mergeable state just after the base moved. Neither `conflict` nor `mergeable` holds on null, nor on any `mergeable_state` other than `dirty` with `mergeable` false. `reconcile_pull` then reads again a few seconds apart, a bounded number of times, as the keeper's evaluation does, and then re-plans itself with a `not_before` and leaves the waits open.
- **Stale heads.** A suite or run for an older head never fires anything, since the guard reads the current head. A wait registered at one head and judged after the head moved is judged at the new head.
- **Trust.** An event carries no trust judgement. A pipeline that acts on who reviewed uses a human call, such as `approve_pr`, whose `who` checks the reviewer, and the keeper's merge judges its own guards. A wait's `approved` only moves the run on to such a call or to the merge.
- **The refusal artefact.** For `checks_failed`, `conflict` and `changes_requested`, the wait outputs the `refusal` artefact that the refusal trigger's `{ provided: refusal }` gives for the same event, so a mitigation reads it as a recovery pipeline does.
- **Refusal events.** `checks_failed`, `conflict` and `changes_requested` name the same states as the `pr` trigger's refusal events ([6.8](#68-triggers)), so a wait and a refusal trigger react to the same state, which a wait's precedence over the trigger relies on.

## Check runs of a call site

**Status** (planned, [#1616](https://github.com/mintswarm/mintswarm/issues/1616)). The `check` key, its template variables and its load rules are planned: nothing posts a check run for a call site and the loader checks none of these rules yet. The key's types already parse, in [`crates/domain/src/pipeline/check.rs`](../../crates/domain/src/pipeline/check.rs).

A call site may carry `check`, the keeper check run the engine posts on the PR for that call. Its keys, which refuse any other:

| Key | Required | Meaning |
| --- | --- | --- |
| `name` | yes | `mintswarm/<name>`, where `<name>` is a name ([Documents and names](#documents-and-names)) |
| `title` | yes | A file position: a template rendered to the one-line title |
| `summary` | no | A file position: a template rendered to the summary. When absent, the summary is the fixed line of the state |
| `conclusions` | yes | A map from the call's outcomes, and optionally `default`, to `success`, `failure`, `action_required`, `neutral` or `in_progress` |
| `from` | no | A call site of the same sequence. The check is posted only on invocations that a backward transfer from that site started: a `restart` it routed, or a person's `do_step` that ends its `exceeded` chain |
| `annotations` | no | An output of the called action, of kind `review_result`. Its findings with a path and a line become annotations |

```yaml
- call: review
  as: review_code
  check:
    name: mintswarm/review
    title: "@mintswarm/pipeline/templates/checks/review-title.md"
    summary: "@mintswarm/pipeline/templates/checks/review-summary.md"
    conclusions: { no_findings: success, change_request: failure }
    annotations: findings
```

The engine posts `in_progress` when the call's job starts, and the mapped conclusion when its outcome arrives. A mapping to `in_progress` leaves the check running for a later call site of the same name.

**Template variables.** The title and summary templates are rendered under the rules of [Templates](#templates), with [escaping on entry](#escaping-and-printing) and `missing: show` ([Missing values](#missing-values)). Their variables:

- `inputs` and `outputs`: the call's bound inputs and its outputs;
- `outcome` and `status`;
- `judged`: the commit the check sits on;
- `produced`: the commit the call's job made, undefined when it made none;
- `pushed`: the PR head that carried `produced` when the conclusion was posted.

There is no round variable, because counters are written and never read ([6.4](#64-loops-and-termination)).

**Load rules.** The loader refuses a `check` key that breaks one of these:

- **One name, one sequence.** A name belongs to one sequence definition. Several call sites of that sequence may carry it, and they then report one check in turn. Two sequences that carry one name are a load error naming both.
- **Not on a sequence callee.** A call site whose callee is a sequence carries no `check`, because a sequence has no job of its own whose start and commit the check could follow.
- **Not in a trigger's `limit` `exceeded` chain.** A call site there carries no `check`, because that chain runs outside any run ([6.8](#68-triggers)).
- **`conclusions`** covers every known outcome of the called action, by name or through `default`. An unknown outcome key is a load error, as in an outcome map.
- **`title` and `summary`** resolve as file positions and parse as templates.
- **`from`** names a call site of the same sequence, and this call site has a `rounds` entry with that `from`.
- **`annotations`** names an output of kind `review_result`.

## Load-time parameters

- **Declaration.** An action declares its load-time parameters under `params`, each as `{ type: string }` or `{ type: action, outputs: { <name>: <kind>, … } }`.
- **Values.** A call site gives values under `params`: a string, an action name, a `$setting.<path>` reference, at a built-in's threshold parameter an integer, or, at `await_event`'s `events` parameter, a list of event names (planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409); [Built-in actions](#built-in-actions)). Inside the action, `$param.<name>` stands for the value, and the loader substitutes every `$param.<name>` before any check.
- **The type check.**
  - A parameter of `type: string` takes only a scalar string, or a `$setting.<path>` it carries on into call-site arguments only. A `$setting` given to a parameter that reaches a `who`, a placeholder or a `with` binding, directly or by being passed on to another action's parameter that does, is a `param_form` error in phase 3, and so is one given to a `type: action` parameter.
  - A parameter of `type: action` takes a name that resolves to an action whose outputs include every declared output with its kind.
  - A `$param.<name>` of `type: action` may appear only as a built-in's action-valued argument.
  - Every call-site value is a string, built-in calls included, except an integer at a built-in's threshold parameter and a list of event names at `await_event`'s `events` parameter (planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)). A namespace action's `type: action` parameter takes only a literal action name, never a `$param.<name>`.
- **Undeclared parameters.** A value given for a parameter the called action does not declare, a `$param.<name>` its action does not declare, and any `$param.<name>` in a pipeline are load errors.
- **Expansion.** After substitution, the loader expands each pipeline into its call-path table: one row per call site of the pipeline's call list and, through each sequence it calls, of that sequence's call list, keyed by absolute call path and holding the called action with its call site's values substituted. The calls in a call site's chains are expanded with it, at any depth. Such a call may call the site's action again, as `{ call: a, outcome: { again: [{ call: a, as: retry }] } }` does, and is loaded in full at its own path (`p/a/retry`), with the calls of its own chains, because the chain belongs to the definition that holds the site, not to the action. Only a call through which an action's own definition leads back to that action is cut; phase 6 refuses those definitions (`invocation_cycle`), so no compiled program holds a cut call.
- **Expansion limits.** One load expands at most 2,000 calls, counted over all its pipelines: every call of the call-path table and of the chains held with it, built-in calls and the calls of a trigger's `limit.exceeded` chain included. The 2,001st is `too_many_calls`. A call nests at most 24 calls deep below its pipeline, a call of a sequence's call list or of a chain counting as one level each; the 25th level is `nested_too_deep`. Each error names the call where the limit is passed, and the expansion stops there.

A string parameter: `approve` declares `action`, and each call site names the tracker action it waits on.

```yaml
approve:
  params: { action: { type: string } }
  impl:
    kind: human
    who: { action: $param.action }
    prompt: "This waits for your approval: {$in.subject}"
  before:
    - call: assign
      params: { reason: $param.action }
```

A call site gives the value:

```yaml
- call: approve
  as: approve_plan
  params: { action: approve_plan }
```

An action-valued parameter, passed on to a built-in:

```yaml
gated_plan:
  params: { assessment: { type: action, outputs: { verdict: verdict } } }
  inputs: { plan: plan }
  impl:
    kind: sequence
    calls:
      - call: check_verdict
        params: { assessment: $param.assessment }
        with: { issue: { provided: issue }, plan: $in.plan }
```

`check_verdict` is called with its assessment under `params` and the assessment's own input bindings under a flat `with`, which is checked against that action's inputs. No nested `inputs` key is used:

```yaml
- call: check_verdict
  params: { assessment: assess_plan }
  with:
    issue: { provided: issue }
    analysis: $in.analysis
    plan: write_plan:plan
    floor: plan_floor:record
```

`check_verdict` takes its approval mode and threshold as the call-site arguments `mode` and `threshold`, both optional. It reads no settings keyed by its call path: what it reads is what its arguments give. Each argument is a literal or a `$setting.<path>` reference:

- **A literal.** `mode` is one of `human`, `shadow`, `judged` and `dangerously-auto`. `threshold` is an integer from 0 to 100, written as an integer or as a string of digits, the form a `$param` carries.
- **A reference.** `$setting.<path>` names a path in the factory settings, `settings.yaml`. The path is one or more `.`-separated mapping keys, each of ASCII letters, digits, `_` and `-`, with no list index, so `$setting.pipeline.landing.mode` names `pipeline.landing.mode`. The value read through the path must be of the argument's type: a mode name for `mode`, and for `threshold` an integer from 0 to 100, never a string of digits. The loader checks the path and the value against the settings it is given, and the pin resolves them against the pinned settings commit.

The settings' `approval` family holds approval knobs for these references. A knob is a name the project chooses under the pipeline name rule, not a call path, a stage or a job kind, and holds exactly a `mode` and a `threshold`. Several call sites may share one knob:

```yaml
# settings.yaml
approval:
  plan: { mode: judged, threshold: 80 }
```

```yaml
- call: check_verdict
  params:
    assessment: assess_plan
    mode: $setting.approval.plan.mode
    threshold: $setting.approval.plan.threshold
```

### The outcomes of `check_verdict`

`check_verdict` ends with one of three outcomes. The pure rule in [`crates/rules/src/check_verdict.rs`](../../crates/rules/src/check_verdict.rs) decides which; the job that calls it is planned ([#1249](https://github.com/mintswarm/mintswarm/issues/1249)).

- **`above_threshold`:** the verdict approves, and the work goes on without a person.
- **`below_threshold`:** the verdict does not approve, and a person decides.
- **`unsafe`:** the judge's safety verdict found the work unsafe, so it goes back to the stage that made it ([6.4](#64-loops-and-termination)).

The approval mode comes first:

| Mode | Judge | Outcome |
| --- | --- | --- |
| `human` | not run | `below_threshold` |
| `shadow` | run and recorded | `below_threshold` |
| `judged` | run | by the order below |
| `dangerously-auto` | not run, so no verdict can be missing | `above_threshold` |
| no mode given | not run | `below_threshold` |

In `judged` mode the first line that holds decides:

| Order | Condition | Outcome |
| --- | --- | --- |
| 1 | The verdict is missing or unusable, or is on another revision, or the revision being decided is not known | `below_threshold` |
| 2 | Any safety verdict is `unsafe` | `unsafe` |
| 3 | The band is `blocked`, whatever the threshold | `below_threshold` |
| 4 | A hard trigger is listed that the policy does not waive | `below_threshold` |
| 5 | The confidence is below the threshold, or there is no threshold | `below_threshold` |
| 6 | The subjects that need a safe verdict are not known, or one of them, or a listed waived trigger, has no safe verdict | `below_threshold` |
| 7 | None of the above | `above_threshold` |

An unsafe verdict therefore goes back to the maker even beside a low confidence or an unwaived hard trigger. The revised work is judged again, and they count then.

**A missing verdict never approves.** There are two cases:

- **The assessment fails.** It has spent its retries, or is refused, and gives no verdict. The call ends with the status `failed`, not with an outcome, and its own job does not run ([How a plan meets the queue](pipeline-engine.md#how-a-plan-meets-the-queue)). The pipeline pack catches `failed` nowhere on this path, so it goes to the engine's escalation, `escalate_uncaught`, which `engine::step` calls ([How a run ends](pipeline-engine.md#how-a-run-ends); planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)).
- **The call's own job runs without a usable verdict.** The rule gives `below_threshold`. This covers a verdict that is absent, does not read, is on another revision or is unusable. Any other absent input, such as the mode or the threshold, gives the same.

**A verdict is unusable** when a safety verdict has no subject or no reason, or when the envelope breaks one of these rules, which the approval paths check too:

- the confidence is at most 100 and within its band's range;
- the reason is not blank, and no hard trigger is repeated;
- there are at most ten doubts, each with its statement, consequence and resolution;
- `likely-safe` has at least one doubt, and `safe` has none.

**The subjects that need a safe verdict** are the protected paths (`pipeline.landing.protected_paths`) that the judged revision touches, a plan's gate changes (each `gate_changes` entry of its footprint, and each file it declares that is the config or that a gate command names), and the waived hard triggers that its judge lists. A decomposition touches no path, so only its listed waived triggers need one. How the call gets the protected paths, the gate changes and the waived triggers is planned ([#1249](https://github.com/mintswarm/mintswarm/issues/1249)). Until it knows them, a `judged` call never approves.

## Interpolation

- **Placeholder.** A placeholder is `{<reference>}`, where the reference is an artefact reference, `$in.<name>` or `$param.<name>`. A `$param.<name>` placeholder is substituted at load time. `{{` and `}}` write literal braces.
- **Where.** Placeholders are read in three places only, and a placeholder anywhere else is refused:
  - agent instructions and artefact templates;
  - a human action's `prompt`, where `$in.<name>` names the action's own inputs;
  - a **template binding**, `{ template: "<text>" }`, in an input-binding position under `with`.

  The template files of `format_template` are not among them: they are rendered under the rules of [Templates](#templates), as [References](#references) says (planned).
- **Template bindings.** A template binding gives the input a composed text. Only an input of kind `any` accepts one, such as the `body` of `post_comment` and of `open_draft_pr`. Each placeholder in it counts as a binding for definite assignment. A plain artefact binding such as `with: { body: write_code:handoff }` stays the way to pass one artefact whole.
- **Quoting.** A template value is quoted or written as a block scalar, because YAML reads a plain `{` as a flow mapping.
- **Rendering** substitutes an artefact's rendered prose body, never its frontmatter: interpolation renders the prose, and frontmatter stays data. A data-only built-in kind renders as its canonical human form, which code fixes per kind. Template bindings render prose and never frontmatter, and the formatting built-in `format_template` ([Built-in actions](#built-in-actions)) is the one place that reads artefact data by path, in Jinja's path form ([Templates](#templates); planned).

```yaml
- call: post_comment
  with: { body: { template: "Ready for approval: {$in.package}" } }
```

## Templates

**Status** (planned). The rendering rules are implemented in `mintswarm_rules::template` (`crates/rules/src/template.rs`), `each` rendering included, and [the render tool](#the-render-tool) is built on them. Their users are planned: the formatting built-in `format_template` ([#1441](https://github.com/mintswarm/mintswarm/issues/1441)), and the checker's template parsing, overrides and document-set rule ([#1448](https://github.com/mintswarm/mintswarm/issues/1448)). The design is in [#1419](https://github.com/mintswarm/mintswarm/issues/1419).

A template turns a data artefact into text a person reads: the agents fill in the data, and the template writes the prose. The first users are the replies of [#1418](https://github.com/mintswarm/mintswarm/issues/1418); findings, doubts and other reports follow.

### Engine and syntax

- **Engine.** Templates are rendered by `minijinja` 3.1, the workspace dependency `minijinja = { version = "3.1", features = ["fuel", "loop_controls"] }`, with its default features on. Its dependency judgement is in [the review of PR #1455](https://github.com/mintswarm/mintswarm/pull/1455#pullrequestreview-6227739691).
- **Syntax.** Any template `minijinja` accepts is valid, `set`, macros, recursive loops, keyword arguments, includes, imports and `extends` included. Nothing is analysed at load beyond parsing.
- **Whitespace.** `trim_blocks`, `lstrip_blocks` and `keep_trailing_newline` are on: a block tag on its own line leaves no line behind, and a template's final line break is kept. CRLF line endings are normalised to LF at load.
- **Purity.** Rendering reads no file, environment, clock or network, and the same set and inputs give the same bytes.

### Values and paths

- **Named inputs.** Each name a `format_template` call binds under `with` is a top-level variable of the template. With `each`, the element is bound as `item` and its index as `index` beside them ([Built-in actions](#built-in-actions)). A provided value, such as `{ provided: pr }`, is bound and converted like any other input.
- **Artefacts.** An artefact input reads as its frontmatter fields, and its prose body only through the `prose` filter ([Filters](#filters)).
- **Template paths.** A template reads inside a value in the engine's own forms: `x.field`, `x[0]` and `x["key"]`.
- **Binding paths.** A binding may narrow its input with `path:`, spelled as [References](#references) gives it. A value path is a head, which is an identifier, `[n]`, `["key"]` or `['key']`, followed by `.identifier`, `[n]` or quoted-key steps. Inside a quoted key, `\` stands only before the enclosing quote or before `\`. The path:
  - is parsed at load for its form only, and a path that does not parse is a load error naming the binding;
  - resolves on the raw data, before escaping, and a null at its end is present;
  - narrows an artefact to plain data inside its fields, without its prose body.

  ```yaml
  - call: format_template
    params: { template: "@mintswarm/pipeline/templates/findings-summary.md" }
    with:
      findings: { ref: review_external:findings, path: findings }
      login: { provided: pr, path: author.login }
  ```

- **Escaped keys.** Map keys are escaped on entry, and binding paths resolve before escaping, so a key holding an escaped character is written raw in a binding, `["a@b"]`, and escaped in a template, `x["a&#64;b"]`. A template can also reach it through `x | items`, with `k | raw` for the key itself.
- **A binding path that misses** follows [Missing values](#missing-values).

### Escaping and printing

Every data string and map key is escaped once, as it enters the render, with a fixed table of numeric entities:

| Character | Entity | Why |
| --- | --- | --- |
| `&` | `&#38;` | It opens an entity. |
| `<` | `&#60;` | It opens markup, a comment and a marker line `<!-- mintswarm:`. |
| `>` | `&#62;` | It closes markup, and opens a blockquote at the start of a line. |
| `"` | `&#34;` | It ends a double-quoted attribute. |
| `'` | `&#39;` | It ends a single-quoted attribute. |
| `` ` `` | `&#96;` | It opens a code span or a fence. |
| `@` | `&#64;` | It opens a mention. Every `@` is escaped. |
| `\|` | `&#124;` | It splits a table cell. |

- **What is escaped.** Strings and map keys at every depth. Numbers, booleans and null are kept. Maps are rebuilt sorted by key, and template text is never changed.
- **How entities show.** Markdown and HTML show an entity as its character outside code, and as the entity itself inside a code span or a fenced block, so values are shown as code through `code` ([Filters](#filters)).
- **Mentions.** A login holds no character of the table, so `@{{ pr.author.login }}` writes a mention from the template's own `@`, and no value's `@` ever does.
- **Computed values** keep the entities: a filter, `~` or `set` works on the escaped text.
- **Printing.** The formatter prints values as they are, and ignores the engine's safe mark.
  - A string prints as it is. Any other scalar prints as the engine displays it, so null prints `None`, and booleans `True` and `False`.
  - An array, a dictionary or an artefact printed whole prints as compact JSON with sorted keys, written from the decoded strings and escaped once, with `null`, `true` and `false` inside it. An undefined element of it follows [Missing values](#missing-values).
  - An artefact prints its fields only, never its prose body.

### Filters

- **`raw`** undoes the escaping. Of a string, it decodes exactly the table's entities, and keeps every other entity as it is. Of an array, a dictionary or an artefact, it gives the compact JSON unescaped. Any other scalar passes through unchanged.
- **`prose`** gives an artefact's prose body, escaped. Any other defined value is an `engine` fault.
- **`code`** and **`code(lang)`** write a value in a fenced block, its text as `raw` gives it:
  - a line break, then a fence one backtick longer than the longest backtick run in the text and at least three long, followed by the language as the info string;
  - the text, with one trailing line break dropped;
  - the closing fence and a line break.

  The language is used as it reaches the filter. A language from data stays escaped, so it holds no backtick that could stop the line from opening a fence, and its line breaks become spaces. A null language writes no info string. A missing language writes none under `show`, and is `missing_value` under `fail`. More than one argument is an `engine` fault.
- **Everything else** of `minijinja`, its other filters, tests and statements, is available unchanged.

### Authoring rules

A template is valid target-format text, and keeping it so is its author's concern:

- write valid target-format text, Markdown or HTML;
- quote attributes;
- write no `<`, `&` or `@` directly before a value that is not a login;
- use `raw` only where the value stays literal;
- show untrusted code only through `| code`, at the start of a line outside list items, blockquotes and the open HTML blocks `<pre>`, `<script>`, `<style>`, `<textarea>` and comments;
- never put a raw untrusted value in an inline code span;
- write an inline `if` with its `else`, as `{{ x if c else "" }}` ([Missing values](#missing-values));
- map null and booleans to target text explicitly, because they print as `None`, `True` and `False`;
- under `fail`, handle an optional value with `is defined` or `default`.

The marker guard of [Built-in actions](#built-in-actions) is the backstop when a template breaks them.

### Missing values

`format_template` takes the optional load-time param `missing`, `show` or `fail`, and `show` by default. [The render tool](#the-render-tool)'s `--strict` renders with `fail`.

- **Under `show`:**
  - a missing value printed directly, or through `raw`, `prose` or `code`, prints `[undefined]`, and `code` then writes no fence;
  - `minijinja`'s own filters, `~` and loops take it as empty: they give empty text, a false test or an empty loop;
  - an undefined element of an array or a dictionary printed whole is `null`;
  - a binding path that misses binds its name as undefined.
- **Under `fail`:**
  - printing a missing value, iterating it, reading an attribute of it, testing it in an `if`, or passing it to a filter that coerces it, `raw`, `prose` and `code` included, is `missing_value`;
  - so is an undefined element of an array or a dictionary printed whole;
  - `is defined`, `is undefined` and `default` still work, so a template can handle an optional value;
  - a binding path that misses fails with `missing_value` before the template runs, naming the input and its path.
- **An inline `if` with no `else`** whose test is false gives a value the engine cannot tell from a missing one. It prints `[undefined]` under `show` and nothing under `fail`.

### Limits and faults

- **Fuel.** A render may spend 1,000,000 units of the engine's fuel, and running out is `budget`.
- **Recursion.** The engine's recursion limit is 500 levels, through includes, macros and recursive loops, and exceeding it is `engine`.
- **Length.** A rendered text holds at most 65,279 characters, GitHub's comment limit of 65,535 less 256 kept for the marker line, and a longer one is `too_long`. Each text of an `each` list is limited on its own, and a list whose index passes `u32::MAX` is `too_long`.
- **Render faults** are classed by the innermost engine error, as `missing_value`, `template_not_found`, `budget`, `too_long` or `engine`. A fault names its class, the innermost template and its line, and, for a binding path, the input and its path. Its text never quotes the data. An `each` path that misses or names no list is `missing_value` in both missing modes, naming the `each` path, and an input named `item` or `index` beside `each` is `engine`, naming the input. A render fault makes the `format_template` call `failed`.
- **Load faults** are a file or an override that does not parse, named with its line, and an override of an unknown target ([Location, includes and overrides](#location-includes-and-overrides)). A load reports every fault it finds, and each is a load error.

### Location, includes and overrides

- **The pipeline pack directory.** A pipeline pack directory holds each file of a pipeline pack at `<dir>/<owner>/<pack>/<path>`, and that file is referenced as `@<owner>/<pack>/<path>` ([References](#references)).
- **Where templates live.** A pipeline pack's templates live under its `templates/`, and a project's own under `pipelines/templates/` of its definitions location, which is `.mintswarm/pipelines/templates/` in this repository. Partials and macro libraries share the tree, and example data may sit beside a template as `templates/<name>.example.<ext>`.
- **File positions.** A template is named in `format_template`'s `params.template`, a file position, and its syntax follows [References](#references), in its paragraph "Which syntax a file uses". These templates join the compiled program's manifest with [#1441](https://github.com/mintswarm/mintswarm/issues/1441).
- **Includes.** The set is keyed by full reference: a pipeline pack file by its pack reference, and a project file by its local reference. A name that an include, an import or `extends` writes resolves this way:
  - a name starting with `@` is a full reference;
  - any other name is the path inside the pipeline pack, for a pipeline pack file or an override of one;
  - in a project file, it is the local reference;
  - a name the set does not hold is `template_not_found`.
- **Overrides.** A project file at `pipelines/overrides/<owner>/<pack>/<path>` replaces `@<owner>/<pack>/<path>` everywhere: in renders, includes, imports and `extends`. An override whose target no imported pipeline pack holds is a load error. An override is only parsed, like any template.
- **Pins.** Pipeline pack templates are pinned with their pipeline pack. Overrides and local templates are read at the work item's definitions pin ([Pins](projects.md#pins)).

### The render tool

`tool template render` renders one template over example data and prints the text, or with `--each` the `texts` kind. It is an authoring aid, not a gate:

```text
mintswarm-runner tool template render --definitions <dir> [--packs <dir>]… --template <ref> --with <name>=<file>… [--path <name>=<path>]… [--each <path>] [--strict]
```

- **The set.** The tool reads `pipelines/templates/` and `pipelines/overrides/` of the definitions directory, and each pipeline pack directory `--packs` names. In a pipeline pack, and in an override, only files under a `templates` directory are templates. Example data and hidden files are left out.
- **The inputs.** `--template` is a full reference. Each `--with` binds the file it names: a `.md` file binds as an artefact, its frontmatter the data and its body the prose, and a `.yaml`, `.yml` or `.json` file as plain data. Each `--path` narrows the input of its name, as a binding's `path:` does.
- **Missing values.** `--strict` renders with `missing: fail`.
- **Each.** `--each` renders as `format_template`'s `each` does, and prints the `texts` kind as compact JSON and one line break. `item` and `index` cannot be `--with` names beside it (exit 2), and an `--each` path that misses or names no list is a render fault (exit 1) in both missing modes.
- **The output.** The rendered text goes to stdout with exit 0. A load or render fault is written to stderr with exit 1, followed by the engine's own message for a load fault, and for a render fault under `--strict`. These are written to stderr with exit 2, and nothing goes to stdout:
  - a missing, repeated or unknown argument;
  - a `--path` that does not parse, or that names no `--with` input;
  - an `--each` that does not parse, or a `--with` named `item` or `index` beside it;
  - a `--template` the set does not hold;
  - an input of another extension, an input whose frontmatter, YAML or JSON does not parse, and an input or template file that cannot be read or is not UTF-8;
  - a definitions or pipeline pack directory that is missing or cannot be read;
  - a template that two pipeline pack directories both give.

## Durations

A duration is a positive decimal integer without a leading zero, followed by `m` (minutes), `h` (hours) or `d` (days) and nothing else: `30m`, `4h`, `2d`.

## Exit codes

A `command` action maps exit codes to outcomes under `exit_codes`:

```yaml
exit_codes: { 0: pass, 1: fail }
```

The YAML reader yields each key as a string. A key is valid only as a decimal integer from 0 to 255, without a sign or a leading zero. An exit code that is not listed gives the status `failed`.

## Lifecycle state

- **Where.** `state: <value>` sits on an action, and on a sequence for its call sites.
- **Values.** It takes only the six work states: `planning`, `awaiting approval`, `implementing`, `in review`, `awaiting merge` and `escalated`.
- **Derived states.** `none`, `queued`, `blocked` and `done` come from the queue's derived predicates and the run's end, and a definition that declares one is refused.
- **Resolution.** Every non-sequence action resolves to one state:
  - the action's own `state` wins; a built-in's fixed state, such as `merge` as `awaiting merge` and `await_children` as `implementing`, and a human action's default of `awaiting approval` count as its own;
  - otherwise the state of the nearest enclosing sequence that declares one applies, walking outward up to the pipeline's own `state`;
  - a sequence's own chains (its hooks, its outcome and status maps and its `rewind`) take the state around its call, not its own, which is for its call sites;
  - an action that resolves to none is refused at its call path (`no_state`).
- **Storage.** The compiled program stores the state per call path.

```yaml
implement_stage:
  state: implementing            # its agent and `command` call sites show implementing
  impl:
    kind: sequence
    calls:
      - call: write_code
      # …
review_cap:
  state: escalated
  impl: { kind: human, who: { action: approve_pr }, prompt: "Open findings: {$in.findings}" }
```

## Semantics

The rules below are normative for the types, the loader and the engine.

### 6.1 Actions and results

- An action has:
  - a name;
  - an action kind, with its kind-specific fields in `impl`, a human action's optional `approves` among them ([Action kinds](#action-kinds));
  - `inputs`: each a name mapped to a kind, a kind list, or `{ kind, optional }`;
  - `outputs`: each a name mapped to a kind, or `{ kind, optional }` or `{ kind, required_when: <input> }`;
  - `outcomes`: names beyond its own routing keys;
  - optionally `evidence: { subject, pass }`: the input or provider its result judges, and the outcomes that make that result review evidence ([6.6](#66-passes-revisions-and-evidence));
  - `before` and `after` hooks, an outcome map, `on_status` and `rewind`.
- **Load-time parameters** (`params`) are strings, or actions for built-ins only, or an event list for `await_event` (planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)): an action-valued parameter ends only in a built-in's argument. A built-in's mode or threshold argument may also be a `$setting.<path>` reference, and a threshold an integer ([Load-time parameters](#load-time-parameters)). They are distinct from inputs, which are artefacts.
- **Known outcomes** are the action's own outcome-map keys plus its declared `outcomes`, and for a `command` the outcomes of its `exit_codes`.
  - An action that has none of these has only `done`.
  - `default` is a reserved routing key, never an outcome.
  - A sequence's outcomes are derived from its reachable `exit`s, plus `done`. Phase 4 ([The `check` tool](#the-check-tool)) collects every `exit` written in the chains of its call sites, and in the chains of the calls in those chains, without descending into a nested sequence's own call list; reachability is phase 8's.
  - A built-in's outcomes are its signature's, and an `await_event` call's are the events it names; the others cannot occur (planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)).
- **Every invocation returns a result:**
  - a `status`: `complete`, `failed`, `suspended` or `cannot_proceed`;
  - an `outcome`, meaningful only when the status is `complete`;
  - its artefacts.
- A runtime outcome outside the known set is a protocol error and becomes `failed`.
- `suspended` is a pause while the invocation waits for a person's answer, for children, or for an external event (the last planned, [#2411](https://github.com/mintswarm/mintswarm/issues/2411)). It is never caught, and the same invocation resumes afterwards.
- `failed` reaches `on_status` only after the engine's retries are spent (`ATTEMPT_CAP`).

### 6.2 Routing

- **An outcome map is a switch.** For an outcome `o`, the engine takes the first of these that exists:
  1. the call site's entry for `o`;
  2. the action's entry for `o`;
  3. the call site's `default`;
  4. the action's `default`.

  If none exists, the run falls through to the next call site. A call-site entry replaces the action's entry whole, and `[]` falls through explicitly.
- **An entry is a chain** of:
  - calls, each a call site with its own routing;
  - state actions (`reset`), which are conditional on the chain's transfer ([6.4](#64-loops-and-termination));
  - at most one control expression, last. The loader refuses a control expression before a chain's last entry (`control_not_last`).
- **An action's own map** may call actions, and may use `skip` and `stop`. `restart`, `skip_to` and `exit` appear only on call sites, and the loader refuses them in an action's own chains at any depth (`positional_in_action`). The loader refuses unknown outcome keys.
- **Positions.** A chain written on the call site at index `i` of a call list (its `outcome`, `on_status`, hooks and `timeouts`) has its root at `i`. A `rounds` entry's `exceeded` chain has its root at its `from`. The chains of a call site written in a chain inherit its root, at any depth. An action's own chains and a trigger's limit chain, and every chain below them, have no call list.
  - A `restart` or `skip_to` target, a `rounds` entry's `from`, and a `reset`'s `call` and `rounds` each name a call site of the call list that holds the root (`unknown_position`).
  - A `restart` goes backwards, to the root or a call site before it; a `skip_to` goes strictly forwards (`wrong_direction`).
  - Where a chain has no call list, positions are not checked; below a root that does not resolve, only the unknown `from` is reported.
- **Exhaustive sequence outcomes.** Every call site of a sequence routes each of the sequence's outcomes other than `done`, by the switch above: a call-site or action `default` routes it, and `[]` acknowledges it explicitly. The loader refuses an outcome left unrouted at its call path (`unrouted_outcome`).
- **Hook order:**
  1. the call site's `before`;
  2. the action's `before`;
  3. the action kind's execution;
  4. the action's `after`;
  5. the call site's `after`;
  6. outcome dispatch.

  A hook's failure is a status of the call site.
- **`on_status`** catches `failed` and `cannot_proceed`, and is merged like an outcome map.
  - It is fail-closed: a handler that does not end in a control expression passes the status up.
  - An uncaught status propagates to the enclosing call site. At the root it ends the run as `[escalate, stop]` would: the engine raises an escalation, which receives every resource of the run and of the work item, nothing is rewound, and the run ends as `failed` ([6.7](#67-effects-scopes-and-rewind); planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)).

```yaml
- call: write_plan
  on_status: { cannot_proceed: [{ exit: cannot_plan }] }
  after:
    - call: publish
      with: { artefact: write_plan:plan }
```

### 6.3 Control expressions

| Expression | Effect at the root of its chain | Where legal |
| --- | --- | --- |
| `do_step` | run the guarded call once more, applying the held resets of the issuing chain ([6.4](#64-loops-and-termination)) | only as an outcome of a human action reached from an `exceeded` chain |
| `skip` | in an ordinary chain, skip the root call, whose outputs are absent; in an `exceeded` chain, accept the loop ([6.4](#64-loops-and-termination)) | anywhere |
| `{ skip_to: <call> }` | jump forwards within the same sequence | call sites |
| `{ restart: <call> }` | jump backwards within the same sequence | call sites; needs a `rounds` entry |
| `{ exit: <outcome> }` | leave the sequence with the outcome, which the parent call site routes | call sites |
| `stop` | end the pipeline run and the work item's work ([6.7](#67-effects-scopes-and-rewind)) | anywhere |
| `rematch` | evaluate the triggers again ([6.8](#68-triggers)) | anywhere |

- A control expression unwinds to the root of its chain and acts at that position.
  - In an ordinary chain, the root is the call site whose routing started the chain.
  - In an `exceeded` chain, including the chains of human calls made from it, the root is the call site that issued the guarded transfer, not the guarded call ([6.4](#64-loops-and-termination)).
- `{ reset: { call, rounds } }` is a state action, not a control expression. It zeroes one counter, and takes effect only as [6.4](#64-loops-and-termination) states. The loader refuses a `reset` in a chain whose last entry is not a `restart`, or that has no call list (`misplaced_reset`).
- **The `do_step` check** is per call site (`misplaced_do_step`):
  - Where it is written, `do_step` is legal only as an entry of an outcome chain, under an outcome or `default`, of a call site that calls a human action, or of a human action's own map. `on_status`, hooks, timeouts, `rewind`, an `exceeded` chain written directly and any other action's map refuse it.
  - At each call path, a human call whose resolved outcome routing holds `do_step`, from the call site, the action or either `default`, must be reached from an `exceeded` chain: in one, or below one through the chains of call sites, built-in calls included, and the own chains of the called actions.
  - A held sequence's call list is a frame of its own, so a human call there is not reached from the `exceeded` chain that called the sequence.
  - A human action that nothing calls has no call site at which its `do_step` could act, so its own map is not refused.
- A `restart` that would cross an irreversible effect ([6.7](#67-effects-scopes-and-rewind)) is refused (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)).
  - The refusal becomes the status `failed` on the call whose routing issued the restart.
  - That call's `on_status` handles it, unless that call has already failed. The status then goes on as one it does not catch: for a hook to the call site of the hook, for any other call out of its call list, and at the root to the engine's escalation.
  - When the `restart` ended an `exceeded` chain, the status leaves that chain instead, and with it the call list that holds the chain's root, also when a hook issued the transfer.
  - A refused `restart` raises no counter, applies no reset and leaves the hold in place until its status leaves the call list ([pipeline-engine.md](pipeline-engine.md#where-a-refused-restarts-status-goes)).
- **Rematch.** A `rematch` abandons every frame of the run, ends the run with the outcome `rematched`, pins again and matches the triggers again. A match on any pipeline in the run's lineage escalates. The ended run's artefacts are available as `{ provided: previous_run }`.

### 6.4 Loops and termination

- **`rounds`** sits on the restarted call site. It has one entry per restarting call site, each with `from`, `max` and `exceeded`.
- **Counters** are keyed by (guarded call, `from`) within a frame, and start at zero.
- **Resets are conditional on their chain's transfer.** The resets of a routing chain that ends in a backward transfer are held until the guard decides that transfer.
  - When the transfer goes ahead, they apply before the consumed counter is raised.
  - When the transfer is cancelled, they stay held with the `exceeded` chain's invocation, stored with the frame. They do not apply.
  - When that `exceeded` chain ends in a person's `do_step`, the held resets apply, because a person issued the step.
  - When the chain ends in any other way (`skip`, `exit`, `stop`, a `restart` of another call, or a status that leaves the chain), the held resets are dropped.
  - The hold can outlast a human wait of days, so it lives in Postgres with the frame, not in the engine's memory, and survives an engine restart.
  - The hold is the frame's `held_resets` ([The Postgres store](job-queue.md#the-postgres-store)): the issuing chain's resets as (guarded call, `from`) counter keys, with the issuing call site and the `exceeded` chain invocation they belong to. A frame runs at most one `exceeded` chain at a time, so it holds at most one hold. `do_step` applies it, and the chain's end, in any way, clears it.
- **The guard** runs when a guarded backward transfer from `from` arrives at the guarded call:
  1. If the counter equals `max`, the transfer is cancelled. The issuing chain's resets are held, as above, and the `exceeded` chain runs instead of the call. The chain ends in a control expression.
  2. Otherwise, the issuing chain's resets apply, the counter is raised by one, and the call runs.

  `max` is therefore the number of restarts allowed from that `from`. The guarded call runs at most `max + 1` times per frame for that loop. The first entry into the call is not a transfer and is not counted.
- **The `exceeded` chain** has the issuing call site (`from`) as its root. It never re-enters the loop without a counter change, except by a person's `do_step`. Its endings:
  - **`skip` accepts the loop.** Control resumes at the call site after `from`. The pass is not raised, no counter changes, the held resets are dropped, and the loop's latest revisions stay current.
  - **`do_step`** is legal only as a person's choice. It applies the held resets and runs the guarded call once more. It raises the pass, with the guarded call as the target, and raises no counter.
  - **`{ restart: <call> }`** must target another call, under its own `rounds` entry, whose counter it consumes; a `restart` of the guarded call itself is refused. The held resets are dropped. Resets written inside the `exceeded` chain are conditional on its own transfer, like any chain's.
  - **A refused `restart`,** one that would cross a committed merge ([6.3](#63-control-expressions)), ends the chain with the status `failed`, which leaves the chain and the frame's call list. The held resets are dropped (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)).
  - **`exit` and `stop`** leave the frame, and the held resets are dropped. `rematch` leaves the frame too, and a fall-through is a forward move, like `skip`.
  - **The `exceeded` transfers form a graph** over the counters of a call list: an edge runs from a counter to the counter consumed by each guarded `restart` written in its `exceeded` chain, at any depth through the chains of the calls made there. The loader refuses a cycle in it (`exceeded_reentry`). A self-edge is a `restart` of the guarded call from its own `exceeded` chain; a longer cycle is a ring of `exceeded` chains, each restarting the next exhausted loop, which would never end without a person. An inner loop's `exceeded` chain that restarts an outer loop is legal.
- **Every backward transfer needs a matching `rounds` entry**, whether it comes from an outcome map, `on_status`, a hook, a timeout chain or an `exceeded` chain: the `restart` target needs a `rounds` entry whose `from` is the chain's root. The loader refuses an unguarded backward transfer (`unguarded_transfer`). It consumes no counter, so it gives no follow-on error, such as a rank check of its chain's resets.
- **Counters are frame-local.**
  - Each entry into a sequence starts its counters at zero.
  - Inside a frame, only a guarded transfer that goes ahead raises a counter, and only a reset that applies zeroes one.
  - Counters are written, never read: no arithmetic and no variables.
- **Rank.** Within a frame, counters are totally ordered:
  1. A counter whose guarded call comes earlier in the sequence ranks higher, because its loop encloses more of the sequence.
  2. Between two counters on the same guarded call, the one whose `from` comes later in the sequence ranks higher, because its loop encloses the other.
- **Resets** are legal only in a chain that ends in a backward transfer whose consumed counter ranks strictly above every counter the chain resets (`reset_rank`). This strict-rank check is the refusal of a cycle in the reset graph, since a strict total order admits no cycle. A `reset` that names no counter of the call list is `unknown_counter`.
- **The invocation graph** is acyclic. It is built after load-time parameters are substituted, and has a node per action. An action has an edge to every action it calls: in its call list, and in its hooks, outcome chains, status chains, timeout chains, rewind chains and `exceeded` chains. It also has an edge to every action named by a literal given to a `type: action` parameter or to a built-in's action parameter, such as `check_verdict`'s `assessment`. A `$param.<name>` given to a built-in's action parameter has an edge to every literal that can reach that parameter through call sites, directly or passed on through other actions' parameters, followed to a fixed point. The loader refuses each cycle once (`invocation_cycle`), naming every call path on it from its first action. A chain on a pipeline's call site belongs to the pipeline, which is no node, so it adds no edge: a call nested there is no cycle, whatever it calls.
- **`do_step`** is legal only as an outcome of a human action reached from an `exceeded` chain; the loader refuses it anywhere else, call site by call site, as [6.3](#63-control-expressions) states. A person's `do_step` is the only way past a bound.

**The pipeline pack's loops pass these rules.** `implement_stage` calls `write_code` (position 1), `run_gates` (2), `summarise_gates` (3), `push` (4), `check_review` (5) and `review_code` (6):

```yaml
- call: write_code
  with: { gate_summary: summarise_gates:summary }
  rounds:
    - from: summarise_gates
      max: 2
      exceeded: [{ exit: gates_exhausted }]
    - from: review_code
      max: 4
      exceeded:
        - call: review_cap
          with: { findings: review_code:findings }
    - from: write_code
      max: 1
      exceeded:
        - call: escalate
          params: { reason: "The implement stage still misses the agents component after its label was added" }
        - stop
  outcome:
    agents_component_missing:
      - { call: add_label, params: { label: "component:agents" } }
      - restart: write_code
- call: run_gates
  outcome: { pass: [{ skip_to: push }] }
- call: summarise_gates
  with: { issue: { provided: issue }, report: run_gates:report }
  outcome: { done: [{ restart: write_code }] }
# …
- call: review
  as: review_code
  outcome:
    change_request:
      - reset: { call: write_code, rounds: summarise_gates }
      - restart: write_code
```

- A failed gate round falls through to `summarise_gates`, whose summary `write_code` reads in its next pass. A project that drops the summary overrides the call site away, and its `run_gates` `fail` then restarts `write_code` itself, with the counter `from: run_gates`.
- Three counters guard `write_code`. From the highest rank they are `from: review_code` (position 6), `from: summarise_gates` (position 3) and `from: write_code` (position 1).
- `review_code`'s `change_request` resets `(write_code, summarise_gates)` and restarts `write_code`, consuming `(write_code, review_code)`. This is legal.
- At the cap, that reset is held with `review_cap`'s wait. It applies only if the person chooses `continue`, which `review_cap` routes to `[do_step]`, and gives the extra pass a fresh gate budget. Otherwise it is dropped.
- `write_code`'s `agents_component_missing` restarts `write_code` itself and consumes `(write_code, write_code)`. It resets nothing, and no chain resets its counter.
- In `plan_stage`, three counters guard `write_plan`. From the highest rank they are `from: approve_plan` (position 6), `from: check_verdict` (position 4) and `from: review_plan` (position 2). `approve_plan`'s `change` and `check_verdict`'s `unsafe` each reset `(write_plan, review_plan)` and consume their own counter. This is legal.

**The pipeline pack's `exceeded` chains pass definite assignment.**

- In `plan_stage`, at the cap, `review_plan`'s `change_request` runs `exceeded: [skip]` with root `review_plan`. Control resumes at `plan_floor`, in the same pass. `write_plan:plan` was produced in the current pass, so the bindings of `review_plan`, `plan_floor`, `check_verdict`, `plan_package`, `approve_plan` and `plan_glossary` are present, and so is the stage's output `plan`.
- In `implement_stage`, at the cap, `review_code`'s `change_request` calls `review_cap`, with root `review_code`.
  - `accept: [skip]` resumes after `review_code`, which ends the sequence with `done`. `write_code:handoff` and the draft PR are current from this pass.
  - `continue: [do_step]` applies the held gate reset and runs `write_code` once more, in a new pass.
  - `stop: [stop]` stops.

**A missing `agents` component is added once.** The implement stage stops when the work needs a path of the `agents` component and the issue lacks that component. `write_code` then returns its outcome `agents_component_missing`, whose name names the component. Its call site in `implement_stage`, which the four pipelines that implement share, calls `add_label` with `component:agents` and restarts `write_code`, under a guard with `max: 1`. No person takes part.

- **Other failures keep their routes.** An outcome is routed at once, while `failed` is retried first and `cannot_proceed` keeps its meaning "plan again" in `implementation`.
- **The second run sees the label,** because the `issue` provider and the components the job carries are read when each job is made ([6.5](#65-binding-and-definite-assignment)).
- **The `commit` hook runs before the route** ([6.2](#62-routing)). What the stage left is committed on the branch, and the second run goes on from there.
- **The outputs are owed.** The call is `complete`, so it returns its `handoff`, and its `address` when `findings` is bound. The restart makes both stale, so the stopped run's handoff never becomes the PR body. The gate report, the findings and the verdict stay bound for the second run.
- **The limit.** A second `agents_component_missing` in the same `implement_stage` frame calls `add_label` again, and the guard then cancels the restart, escalates with a reason that names the component, and stops. The escalation receives the run's resources ([6.7](#67-effects-scopes-and-rewind)), so the PR stays open. An `add_label` that fails is an uncaught status and also ends with a person.
- **The check.** `mintswarm/address` concludes `neutral` for this outcome, because the round neither answered the review nor failed. Its `from` is `review_code`, so the run after the label does not post it again.
- **Planned:** the runner writing the outcome ([#1248](https://github.com/mintswarm/mintswarm/issues/1248)), the job of `add_label` ([#1249](https://github.com/mintswarm/mintswarm/issues/1249)), the engine that runs the route and reads the issue afresh ([#1253](https://github.com/mintswarm/mintswarm/issues/1253)) and the check ([#1616](https://github.com/mintswarm/mintswarm/issues/1616)). Until the runner writes outcomes, the stage replies `failed` with a `reason` in a fixed form, and the session adds the label and runs the stage again (`.mintswarm/dogfood/github/README.md`, step 7 of its session procedure).

**An unsafe safety verdict returns the work at most three times.** `check_verdict`'s outcome `unsafe` ([The outcomes of `check_verdict`](#the-outcomes-of-check_verdict)) goes back to the maker with the verdict, under a guard with `max: 3`. A fourth unsafe verdict goes to a person.

- **A plan.** `unsafe` restarts `write_plan`. At the cap, `exceeded: [skip]` resumes at `plan_package` in the same pass, so `approve_plan` waits for the person, with the verdict in the package.
- **A decomposition.** `unsafe` restarts `decompose`, in the pipelines `plan` and `design` alike. At the cap, `exceeded: [skip]` resumes at `decomposition_package` in the same pass, so `approve_decomposition` waits for the person, with the verdict in the package. The pack's call gives no mode, so its judge does not run and the outcome is `below_threshold` until the call gets one.
- **A landing.** `unsafe` leaves `land_stage` as its exit `unsafe`, and the pipeline restarts its implement call. At the cap the implement call's guard escalates, with a reason that names the unsafe verdict and the third return, and stops.
  - The escalation receives the run's resources ([6.7](#67-effects-scopes-and-rewind)), so the PR stays open. It may still be a draft, because only `approve_pr` marks it ready.
  - The person answers with the escalation's existing choices. The run asks for no PR approval.
  - The last verdict is the last `verdict` output of `land_stage` that the run recorded.
- **How the verdict travels.** `write_plan` and `decompose` read `check_verdict:verdict`. The implement call reads `land_stage`'s declared output `verdict` and passes it on to `write_code`. That output is assigned on only some paths to the exit `unsafe`, which [6.5](#65-binding-and-definite-assignment) allows for an optional input. As all feedback, the verdict stays bound in the maker's later passes until a newer one replaces it ([6.6](#66-passes-revisions-and-evidence)).
- **What each restart keeps:**

  | Transfer | Kept | Starts again at zero |
  | --- | --- | --- |
  | An unsafe plan restarts `write_plan` | the count of the person's changes | the review rounds, by the reset |
  | A person's `change` restarts `write_plan` | the count of unsafe returns | the review rounds, by the reset |
  | An unsafe decomposition restarts `decompose` | the count of the person's changes | none |
  | A person's `change` restarts `decompose` | the count of unsafe returns | none |
  | An unsafe landing restarts the implement call | the replan count on `plan` | the gate and review rounds, in a new `implement_stage` frame |
  | `implement`'s `cannot_proceed` restarts `plan` | the count of landing returns | every count in `plan_stage`, in a new frame |
  | `write_code`'s `agents_component_missing` restarts `write_code` | the gate and review rounds | none |

  The limit therefore holds per entry into `plan_stage` or `decompose_stage`, and per run for a landing. A recovery run (`fix_checks`, `resolve_conflict`, `address_changes`) starts its own count at zero.

**A reset the loader refuses.** In a stage whose `run_gates` `fail` restarts `write_code` itself, as a project that drops the summary writes it, a `run_gates` outcome `fail: [{ reset: { call: write_code, rounds: review_code } }, { restart: write_code }]` consumes the lower-ranked `(write_code, run_gates)` while resetting the higher-ranked `(write_code, review_code)`. A gate failure would then undo the review bound for ever, so the loader refuses it.

**A construction that conditional resets bound.** A sequence calls A (position 1), B (2), C (3) and D (4):

```yaml
- call: a
  rounds: [{ from: c, max: 3, exceeded: [skip] }]
- call: b
  rounds: [{ from: d, max: 2, exceeded: [{ exit: x }] }]
- call: c
  outcome: { done: [{ reset: { call: b, rounds: d } }, { restart: a }] }
- call: d
  outcome: { done: [{ restart: b }] }
```

- Every load rule passes: C's chain consumes `(a, c)`, which ranks above `(b, d)`.
- If a cancelled transfer applied its reset, then once `(a, c)` reached its `max`, each pass through C would zero `(b, d)`, skip to D, restart B, and cycle B, C, D for ever.
- With conditional resets, C's reset is held and then dropped when the `exceeded` chain ends in `skip`. `(b, d)` therefore runs out after its `max` restarts of B, and its `exceeded` chain exits.

#### Termination

If every job's executor returns, every automatic execution reaches completion, failure, escalation or suspension after finitely many invocations. The loader relies on this property, for these reasons:

- **The measure** of a frame is the vector of remaining budgets (`max − counter`) of its counters, ordered by rank from highest to lowest and compared lexicographically.
- **It strictly decreases on every guarded backward transfer that goes ahead.** That transfer lowers its consumed counter's budget by one, and it raises only the budgets of strictly lower-ranked counters, through the resets it applies. The vector is bounded below by zero.
- **A cancelled transfer** only holds its chain's resets, so it changes no budget. The held resets apply only if a person's `do_step` ends the `exceeded` chain, and every other ending drops them.
- **The `exceeded` chain ends in one of five ways**, so it never re-enters the loop automatically:
  - a forward move (`skip` resumes after `from`);
  - leaving the frame (`exit`, `stop`);
  - another guarded transfer, which either lowers a budget or is cancelled into another `exceeded` chain; the exceeded-transfer graph is acyclic, so those hand-offs are bounded;
  - a refused `restart`, whose status leaves the chain and the call list, and changes no budget;
  - `do_step`, which only a person issues.
- **Forward moves** are bounded by the sequence's length.
- **Frame depth** is bounded, because the invocation graph is acyclic.
- **Timeout chains** contain no backward transfer without a guard, by the same rule.
- **The failover restart** ([6.6](#66-passes-revisions-and-evidence)) counts as an attempt of the job that was running, so `ATTEMPT_CAP` bounds it. It raises no counter. The attempts charged to a call are gone once that call has finished. The end of a late job neither charges its call nor clears what was charged (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)), since it says nothing about the call that replaced it.

### 6.5 Binding and definite assignment

- **Every input is bound by name at every call site**, under `with`, by one of the binding forms of [Discriminated positions](#discriminated-positions): an artefact reference `<call>:<output>` naming a call site in the same sequence, `$in.<name>` naming a sequence input, `{ provided: <name> }` naming a provider, a binding with a path ([References](#references); planned, `format_template` only), or a template binding. Omitting an optional input is fine.
- **The kind a binding gives.** An artefact reference gives the named output's declared kind; `$in.<name>` gives the declared kind or kinds of that input; a provider gives the kind of the provider table, and a cross-run ref the kind of the output in each candidate origin; a template binding gives a template. A reference naming no call site, output or input of its frame is the load error `unknown_reference`.
- **Which kinds an input accepts.** Every kind a binding gives must be accepted, so a `$in.<name>` of a kind list is accepted only when each kind in the list is:
  - a namespace action's input accepts one of its declared kinds. Its kind names a custom kind, a built-in data-only kind or a provided kind, never `any`; a name that names none is `unknown_kind`;
  - a built-in's input of one kind accepts exactly that kind;
  - `any` accepts a custom kind, a built-in data-only kind and a template, never a provided kind such as `pr_diff`, which a built-in that takes one names beside `any`, as `check_review` does;
  - `any<X>` accepts a kind whose frontmatter message is the data message of the data-only kind `X`, or holds it as a top-level field that is not repeated: `X` itself, a custom kind whose `frontmatter: { builtin }` is `X`, and, for `any<glossary_changes>`, a kind whose frontmatter is `plan_data`, `analysis_data` or `design_data`, which hold the glossary changes. A template fits only `any`.
- **The frame a reference reads.** A call site in a pipeline's call list, and the calls in its chains, read the pipeline's call list, which has no inputs; one in a sequence's call list, and the calls in its chains, read that sequence's call list and inputs. An action's own chains (its hooks, outcome map, `on_status` and `rewind`) read its own inputs and, for a sequence, its own call list. Its own inputs are those its call ran with (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)): an input the call ran without stays absent in its `after` hooks, its outcome chains and its handlers, whatever has been produced since. A sequence's `origin_run` inputs are the exception, since the opening run can go on while the sequence runs ([pipeline-engine.md](pipeline-engine.md#the-view-and-the-bindings)). A call in the chains of a built-in call reads that built-in call's frame, however deep the chains nest. The call list of a sequence called from a chain, at any depth, reads that sequence's call list and inputs, and its own chains read its own frame. A call that phase 3 cut, which occurs only in definitions that phase 6 refuses, is checked against the action's definition in its holder's frame, its `$param` `who` taken from that call site's own values. A call in a trigger's `limit.exceeded` chain reads nothing.
- **Providers** are a closed list in code: `issue`, `glossary`, `ancestor_decisions`, `tenets`, `memories`, `corpus_seed`, `memory_index`, `pr_diff`, `pr_delta`, `kept_rounds`, `comment`, `refusal`, `pr` (planned), `previous_run` and `origin_run`.
- **`issue`** is read when each job is made, never once per run (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). The engine must read the issue afresh from the tracker for every job, its labels included, and take the components the job carries from that same read. A restarted call therefore sees a label that an earlier call of the run added. `implement_stage` relies on this when it adds the missing `agents` component ([6.4](#64-loops-and-termination)).
- **`pr`** (planned, [#1418](https://github.com/mintswarm/mintswarm/issues/1418)) is the PR, of kind `pull_request`, as read when the run is admitted, not when the event arrived: a pending event is admitted later and coalesced ([6.8](#68-triggers)), and the run acts on the head as it is then. `pr_diff` is read in the same read, so `pr` and `pr_diff` always describe the same head, and every built-in that binds `pr.head.sha` acts on that head.
- **No opening run.** A pipeline with a lifecycle `pr` trigger, a check-event `pr` trigger or a PR-subject `comment` trigger ([6.8](#68-triggers)) has no opening run, so `{ provided: origin_run }` in it is a load error (`no_opening_run`).
- **Cross-run references.** `previous_run` and `origin_run` take `ref: <call path>:<output>`. The call path is relative and is read from the origin pipeline's root: `plan:plan` names the output `plan` of the call site `plan` at the root of the pipeline whose run is the origin.
  - **The origin, at run time.**
    - For `origin_run`, the origin is the **opening run**: the run whose `open_draft_pr` created the PR, recorded with the PR's `pr_ref`.
    - A recovery run only re-finds the PR ([6.7](#67-effects-scopes-and-rewind)), so it is never an opening run. A recovery of a recovery follows the lineage back to the opening run.
    - For `previous_run`, the origin is the run that the rematch ended. A run that no rematch started has none, so there the reference is absent and fails its call, also when it binds an optional input (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)).
  - **Candidate origins, at load time.**
    - For `origin_run`, the candidates are the pipelines without a `pr` trigger or a PR-subject `comment` trigger whose program reaches an `open_draft_pr` call. Only such a pipeline can open a PR rather than re-find one. In the pipeline pack this is `implementation`, through `push`'s `after` hook.
    - For `previous_run`, the candidates are the pipelines that reach a `rematch`.
    - Phase 4 counts a pipeline as a candidate when the call or the `rematch` occurs anywhere in its expanded call-path table, hooks, chains and its trigger's `limit.exceeded` chain included. It checks, in each candidate, that the ref's call path is a call site of the table and that its output has a kind the input accepts. A ref with no candidate at all is a load error. Phase 7 narrows occurring to reaching, and checks definite assignment.
    - Phase 7 narrows per provider: an `origin_run` candidate must reach an `open_draft_pr` call, and a `previous_run` candidate a `rematch`, on some path of its program, in the frames of the sequences it calls included. A pipeline that reaches only the other point is no candidate of that provider. A trigger's `limit.exceeded` chain runs outside any run, so a `rematch` there never reaches. A ref whose candidates all drop out is `cross_run_ref`.
  - **The load-time check.** In each candidate, the ref's relative call path must exist and produce the referenced kind, and it must be definitely assigned on every path that reaches the `open_draft_pr` or the `rematch`. A candidate that fails is a load error naming both pipelines (`cross_run_unassigned`), the reader's at its call path and the origin in the message and among the related places. In the pipeline pack, `implementation` has the root call site `plan` (`plan_stage`, output `plan`). It precedes `implement`, which reaches `open_draft_pr`, so `fix_checks`, `resolve_conflict` and `address_changes` pass.
  - **A nested reaching point** is judged frame by frame. The ref's path is followed down the frames that hold the point for as long as its next segment names the call site that holds the next frame and segments remain after it. The rest of the path is judged in the deepest frame reached: at the state before the call site whose frame holds the point, or at the point's own state where the point lies in that frame's chains, an `after` hook's state holding its call's outputs. A path longer than one segment there is read through the per-exit assigned sets of the sequences it names. So `ref: plan:plan`, at `implementation/implement/push/open_draft_pr`, is judged before `implement` runs; `ref: implement/write_code:handoff` descends into `implement` and is judged at `push`, whose `after` hook holds the point; and `ref: implement:<output>` names the sequence call's own output before it runs, and is refused.
  - **The run-time check.** The origin run was pinned to its own definitions digest, which may differ. A ref whose revision is absent in the origin run makes the call site `failed`, with the cause `provided_absent`, naming the run and the ref.
  - Under these rules, such a ref may bind a required input, as `plan` does in the three recovery pipelines.
- **The whole-program check.** The loader checks that:
  - a required input is produced on every path to its call site;
  - an optional input is produced on at least one path;
  - a reference that may be absent on some path binds only an optional input.

  Phase 7 checks it per frame instance, as a forward dataflow over the call-list positions and the resolved routing. The state is the set of outputs current on every path, the set current on some path, and the set produced on some path in any pass. A reference to an earlier call site, or to the reader's root from its `after` hooks, its outcome chains or an `exceeded` chain it issued, is a **forward reference**: a required input needs it on every path (`unassigned_input`), and an optional input on some path (`unproduced_input`). Any other reference, the root's own output read from its `before` hooks, its `on_status` handlers or its timeout chains included, is a **backward reference** ([6.6](#66-passes-revisions-and-evidence)): it binds only an optional input (`unassigned_input`), and some path must produce it before a pass returns to the reader (`unproduced_input`). A `$in.<name>` of an optional input binds only an optional input (`unassigned_input`), and a provider is present. An action's `rewind` chain is checked as its other own chains are, reading its inputs and, for a sequence, its call list. Its frame can be abandoned at any position, so every reference there is backward, read with nothing current on every path, against what any position's entry or completed call has produced, and its control expressions add no path. An action's own `on_status` handlers read the same state. An `open_draft_pr` call reaches only once its call site's and its action's `before` hooks have fallen through.
- **Template bindings.** Each placeholder of a template binding is read as a binding of the input the template binds. A placeholder that names no call site's output, or no input, of its frame is `unknown_reference`. The calls of a trigger's `limit.exceeded` chain, and the routing chains, hooks and timeouts below them, read a frame that holds nothing, so any such placeholder there is refused; each called action's own chains read its own frame, as [The frame a reference reads](#65-binding-and-definite-assignment) states. Their cross-run refs are judged as any other. A placeholder of a human action's `prompt` reads the action's own inputs; one that names no input of the action, or a call site's output, is `unknown_reference`.
- **The paths counted** are:
  - skips and `skip_to` jumps;
  - accepting `skip`s in `exceeded` chains ([6.4](#64-loops-and-termination));
  - exits and status handlers;
  - timeout chains that end in a control expression, which leave the human call's or the event wait's outputs absent (the event wait planned, [#2411](https://github.com/mintswarm/mintswarm/issues/2411); [6.9](#69-timeouts-and-interpolation));
  - optional outputs and `required_when`.

  The failover restart ([6.6](#66-passes-revisions-and-evidence)) adds no path, because it runs again call sites that the normal path already contains.
- **References never cross a frame boundary.** A re-entered frame starts without feedback, which is why feedback inputs are optional.
- **`required_when: <input>`** makes an output required whenever that input is bound at run time, for example `write_code`'s `address` when `findings` is present. At load, the output counts as required at a call site whose binding of that input is present on every path to it, and as optional where the input is unbound or its binding may be absent. A `required_when` that names no input of its action is `unknown_required_when`.
- **A sequence is self-contained.**
  - It reads only its inputs and its own call sites, and maps its declared outputs from them with `from`.
  - It leaves through `exit`, or by falling off its end (`done`).
  - Its declared outputs are required on `done`, unless the declaration makes one optional. On every exit, a declared output whose `from` is assigned on every path to that exit is always produced. One whose `from` is assigned on only some paths is produced when its source is current at the exit in that run, and is absent otherwise, so the parent call site binds it only to an optional input. Phase 7 keeps the always produced outputs per exit, `done` included, in the intermediate representation, and the parent call site reads the sequence's outputs on each outcome it routes from it.
  - At run time, the parent gets a copy of each declared output whose `from` has a valid, current revision when the frame leaves, whatever the exit (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). On some path that can be one more than the outputs phase 7 counts as always produced, which only an optional input can then read.
- **Load-time parameters** (`$param.<name>`) are substituted before every check, like template arguments. The include graph is acyclic.
- **Only built-ins take action-valued parameters.** `check_verdict`'s `assessment` must output a `verdict`, and its `with` bindings are checked against that action's inputs ([Load-time parameters](#load-time-parameters)).

### 6.6 Passes, revisions and evidence

- **Pass.** Each frame has a pass number.
  - It starts at 1 when the frame is entered.
  - Each backward transfer in that frame raises it by one and records the transfer's **target position** for the new pass. Backward transfers are a guarded `restart` that goes ahead, a `do_step`, and the failover restart.
  - A cancelled transfer whose `exceeded` chain accepts with `skip` raises nothing.
  - `skip_to` and other forward moves do not change the pass.
- **The failover restart.** When a run's worktree has to be prepared again on another runner from the branch's last pushed head, the engine restarts the current frame at the first call site of the current pass that ran after the last push, as the run's recorded results in `run_results` hold it (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253); [job-queue.md](job-queue.md#the-postgres-store)). It is a backward transfer for these rules, with that call site as the target:
  - the redone call sites' new revisions are the only current ones at or below the target;
  - forward references to their earlier revisions become stale, and resolve again from the redone revisions;
  - revisions above the target stay current;
  - before the run's first push nothing the frame committed has survived, so the target is the first call site of the frame that ran in any pass, and the worktree is prepared again from the commit the run's entry started from ([pipeline-engine.md](pipeline-engine.md#failover)).
- **Revision.** Each output of an invocation is a revision.
  - Its content is immutable, kept in the blob store and addressed by sha256.
  - It is identified by run, frame, call path, output name, pass and call place, which tells apart the outputs of two hooks of one call site that call the same action (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253); [job-queue.md](job-queue.md#the-postgres-store)).
  - The facts stored with it, such as the job that produced it and what it judged, are described with the `run_revisions` table in [job-queue.md](job-queue.md#the-postgres-store). The form of a stored document that holds a built-in kind's data is in [runner-protocol.md](runner-protocol.md#artefact-kinds).
  - Its validity is a stored status: `valid`, `superseded` or `invalidated`.
  - A new revision of the same call path and output in the frame supersedes the previous one.
  - `mark_invalidated` runs when the frame is abandoned with no successor.
  - Two more revisions are `invalidated` (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)): the output of a late job, which supersedes nothing, and the output that a call site has produced in the pass in which an ordinary `skip` or a status then ends it.
- **Current revisions.** A revision produced at position `p` in pass `k` is current unless some later pass of the frame, up to the current one, was started by a transfer whose target position is at or before `p`.
  - A restart therefore makes stale every output at or below its target, and leaves the outputs above it current.
  - Staleness is derived from the pass history and never stored.
- **Which revision a reference reads:**
  - A **forward reference** (the producer comes before the consumer) reads only a valid, current revision. `plan_stage` restarted at `write_plan` keeps `$in.analysis` and the root's `analyse:analysis` current. The `implementation` pipeline's `{ restart: plan }` makes `plan:plan` stale until `plan` runs again, and keeps `analyse:analysis` current.
  - A **backward reference** (the consumer comes before the producer) is loop-carried feedback. It reads the latest valid revision, whatever its pass, so feedback stays visible until it is replaced, whether it was addressed or not.
  - **Two readers go by the pass and not by the validity** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). For both, the latest revision is the one whose call place has the greatest pass, which is never a tie, since a call site of the call list runs at most once in a pass. They differ on what a late job made:
    - A reference in a **`rewind` chain** is a backward one, and reads the latest revision also when it is `invalidated`, as the abandonment that started the chain has made it. The output of a late job counts like any other, since the chain undoes what was really made.
    - A **`previous_run`** reference also reads an `invalidated` revision, since a `rematch` abandons every frame of the run it ends. The output of a late job does not count, since that run never went on with it; the recorded result that names the revision says that it came late. A reference to a nested call site follows, at each level, the frame that was entered in the greatest pass, and does not fall back to an earlier one.
  - **`$in.<name>` in a `rewind` chain** gives what the undone call ran with (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). When that call finished, its recorded result names the revisions it read. When it did not, its inputs are what its parent held when the call was reached, whatever their validity now, without the output of a late job and without anything produced or redone since. An `origin_run` input is the exception: the opening run can go on, so it is resolved at the time of the rewind ([pipeline-engine.md](pipeline-engine.md#the-view-and-the-bindings)).
  - A reference to another call reads only the revisions of a call site in a call list, never those of a hook or another chain call, whose output can have the same name (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)).
  - Call sites that a `skip_to` jumps over, or that an ordinary `skip` skips, produce no revision in the current pass. Forward references to them count as absent, for definite assignment and at run time.
  - At load, a backward transfer carries its source state with every current output at or below its target removed, so a stale forward reference is refused as `unassigned_input`, as one that is absent is.
- **Evidence declarations.** An action's `evidence: { subject, pass }` makes its results review evidence. `subject` names one of the action's inputs, or a provider, and `pass` lists the outcomes that pass. The loader refuses, in phase 4 and whether or not the action is called, a `subject` that names neither an input nor a provider (`evidence_subject`), a subject of a kind none of the cases below binds (`evidence_kind`), and a `pass` outcome the action does not declare (`evidence_outcome`). An input subject binds when at least one of its declared kinds is bound: an artefact kind, `pr_diff` or `review_result`, so `review`'s subject of kind `plan`, `pr_diff` or `pr_delta` loads, and a run that binds `pr_delta` yields no evidence. A provider subject binds when it is `pr_diff` or a provider of a built-in artefact kind, such as `comment`; `pr_delta`, `previous_run`, `origin_run` and the other provided kinds do not.
- **Evidence binds the revision it judged** (planned, [#1249](https://github.com/mintswarm/mintswarm/issues/1249)), by the subject's kind:
  - an artefact input by its content digest, which a moving head never touches;
  - code (`pr_diff`), bound or provided, by the range-diff equivalent patch at the head the job ran on, which a moving head makes stale;
  - an input of the built-in kind `review_result` by the revision that review judged, so a result on the findings is evidence for the reviewed revision.
- **`check_review`** takes its subject explicitly and (planned, [#1249](https://github.com/mintswarm/mintswarm/issues/1249)) returns `current` for a revision when the latest result bound to that revision by an `evidence` declaration ended with an outcome in that action's `pass`. A later `change_request` therefore makes it not current again.
  - Equivalence alone never skips a review.
  - Gates and landing always run again on a new head.
- **The re-review after a conflict resolution.** When `resolve_conflict` has merged the work branch, resolved the conflicts and run its gate round, the pipeline pack judges the new head with a merge triage on a light model before any review:

  ```yaml
  agents:
    merge_triager: { model: haiku, fragments: ["@mintswarm/pipeline/agents/merge-triage.md"] }
  artefacts:
    merge_triage:
      format: markdown
      frontmatter: { schema: "@mintswarm/pipeline/kinds/merge_triage.schema.json" }
      outcome: verdict                               # the frontmatter field carrying the outcome
      template: "@mintswarm/pipeline/templates/merge_triage.md"
      instructions: "@mintswarm/pipeline/fragments/merge-triage-output.md"
  actions:
    review:
      # inputs: { subject: ..., points: ... }
      outcomes: [no_findings, change_request]
      evidence: { subject: subject, pass: [no_findings] }
    merge_triage:
      impl: { kind: agent, agent: merge_triager }
      inputs: { issue: issue, delta: pr_delta, resolutions: conflict_resolutions, work_branch: work_branch_delta }
      outputs: { triage: merge_triage }
      outcomes: [clean, investigate]
      evidence: { subject: { provided: pr_diff }, pass: [clean] }   # judges the head it ran on
    review_cap:
      inputs: { findings: review_result }
      outcomes: [continue, accept, stop]
      evidence: { subject: findings, pass: [accept] }               # accepted findings
  ```

  - The action reads what the stage spec reads: the issue, the merge's own changes (`{ provided: pr_delta }`), the conflict resolutions and the work branch's change between the old and the new merge base, limited to the paths the change touches and to the repository's conventions. It returns its `triage`, an artefact of the custom kind `merge_triage`: its frontmatter, checked by the kind's schema (planned, [#1248](https://github.com/mintswarm/mintswarm/issues/1248)), holds a `verdict`, the kind's outcome field, and the `points` worth a closer look.
  - `review` and `review_cap` are excerpts, showing only their `evidence` beside the keys it reads. `review` passes its subject with `no_findings`, and `review_cap` passes the reviewed revision with `accept`, because its `findings` input is a `review_result`.
  - The resolutions and the work-branch delta are the outputs `resolutions` (kind `conflict_resolutions`) and `work_branch` (kind `work_branch_delta`) of `resolve_conflict`'s merge call site `merge_work_branch`. The pack in [`.mintswarm/pipelines/definitions.yaml`](../../.mintswarm/pipelines/definitions.yaml) declares both kinds as markdown stand-ins with no frontmatter check. Their shape, the `merge_work_branch` outputs that produce them and the `merge_triage` call site are planned, and until they exist the session writes the two inputs (`.mintswarm/dogfood/github/README.md`, "Merge triage").
  - Any doubt is `investigate`, and every point gets one.
  - Its call site in `resolve_conflict`, after the gate round, routes the two outcomes:

    ```yaml
    - call: merge_triage
      with: { issue: { provided: issue }, delta: { provided: pr_delta }, resolutions: merge_work_branch:resolutions, work_branch: merge_work_branch:work_branch }
      outcome:
        clean: [{ exit: done }]
        investigate:
          - call: review
            as: review_merge
            with: { subject: { provided: pr_diff }, points: merge_triage:triage }
    ```

  - `clean` passes the re-review: `merge_triage`'s evidence declaration binds the result to the merge head through `pr_diff` and passes it with `clean`, so `check_review` returns `current` for that head.
  - `investigate` calls `review` with `points` bound, which scopes it to the points: it judges each point against the delta and the head, and never the whole change. Its findings route as any review's.
- **The candidate** is `landing_floor`'s output: the PR, its head and base, the diff and its digest, and the plan revision.
  - The assessment, the approval and `merge` bind it explicitly.
  - A changed head makes it stale; a moved base does not.

### 6.7 Effects, scopes and rewind

- **Lifetimes.** Each built-in declares its effect's lifetime and the scope that owns what it creates:

  | Lifetime | Examples | Undone |
  | --- | --- | --- |
  | resource | draft PR (`open_draft_pr`), child tickets (`file_tickets`), assignments (`assign`) | by its rewind, only when its owner is abandoned (below) |
  | revision | published artefact (`publish`) | never rewound; it is superseded, or invalidated when abandoned without a successor |
  | persistent | landed glossary change (`land_glossary`); an added label (`add_label`, its job planned, [#1249](https://github.com/mintswarm/mintswarm/issues/1249)); planned with [#1418](https://github.com/mintswarm/mintswarm/issues/1418): removed labels, check runs, reviews, comments, close and reopen, approved workflow runs, signature records and commit rows ([Built-in actions](#built-in-actions)) | kept across replanning |
  | irreversible | a committed merge | never; a restart that would cross it is refused ([6.3](#63-control-expressions)). A refused merge commits nothing and sets no barrier |

  Persistent effects are kept across replanning and never rewound. A later call supersedes one where its built-in says so, as a keyed `post_comment` edits its comment in place.

- **Owners at creation:**
  - `open_draft_pr` and `file_tickets` belong to the enclosing frame;
  - `assign` belongs to its interaction, the human call. When that call ends or is deleted, the assignment goes to the call's frame and is released.
- **Re-found resources.** When an idempotent built-in finds a resource that already exists, the finding frame does not become its owner. The resource keeps its existing owner, for example a draft PR that a recovery run's `open_draft_pr` finds again.
- **How ownership moves and ends:**
  1. **Normal leave.** A frame left with `done`, or with a routed `exit`, hands its resources to its parent frame, like a move, except an assignment that is due for release. Nothing is rewound. `implement_stage`'s draft PR therefore passes to the pipeline's root frame.
  2. **Abandonment.** Only abandonment runs rewinds, in reverse completion order, for the resources the abandoned frames own. A frame is abandoned by:
     - a `stop` whose chain issued no `escalate`;
     - a control expression that takes effect at a call site of an enclosing frame while this frame is still active below it: `skip`, `skip_to`, `restart` or `exit`;
     - a `rematch`, which abandons every frame of the run.

     **A frame left by a status is abandoned only when the status is caught** (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). A `failed` or `cannot_proceed` that leaves a frame settles nothing yet: the frame stays active, with its resources, while handlers run. It is abandoned when a control expression takes effect at an enclosing call site. A `restart` that its guard cancels, or that the barrier refuses ([6.3](#63-control-expressions)), has not taken effect, so the `exceeded` chain or the next handler decides. A handler that runs calls and passes the status up settles nothing. A status that nothing catches, up to the root, abandons nothing and ends the run as `[escalate, stop]` would: the engine raises an escalation, which receives every resource of the run and of the work item, those of the inner frames included, nothing is rewound, and the run ends as `failed`. The engine's rules are in [pipeline-engine.md](pipeline-engine.md#how-a-frame-ends) and [How a run ends](pipeline-engine.md#how-a-run-ends).

     A `restart` inside the frame keeps its resources, and the idempotent action finds them again. Frames of a rewind chain are never abandoned with the frame whose resources they undo.
  3. **Root exit.** A pipeline's root frame left with an outcome, for example `checks_failed`, ends the run without rewinding. The root's resources pass to the work item, except an assignment that is due for release, and the PR stays open for the recovery triggers. When the work item then owns a PR of `open_draft_pr` and the run has committed no merge, an `await_merged` waits for it and blocks `release`, unless one is already waiting, so that the issue is not closed before a recovery pipeline starts. A PR of `propose_glossary` is never waited for.
- **`stop` after an escalation.** A `stop` whose chain issued an `escalate` rewinds nothing. It hands every resource of the run to the latest escalation of that chain that is still open, whether a frame owns the resource or the work item does, and whether the chain is an outcome, a handler or an `exceeded` chain. When a person has already answered that escalation, the engine raises a new one, which receives everything. An assignment that a frame owns stays with it, due for release, and the run ends as `failed`.
  - The run's frames end, and their revisions without a successor are invalidated as usual. Then the run ends.
  - The same chain therefore gives the person the same state wherever it runs: `gates_exhausted: [escalate, stop]` leaves the draft PR open with the person both in the `implementation` run and in `fix_checks`.
  - The person answers with the escalation's existing choices. Choosing cancel takes the lifecycle cancel path.
- **Resources owned by the work item** are never rewound by a later run's frames. They end in one of three ways:
  - by the merge and the close;
  - by a `stop` after an escalation, as above;
  - by a `stop` whose chain issued no `escalate`, such as a person's `reject` at an approval or `stop` at the review cap. That `stop` takes the lifecycle cancel path itself.

  The lifecycle cancel path rewinds the work item's resources with their default rewinds: it closes the PR, keeping its branch, and closes child tickets as not planned.
- **Rewind chains** run in reverse completion order, like destructors.
  - They are read from the run's recorded results in `run_results`, at hook granularity (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253); [job-queue.md](job-queue.md#the-postgres-store)).
  - Compensation is retried and reconciled. A failed compensation escalates.
- **Irreversibility** belongs to the committed effect. A merge is irreversible only when the keeper's merge succeeded, which is what a recorded result in `run_results` holds as a committed merge (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253); [job-queue.md](job-queue.md#the-postgres-store)).

### 6.8 Triggers

```yaml
implementation:
  trigger: { issue: { type: Task, labels: [mintswarm], trust: trusted } }
fix_checks:
  trigger:
    pr: { head: "mintswarm/*", events: [checks_failed] }
    limit: { per: pr, group: land_recovery, max: 5, exceeded: [escalate] }
    concurrency: { per: work_item }
external_review:
  trigger:
    comment: { issue: { type: Design, labels: [mintswarm] }, kind: review, author: { action: approve_design } }
    concurrency: { per: work_item }
cla:                                   # planned (#1418)
  trigger:
    pr: { events: [opened, reopened, synchronize], source: fork }
    concurrency: { per: pr, group: cla }
external_pr:                           # planned (#1418)
  trigger:
    pr: { events: [labeled], label: cla-signed, sender: [keeper], source: fork }
    concurrency: { per: pr, group: external_pr, cancel_on: [head_moved, closed] }
```

- **`issue`** matches on:
  - the issue type, as the tracker's type source gives it;
  - labels, all of which must be present;
  - trust, as intake trust in `trust.yaml` decides it.
- **Precedence** among matching issue triggers:
  - the trigger whose label set strictly contains the other's wins;
  - two triggers on the same type whose label sets are neither equal nor nested are a load error;
  - two equal triggers are a load error.

  Two triggers with equal label sets but a different `trust` are a load error too, while a trigger whose label set strictly contains the other's wins whatever their trust. Labels compare as written. There are no priorities, and file order does not count.
- **`comment`** matches on:
  - the issue type and labels;
  - a comment kind, such as `review` (a comment the maintainer marks as a review);
  - an author allowed the named `tracker.actions` entry.

  `{ provided: comment }` is the comment's body.

  Planned ([#1418](https://github.com/mintswarm/mintswarm/issues/1418)), the `comment` trigger gains a PR subject, comment kinds, events and authors:

  | Key | Forms | Rule |
  | --- | --- | --- |
  | subject | exactly one of `issue: { type, labels }` and `pr: { source, base, state: open \| closed, labels }` | `labels` must all be present on the subject; `source` and `base` are read as for the `pr` trigger below. |
  | `kind` | `review`, `any` or `{ command: <word> }` | `any` matches every comment. `{ command: reopen }` matches a comment holding a line that is exactly `/reopen` after trimming, compared ignoring case. |
  | `events` | a list from `created` and `edited` | Absent means `[created]`. |
  | `author` | `{ action: <tracker action> }`, `any`, `pr_author`, or a list of these | `any` is any account that is not a bot. `pr_author` is the PR's author. |

  A comment trigger never matches a comment by the factory's own Apps (the bee and the keeper), so the keeper's keyed comment edits cannot start a run. `{ provided: comment }` is unchanged. A trigger with a `pr` subject also binds `{ provided: pr }`, the PR as read at admission ([6.5](#65-binding-and-definite-assignment)).
- **`pr`** with refusal events (`checks_failed`, `conflict` or `changes_requested`) matches a PR whose head is a mintswarm branch. Each refusal kind has its own pipeline.
  - With refusal events, `{ provided: refusal }` is the event's artefact.
  - With refusal events, `{ provided: origin_run, ref: … }` reads an artefact of the opening run ([6.5](#65-binding-and-definite-assignment)).
  - For every `pr` trigger, refusal, lifecycle or check, `{ provided: pr }` is the PR as read at admission ([6.5](#65-binding-and-definite-assignment); planned).
  - The keeper's part of `checks_failed` (planned, with the engine) comes only from completed `check_run` watch facts whose `app` is in `tracker.actions.merge.apps` and whose `check_name` is in `tracker.actions.merge.required_checks`. Every other keeper run is ignored, and so is every completed `check_suite` fact whose `app` is a keeper App's. Runs and suites of other Apps, such as CI, count as they are.

  `pr` also takes lifecycle events and check events beside the refusal events. The loader reads every key below in its form, and refuses keys that do not stand together. Matching lifecycle deliveries, `head` being required with refusal events, the `label` rule and `sender` being required with `labeled` are planned with [#1418](https://github.com/mintswarm/mintswarm/issues/1418); matching check-event deliveries and their senders are planned with [#1834](https://github.com/mintswarm/mintswarm/issues/1834).

  | Key | Forms | Rule |
  | --- | --- | --- |
  | `events` | a list from `checks_failed`, `conflict` and `changes_requested` (refusal), from `opened`, `reopened`, `synchronize`, `edited` and `labeled` (lifecycle), or from `requested_action` and `rerequested` (check) | One trigger takes events of one class, never two (`trigger_keys`). `edited` matches only an edit that changed the body; title and base edits match nothing. `requested_action` is a click on a button of the keeper check run named by `check` (`check_run.requested_action`), and `rerequested` GitHub's own re-run link on it (`check_run.rerequested`). |
  | `head` | a glob | Required with refusal events (`mintswarm/*`; planned); optional with lifecycle and check events, where absent means any head, forks included. |
  | `source` | `fork` or `repository` | `fork`: the PR's head is in a fork; `repository`: it is in the repository itself. Absent means either. The PR's author and their membership are not read, so a member's PR from a fork matches `fork`. |
  | `base` | a branch name or a glob | The PR's target branch. Absent means the project's work branch. |
  | `label` | a label string | Required with `labeled`, and refused otherwise (planned): the label the event added. |
  | `check` | a check name, `mintswarm/<name>` | Required with check events, and refused otherwise (`trigger_keys`): the keeper check run the events are on. It must be the `check.name` of some call that the loader's occurrence walk finds in a pipeline whose trigger takes no check events: a call-list site, a call in a chain, a hook, or one of these in a sequence such a pipeline calls. A sequence that nothing calls, and the check-event pipeline's own calls, do not count (`unknown_check`). |
  | `action` | `rerun` | Required when `events` holds `requested_action`, and refused otherwise (`trigger_keys`): the identifier of the button clicked. `continue` and `accept`, the keeper check run's other buttons, answer the review cap's human call and start no pipeline, so they are refused. |
  | `sender` | a list of `keeper` and `{ action: <tracker action> }` | With `labeled`, required (planned): who may have added the label, and a `labeled` event from any other sender matches nothing. With check events, required, and `keeper` is refused, since a person clicks a check run (`trigger_keys`): who may have clicked. Its entries are checked for their form only. |
- **`limit: { per: pr, group: <name>, max: <n>, exceeded: [<chain>] }`** applies per subject.
  - The engine counts it across the pipelines that share a `group`.
  - It counts admitted runs, never webhook deliveries or retries.
  - An event that finds the limit reached admits no run. The `exceeded` chain then runs as a plane job outside any run and any frame.
  - That chain may only call actions, such as `escalate` or `post_comment`. The loader refuses a control expression in it, and in everything it reaches: the chains of its calls and the own chains of the actions they call (`limit_control`).
  - A sequence it calls has a frame of its own. In that sequence's call list, at any depth, `skip`, `skip_to`, `restart` and `exit` act in the sequence's frame and stay legal, while `stop` and `rematch` are refused, because there is no run to act on.
- **`concurrency: { per: work_item | pr, group: <name>, cancel_on: [head_moved, closed] }`.** `per: work_item` scopes ownership to the work item, which is the issue that opened the PR. The engine is planned to apply these rules:
  - The work item's implementation run, its recovery runs and its comment-triggered runs share ownership. A run takes it when admitted and releases it when it ends, and the lease epoch fences every write of the run. Ownership is granted under the job queue's lock and fenced like job leases: the owner row is kept across release, and each grant raises its epoch, which only grows ([The Postgres store](job-queue.md#the-postgres-store)).
  - A run suspended at a human call, at `await_children` or at an event wait (the last planned, [#2415](https://github.com/mintswarm/mintswarm/issues/2415)) yields ownership to comment-triggered runs only. PR-triggered runs still wait, so a recovery run never moves a head under a pending PR approval.
  - While it has yielded, the run plans no jobs. Its suspended job stays blocked, and any write under its old epoch is refused. An answer or a completion of the children that arrives meanwhile is recorded against the suspended invocation.
  - When the comment-triggered run ends, the yielding run takes ownership back under a new lease epoch, and only then resumes from the recorded answer or completion.
  - At an event wait (planned, [#2415](https://github.com/mintswarm/mintswarm/issues/2415)), only review events are recorded against the wait while the run has yielded ([Pull request reconciliation](item-dag.md#pull-request-reconciliation)). On resume, a recorded review event ends the wait from the record, as a recorded answer resumes a human call, since a later read cannot judge an occurrence again. With nothing recorded, the check at the start of the wait runs again: its `since` and `known_reviews` are kept, and a state event that held while the run had yielded fires only if it still holds.
  - **A wait wins over a trigger** (planned, [#2416](https://github.com/mintswarm/mintswarm/issues/2416)). When a refusal event (`checks_failed`, `conflict` or `changes_requested`) arises on a PR whose owning run has an unblocked event wait naming that event, the wait takes it: the trigger admits no run, records nothing pending, and the event does not count against the trigger's `limit`.
  - **An event the wait does not name** (planned, [#2416](https://github.com/mintswarm/mintswarm/issues/2416)) is recorded as pending, oldest first, as the rule below records an event that arrives while another run owns the work item. The wait's timeout steps bound how long it stays pending, and on release it is checked again against the PR's current state.
  - **Handled events** (planned, [#2416](https://github.com/mintswarm/mintswarm/issues/2416)). When a wait ends with an event, a pending PR event of the same name on the same PR is dropped and logged as handled.
  - The refusal triggers stay as the fallback: a PR refused after its run has ended, or by an event that no wait named, starts its recovery pipeline.
  - An event that arrives while another run owns the work item is recorded as pending, oldest first. On release each is checked again against the subject's current state, and duplicates are coalesced: a PR event is dropped and logged when the PR has merged or closed or its head has moved past the event's head, and a comment event when the comment was deleted, the issue was closed, the issue no longer matches the trigger's type and labels, or the author no longer holds the named action.

  Planned ([#1418](https://github.com/mintswarm/mintswarm/issues/1418)), per-PR concurrency:

  - **`per: pr`** scopes ownership to the PR. It is legal only with a PR-subject trigger: `pr`, or `comment` with a `pr` subject.
  - **`group`.** Runs of pipelines in the same group on the same subject share ownership under the rules above: pending events oldest first, coalesced by head. Runs in different groups do not contend. An absent group is the subject's single default group, which keeps the meaning of `per: work_item`.
  - **Pending comment events on a PR.** On release, a pending comment event on a PR subject is checked again against the trigger's `pr` subject (`state`, `labels`, `source` and `base`), and dropped and logged when the PR no longer matches it, when the comment was deleted, or when its author no longer qualifies. A `/reopen` queued on a PR that is still closed therefore still matches a `state: closed` trigger.
  - **`cancel_on`** is legal only with `per: pr`.
    - **`head_moved`.** When the PR's head moves past a run's head, every run of the group on the older head is abandoned.
    - **`closed`.** When the PR closes, every run of the group is abandoned, except the run whose own `close_pr` closed it, as its recorded results in `run_results` hold (planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253); [job-queue.md](job-queue.md#the-postgres-store)). That run goes on to its root exit ([6.7](#67-effects-scopes-and-rewind)).
  - An abandoned run runs its rewinds ([6.7](#67-effects-scopes-and-rewind)), and its stale writes are fenced. The persistent effects of the [built-ins](#built-in-actions) are not undone.

### 6.9 Timeouts and interpolation

- **Timeouts on a human call site or an `await_event` call site** are an ordered list of steps, each `{ after: <duration>, then: [<chain>] }`. On an `await_event` call site they are planned with [#2411](https://github.com/mintswarm/mintswarm/issues/2411), and the single `timeout:` form is refused there (`timeout_form`, planned, [#2409](https://github.com/mintswarm/mintswarm/issues/2409)).
  - Durations ([Durations](#durations)) count in plane time from when the call's own job is unblocked, once its `before` hooks have ended: the human call's interaction job, or the event wait's job, from its listener's `since` ([The Postgres store](job-queue.md#the-postgres-store)).
  - Each step fires once, when its duration has passed and the call is still waiting. A step whose duration passes while an earlier step's chain runs fires when that chain has ended.
  - A step runs its chain, for example `escalate`, or `post_comment` to another person.
  - The wait goes on unless the chain ends in a control expression. If it does, the expression acts at the call site as any routing chain would, and the call's outputs are then absent ([6.5](#65-binding-and-definite-assignment)).
  - A `restart` in the chain, written there or issued by a call in it, ends the wait as soon as it acts, also when the guard cancels it or the barrier refuses it ([6.3](#63-control-expressions); planned, [#1253](https://github.com/mintswarm/mintswarm/issues/1253)). No answer or event can then reach the call.
  - Later steps chain the escalation, each firing after its own duration.
  - An event that ends an event wait while one of its timeout chains runs ends that chain first, as a person's answer does at a human call (planned, [#2411](https://github.com/mintswarm/mintswarm/issues/2411)).
  - Steps follow the same guard and reset rules as other chains ([6.4](#64-loops-and-termination)).

  ```yaml
  - call: approve
    as: approve_plan
    params: { action: approve_plan }
    timeouts:
      - { after: 2d, then: [escalate] }
      - { after: 5d, then: [{ call: post_comment, with: { body: { template: "Still waiting: {write_plan:plan}" } } }] }
  ```

- **Timeouts on an agent or `command` call site** are a single `timeout: <duration>`, which bounds each attempt's wall time. An attempt that runs out fails, and is retried like any failed attempt.

  ```yaml
  - call: run_gates
    timeout: 30m
  ```

- **Interpolation** substitutes an artefact's rendered prose body, never its frontmatter, as [Interpolation](#interpolation) spells it. It applies to:
  - agent instructions (artefact templates and instructions);
  - human prompts, such as `{$in.subject}`;
  - the `body` of `post_comment`, `open_draft_pr` and approval packages, through template bindings.

  Interpolating a data-only built-in kind renders its canonical human form, which code fixes per kind. Template bindings render prose and never frontmatter, and the formatting built-in `format_template` ([Built-in actions](#built-in-actions)) is the one place that reads artefact data by path, in Jinja's path form ([Templates](#templates); planned).

### 6.10 Room for forks and joins

- **The extension point** is a new entry kind in a call list: a parallel block of branches, each of them a call list, under the reserved key `parallel`.
  - A join closes the block, waiting for all branches or for the first to finish.
  - The join returns an outcome to the block, as a sequence does.
- **The first loader refuses a parallel block.** These invariants keep it possible:
  1. each branch runs in its own child frame, with its own counters and pass;
  2. a revision's identity includes its frame, so outputs of parallel branches never collide;
  3. references never cross a frame boundary, so branches cannot read each other's outputs before the join;
  4. work-item ownership stays with the run, and branches run inside it;
  5. effects are journalled per invocation, so rewind order stays defined per branch.

## The `check` tool

The checker is built:

- **Placement.** The language's types and its loader live in `domain::pipeline`, in [`crates/domain/src/pipeline/`](../../crates/domain/src/pipeline/). The types are built there: the checked scalar forms, agents, custom kinds, actions, call sites, chains, `rounds` entries, timeouts and check keys, and at the document level the root document, pipelines, triggers, import entries and `pack.yaml`. The serde types are the schema source: `cargo xtask schemas` generates the `definitions` schema (the root document) and the `pipeline-pack` schema (`pack.yaml`) into [`api/schemas/pipeline/v1/`](../../api/schemas/pipeline/v1/), and the `schemas-drift` gate keeps them equal to the types.
- **The command line.** The checker is a `mintswarm-runner tool` subcommand, beside `tool check otlp-boundary`:

  ```text
  mintswarm-runner tool check pipelines --definitions <dir> --packs <dir>… --config <file> [--settings <dir>]
  ```

  It runs on a definitions directory and the imported pipeline pack directories, with `--packs` repeatable. Each pipeline pack directory is laid out as [Location, includes and overrides](#location-includes-and-overrides) states. The loader's input holds each directory's documents, parsed, and every file in it with the sha256 of its bytes and the bytes themselves, which phase 2 reads a kind's schema from.

  `--config` and `--settings` are the sources of the project values the loader checks against, the tracker action names and the settings tree, which `read_load_context` in `crates/config` reads. `--settings` names the settings location's directory: its `settings.yaml` with its repository settings documents, or else its `config.yaml`. Without `--settings`, the settings come from the directory holding `--config`. The project's ceiling is the `ceiling.yaml` in `--definitions`, with or without `--settings`, which `read_ceiling` in `crates/config` reads; without that file the ceiling is open. A `ceiling.yaml` that is YAML but no ceiling, that has no content or that is not a plain file, such as a symbolic link, is the loader error `bad_ceiling`, which the tool reports also when the definitions hold no document.

  With `--settings` the tool also builds the [permission policy](permissions.md#the-pinned-policy), from the stage files and the ceiling in `--definitions` and the permission tree `permissions/` in `--settings`, also when the definitions hold no document or do not compile. It prints one line per error of the policy; an error that the pin tolerates is a line that starts with `warning: ` and leaves the exit code as it is. It does not build the policy when a source is refused: a refused ceiling, or with a `not_plain_file` line what is no regular file in a stage file's place, an entry of the permission tree that is neither a regular file nor a directory, and a `--definitions` or `--settings` directory that is itself a symbolic link, also when it is given with a trailing `/`. A `.git` entry in either directory and links above it are accepted. Nor does it build the policy when a disk that ignores letter case finds a stage file, the ceiling or the permission tree only under another case, which is a `wrong_case` line that names both spellings. A stage file that does not parse is a `stage_invalid` line. Without `--settings` nothing of this is read.

  When the definitions load, the tool also reads the compiled program back from its canonical bytes and compares the two. It exits 0 when the definitions load and their program reads back equal, or when they hold no document and the ceiling is not refused, and, with `--settings`, the policy has no error but warnings; 1 with one line on stdout per loader error, naming its file, entry and call path, or with the one line `the compiled program does not read back: ` and why; and 2 with one `check pipelines: ` line on stderr on unusable input: a bad argument, a `--config` that does not parse, or a directory or file it cannot read, YAML that does not parse and a permission tree it cannot read among them. A YAML document that nests more than 120 levels, or whose aliases and tags repeat more than 10,000,000 bytes of text, does not parse.

  The loader keeps a program's calls within the 128 levels the program's JSON reader takes, so the read-back line comes only from a settings value the program copies that nests deeper.
- **The gate.** The tool backs the `pipelines-check` gate in `.mintswarm/config.yaml`, which builds `mintswarm-runner` and runs the tool on this repository's `.mintswarm/` definitions, with the empty `build/pipeline-packs` as `--packs`. That directory stays empty until [#1255](https://github.com/mintswarm/mintswarm/issues/1255) gives a pipeline pack repository. When the settings location is outside the checked tree, the gate passes the settings location's directory as `--settings`. For this project it passes `--settings .mintswarm`, so the policy build runs on the permission tree.
- **The phases.** Each phase stops with every error it found, and each error names the file, the entry and the call path:
  1. parse every document against the schema, refusing unknown keys, and refuse an entry that nests more than 110 mappings and lists (`nested_too_deep`), named by the path of `as` or `call` names down to that place, before it is read;
  2. resolve imports and names: refuse a reserved word as an entry name or an `as:` name ([Reserved words](#reserved-words)), merge each category into one namespace, match each import to the given packs as [One namespace](#documents-and-names) states (`missing_pack`, `duplicate_pack`, a tag naming another pack, and `imports` in a pack's document refused), and refuse a duplicate name, a missing name, a missing file and a pack's listed document that it does not hold. A missing file is `missing_file` on the document that references it, naming the entry and, as a related place, the missing file. Last, every custom kind's `frontmatter.schema` that the listing serves is read from its origin's bytes and compiled, never retrieving a reference: a schema whose bytes the input does not hold is `missing_file`; bytes that do not hash to the listing's sha256 are `digest_mismatch`; bytes that are not JSON, a `$schema` other than 2020-12, a document the bundled 2020-12 meta-schema refuses, or a schema that does not build are `invalid_schema`; and each `$ref` or `$dynamicRef` at a schema position that does not start with `#` is one `external_ref`, carrying the reference's JSON pointer and value. A reference held as data, under `enum`, `const`, `default` or `examples` or as a property name, is not a reference, and one under a keyword the walk does not visit fails the build as `invalid_schema`. These schema errors name the schema file, the kind, and the document that defines the kind as a related place;
  3. substitute load-time parameters, expand sequence call sites into call paths, within the [expansion limits](#load-time-parameters) of 2,000 calls and a depth of 24 (`too_many_calls`, `nested_too_deep`), and refuse a cycle in sequence nesting. An integer is admitted only at a built-in's threshold parameter, and a `$setting.<path>` that would reach a `who`, a placeholder or a `with` binding is refused ([Load-time parameters](#load-time-parameters)). Planned with [#1448](https://github.com/mintswarm/mintswarm/issues/1448), it also expands template includes, refusing a cycle in the include graph;
  4. type check bindings against declared kinds, including the frontmatter-typed inputs of built-ins ([6.5](#65-binding-and-definite-assignment)); providers against the closed list; cross-run refs against their candidate origins; calls against the built-in signatures, `check_verdict`'s flat `with` against its assessment's inputs included; `type: action` values against their declared outputs; outcome keys against known outcomes; a human action's `who` against the pinned `tracker.actions` names; and each built-in mode or threshold argument against the factory settings. The loader reads those names and settings from its context, which `LoadContext::from_config` in `crates/config` builds from the config's `tracker.actions` and copies from `settings.yaml`, through `LoadContext::from_documents`, the same document-level builder the tool uses. `LoadContext::from_config` also supplies the config's ceiling, which phase 9 reads; `LoadContext::from_documents` leaves it open, and the tool adds the one in `--definitions`. `LoadContext::from_documents` also fills the compiled program's resolved settings, which the program's description below lists, from `settings.yaml` and the repository documents; the tool's settings directory gives it only the `settings.yaml` keys. A `$setting.<path>` the settings do not hold is `unknown_setting`, a mode or threshold argument of another type, literal or read through a path, is `param_type`, and a `$setting` at any other built-in parameter is `param_form`. A literal or a `$setting` given at a call that phase 3 cut is checked the same way against every built-in parameter its parameter reaches, directly or passed on through other actions' parameters. Each call of a built-in that takes a mode or a threshold keeps both resolved, with their references, in the intermediate representation, keyed by call path and site. Every declared kind name, and every custom kind's `builtin`, must resolve, whether or not the action is called, and a human action that nothing calls must have a literal `who` among the names. Once per definition too, it checks outcome fields, evidence and `approves`: a kind's `outcome` field without a root `properties.<field>.enum` of strings, or on a kind without a `schema` frontmatter, is `outcome_enum`; an enum value that an agent, command or human action outputting the kind does not declare is `undeclared_outcome` (a sequence's outcomes are its own, so it is not checked); an action with more than one required output whose kind has an outcome field, a `required_when` output counting as required, is `outcome_outputs`; an action output of a provided kind is `provided_output`; the evidence declarations are checked as [6.6](#66-passes-revisions-and-evidence) states; and a human action's `approves` entry that is not one of its known outcomes is `approves_outcome`, and an `approves` that lists every known outcome is `approves_all` ([Action kinds](#action-kinds)). A project entry that replaces a pack entry is checked at every call path that calls it, and equal findings fold into one error: a kind mismatch on the action, the input and its declared kinds, naming each call path with the kind bound there, and any other finding on the action, the input or output and the offending value, naming each call path. A `{ provided: origin_run }` in a pipeline with no opening run ([6.5](#65-binding-and-definite-assignment)) is `no_opening_run`, and its ref is then not checked against candidate origins. Planned with [#1418](https://github.com/mintswarm/mintswarm/issues/1418), it also checks:
     - the file position of `format_template`, resolved after parameter substitution ([References](#references)), with each template parsed ([Templates](#templates));
     - each `format_template` binding's `path:` parsed, for its form only ([Values and paths](#values-and-paths));
     - `set_check_run` names starting `mintswarm/`;
     - `post_review`'s `lines` bound only to the `texts` output of a `format_template` call rendered with `each`;
     - `item` and `index` refused under `with` on a `format_template` call with `each`;
     - `{ provided: pr }` only in pipelines with a PR-subject trigger;
  5. check routing: exhaustive sequence outcomes, positions only on call sites of the root's call list and in their direction, `restart`, `skip_to` and `exit` only on call sites, a control expression only last, the legality of `reset` and of `do_step` per call site, and no control expression in a trigger's `exceeded` chain or below it ([6.2](#62-routing), [6.3](#63-control-expressions), [6.8](#68-triggers)). The resolved routing of every call path, each outcome and status with the call site, action or `default` it comes from, is kept for the later phases and the program;
  6. check termination: guards on backward transfers (`unguarded_transfer`), counter rank and the reset graph (`unknown_counter`, `reset_rank`), the shape of `exceeded` chains (`exceeded_reentry`), and the acyclic invocation graph (`invocation_cycle`). Each call list's counters, with their guards and ranks, and its guarded transfers are kept in the intermediate representation;
  7. check definite assignment and revision position, including cross-run refs in each candidate origin ([6.5](#65-binding-and-definite-assignment), [6.6](#66-passes-revisions-and-evidence)): a required input that may be absent or stale on some path to its reader (`unassigned_input`), an optional input that no path produces (`unproduced_input`), a template or prompt placeholder that names nothing (`unknown_reference`), a `required_when` that names no input (`unknown_required_when`), a cross-run ref with no candidate origin reaching its provider (`cross_run_ref`), and one that a reaching candidate may leave unassigned (`cross_run_unassigned`). Its rules cover every chain, `rewind` chains and a trigger's `limit.exceeded` chain included. Each frame instance's per-exit assigned sets, the points where it reaches `open_draft_pr` and `rematch`, the revision position of every reference it reads, and the declared outputs a sequence instance's call requires but leaves unassigned on some path to `done` (`unassigned_on_done`) are kept in the intermediate representation, held instances of one sequence at one call path sharing one joined entry;
  8. check well-formedness:
     - **reachability** (`unreachable_call`): every call site is reachable, searched over the report's flow graph (phase 10) from the same entries, once per outermost call path. An action's own `outcome` or `on_status` chain counts only where its call's resolved routing picks it, so a chain that a call site overrides is never unreachable, and neither is a call below it. A `rounds` entry's `exceeded` chain is reached only through a `restart` it guards;
     - **a way out** (`no_way_out`): every human call has at least one known outcome whose routing leaves the wait other than by a `restart` onto the human call's own call-list position: falling through, `skip`, `skip_to`, `exit`, `stop`, or a `restart` to an earlier call site. Timeouts are optional;
     - **sequence outputs** (`unassigned_sequence_output`): every declared output that a sequence instance's call requires is assigned on every path to its `done`, read from phase 7's `unassigned_on_done`. An output is required unless it is `optional`, and one with `required_when` only where the call site binds that input. The error names the sequence and the output, at its first instance path;
     - **triggers** (`ambiguous_trigger`, `duplicate_trigger`): issue triggers are unambiguous under [6.8](#68-triggers)'s precedence, naming both pipelines;
     - **`pr` trigger keys** (`trigger_keys`, `unknown_check`): every `pr` trigger takes events of one class, and its `check`, `action` and `sender` stand as [6.8](#68-triggers)'s `pr` table states, one `trigger_keys` per broken rule, naming the pipeline. A `check` that no call outside the check-event pipelines carries is `unknown_check`.

     Planned with [#1418](https://github.com/mintswarm/mintswarm/issues/1418), it also checks:
     - **lifecycle pairs:** `per: pr` and `cancel_on` appear only where they are legal ([6.8](#68-triggers));
     - **unambiguous groups:** no two pipelines in one concurrency group can match the same event;
     - **no label cycle:** the label graph has an edge from pipeline P to pipeline Q when P's program reaches `add_label` or `remove_label` with a label that Q's trigger fires on, and a cycle is a load error. Labels are load-time strings, so the graph is static;
  9. check security:
     - **credentials under command** (`credential_under_command`): no provider that the provider table flags `credential_bearing` reaches a `command` action, directly, through `$in.<name>`, through a template placeholder, or through `check_verdict`'s flat `with` into a command or sequence assessment, every chain of the assessment included. The table is a parameter of the check, so the rule covers any provider that later carries the flag. An assessment's definition is read unsubstituted, so a `$param.<name>` binding inside it, and a nested assessment written as `$param.<name>`, are not followed;
     - **merges only through the `merge` built-in** needs no check of its own. It is enforced by the reserved built-in names, which no project or pack entry may take ([Reserved words](#reserved-words)), plus the [#952](https://github.com/mintswarm/mintswarm/issues/952) §9.4 credential boundary: merging into the work branch is the keeper's, done by the plane's deterministic code, and agent and command actions hold no merge credential. This is the maintainer's decision of 2026-12-10 ([#1242](https://github.com/mintswarm/mintswarm/issues/1242#issuecomment-7574274836));
     - **capability within the ceiling** (`CapabilityBeyondCeiling`): an agent with the agent key declares no capability outside `ceiling.capabilities` ([Permissions](permissions.md#agent-capabilities)). Each agent beyond the ceiling is one `capability_beyond_ceiling` in the file that defines it, naming every such capability and every call path that uses the agent. Assessments are followed, nested ones and those given as `$param.<name>` included: an agent that an assessment runs, at any depth, is used at the path of the `check_verdict` call. A `$param.<name>` is followed with the value each call gives it, so a call that gives another value is not named. An agent that nothing calls is checked too, and so is an imported pack's;
     - **a well-formed ceiling** (`BadCeiling`): `ceiling.yaml`, loaded through its home, parses against its schema ([Permissions](permissions.md#the-ceiling)). A ceiling that does not is one `bad_ceiling` on `ceiling.yaml`, and no agent is then compared with it;

     The policy build, `build_policy`, is not part of compilation: the compiled program stays definitions-only, and the build runs at pin, in the gate with `--settings` and in the settings check (planned, [#1862](https://github.com/mintswarm/mintswarm/issues/1862)), as [Permissions](permissions.md#the-pinned-policy) describes.
  10. report, per pipeline, the safeguards it leaves out, its `dangerously-auto` call sites and the resolved [lifecycle state](#lifecycle-state) of every non-sequence call path, refusing a call that resolves to none (`no_state`). It reads only what phases 1 to 6 keep. Each safeguard is a fixed rule over the pipeline's flow, searched from its first call and from its trigger's `limit.exceeded` chain, with a hook's failure as a status of its call site ([6.2](#62-routing)). A guard counts only when its run completes with an outcome: a guard that fails, cannot proceed or times out, whose `on_status` or `timeouts` chain lets the run go on, is not passed, and neither is a sequence holding a guard when the sequence's status lets the run go on:
     - **no review before merge:** some path reaches a `merge` call without passing a `check_review` or `check_verdict` call;
     - **no approval before implementation:** some path reaches a call that resolves to `implementing` without passing a human call that resolves to `awaiting approval`;
     - **`dangerously-auto`:** every `check_verdict` call whose mode, literal or read through a `$setting` reference, resolves to `dangerously-auto`, listed by call path.

  Planned with [#1616](https://github.com/mintswarm/mintswarm/issues/1616), the phases also check the `check` key's load rules ([Check runs of a call site](#check-runs-of-a-call-site)).
- **Limits.** The loader refuses definitions before their load runs out of memory, time or stack:
  - **Phase 1:** an entry nests at most 110 mappings and lists.
  - **Phase 2:** every automaton a kind schema's `pattern` builds, each part of a pattern with leading lookaheads included, holds at most 1,000,000 bytes, or the schema does not build (`invalid_schema`).
  - **Phase 3:** the [expansion limits](#load-time-parameters), 2,000 calls over one load and a depth of 24.
  - **Phases 2 to 10:** one load spends at most 10,000,000 units on what the phases copy and follow. A call is followed more than once: once per outcome whose route reaches it, once per restart that runs an `exceeded` chain holding it, and again in each pass of a fixed point, so a few written calls can make many. Each thing is paid for before it is made, and the first payment past the budget is one `expansion_too_large`, in place of the phase's other errors, at the place being worked on: the call followed, the call written, the definition or the kind.

    | What is paid for | Units |
    | --- | --- |
    | A byte of copied data, measured as its JSON | 1 |
    | A byte of a kind's schema file, for each kind that names it | 16 |
    | A pattern in a schema file, and each `(` and backreference in it, for each kind that names the file | 200,000 |
    | A step: a definition of the namespace, a name resolved, a use of a parameter, a kept `restart`, a followed or wired call, each of its outcomes, timeout steps and `rounds` entries, a followed restart, a checked binding or placeholder, a declared output, a cross-run ref judged in one candidate origin, a frame visited for it, an exit paired with a declared output | 100 |
    | A state of phase 7 copied or joined | 1, and 1 per four outputs it holds |
    | An entry of a chain phase 7 walks | 1 |
    | An action entered by phase 9's walk over assessments, or each input bound for it when there are more | 1,000 |

    Phase 2 pays for each definition it merges, each name it resolves and each kind schema it reads, its patterns before they are built; phase 3 for each use of a parameter and each call site and definition it copies; phase 4 for each call site it checks and each cross-run ref in each candidate origin; phase 5 for each call's routes; phase 6 for each `restart` it keeps and each name passed on through a parameter; phase 7 for each call and restart it follows and each state it copies; phases 8 and 10 for each call wired into the flow graph; and phase 9 for each action its walks enter and each place it keeps.
  - **Phase 7:** the depth of 24 also holds for the calls and restarts open at the same time, so a chain of guards whose `exceeded` chains restart one another is `nested_too_deep` as nested calls are.
  - **Findings:** a phase's list of errors ends once their text passes 10,000,000 bytes, counting 100 more for each error and each related place; the first error is always kept, and a cycle's message lists its paths while there is room and says how many more there are.

  The output is the compiled program, which `compile` in `domain::pipeline::load` builds once every phase passes. It holds:
  - one entry per call path, listing each occurrence there with its substituted call site (its bindings and timeouts), reach and limit level, resolved routing and substituted action instance, and, once per call list it runs in, its guards with their counters and ranks and its lifecycle state. Two sequences that meet at one path, a call-list row and a chain call, can hold an identical site, which is one occurrence whose counters and enclosing state differ between the two call lists;
  - each `check_verdict` occurrence's resolved mode and threshold, with the `$setting` references they were read through, where the site gives them;
  - each call list's sites, in order, and its ranked counters, keyed by its path and the sequence call site that expands it;
  - every action, agent and custom kind of the namespace, by name;
  - the **kind check** of every output of every namespace action and of every built-in it calls, by action and output name: `Builtin` with the built-in kind, or `Custom` with its frontmatter check (`Empty`, `Builtin` with the data message's name, or `Schema` with the schema file's sha256, the value of its manifest entry), its template's sha256 and its outcome field. The runner's check of each output's artefact against it is planned with [#1248](https://github.com/mintswarm/mintswarm/issues/1248), through `PinnedSchema` in `domain::pipeline::schema`, the type phase 2 compiles schemas with;
  - each pipeline's trigger and state;
  - each pipeline's load report;
  - the **resolved settings** it reads: `pipeline.agent`, `pipeline.non_production` and each key of `pipeline.gates`, kept from the document the home table homes it in. The `settings.yaml` keys, `pipeline.agent` and `pipeline.gates.agent`, `summary` and `report`, are held once, and the repository keys, `pipeline.non_production` and the other `pipeline.gates` keys, are held per repository by its repo key. Values are JSON as written; a null or absent key is left out, and so is a repository that holds none;
  - the **manifest**: every file the merged namespace references, from agent and agent-action fragments and from custom kinds' frontmatter schemas, templates and instructions, keyed by full reference. A pack-local reference is written in full, `@<owner>/<pack>/<path>`, in the namespace and so in the program, so each key is a reference the program itself writes. Each entry gives the origin that serves the file, the project or the pack with its version, its path there and the sha256 its listing gives. An override at `pipelines/overrides/<owner>/<pack>/<path>` serves every pack file it names ([Location, includes and overrides](#location-includes-and-overrides)). It is built from the merged namespace, so a replaced pack entry's files are not in it, and a listed file that nothing references is left out without an error. A call site's `check.title` and `check.summary` templates join the manifest with [#1616](https://github.com/mintswarm/mintswarm/issues/1616).

  It is serialised as JSON with every object's keys sorted and no whitespace, lists whose order comes from the walk sorted by their items' bytes. Its sha256 covers every definition, the kind checks, the resolved approval settings, the resolved settings and the manifest. Definitions are held without the files that define them, so moving a definition between files leaves it unchanged, while moving a referenced file or changing its bytes changes it. The `pin` job compiles a work item's definitions at its definitions commit, against its settings commit and the ceiling at its definitions commit, and stores the program as a blob under that sha256, which the item's pins record ([Pins](projects.md#pins)).

  The program is read back from its canonical bytes (`CompiledProgram::from_canonical_bytes`). The program read equals the compiled one, and bytes in any other form are refused with a typed error, such as bytes with other spacing, with an unknown key, or with a sorted list in another order or with a repeated item.

  **A call place** (`CallPlace`) names one call in a frame. It holds the frame's pass, the call site in the frame's call list, and one step for each chain between that site and the call. A step names the chain and the call's index among all entries of the chain. An `after` step also holds the outcome still to be dispatched, an `exceeded` step the guarded call site and the index of its `rounds` entry, and a `rewind` step which run of the chain it is. For example, in the frame's second pass the call site `j` restarts `a`, whose second `rounds` entry is exhausted, and this is the first call of that entry's `exceeded` chain:

  ```json
  {"pass":2,"site":"j","steps":[{"chain":{"exceeded":{"guarded":"a","rounds":1}},"index":0}]}
  ```

  A place is resolved from a frame by following its steps through the program. The result is the call, its occurrence, the entries that follow it in its chain and, for a sequence, the frame it expands to. A run's root frame comes from the pipeline's name, and every other frame from its parent frame and the place that entered it. A place exists only for a call of a run, so the calls of a trigger's `limit.exceeded` chain have none.

  An `exceeded` step stands below the call that issued the cancelled transfer, though the call path runs through the guarded call. When the transfer out of an `exceeded` chain is exhausted too, there are two cases:
  - the `restart` is written directly in the `exceeded` chain: the new step replaces that chain's step, since no call of that chain issued the transfer;
  - the `restart` is issued by a call in the `exceeded` chain: the new step is added below that call.

  An occurrence is not enough to name a call, because calls from different chains share one when they agree on path, site, reach and limit level. With `x: [fix, { restart: a }]` and `y: [fix, stop]` on one call site, both calls of `fix` are one occurrence, yet the first is followed by the restart and the second by the `stop`. Nor is a call place what an occurrence holds once per call list (`ProgramPlace`): that is the occurrence's guards and state in one frame, the same for every call that shares the occurrence there.
