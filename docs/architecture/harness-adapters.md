# Harness adapters

A harness adapter is the runner's code for one coding-agent harness. It builds a stage's launch, reads the harness's event stream into the final reply, usage and rate-limit signals, builds the corrective turn, interrupts a running session, and judges from the harness probe whether the harness can run. This document describes the harness-neutral trait and the Claude Code adapter. Permissions and interception, which the launch leaves to a hook, are in [Permissions](permissions.md#interception).

**Status.** The trait and the Claude Code adapter are built, and tested against the recorded transcripts and stand-in binaries. The attempt supervisor and the worker pool drive the adapter, tested with a fake harness of shell scripts; nothing in the job loop calls the pool yet ([#806](https://github.com/mintswarm/mintswarm/issues/806), [#184](https://github.com/mintswarm/mintswarm/issues/184)). The parts marked planned below name the issue that builds each.

## Where it lives

- [`crates/runner/src/harness/adapter.rs`](../../crates/runner/src/harness/adapter.rs): `HarnessAdapter`, `StageLaunch`, what a stage session is launched with, `Launch`, `LaunchError`, `StreamReader`, `Transcript`, `Usage`, `RateLimit`, `Availability` and `Unavailable`.
- [`crates/runner/src/harness/claude/pins.rs`](../../crates/runner/src/harness/claude/pins.rs): `Pins`, the validated Claude Code versions and the flag spellings each records, compiled in from [`versions.toml`](../../crates/runner/tests/harness/claude/versions.toml).
- [`crates/runner/src/harness/claude/stream.rs`](../../crates/runner/src/harness/claude/stream.rs): `ClaudeReader`, the stream-json reader.
- [`crates/runner/src/harness/claude/launch.rs`](../../crates/runner/src/harness/claude/launch.rs): `build`, the launch of a stage session.
- [`crates/runner/src/harness/claude/adapter.rs`](../../crates/runner/src/harness/claude/adapter.rs): `ClaudeAdapter`.
- [`crates/runner/src/exec/attempt.rs`](../../crates/runner/src/exec/attempt.rs): the attempt supervisor, `run`, with `AttemptSpec`, `SupervisorSettings`, `AttemptReport` and `AttemptError`, and beneath it `pool.rs`, `WorkerPool`; `turn.rs`, one supervised turn; `sample.rs`, the process-group sampler and `Quiet`; `inputs.rs`, `InputSet`, its fresh write and its manifest; `places.rs`, `TreeSource`, `SnapshotTree`, `ToolSource` and `ServedTools`; and `recover.rs`, `recover`.
- [`crates/runner/src/exec/process_group.rs`](../../crates/runner/src/exec/process_group.rs): `Group`, a child leading its own process group, shared with the usage poll.
- [`crates/runner/src/exec/attempt/tests/`](../../crates/runner/src/exec/attempt/tests/): the supervisor's tests with the fake harness: the corrective turn, the inputs, the wall clock and the ladder, stalls, recovery after a crash and the pool.
- [`crates/runner/src/harness/tests/claude_stream.rs`](../../crates/runner/src/harness/tests/claude_stream.rs), [`claude_launch.rs`](../../crates/runner/src/harness/tests/claude_launch.rs) and [`claude_adapter.rs`](../../crates/runner/src/harness/tests/claude_adapter.rs): the replay of the recorded transcripts, the launch's environment and arguments, and the resume, interrupt and availability tests on stand-in binaries.

## The trait

An adapter never spawns or supervises a process. `launch` builds a `Launch`, the program, its arguments, its whole environment and its working directory, and writes the attempt files it names; the caller spawns it and owns the process. `Launch::command` gives the command that starts it, with exactly the launch's environment, standard input from `/dev/null` and standard output piped, and nothing about process groups or limits. `reader` gives a `StreamReader`, which takes the lines the caller reads and gives a `Transcript` at the end. `correct` builds the corrective turn's launch from the first launch, and `interrupt` sends `interrupt_signal` to a process id it is given. `availability` judges from the probe results alone.

The caller that spawns and owns the process is the attempt supervisor; see [Supervision](#supervision).

## Supervision

The attempt supervisor, `exec::attempt::run`, owns one attempt's harness process. It drives any `HarnessAdapter` through `launch`, `correct`, `reader` and `interrupt_signal`. For each attempt it:

1. prepares the tree from its `TreeSource`: in production `SnapshotTree`, which empties the work root's `repos/<repo-key>/` with `WorkRoot::empty_tree` and clones it again from the snapshot, so every attempt starts from a fresh tree. It empties the harness directory, writes the job inputs fresh under `<tree>/.mintswarm/job/inputs/`, and opens the tool directory from its `ToolSource`, in production `ServedTools` over `ToolDir::create`;
2. records the attempt's row, with its lease epoch, and its input manifest, the path and sha256 of each input;
3. runs the first turn. `AttemptStarted` is appended to the link outbox as soon as the turn's process group is recorded. When the first turn's `launch` or spawn fails, exactly one `AttemptStartFailed` is appended instead, with reason `UNSUPPORTED` and the error as its detail, the row ends as `failed`, and no `Usage` or `AttemptOutcome` follows;
4. captures the reply with the output rules. A fault in a reply from a run that succeeded and named its session gets one corrective turn through `correct`, with the fault and the rule it breaks as its message. A second fault is `invalid_output`, and so is a fault with no session to correct. A corrective turn that cannot spawn ends the attempt with `AttemptOutcome` `failed` and the error in its reason;
5. hashes the inputs again: each changed, removed or added path is one `Warning` link event;
6. records the outcome, the usage, the transcript blob and the captured document's sha256, and appends `Usage` and `AttemptOutcome`.

**The input write.** An input's path must be a plain relative path, with no `..` and no absolute path. `.mintswarm`, `.mintswarm/job` and `.mintswarm/job/inputs` in the tree are each checked without following a link: a symlink or anything other than a directory there is refused before the first write. The inputs directory is removed and made again, and each file written with mode 0644.

**Each turn.** The launch is spawned as the leader of its own process group, with standard error piped. Standard output is read line by line into the adapter's reader; standard error is kept up to 64 KiB per turn, with a count of the bytes dropped, in the harness directory: the first turn's in `stderr.log` and the corrective turn's in `stderr-2.log`. Both turns share the attempt's wall clock, which the caller passes per attempt.

**Stalls.** The group is sampled every 30 s: each member's CPU time and I/O counters, from `/proc/<pid>/stat` and `/proc/<pid>/io` on Linux and `proc_listpgrppids` and `proc_pid_rusage` on macOS. Activity is any output byte, any change of a member's CPU time or I/O, or a change of membership; quiet is counted from the spawn until the first activity. After 10 quiet minutes one stall-suspicion `Warning` is appended; after 20 more quiet minutes the turn is stopped as `stalled`. Nudges and retries on top of this detection are planned ([#1018](https://github.com/mintswarm/mintswarm/issues/1018)).

**The stop ladder.** On the wall clock, a stall or the pool's shutdown, `interrupt_signal` goes to the group; SIGTERM follows when the leader has not exited within 10 s, and SIGKILL 10 s later. Every turn ends with SIGKILL to the group before the leader is reaped, so the signal never reaches a group that reused the id; `exec::process_group::Group` holds this order for the supervisor and the usage poll alike, and a group dropped before it was reaped gets SIGKILL.

**The outcome**, in order: the supervisor's own stop (`timed_out`, `stalled`, or `cancelled` on the pool's shutdown); `failed` when the corrective turn could not start; the transcript's outcome when it did not succeed; `invalid_output` after a fault that was not corrected; and `succeeded`. The transcript's own word for how the run ended is kept in the reason.

**The pool.** `WorkerPool` runs at most `workers` attempts at once under a semaphore. It spawns nothing: `run` returns a future that waits for a permit and then supervises the attempt, and its caller drives it. `shutdown` stops every running attempt through the ladder as `cancelled` and waits until every permit is back; dropping the pool only sets the shutdown.

**Recovery.** `WorkerPool::start` first runs `recover`, then sweeps the tool directories a killed runner left. Each attempt row with no end gets its recorded group SIGKILLed only when the boot id recorded with it is the current one and no live process with the group's id has a start time other than the recorded leader's; the attempt is then marked `lost`, kill or not, with an `AttemptOutcome` link event fenced by the lease epoch recorded with the attempt. An attempt the runner could not record to its end, because the store failed after a turn had run, has its row ended as `failed` once its group is gone, so no later restart kills a group by its stale id. The boot id is `/proc/sys/kernel/random/boot_id` on Linux and `kern.boottime` on macOS.

## The Claude Code launch

**Environment.** Built from empty: `HOME`, `USER`, `LOGNAME`, `LANG`, `TERM`, `TMPDIR` and `CLAUDE_CONFIG_DIR`, each only when the parent has it, and `PATH` as the attempt's tool directory followed by the parent's `PATH`; a tool directory that cannot go on `PATH`, such as one holding a `:`, fails the launch. Every launch, its corrective turn included, also sets `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, whatever the parent holds, so Claude Code's auto memory is off for stage sessions and no lesson outside the memory store reaches a stage. Nothing else passes, so no `GH_TOKEN`, `GITHUB_TOKEN`, `SSH_AUTH_SOCK`, `GIT_*`, `MSW_*` or `ANTHROPIC_API_KEY` reaches the session. The session uses the operator's `HOME` or `CLAUDE_CONFIG_DIR` for its login; per-attempt harness homes are planned ([#1019](https://github.com/mintswarm/mintswarm/issues/1019)).

**Program.** `claude`, resolved against that `PATH`; a launch without it fails as missing. The worktree is the working directory.

**Arguments.** Each pinned flag is spelt as the newest version in `versions.toml` records it. `--setting-sources`, `--agents` and `--agent` are not in `versions.toml`; their spellings come from the Claude Code 2.1.348 recording in [`recorded/claude.toml`](../../crates/runner/src/harness/recorded/claude.toml) (`outside-settings`, `agents-flag`).

- `-p --output-format stream-json --verbose` (`stream_json`);
- `--permission-mode default` (`permission_mode`);
- `--setting-sources` with an empty value, so that no user, project or local settings load;
- `--safe-mode` (`isolation_plugins`);
- `--strict-mcp-config --mcp-config <attempt>/mcp.json` (`isolation_mcp`), the file holding an empty `mcpServers` object;
- `--tools` with the stage's tools, comma-separated, as its capabilities map to them (`restrict_tools`);
- `--agents` with the stage inline as `msw-<stage>`: its description, its body with the fragments spliced in as the prompt, and the same tools; and `--agent msw-<stage>`, which runs the session as it;
- `--append-system-prompt` with the project instructions (`append_system_prompt`);
- `--model`, the stage's override or its tier's model (`model`); `--effort` and `--max-turns` when they are given (`effort`, `max_turns`);
- the prompt last, after `--`.

Tools are offered with `--tools` only. No `--allowedTools` and no `--dangerously-skip-permissions` is passed, so in the default permission mode a call to `Bash`, `Edit` or `Write` is denied until the permission hook decides it. Planned ([#1870](https://github.com/mintswarm/mintswarm/issues/1870)): `--settings` with the hook and `disableBypassPermissionsMode`, and `--permission-prompt-tool`. The job MCP entry in `mcp.json` is planned ([#197](https://github.com/mintswarm/mintswarm/issues/197)).

**Plugins.** On Claude Code 2.1.330, with `--safe-mode` and `--setting-sources project,local`, every recorded session still loaded built-in plugins, at most 4, and none from the user configuration directory (`isolation_plugins` in `versions.toml`). On 2.1.348, with `--setting-sources ""`, a planted plugin's hook and MCP server did not load (`outside-plugins`). Neither recording shows that the launch controls which plugins load. A stage session loading exactly the plugins the runner configures for it, with the probe reporting the mechanism per version, is planned ([#2418](https://github.com/mintswarm/mintswarm/issues/2418)).

Machine-wide managed settings still load whatever the launch says ([Permissions](permissions.md#interception), `managed-settings`).

## Reading the stream

Each line is read as a JSON value, and only the fields the adapter uses are taken, so a field or an event kind a newer CLI adds never fails the read:

- `system/init` gives the session id and the CLI version;
- `rate_limit_event` gives the rate-limit signal, the last one kept;
- `result` gives the final reply, absent on the error subtypes and when `is_error` is true, the terminal reason, and the usage;
- `assistant` gives nothing; any other kind, and a line that is not JSON, is counted.

**Usage** is the result event's own `usage` and `total_cost_usd`, never a sum of the message usages, as `Tokens` of the facts catalogue: `input` is `input_tokens` with both cache classes added, beside `output`, `cache_read` and `cache_creation`.

**The throttle signal.** A rate-limit signal keeps its status, its limit type and `resetsAt`, read as Unix seconds, `0` or absent being no reset time. It is throttled when the status is `rejected`. No recording holds a throttle, so this reading rests on the event's field names.

**The outcome.** Subtype `success` without `is_error` is succeeded. Otherwise, a success with an error included, a throttled signal is throttled, `error_during_execution` with terminal reason `aborted_streaming` is cancelled, and anything else, a missing result event included, failed. Nudges through the live stream-json input, and the failure classes, are planned ([#1018](https://github.com/mintswarm/mintswarm/issues/1018)).

## The corrective turn

The corrective turn resumes the first turn's session: the first launch, with its environment and every argument kept, the pinned `--resume` and the session id before the prompt, and the corrective message as the prompt.

## The interrupt

The interrupt is the signal `versions.toml` pins, `SIGINT`, sent to the process id the caller gives. Claude Code then writes an `error_during_execution` result with terminal reason `aborted_streaming` and exits 0, which the reader reads as cancelled. The attempt supervisor sends `interrupt_signal` to the whole process group instead, as the first step of its stop ladder, and keeps its own stop reason over that `cancelled`.

## Availability

The adapter reads only the `harness.claude` result of the capability probes, with the login facts that [`probe/harness.rs`](../../crates/runner/src/probe/harness.rs) adds, and never runs the CLI. No result, an `unknown` result and a `logged_in: false` fact make the harness unavailable. A known result is available with its version, validated when `versions.toml` pins that version, and its `logged_in` and `credential_mode` facts when the probe told them; a version not pinned is reported unvalidated, and so is a known result with no version.

The Codex adapter is planned ([#197](https://github.com/mintswarm/mintswarm/issues/197)).

## Decisions

- The adapter as a child of the runner design: [#152's approved decomposition](https://github.com/mintswarm/mintswarm/issues/152#issuecomment-7108673946), child `claude-adapter` ([#178](https://github.com/mintswarm/mintswarm/issues/178)).
- The attempt supervisor and the worker pool as a child of the runner design: [#152's approved decomposition](https://github.com/mintswarm/mintswarm/issues/152#issuecomment-7108673946), child `exec-supervisor` ([#182](https://github.com/mintswarm/mintswarm/issues/182)).
- Tools offered with `--tools` only, with no `--allowedTools`, until the permission hook lands: [the maintainer's answer on #178](https://github.com/mintswarm/mintswarm/issues/178).
- The validated versions and their flags: [#175](https://github.com/mintswarm/mintswarm/issues/175)'s pins in `versions.toml`.
