# Factory metrics and facts

mintswarm measures itself from facts: small records of what happened to an item, written from the first dogfooding journal line onwards to the journal as OTLP/JSON lines, OpenTelemetry's spans and log records. mintswarm sends no fact anywhere: delivering the journal to any other store is the job of an external process, which may copy a line more than once, so readers fold copies by id. The plane keeps the facts it is given in its [facts table](#the-planes-facts-table) and serves them only on request; it pushes nothing. This document describes the fact model, the journal, the plane's facts table, provenance, the ids, activity rules, the run harvest, the reports, and the plane's log and the runner's log, which hold no facts. Every figure a report shows is derived from the facts by one Rust definition in `rules::metrics`, whose rustdoc is the only place figures are defined. The keys, value sets and kinds are defined once, as Rust types in `domain::facts` ([`crates/domain/src/facts.rs`](../../crates/domain/src/facts.rs) and its submodules; `cargo doc -p mintswarm-domain` renders them), and the JSON Schema [`api/schemas/fact.schema.json`](../../api/schemas/fact.schema.json) is generated from those types. The schema is the place for attribute keys and values; the envelope keys, which carry a fact's envelope in its OTLP record, are declared in `domain::facts::envelope`. Read them there; this document does not restate them. The design is in [#412](https://github.com/mintswarm/mintswarm/issues/412).

## The fact model

- **An item** is one tracker issue. Each item is one OTLP trace, and its root span runs from the issue's creation to its landing.
- **A fact kind** is either a span below the root (a stage run, a model turn, a tool call, a phase, a wait) or a log record attached to the root or to one of those spans (a run started, a decision requested or taken, a PR opened, a state change and so on). `domain::facts::FactKind` lists every kind with its OTLP signal, its span or event name, what it attaches to and, for a log, its natural key. The schema carries the same metadata as an `x-otlp` annotation on each kind.
- **Operational facts** are the log kinds `dispatch`, `error`, `retry` and `rate_limited`, which the plane writes about its own acts on an item: a dispatch and its reason, an error, a retry and a rate limit hit. Each attaches to the stage run it concerns or to the item's root. The dispatch reason, the error class and the limit are open sets of strings. The kinds were added at catalogue version 2; their keys and natural keys are in `domain::facts::FactKind` and `api/schemas/fact.schema.json`.
- **A transition's cause:** `state_changed` may carry `mintswarm.state.cause`, what caused the transition (`delivery`, `sweep`, `approval` or `session`), and `mintswarm.state.delivery`, the id of the webhook delivery that caused it. Both were added at catalogue version 3 and neither is in the kind's natural key, so the fact id does not depend on them. A missing cause, as on a reconstructed fact or one written before version 3, means unknown.
- **The serde form** (`domain::facts::Fact`) is what a writer hands to the journal. It is tagged by `kind`, and its envelope holds:
  - `item`: the item's tracker host, repository, number, kind and components;
  - `time` for a log, or `start` and `end` for a span, in Unix nanoseconds;
  - `concerns`: for a log, the span it attaches to (absent for the root); for a span, its own `local` parts and its parent (absent for the root). A log's `concerns` must match what its kind attaches to: absent for a kind that attaches to the root only, present for one that never attaches to the root, and naming a span of an allowed kind. Deserialising a `Fact` and the schema both check this;
  - `links`, on spans only: span links, such as a stage run's trigger or a child item's parent;
  - `attributes`: the kind's attributes, as one flat object of OTLP attribute keys.
- **Attributes** are grouped. A group such as provenance, the run or the token counts is one Rust type that several kinds hold as a field, so every key is declared by exactly one type. Each kind and group rejects keys it does not declare, and every closed value set is a Rust enum.
- **Semantic conventions.** `gen_ai.*` and `system.*` keys are used as the OpenTelemetry semantic conventions define them; the pinned version is the scope's `schema_url`, `domain::facts::SCHEMA_URL`.
- **Keys are frozen once written.** A renamed key would force readers to keep an alias, so keys and values only ever add. Each addition from the first written fact on raises `domain::facts::CATALOGUE_VERSION`, the version of the `mintswarm.facts` instrumentation scope every fact is written under. A reader accepts every scope version from 1 up to the `CATALOGUE_VERSION` it was built with, and checks an older record against its encoding at that record's own version; it refuses 0, a higher version, and any text that is not a decimal number without sign or leading zero.
- **The schema** is regenerated with `cargo xtask schemas --api api`; the `schemas-drift` gate runs `cargo xtask schemas --check --api api --attributes .gitattributes --vendor-script api/proto/opentelemetry/vendor.py`, which fails when the committed file differs from the types. It uses only `type`, `enum`, `const`, `required`, `properties`, `additionalProperties: false`, `oneOf` on `kind`, `items`, `minimum` and `pattern`, plus the `x-otlp` annotation, so a small validator can check facts against it.

## Journal lines

One fact is one journal line: the OTLP/JSON form of one export request, with one resource, one scope and one record, as `proto::otlp` writes it. The fact's envelope (its `concerns`, a span's parent, a link's target) is carried as the `domain::facts::envelope` keys, so `proto::otlp` reads a line back to the exact fact it was written from. A runner's `Facts` request may hold several records, which `proto::otlp::split` divides into one-record requests that are each decoded on their own. The format is defined by the rustdoc of [`crates/proto/src/otlp.rs`](../../crates/proto/src/otlp.rs), which `cargo doc -p mintswarm-proto` renders, and pinned by its golden lines in `crates/proto/tests/fixtures/otlp/journal.jsonl`. The `pr_merged` example:

```text
{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"mintswarm-session"}},{"key":"service.version","value":{"stringValue":"0.1.0"}},{"key":"service.instance.id","value":{"stringValue":"00000000-0000-4000-8000-000000000001"}},{"key":"host.name","value":{"stringValue":"host.example"}}]},"scopeLogs":[{"logRecords":[{"attributes":[{"key":"mintswarm.item.tracker","value":{"stringValue":"github.com"}},{"key":"mintswarm.item.repository","value":{"stringValue":"mintswarm/mintswarm"}},{"key":"mintswarm.item.number","value":{"intValue":"412"}},{"key":"mintswarm.item.kind","value":{"stringValue":"implementation"}},{"key":"mintswarm.item.components","value":{"arrayValue":{"values":[{"stringValue":"domain"},{"stringValue":"api"}]}}},{"key":"mintswarm.fact.id","value":{"stringValue":"db63123d3cce46e88f34b2ad5b9da373"}},{"key":"mintswarm.provenance","value":{"stringValue":"live"}},{"key":"mintswarm.provenance.source","value":{"stringValue":"session"}},{"key":"mintswarm.pr.number","value":{"intValue":"531"}},{"key":"mintswarm.pr.authored_by","value":{"stringValue":"factory"}}],"eventName":"mintswarm.pr.merged","spanId":"37918123b9c931f3","timeUnixNano":"1764151200000000000","traceId":"fb343d9dee5c0c0dde897ba9e839efff"}],"schemaUrl":"https://opentelemetry.io/schemas/1.40.0","scope":{"name":"mintswarm.facts","version":"3"}}]}]}
```

## The journal

The journal is where every writer appends its facts, and this section is the specification they all follow.

- **Location:** `~/mintswarm-data/journal/`; `MINTSWARM_JOURNAL`, when set and not empty, overrides the directory. A writer creates the directory and its parents when they are missing.
- **Per-day files:** `<YYYY-MM-DD>.jsonl`, named by the UTC day of the write, not the day of the fact. Each line is one journal line as above, ending in `\n`.
- **The lock protocol:** a writer appends one line at a time, under the lock file `<journal>/.lock`:
  1. take an exclusive `flock` on `.lock`, blocking until it is free;
  2. choose the UTC day, and so the day file, only under the lock;
  3. open the day file with `O_WRONLY | O_APPEND | O_CREAT` and read its length;
  4. write the whole line and its `\n` in one `O_APPEND` write; if the write fails or is short, truncate the file back to the length read and report the failure;
  5. `fsync` the day file;
  6. release the lock.
- **Readers** skip a trailing partial line and report it. A fact may be written more than once, for example live and reconstructed, so readers fold copies by id. The plane's [facts table](#the-planes-facts-table) stores each exact copy once, by the SHA-256 of its bytes, and keeps copies that differ, which `rules::metrics::fold` folds on read. The reader, `proto::otlp::journal::read`, shared by the runner and the plane, takes no lock: it is a lazy iterator over the day files, newest first, reading each whole only when it reaches it, and it skips and reports, without failing, a trailing partial line and a line that does not decode. Each line it decodes comes with the `Export` it was decoded from.
- **The one append path** is the runner's `journal` module (`crates/runner/src/journal.rs`); every writer appends through it. `mintswarm-runner tool fact append` writes one fact through it, with `--repo --issue --base` its item read from the tracker; `tool fact end` a stage run's spans (see "Run harvest"); `tool fact sweep` the reconstructed stage-run, phase, turn and tool-call spans of runs with no end (see "Fact sweep"); `tool fact request`, `tool fact decision` and `tool fact root` a decision request, a decision and an item's root; and `tool field state set`, `tool pr open` and `tool ship` the `state_changed` and `pr_opened` of their own writes. The dogfood scripts and the session skills reach it only through these subcommands (see "Who records what").

## The plane's facts table

The plane keeps the facts it is given in its own append-only table, apart from the [job log](job-log.md), and serves them only on request.

- **Where it lives:** `PgFacts` in [`crates/core/src/facts.rs`](../../crates/core/src/facts.rs), with every SQL text it sends; the migration `crates/core/migrations/mintswarm/migrations/20261229080711_facts.up.sql`; the tests of an append in the caller's transaction in [`crates/core/src/facts/in_tx_test.rs`](../../crates/core/src/facts/in_tx_test.rs) and the Postgres tests in [`crates/core/tests/facts_pg.rs`](../../crates/core/tests/facts_pg.rs). The byte codec is `proto::otlp`'s `to_bytes`, `from_bytes`, `decode_bytes` and `sha256`, so core names no OTLP type.
- **The rows:** one per one-record export request: `feed_id`, a UUIDv7, the primary key; `signal`, `span` or `log`; `item`, the item's key as `<host>/<owner>/<repo>#<number>`, indexed with `feed_id`; `sha256`, the 32-byte SHA-256 of the bytes, under a unique index; and `bytes`, the request's protobuf bytes.
- **The feed id:** each append locks the one-row `facts_head` `FOR UPDATE`, makes the ids after the head's, inserts and advances the head to the greatest id stored, in one statement. A second appender waits until the first commits, so `feed_id` order is commit order, as the job log's [sequencing](job-log.md#sequencing) is.
- **Dedupe and refusals:** an append splits its requests into one-record requests, as `proto::otlp::split` does. A record whose fact does not decode is refused, with its request and its place in it, and the other records are stored. The insert is `ON CONFLICT (sha256) DO NOTHING`: an exact copy is stored once and reported as already there, and a copy that differs, such as a live and a reconstructed one, gets its own row. The append reports how many records it stored, how many were already there and which it refused.
- **The read:** `PgFacts::page` returns the committed rows after a feed id, in feed order, at most a page, as bytes with their signal, and `PgFacts::every` reads every row in feed order, page by page, until a short page.
- **The lock rule:** `facts_head` is the last lock a transaction takes but the job log's head: after the queue's lock and every row lock, and immediately before the first call that takes the job log's head ([rule 3](job-log.md#the-append_in-contract)). `PgFacts::append` appends facts alone, in a transaction of its own.
- **Plane acts:** a plane job's handler returns the facts of its act with its `Done`, or with its `HandlerFailure` when the attempt fails, and the executor appends them in the job's completion or failure, through `PgJobQueue::complete_with_facts` or `PgJobQueue::fail_with_facts`, in the queue's locked transaction ([rule 3](job-log.md#the-append_in-contract)). `fail_with_facts` takes a builder of the failure's facts, which it calls after the fail with the queue's retry decision, the failed attempt's number and the transaction's plane clock, the kept reading taken after the lock was granted, and whose records it appends before the job log's head; a stale fence never calls it. A completion or failure that does not commit stores none of them, and one whose fence is stale appends none. The records an append refuses are reported as the executor event `facts_refused`, with their count, and the end commits all the same. `crate::facts::plane` builds these facts with provenance `live` and source `plane`, keyed by the tracker and the issue number the caller gives, the job's own number by default; its tests are in [`crates/core/src/facts/plane_test.rs`](../../crates/core/src/facts/plane_test.rs), and those of the queue's appends in [`crates/core/src/queue/facts_test.rs`](../../crates/core/src/queue/facts_test.rs).
- **No retention:** nothing prunes, updates or deletes a row of either table, and the job log's retention never reads them.
- **The import:** `mintswarm-server facts import --journal DIR`, in [`crates/server/src/facts_import.rs`](../../crates/server/src/facts_import.rs), loads the journal's day files into the table. It reads every day file through `proto::otlp::journal::read` before it stores anything, then stores through `PgFacts::append`, one append per day file, oldest day first and each day in line order, so feed order is journal write order while nothing else appends meanwhile. A second import stores nothing. Its report and exit codes are in the [server's README](../../crates/server/README.md#importing-the-fact-journal-with-facts-import).

## Who records what

Each fact has one writer, so no event is recorded twice under different ids; a writer that runs again derives the same ids. A writer records its facts after the tracker writes they describe, every call runs even when one fails, and a fact not recorded is reported, never undoing the write: the Rust tools exit 1 or 2 with a line naming the write, the dogfood scripts exit 3, and the session skills refuse `fact-not-recorded` after their last tracker write.

- **The session:** `stage_run_started` at each dispatch, with the agent's id as the run id, and `tool fact end` on its return; `tool fact sweep` at session start and before each metrics report, for the runs it forgot to end or never recorded as started (see "Fact sweep"); `confidence_scored` from each judge's result; `picked_up` at an item's first dispatch; `intervention` when it relays a steer, overrules an assumption or relays a human review; `regression_linked` at triage; a question round's `decision_requested` (`--kind question_round`) with the `wait_started` it opens, and on the answer its `decision_taken` (`--verdict answered`) with the `human` `wait` span from the question round to the answer; any other decision given in the session, `round_cap` answers included, before acting on it; and the root of a `Refs` issue when it closes after its external steps.
- **`tool field state set`:** `state_changed`, from the value it replaced to the value written, with cause `session`, when the write changed the state.
- **The plane's state-sync:** `state_changed` for each `msw-state` value it writes, from the value it replaced, with cause `delivery` (and the delivery's id when one delivery planned the evaluation) or `sweep`, in the `evaluate` job's completion or failure ([state-sync.md](state-sync.md#write-path)).
- **`tool pr open` and `tool ship`:** `pr_opened`, authored by the factory, for the issue the PR is for.
- **`tool fact request`, `decision` and `root`:** the writers the scripts call. `request` writes `decision_requested` and the `wait_started` it opens; `decision` writes `decision_taken`, with the judge's latest `confidence_scored` for a plan, decomposition or landing approval, and the human `wait` span from the request; `root` writes the item's root span, with a parent link. A decision with no started run goes on a placeholder run, `unrecorded-<stage>`, with the gap `run_unrecorded`, and one with no recorded request carries the gap `request_unrecorded`.
- **`land.sh` and `judged-land.sh`:** once the PR is merged, `pr_merged` at its `merged_at`, and the root of an implementation issue the PR closes (`merged`, landed by the PR); then the landing's `decision_taken`. `land.sh` records the plane's merges, run once per PR the keeper merged by the session's plane-facts pass (`.mintswarm/dogfood/github/README.md`, Session procedure, step 14), its decision from the maintainer's approving review; `judged-land.sh` records the merges of `mintswarm-server tool land --judged`, its decision from the keeper's review that `tool land --judged` posted and reports in its `approved:`, `approved_at:` and `approved_by:` lines, by a delegated actor, recorded also when that review was posted but the merge then refused.
- **`judged-plan.sh`:** the plan's `decision_taken` from the keeper's record, by a delegated actor.
- **`plan-package.sh` and `pr-ready.sh`:** the plan's and the landing's `decision_requested`, at their packages.
- **`package-request.sh`:** the `decision_requested` of a design or decomposition package, right after `package-post.sh` posted it.
- **`record-approval.sh`:** the plane's decisions: the `decision_taken` of each keeper approval or rejection record of a plan, a design or a decomposition, by a human, from the command it answers or, for a label, the record itself, with the root of a decomposed issue (`decomposed`), run once per record by the session's plane-facts pass (Session procedure, step 14).
- **`judged-decomposition.sh`:** the decomposition's `decision_requested`, its `decision_taken` by a delegated actor and the decomposed root, ending at the decision.
- **`judged-decomposition.sh` and the session:** `link_changed` for each sub-issue and each blocked-by dependency `mintswarm-server tool file-tickets` adds, from the `fact` lines it prints, recorded with `tool fact append` on the parent or the blocked issue.
- **`tool related write`:** `link_changed` for each blocked-by link and each sub-issue it adds after an approval, on the blocked issue or the parent; a link that was already there records nothing.
- **The plane executor:** on a failed attempt of a job whose number is an issue, `error`, `retry` and `rate_limited` on the issue's root, beside the handler's own facts, in `crates/core/src/executor/facts.rs`. The `error`'s class is `rate_limited` for a throttled failure and otherwise the outcome's name without its prefix, such as `failed` or `timed_out`; a `retry`, when the queue retries the job, carries the attempt the retry starts; a `rate_limited`, for a throttled failure that carries the host's wait, has the limit `github` and resets at the failure's time plus that wait, and a rate limit with no wait records its `error` alone. `crate::tracker::attempt_failure` is the one producer of a throttled failure. Every fact's time is the failing transaction's plane clock, the kept reading taken after the lock. A pull request's job (`reconcile_pull`, and the `evaluate` of a pull request's cause), a plane-wide job and a job with no number record nothing, and neither does an issue whose work-item row is missing or a stub, is a goal or an idea, or whose project's settings are not loaded on the instance.
- **`msw-state.py set` and `push.sh`:** nothing; `tool field state set` and `tool pr open` or `tool ship` record those facts.

## Provenance

Every fact says how it was obtained:

- `live` facts are written as the event happens, by the session, a tool, the runner or the plane;
- `reconstructed` facts are rebuilt afterwards from transcripts, GitHub or job records, and list what could not be recovered as gaps, for example an unrecorded start.

A stage run's gaps, in the order a run lists them:

- `start_unrecorded`: no `stage_run_started` record, so the run starts at its transcript's first record;
- `trigger_unknown`: the trigger was not recorded, and `pipeline` stands in;
- `round_unknown`: no round was recorded or read, and the run carries round 0, which no real round is;
- `label_inferred`: the stage and issue were inferred from the agent type and the first prompt, not read from a dispatch label;
- `outcome_unknown`: no result record was read, so the outcome is `unknown` and the result counts are absent.

A live and a reconstructed log record of the same event derive the same fact id, so a reader keeps one of them.

## Ids

Ids are derived, never stored or allocated, so every writer in every language computes the same ones (`domain::facts::ids`).

- **The item key** is `<tracker host>/<owner>/<repo>#<number>`, with host, owner and repository lowercased, for example `github.com/mintswarm/mintswarm#412`.
- **`H(tag, parts…)`** is SHA-256 over the tag and then each part, each followed by a newline. An id is the first bytes of the digest; if they are all zero, the last byte is set to 1.
- **The trace id** is the first 16 bytes of `H("mintswarm.trace.v1", key)`, and **the root span id** the first 8 bytes of `H("mintswarm.root.v1", key)`.
- **A span id** is the first 8 bytes of `H("mintswarm.span.v1", key, kind, local…)`, where the `local` parts identify the span within its item:
  - a stage run: the run id (the subagent's agent id while dogfooding, the attempt id in the product);
  - a turn: the run's span id in hex and the model's message id;
  - a tool call: the run's span id in hex and the tool-use id;
  - a phase: the run's span id in hex, the phase name and its ordinal;
  - a wait: the wait kind and the id of what opened it.
- **A fact id** is the first 16 bytes of `H("mintswarm.fact.v1", key, event name, natural key…)`, written in hex as `mintswarm.fact.id` on every log record and wherever a link names a record. Each log kind declares the ordered parts of its natural key, in `FactKind` and in the schema's `x-otlp`. A part is an attribute key (its string as it is, a number or boolean as JSON text, an absent value as the empty string), `concerns` (the concerned span's id in hex, the root's when absent) or `time` (decimal Unix nanoseconds). A part written `a|b` is the first of its alternatives that is present, the empty string when none is. The keys make each event's id its own:
  - decisions and interventions taken from GitHub key on the object's URL, so the live writer and the backfill derive the same id;
  - a decision given in the session keys on the run it concerns and the decision kind, as the round is the run's; a run is asked for a decision of one kind at most once;
  - an intervention given in the session has no URL and keys on its `time` instead, so two interventions of one kind on the same run or root stay apart;
  - `picked_up` is written once per item, at its first dispatch, so it keys on the item and the event name only.
- **The shared fixture** [`crates/domain/tests/fixtures/fact-ids.json`](../../crates/domain/tests/fixtures/fact-ids.json) lists item keys with their trace, root and per-kind span ids, and at least one example fact per kind with its span and fact ids. Its expected ids were computed independently of the Rust code; the domain tests derive every id and match it exactly, and other implementations check themselves against the same file. Other crates' tests read it through `mintswarm_domain::test_fixtures::FACT_IDS`, the golden journal lines through `mintswarm_proto::test_fixtures::JOURNAL_LINES`, and the frozen version-1 and version-2 lines through `mintswarm_proto::test_fixtures::JOURNAL_V1_LINES` and `JOURNAL_V2_LINES`, each behind its crate's `test-fixtures` feature.

## Activity rules

A tool call's activity (`mintswarm.activity`) comes from rules applied to the call, never from the agent labelling itself.

- **Two sources, one schema.** The runner's defaults, [`defaults/activity/rules.yaml`](../../defaults/activity/rules.yaml), are embedded in `crates/runner` (`activity` module). A project adds its own under `metrics.activity.rules` in `.mintswarm/config.yaml`. `crates/config` parses both with the same checker; the schema and its validation are documented on `ActivityRule` in [`crates/config/src/activity.rs`](../../crates/config/src/activity.rs) (`cargo doc -p mintswarm-config` renders it). The defaults use the base set of activities; a project may name its own.
- **Matching** is in `crates/rules` (`activity` module, pure). A harness tool is matched by `tool` rules on its name, a shell command by `command` rules on its program and leading arguments, and an MCP call (Claude Code's `mcp__<server>__<tool>`) by `mcp` rules on its server and tool, all with globs. A glob's `*` and `?` do not cross `/` and `**` does, every other character is literal, and a pattern matches the whole name or argument, case-sensitively. A rule may be limited to some harnesses.
- **Shell normalisation** finds a command's program: it splits the command into words and commands, drops leading `cd` commands and variable assignments, unwraps `env`, `command`, `time` and `bash`/`sh`/`zsh -c`, and takes the basename of the first word. A command it cannot read, such as a subshell, a command substitution, a heredoc or unbalanced quotes, is `other` with source `unparsed`.
- **Precedence.** Of the rules that match, the first difference decides: more argument patterns, then more exact (non-glob) patterns, then project over default, then earlier in its file. The winner's origin is the source, `default` or `project`; a call no rule matches is `other` with source `none`.

## Run harvest

`mintswarm-runner tool fact --worktree <job worktree> end --run <agent id> --outcome <name>.result.json` is the writer of the stage-run, phase, turn and tool-call spans. Its rules are in the rustdoc of [`crates/runner/src/tool/fact/end.rs`](../../crates/runner/src/tool/fact/end.rs), which `cargo doc -p mintswarm-runner` renders, and the span rules in `rules::run_facts`. It reads the run's Claude Code subagent transcript (`projects/*/*/subagents/agent-<id>.jsonl` under `CLAUDE_CONFIG_DIR` or `~/.claude`) with `rules::output::harvest`, the transcript decoding `save-output` uses, finds the run's `mintswarm.stage_run.started` record in the journal, newest day first, and takes the outcome from the stage's result record, the header as a `StageResult` in serde naming, which `rules::output::read_record` reads.

- **Spans.** One stage-run span, one phase span per declared phase, one turn span per distinct `message.id` and one tool-call span per tool use, with the ids above. Turns and tool calls name their phase as parent, or the run when the transcript declares no phase. Rerunning it for one run writes lines with the same ids.
- **Tokens.** Each `message.id` counts once, from the usage of its last record; a record without an id, or with model `<synthetic>`, carries no usage, and a message whose records are all `<synthetic>` is a turn of zero tokens. A turn's input tokens are its uncached input plus both cache classes, as `gen_ai.usage.input_tokens` counts all input; output, cache-read and cache-creation tokens are kept as given, each in its own key, with no total. The run's tokens are the sum over its turns.
- **Times.** A turn runs from its first record to its last, a tool call from its `tool_use` record to its `tool_result` record (to the run's end without one), and a phase from the record that declares it to the next phase or the run's end. A turn belongs to the last phase any of its records declares, so the turn that declares a phase belongs to it even when the marker follows a thinking record; a turn that declares none belongs to the phase in effect at its first record, and a tool call to the phase in effect at its record. The run starts at its started record, otherwise at the transcript's first record, and ends at the transcript's last.
- **The model** asked for is `meta.json`'s `model` when it starts with `claude-`, otherwise the model of the first message that is not `<synthetic>`; each turn's response model is its message's.
- **Without a started record** the stage comes from `meta.json`'s `agentType` (`msw-<stage>`, or `msw-job-<job>--<stage>` for a per-job agent, or `address` for an address round), the round from the outcome, the item from the job's `inputs/issue.md` and the repository's `origin` remote, the trigger is `pipeline`, and the run carries the gaps `start_unrecorded` and `trigger_unknown`. The run span has no trigger link yet.
- **Tool calls** are classified by the activity rules above; `mintswarm.tool.program` holds the shell program alone, and no command line or other tool input goes into any attribute.

### Fact sweep

`mintswarm-runner tool fact --worktree <checkout> sweep --repo <owner/name> --base <commit> [--since <date>]` is the fact sweep: it writes a reconstructed stage run for each finished Claude Code subagent run that has no end in the journal, so a run the session forgot to end, or never recorded as started, is unknown rather than missing. Its rules are in the rustdoc of [`crates/runner/src/tool/fact/sweep.rs`](../../crates/runner/src/tool/fact/sweep.rs). It builds every run through `rules::run_facts`, as `tool fact end` does, so a swept run's spans carry the trace and span ids the live path derives for it, and every span is `reconstructed` from source `transcript`.

- **What it reads.** The journal, once, for each run's started record and the runs that have a stage-run span, and every transcript `tool fact end` would find. `--since`, `YYYY-MM-DD` at UTC midnight or an RFC 3339 time, drops a transcript whose file was last modified before it without reading it, and one whose last record is before it.
- **Eligibility.** A transcript is swept only when its last record is at least 60 minutes old, or it holds a final reply: its last assistant or user record is an assistant record whose `stop_reason` is `end_turn` and that holds no tool call. A dispatch's `tool_result` in the parent session does not count, since a background launch writes one while the agent still runs.
- **Ends.** A run that has a stage-run span in the journal, live or swept, has ended, and is skipped. A second sweep over the same transcripts therefore writes nothing. The sweep writes each run's stage-run span after its phase, turn and tool-call spans, so a sweep whose append fails partway leaves the run unended, and the next one writes it again with the same ids.
- **A started run without an end** is closed: its stage-run span takes the started record's stage, round and start, with outcome `unknown`, so span status UNSET, and the gap `outcome_unknown`.
- **A run without a started record** is rebuilt from its dispatch label: its start, end and tokens come from the transcript, with the gaps `start_unrecorded`, `trigger_unknown`, `round_unknown` and `outcome_unknown`, and `label_inferred` when the label was inferred. Its item is read from the tracker at `--base`, with `MSW_TOKEN`.
- **The dispatch label** is `<stage>:<issue>` at the start of the dispatch description, for example `plan:536`, with an optional `#` before the number and an optional `msw-` before the stage; the session writes it on each stage dispatch. It is read from the subagent's `meta.json` `description`, otherwise from the parent session's `Agent` or `Task` call whose result names the agent id. Without one, the stage comes from the agent type and the issue from the first job worktree path, `.mintswarm/worktrees/<name>` with `-<N>-` in the name or `-<N>` at its end, in the run's first prompt.
- **The project limit.** A run without a started record is rebuilt only from a Claude Code project directory of one of the repository's worktrees, as `git worktree list` names them with every character that is not an ASCII letter or digit replaced by `-`, so another project's runs are never filed on this one.
- **Skips.** A run from another project, and one with no label and an agent type that names no stage, such as an `Explore` or `general-purpose` subagent, are skipped silently. A run with a stage signal that cannot be built, such as a stage outside the catalogue, no issue or an issue that cannot be read, is one `fact sweep: <id>: skipped <reason>` line, and a later sweep retries it; the sweep still exits 0.
- **When it runs.** The session runs it at session start and before each metrics report (`.mintswarm/dogfood/github/README.md`, Session procedure, step 19).
- **A later live end.** A swept run whose live `tool fact end` later succeeds has two stage-run spans with one id, one `reconstructed` and one `live`; the ledger fold (`rules::metrics::fold`) keeps the live one, whatever their order.

### Fact markers

A stage agent declares facts about its own run with a fact marker, a line of its turn's text that, trimmed, is exactly:

```text
<!-- mintswarm: fact <kind> <value> -->
```

with single spaces, and `<kind>` and `<value>` each ASCII lower-case letters, digits and `-`, starting with a letter or digit; a line that breaks this is not a marker. Only the `text` blocks of assistant records are read, never thinking or tool input, and a marker inside a backtick or tilde fenced block is not read, so a document quoting markers declares nothing; a fence left open at the end of a text block closes there.

`phase` is the first kind: `<!-- mintswarm: fact phase <name> -->` starts a phase named `<name>`, which lasts until the next phase marker or the run's end. A phase's ordinal is its 1-based count among the run's phases of that name, so a second `build` phase is `build` with ordinal 2. Other kinds are read and ignored until a writer records them. `.mintswarm/stages.md` tells every stage agent to write the markers.

## Reports

`mintswarm-runner tool metrics report --window FROM..TO --by item|stage|week --format md|jsonl|csv [--journal DIR]` prints the figures of a window of the journal: Markdown for the tracker and the session, JSON Lines and CSV for export. It reads the local journal only, `--journal DIR` or the journal directory above, through `proto::otlp::journal::read`, folds the copies of each fact into one, and writes nothing. Each rendered figure shows its age against the report's time, and an unknown value is shown as unknown, never as 0.

The ledger, every figure's definition, numerator, denominator, attribution, window and source facts, and the three report formats are the rustdoc of [`crates/rules/src/metrics.rs`](../../crates/rules/src/metrics.rs) and its submodules, which `cargo doc -p mintswarm-rules` renders; read the definitions there, as this document does not restate them. The command's arguments, output and exit codes are the rustdoc of [`crates/runner/src/tool/metrics.rs`](../../crates/runner/src/tool/metrics.rs).

The plane serves the same report as `FactsService.GetReport` ([facts](control-api.md#facts)): it reads every row of [the facts table](#the-planes-facts-table) in feed order, decodes each, and folds, reports and renders them through the same `rules::metrics` calls, `fold`, `report` and `render`, so for the same facts its text is byte for byte the tool's. It renders at the request's `at`, or at the plane's clock when `at` is unset, and caches nothing: each request folds the whole table.

## Totals

The plane's running totals and the runners' routine metrics, kept so that any plane instance can answer for them.

The plane's running totals are served as `FactsService.GetTotals` ([facts](control-api.md#facts)), the totals snapshot: one OTLP `ExportMetricsServiceRequest` holding one `ResourceMetrics` per live plane instance, keyed by its `service.instance.id` with `service.name` set, and one per runner, with the runner's own resource. Cumulative counters and histograms carry their instance's start as `start_time_unix_nano`. The snapshot is the same whichever plane instance serves it. Planned: serving it ([#2605](https://github.com/mintswarm/mintswarm/issues/2605)); until then the plane answers `GetTotals` with `UNIMPLEMENTED`, after the session check.

### The plane's running totals

Each plane instance keeps cumulative counters and fixed-bucket histograms of its own, its running totals, and flushes them to one shared table, so any instance can read every live instance's series.

- **Where it lives:** `Totals`, `PgTotals` and `flush_periodically` in [`crates/core/src/totals.rs`](../../crates/core/src/totals.rs) and [`crates/core/src/totals/store.rs`](../../crates/core/src/totals/store.rs), with every SQL text the store sends; the migration `crates/core/migrations/mintswarm/migrations/20261230183125_totals.up.sql`; the accumulator's tests in [`crates/core/src/totals/accumulator_test.rs`](../../crates/core/src/totals/accumulator_test.rs) and the Postgres tests in [`crates/core/tests/totals_pg.rs`](../../crates/core/tests/totals_pg.rs). `mintswarm-server serve` runs the flush.
- **The identity:** each process's `Totals` draws a UUIDv7 as its `service.instance.id`. Its start time is plane time, Postgres `now()`, read once when the flush task's pool first answers, so the start is the instance's first plane-time read, a few seconds after the process began.
- **The accumulator:** each series is keyed by its metric's name and its labels, and holds a counter's value or a histogram's bucket counts and sum, as plain values under one lock. Label keys and values are static strings, so only the counting code's fixed label enums give them and the number of series stays bounded. A histogram's ascending bounds are fixed in code, with one bucket more than bounds: bucket `i` counts the values above bound `i - 1` up to and including bound `i`, as OTLP's explicit buckets do.
- **The rows:** one per series of an instance, in `totals`: `instance_id`, `name` and `labels`, a `jsonb` object, the primary key; `started_at`; `kind`, `counter` or `histogram`; `value`, the counter's value or the histogram's count; `counts` and `sum`, a histogram's bucket counts and sum, null for a counter; and `last_flush`, indexed. The bucket bounds are not stored.
- **The flush:** every `FLUSH_INTERVAL`, 30 s, the first at start, and once on graceful stop, one statement writes every series of this instance as absolute values, `ON CONFLICT … DO UPDATE SET value = excluded.value`, so a repeated or retried flush never counts anything twice. An instance writes only its own rows, and a restarted instance, with a new id and start time, starts its series at zero. A failed flush is reported on stderr as a `{"totals":"flush_failed"}` line with its error, and tried again on the next tick.
- **The expiry:** a series whose last flush is older than `EXPIRY`, 10 minutes, is left out of the read, and the same flush statement of any other instance deletes it. An instance never deletes its own rows: an instance cut off for longer than the expiry writes them back on its next flush, at their cumulative values and its own start time.
- **The read:** `PgTotals::read` gives every live instance's series as plain values, grouped by instance, each with its own start time. Each histogram is paired with its bounds in code by its name; a row whose name the code does not know, or whose counts are not one more than the code's bounds, as after a rolling upgrade that changed them, is left out of the series and listed apart.
- **The lock rule:** the flush is one statement on its own and takes no other plane lock, so it never joins the [lock order](job-log.md#sequencing) of the queue, the facts head and the job log's head.
- **The loss:** what was counted since the last flush is lost when the process dies, or when its stop flush fails or outlasts its 5 s: up to one `FLUSH_INTERVAL` of counts.

### Runner telemetry

The telemetry sink keeps the `Telemetry` exports runners send ([the session](runner-protocol.md#session)), each runner's latest and its recent window, so that every instance sharing the database reads every runner's samples, whichever instance holds the runner's stream.

- **Where it lives:** `PgTelemetrySink` in [`crates/core/src/telemetry_sink.rs`](../../crates/core/src/telemetry_sink.rs), with both SQL texts it sends; the migration `crates/core/migrations/mintswarm/migrations/20261230174646_runner_telemetry.up.sql`; and the Postgres tests in [`crates/core/tests/telemetry_sink_pg.rs`](../../crates/core/tests/telemetry_sink_pg.rs). The development `RunnerService` writes to it ([development mode](runner-protocol.md#development-mode)).
- **The rows:** one per sample in `runner_telemetry`: `sample_id`, a UUIDv7, the primary key; `runner_id`, the runner's id as text, with no foreign key to the runner registry, so a development plane's unrecorded `dev-` ids are accepted; `received_at`; `latest_point`, the export's greatest data-point time to the microsecond, null when it has none; and `bytes`, the export's protobuf bytes. `(runner_id, received_at)` is indexed.
- **The clock:** `received_at` is the Postgres `statement_timestamp()` of the write, and the window and the expiry are measured against it, so every instance applies them by one clock.
- **The window:** each write is one statement that inserts its sample and deletes that runner's samples received more than 15 minutes (`WINDOW`) before it. The sample written is the runner's newest and always stays, so a runner that stops sending keeps its latest sample, however old, until the expiry.
- **The expiry:** the same statement deletes every sample of each runner whose newest sample was received more than one hour (`EXPIRY`) before it, whichever runner writes.
- **The read:** `TelemetrySink::read` gives every sample of every runner whose newest sample is within the expiry, newest first, so a runner past the expiry is left out between writes too.
- **The codec:** `proto::otlp::metrics_sample` gives an export's bytes and latest data-point time as a plain `MetricsSample`, and `proto::otlp::metrics_from_bytes` reads the bytes back to the same export, so core names no OTLP type.
- **No lock:** the write and the read are single statements outside the job queue's lock, under its statement limit, and take no advisory lock.
- **For tests:** `MemoryTelemetrySink` keeps every sample in memory and applies neither the window nor the expiry, which live only in the Postgres statements.

## The plane's log

The `tracing` events of `mintswarm-server` at warn and error are diagnostics, not facts, so they never go to the journal. Every subcommand writes each one to its stderr as one compact JSON line, beside `serve`'s own reports, and whatever runs the process keeps that output. Lower levels and spans are not written. A line holds:

- `at`, RFC 3339 in UTC with milliseconds; `level`, `WARN` or `ERROR`; and `target`, the module that raised the event or the name it gave;
- `message`, when the event has one;
- the event's own fields: numbers and booleans as such, anything else as text. A field named `at`, `level` or `target` is written as `field_at`, `field_level` or `field_target`.

```json
{"at":"2026-12-14T10:00:00.123Z","level":"WARN","target":"mintswarm_core::observe","message":"a Control API read failed","error":"…"}
```

A failed prune of the watch log, a failed flush of the [running totals](#the-planes-running-totals), a failed sweep step and a wait before `mintswarm/landing` is set back each have a report line of their own and raise no event beside it.

## The runner's log

The `tracing` events of `mintswarm-runner` at warn and error are diagnostics too, and never go to the journal. Every subcommand writes each one to its stderr as one JSON line in the form [the plane's log](#the-planes-log) gives. The stderr of the daemon, `mintswarm-runner run`, is its log, where these lines stand beside its own `mintswarm-runner: …` text lines; the stderr of any other command carries them beside what the command prints there. Whatever runs the process keeps that output.

stdout never carries one. Where a command promises a line on stderr, the line meant is the command's own, and warnings may come before it. A script that reads that line skips the lines that start with `{"at":`.

A failed `cargo metadata` is logged without the values Cargo repeats from a manifest or a Cargo config, since one may be a token. The event's `manifest` names the workspace's manifest, and its `stderr` is rebuilt from Cargo's known wording, line and column numbers and the paths of existing manifests and Cargo configs alone; `…` stands for everything else.

A failed `git status` is logged with everything in git's stderr from its first quote to its last masked as `[quoted]`, and then with the fetch excerpt's redaction applied before the cut to 200 characters.
