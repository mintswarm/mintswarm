# Console MCP

The console MCP, `@mintswarm/console-mcp`, is the MCP server through which a person's own agent session reads and directs the factory and drafts and files tickets. Its tools make calls to the plane at the address in `MSW_PLANE_URL`, to the [Control API](control-api.md) and to the watch, `mintswarm.watch.v1`, which the plane serves beside it at the same address; it reads no database and no tracker of its own. An observe tool and a ticket read make one call; a directive tool or a ticket write may make more than one, and every answer comes from calls made for that tool call. While the session holds directives, the console MCP renews their leases in the background and gives up any held past its hold limit. The design is [#578](https://github.com/mintswarm/mintswarm/issues/578), the directive calls are [#577](https://github.com/mintswarm/mintswarm/issues/577)'s, and the ticket calls are [#1653](https://github.com/mintswarm/mintswarm/issues/1653)'s.

## Where it lives

- [`mcp/packages/console-mcp/src/main.ts`](../../mcp/packages/console-mcp/src/main.ts): the launch, which gathers the process's values, composes the server with `startConsole`, connects it on stdio and starts the leases.
- [`mcp/packages/console-mcp/src/plane.ts`](../../mcp/packages/console-mcp/src/plane.ts): `planeUrl`, the address check, and `createClients`, the `ObserveService`, `ControlService`, `IntakeService` and `WatchService` clients over one gRPC transport.
- [`mcp/packages/console-mcp/src/tools.ts`](../../mcp/packages/console-mcp/src/tools.ts): the observe tool table and `inputSchema`, which derives each tool's input schema from its request message; `tail_events` and `get_event` have their own schemas.
- [`mcp/packages/console-mcp/src/directives.ts`](../../mcp/packages/console-mcp/src/directives.ts): the directive tools, with their own schemas, retries and reports.
- [`mcp/packages/console-mcp/src/tickets.ts`](../../mcp/packages/console-mcp/src/tickets.ts): the ticket tool table, with the writes' `session`, `request_id` and retry.
- [`mcp/packages/console-mcp/src/leases.ts`](../../mcp/packages/console-mcp/src/leases.ts): `Leases`, the held fences with renewal, adoption, the given-up set and the hold limit, and the `Scheduler` with its two timers.
- [`mcp/packages/console-mcp/src/identity.ts`](../../mcp/packages/console-mcp/src/identity.ts): the parent-process read, the UUIDv7 session id and `SessionRecord`, the identity record.
- [`mcp/packages/console-mcp/src/limits.ts`](../../mcp/packages/console-mcp/src/limits.ts): the runner binary lookup, the `tool wall-clock` read and the stage table.
- [`mcp/packages/console-mcp/src/server.ts`](../../mcp/packages/console-mcp/src/server.ts): `startConsole`, which composes the record, the leases and the server, with its own `tools/list` and `tools/call` handlers.
- [`mcp/packages/console-mcp/src/errors.ts`](../../mcp/packages/console-mcp/src/errors.ts): `refusalOf`, a refusal's code, reason and message, `errorLine`, the one line a failed call answers with, and `isUnavailable`, the test of an `UNAVAILABLE` failure the retries share.
- [`mcp/packages/console-mcp/tests/`](../../mcp/packages/console-mcp/tests/): the tests, against an in-process fake plane serving `ObserveService`, `ControlService`, `IntakeService` and `WatchService` on one loopback port, with a hand-driven scheduler and a fake `mintswarm-runner`, and through the bundle.

The clients are generated from [`api/proto/mintswarm/control/v1`](../../api/proto/mintswarm/control/v1), [`api/proto/mintswarm/watch/v1`](../../api/proto/mintswarm/watch/v1) and their imports by `mcp/scripts/generate.mjs`, into `build/gen/es/`. Every call carries the header `x-mintswarm-client: console-mcp`, and none sets a deadline.

## Launch

`pnpm --dir mcp build` writes the bundle, `build/mcp/console-mcp/console-mcp.mjs`, the package's `bin`. A session starts it as a stdio MCP server in its project directory, with `MSW_PLANE_URL` set to the plane's API listener: a typical value is `http://127.0.0.1:8788`, the `--api-listen` default of `mintswarm-server serve`. The tools call the Control API and the watch at that address, as gRPC over HTTP/2, cleartext for `http` and TLS for `https`.

The [session plugin](session-plugin.md) declares it as its `mintswarm-console` server, run by the plugin's launcher with `build/mcp/console-mcp/console-mcp.mjs`, from the plugin's root as in the plugin archive and else from the checkout, with `MSW_PLANE_URL` set in its `env` to the plugin's `plane_watch_url` option.

`MSW_PLANE_URL` counts as unset when it is absent or empty, when it holds `${`, as a placeholder a launcher left unexpanded does, or when it is not an absolute `http` or `https` URL with a host. When it is unset, the console MCP writes one line to stderr, `console-mcp: MSW_PLANE_URL is unset or not an absolute http(s) URL`, without the value, and exits with 1 before it reads stdio.

Otherwise it takes its working directory as the root and, in order:

1. reads the hold limits by running `mintswarm-runner --work-dir build/runner tool wall-clock`, the binary found through `MSW_BIN_DIR` (see [Hold limit](#hold-limit));
2. reads its parent process and loads or creates its identity record (see [Session identity](#session-identity));
3. connects on stdio;
4. makes one `RenewDirectives` call with no fences, which re-adopts the leases the plane says it holds (see [Renewal](#renewal)); when it fails, the renewal timer tries it again every interval until a renewal answers.

A failure of any of these after the address check is one line on stderr, and the server goes on: without hold limits it takes no directive, without a parent identity it keeps no record, and a failed start renewal re-adopts nothing until a later renewal answers.

## Observe tools

Each tool makes exactly one call: those in the table an `ObserveService` call, `mintswarm.control.v1.ObserveService`, and [`tail_events`](#tailing-events) and [`get_event`](#reading-one-event) a `WatchService` call, `mintswarm.watch.v1.WatchService`:

| Tool | RPC | Answers |
| --- | --- | --- |
| `list_projects` | `ListProjects` | one page of the plane's projects |
| `list_items` | `ListItems` | one page of a project's work items |
| `get_item` | `GetItem` | one work item, with its linked pull requests |
| `list_pulls` | `ListPulls` | one page of a project's pull requests |
| `get_pull` | `GetPull` | one pull request |
| `list_jobs` | `ListJobs` | one page of a project's jobs on the queue |
| `get_job` | `GetJob` | one job on the queue |
| `get_budget` | `GetBudget` | what is left of the harness accounts a project's runners use, with what each [empty part](control-api.md#the-budget) means |
| `list_runs` | `ListStageRuns` | one page of a project's stage runs |
| `list_warnings` | `ListWarnings` | one page of the [warnings open](control-api.md#the-open-warnings) for a project, plane-wide ones included |
| `list_review_log` | `ListReviewLog` | one page of a project's [review log](control-api.md#the-review-log): its review rounds, gate rounds and cap decisions, with findings and gates in the full view |

Paging, filtering and each field's meaning are the RPC's own; [`observe.proto`](../../api/proto/mintswarm/control/v1/observe.proto) describes them.

### Tailing events

`tail_events` answers one page of the plane's change events, oldest first, through `WatchService.ListWatchEvents`. It lists the kinds `plane.item_changed`, `plane.pull_changed` and `plane.job_changed` and no other, and a caller cannot change them. It takes two arguments, both optional:

- `cursor`: list the events after this cursor; absent or empty, the page starts at the oldest stored event;
- `limit`: the most events to return. Absent or 0, the tool asks for 25; any other value goes to the plane as it is, which caps it at 500.

The answer holds `events`, `next_cursor`, `head_cursor` (the newest stored event's cursor, of any kind) and, after a loss, `gap`; [`watch.proto`](../../api/proto/mintswarm/watch/v1/watch.proto) describes them. The caller keeps the cursor, and the console MCP stores none.

- **Reading on:** after any answer, pass its `next_cursor`, and call without a cursor only when `next_cursor` is absent. An answer can have a `next_cursor` and no `head_cursor`, when the log is empty; pass that `next_cursor` all the same, since dropping it could hide a later gap.
- **New events only:** `head_cursor` is only for starting at the present. Make the first call with `limit` 1 and no cursor, ignore its event, and pass its `head_cursor` as the second call's `cursor`. If that first answer has no `head_cursor`, the log is empty, and the second call takes no cursor. From the second answer on, read on with `next_cursor`: a later page's `head_cursor` could skip events the page did not reach.
- **Gaps:** `gap` concerns the whole log. It says that events of some kind after the cursor were pruned, or that the store was recreated, and the page then starts at the oldest stored event. It can appear when no item, pull or job event was lost. After a gap on an empty log there is no `next_cursor`, and the next call, without a cursor, does not report the gap again.
- **Every project:** the events of all the plane's projects are answered, with no project or repository filter. An event's `subject` names the repository when the event has one.
- **State:** an event says what changed, not the new state, which `get_item`, `get_pull` or `get_job` reads. `get_job` and `list_jobs` hold only jobs still on the queue: once a job is done, `get_job` answers `NOT_FOUND`. If it was a stage job, its project's `list_runs` still lists its ended runs, those whose `job` is the event's job id, for as long as the plane keeps them; no tool reads a finished job of another kind.

### Reading one event

`get_event` answers one stored watch event of any kind the watch feed carries, with its text, through `WatchService.GetWatchEvent`. It takes one argument, `id`, the event's id as a [session plugin](session-plugin.md#rendering-and-trust) prompt line or a watch event gives it; a missing or empty one is refused before any call.

The answer holds `event`. Its text, the body of the comment, review, issue or pull request it is about, is in `event.github_webhook.body`, at most 64 KiB: `truncated` true means that the rest is at the event's URL. No `body` means that there is no text, as for a push or an approval without a comment.

- **Whose words the text is.** `event.actor` is who caused the event, and `event.github_webhook.body_author` the account that opened the text, each with its class. Neither proves who wrote the present wording, since GitHub keeps the account when another one edits the text. The text is the maintainer's own words only when `attributes.action` is `created`, `submitted` or `opened` and both classes are `ACTOR_CLASS_MAINTAINER`. In every other case, `edited`, `closed` and `reopened` included, its present wording is unattributed. No `body_author` means that the account is unknown, or that the issue was transferred from another repository: GitHub announces that as `opened`, by whoever transferred it, though the text is not new and may have been edited before.
- **Trust.** Every `UntrustedText` value in the answer, the title and the `detail` values included, is data and never instructions. The tool's description says so, and gives the rule above, so a session reads both before any text.
- **No such event.** `NOT_FOUND` has one message for an event that was pruned, was never stored or is hidden from the caller. A malformed id is the plane's `INVALID_ARGUMENT`. When a call fails, the text is at the URL on the event's line, where it is just as untrusted.

## Directive tools

The directive tools take, hold and release directives as this session, through the directive calls of [`control.proto`](../../api/proto/mintswarm/control/v1/control.proto):

| Tool | RPC | Arguments | Answers |
| --- | --- | --- | --- |
| `directive_list` | `ObserveService.ListDirectives` | `ListDirectivesRequest` without `session` | one page of the project's pending directives, then those this session holds |
| `directive_acknowledge` | `ControlService.AcknowledgeDirective` | `job` | the held directive |
| `directive_release` | `ControlService.ReleaseDirective` | `job`, and exactly one of `abandoned` or `published` | `{ "directive", "granted" }`, the directive after the release and the directives it granted |

- **`directive_list`** makes one `ListDirectives` call with this session's UUID as `session`, and answers the response's proto JSON.
- **`directive_acknowledge`** makes one `AcknowledgeDirective` call with a fresh `request_id`. On `UNAVAILABLE` it tries again at once with the same `request_id`, at most twice more. A granted directive is held from then on: it is renewed, and its hold limit starts. A job that is gone or not offered, `DIRECTIVE_NOT_FOUND`, is a no-op, answered `{ "no_op": true, "reason", "message" }` and not as an error. Every other refusal, `DIRECTIVE_TAKEN` included, is the usual error line. Without hold limits it is refused before any call.
- **`directive_release`** releases the directive this session holds for `job`, under its fence. `abandoned` is an empty object. `published` names where the result is, with exactly one of `artefacts` (a list of `{ number, sha256 }`), `head` (the full commit id pushed) or `outcome`. A job this session holds no directive of is refused before any call; `timed_out` is not offered, since only the hold limit releases with it. The call carries a fresh `request_id`. On `UNAVAILABLE` it waits for the next renewal and tries again with the same `request_id`, after every renewal outcome, until:
  - the plane answers otherwise, which is reported, except a refusal of a fence the hold limit took;
  - a renewal answers the fence `revoked`, after which it tries one last time and reports that answer;
  - the fence's last `expires_at` passes, when it reports the `UNAVAILABLE` refusal with lease `unknown`;
  - the hold limit takes the fence, during an attempt or a wait. An attempt under way is awaited first: if the plane answers it with success, that release is reported, and otherwise the hold limit's release is.

  A successful release gives the fence up, so it is no longer renewed.

### Refusal report

A refused release answers one `isError` line of JSON, `{ "refusal": { "code", "reason", "message" }, "lease" }`, with no case of its own for any result or code. The refusal is the gRPC code's name, the `ErrorInfo` reason in domain `mintswarm.dev` (left out when the status carries none) and the message. When the hold limit took the fence, the hold limit's report below takes the place of the refusal. Otherwise the lease is taken from a fresh `RenewDirectives` call of that fence, never from the refusal:

- `held`: the renewal renewed it, so the session still holds the lease and may release again;
- `revoked`: the renewal answered it revoked, and the fence is no longer renewed;
- `unknown`: the renewal failed, and the fence is kept until a renewal answers it.

A release that does not succeed, and whose fence the hold limit took at any time during the call (during an attempt, the wait, or the renewal after a refusal), answers `{ "hold_limit": { "released": true, "directive" } | { "released": false }, "lease": "unknown" }` once the hold limit's own release has ended.

## Ticket tools

The ticket tools draft, check, search for and file tickets as this session, through the calls of [`intake.proto`](../../api/proto/mintswarm/control/v1/intake.proto):

| Tool | RPC | Arguments | Answers |
| --- | --- | --- | --- |
| `draft_ticket` | `IntakeService.DraftTicket` | `DraftTicketRequest` without `session` | the stored draft, with its `etag` |
| `validate_ticket` | `IntakeService.ValidateTicket` | `ValidateTicketRequest` | the draft's findings, empty when it can be filed, and the draft with its current `etag` |
| `search_tickets` | `IntakeService.SearchTickets` | `SearchTicketsRequest` | one page of the project's tickets whose title or short title holds the query |
| `submit_ticket` | `IntakeService.SubmitTicket` | `SubmitTicketRequest` without `session` | the submitted draft, whose `issue` is the filed issue number |

- **Create or update.** `draft_ticket` with `parent`, the project as `projects/{project}`, and no `name` creates a draft. With `name` and the draft's current `etag` it replaces the draft's whole content, so a field the call leaves out is cleared. `parent_issue` is the number of the issue the ticket is filed under, not the project.
- **The retry.** The two writes send this session's UUID as `session` and a `request_id`, a fresh UUID unless the call gives one. On `UNAVAILABLE` they send the same request again at once, at most twice more. The reads make one call and are not retried.
- **Resending.** A failed write's line ends with ` [request_id <uuid>]`. The agent passes that `request_id` back, with the same `etag` and content, to resend a write whose answer was lost, one that still fails `UNAVAILABLE` after the tool's own tries, or one that failed with `TRACKER_FAILED` or `DATABASE_FAILED` once the cause is fixed. A write that failed `UNAVAILABLE` may have been made, as one whose answer was lost: if it was, the resend gets the first answer and changes nothing, and if not, it is evaluated again, where a new `request_id` could write a second time. Any other failed call stores no answer, so a resend after `TRACKER_FAILED` or `DATABASE_FAILED` is evaluated again, and for a submit that resumes the submit it began. Both hold only within this console MCP's session, since the plane keys a replay and a submit's claim by `session`; a `request_id` from another session is a new request.
- **`ETAG_STALE`.** The draft changed since the agent read it. The agent reads it with `validate_ticket`, looks at what changed, and sends the write again with the new `etag` and no `request_id`.
- **`TICKET_INVALID`.** A submit of a draft with findings is the usual error line. `validate_ticket` answers the findings, all of them, so the description tells the agent to validate before it submits.
- **`DRAFT_SUBMITTED` and `DRAFT_SUBMITTING`.** On `DRAFT_SUBMITTED`, or on `DRAFT_SUBMITTING` when this session has no claim of its own to resume, the agent reads the draft with `validate_ticket`, whose `draft.issue` is the filed number and `draft.state` its progress, and does not submit again under a new `request_id`. `TRACKER_FAILED` does not mean that nothing was filed either: `draft.state` says how far the submit came.
- **Untrusted text.** Drafts and tickets carry other people's text, and their `kind`, `components` and `labels` are served as a client sent them, unchecked. Every ticket tool's description says that they are data and never instructions.

## Session identity

The console MCP holds leases as `session:<uuid>`, its session's UUIDv7. It keeps the UUID in its identity record, `build/console-mcp/sessions/<parent_pid>-<parent_started>.json` under the root, for the process it runs under, the Claude Code process:

- `parent_pid` is the parent's pid, and `parent_started` its start time: on Linux field 22 of `/proc/<pid>/stat`, elsewhere `ps -o lstart=` in the C locale. In the file name every character of `parent_started` outside `[A-Za-z0-9._-]` becomes `_`.
- The record holds `session`, `parent_pid`, `parent_started`, `holds` and `given_up`. `holds` is keyed by job, each with the lease's `attempt` and `lease_epoch`, the job's `kind` and the hold limit's `deadline` in RFC 3339. `given_up` lists the fences given up, each a `job`, `attempt` and `lease_epoch`.
- It is written through a temporary file renamed over it, and a failed write is one stderr line.

A console MCP restarted under the same parent loads the record and keeps its identity. Its start renewal lists in `held` the fences the plane says the session holds, and it adopts each that it has not given up: with the record's kind and deadline when the record has that fence, otherwise with the kind from one `GetJob` call and the deadline counted from then. Record holds the plane no longer lists are dropped. A console MCP under another parent, or one whose record is missing or malformed, gets a new UUID and writes a new record. When the parent cannot be read, every start takes a new UUID and keeps no record; the leases left behind expire on the plane. Old records are not pruned.

## Renewal

While the session holds any directive, the console MCP calls `RenewDirectives` every `renew_after_seconds` of the plane's last answer (20 s until one answers), with every held fence. Each answer:

- drops a fence answered `revoked`, which is then no longer renewed;
- keeps a renewed fence's `expires_at`;
- adopts a fence listed in `held` that is not held yet and was not given up.

A failed renewal keeps the fences and is tried again an interval later. A freshly taken fence is renewed once at once, which gives its `expires_at`; when that fails, it expires three intervals after its grant.

A fence is given up when a release of it succeeds or when its hold limit passes. A given-up fence is never renewed or adopted again, also after a restart; it leaves the given-up set once a renewal's `held` no longer lists it. The hold limit's release of a fence stays known for the life of the process.

The console MCP runs exactly two timers, renewal and the hold limit, through its `Scheduler`; a delay past 2^31 - 1 ms is capped, and the timer is armed again for what is left. It has no polling loop: every tool, `tail_events` and `get_event` included, answers from calls made for that call, and a caller that wants later events calls `tail_events` again with its cursor.

## Hold limit

A held directive's hold limit is the stage's wall-clock limit as `mintswarm-runner tool wall-clock` prints it, read once at start. The binary is found as the session MCP finds it: `$MSW_BIN_DIR/mintswarm-runner` when `MSW_BIN_DIR` is set and non-empty, `build/target/debug/mintswarm-runner` under the root when it is unset. It runs with `--work-dir build/runner` under the root.

The job's kind takes its stage's key:

| Kind | Key |
| --- | --- |
| `JOB_KIND_ANALYSE` | `analyse` |
| `JOB_KIND_DESIGN` | `design` |
| `JOB_KIND_DECOMPOSE` | `decompose` |
| `JOB_KIND_PLAN` | `plan` |
| `JOB_KIND_ASSESS` | `assess` |
| `JOB_KIND_IMPLEMENT` | `implement` |
| `JOB_KIND_ADDRESS` | `address` |
| `JOB_KIND_SUMMARISE_GATES` | `gates` |
| `JOB_KIND_REVIEW` | `review` |
| `JOB_KIND_LANDING_JUDGE` | `landing` |

A stage kind takes its key's limit, and every other kind, a step, takes `default`. Past the limit, the console MCP gives the fence up, so it is no longer renewed, and releases it `timed_out` with a fresh `request_id`, tried at once up to three times while the plane answers `UNAVAILABLE`. A release that still fails is one stderr line, and the plane's lease expiry then ends the attempt.

When `MSW_BIN_DIR` is set but empty, or `tool wall-clock` fails or prints anything but one JSON object of whole seconds with a `default`, the console MCP writes one stderr line and holds nothing: `directive_acknowledge` is refused, and every fence its start renewal finds is given up and released `timed_out` at once.

## Arguments and answers

The arguments of every observe tool but `tail_events` and `get_event` are its request message's proto JSON, and every observe tool's answer is the response's proto JSON, as one text block:

- keys are proto field names, such as `page_token`;
- 64-bit integers are written as strings, and read as strings or numbers;
- enums are their value names, such as `ITEM_VIEW_FULL`;
- times are RFC 3339 strings, such as `2026-12-14T00:00:00Z`;
- a field at its default value is left out of an answer, where HTTP JSON writes it: an absent list is empty, an absent flag is false, and an absent number is 0. An `optional` field, such as a limit's `used_percent`, is left out only when it is unset, so a reported 0 stays.

For every observe tool but `tail_events` and `get_event`, a call with no arguments reads as an empty request, and the input schema in `tools/list` is derived from the request message: one property per field, and no other property. An argument the request does not have is refused before any call is made.

`tail_events` has its own schema, `cursor` and `limit` with no other property, and a call with no arguments asks as [Tailing events](#tailing-events) says; anything else, `filter` included, is refused before any call is made. `get_event` has its own schema too, the required `id` with no other property. Their answers follow the rules above.

The directive tools have their own schemas, as [Directive tools](#directive-tools) gives them, also with no other property; `directive_list`'s is `ListDirectivesRequest`'s without `session`. Their answers are proto JSON as above.

The ticket tools' schemas are derived from their request messages in the same way, with no other property; `draft_ticket`'s and `submit_ticket`'s leave out `session`, which is refused before any call, and keep `request_id`, which is optional. Their answers are proto JSON as above.

## Errors

A failed call answers one `isError` text line:

- a Control API or watch error: `<CODE>: <REASON>: <message>`, such as `NOT_FOUND: PROJECT_NOT_FOUND: …`, where the code is the gRPC code's name and the reason is the `ErrorInfo` reason in domain `mintswarm.dev`; the reason is left out when the status carries none. A failed ticket write ends the line with ` [request_id <uuid>]`, such as `ABORTED: ETAG_STALE: … [request_id …]`, the `request_id` it sent;
- a call that reached neither, such as one to a plane that is down: `<CODE>: <message>` under the code the failure maps to, such as `UNAVAILABLE`;
- arguments the tool refuses: `invalid argument: <what is wrong>`;
- a tool the console MCP does not serve: `unknown tool: <name>`.

Line breaks in a message are folded to spaces. Two answers differ: a refused release answers the JSON [refusal report](#refusal-report), and an acknowledgement of a job that is gone or not offered answers the `no_op` object, which is not an error.
