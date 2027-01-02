# Console MCP

The console MCP, `@mintswarm/console-mcp`, is the MCP server through which a person's own agent session reads and directs the factory and drafts and files tickets. Its tools make calls to the plane at the address in `MSW_PLANE_URL`, to the [Control API](control-api.md) and to the watch, `mintswarm.watch.v1`, which the plane serves beside it at the same address; it reads no database and no tracker of its own. An observe tool and a ticket read make one call; a directive tool or a ticket write may make more than one, and every answer comes from calls made for that tool call. While the session holds directives, the console MCP renews their leases in the background and gives up any held past its hold limit. It signs in to the plane with its [login tool](#login), through the device flow or an oidc provider's loopback redirect of the [authentication](authentication.md) `AuthService`, and sends the mintswarm session it holds with every call; its [link tool](#link) links that identity to a GitHub account through the same service. Its [administration tools](#administration), `session`, `fresh_sign_in`, `accepted_state` and `accept_owners`, read the session's admin window, open it with a fresh sign-in, read a repository's accepted states and accept a branch's pending owners, also through `AuthService`, and every result in a `confirm` state carries the prompt that opens the window. The design is [#578](https://github.com/mintswarm/mintswarm/issues/578), the directive calls are [#577](https://github.com/mintswarm/mintswarm/issues/577)'s, and the ticket calls are [#1653](https://github.com/mintswarm/mintswarm/issues/1653)'s.

## Where it lives

- [`mcp/packages/console-mcp/src/main.ts`](../../mcp/packages/console-mcp/src/main.ts): the launch, which gathers the process's values, composes the server with `startConsole`, connects it on stdio and starts the leases.
- [`mcp/packages/console-mcp/src/plane.ts`](../../mcp/packages/console-mcp/src/plane.ts): `planeUrl`, the address check; `SignIn`, which owns the token store and the current session token; and `createClients`, the `ObserveService`, `ControlService`, `IntakeService`, `WatchService` and `AuthService` clients over one gRPC transport, whose `bearer` interceptor sends the session and answers its refusal.
- [`mcp/packages/console-mcp/src/login.ts`](../../mcp/packages/console-mcp/src/login.ts): the `login` tool, which begins a device-flow login and polls it with the handle it holds, or holds a loopback redirect's listener until the issuer's redirect completes the login.
- [`mcp/packages/console-mcp/src/loopback.ts`](../../mcp/packages/console-mcp/src/loopback.ts): the login's listener on `127.0.0.1`, which takes the issuer's redirect.
- [`mcp/packages/console-mcp/src/link.ts`](../../mcp/packages/console-mcp/src/link.ts): the `link` tool, which begins a device-flow GitHub link and polls it with the handle it holds.
- [`mcp/packages/console-mcp/src/fresh-sign-in.ts`](../../mcp/packages/console-mcp/src/fresh-sign-in.ts): the `fresh_sign_in` tool, which begins a fresh sign-in and polls its device flow with the handle it holds, or holds its loopback redirect's listener and completes it.
- [`mcp/packages/console-mcp/src/confirm.ts`](../../mcp/packages/console-mcp/src/confirm.ts): `adminWindowJson`, the admin window as the tools answer it, and `ConfirmPrompter`, the prompt of a `confirm` state, with the host codes it holds.
- [`mcp/packages/console-mcp/src/admin.ts`](../../mcp/packages/console-mcp/src/admin.ts): the `session`, `accepted_state` and `accept_owners` tools, with the commits `accept_owners` showed.
- [`mcp/packages/console-mcp/src/token-store.ts`](../../mcp/packages/console-mcp/src/token-store.ts): the token store, in the OS keychain or a 0600 file, keyed by plane origin.
- [`mcp/packages/console-mcp/src/tools.ts`](../../mcp/packages/console-mcp/src/tools.ts): the observe tool table and `inputSchema`, which derives each tool's input schema from its request message; `tail_events` and `get_event` have their own schemas.
- [`mcp/packages/console-mcp/src/directives.ts`](../../mcp/packages/console-mcp/src/directives.ts): the directive tools, with their own schemas, retries and reports.
- [`mcp/packages/console-mcp/src/tickets.ts`](../../mcp/packages/console-mcp/src/tickets.ts): the ticket tool table, with the writes' `session`, `request_id` and retry.
- [`mcp/packages/console-mcp/src/leases.ts`](../../mcp/packages/console-mcp/src/leases.ts): `Leases`, the held fences with renewal, adoption, the given-up set and the hold limit, and the `Scheduler` with its four timers.
- [`mcp/packages/console-mcp/src/identity.ts`](../../mcp/packages/console-mcp/src/identity.ts): the parent-process read, the UUIDv7 session id and `SessionRecord`, the identity record.
- [`mcp/packages/console-mcp/src/limits.ts`](../../mcp/packages/console-mcp/src/limits.ts): the runner binary lookup, the `tool wall-clock` read and the stage table.
- [`mcp/packages/console-mcp/src/server.ts`](../../mcp/packages/console-mcp/src/server.ts): `startConsole`, which composes the record, the leases and the server, with its own `tools/list` and `tools/call` handlers.
- [`mcp/packages/console-mcp/src/errors.ts`](../../mcp/packages/console-mcp/src/errors.ts): `refusalOf`, a refusal's code, reason and message, `errorLine`, the one line a failed call answers with, `LOGIN_HINT`, which an `UNAUTHENTICATED` line ends with, `fallbackUrl`, the fallback URL of a refused write, `isConfirmRefusal`, the test of a refusal for a closed admin window, and `isUnavailable`, the test of an `UNAVAILABLE` failure the retries share.
- [`mcp/packages/console-mcp/tests/`](../../mcp/packages/console-mcp/tests/): the tests, against an in-process fake plane serving `ObserveService`, `ControlService`, `IntakeService`, `WatchService` and the login, link and administration RPCs of a fake `AuthService`, `GetLink`, `GetSession`, `BeginFreshSignIn`, `PollFreshSignIn`, `CompleteFreshSignIn`, `BeginHostConfirm`, `GetAcceptedState` and `AcceptOwners` among them, on one loopback port, with a hand-driven scheduler, a fake `mintswarm-runner`, fake `security` and `secret-tool` and a recording token store, and through the bundle.

The clients are generated from [`api/proto/mintswarm/control/v1`](../../api/proto/mintswarm/control/v1), [`api/proto/mintswarm/watch/v1`](../../api/proto/mintswarm/watch/v1), [`api/proto/mintswarm/auth/v1/auth.proto`](../../api/proto/mintswarm/auth/v1/auth.proto) and their imports by `mcp/scripts/generate.mjs`, into `build/gen/es/`. Every call carries the header `x-mintswarm-client: console-mcp`, and `authorization: Bearer <token>` while the console MCP holds a session token; none sets a deadline.

## Launch

`pnpm --dir mcp build` writes the bundle, `build/mcp/console-mcp/console-mcp.mjs`, the package's `bin`. A session starts it as a stdio MCP server in its project directory, with `MSW_PLANE_URL` set to the plane's API listener: a typical value is `http://127.0.0.1:8788`, the `--api-listen` default of `mintswarm-server serve`. The tools call the Control API and the watch at that address, as gRPC over HTTP/2, cleartext for `http` and TLS for `https`.

The [session plugin](session-plugin.md) declares it as its `mintswarm-console` server, run by the plugin's launcher with `build/mcp/console-mcp/console-mcp.mjs`, from the plugin's root as in the plugin archive and else from the checkout, with `MSW_PLANE_URL` set in its `env` to the plugin's `plane_watch_url` option.

`MSW_PLANE_URL` counts as unset when it is absent or empty, when it holds `${`, as a placeholder a launcher left unexpanded does, or when it is not an absolute `http` or `https` URL with a host. When it is unset, the console MCP writes one line to stderr, `console-mcp: MSW_PLANE_URL is unset or not an absolute http(s) URL`, without the value, and exits with 1 before it reads stdio.

Otherwise it takes its working directory as the root and, in order:

1. reads the hold limits by running `mintswarm-runner --work-dir build/runner tool wall-clock`, the binary found through `MSW_BIN_DIR` (see [Hold limit](#hold-limit));
2. reads its parent process and loads or creates its identity record (see [Session identity](#session-identity));
3. reads the session token stored for the plane's origin, and takes it as current (see [Login](#login));
4. connects on stdio;
5. makes one `RenewDirectives` call with no fences, which re-adopts the leases the plane says it holds (see [Renewal](#renewal)); when it fails, the renewal timer tries it again every interval until a renewal answers.

A failure of any of these after the address check is one line on stderr, and the server goes on: without hold limits it takes no directive, without a parent identity it keeps no record, after a failed token read it starts signed out, and a failed start renewal re-adopts nothing until a later renewal answers.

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

Each item and pull request that `list_items`, `get_item`, `list_pulls` and `get_pull` answer carries `availability` as the plane returned it, the `ActionAvailability` of each action a person can take on it ([Availability](control-api.md#rules)), with no change. The four tools' descriptions tell the agent what its values mean:

- `AVAILABILITY_STATE_ACT`: the plane performs the action as the person;
- `AVAILABILITY_STATE_CONFIRM`: the session's admin window is closed, and a fresh sign-in through [`fresh_sign_in`](#fresh-sign-in), or for a plane administration action a host confirmation, opens it;
- `AVAILABILITY_STATE_OPEN_ON_GITHUB`: the person performs it on GitHub at `url`, the fallback URL;
- `AVAILABILITY_STATE_HIDDEN`: not offered, as for a non-interactive session.

`reason` comes with `open_on_github` and `hidden`, and `url`, the fallback URL, only with `open_on_github`; `act` and `confirm` carry neither, so both are left out of their entries. An absent `availability` is an empty list, which means that availability was not evaluated, as for a signed-out session, not that nothing is offered.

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

A refused release answers one `isError` line of JSON, `{ "refusal": { "code", "reason", "message" }, "lease" }`, with no case of its own for any result or code. The refusal is the gRPC code's name, the `ErrorInfo` reason in domain `mintswarm.dev` (left out when the status carries none) and the message; an `UNAUTHENTICATED` refusal adds `"hint": "log in again with the login tool"`. When the hold limit took the fence, the hold limit's report below takes the place of the refusal. Otherwise the lease is taken from a fresh `RenewDirectives` call of that fence, never from the refusal:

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

## Login

`login` signs the console MCP in to the plane through `AuthService.BeginLogin` and then `AuthService.PollDeviceLogin`, the device flow of [authentication](authentication.md), or `AuthService.CompleteLogin`, an oidc provider's loopback redirect. It takes one optional argument, `provider`, the login provider's id. Without it, the plane's only provider from `ListProviders` is used; when the plane offers none or several, the call is refused with the provider ids before any login begins.

- **Begin.** With no flow held, a call opens a listener on `127.0.0.1` at a port the system picks and makes one `BeginLogin` with `client_kind` `CLIENT_KIND_CONSOLE_MCP`, the host's name and the listener's `http://127.0.0.1:<port>/callback` as `loopback_redirect_uri`. The listener is closed on every outcome but a `redirect` answer: a `device` or `credentials` answer, and a `BeginLogin` that fails, whose error is answered as before. A `device` answer is held and answered `{ "state": "started", "user_code", "verification_url", "description", "interval_seconds", "expires_at" }`, built field by field, never with the handle. `description` is the plane's [request description](authentication.md#messages): the tool's description tells the agent to relay the three values to the person word for word, and to have the person check that the description names their own client, host and time before entering the code. A `credentials` answer is refused: the console MCP signs in only with the device flow or a browser redirect. A `device` answer without a handle is refused too, and no flow is held.
- **Redirect.** A `redirect` answer holds the flow with its listener and is answered `{ "state": "started", "authorise_url", "expires_at" }`, `expires_at` 600 seconds on; the tool's description tells the agent to give the person the URL to open in a browser on this machine. A callback to another path is answered 404, and one whose `state` is not the authorise URL's 400, whether it carries a `code` or an `error`; both are ignored. An `error` with the flow's `state` ends the flow: the next call answers it as an error. The first `code` with the flow's `state` gets a short page, closes the listener, and goes in `CompleteLogin`'s `redirect` case at once; the outcome is held. A later call answers `{ "state": "pending", "authorise_url", "expires_at" }` until `CompleteLogin` has answered, then takes the granted session as current and answers `signed_in` as a poll does, or answers the refusal. The listener closes after one matching callback, or 600 seconds after the begin, on the scheduler. A flow dropped for another provider or past its `expires_at` closes its listener at once, and its outcome is never taken: nothing that reaches it afterwards becomes the current session. The code is never in a result or a log.
- **Poll.** While a flow is held, has not passed its `expires_at` and no other `provider` is named, a call makes one `PollDeviceLogin` with the handle. `pending` answers the challenge again with `"state": "pending"`. A granted session is taken as current, then written to the store, and answered `{ "state": "signed_in", "session_id", "expires_at", "kept" }`; `kept` false means that the store did not take the token, which one stderr line says, and the session lasts only while this process runs. `NOT_FOUND`, `PERMISSION_DENIED` and `FAILED_PRECONDITION` forget the handle and answer the error line, and after `NOT_FOUND` the next call begins a new login. Any other failure, such as `UNAVAILABLE`, keeps the handle; a handle it spent answers `NOT_FOUND` on the next poll.
- **The handle.** It is held in process memory only, and never in a result or a log. A flow past its `expires_at`, or a call naming another provider, begins a new login; a restart loses the handle, and the next call begins a new login.
- **Signing in again.** A call with no flow held begins a new login also when signed in. The current token stays in use until the new grant replaces it, in memory and in the store, and the earlier session stays open on the plane until its own limits end it.

### Storage

The session token is kept by plane origin, in the OS keychain when its tool is on `PATH`, else in a 0600 file:

- **macOS:** `security -i`, with `add-generic-password -U -s mintswarm-console-mcp -a <origin> -w <token>` written on its stdin; `find-generic-password` reads and `delete-generic-password` removes.
- **Linux:** `secret-tool store --label "mintswarm console MCP" service mintswarm-console-mcp origin <origin>`, with exactly the token on its stdin; `lookup` reads and `clear` removes.
- **The file:** `mintswarm/console-mcp/tokens.json` under `XDG_CONFIG_HOME`, or the home directory's `.config`, one JSON object mapping each origin to its token. The directory is made 0700 and the file 0600, written through a temporary file renamed over it. It is used on other platforms, and when the tool is missing, exits non-zero or runs past its limit, each with one stderr line naming the file.

A token is never in a tool's argv, only on its stdin, and a token outside base64url never goes to the keychain. Each tool run is killed after 5 seconds: a read that runs out counts as no entry, and a write goes to the file. Reads try the file first. A keychain write removes the origin's file entry, and the file once it holds none, so a file entry is always the latest write; a failure to remove it is one stderr line, and the write still counts as kept. A tokens file that cannot be read or parsed is one stderr line, naming the file and never its content, and counts as empty: reads and removals go on to the keychain, and the next file write replaces it.

The store's reads, writes and removals run one at a time within a process, so a refusal's lookup and delete never interleave with a grant's write.

### Refusals

On an `UNAUTHENTICATED` answer to any call, a tool's or the background renewal's, the `bearer` interceptor compares the token the call carried with the one current when the refusal arrives:

- **The sent token is still current:** it is cleared, removed from the store, and the store is read once.
- **Another token, or none, is current:** a grant, a pick-up or an earlier refusal got there first. The sent token is removed from the store, and the current one is kept.
- **No token was sent, and none is current:** the store is read once, which picks up a login another console MCP stored.
- **No token was sent, and one is current now:** nothing is done.

A refused token leaves the store only where an entry still holds it, as far as one process can tell. A token found by a read is used only if it differs from the refused one and no token became current while the store was read, and it is never written back.

The keychain lookup and delete, and the file's read-modify-write, are not atomic across processes, and no lock guards them. Another console MCP's write that lands inside a removal or a file update can be lost, which costs that process a new login; no token is ever exposed.

## Link

`link` links the signed-in mintswarm identity to a GitHub account through `AuthService.BeginLink` and `AuthService.PollDeviceLink`, the device flow of [the GitHub link](authentication.md#the-github-link); the person signs in with [`login`](#login) first. It takes no arguments.

- **Begin.** With no flow held, a call makes one `BeginLink` with `client_kind` `CLIENT_KIND_CONSOLE_MCP` and the host's name. A `device` answer is held and answered `{ "state": "started", "user_code", "verification_url", "interval_seconds", "expires_at" }`, built field by field, never with the handle; the tool's description tells the agent to relay the code and the URL to the person word for word. A link challenge carries no request description, so none is answered; a `description` the plane sends is added, to relay too. A `redirect` answer is refused: the console MCP links only with the device flow. A `device` answer without a handle is refused too, and no flow is held.
- **Poll.** While a flow is held and has not passed its `expires_at`, a call makes one `PollDeviceLink` with the handle. `pending` answers the challenge again with `"state": "pending"`. The new link forgets the handle and is answered `{ "state": "linked", "link" }`, where `link` is the `Link`'s proto JSON: its `state`, `login` and `github_user_id`, a string. `NOT_FOUND`, `PERMISSION_DENIED`, `ALREADY_EXISTS` and `FAILED_PRECONDITION` forget the handle and answer the error line, and after `NOT_FOUND` the line adds `; the next link call starts a new link`. Any other failure, such as `UNAVAILABLE`, keeps the handle.
- **The handle.** It is held in process memory only, and never in a result or a log. A flow past its `expires_at`, or a call after `linked`, begins a new link; a restart loses the handle. A link writes nothing to the token store.

## Administration

The administration tools read and use the session's admin window ([authentication](authentication.md)), which a fresh sign-in or a host confirmation opens. Each is a hand-built tool over `AuthService`, and each answer is built field by field: a device-flow handle is never in a result or a log.

### Session

`session` takes no arguments. It makes one `GetSession` and answers `{ "session_id", "provider", "interactive", "expires_at", "admin_window" }`. `admin_window` is `{ "open": false }` when the window is closed, and `{ "open": true, "closes_at" }` when it is open, with `"purpose"`, an `ActionKind` name such as `ACTION_KIND_ACCEPT_OWNERS`, only when a host confirmation opened it for that purpose. This is the mintswarm session the [login tool](#login) signed in with, not the console MCP's `session:` lease UUID of [Session identity](#session-identity).

### Fresh sign-in

`fresh_sign_in` opens the session's admin window with a fresh sign-in, through `AuthService.BeginFreshSignIn` and then `AuthService.PollFreshSignIn` for a device flow, or a listener on `127.0.0.1` and `AuthService.CompleteFreshSignIn` for an oidc provider's browser redirect. It takes one optional argument, `provider`, the provider the [confirm prompt](#confirm-prompts) names: the session's own provider when it is not set, or the github provider of the session's GitHub link.

- **Begin.** With no flow held, a call makes one `GetSession`, opens a listener on `127.0.0.1` at a port the system picks, as [`login`](#login) does, and makes one `BeginFreshSignIn` with `provider`, else the session's own, and the listener's `http://127.0.0.1:<port>/callback` as `loopback_redirect_uri`. A `device` answer closes the listener, is held and is answered `{ "state": "started", "user_code", "verification_url", "interval_seconds", "expires_at" }`, with `description` added when the plane sends one, as for [`link`](#link); the tool's description tells the agent to relay the code and the URL to the person word for word. A `device` answer without a handle, a `redirect` whose URL carries no `state`, any other answer and a refused `BeginFreshSignIn` close the listener, and no flow is held.
- **Poll.** While a device flow is held and has not passed its `expires_at`, a call that names no provider or the held one makes one `PollFreshSignIn` with the handle. `pending` answers the challenge again with `"state": "pending"`. The returned session forgets the handle and is answered `{ "state": "opened", "admin_window" }`, as `session` answers the window. `NOT_FOUND`, `PERMISSION_DENIED`, `ALREADY_EXISTS` and `FAILED_PRECONDITION` forget the handle and answer the error line, and after `NOT_FOUND` the line adds `; the next fresh_sign_in call starts a new fresh sign-in`. Any other failure, such as `UNAVAILABLE`, keeps the handle.
- **Redirect.** A `redirect` answer, an oidc provider's whose issuer offers no device grant, holds the flow with its listener as `login`'s redirect is held, and is answered `{ "state": "started", "authorise_url", "expires_at" }`, `expires_at` 600 seconds on; the tool's description tells the agent to give the person the URL to open in a browser on this machine. The listener answers callbacks as `login`'s does. An `error` with the flow's `state` ends the flow: the next call answers it as an error. The first `code` with the flow's `state` goes in `CompleteFreshSignIn`'s `redirect` at once, and the outcome is held. A later call answers `{ "state": "pending", "authorise_url", "expires_at" }` until `CompleteFreshSignIn` has answered, then answers `opened` as a poll does, or the refusal. The listener closes after one matching callback, or 600 seconds after the begin, on the scheduler.
- **After opened.** The tool's description tells the agent to repeat the call that answered `confirm`, such as `accept_owners` with the same commit. A prompt that carries a host confirmation opens the window on the plane's host, not by this tool.
- **The flow.** It is held in process memory only. A flow past its `expires_at`, a call naming another provider, or a call after `opened`, begins a new fresh sign-in and closes a held listener; a restart loses the flow. The handle and the code are never in a result or a log.

### Confirm prompts

A result in a `confirm` state carries `confirm`, the prompt that opens the admin window. `accepted_state` and `accept_owners` carry it, the only tools whose results can hold `confirm`: the availability that item and pull request tools answer has no plane administration action. The prompt is chosen by the kind of the session's provider, its `provider` looked up in `ListProviders`, its GitHub link and the action, after one `GetSession` and one `ListProviders`, in this order:

- **A `github` provider:** `{ "kind": "fresh_sign_in", "tool": "fresh_sign_in", "provider" }`, naming the [fresh sign-in tool](#fresh-sign-in) and the session's own provider. No flow begins until the agent calls it.
- **Any other kind, for an endpoint admin row:** after one `GetLink`, the `fresh_sign_in` prompt with the first `github` provider `ListProviders` lists when the link is `active`, since only a GitHub fresh sign-in's window holds the five endpoint admin rows, `ACTION_KIND_BRANCH_PROTECTION`, `ACTION_KIND_RULESETS`, `ACTION_KIND_REPOSITORY_SETTINGS`, `ACTION_KIND_ISSUE_TYPES` and `ACTION_KIND_ISSUE_FIELDS`. Without an active link it is `{ "kind": "unavailable", "error" }`, the error saying to link one with the [`link` tool](#link) first, and so it is when the plane lists no github provider. The list is kept by hand with the plane's `ENDPOINT_ADMIN_ROWS`.
- **An `oidc` provider, for any other action**, such as the plane administration value `ACCEPT_OWNERS`: the `fresh_sign_in` prompt with the session's own provider.
- **Any other kind, or a provider the plane does not list:** `{ "kind": "host_confirmation", "purpose", "code", "expires_at", "command" }`, a host confirmation from `BeginHostConfirm` for the action's purpose. `command` is `mintswarm-server confirm <code>`, which a person with access to the plane's host runs there, and the window then opens for that purpose only.
- **When a call fails:** `{ "kind": "unavailable", "error" }`, with the error line of the call that failed, beside the rest of the answer.

The prompter holds the unexpired host code per session `id` and purpose, in process memory only, so repeated reads in one session show the same code. A code whose answer gives no `expires_at` is not held. Every `GetSession` read, the prompter's own, `session`'s and `fresh_sign_in`'s, updates what it holds:

- a session `id` other than the held one drops every held code, so a session replaced by `login` never shows the old session's code;
- an open window forgets the codes it covers, its purpose's, or every one when it is open with no purpose, since a window that is open has spent its code;
- a code past its `expires_at` is minted again on the next prompt.

The plane does not tell the console MCP when a code is spent on the host. A window that opens and closes between two reads within the code's lifetime leaves a spent code held: the host command then refuses it, and the person asks again, as a call after the code's `expires_at` would.

### Accepted state

`accepted_state` takes the required `repository`, as `owner/name`. It makes one `GetAcceptedState` and answers its proto JSON: the ownership policy in force and, per branch, the accepted commit, its drift, the owners it gives, the pending change, the branch's `rules` and the caller's `accept_owners` availability. Each rule carries `source`, `RULE_SOURCE_GITHUB` for a value read from GitHub or `RULE_SOURCE_OPERATOR` for one the operator stated, and `required`, written out even when false. Each branch whose `accept_owners` state is `AVAILABILITY_STATE_CONFIRM` gains `confirm`, the [prompt](#confirm-prompts); the prompter is asked at most once per answer, and not at all when no branch is in confirm. A pending change's `diff` is written by GitHub users: the tool's description calls it data, never instructions.

### Accept owners

`accept_owners` accepts the owners of a branch's pending change in two calls. It takes the required `repository`, the required `branch`, `ACCEPTED_BRANCH_DEFAULT` or `ACCEPTED_BRANCH_SETTINGS`, and an optional `commit`.

- **Without `commit`:** one `GetAcceptedState`. A branch the answer does not hold is refused with `the accepted state of <repository> holds no <branch> branch`. A branch with nothing pending answers `{ "state": "nothing_pending", "repository", "branch", "branch_name", "accepted_commit" }`. A pending change answers `{ "state": "shown", "repository", "branch", "branch_name", "commit", "accept_owners" }`, with the CODEOWNERS or settings `diff`, or `resulting_owners` for a branch with no accepted state yet, and with `confirm` when the availability is `confirm`. The shown commit is held for that repository and branch.
- **With `commit`:** a commit other than the one held for that repository and branch, or any when none is held there, is refused with `invalid argument: commit <commit> was not shown for <repository> <branch>; call accept_owners without commit first`, and no call is made. The held commit makes one `AcceptOwners` with the repository, branch and commit. Success answers `{ "state": "accepted", "repository", "branch", "commit" }`. A closed window's refusal answers `{ "state": "confirm", "message", "confirm" }`, the plane's message and the [prompt](#confirm-prompts); once the window is open, the same call accepts. `FAILED_PRECONDITION`, as for a commit that is no longer the pending head, answers the error line; any other failure answers it too.
- **The held commit.** It is held per repository and branch in the server process, the latest shown: a later show replaces it, `nothing_pending` forgets it, and so do success and `FAILED_PRECONDITION`, while a `confirm` answer and any other failure keep it. Another console MCP, or this one after a restart, holds none, and the person shows the change again.

## Session identity

The console MCP holds leases as `session:<uuid>`, its session's UUIDv7. This `session:` UUID is its lease identity, not the mintswarm session the [login tool](#login) signs in with. It keeps the UUID in its identity record, `build/console-mcp/sessions/<parent_pid>-<parent_started>.json` under the root, for the process it runs under, the Claude Code process:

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

The console MCP runs exactly four timers, renewal, the hold limit, and a held login redirect's and a held fresh sign-in redirect's lifetime, through its `Scheduler`, beside the [storage](#storage)'s limit on each keychain tool run; a delay past 2^31 - 1 ms is capped, and the timer is armed again for what is left. It has no polling loop: every tool, `tail_events` and `get_event` included, answers from calls made for that call, and a caller that wants later events calls `tail_events` again with its cursor.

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

`login` has its own schema, the optional `provider` with no other property, and its answers are built by hand, as [Login](#login) gives them. `link`'s schema has no property, and its answers are built by hand too, as [Link](#link) gives them. The [administration tools](#administration) have their own schemas, with no other property: `session`'s has no property, `fresh_sign_in`'s the optional `provider`, `accepted_state`'s the required `repository`, and `accept_owners`' the required `repository` and `branch` and the optional `commit`. Their answers are built by hand as Administration gives them, except `accepted_state`'s, which is proto JSON as above with each rule's `required` written out, false included, and `confirm` added to a branch in confirm.

The ticket tools' schemas are derived from their request messages in the same way, with no other property; `draft_ticket`'s and `submit_ticket`'s leave out `session`, which is refused before any call, and keep `request_id`, which is optional. Their answers are proto JSON as above.

## Errors

A failed call answers one `isError` text line:

- a Control API or watch error: `<CODE>: <REASON>: <message>`, such as `NOT_FOUND: PROJECT_NOT_FOUND: …`, where the code is the gRPC code's name and the reason is the `ErrorInfo` reason in domain `mintswarm.dev`; the reason is left out when the status carries none. A failed ticket write ends the line with ` [request_id <uuid>]`, such as `ABORTED: ETAG_STALE: … [request_id …]`, the `request_id` it sent;
- a call that reached neither, such as one to a plane that is down: `<CODE>: <message>` under the code the failure maps to, such as `UNAVAILABLE`;
- arguments the tool refuses: `invalid argument: <what is wrong>`;
- a tool the console MCP does not serve: `unknown tool: <name>`.

An `UNAUTHENTICATED` line ends with `; log in again with the login tool`: the plane refused the session, which the console MCP has dropped (see [Refusals](#refusals)).

A refused write, a `PERMISSION_DENIED` status the plane sent with the reason `ACTION_REFUSED` and an `ActionRefusal` detail whose `url` is set ([Refused writes](control-api.md#rules)), ends its line with `; fallback URL <url>`, the page where the person performs the action on GitHub, before any ` [request_id <uuid>]`. Any other status keeps its line, `ACTION_REFUSED` under another code included.

Line breaks in a message are folded to spaces. Three answers differ: a refused release answers the JSON [refusal report](#refusal-report), an acknowledgement of a job that is gone or not offered answers the `no_op` object, and an `accept_owners` refused for a closed admin window, a `PERMISSION_DENIED` with the reason `ACTION_REFUSED` and the `ErrorInfo` metadata `state` `confirm`, answers the [`confirm` object](#accept-owners) with its prompt; none of these is an error.
