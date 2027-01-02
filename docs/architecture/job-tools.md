# Job tools service

The job tools service is the runner's local gRPC service, `JobToolsService` in [`api/proto/mintswarm/runner/local/v1/job_tools.proto`](../../api/proto/mintswarm/runner/local/v1/job_tools.proto). The runner daemon, `mintswarm-runner run`, serves it on a Unix socket in its runner directory. The job MCP calls it to save and recall memories for one job's stage, the session MCP calls it for the dogfood session, the session plugin's session listener reads the project's facts and the runner's state from it, `tool job-agent` binds and ends each job's stages through it, `tool push` reports each pushed head of a job branch through it, and a stage's permission hook and prompt tool decide and request its permissions through it (planned). The design is §6 of [#1106](https://github.com/mintswarm/mintswarm/issues/1106).

## Where it lives

- [`crates/runner/src/daemon.rs`](../../crates/runner/src/daemon.rs): `start`, which opens the runner directory, runs the start-up probe before it opens the memory store's clone, opens that clone and the job records, binds the socket, spawns the store task that keeps the [runner's stores](runner-layout.md) in step with the session's facts, and serves the service, `Daemon::shutdown`, `SHUTDOWN_GRACE` and `DaemonError`.
- [`crates/runner/src/daemon/job_tools.rs`](../../crates/runner/src/daemon/job_tools.rs): `JobTools`, the ten methods, the binding metadata, and `ToolsServer`, which binds, serves and removes the socket.
- [`crates/runner/src/daemon/job_records.rs`](../../crates/runner/src/daemon/job_records.rs): `JobRecords`, the job records and their lock.
- [`crates/runner/src/memory/save.rs`](../../crates/runner/src/memory/save.rs): `save`, the save path, and `PullRequestHost`, where its pull requests are opened.
- [`crates/runner/src/main.rs`](../../crates/runner/src/main.rs): `run`, which stops the daemon on SIGINT and SIGTERM.
- [`crates/runner/src/daemon/job_tools/tests/mod.rs`](../../crates/runner/src/daemon/job_tools/tests/mod.rs), [`crates/runner/src/daemon/job_tools/tests/save.rs`](../../crates/runner/src/daemon/job_tools/tests/save.rs) and [`crates/runner/tests/daemon.rs`](../../crates/runner/tests/daemon.rs): the tests, in-crate against a fixture memory store, a fake plane and a scripted GitHub responder, and over the socket and through the binary.

## The socket

The socket is `run/tools.sock` in the runner directory. `run/` has mode 0700 and the socket mode 0600, so only the runner's user can connect. The service speaks gRPC over h2c on it.

At start the daemon takes the runner directory's lock first, so an entry already at the socket's path cannot belong to a running daemon:

- a socket there was left by a killed daemon, and is removed;
- a directory, a symbolic link or any other entry stops the start, and is left in place.

The daemon then binds the socket, sets its mode, and only after that writes its ready line, `mintswarm-runner: running in <dir>`. A client that has read the ready line can connect.

On SIGINT or SIGTERM, `run` aborts the store task and stops the server, [the usage poll](runner-protocol.md#the-usage-poll) and the probe timer side by side. It signals them to end and waits at most `SHUTDOWN_GRACE`, 5 seconds, for them together, aborting what is left after that, and removes the socket in both cases. A harness CLI or probe under way is asked to end and killed when it does not, within that grace. It then shuts the runtime down, giving running handlers and their blocking work the same grace, releases the runner directory's lock, and exits with 0. A daemon killed by SIGKILL leaves its socket, and the next start removes it.

## The binding metadata

A bound call carries the gRPC metadata `x-mintswarm-job: <job id>` and `x-mintswarm-step: <step>`. The binding applies to `SaveMemory`, `Recall`, `DecidePermission` and `RequestPermission`; `BindStage`, `EndJob`, `ProjectFacts`, `Status`, `ReportPush` and `AssessMemory` ignore it, and `BindStage` and `EndJob` take the job in their requests. Planned (#1870): `DecidePermission` and `RequestPermission` refuse an unbound call with `INVALID_ARGUMENT`.

- Each value must be visible ASCII and one path component under the `RepoKey` rules: not empty, not starting with `.`, and with no `/` or NUL.
- A call carries both keys or neither. A call with neither is unbound.
- A malformed value, a job without a step, or a step without a job is refused with `INVALID_ARGUMENT`.
- A bound call whose job has no record, an [unreadable record](#the-job-records), or no record of that step is refused with `FAILED_PRECONDITION`.
- A bound call whose record file cannot be read because of a file error, such as a denied permission, is answered `INTERNAL`.

## The job records

A job record is the file `run/jobs/<job id>.json`, held from the job's first `BindStage` until its `EndJob`:

```json
{
  "job_id": "j-1",
  "pin": "<the memory pin, a full commit id>",
  "steps": ["implement", "review"]
}
```

- `run/jobs/` is created at start with mode 0700, and a symbolic link or another kind of file there stops the start.
- Its steps are sorted and without repeats, so a record is always the same bytes.
- It is written atomically: to a temporary file beside it, with mode 0600, which is synced and renamed onto the record.
- Binding a step that is already listed returns the same pin and leaves the record as it is.

**The records lock.** One lock serialises every read, write and removal of a record. It is taken as an owned guard, and the guard moves into the blocking task that does the file work. A call whose caller goes away keeps the lock until its file work ends, so a cancelled `BindStage` never lets another binding reorder around its write, and two first bindings of one job record one pin. On a first binding the lock is held across the memory store's fetch, then moved into the write. A bound `Recall` holds it only while it reads the record, not while it reads the memory store.

**Unreadable records.** A record is unreadable when it is not a regular file, does not parse as the shape above, has a `job_id` that is not its file's name, or has a pin that is not 40 or 64 lower-case hexadecimal digits. `BindStage`, a bound `Recall` and a bound `SaveMemory` answer `FAILED_PRECONDITION` and leave the file as it is. `EndJob` removes it and answers OK, except where a file error stops the removal, such as a directory at the record's path, which it leaves in place and answers `INTERNAL`, as **File errors** below says. Record text never reaches git as an option.

**File errors.** A record file that cannot be read, written or removed because of a file error, such as a denied permission or a directory at the record's path that cannot be removed, is answered `INTERNAL` by every method that touches it. Such an error is not a property of the record, so it is never `FAILED_PRECONDITION`.

**`EndJob`** removes the job's record, and answers OK for a job with no record. A record that cannot be removed is answered `INTERNAL`.

## The directory lock

The daemon's local store holds the runner directory's lock. The daemon, the service, the job records and every blocking task they start hold a share of it, a save's commit and bundle task and its push task included, so the lock outlives every handler and every blocking task except a memory store fetch. That fetch runs in the memory store clone's own blocking task, which holds no share; the clone's own fetch lock and git's lock files guard it. When a blocking task outlives the shutdown grace, the lock is released at process exit.

## The memory layout

A memory's types, with its scope, its provenance (`session`, a job's step at a pin, or a `person` by GitHub login) and its `created` time, are defined in [`crates/domain/src/memory.rs`](../../crates/domain/src/memory.rs), and its file's reader and writer and its scope's path under `memories/` in [`crates/rules/src/memory.rs`](../../crates/rules/src/memory.rs). The runner's clone of the memory store, at `memory/store.git` in the runner directory, its fetch with a credential from the plane, and its reads at a revision are in [`crates/runner/src/memory/store.rs`](../../crates/runner/src/memory/store.rs), and the ranking of a recall in [`crates/runner/src/memory/recall.rs`](../../crates/runner/src/memory/recall.rs). The daemon opens the clone at start; a clone that cannot be opened, for example because git is missing, stops the start.

The memory output check is in [`crates/rules/src/memory/check.rs`](../../crates/rules/src/memory/check.rs), so that the runner and the plane run the same rules. Its rules check the format, the scope's name and path, and scan for secrets and private details: GitHub tokens, private keys, AWS key ids, absolute paths, and, by `internal-host`, host names ending in `.internal`, `.local`, `.corp`, `.lan` or `.home.arpa` and private or link-local addresses. No rule reads the provenance. A memory change is an `add`, an `edit` or a `remove` of one path, keyed by its kind, its path and its subject, the lowercase hex sha256 of the new text for an add or an edit and of the removed file's text at the base for a remove. An add or an edit is checked on its new text at its path; a remove is checked only for its path's scope shape.

Every memory store error, whether the session has no facts, the project has no memory store, no credential is given, the store branch is missing on the remote, or git fails, is answered `UNAVAILABLE` with the error's own message, which never holds a token.

## The save path

`SaveMemory` saves one memory as one pull request on the memory store, in [`crates/runner/src/memory/save.rs`](../../crates/runner/src/memory/save.rs):

1. **Build.** The memory is built with its provenance (the job, the step and the job's memory pin for a bound call, `session` for an unbound one) and `created`, the save time in whole seconds as RFC 3339 UTC, such as `2026-12-07T10:00:00Z`. The file's text is the memory layout's writer's. Its path is the scope's directory and `<title slug>-<12 hex>.md`, where the 12 hex are the first 12 of the text's sha256, so two saves of one title never share a path.
2. **Check.** The memory output check runs on the memory at that path. A refused memory is answered `refused` with its reason and the failed rule, such as `format: title-empty`, before any credential request or git command, so no branch, push or pull request is made.
3. **Host.** The pull request is opened on the configured `api`, the runner config's `github.api` (GitHub's API by default), for the repository the memory store's remote names on the configured git host, `github.git` (`github.com` by default); see [GitHub host settings](runner-protocol.md#github-host-settings). A store whose remote is not on the configured git host is answered `UNAVAILABLE` before any credential request.
4. **Base.** The clone fetches the store's branch with a `fetch` credential on `memory_store`. The branch's head at that moment is the commit's base, never a job's memory pin.
5. **Commit and bundle.** Under the clone's save lock, one blocking task commits the one file on that head, as the fixed author and committer `mintswarm-runner <mintswarm-runner@noreply.invalid>` with the message `Add memory <path>`. It then points `refs/heads/mintswarm-memory-change/<12 hex>`, with the same 12 hex as the path, at the commit, writes `git -c pack.threads=1 bundle create` of that ref less the base into a temporary directory outside the store, takes the file's sha256, and deletes the ref again, also when the bundle fails. A ref a killed daemon left there is overwritten. The single-threaded pack and the neutral git environment, with no user or system config, make the bundle's bytes the same for the same store, and the lock keeps two saves from sharing the ref.
6. **Push.** The branch is pushed with no lease and no force, with a `push` credential on `memory_store` whose binding carries the branch, the commit, no expected remote head (the branch is new) and the bundle's lowercase sha256.
7. **Pull request.** With an `open_pull_request` credential on `memory_store` for the branch, the store's branch and the commit, one ready pull request (not a draft) is opened from the branch into the store's branch. Its title is the memory's title, and its body names the path, `applies_when`, the provenance and `created`. It has no labels. A pull request already open from the branch is found and not opened again.
8. **Answer.** The clone's log gets one line with the path, the file's sha256, the branch and the pull request's number, and the call is answered `accepted` with the path.

Every failure after a successful push, a denied or malformed `open_pull_request` credential, a lost session and a failed GitHub call included, is answered `UNAVAILABLE` with a message that names the pushed branch and says no pull request is open, and is logged with the branch. The branch is left on the remote; merging, judging and cleaning up memory branches are the memory store's own work ([#694](https://github.com/mintswarm/mintswarm/issues/694)). A failure before the push, at the fetch, the commit, the bundle, the push credential or the push itself, is `UNAVAILABLE` too, and leaves nothing on the remote.

**Where tokens go.** Each token comes from the plane for one intention and lives only as long as its step. The fetch and push tokens reach git only through `MSW_TOKEN` in its environment, read by the inline credential helper; they are never on argv, in a URL or in git config. The helper answers only for `https` on the configured git host, which it reads from `MSW_GIT_HOST` in its environment, set beside `MSW_TOKEN`, and never from its own script text. It lower-cases each `host=` line git gives it, drops a trailing `:443`, and compares the result with that host's canonical form, so a host is matched in any letter case and with or without the https port. When the runner config names a `github.ca_file`, each fetch, push and `ls-remote` command line carries `-c http.https://<git>/.sslCAInfo=<file>`, which trusts that root for the git host's URLs only; it is never written to the clone's config. The pull request token reaches GitHub only in the authorisation header. No error, log line or `Debug` output holds a credential or a token.

## The methods

**`SaveMemory`** saves one memory as one pull request on the memory store, used by both MCPs, as [the save path](#the-save-path) says. The memory output check runs first, and a memory that fails it is answered `refused` with its reason. A bound call records the job, its step and its memory pin as the memory's provenance, and an unbound call records `session`. An accepted save is answered with the memory's path. The answer's third case, `dropped`, a `MemoryDropped` holding the memory's path, says the memory did not pass its assessment and will not be served; planned: #2730 runs the assessment and answers it, and until then no save is dropped. Errors: `INVALID_ARGUMENT` for a save without a scope or with a scope that has none of its fields set; `INVALID_ARGUMENT`, `FAILED_PRECONDITION` and `INTERNAL` for the binding metadata and the job's record; `UNAVAILABLE` when the memory store cannot be reached or is not on the configured git host, no credential can be had, or the push or the pull request fails.

**`Recall`** searches the saved memories, used by both MCPs. A bound call reads at the job's memory pin, so it never returns a memory committed after the job's first binding. An unbound call fetches the memory store and reads at its head. The scopes narrow the search, and no scopes means every scope. A limit of 0 means 5. Each match carries the memory's path, title, `applies_when` (empty when the memory has none), scope, the file's full text and its sha256. Errors: `INVALID_ARGUMENT` for a limit above 20 or a scope with none of its fields set; `INVALID_ARGUMENT`, `FAILED_PRECONDITION` and `INTERNAL` for the binding metadata and the job's record; `UNAVAILABLE` when the memory store cannot be fetched or read.

**`BindStage`** binds a stage of a job, used by `tool job-agent`. The first call for a job fetches the memory store and records its head as the job's memory pin; every call adds its step to the job's record and returns the pin. The request also carries `components`, the components of the job's work item, a repeated field that a request without it reads as empty; planned: `tool job-agent` sends none, and #2736 fills them for the memory index, which the daemon does not read yet. Errors: `INVALID_ARGUMENT` for a job id or step that is not one path component under the `RepoKey` rules; `FAILED_PRECONDITION` when the job's record is unreadable; `INTERNAL` when the record file cannot be read or written because of a file error; `UNAVAILABLE` when the memory store cannot be read.

**`EndJob`** ends a job, used by `tool job-agent --remove`: it removes the job's record. Errors: `INVALID_ARGUMENT` for a job id that is not one path component under the `RepoKey` rules; `INTERNAL` when the record file cannot be removed because of a file error.

**`ProjectFacts`** returns the project's repositories from the latest `HelloAccepted`, used by the session MCP and the session listener: each repository's key, its `owner/name` read from its remote, and its work branch. The `owner/name` is empty for a remote that does not name a repository on the configured git host. Errors: `UNAVAILABLE` until the daemon has a `HelloAccepted`; facts from `Register` alone are not served.

**`Status`** returns the runner's version and whether its `Connect` stream with the plane is open, used by the session MCP and the session listener. Errors: none of its own.

**`ReportPush`** reports a pushed head of a job branch, used by `tool push` on its runner directory's socket: the repository's `owner/name`, the branch, the previous and the new head, and whether the new head kept the shape ([The approved shape](approvals.md#the-approved-shape)). The daemon maps the `owner/name` to the repo key of the repository whose remote names it in the latest `HelloAccepted`, as `ProjectFacts` reads it and compared in any letter case, sends the report on its `Connect` stream as `HeadPushed`, and answers once the plane's `HeadRecorded` comes back. Errors: `NOT_FOUND` when no repository of the project is that `owner/name`; `UNAVAILABLE`, with the plane's detail, until the daemon has a `HelloAccepted`, when its stream is not open or closes before the answer, and when the plane did not record the report.

**`DecidePermission`** and **`RequestPermission`** decide and request a stage's permissions ([#630 design](https://github.com/mintswarm/mintswarm/issues/630/artifacts/5) §9). Planned: #1870 builds them for Claude Code and #1871 uses them for Codex; until then both answer `UNIMPLEMENTED`.

- **`DecidePermission`** takes one tool call as the harness gives it, its `tool_name` and its `tool_input` as JSON text, used by `tool permission-hook`. The daemon, not the hook, reads the call under the pinned policy and the item rules, and answers `allow`, `deny` with the trace, or `ask`. The hook reads an unreachable socket as `deny`.
- **`RequestPermission`** takes a call the policy asks about, its `tool_name`, `tool_input`, the harness's `call_id` and its raw `suggestions` as JSON text, used by the job MCP's `permission_prompt` tool. The daemon sends a permission request on its `Connect` stream and waits for the plane's acknowledgement ([Permission requests](runner-protocol.md#permission-requests)): an immediate answer is returned as `allow`, an allow similar included, or `reject` with the person's message, and "job opened" as `suspend`, unless a kept worker gets the later answer first.
- **The harness and the agent** come from the bound attempt's `StageJob`, which #1870 records beside the job record: the harness is `StageJob.harness`, and the agent is the one the pinned definitions give `StageJob.stage`. A bound job with no recorded stage job, or a bound step other than `StageJob.stage`, is refused with `FAILED_PRECONDITION`.
- Errors: `INVALID_ARGUMENT` for an unbound call or a tool input that is not JSON; `INVALID_ARGUMENT`, `FAILED_PRECONDITION` and `INTERNAL` for the binding metadata and the job's record; and, for `RequestPermission`, `UNAVAILABLE` when the daemon is not connected to the plane.

**`AssessMemory`** assesses an existing memory change, used by `tool memory assess-open` and by the daemon for a `ProposeMemoryRemoval` directive ([#694 design](https://github.com/mintswarm/mintswarm/issues/694) §6). It takes the change's `kind` (`add`, `edit` or `remove`, this package's `MemoryChangeKind`), its `path` in the memory store, an optional `pull_request` number and an optional `record_id`, the plane's record the assessment is for, and answers the change's `outcome` (`pass` or `drop`, this package's `MemoryAssessmentOutcome`) and the `record_id` of the plane's memory assessment record. It ignores the binding metadata. Errors: `INVALID_ARGUMENT` for an unspecified kind or an empty path; `UNAVAILABLE` when the memory store or the plane cannot be reached, or the plane did not record the assessment. Planned: #2730 builds it; until then the daemon answers `UNIMPLEMENTED`.

## The job MCP

The job MCP, `mintswarm-job`, gives one stage of one job the memory tools `save_memory` and `recall`. It is a stdio MCP server in `mcp/packages/job-mcp/`, bundled by its `build.mjs` to `build/mcp/job-mcp/index.mjs`. The design is §8 of [#1106](https://github.com/mintswarm/mintswarm/issues/1106).

- [`src/main.ts`](../../mcp/packages/job-mcp/src/main.ts): the launch flags, and the server on stdio.
- [`src/server.ts`](../../mcp/packages/job-mcp/src/server.ts): the server and its `tools/list` and `tools/call` handlers.
- [`src/tools.ts`](../../mcp/packages/job-mcp/src/tools.ts): the two tools' descriptions and argument schemas, and their scopes and results.
- [`src/daemon.ts`](../../mcp/packages/job-mcp/src/daemon.ts): one call to the daemon, over a connection of its own, bound to a job or, for the session MCP and the session listener, unbound.
- [`src/errors.ts`](../../mcp/packages/job-mcp/src/errors.ts): the error lines.
- [`tests/`](../../mcp/packages/job-mcp/tests/): the server's tests against a scripted `JobToolsService`, and the interop test against the Rust stub. Both run in the `job-mcp-interop` gate.

The package exports `./daemon`, `./errors`, `./tools` and `./server` to the session MCP, which imports its daemon call, its error lines, its tool schemas and its `save_memory` and `recall` handlers. The session listener imports `./daemon` and, through it, `./errors`.

**Launch.** The per-job agent file that [`tool job-agent`](#tool-job-agent) renders starts it as:

```sh
node <DIR>/build/mcp/job-mcp/index.mjs --job <job id> --step <step> --socket <runner dir>/run/tools.sock
```

Each of `--job`, `--step` and `--socket` is required and must not be empty. A missing or empty flag, an unknown flag or a positional argument stops the start: the server writes one line to stderr, exits with 2 and serves no tool. It does not check the job and the step itself; the daemon refuses a malformed value with `INVALID_ARGUMENT` on the first call.

**Binding.** Every call it makes carries `x-mintswarm-job` and `x-mintswarm-step` from its flags, so the job is bound by the launch, never by the agent: no tool argument names a job.

**The tools.** The tools' descriptions and arguments are those of the design. The server checks the arguments itself, and an argument the schema does not name is refused.

- **`save_memory`:** "Save a lesson as soon as you learn it, one lesson per call, for later stages to recall." It takes `title`, `applies_when`, `body`, `scope`, an optional list of `paths` and an optional `evidence`, and calls `SaveMemory`. It answers with the memory's path.
- **`recall`:** "Search the saved memories before you act on something past jobs may have learned." It takes `query`, an optional list of `scopes` and an optional `limit`, an integer from 1 to 20 with a default of 5, and calls `Recall`. It answers with one JSON array of the matches, each with its `path`, `title`, `applies_when`, `scope`, `text` and `sha256`, and `[]` when nothing matches.
- **A scope** is `{"kind": "project"}`, `{"kind": "stage", "step": <step>}` or `{"kind": "component", "name": <name>}`, in the arguments and in the matches.

**The connection.** Each tool call opens its own HTTP/2 connection to the socket with Connect for Node and closes it when the call ends. A restarted daemon is reached on the next call, and no connection is held between calls. The call sets no deadline.

**Errors.** Every failure is a tool result with `isError` and one line, with any line break in a message turned into a space. The server keeps serving after each.

| Failure | Line |
| --- | --- |
| The arguments fail the tool's schema | `invalid argument: <field>: <issue>`, every issue on the one line |
| An unknown tool | `unknown tool: <name>` |
| A save refused by the memory output check | `refused: <format, scope or secret>: <detail>` |
| A save its assessment dropped | `dropped: <path>`; planned: #2730 settles the final wording |
| `INVALID_ARGUMENT` from the daemon | `invalid argument: <the daemon's message>` |
| `FAILED_PRECONDITION` from the daemon | `this job or step is not bound; the session must run tool job-agent: <the daemon's message>` |
| `UNAVAILABLE` from the daemon | `the runner is not connected to the plane: <the daemon's message>` |
| Nothing listens at the socket: no file, a socket left by a killed daemon, or not a socket | `the runner is not running: <the socket's error>` |
| Anything else, such as another status from the daemon or a dropped connection | `the runner failed: <code>: <message>` |

Only a status the daemon sent gives the daemon's lines: Connect for Node marks such an error as a wire error. A connection that fails is told apart by the error on the call's own socket, `ENOENT`, `ECONNREFUSED` or `ENOTSOCK` meaning the runner is not running, so a connection failure never gives the plane line.

**Containment.** The job MCP only connects to a running daemon: it never starts `mintswarm-runner` or any other process. It reads no environment variable and no file, and holds no credential; its only inputs are its three flags and the daemon's answers, and its only connection is the socket.

## The session MCP

The session MCP looks after the runner daemon the sessions of a checkout share, which keeps running when the server exits: it starts, stops and restarts it, reports its status, serves the project's facts, and makes the job MCP's `save_memory` and `recall` calls with no job bound. It is a stdio MCP server in `mcp/packages/session-mcp/`, bundled by its `build.mjs` to `build/mcp/session-mcp/index.mjs`. The session plugin declares it as `mintswarm-session`, which runs `node ${CLAUDE_PLUGIN_ROOT}/launch.mjs build/mcp/session-mcp/index.mjs ${CLAUDE_PROJECT_DIR}`. The launcher, the plugin's `launch.mjs`, takes `<relative path> <project dir>` and imports the bundle at the relative path under the plugin's own root when it is there, as in the plugin archive, and otherwise the one under the project directory; with neither, it writes one line on stderr and exits 1. Claude Code names its tools `mcp__plugin_mintswarm-session_mintswarm-session__<tool>`. The design is [#1106](https://github.com/mintswarm/mintswarm/issues/1106).

- [`src/main.ts`](../../mcp/packages/session-mcp/src/main.ts): the runner binary and the paths from the working directory, the server on stdio, the check at launch, and the exit on stdin close and signals.
- [`src/marker.ts`](../../mcp/packages/session-mcp/src/marker.ts): the daemon's record, the lifecycle's lock, a process's identity and state, and the binary's hash.
- [`src/runner.ts`](../../mcp/packages/session-mcp/src/runner.ts): the shared daemon's lifecycle.
- [`src/server.ts`](../../mcp/packages/session-mcp/src/server.ts): the server and its `tools/list` and `tools/call` handlers.
- [`src/tools.ts`](../../mcp/packages/session-mcp/src/tools.ts): the seven tools' descriptions and argument schemas.
- [`tests/`](../../mcp/packages/session-mcp/tests/): the tests against a fake `mintswarm-runner` that serves a scripted `JobToolsService`. They run in the `typescript-test` gate.

**Launch.** It takes no flags. It is started in the session's project directory, and reads everything from that working directory: the runner directory `build/runner/`, the socket `build/runner/run/tools.sock` and the daemon's record `build/session-mcp/runner.json`, log `build/session-mcp/runner.log` and lock `build/session-mcp/runner.lock`, which lie outside the runner directory. The binary, resolved again on every start, is `$MSW_BIN_DIR/mintswarm-runner` when `MSW_BIN_DIR` is set and not empty, and otherwise the checkout's `build/target/debug/mintswarm-runner`. When `MSW_BIN_DIR` is set but empty, the server starts no daemon, still lists its seven tools, and answers every call with `isError` and `the session MCP cannot start the runner: MSW_BIN_DIR is empty`. Otherwise, once connected, it checks the record: it finishes a replacement that another server's exit cut off (below), and it replaces a running daemon that was started from this server's own binary path when the content there has changed, so a reload after a rebuild brings the new runner. In every other case it does nothing: for a daemon started from another path, as by a session with another `MSW_BIN_DIR`, for a binary that cannot be read, and after a crash, a reboot or a `runner_stop`. A failure is one stderr line.

**The tools.** The lifecycle tools and `project_facts` take no arguments, and an argument is refused. `runner_start`, `runner_restart` and `runner_status` answer one JSON object: `runner_version` and `plane_connection` (`connected`, `disconnected` or `unspecified`).

- **`runner_start`:** spawns `mintswarm-runner --work-dir build/runner run` in the checkout's root and answers its status. When a daemon already answers, whoever started it, it answers that one's status without a spawn.
- **`runner_stop`:** stops the recorded daemon, whichever session started it, or cancels a replacement that was cut off, and answers `stopped`.
- **`runner_restart`:** replaces the recorded daemon with this session's binary, so a rebuilt runner runs; it is also the way to switch to another `MSW_BIN_DIR`; with no daemon running, it only starts one.
- **`runner_status`:** the status of whatever daemon answers on the socket.
- **`project_facts`:** one unbound `ProjectFacts` call, answered as one JSON object that mirrors `ProjectFactsResponse`: `{"repositories": [{"repo_key", "owner_name", "work_branch"}, …]}`, with `[]` when there are none. Until the daemon has a `HelloAccepted` it is the error `the runner is not connected to the plane: …`.
- **`save_memory`** and **`recall`:** the job MCP's tools, with its descriptions, schemas and answers, called unbound: no `x-mintswarm-job` or `x-mintswarm-step` is sent, so a saved memory records `session` as its provenance and a recall reads the store's head.

**The daemon's lifecycle.** The daemon belongs to the checkout, not to a server: it runs until `runner_stop`, until a rebuilt binary replaces it, or until a logout or reboot. `runner_start`, `runner_stop`, `runner_restart` and the check at launch run one at a time in the whole checkout.

- **The lock.** Each of these four steps holds an exclusive lock between the checkout's session MCPs from its first look at the record to its end, so the daemon and its record change in one server at a time, and a step that had to wait sees the result of the one before. The check at launch does not take it when there is no record. It is the lock SQLite (`node:sqlite`) takes on the empty file `runner.lock`: the system frees it when its holder dies, however it dies. A step waits for it for up to 120 s, more than a whole replacement takes, and then answers `another session MCP is still starting or stopping the runner`. `runner_status` and the other tools never wait for it.
- **The record.** It names the daemon by `pid`, `started`, its start time (from `/proc/<pid>/stat` on Linux, and from `ps -o lstart=` in UTC elsewhere), `binary`, the resolved path it was started from, and `binary_sha256`, the hash of the content there just before the spawn. The server writes it right after the spawn, through a temporary file renamed over it, so a session MCP's daemon is recorded before it is ready. Only a server killed with SIGKILL between the spawn and the write leaves one that is not. `runner_stop` removes it once the daemon has gone. A record that does not parse counts as none.
- **The mark.** `replacing` in the record is the path of the binary that replaces the daemon. It stands exactly while the old daemon has been told to stop and no new one has written its ready line: the server writes it right before it signals the old daemon, takes it off when that one does not stop, and takes it off at the new daemon's ready line. When a server is killed before that, the next launch or `runner_start` takes the mark off once the new daemon answers: the recorded daemon then runs from the marked binary, whose content is still the recorded one.
- **The daemon's state.** The recorded process runs, has gone, or cannot be told. It has gone when the system knows no such pid, when the pid has another start time, or when the process is a zombie. When the system cannot be asked, as when `ps` does not run, the server sends no signal and does not count the process as gone.
- **Start.** When a daemon answers `Status`, that is the answer. When the recorded daemon runs and does not answer, the start fails and names its process. Otherwise the server spawns the binary detached, in its own session and process group, with stdin and stdout ignored and stderr in a new `runner.log`, records it, and waits up to 30 s for its `mintswarm-runner: running in <dir>` line. A child that exits first answers `the runner did not start: <its last stderr line>`: for a runner directory another runner holds, the runner's lock line, and for a directory not joined yet, the runner's own refusal. No ready line within 30 s, or a record that cannot be written, stops the child and answers `the runner did not start: <why>`. One `Status` call then gives the answer; when it fails, the daemon keeps running, and the answer is `the runner started and keeps running, but does not answer yet: <why>`.
- **Stop.** SIGTERM to the recorded process, then SIGKILL when it still runs after 15 s, which covers the daemon's own 5 s of grace, for the server, the usage poll and the probe timer together, and its runtime's 5 s shutdown timeout. A daemon that has not gone 15 s after that, or whose state cannot be told, answers `the runner did not stop: <why>`.
- **Replace.** `runner_restart` and the check at launch first run `<binary> --version`. Unless it exits 0 within 10 s, the daemon is left alone and the answer is `the runner was left running: <why>`, so a binary that cannot run costs no session its runner. Then the server marks the record, stops the daemon, and starts the binary.
- **A replacement cut off.** When a server exits in the middle of a replacement, or the new daemon does not start, the mark stays. The next session MCP that launches in the checkout finishes the replacement with the binary the mark names, and `runner_start` and `runner_restart` finish it with their own. When the recorded daemon still runs then, the binary has to pass `--version` first. When it fails, the server sends no signal and gives the daemon 15 s to go: one that stays is left running and loses the mark. `runner_stop` removes the mark with the record.
- **A daemon that is not recorded.** One started by hand, or left by a SIGKILL right after its spawn. `runner_stop`, `runner_restart` and the check at launch refuse it, also when a mark stands, with `the running daemon is not in build/session-mcp/runner.json, so no session MCP can stop it`.
- **Status calls.** Every `Status` call the lifecycle and `runner_status` make has a 2 s deadline; one that runs out answers `the runner failed: DEADLINE_EXCEEDED: …`.
- **Exit.** When stdin closes, on SIGTERM, SIGINT or SIGHUP, the server exits at once: with 0 for stdin, and with 128 plus the signal's number for a signal. The recorded daemon keeps running. A daemon it started that is not ready yet gets SIGTERM: a replacement the exit cuts off is finished at the next launch, and a `runner_start` it cuts off has to be called again. A server killed with SIGKILL in that window leaves the daemon to finish starting; it is recorded, so any session MCP can stop it. A SIGKILL right after the spawn, before the record is written, can still leave a daemon that is not recorded, which has to be stopped by hand.

**Reloading onto new builds.** `/msw-reload`, the session plugin's command, or `/reload-plugins` typed by the person, restarts the server on the newest bundle the launcher finds. The daemon keeps running, unless the binary it was started from was rebuilt: the new server then replaces it at launch. `runner_restart` alone picks up only a rebuilt binary.

**Errors.** The session MCP answers with the job MCP's error lines, from the same mapping, plus the empty `MSW_BIN_DIR`, start and stop lines above. Its wording is shared: `UNAVAILABLE` from any call reads `the runner is not connected to the plane`, and the `FAILED_PRECONDITION` line names `tool job-agent`, which an unbound call does not meet.

## tool job-agent

`mintswarm-runner [--work-dir RUNNER_DIR] tool job-agent --worktree DIR --job JOB --stage STAGE`, in [`crates/runner/src/tool/job_agent.rs`](../../crates/runner/src/tool/job_agent.rs), binds one stage of one job and writes the per-job agent that launches the job MCP bound to them. The dogfood session runs it from the main checkout before each stage, and with `--remove` when the job ends. `DIR` may be any directory: it is where `.mintswarm/pipelines/agents/` names the stage and where `.claude/agents/` is written.

- **Names.** `JOB` and `STAGE` must each match `[a-z0-9]+(-[a-z0-9]+)*` in full, so no name holds `--` or starts or ends with `-`, and `STAGE` must be a stage of `DIR/.mintswarm/pipelines/agents/`; the step bound is `STAGE`.
- **The file.** `DIR/.claude/agents/msw-job-<JOB>--<STAGE>.md` is a [harness file](runner-layout.md#harness-files): when `DIR` is in a git work tree, it is listed in the tree's exclude file and never committed. It is the stage's rendering as `tool render-agents` makes it, with its header naming `mintswarm-runner tool job-agent` as the generator and `name: msw-job-<JOB>--<STAGE>`. Its `tools` are the stage's followed by `mcp__mintswarm-job__save_memory` and `mcp__mintswarm-job__recall`, and its `mcpServers` list holds one inline `mintswarm-job` entry, `type: stdio`, that runs the launch line above with absolute paths: `DIR/build/mcp/job-mcp/index.mjs` and `RUNNER_DIR/run/tools.sock`. `tool render-agents`, its `--check` and `tool check sync` leave `msw-job-*.md` files alone, and render-agents refuses a stage named `job-*`.
- **Order.** It checks the names and the stage, renders the file and refuses a rendering that would grant any tool starting with `mcp__mintswarm-session`, a project or user server's, or with `mcp__plugin_mintswarm-session_`, the session plugin's. An identical existing file is kept and a different one refused. Then it calls `BindStage`, adds the file's exclude line when `DIR` is in a git work tree, for a kept file too, writes the file atomically, and prints `pin <pin>` and `wrote <path>` or `kept <path>`. A failed `BindStage` writes nothing, and a failed exclude update, `job-agent: cannot update <exclude file>: <reason>`, writes no agent; a later bind repeats both.
- **Removal.** `--job JOB --remove` calls `EndJob`, then deletes every `msw-job-<JOB>--<step>.md` whose step is a valid name, so another job's files are never matched, and prints `removed <path>` for each, stopping at the first that cannot be deleted. It then drops the exclude lines of the files it deleted, even when a deletion or `EndJob` failed. When `EndJob` fails, the files are still deleted and the tool exits 2; a failed deletion, then a failed exclude update, is reported before it.
- **Failures.** Every refusal and failure is one `job-agent: ` line on stderr, after any warnings of [the runner's log](metrics.md#the-runners-log), and exit 2; an absent socket is `job-agent: the runner is not running: <socket>`.
