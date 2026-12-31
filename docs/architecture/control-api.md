# The Control API

The Control API, `mintswarm.control.v1`, is the one surface the [console MCP](console-mcp.md), the `mintswarm` CLI and the UI read the factory through. `mintswarm-server serve` answers it, with the watch, `mintswarm.watch.v1`, on one address: the API listener. Beside them, the listener serves `mintswarm.facts.v1`'s [fact feed](#facts), `ListFacts`, its `GetReport`, the report `mintswarm-runner tool metrics report` prints, over the facts table, and its `GetTotals`, the totals snapshot. The design is [#578](https://github.com/mintswarm/mintswarm/issues/578).

## Where it lives

- [`api/proto/mintswarm/control/v1/`](../../api/proto/mintswarm/control/v1/): the contract. `observe.proto` declares `ObserveService` and its requests, `control.proto` declares `ControlService` and its requests, `resources.proto` the resources they return, `intake.proto` declares `IntakeService` with its resources and requests, and `attention.proto` declares `AttentionService` with its rows, entries and requests. Each call's `google.api.http` annotation names its HTTP route.
- [`api/proto/mintswarm/watch/v1/watch.proto`](../../api/proto/mintswarm/watch/v1/watch.proto): the watch, whose `Subscribe` carries the one `google.api.http` annotation of `watch.v1`, the browser's route to the stream.
- [`api/proto/mintswarm/facts/v1/facts.proto`](../../api/proto/mintswarm/facts/v1/facts.proto): the facts, `FactsService` and its `FactRecord`, whose three RPCs carry `google.api.http` `GET` annotations. The package is outside `mintswarm.control.v1`.
- [`crates/core/src/observe.rs`](../../crates/core/src/observe.rs): `ObserveService`, over the work-item DAG's and the job queue's lock-free reads, over the open warnings, which [`crates/core/src/warnings.rs`](../../crates/core/src/warnings.rs) reads from the field maps and the GitHub status tables, and over the review log, which [`crates/core/src/runs/log.rs`](../../crates/core/src/runs/log.rs) reads from the pipeline engine's run revisions, its documents from the blob store.
- [`crates/core/src/control.rs`](../../crates/core/src/control.rs): `ControlService`, over the job queue's locked writes and the `actions` table.
- [`crates/core/src/intake.rs`](../../crates/core/src/intake.rs): `IntakeService`, over the `ticket_drafts` table and the work-item DAG's full rows. In `intake/`, `ticket.rs` holds the rules a ticket is judged by, `drafts.rs` the drafts' store, `search.rs` the ticket search's reads of the DAG, `submit.rs` the submit flow, `filer.rs` the ticket filers a submit files through, and `sql.rs` their SQL texts.
- [`crates/core/src/attention.rs`](../../crates/core/src/attention.rs): `AttentionService`, over the job queue's lock-free reads of the open interaction jobs, with the SQL texts of its own reads in `attention/sql.rs`, and the pure rules of [`crates/domain/src/interaction/attention.rs`](../../crates/domain/src/interaction/attention.rs): the served subject and its digest, the groups, the row order and the default view. Its writes and `ListDrafts` are in `attention/write.rs`, over the [replies](job-queue.md#replies)' store and the [item rules](permissions.md)' answer.
- [`crates/core/src/facts/service.rs`](../../crates/core/src/facts/service.rs): `FactsService`: its `ListFacts` and `GetReport` read the [facts table](../../crates/core/src/facts.rs)'s pages, with their cursor and their limit, and its `GetTotals` serves the [totals snapshot](metrics.md#totals) from the [totals read](../../crates/core/src/totals.rs) and the [telemetry sink](../../crates/core/src/telemetry_sink.rs); the records and the snapshot are built from the stored bytes in `mintswarm_proto::otlp`.
- [`crates/core/src/api_write.rs`](../../crates/core/src/api_write.rs): the rules the writes of `ControlService` and `IntakeService` share: the locked transaction, the replayed answer, the `session`, `request_id` and client fields, and the store errors.
- [`crates/transcode/`](../../crates/transcode/): `mintswarm-transcode`, which serves a tonic `Routes` as gRPC and as HTTP JSON on one port, and builds the OpenAPI document.
- [`crates/server/src/serve.rs`](../../crates/server/src/serve.rs): `ApiListener`, `api_services` and `serve_api`, which build the services and the routes and serve them through the transcoder.
- [`crates/server/src/control_api.rs`](../../crates/server/src/control_api.rs): the API's title and version, and the OpenAPI document that `mintswarm-server check --openapi` writes and checks.
- [`crates/cli/`](../../crates/cli/): the `mintswarm` CLI, a client of `ObserveService`, `IntakeService`, `AuthService` and `FactsService` that links only `mintswarm-proto`; see [The CLI](#the-cli).
- [`web/packages/api/`](../../web/packages/api/): `@mintswarm/api`, the TypeScript client. `createClient` has one function for each `ObserveService` route, generated from the OpenAPI document by [`web/scripts/generate.mjs`](../../web/scripts/generate.mjs), and `subscribe` reads the watch route; see [The watch stream](#the-watch-stream). `createAuthClient` holds the web UI's auth calls: `ListProviders`, `GetSession`, `GetLink`, `BeginHostConfirm`, `GetAcceptedState` and `AcceptOwners` over HTTP JSON, the [HTTP edge](authentication.md#the-http-edge)'s device poll and logout, and the start route's URL with the `login`, `link` or `fresh_sign_in` purpose. One request helper sends every call with `credentials: "include"`, every call other than `GET`, `HEAD` or `OPTIONS` with the `x-mintswarm-csrf` header, and a request body as JSON with `content-type: application/json`. Its `ControlApiError` carries the gRPC code, the `ErrorInfo` reason and the `ErrorInfo` metadata `state`, and `isConfirmRefusal` tells the `confirm` refusal of an administration action from the others.

## The services

| Service | Group | Served |
| --- | --- | --- |
| `ObserveService` | observe: the reads of [The routes](#the-routes) | Yes, on the API listener, over gRPC and HTTP JSON. `ListReady` and `GetPlan` are added by [#1631](https://github.com/mintswarm/mintswarm/issues/1631) (see [Reserved for the scheduler](#reserved-for-the-scheduler)). |
| `ControlService` | control: steering, interrupting, resuming, cancelling, retrying, claiming and handing over items, and acknowledging, renewing and releasing directives | Yes, on the API listener, over gRPC and HTTP JSON, with the directive calls `AcknowledgeDirective`, `RenewDirectives` and `ReleaseDirective` (see [Directives](#directives)); `Claim` and `HandOver` are added by [#2394](https://github.com/mintswarm/mintswarm/issues/2394), and the rest by [#1625](https://github.com/mintswarm/mintswarm/issues/1625). |
| `AttentionService` | answer and approve: the attention list, responses, drafts, approvals, comments and rejections | Yes, on the API listener, over gRPC and HTTP JSON, with `ListAttention` and `GetItemAttention`, and the writes `Respond`, `SaveDraft` and `AnswerPermission` with `ListDrafts` (see [Attention](#attention)); `GetItemAttention` marks an item's default run, its first-admitted live run. `Answer`, the entries' outcomes, approvals, comments and rejections are added by [#1965](https://github.com/mintswarm/mintswarm/issues/1965), and the deadline fields by [#1971](https://github.com/mintswarm/mintswarm/issues/1971). Planned: the separate count of the jobs on offer to session executors that #926's section 10 names. |
| `IntakeService` | intake: drafting, validating, searching and submitting tickets | Yes, on the API listener, over gRPC and HTTP JSON, with `DraftTicket`, `ValidateTicket`, `SearchTickets` and `SubmitTicket` (see [Intake](#intake)). |
| `OperateService` | operating the plane: runner registration and revocation, project adoption and release, secrets, under `/v1/admin/`; fact reports are `FactsService`'s (see [Facts](#facts)) | Not declared yet; [#1654](https://github.com/mintswarm/mintswarm/issues/1654) adds it. |

Reads bind `GET`. Writes bind `POST` with `body: "*"`, on a custom verb where the action is not a create, such as `POST /v1/projects/{project}/items/{number}:interrupt`.

## Transport

- **One listener.** `serve --api-listen <addr>`, `127.0.0.1:8788` by default, binds the API listener at start. Its routes hold `mintswarm.watch.v1.WatchService`, `mintswarm.control.v1.ObserveService`, `mintswarm.control.v1.ControlService`, `mintswarm.control.v1.IntakeService`, `mintswarm.control.v1.AttentionService`, `mintswarm.auth.v1.AuthService` and `mintswarm.facts.v1.FactsService`, served through `crates/transcode`: all over gRPC on cleartext HTTP/2, and `ObserveService`, `ControlService`, `IntakeService`, `AttentionService`, `FactsService` and `WatchService.Subscribe` also over HTTP/1.1 and HTTP/2 as HTTP JSON at their annotated routes; see [The watch stream](#the-watch-stream). `AuthService`'s `ListProviders` and its login RPCs answer without a session, and its other RPCs need one, as `authorization: Bearer <token>` metadata; its nine annotated RPCs, `ListProviders`, `GetSession`, `ListSessions`, `RevokeSession`, `Unlink`, `GetLink`, `BeginHostConfirm`, `GetAcceptedState` and `AcceptOwners`, also answer over HTTP JSON at their routes in [the `AuthService` table](authentication.md#authservice). While at least one login provider is served, every `WatchService` RPC and every `FactsService` RPC needs a session too, and an open `Subscribe` stream ends with `UNAUTHENTICATED` once its session no longer passes the check; with no provider served the watch and the fact feed answer without one. See [sessions and the session check](authentication.md#sessions-and-the-session-check). The transcoder forwards two HTTP headers to the services as metadata, `x-mintswarm-client`, the client an [action record](#the-action-record) names, and `authorization`. The webhook receiver, the plane's own `/healthz` and `/readyz`, and the [HTTP edge](authentication.md#the-http-edge)'s `/auth/` routes stay on `listen`, 8787.
- **The transcoder's own routes.** Beside the annotated routes it answers `/openapi.json`, the OpenAPI document of the annotated RPCs, and `/health`, `/health/live`, `/health/ready` and `/health/startup`. `/health/ready` answers `503`, since the routes hold no `grpc.health.v1` service; the probes to use are `listen`'s. Every other HTTP path gets `404`.
- **When it serves.** The listener serves once the watch log has opened and the API pool has found the job queue's schema, which the leader's migrations make; until then calls wait in the listener's backlog. The API pool is a second pool of up to 8 connections per instance, opened with `plane::open_job_queue` and given the projects' priority settings as the executor's queue is, so API reads and writes never take the executor's connections.
- **Connections.** A connection idle for 60 seconds is closed, a stream in progress keeping it open. No HTTP/2 keepalive pings are sent, so a `Subscribe` stream whose client vanished stays open until TCP notices.
- **Stopping.** On a stop the head follower ends, which ends the open `Subscribe` streams with `UNAVAILABLE`, and the listener is given 1 second past the drain deadline to stop; whatever it still serves then is cut.

## The routes

The POC serves the `ObserveService` reads below, `ControlService`'s three directive calls ([Directives](#directives)), `IntakeService`'s `DraftTicket`, `ValidateTicket`, `SearchTickets` and `SubmitTicket` ([Intake](#intake)), and `AttentionService`'s `ListAttention`, `GetItemAttention`, `Respond`, `SaveDraft`, `ListDrafts` and `AnswerPermission` ([Attention](#attention)). Each read below is unary and answers from lock-free reads of the plane's own state, never from the tracker: the [work-item DAG](item-dag.md#the-reads) for projects, items and pull requests, the [job queue](job-queue.md#the-reads)'s store for jobs, stage runs, directives and the budget, the [field maps](field-maps.md) and the GitHub status tables for the open warnings, and the pipeline engine's [run revisions](job-queue.md#the-postgres-store) for the review log. Each call reads one snapshot; only the review log's full view then opens the stored documents of the entries it serves, from the blob store.

| RPC | HTTP route | Answers |
| --- | --- | --- |
| `ListProjects` | `GET /v1/projects` | the projects, by id |
| `ListItems` | `GET /v1/projects/{project}/items` | a page of the project's items, the full rows of its tracker repository, newest `updated_at` first |
| `GetItem` | `GET /v1/projects/{project}/items/{number}` | one item, with the pull requests linked to it |
| `ListPulls` | `GET /v1/projects/{project}/pulls` | a page of the project's pull requests, newest `updated_at` first |
| `GetPull` | `GET /v1/projects/{project}/pulls/{owner}/{repo}/{number}` | one pull request |
| `ListJobs` | `GET /v1/projects/{project}/jobs` | the project's live jobs, newest first |
| `GetJob` | `GET /v1/jobs/{job}` | one live job, of any project or plane-wide |
| `ListStageRuns` | `GET /v1/projects/{project}/runs` | a page of the stage runs, running and ended, newest start first |
| `GetBudget` | `GET /v1/projects/{project}/budget` | what is left of the harness accounts the project's runners use (see [The budget](#the-budget)) |
| `ListDirectives` | `GET /v1/projects/{project}/directives` | a page of the project's directives: the pending ones in rank order, then those the request's `session` holds (see [Directives](#directives)) |
| `ListWarnings` | `GET /v1/projects/{project}/warnings` | a page of the warnings open for the project, plane-wide ones included, newest `opened_at` first (see [The open warnings](#the-open-warnings)) |
| `ListReviewLog` | `GET /v1/projects/{project}/review-log` | a page of the project's review log, its review rounds, gate rounds and cap decisions, newest first (see [The review log](#the-review-log)) |

A request's other fields are query parameters over HTTP JSON, such as `GET /v1/projects/widgets/pulls?open=true`.

## The budget

`GetBudget` (design [#1892](https://github.com/mintswarm/mintswarm/issues/1892), §4) answers what is left of the harness accounts a project's runners use, as the runners last reported it. It reads the [runner presence](job-queue.md#assignment) of the project's runners that have connected and are not revoked, in one statement, and polls no provider. There is no paging, since the answer is bounded by the project's runners, and an unknown project is `NOT_FOUND` with `PROJECT_NOT_FOUND`.

The `Budget` resource, in `resources.proto`, holds the `project`, the `plane_time` of the read, on which liveness, throttles and resets are judged, and `accounts`, one `AccountBudget` per account nickname:

| Field | Meaning |
| --- | --- |
| `nickname` | the account nickname the runners name in their `Hello`; empty for one runner that names none. Two unnamed runners may use different accounts, so each is an entry of its own |
| `limits` | one `AccountLimit` per usage limit the account's runners reported: its `name`, `used_percent`, `resets_at` and `observed_at`, when the figure was measured |
| `throttled`, `throttled_until` | whether a reported throttle is in force, and when the last one ends; the end is unset when one of them has no known end |
| `reports` | one `AccountReport` per runner: its `runner` id, the ids of its `harnesses`, whether it is `live`, when it was `last_seen`, its own `throttled` and `throttled_until`, and its `limits` as it reported them, each with `reset`, whether its reset time has passed, and its own `observed_at` |

Named accounts come first, by nickname, then the unnamed ones by runner id. Reports are ordered by runner id and limits by name, all bytewise.

**From reports to an account:**

- **Limits.** A figure counts when it has a `used_percent` and has not reset. One with no readable reset time counts only while its runner is live, since no reset time ends it. The account's `used_percent` is the highest figure that counts, with the `resets_at` and `observed_at` of the same report. Among equal figures it is the one with the latest `resets_at`, then the one measured last, an unknown time being older than any known one. When none counts, `used_percent` and `observed_at` are unset and `resets_at` is the latest one reported, if any.
- **Throttle.** The account is throttled while a report's throttle is in force. One with no known end, which is how an unreadable `throttled_until` is stored, counts only while its runner is live. The throttle is only shown: the plane holds back the runner that reported it, not the whole account.
- **Liveness.** A runner is live by the assigner's own rule and window ([Assignment](job-queue.md#assignment)).

**What an empty part means:**

| Answer | Meaning |
| --- | --- |
| `accounts` is empty | No runner of the project that is registered and not revoked has connected. The plane has no figures for this project. |
| an account with empty `limits` | Its runners have reported no limits. This covers an API-key account, which has none, and a runner that has not seen a figure yet. |
| a limit with no `used_percent` | The limit is known, but every figure for it has reset, is unreadable, or has no reset time and comes from a runner that is no longer live. |

None of these means "unlimited" or "0 % used".

- **When a figure was measured.** `observed_at` is the time the runner read the figure from its harness, by the runner's clock ([The usage poll](runner-protocol.md#the-usage-poll)). It is served as reported, even when it lies after `plane_time`, and is unset when the report holds no readable one. It decides nothing but the tie above: use only rises until a limit resets, so an old `used_percent` still reads as "at least this share is used". `last_seen` says when the plane last heard from the runner, and is not when a figure was measured.
- **A runner with several harnesses.** A runner names one nickname for all its harnesses, and its limits name no harness. More than one id in `harnesses` therefore says that the plane cannot tell which harness a limit belongs to, and limits of the same name are merged into one figure, the highest.
- **The project's scope.** Today `limits` and the throttle come from the asked project's runners only, so the use of an account that another project shares can be missing. `reports` never names another project's runners.

**Reserved fields.** Later issues add these, additively in `v1`. None is declared yet.

| Issue | Adds | Where |
| --- | --- | --- |
| [#249](https://github.com/mintswarm/mintswarm/issues/249) | the state (`open`, `soft`, `paused`), until when and why it is paused, and the credential mode | `AccountBudget` |
| [#249](https://github.com/mintswarm/mintswarm/issues/249) | the soft and hard thresholds that apply to a limit | `AccountLimit` |
| [#249](https://github.com/mintswarm/mintswarm/issues/249) | the project's fair share on the account | `AccountBudget` |
| [#317](https://github.com/mintswarm/mintswarm/issues/317) | the packing mode and the reservation | `AccountBudget` |

[#249](https://github.com/mintswarm/mintswarm/issues/249) also decides whether an account's limits and throttle then cover its use across projects.

## Directives

A directive (design [#577](https://github.com/mintswarm/mintswarm/issues/577), §5 and §6) is a read model over the [job queue](job-queue.md#the-reads), with no store of its own: an offer of one runner job to the session executors, or a runner job a console session holds. A console session names itself by its UUID, the lease holder `session:<uuid>` ([job-queue.md](job-queue.md#leases-and-fences)).

- **Pending.** A runner job of a work item that the offer rule, `job::offer::offered_unless_homed` in `crates/proto`, accepts: `open` or `failed`, not refused, with retries left, its work item not paused, its `not_before` passed, blocked by its own `capacity` job and by no other edge, and with requirements a Claude Code session meets, no `probes` and no `harness` other than `claude`, and not a bound job of a run whose home runner stands ([Bound jobs](job-queue.md#assignment)).
- **Held.** A runner job leased by a `session:` holder.

The `Directive` resource, in `resources.proto`:

| Field | Meaning |
| --- | --- |
| `job` | the `Job` resource, as `GetJob` answers it |
| `state` | `DIRECTIVE_STATE_PENDING` or `DIRECTIVE_STATE_HELD` |
| `rank` | a pending directive's 1-based place among the project's pending directives, in the claim order; 0 for a held one |
| `url` | the item's issue URL on the tracker |
| `model` | the job's `model` requirement; empty when none |
| `attempt` | the held lease's attempt id, which with the job and `lease_epoch` forms the fence; empty while pending. The attempt count is `job.attempts` |
| `lease_epoch` | the held lease's epoch; 0 while pending |
| `granted_at` | when the held lease was granted; unset while pending |
| `continued` | true only in the answer of the release that granted the job, rather than an acknowledgement; a listing serves every directive false. Only a published release grants jobs, which [#1799](https://github.com/mintswarm/mintswarm/issues/1799) adds; until then every directive is served false |

**`ListDirectives`** reads one snapshot of the queue. It ranks the pending directives with `claim_order::ranked` under the project's stride schedule and phase-2 guard, observed with the offered entries as a take observes them but not charged, and numbers them from 1; the held directives of `session` follow, by ascending job id. `session` is matched in its canonical text, the lower-case hyphenated UUID: one that is not a UUID is `INVALID_ARGUMENT` with `FILTER_INVALID`. With no `session`, no held directive is listed. `states` narrows to pending or held. A page token after a pending directive serves the pending ones ranked after its job in the next page's ranking, or from its rank on once that job is no longer pending, then the held ones; one after a held directive serves the held ones after its job. So one directive taken between two pages makes none skipped. When more changes happen ahead of the cursor in the same gap, such as a second take or a new offer ranked ahead of it, a page may skip or repeat a pending directive. The ranks a page serves are those of its own snapshot.

The `ControlService` calls, each `POST` with `body: "*"`:

| RPC | Route | Request | Answer |
| --- | --- | --- | --- |
| `AcknowledgeDirective` | `POST /v1/directives/{job}:acknowledge` | `job`, `session`, `request_id` | the held `Directive` |
| `RenewDirectives` | `POST /v1/directives:renew` | `session`, `fences` (`DirectiveFence`: `job`, `attempt`, `lease_epoch`) | `leases`, one `LeaseState` per fence (`renewed` with `expires_at`, or `revoked`); `held`, the fences of every lease the session holds; `plane_time`; `renew_after_seconds` |
| `ReleaseDirective` | `POST /v1/directives/{job}:release` | `job`, `session`, the fence (`attempt`, `lease_epoch`), `request_id`, and one `result` | `directive`, the directive after the release, and `granted`, the directives the release granted to the session, empty until published releases grant jobs ([#1799](https://github.com/mintswarm/mintswarm/issues/1799)) |

A release's `result` is one of `published`, a `Published` with exactly one of `artefacts` (a `PublishedArtefacts` holding each published artefact's per-issue `number` and canonical `sha256`), `head` (the full commit id the session pushed) or `outcome` (only for `prepare` and `commit`, which leave nothing on the tracker); `abandoned`; or `timed_out`.

`ControlService` in `crates/core/src/control.rs` serves them over the [job queue](job-queue.md#the-jobqueue-contract). A session's lease is the plane executor's, 60 s, from the one source `control::session_lease`, and a renewal answers `renew_after_seconds` 20, a third of it. The `session` and `request_id` are UUIDs, read in their canonical text, and the caller's identity is the holder `session:<uuid>`.

- **`AcknowledgeDirective`** takes the job with the queue's `take_offered`, in one locked transaction with the replay lookup and the action record. An offered job gets its `capacity` job deleted with its edge and is granted as a runner take grants it, its level charged in the project's stride schedule ([claim order](job-queue.md#claim-order)); the answer is the held directive. A job the session holds already answers the held directive and writes nothing. Another holder's lease is `DIRECTIVE_TAKEN`; a job in backoff, paused, exhausted or refused is `DIRECTIVE_NOT_READY`; and a job that is gone or not offered is `DIRECTIVE_NOT_FOUND`.
- **`RenewDirectives`** renews with the queue's `renew_held`, without the lock: only the unexpired leases of the given fences that the session holds, matched by job, attempt and epoch. Every other fence, one held by another session or whose `job` is not a job id included, is answered `revoked`. `held` lists the fences of every unexpired lease the session holds. It records nothing.
- **`ReleaseDirective`** with `abandoned` or `timed_out` fails the job with the queue's fenced `fail`, as `ATTEMPT_OUTCOME_KIND_FAILED` or `ATTEMPT_OUTCOME_KIND_TIMED_OUT`, under its kind's retries, in one locked transaction with the replay lookup and the action record. The job's fence, the job named and the holder must all match, else it is `DIRECTIVE_FENCE_STALE`, or `DIRECTIVE_NOT_FOUND` when the job is gone. The answer's `directive` is the job as it stands after the release, `DIRECTIVE_STATE_UNSPECIFIED`, since it is neither pending nor held, and with no lease fields. A release that exhausts the job's retries raises no escalation of its own. A `published` release is `UNIMPLEMENTED` with `PUBLISHED_UNIMPLEMENTED` until [#1799](https://github.com/mintswarm/mintswarm/issues/1799) reads its results: it is answered before anything is read, so the lease stays held and renewable and nothing is recorded.

### The action record

The `actions` table, from the migration `20261214195034_actions`, holds one row per committed write: an acknowledgement that granted a lease, a release that failed the job, a `DraftTicket` that stored or changed a ticket draft, or a `SubmitTicket` that filed one, a `Respond` that applied a reply ([replies](job-queue.md#replies)), a `SaveDraft` that stored a draft, and an `AnswerPermission` that made an item rule. It is written in the same transaction as that effect, under the job queue's lock, so a write that rolls back records none. A row holds:

- `identity`, the caller's session, `session:<uuid>`, until [#1654](https://github.com/mintswarm/mintswarm/issues/1654) authenticates callers;
- `client`, the `x-mintswarm-client` header, `console-mcp` from the console MCP, `cli` from the CLI, NULL when the call names none;
- `request_id`, `rpc`, the full method name such as `/mintswarm.control.v1.ControlService/AcknowledgeDirective`, and `target`, what the write changes: the job's id for a directive, the project's name `projects/{project}` for a draft's create, and the draft's name `projects/{project}/ticketDrafts/{draft}` for its update and its submit; the item's name `projects/{project}/items/{number}` for a `Respond` on an issue and a `SaveDraft`, the pull request's `projects/{project}/pulls/{owner}/{repo}/{number}`, in lower case, for a `Respond` on one, and the interaction's `projects/{project}/interactions/{interaction}` for an `AnswerPermission`;
- `recorded_at`, the plane's clock;
- `answer`, the encoded protobuf answer.

A call with the same identity, RPC, target and `request_id` within 24 hours of `recorded_at` gets that answer back and changes nothing. A refusal, a repeat acknowledgement by the holder, a replay, `RenewDirectives`, `ValidateTicket`, `SearchTickets` and the attention reads record no row, and only committed answers are stored, so a refused call sent again with the same `request_id` is evaluated again. So is one that failed `UNAVAILABLE`, unless its write was made all the same: when the database did not answer the commit, the write and its answer may be stored ([an unanswered commit](job-queue.md#the-postgres-store)), and the same `request_id` then gets that answer, where a new one could write a second time. Rows are not pruned.

The directive calls' error reasons:

| Reason | Code | When |
| --- | --- | --- |
| `DIRECTIVE_NOT_FOUND` | `NOT_FOUND` | the job is gone or not offered; the session treats it as a no-op |
| `DIRECTIVE_TAKEN` | `FAILED_PRECONDITION` | another holder leases the job |
| `DIRECTIVE_NOT_READY` | `FAILED_PRECONDITION` | the job is in backoff, paused, exhausted or refused |
| `DIRECTIVE_FENCE_STALE` | `ABORTED` | a release whose fence or holder does not match |
| `ARTEFACT_MISMATCH` | `FAILED_PRECONDITION` | a named artefact is missing from the item's issue, is not the rendered name of the action's artefact kind on that issue, or has a different canonical sha256; the lease is kept |
| `HEAD_MISMATCH` | `FAILED_PRECONDITION` | a push release's `head` is not the head of the item's pull request; the lease is kept |
| `REQUEST_INVALID` | `INVALID_ARGUMENT` | a `session` or `request_id` that is not a UUID, a `job` that is not a job id, or a release with no `result`; the `ErrorInfo` metadata's `field` names it |
| `PUBLISHED_UNIMPLEMENTED` | `UNIMPLEMENTED` | a `published` release, until [#1799](https://github.com/mintswarm/mintswarm/issues/1799); the lease is kept |

`UNAVAILABLE` answers a call when GitHub could not be read, the database could not be reached or did not answer in time, or the queue's lock wait ran out. With no answer from the database the acknowledgement or release may have been made; the console MCP retries with the same `request_id` while it keeps renewing.

## Intake

A client drafts a ticket over several calls, checks it, and then files it in the project's tracker repository. `IntakeService` in `crates/core/src/intake.rs` serves the three steps over the `ticket_drafts` table ([job-queue.md](job-queue.md#the-postgres-store)), the last through the keeper, and a search, so that a client can find a ticket that already exists before it drafts another:

| RPC | Route | Request | Answer |
| --- | --- | --- | --- |
| `DraftTicket`, a create | `POST /v1/projects/{project}/ticketDrafts` | `session`, `request_id` and the content | the new `TicketDraft` |
| `DraftTicket`, an update | `POST /v1/projects/{project}/ticketDrafts/{draft}:update` | `session`, `request_id`, `etag` and the content, which replaces the whole of the stored one | the `TicketDraft`, with its new `etag` |
| `ValidateTicket` | `GET /v1/projects/{project}/ticketDrafts/{draft}:validate` | the draft's name | `findings`, one per problem, and the `draft` in any state with its current `etag` |
| `SearchTickets` | `GET /v1/projects/{project}/tickets:search` | a title text and filters | a page of `Ticket`s and the `next_page_token` |
| `SubmitTicket` | `POST /v1/projects/{project}/ticketDrafts/{draft}:submit` | `session`, `request_id` and `etag` | the `TicketDraft`, `TICKET_DRAFT_STATE_SUBMITTED`, with the filed `issue` |

A draft is stored and answered as the client sent it, its text whole, and only `ValidateTicket` judges its content. Its id is a UUIDv7 the plane mints, its `etag` an opaque version that every update changes, and its `requester` the identity that created it, `session:<uuid>`, which an update keeps. Drafts are not pruned.

**`DraftTicket`** checks the request before it reaches the database, in this order: exactly one of `parent` and `name` is set, and well formed; `session` and `request_id` are UUIDs, read in their canonical text; an update has an `etag`; no text holds a NUL character and no issue number is above a `bigint`; the kind, components, labels and blockers are within the caps; and the title and the body are within the limits. Then, in one locked transaction:

1. A replay gets its stored answer, whatever has happened to the draft since.
2. A create needs the project to exist. An update needs the draft to exist, then its state to be `TICKET_DRAFT_STATE_DRAFT`, and then its `etag` to be the current one, so a draft that is being submitted or has been submitted is refused by its state even when the `etag` is stale too.
3. The draft is written with its [action record](#the-action-record).

**The limits** are GitHub's: 256 characters for a title and 65,536 for a body, counted in Unicode code points. A draft's body may have 64,512, since 1,024 are kept for the attribution line a submit adds. What is counted is the body as it is filed, its four headings and the criteria's numbers included, with every acceptance criterion as sent: a blank one counts too, although the filed body leaves it out. **The caps** are the plane's own: a draft has at most 64 components, 64 labels and 64 `blocked_by` entries, and a kind, a component or a label has at most 256 code points. A draft over a cap is `REQUEST_INVALID` naming the field.

**`ValidateTicket`** reads the draft and the issue numbers it names in one snapshot, changes nothing and records nothing. Its findings, in the order of the draft's fields:

| Reason | Field | When |
| --- | --- | --- |
| `KIND_INVALID` | `kind` | it is not `design`, `plan` or `implementation`, or `tracker.kinds` does not map it; `goal` and `idea` are not work kinds |
| `FIELD_MISSING` | `title`, `problem`, `suggested_approach`, `non_goals`, `acceptance_criteria` | it is empty or only whitespace, or no acceptance criterion is more than that |
| `TEXT_RESERVED` | `problem`, `suggested_approach`, `non_goals`, `acceptance_criteria` | a line opens `<!-- mintswarm:` once trimmed, or an ATX heading's text starts with `Decision` in any ASCII case, anywhere in the section, fenced or not; at most one finding for each of the two in a section, the criteria together |
| `COMPONENT_UNKNOWN` | `components` | the config's `components` does not name it; one finding for each distinct name |
| `ISSUE_UNKNOWN` | `parent`, `blocked_by` | the project's tracker repository has no full row of that number in the [work-item DAG](item-dag.md#the-reads); one finding for each distinct number |
| `LABEL_RESERVED` | `labels` | it equals a `tracker.ingest.trusted.labels` entry, ignoring ASCII case; one finding for each distinct label |

The kinds and the trusted labels are those of the latest settings commit the trust loop read. The component names are read once, at the head of the definitions location's ref, so a component added later is unknown until `serve` restarts. Until the settings load the call is `PROJECT_SETTINGS_UNAVAILABLE`, as it is while the [probe hold](projects.md#the-probe-hold) keeps the project, and a project whose settings never load, such as one with no code repository, always answers that.

**`SearchTickets`** reads, in one snapshot, the project's tracker repository and a page of its full rows there in the [work-item DAG](item-dag.md#the-reads), never a stub, and changes nothing and records nothing:

- **Query.** A row matches when its title or its short title contains `query`. Case is folded by Unicode's full upper-case mapping under the ICU collation `und-x-icu`, whatever the database's locale, so `straße` matches `STRASSE` and `σας` matches `ΣΑΣ`. The text is taken literally, `%` and `_` included, and is not normalised, so a decomposed accent does not match a composed one. An empty query is no query and matches every row. A row not reconciled since the tracker fields were added has no title yet, so only an empty query finds it, and its `Ticket.title` is unset.
- **Filters.** `kinds`, `states` (`msw-state` values), `open` (`ITEM_STATE_OPEN` or `ITEM_STATE_UNKNOWN`) and `components` combine with AND, and the values of one filter with OR. A component name is matched exactly as the label `tracker.components` builds for it, its per-name label or else its label template's, the label a ticket's `components` are read from. A name the project does not have, an empty name, and any name when the components are not read from labels match nothing. Only a search with `components` needs the project's settings.
- **Order and paging.** As `ListItems`: newest `tracker_updated_at` first, rows without one last, then by number, highest first. `page_size` 0 is 50, a larger one is capped at 200, and a negative one is `PAGE_SIZE_INVALID`. `page_token` is the keyset cursor of the paging [rule](#rules), bound to the call, the project and every filter, the query in its case as sent. A row inserted while a client pages is never served twice. A row updated meanwhile, a row without an update time that is then reconciled included, moves to the front of the order and can be missed on that pass.
- **A `Ticket`** has the issue's number, kind, open state, lifecycle state, title, short title, components (none while the settings have not loaded) and web URL.

The request is checked before the database is read, in this order: `parent`; the page size; the kinds, then a NUL character in `query`, `states` or `components`; and the page token. An unknown project is then `PROJECT_NOT_FOUND`, before a search with `components` in a project whose settings have not loaded is `PROJECT_SETTINGS_UNAVAILABLE`.

### SubmitTicket

**`SubmitTicket`** files a valid draft as an issue in the project's tracker repository, as the keeper, and answers the draft `TICKET_DRAFT_STATE_SUBMITTED` with the issue's number. `serve` gives `IntakeService` the keeper's filers, one per project's tracked repository on the keeper's shared token client; without the keeper, or for a project with no tracked repository, every valid submit is `TRACKER_FAILED` before anything is claimed. Each change to the draft is one fenced statement in a locked transaction of its own, and every tracker call is made between them, never while the job queue's lock is held.

1. **The request.** The draft's name, `session` and `request_id` as UUIDs, and a non-empty `etag`, before the database is read.
2. **The look**, in a locked transaction that rolls back. A replay gets its stored answer. Then an unknown draft is `DRAFT_NOT_FOUND`, settings not loaded `PROJECT_SETTINGS_UNAVAILABLE`, and a filed draft `DRAFT_SUBMITTED`. A `TICKET_DRAFT_STATE_SUBMITTING` draft goes on as a resume when its claim has the caller's identity and `request_id`, as a takeover when its claim is stale, and is otherwise `DRAFT_SUBMITTING`. Then a stale `etag` is `ETAG_STALE`, and a draft that is still a draft is judged as `ValidateTicket` judges it: a finding is `TICKET_INVALID`, with the findings as a `ValidateTicketResponse` detail.
3. **The body**, the filed sections, a blank line, the steer marker and the **attribution line**: ``Filed by the keeper for `<requester>` from ticket draft `<name>` through `<client>`.``, the client cut to the 1,024 code points the [limits](#intake) keep. The [marker guard](pipelines.md#built-in-actions) refuses a body holding any other marker line as `TRACKER_FAILED`, before anything is claimed.
4. **The submit claim.** A fresh claim first reads the keeper's recent issues once, to keep the tracker's clock from the reply as `since`, and then claims the draft only while it is still a draft at the version the look read: the draft becomes `TICKET_DRAFT_STATE_SUBMITTING`, held by the caller's identity and `request_id` at the plane's clock, with `since` and no orphans, its version kept. A takeover replaces the claimer only while the claim is still the one the look read and is at least `CLAIM_STALE`, 15 minutes, old by the plane's clock, compared in SQL as every claim age is; it keeps the version, `since` and the orphans. `CLAIM_STALE` is when another request may take over, not a bound on how long a submit may run: the fences keep a slow claimer safe. A claim or takeover that misses answers what a new look answers, `DRAFT_SUBMITTING` or `DRAFT_SUBMITTED`.
5. **The lookup**, on a resume or a takeover. It lists the keeper's own issues, open or closed, updated since `since`, so no one else can plant an issue a resume would adopt, up to three reads `LISTING_WAITS` apart, as GitHub's listing lags behind a create. An issue matches when its last two lines that are not blank are the steer marker and a line opening with the attribution line's stable prefix, up to the draft's name. The lowest match that is neither an orphan nor closed as a duplicate is adopted, and the other matches become orphans.
6. **The fence before the create.** With nothing found, the claimer re-reads its claim, and files nothing when it is no longer its own: `DRAFT_SUBMITTING`.
7. **The create**, always with no parent, with the kind's issue type from `tracker.kinds`, each component's label as `tracker.components` builds it, its per-name label or else its label template's, in either mode, `component:{name}` when no template is set outside labels mode, the extra labels, and the trusted labels only with `mintswarm_label`. A create the tracker refuses outright, with no issue found, **releases** the draft: back to `TICKET_DRAFT_STATE_DRAFT` with no claim and its version kept, answering `TRACKER_FAILED`, so the client fixes the draft or the tracker and submits again. The release applies only while the claim is the caller's and has no orphans; when orphans were added after the fence, the draft stays `TICKET_DRAFT_STATE_SUBMITTING` and the answer is still `TRACKER_FAILED`, and when the claim is another's it is `DRAFT_SUBMITTING`.
8. **The links.** A found issue first gets a missing type and missing labels. A draft with a parent then gets the sub-issue link, and every issue each `blocked_by` link the tracker does not list. A refusal here comes after the issue exists, so the draft stays `TICKET_DRAFT_STATE_SUBMITTING` for a resume.
9. **The fenced commit.** The claimer re-reads its claim, closes each orphan other than its issue as a duplicate, and commits `TICKET_DRAFT_STATE_SUBMITTED` with the number and its [action record](#the-action-record) only while the claim is its own with the orphans it read. An orphan the tracker answers is gone, deleted (410) or not found (404, as for an issue moved to another repository), counts as closed: a 404 cannot tell a gone issue from a repository the keeper lost, but the repository answered the submit's create or lookup just before. When orphans were added meanwhile it closes them and tries again, at most 8 rounds, then answers `TRACKER_UNAVAILABLE`. A fault between the closes and the commit leaves the claim to a resume, which closes them again harmlessly.
10. **A refused commit**, when the claim is another's, handles the claimer's issue by the draft's state: filed as another issue, the claimer closes its own as a duplicate; filed as its own, nothing; still `TICKET_DRAFT_STATE_SUBMITTING` under another claim, it adds its issue to the claim's orphans, for that claim's commit to close; back in `TICKET_DRAFT_STATE_DRAFT` after a release, it closes its own as a duplicate. Its own issue gone counts as closed, as an orphan's does. Each answers `DRAFT_SUBMITTING` and records nothing.

**The orphans** are the issues that claimers taken over filed in the window between their fence and their create. Whichever commits first, the taker or the taken-over claimer, every such issue ends closed as a duplicate, or gone, and exactly one issue of the draft stays open.

**Retrying.** A tracker failure that sending the call again does not help, a refusal, a token mint refused, or an answer the plane cannot accept, such as a type or labels not set, is `TRACKER_FAILED`; any other, such as a rate limit, retries that ran out or a write whose fate is unknown, is `TRACKER_UNAVAILABLE`. After either, and after a lost answer, the client sends the same `session`, `request_id` and `etag`: a draft still claimed by it resumes, finds the issue it filed and files no second one, and a committed submit replays its answer.

The four calls' error reasons:

| Reason | Code | When |
| --- | --- | --- |
| `PROJECT_NOT_FOUND` | `NOT_FOUND` | a create or a search in a project the plane does not know |
| `DRAFT_NOT_FOUND` | `NOT_FOUND` | there is no such draft, an unknown project in its name included |
| `DRAFT_SUBMITTING` | `FAILED_PRECONDITION` | an update of a draft that a submit holds, a submit of a draft another submit holds with a claim that is not stale, or a submit whose claim was taken over |
| `DRAFT_SUBMITTED` | `FAILED_PRECONDITION` | an update or a new submit of a draft that has been filed |
| `TICKET_INVALID` | `FAILED_PRECONDITION` | a submit of a draft with findings, carried as a `ValidateTicketResponse` detail with `draft` unset, up to 8,192 bytes of them |
| `ETAG_STALE` | `ABORTED` | an update or a submit whose `etag` is not the current one; `ValidateTicket` answers the draft as it is now |
| `REQUEST_INVALID` | `INVALID_ARGUMENT` | a malformed or missing field, a value the plane cannot store, a list or a name over the caps, or text over the limits; the `ErrorInfo` metadata's `field` names it, `body` for the sections together |
| `PAGE_SIZE_INVALID` | `INVALID_ARGUMENT` | a search with a negative `page_size` |
| `PAGE_TOKEN_INVALID` | `INVALID_ARGUMENT` | a search whose `page_token` is malformed, or of another call, project or filter |
| `FILTER_INVALID` | `INVALID_ARGUMENT` | a search with an unspecified or unknown kind, or a NUL character in `query`, `states` or `components`; the `ErrorInfo` metadata's `field` names it |
| `PROJECT_SETTINGS_UNAVAILABLE` | `UNAVAILABLE` | `ValidateTicket`, a submit, or a search with `components`, before the project's settings have loaded or while the [probe hold](projects.md#the-probe-hold) keeps it |
| `DATABASE_UNAVAILABLE` | `UNAVAILABLE` | the database could not be reached or did not answer in time, or a lock wait ran out; after a missing answer a write may have been made and its answer stored, so it is sent again with the same `request_id` |
| `DATABASE_FAILED` | `INTERNAL` | any other database failure |
| `TRACKER_UNAVAILABLE` | `UNAVAILABLE` | a submit's tracker request could not be made, or kept failing in a way that may pass; the commit's orphan rounds running out included |
| `TRACKER_FAILED` | `INTERNAL` | a submit's tracker request failed for good, the project has no filer, or the marker guard refused the body; a create refused outright releases the draft only when no issue of the draft was found and no other submit filed one, and otherwise the draft stays `TICKET_DRAFT_STATE_SUBMITTING` |

## Attention

`AttentionService` serves the attention list, what waits on a person, from the job queue's open interaction jobs and their [interaction records](job-queue.md#interaction-records). Both reads are unary and lock-free, each over one snapshot of the plane's own state, never the tracker; only the default view's team reads call GitHub.

| RPC | HTTP route | Answers |
| --- | --- | --- |
| `ListAttention` | `GET /v1/projects/{project}/attention` | a page of the project's attention rows in row order, and the jobs that wait for a runner |
| `GetItemAttention` | `GET /v1/projects/{project}/items/{number}/attention` | one item's entries, its live runs and its answered question sets |

- **Entries.** An entry is an open interaction a person can answer now: a job that something still blocks is not one, and a `capacity` job never is. It carries the interaction's id, its kind, job, run and call path, `opened_at`, `assigned_logins`, the served subject whole, as canonical JSON in an `UntrustedText`, and `subject_sha256`. A notice's entry adds its title, facts, links, incident and recipients; a review request's its reviewer and whether that is a team; and an escalation on a pull request's its reason, assignee and keyed head.
- **The served subject and its digest.** `subject_sha256` is the sha256 of the served subject's canonical JSON. A review request's served subject is its record's subject joined by `pull: {repository, number, head}`, the head being the pull row's current one, so its digest changes when the head moves. An escalation on a pull request's is its record's subject, which holds `reason` and, when keyed, `head`, joined by `pull: {repository, number}`, so its digest stays when the head moves. Every other kind's is its record's subject as stored.
- **Rows.** One per work item, keyed by its issue number, with its item and its open entries counted per `InteractionKind`; one per pull request without a work item, keyed `owner/name#number`, with its `PullRef`, its pull row's current `head_sha` and its review requests and escalations whole; and one per notice, keyed by its interaction id, with the notice whole.
- **Groups and order.** The groups are, in order: blocking (question sets, human calls, escalations, those on a pull request included, permission requests and `cancelled` ones), review requests, assumptions, and notices. A row is in the first group of its entries, and rows sort by group, then by their oldest entry's `opened_at`, then by row key.
- **The default view.** `view` is `ATTENTION_VIEW_DEFAULT`, which an unset view reads as, or `ATTENTION_VIEW_FULL`, every row. The default view is the caller's, the session of the request's `authorization` header with an active GitHub link; logins are compared without case. An item row is in it when the caller owns the item or nobody does, when it holds an open question set or assumption, or when one of its other entries assigns the caller. A review request is in it when it names the caller or a team of theirs; a notice when it has no recipients or names the caller or a team of theirs; and an escalation on a pull request when it assigns the caller or nobody. A pull request's row keeps the entries in view, and is left out with none. A caller the plane cannot identify, without the header, with a session the check refuses or with no active GitHub link, sees every row.
- **Team reads.** For an identified caller's default view only, after the snapshot, the members of each team that an open notice or review request names are read once through the keeper's team reads, each bounded by 5 seconds. A read that fails or runs out of time is logged as a warning naming the team: a notice addressed to that team stays shown, and a review request asked of it counts as not the caller's. Without the keeper every team read counts as failed.
- **Waiting for a runner.** `waiting_for_runner` counts the runner jobs that the project's open `capacity` jobs block, each once, with the oldest one's insertion time and their distinct requirements: harness, model and probes. Planned: a separate count of the jobs on offer to session executors.
- **`GetItemAttention`** answers the item, its live runs, first admitted first, each with its run id, pipeline and `admitted_at`, the default run marked `default_run`: the first-admitted live run, the run a message without one goes to ([replies](job-queue.md#replies)). Its entries follow, and then each question set already answered whose asking job is bound to a live run that does not hold the item's default owner row, with `answered` set and `resumes_after` naming the run that holds it.
- **Paging.** `ListAttention` pages under the [Rules](#rules), by a keyset of group, oldest entry and row key, bound to the project and the view. A row's group and oldest entry move as its entries open and end, so a row can move between pages while a client pages, and be skipped or repeated.
- **Errors** are `ObserveService`'s: `NOT_FOUND` with `PROJECT_NOT_FOUND`, or `ITEM_NOT_FOUND` when the tracker repository has no full row for the item; `INVALID_ARGUMENT` with `PAGE_SIZE_INVALID`, `PAGE_TOKEN_INVALID`, or `FILTER_INVALID` for an unknown view; `UNAVAILABLE` with `DATABASE_UNAVAILABLE`; and `INTERNAL` with `DATABASE_FAILED`.

### Writes

`AttentionService`'s writes answer what the attention list shows: a person's reply to an item, their draft of one, and their answer to a permission request. `attention/write.rs` serves them, and `ListDrafts` beside them.

| RPC | HTTP route | Answers |
| --- | --- | --- |
| `Respond` | `POST /v1/projects/{project}/items/{number}:respond`, and `POST /v1/projects/{project}/pulls/{owner}/{repo}/{number}:respond` for a message on a pull request, `body: "*"` | the sets the reply ended, each with its outcome, its questions' sources, `no_stage_ahead` and `resumes_after`, and the message it wrote |
| `SaveDraft` | `POST /v1/projects/{project}/items/{number}/draft:save`, `body: "*"` | the stored `ItemDraft`, with its new `etag` |
| `ListDrafts` | `GET /v1/projects/{project}/drafts` | a page of the `session`'s drafts in the project, by issue, each with its `etag` |
| `AnswerPermission` | `POST /v1/projects/{project}/interactions/{interaction}:answerPermission`, `body: "*"` | the new item rule's id, the answer with the rule it became, and the other requests it ended |

- **The caller** is the request's `session`, a UUID, as `session:<uuid>`: the [action record](#the-action-record)'s identity, the draft's key, and the identity a reply's outcomes and message and a permission answer record. A person's drafts are a session's until [#1654](https://github.com/mintswarm/mintswarm/issues/1654) names people.
- **The client.** `Respond` and `AnswerPermission` record where the person answered, so their `x-mintswarm-client` must be one of `ui`, `console-mcp`, `cli`, `tracker` and `check_action`; any other, or none, is `INVALID_ARGUMENT` with `REQUEST_INVALID` naming `x-mintswarm-client`. `SaveDraft` records the header, or NULL, as the other writes do.
- **One transaction.** Each write checks its request, then runs in one locked transaction of the job queue: the replay of its `request_id`, which answers the first answer and writes nothing, then the project, then its effect, then its action record. A refusal rolls back and records nothing.
- **`Respond`** applies the reply as [replies](job-queue.md#replies) says: it ends the sets it names, writes its message for the run it is for, and trims the sender's draft. The reply is structured: entries, each a set's rank with an answer by question id, labels and text, or `investigate` with text; a message; and the `run` it is for. An entry with no kind, or a `run` that is not a UUID, is `REQUEST_INVALID`. Both `owner` and `repo` name a pull request; one without the other is `REQUEST_INVALID`.
- **The draft's etag** is the revision the draft holds, opaque to the client. A `SaveDraft` without an `etag` creates the draft when the item has none; with an `etag` it replaces the draft only when that is the revision the draft holds. An `etag` that is not, an `etag` when there is no draft, and no `etag` when there is one are `ETAG_STALE`, and write nothing. Every stored draft, a save's and a trimming reply's, holds a new revision, above any a draft ever held, a deleted one's included. A replay is answered before the etag is checked.
- **`AnswerPermission`** takes the entry's interaction id, the `subject_sha256` its entry served, and the decision: an allow, a reject with an optional `message`, or an allow similar with its `prefix` words. A `message` without a reject, a `prefix` without an allow similar, an allow similar without a prefix, and an empty `subject_sha256` are `REQUEST_INVALID`. An interaction that is not of the route's project is `INTERACTION_NOT_FOUND`, whatever its state, before anything else is read of it; then a digest other than the entry's served one is `STALE_SUBJECT`. Both write nothing. The rest is the [item rules](permissions.md)' answer.
- **`ListDrafts`** pages under the [Rules](#rules) by issue number, in one snapshot, its token bound to the project and the session.

The writes' error reasons, beside the reads' and `REQUEST_INVALID`:

| Reason | Code | When |
| --- | --- | --- |
| `ALREADY_RESOLVED`, `INTERACTION_WITHDRAWN`, `INTERACTION_HELD`, `NOT_ANSWERABLE` | `FAILED_PRECONDITION` | a `Respond` names a set that takes no answer, the first such set's reason; or an `AnswerPermission`'s request takes none |
| `REPLY_INVALID` | `INVALID_ARGUMENT` | a `Respond`'s reply has faults |
| `RUN_ENDED` | `INVALID_ARGUMENT` | a `Respond`'s `run` is no live run of the item |
| `ITEM_ENDED` | `FAILED_PRECONDITION` | a message or a draft for an issue with no work item |
| `ETAG_STALE` | `ABORTED` | a `SaveDraft` whose `etag` is not the revision the draft holds, as above |
| `INTERACTION_NOT_FOUND` | `NOT_FOUND` | an `AnswerPermission` for an interaction that is not of the project |
| `STALE_SUBJECT` | `ABORTED` | an `AnswerPermission` whose `subject_sha256` is not the entry's served one |
| `NOT_PERMISSION_REQUEST`, `NO_POLICY`, `UNKNOWN_AGENT` | `FAILED_PRECONDITION` | the interaction is no permission request, its work item has no pinned policy, or the policy does not hold the asking agent |
| `RAW_ALLOW_REFUSED`, `SIMILAR_NOT_OFFERED`, `NARROWING_REFUSED` | `FAILED_PRECONDITION` | the item rules refuse the answer ([permissions](permissions.md)) |

A `Respond` refusal of the first four rows carries a `RespondRefusalDetail` beside its `ErrorInfo`: its late sets, each with its reference, reason, and who ended it, when, where and why; its faults, each with its reference and name; or the item's live runs, the default one marked. The list is kept to its longest leading part whose detail encodes within 8,192 bytes, its first entry always kept, so the `grpc-status-details-bin` trailer stays under a client's 16 KiB header limit.

## The open warnings

An open warning (design [#1892](https://github.com/mintswarm/mintswarm/issues/1892), §5) is a condition the plane has noticed and a person should know about. It asks for no answer. It is open from the moment the plane records the condition until it records the end, and `ListWarnings` lists open warnings only. Warnings have no store of their own: one snapshot reads the tables that already record the conditions, and no call raises, clears or acknowledges one.

The `Warning` resource, in `resources.proto`:

| Field | Meaning |
| --- | --- |
| `id` | names one opening: a condition that ends and comes back gets a new id. `field_drift:` and a sha256 over the drift entry's place, finding and `since_revision`, or `github_outage:` and the outage's id |
| `kind` | `WARNING_KIND_FIELD_DRIFT` or `WARNING_KIND_GITHUB_OUTAGE` |
| `project` | the project; empty for a plane-wide warning |
| `summary` | one line built from the project's own keys and fixed names, never from text read from a tracker |
| `opened_at` | when the warning opened |
| `field_drift`, `github_outage` | the details, by kind |

**Field drift** comes from the active drift entries of the project's [field maps](field-maps.md#findings-and-fallback), one warning per entry. The rows of a tracker the project no longer has are left out. Its details:

| Field | Meaning |
| --- | --- |
| `tracker`, `role` | the tracker's key in the project record, and the field role |
| `finding` | one `FieldDriftFinding` per finding the field maps record |
| `option` | the option concerned, as `UntrustedText`, since its name can come from the tracker; unset when the finding names none |
| `issues` | the issue of a labels conflict, or the issues a finding with no option name lists, ascending |
| `last_checked_at` | when a read, write or operator check of the role was last recorded; unset before any. It covers the whole role, so it does not say when one issue was last read |

It opens when a check adds the entry or brings a cleared one back, and closes when a check [clears](field-maps.md#clearing) it, when a changed mapping entry or a role turned off [resets the row](field-maps.md#tracking-the-config), or when the project drops the tracker.

**GitHub outages** are plane-wide, so every project lists them. They come from the `github_outages` rows with no end, each with its component's `github_status_components` row. The details are `component`; `status`, the last known one, such as `major_outage`; `status_since`; `last_polled_at`; and `unreachable_since`, unset while the polls read the component. An outage opens when a poll of GitHub's status page reads a status other than `operational`, and closes when a poll reads `operational` again, so both follow the poll's interval, 60 seconds by default. A status page that cannot be read neither opens nor closes one: an open outage stays listed with `unreachable_since` set, and its `status` is then only the last known one.

- **Filters.** `kinds` narrows to the kinds it names; an unspecified or unknown kind is `INVALID_ARGUMENT` with `FILTER_INVALID`. `plane_wide` set to true lists only plane-wide warnings, and set to false only the project's own.
- **Order.** Newest `opened_at` first, then by `id` ascending bytewise. The usual [paging](#rules) applies over those two keys.
- **An empty list** says that no condition of these kinds is open as far as the plane's last checks saw. It does not prove that everything is healthy: a field is checked only when the plane reads or writes it or an operator check runs, and a status page that has not been read opens no outage.
- **An unreadable drift entry** fails the call with `INTERNAL` and `DATABASE_FAILED`, whatever the filters, rather than leaving a warning out silently; [the plane's log](metrics.md#the-planes-log) names the tracker and the role. It lasts until someone corrects the stored row or the project drops the tracker: no mapping change, turned-off role or operator check repairs it.

## The review log

The review log (design [#1893](https://github.com/mintswarm/mintswarm/issues/1893), §4 to §6) is what a project's review rounds and gate rounds concluded, and the cap decisions taken on them, as the pipeline engine recorded them in its `run_revisions`. `ListReviewLog` reads it in one snapshot; nothing here records an entry. **It is empty until the engine is live** ([#1253](https://github.com/mintswarm/mintswarm/issues/1253)), since nothing writes the engine's tables before then.

**An entry** is one revision recorded by a job:

| Kind | The revision |
| --- | --- |
| `REVIEW_LOG_ENTRY_KIND_REVIEW`, a review round | data kind `review_result` |
| `REVIEW_LOG_ENTRY_KIND_GATES`, a gate round | data kind `gate_report` |
| `REVIEW_LOG_ENTRY_KIND_CAP_DECISION`, a cap decision | data kind `approval_record`, made because a review's loop ran out, referring to that review |

A copy made by a sequence's declared output has no job and is no entry, nor is an approval outside a review cap. Entries are served whatever their revision's validity, an invalidated round included, since the log is a history.

The `ReviewLogEntry` resource, in `resources.proto`; ids are hyphenated lower-case UUIDs:

| Field | Meaning |
| --- | --- |
| `entry` | the revision's id, a UUIDv7 in commit order |
| `project`, `item` | the run's project and issue number |
| `run`, `pipeline` | the pipeline run and its pipeline |
| `call_path` | the call path of the call site that recorded it |
| `round` | the revisions of the same run, call path and output up to this one, itself included, counting through passes and re-entered frames; a cap decision has its review's round. A recovery run starts again at 1. It is not the review cap's count, which restarts after a person's change request and may skip rounds |
| `judged` | what the round judged, an artefact's kind and sha256 or `pr_diff` or `pr_delta` and a commit; unset when nothing was recorded. It is for display, not review evidence |
| `job`, `attempt` | the job that recorded it, and its attempt, empty for a human call. The attempt log keeps attempts 30 days, so `ListStageRuns` may no longer serve it |
| `recorded_at` | when it was recorded |
| `review` | the verdict and the findings counted by severity, and in the full view the findings, in the review's order, each with its answer |
| `gates` | the verdict and the passed, failed and skipped counts, and in the full view each gate's name, status and message, never its output |
| `cap_decision` | the outcome, the pipeline's own name such as `continue`, `accept` or `stop`, who answered, and the `review_entry` it answers |

- **Answers.** A finding's answer comes from the latest address round recorded by a job that refers to the review, matched by finding id: how it was answered, its detail, and the `commit` that fixes it, served only when it is a full commit id, 40 or 64 lower-case hex characters. A finding that round does not name has no answer, and neither does a review no address round refers to. An answering document that is missing or does not read leaves the findings without answers, with a warning in [the plane's log](metrics.md#the-planes-log).
- **Views.** `REVIEW_LOG_VIEW_BASIC`, the default, which an unknown value reads as, serves every field but the findings and the gates, from the snapshot's columns alone. `REVIEW_LOG_VIEW_FULL` also opens each entry's stored document, and its answering one, after the snapshot, one at a time; a stored document never changes, so they agree with it. Ask for it with an `item` or a small `page_size`.
- **Filters.** `item` keeps the entries of runs for that issue. `kinds` keeps those of the kinds it names. `judged_kinds` keeps those whose `judged.kind` is one of the names, such as `plan`; code is `pr_diff` and `pr_delta`, and an unknown name matches nothing without an error. `passed` set to true keeps the `pass` reviews and the `passed` gate rounds, and set to false the failing ones; either value leaves out cap decisions. `recorded_after` keeps the entries recorded after that time, compared in whole microseconds.
- **Order and paging.** Newest first, by `entry` descending. The token's cursor is the last entry served, bound to the project and the filters but not the view or the page size. An entry is complete when it is recorded, and ids follow commit order, so nothing recorded while a client pages appears behind its cursor.
- **The page end.** A full page ends before an entry that would take its encoded entries over 2 MiB, and always holds one entry, so a page can be shorter than `page_size` while more follow: clients go by `next_page_token`. A single entry above 4 MiB, which many gRPC clients refuse, is served whole; the basic view still reads it.
- **Untrusted text.** Finding text, an answer's detail and a gate's name and message are `UntrustedText`, each cut at 4,096 bytes on a UTF-8 boundary with `truncated` and `original_length` set. It can quote hostile text; the wrapper marks it and does not neutralise it.
- **Errors.** An unknown project is `NOT_FOUND` with `PROJECT_NOT_FOUND`; a project with no entries gives an empty page. An unspecified or unknown kind, an `item` above a `bigint` or a time out of range is `INVALID_ARGUMENT` with `FILTER_INVALID`. In the full view, an entry's own document that is missing, is not UTF-8 or does not read fails the call with `INTERNAL` and `DATABASE_FAILED`; so does a stored summary that lacks a value or holds an unknown verdict, in either view. A blob store or database that cannot be reached, or a database that does not answer in time, is `UNAVAILABLE` with `DATABASE_UNAVAILABLE`.
- **Retention.** An entry lives as long as its run. Runs go with their project; pruning ended runs comes with [#1253](https://github.com/mintswarm/mintswarm/issues/1253). The response says nothing of pruned entries.

## The watch stream

The browser subscribes to the watch at `GET /v1/watch/events:subscribe`, on the API listener. It is the same `WatchService.Subscribe` the gRPC clients call, transcoded by `crates/transcode`: the same events in the same log order, the same marks and cursors, the same 64-stream limit, shared with the gRPC streams, and the same 10-minute unread rule. The Control API has no stream of its own: on an invalidation event the browser re-reads through `ObserveService`.

While a login provider is served, the watch needs a session. The browser presents it through the session cookie, which the transcoder turns into `authorization` ([the cookie carrier](authentication.md#the-http-edge)), and a program through an `authorization: Bearer <token>` header. The web UI must be served on `public_origin` for the cookie to reach the API listener, behind the one reverse proxy of [where the web UI runs](authentication.md#the-http-edge).

- **Kinds.** `GetServerInfo`'s `kinds` lists only the kinds the server produces; today they are `github.webhook`, with the body `GitHubWebhook`, `plane.merge_refused`, with `MergeRefused`, `plane.item_changed` and `plane.pull_changed`, below, `plane.directive_pending`, with `DirectivePending`, `plane.job_changed`, with `PlaneJobChanged`, `availability.link_changed`, with `LinkChanged`, which tells a client that an identity's GitHub link changed, so its availability may be stale ([the GitHub link](authentication.md#the-github-link)), `availability.role_changed`, with the empty `RoleChanged`, whose subject names only a repository whose roles may have changed, and `availability.item_changed`, with the empty `ItemChanged`, whose subject is an item, by repository, item kind and number, whose labels, assignees or state changed (the membership changes and item changes in [the GitHub link](authentication.md#the-github-link)). `Subscribe`, `ListWatchEvents` and `GetWatchEvent` show an `availability.link_changed` event only to sessions of the identity its body names, as the server sets the filter's viewer from the caller's session; to any other caller it is as if not stored, and a watch service without the session check shows none. `availability.role_changed` and `availability.item_changed` reach every caller. The plane kinds tell a client that the plane's own state changed:
  - `plane.item_changed`, with `PlaneItemChanged`: its subject is the item, by repository, item kind and number in `Subject`, and its body is empty.
  - `plane.pull_changed`, with `PlanePullChanged`: its subject is the pull request, by repository and number in `Subject` with item kind `ITEM_KIND_PULL_REQUEST`, and its body holds the linked item, unset when there is none.
  - `plane.directive_pending`, with `DirectivePending`: a runner job was offered as a [directive](#directives). The assigner appends it after an assign pass commits, one for each `capacity` job the pass raised for a job the offer rule accepts, and never for a grant a release continues. When the pass's commit is [unanswered](job-queue.md#the-postgres-store) its events may be missing; `ListDirectives` still gives the directives. Its envelope:
    - subject: the item's tracker repository in lower case, `ITEM_KIND_ISSUE`, the issue number, its URL `https://<git host>/<owner/name>/issues/<n>`, and the job in `job_id`;
    - actor: the plane, `ACTOR_TYPE_PLANE` and `ACTOR_CLASS_PLANE`, with no login;
    - attributes: `job_kind`, the kind's generated name such as `JOB_KIND_IMPLEMENT`, and `attempt`, `job.attempts + 1` in decimal, the attempt the take would start, not `Directive.attempt`;
    - summary: `plane.directive_pending <owner/name>#<n> <job_kind> attempt <n>`, built from those fields only;
    - body: empty;
    - delivery key: `plane.directive_pending:<job id>:<capacity job id>`, so each raised `capacity` job gives one event and a repeated append is a duplicate.

    The append runs after the pass's transaction and is not retried once its store retries run out: a lost append, or a job taken or changed before the append's read, is covered by the session's pull of `ListDirectives`.
  - `plane.job_changed`, with `PlaneJobChanged`: the [job log](job-log.md) stored a row that names a plane job. The [job-log follower](job-log.md#the-job-log-follower) appends exactly one event per such row; a runner-level or observed row, which names no plane job, gives none. A change of the queue that writes no job-log row gives none either. Its envelope:
    - subject: the job in `job_id` and, when the job has a work item, the item's tracker repository in lower case, `ITEM_KIND_ISSUE`, the issue number and its URL `https://<git host>/<owner/name>/issues/<n>`. An interaction whose record names a pull request gets that pull request instead: its repository in lower case, `ITEM_KIND_PULL_REQUEST`, its number and its URL `https://<git host>/<owner/name>/pull/<n>`. A job with no work item, such as a `sweep`, gets `ITEM_KIND_NONE` and only `job_id`, except a finished `effect` job, whose event names the issue of its last attempt. A job whose project has no tracker repository gets `ITEM_KIND_NONE` too;
    - actor: the plane, `ACTOR_TYPE_PLANE` and `ACTOR_CLASS_PLANE`, with no login;
    - attributes: `job_kind`, the job kind's generated name such as `JOB_KIND_IMPLEMENT`, and `log_kind`, the row's kind such as `priority_changed` or `interaction_ended`, only when it passes the form check. There is never an `event` attribute, which is `github.webhook`'s;
    - summary: `plane.job_changed <owner/name>#<n> <job_kind> <log_kind>`, or `plane.job_changed <job id> <job_kind> <log_kind>` without an item, built from those fields only, an absent one left out;
    - body: `job_id`, `item_seq`, the row's place in the job log as a hyphenated UUID, and `log_kind`, unset when the form check fails;
    - delivery key: `plane.job_changed:<item_seq>`, so a repeated append is a duplicate.

    The form check: the job log stores a runner's row kind as the wire sent it, so a kind reaches the event only when it matches `^[a-z0-9_.]{1,64}$`. A row whose kind fails still gives its event, with the kind nowhere in it.

    A finished job is deleted from the queue. An interaction's [record](job-queue.md#interaction-records) outlives its job, so its event names its kind and its issue or pull request whether or not it has ended, and the item also when the plane does not know the kind name. The kind and the item of any other job that is gone come from its newest row in the attempt log, the item only for a kind that always has a work item and for an `effect`. A job found in none of these gives an event with `ITEM_KIND_NONE`, the job id and no `job_kind`. A kind name the plane does not know, such as a newer instance's, leaves out `job_kind` too: a live job still names its work item, and a job that is gone names none.

  A plane event's body is a wake-up: the client re-reads through `ObserveService`, the item or pull request for the item and pull kinds, `ListDirectives` for `plane.directive_pending`, and `ListJobs` and `ListStageRuns` for `plane.job_changed`. `reconcile` and `reconcile_pull` append `plane.item_changed` and `plane.pull_changed` in their locked transaction, one per row whose version rose or that was inserted, pull rows an item write linked or unlinked included and deleted rows excluded, with no delivery key ([Work-item DAG](item-dag.md#reconciliation)). A caught-up stream gets them through the head follower, which polls the store every `HEAD_POLL` (1 s), so within that of the commit.
- **The store's limit.** Every call of the watch log in Postgres waits for each answer of the database no longer than its lock wait plus `ANSWER_MARGIN`, 30 s at the defaults, as the [job queue's answer limit](job-queue.md#the-postgres-store) does: the epoch read that opens it, every statement of an append, a read or a prune, the prune's cut and chunks included, their commits, `head`, `oldest` and the [job-log follower](job-log.md#the-job-log-follower)'s pass. A missing answer is `PgWatchLogError::Unanswered`, and its connection is closed; an unanswered commit may have happened, and `may_have_committed()` says so. The open tries again every interval until the store answers.
  - **The unanswered append.** An append that got no answer, classed `StoreFailure::Unanswered`, gets one further try even once its retry window, `APPEND_RETRY_FOR`, has passed, unless a stop's deadline passes first; ingest and the plane event appender both give it. A repeated append of an event that was stored is a duplicate: it does not move the head at once, and the head follower picks the event up on its next read.
- **Formats.** Newline-delimited JSON (`application/x-ndjson`) by default, one `SubscribeResponse` in ProtoJSON per line, such as `{"mark":{"kind":"MARK_KIND_CAUGHT_UP","cursor":"…","gapReason":"GAP_REASON_UNSPECIFIED"}}`, default values written as [JSON](#rules) says. With `Accept: text/event-stream`, server-sent events: one `data:` frame per message, and a keep-alive comment every 15 seconds.
- **The query.** The request travels in the query, by proto or JSON name: `filter.kinds`, `filter.repositories`, `filter.actors`, `filter.actor_classes`, `filter.include_opt_in`, `filter.include_dropped`, `after`, `start_at`, `heartbeat_seconds` and `include_payload`, a repeated key filling a repeated field, such as `?filter.kinds=github.webhook&heartbeat_seconds=5`. `filter.items`, `filter.parties` and `filter.attributes` cannot be set over `GET`. An unknown key is dropped, not refused, and so is a `filter.*` key that names no field or reaches through a repeated or map field. Any other `filter.*` key, one that names a settable field, makes the filter present, so it needs at least one `filter.kinds`; without one it is `400`. `after` and `start_at` together are `400`.
- **Errors.** An error before the stream starts gets its mapped HTTP status and the error body of [Rules](#rules), such as `400` for a malformed filter or cursor and `429` when the 64 streams are taken. Once the stream has started it answers `200`, and a failure ends it with one terminal frame carrying the error body: over NDJSON a last line whose `@type` is `type.googleapis.com/google.rpc.Status`, and over SSE an event of type `stream-error`, which `EventSource` delivers to `addEventListener("stream-error", …)`, not to `onerror`. A stop is such a frame, with `UNAVAILABLE`.
- **Resume.** A client resumes with `after` set to the last cursor it handled, and de-duplicates on `WatchEvent.id`. SSE frames carry no `id:` line, so `EventSource`'s own reconnect sends the original URL again, not a resume; a client reconnects itself with `after`.
- **Disconnects.** An HTTP client that closes its connection frees its slot once the server notices the close, at the latest on the next heartbeat write after it. A client that vanishes without closing holds its slot until TCP notices, as [Transport](#transport) says.
- **OpenAPI.** The served `/openapi.json` lists the route. The committed [`api/openapi/mintswarm.control.v1.openapi.json`](../../api/openapi/mintswarm.control.v1.openapi.json) covers `mintswarm.control.v1` only, so it does not.

## Facts

`FactsService`, `mintswarm.facts.v1`, is the plane's pull feed of facts and its reports over them; the plane pushes facts to no one. It is declared outside the `mintswarm.control.v1` services of [The services](#the-services), and is served on the API listener under the watch's session rule: `ListFacts` reads the facts table, `GetReport` serves the report over every row of it ([plane reports](metrics.md#reports)), which `mintswarm facts report` prints ([the CLI](#the-cli)), and `GetTotals` serves the totals snapshot ([totals](metrics.md#totals)).

- **The RPCs.** `ListFacts`, `GET /v1/facts`, returns a page of `FactRecord`s after the opaque `after` cursor, oldest first in feed order, with `next`, the cursor of the next page, which equals `after` on an empty page. `limit` is the most records a page holds: zero is the server's default, a larger value is capped, and a negative one is `INVALID_ARGUMENT`. `GetReport`, `GET /v1/facts/report`, returns the text `mintswarm-runner tool metrics report` prints for `window` (`FROM..TO`), `by`, `format` and `at`, which is the plane's clock when unset. `GetTotals`, `GET /v1/facts/totals`, takes an empty request and answers with one `opentelemetry.proto.collector.metrics.v1.ExportMetricsServiceRequest`, the totals snapshot. The request fields travel in the query. The control.v1 paging of [Rules](#rules) does not apply: the feed pages by `after`, `limit` and `next`.
- **Totals scope.** The totals snapshot holds one `ResourceMetrics` per live plane instance, by its id, keyed by its `service.instance.id` with `service.name` set, then the resources of every runner sample the telemetry sink holds, newest first, each passed through as the runner sent it. Its cumulative counters and histograms carry their instance's start as `start_time_unix_nano` and its last flush as `time_unix_nano`. Every value comes from the database, so it is the same whichever instance answers.
- **Paging and resuming.**
  - The cursor is the last row's feed id as hyphenated UUID text, opaque to clients. A cursor is malformed only when it does not parse as a UUID, and any UUID that parses is a position in the feed.
  - The limit defaults to 50 and is capped at 200.
  - A page holds the committed rows after the cursor in feed order, which is commit order, and on an empty page `next` equals `after` as it was sent.
  - A consumer resumes from its last `next` and gets every row once, rows appended meanwhile included.
  - The errors carry an `ErrorInfo` of [Rules](#rules): `INVALID_ARGUMENT` `CURSOR_INVALID` for a malformed cursor and `LIMIT_INVALID` for a negative limit, `UNAVAILABLE` `DATABASE_UNAVAILABLE` when the database is unreachable, and `INTERNAL` `DATABASE_FAILED` for any other failure, a stored row that does not decode included. `GetReport` refuses, before any read, with `INVALID_ARGUMENT` `WINDOW_INVALID` a window the tool would refuse, `GROUPING_INVALID` and `FORMAT_INVALID` an unspecified or unknown `by` and `format`, and `AT_INVALID` an `at` before the Unix epoch; a plane clock before the epoch, for a request without `at`, is `INTERNAL` `CLOCK_INVALID`.
- **OTLP over gRPC.** Each record is one standard OTLP message of the vendored protos, an `opentelemetry.proto.collector.trace.v1.ExportTraceServiceRequest` holding one span or an `opentelemetry.proto.collector.logs.v1.ExportLogsServiceRequest` holding one log record. Over gRPC any OTLP library decodes it.
- **HTTP JSON.** The HTTP JSON form is ProtoJSON as the transcoder writes it ([JSON](#rules)), not the journal's OTLP/JSON: `traceId` and `spanId` are base64, as ProtoJSON writes `bytes`, not the lowercase hex of the journal's lines; enums are names, such as `SPAN_KIND_INTERNAL`, not integers; and default values are written.
- **OpenAPI.** The committed [`api/openapi/mintswarm.control.v1.openapi.json`](../../api/openapi/mintswarm.control.v1.openapi.json) covers `mintswarm.control.v1` only, so it does not list `FactsService`. The served `/openapi.json` is built over every annotated RPC, so it lists `GET /v1/facts`, `GET /v1/facts/report` and `GET /v1/facts/totals`, and the transcoder routes them.

## Rules

- **Paging.** `page_size` is 50 when unset or 0, and a larger size is capped at 200; a negative one is `INVALID_ARGUMENT`. `page_token` is the previous page's `next_page_token`, an opaque keyset cursor over the sort key and the resource key, bound to its call, project and filters, so a page never repeats a row inserted while a client pages. A page can hold fewer than `page_size` rows while more follow, as a full page of the [review log](#the-review-log) can, so clients go by `next_page_token`. The exception is `ListDirectives`'s pending directives, which page by their rank in each page's snapshot: one directive taken between pages skips nothing, but more changes ahead of the cursor in the same gap may make a page skip or repeat one ([Directives](#directives)). The last page has an empty `next_page_token`. A malformed or foreign token is `INVALID_ARGUMENT`.
- **Filtering.** Filters are typed request fields: the filters of one request are combined with AND, and the values within one repeated field with OR. An unset filter, a zero number, an empty string or an empty list matches everything. There is no expression language.
- **Idempotency.** Every write carries a client `request_id`, a UUID; the plane keeps the identity, RPC, target and `request_id` with the committed answer for 24 hours, in the [action record](#the-action-record), and answers a replay of all four with the first answer. A write that changes a versioned resource also takes its `etag`, and a stale one is `ABORTED`. `RenewDirectives` is lease upkeep, not a write, and takes no `request_id`. The plane serves the directive writes, `AcknowledgeDirective` and `ReleaseDirective`, the intake writes `DraftTicket` and `SubmitTicket`, and the attention writes `Respond`, `SaveDraft` and `AnswerPermission`.
- **Errors.** An error is a `google.rpc.Status`, answered over HTTP JSON with its standard HTTP status, carrying an `ErrorInfo` detail in the domain `mintswarm.dev` whose `reason` is a stable upper-case name, such as `ITEM_NOT_FOUND`. The codes are `INVALID_ARGUMENT`, `NOT_FOUND`, `ABORTED`, `FAILED_PRECONDITION`, `PERMISSION_DENIED`, `UNAUTHENTICATED`, `RESOURCE_EXHAUSTED`, `INTERNAL`, `UNIMPLEMENTED` and `UNAVAILABLE`. `PERMISSION_DENIED` also answers a refused write, as below. `INTERNAL` is a failure that retrying does not fix, such as `DATABASE_FAILED`. `UNIMPLEMENTED` answers a `published` release until [#1799](https://github.com/mintswarm/mintswarm/issues/1799). `UNAVAILABLE`, which a client retries, means that the database or the tracker cannot be reached, that the database did not answer in time, that a lock wait ran out, that the project's settings have not loaded yet, or that the server is stopping. A write that failed so may have been made, and its answer stored, so the client sends it again with the same `request_id`.
- **Availability.** `Item` and `Pull` carry `availability`, the `mintswarm.auth.v1.ActionAvailability` of each action a person can take on them ([Availability](authentication.md#availability)); `Item` carries it in both views, `ITEM_VIEW_BASIC` and `ITEM_VIEW_FULL`. `ObserveService` fills it for the session of the request's `authorization` header; an empty list means availability was not evaluated, as for a read without that header, with a refused session, or with an input the evaluator could not read. `watch.v1` never carries it.
- **Refused writes.** A write the plane refuses, or GitHub refuses, is `PERMISSION_DENIED` with the `ErrorInfo` reason `ACTION_REFUSED`, and carries beside it a `mintswarm.auth.v1.ActionRefusal` detail with the action, the reason and the fallback URL, the GitHub page where the person performs the action themselves. A refused plane administration action, such as `AcceptOwners`, has no GitHub page, so its `ActionRefusal` carries no URL and its status a message of its own; one refused for a closed admin window carries reason unspecified and `ErrorInfo` metadata `state` = `confirm`, so the client opens the window and tries again.
- **Action ids.** Every response to a write that a person makes on GitHub through the plane carries `string action_id`, the plane's action id: the same text that `mintswarm.watch.v1.ActionRef.action_id` holds in the write's echo, so a client shows the action as sent until that echo arrives. No served write is one yet: the directive and intake writes are not, and [#1965](https://github.com/mintswarm/mintswarm/issues/1965) applies the rule.
- **JSON.** HTTP JSON is ProtoJSON as the transcoder writes it: camelCase names, enum names, 64-bit integers as strings, and default values written. Untrusted text keeps the `UntrustedText` wrapper of `watch/v1/github.proto`.
- **Versioning.** Additive changes stay in `v1`; a breaking change gets `control/v2/` beside it.

## The CLI

`mintswarm`, built from `crates/cli`, is the client people run to sign in to the plane, to link GitHub, to open the session's admin window, to read and accept a repository's accepted states, to read the factory, to draft, check, search for and file tickets, and to print the metrics report of the facts table. It is neither `mintswarm-server` nor `mintswarm-runner`, and links no workspace crate but `mintswarm-proto`. Each command makes its `ObserveService`, `IntakeService`, `AuthService` or `FactsService` calls over gRPC. The `tickets` commands send `x-mintswarm-client: cli`.

- **Config.** A TOML file at `--config PATH`, else `$XDG_CONFIG_HOME/mintswarm/cli.toml`, else `$HOME/.config/mintswarm/cli.toml`. A default path that does not exist reads as empty; a `--config` file that does not exist is an error. Unknown keys are refused. Its keys:
  - `address`: the API listener, an `http` URI, `http://127.0.0.1:8788` by default. Any other scheme, `https` included, and a bare `host:port` are refused.
  - `project`: the project the commands use.
  - `timeout`: the whole seconds a command waits for the plane's answer, connect included, 30 by default and at least 1. Any other value is a config error.
- **Global flags.** `--config PATH`, and `--project NAME`, which overrides the config's `project`. A command that needs a project and has neither is a usage error.

| Command | RPC | Request fields |
| --- | --- | --- |
| `projects list` | `ListProjects` | paging only |
| `items list [--state S]... [--waiting[=BOOL]]` | `ListItems` | `project`, `states`, `waiting` |
| `items get N` | `GetItem` | `project`, `number` |
| `pulls list [--linked[=BOOL]]` | `ListPulls` | `project`, `linked` |
| `pulls get OWNER/REPO N` | `GetPull` | `project`, `owner`, `repo`, `number` |
| `jobs list` | `ListJobs` | `project` |
| `jobs get ID` | `GetJob` | `job` |
| `runs list [--item N]` | `ListStageRuns` | `project`, `item` |
| `tickets draft [--draft NAME --etag E] [content flags]` | `DraftTicket` | `parent` or `name` and `etag`, the content, `session`, `request_id` |
| `tickets validate NAME` | `ValidateTicket` | `name` |
| `tickets search [QUERY] [--kind K]... [--state S]... [--open[=BOOL]] [--component C]...` | `SearchTickets` | `parent`, `query`, `kinds`, `states`, `open`, `components` |
| `tickets submit NAME --etag E` | `SubmitTicket` | `name`, `etag`, `session`, `request_id` |
| `login [--provider ID]` | `ListProviders`, `BeginLogin`, `PollDeviceLogin`, `CompleteLogin` | `provider`, `client_kind` `CLIENT_KIND_CLI`, `host`, the handle or the login token |
| `logout` | `Logout` | none; the stored session as its bearer |
| `link` | `BeginLink`, `PollDeviceLink` | `client_kind` `CLIENT_KIND_CLI`, `host`, the handle |
| `unlink` | `Unlink` | none; the stored session as its bearer |
| `session` | `GetSession` | none; the stored session as its bearer |
| `admin-window open [--purpose P]` | `GetSession`, `ListProviders`, then `BeginFreshSignIn` and `PollFreshSignIn`, or `BeginHostConfirm` and `GetSession` | `provider`, the session's own, and the handle; or `purpose` |
| `accepted-state OWNER/REPO` | `GetAcceptedState` | `repository` |
| `accept-owners OWNER/REPO [--branch default\|settings]` | `GetAcceptedState`, `AcceptOwners`, and those of `admin-window open` when the window is needed | `repository`; `branch`, `ACCEPTED_BRANCH_DEFAULT` unless `--branch settings`; `commit`, the pending head shown |
| `facts report --window FROM..TO --by item\|stage\|week --format md\|jsonl\|csv [--at TIME]` | `GetReport` | `window`, `by`, `format`, `at` (unset without `--at`) |

`facts report` sends `--window` as given, so the plane alone parses it, and `--at` is an RFC 3339 time; a `--by`, `--format` or `--at` value it does not take is a usage error before any call.

Every list, `tickets search` included, also takes `--page-size N` and `--page-token T`. `--waiting`, `--linked` and `--open` alone mean `true`, `=false` means `false`, and leaving them out leaves the filter unset.

NAME is the draft's full resource name, `projects/{project}/ticketDrafts/{draft}`, as the answer prints it. The content flags of `tickets draft` are `--kind`, `--title`, `--problem`, `--suggested-approach`, `--non-goals`, `--parent-issue N` and `--mintswarm-label`, and the repeatable `--criterion`, `--component`, `--blocked-by N` and `--label`. `tickets search --kind` takes `design`, `plan`, `implementation`, `goal` or `idea`. An update replaces the whole content, so a flag left out clears its field. The writes, `tickets draft` and `tickets submit`, send `--session UUID` and `--request-id UUID`, each a fresh UUIDv7 when unset. The CLI does not retry by itself:

- After `UNAVAILABLE` or `UNREACHABLE`, the same command is sent again with the printed `--session` and `--request-id`, and the same `etag` and content. That replays the stored answer, or resumes a submit it began.
- After `TRACKER_FAILED` or `DATABASE_FAILED`, the same command with the same ids is sent again once the cause is fixed.
- `tickets validate NAME` shows the draft's `state`. A draft back in `TICKET_DRAFT_STATE_DRAFT` is changed and submitted with its new `etag`.
- After `FAILED_PRECONDITION TICKET_INVALID`, the findings come from `tickets validate NAME`.

`login` and `logout` sign in and out as the [console MCP](console-mcp.md#login) does, and keep the session the same way, `link` and `unlink` link GitHub and drop the link, and `session`, `admin-window open`, `accepted-state` and `accept-owners` show the session and open its [admin window](authentication.md#sessions-and-the-session-check), and show and accept a repository's [accepted states](authentication.md#accepted-states-and-config-owners):

- **Login.** Without `--provider`, the plane's only provider from `ListProviders` is used; none or several is a usage error naming the ids, before any login begins. The CLI then opens a listener on `127.0.0.1` at a port the system picks, and makes one `BeginLogin`, with `client_kind` `CLIENT_KIND_CLI`, the host's name and the listener's `http://127.0.0.1:<port>/callback` as `loopback_redirect_uri`. A `device` or `credentials` answer, or a refused `BeginLogin`, closes the listener.
  - **Device flow.** A `device` answer without a handle is refused as `INTERNAL`, and nothing is polled. Otherwise stderr shows the plane's [request description](authentication.md#messages), so the person can check that it names their own client, host and time, then `Open <verification_url> and enter the code <user_code>`. The CLI polls `PollDeviceLogin` every `interval`, 5 seconds when unset and at least 1, until the grant arrives. A poll is tried again, after one `mintswarm: warning:` line, only after `UNAVAILABLE`, `UNREACHABLE` or a `DEADLINE_EXCEEDED` the transport raised; any other failure ends the login. Past `expires_at` the login ends with `DEADLINE_EXCEEDED`, saying to run `mintswarm login` again.
  - **Token.** A `credentials` answer reads the login token from stdin, never from the command line, a flag or the environment. At a terminal, echo is turned off, and input typed ahead dropped, before the prompt `Login token: ` is shown on stderr; the terminal's settings come back on every return, and SIGINT (Ctrl-C), SIGQUIT (`Ctrl-\`) or SIGTERM restores them and exits with 128 plus the signal's number, 130 for Ctrl-C. Otherwise one line is read from stdin. An empty token is a usage error. The token goes in `CompleteLogin`.
  - **Redirect.** A `redirect` answer, an oidc provider's whose issuer offers no device grant, writes `Open <url> in a browser to sign in` to stderr; the CLI opens no browser itself. The listener waits up to 600 seconds for the issuer's redirect. A request to another path is answered 404 and one whose `state` is not the authorise URL's 400, both ignored. An `error` with the right `state` ends the login with `PERMISSION_DENIED`; the first `code` with it gets a short page, and its `code` and `state` go in `CompleteLogin`'s `redirect` case. No redirect within 600 seconds ends the login with `DEADLINE_EXCEEDED`.
  - **Output.** The granted session is stored, and stdout gets the `SessionGrant` without its token: the session id, `expiresAt` and `idleLimit`. A session the store cannot keep is ended with one best-effort `Logout`, and the login fails with `CONFIG`.
- **Session.** The token is kept by the plane's origin, `http://` and the address's host and port, in the OS keychain when its tool is on `PATH`, else in `mintswarm/cli/tokens.json` under the config directory, `$XDG_CONFIG_HOME` or `$HOME/.config`, made 0700 with the file 0600, as the [console MCP's storage](console-mcp.md#storage) is, under the service `mintswarm-cli`. `security` on macOS and `secret-tool` on Linux get the token only on stdin, and only a base64url token. Their stdout is used only as a read's value and their stderr is discarded, so neither reaches the CLI's output, and each run is killed after 5 seconds. A keychain write is read back, and the token stays in the file, with one stderr line naming it, unless the read returns it. Every call carries the stored session as `authorization: Bearer`. A command's first call, after its own usage checks, is preceded by one `AuthService.GetSession`: when the plane refuses the session, as expired, revoked or no longer admitted, the command ends with `UNAUTHENTICATED` and a line saying to run `mintswarm login`, before its own call is sent, and the token stays stored until `mintswarm login` replaces it or `mintswarm logout` removes it. `logout`, `link`, `unlink`, `session` and `admin-window open` send the stored session unchecked, so their own call is the one an ended session fails. With no session stored, a command runs without one, except that `link`, `unlink`, `session`, `admin-window open` and `accept-owners` then end with a usage error before any call. `login` itself sends no session. Since `address` is `http`, the token crosses the network in clear to a plane that is not on loopback.
- **Logout.** With a stored session, one `Logout` carrying it. `OK` or `UNAUTHENTICATED` removes the token from both places and prints `{}`; any other failure keeps it. The keychain is read back after the removal, and an entry still there fails the logout with `CONFIG`, naming the origin and the service. With none stored, no call is made, one stderr line says so, and the exit code is 0.
- **Link.** `link` and `unlink` need a stored session: with none, each is a usage error, saying to run `mintswarm login`, before any call. The session is sent unchecked, as for `logout`, so an ended one ends the command with `UNAUTHENTICATED` and the line saying to run `mintswarm login`. `link` makes one `BeginLink`, with `client_kind` `CLIENT_KIND_CLI` and the host's name, and shows and polls its device challenge as `login` does, though a link challenge carries no request description; a `redirect` answer or none is `INTERNAL`. Past `expires_at`, or after a poll answered `NOT_FOUND` for an unknown, expired or spent handle, the link ends, saying to run `mintswarm link` again. `ALREADY_EXISTS` is the plane's refusal of a GitHub account linked to another identity. Stdout gets the `Link`: its state, login and GitHub user id. `unlink` makes one `Unlink` and prints `{}`.
- **The `session` command.** `session` prints the `GetSessionResponse`, whose `adminWindow` says whether the window is `open` and, while it is, its `purpose` and `closesAt`; it makes that one call.
- **Admin window.** `admin-window open` needs a stored session, with none a usage error before any call, and sends it unchecked. It reads the session with `GetSession` and looks its `provider` up in `ListProviders`. The window then opens one of two ways, and stdout gets the `Session` with it open:
  - **Fresh sign-in.** A `PROVIDER_KIND_GITHUB` provider gets one `BeginFreshSignIn` with that provider, whose device challenge is shown and polled with `PollFreshSignIn` as `login` polls its own, after `Waiting for the fresh sign-in to be approved...`. A `redirect` answer or none is `INTERNAL`; past `expires_at`, or after a poll answered `NOT_FOUND`, it ends saying to run the command again. The window it opens covers every purpose.
  - **Host confirmation.** Any other kind, a provider missing from `ListProviders` included, gets a host confirmation; an oidc session does until its fresh sign-in is built by [#2562](https://github.com/mintswarm/mintswarm/issues/2562). It needs `--purpose`, one of `accept-owners`, `runner-registration-token`, `login-token`, `revoke-any-session` and `plane-settings`, and without it ends with a usage error before `BeginHostConfirm`. Stderr gets `To open the admin window for <purpose>, run this on the plane's host before <expires_at>`, the indented line `mintswarm-server confirm <code>` ([the host confirmation command](authentication.md#the-host-confirmation-command)) and `Waiting for the host confirmation...`. The CLI then asks `GetSession` every 2 seconds until the window is open for the purpose, or for every purpose; failures that may clear are tried again as a device poll's are. Past the code's `expires_at` it ends with `DEADLINE_EXCEEDED`, saying to run the command again.
- **Accept owners.** `accept-owners` needs a stored session, with none a usage error before any call, and checks it with `GetSession` before `GetAcceptedState`, as other commands do. It reads `GetAcceptedState` and takes the `--branch` entry; a branch missing from the answer, or with nothing pending, is `FAILED_PRECONDITION` with nothing asked. Stderr then gets the pending change: the diff, or the resulting owners one login a line, with every control character but newline and tab, every format character of Unicode category Cf as of Unicode 15.1, the bidi controls, U+200B, U+FEFF and the tag characters among them, and the separators U+2028 and U+2029 written as `\u{..}`. A diff cut short adds `The change is cut short: <shown> of its <original> bytes are shown.`, and `code_owner_review_warning` adds a `mintswarm: warning:` line saying the branch does not require Code Owners review on GitHub. The prompt `Accept these owners for <repo> <branch> at <commit>? Type yes to accept: ` reads one line from stdin; only `yes`, trimmed and in any ASCII case, goes on, and anything else, an empty line and the end of input included, ends with `CANCELLED`, nothing on stdout and no `AcceptOwners`. There is no flag to skip the prompt. Then, by the branch's `acceptOwners` availability, `confirm` opens the window as `admin-window open` does, for `accept-owners`, `act` goes straight on, and any other state is `PERMISSION_DENIED`, naming it and its reason, with no write. `AcceptOwners` carries the commit shown, and stdout gets `{}`. A `confirm` refusal, `PERMISSION_DENIED ACTION_REFUSED` with the `ErrorInfo` metadata `state` `confirm`, opens the window and sends the same request once more, for the same commit, without reading the head again or asking again; a window already opened for the command is not opened twice, so a second refusal ends the command. A head that moved since is the plane's `FAILED_PRECONDITION`.

Every command, read or write, shares the same output and error form:

- **Output.** The answer goes to stdout as ProtoJSON, as the HTTP route writes it, with default values written, pretty-printed. One call gives one page: the next page is asked for with the answer's `nextPageToken`. `facts report` is the exception: it writes the answer's `text` as it is, with no newline added, and not as ProtoJSON. The `items` and `pulls` reads leave every `hidden` entry out of each record's `availability`, so an empty list means either that availability was not evaluated or that nothing is offered. When an entry left has the reason `link_broken`, one stderr line follows, `mintswarm: the GitHub link is broken (refresh failed or revoked), so run mintswarm link to link GitHub again`.
- **Errors.** A failure writes nothing on stdout and one error line on stderr, `mintswarm: CLASS: message`, and exits with its class's code. The error line is the last stderr line, after any challenge or `mintswarm: warning:` lines a login, a link or a store write wrote, and after the lines the admin commands wrote: the fresh sign-in's challenge, the host code and its `mintswarm-server confirm` line, the pending diff or owners, the cut line, the Code Owners review warning and the yes prompt. A write refused for its availability, `PERMISSION_DENIED ACTION_REFUSED` with an `ActionRefusal` that names a fallback URL, ends its message with `; reason R, fallback URL U`, `R` such as `link_broken` and left out when the refusal has no reason, and for `link_broken` with `; run mintswarm link to link GitHub again`, before any ids. A failed `tickets draft` or `tickets submit` ends its line with ` [session S request_id R]`, the ids it sent, on every failure after the command line and config are read: `UNREACHABLE`, an RPC refusal and `INTERNAL`. It never does on `USAGE` or `CONFIG`.

| Class | Exit | When |
| --- | --- | --- |
| the gRPC code, such as `NOT_FOUND`, then the `ErrorInfo` reason when there is one, such as `NOT_FOUND ITEM_NOT_FOUND` | 1 | the plane answered the call with an error, `UNAVAILABLE` included; `UNAUTHENTICATED` for a stored session that has ended, with a line saying to run `mintswarm login`; `DEADLINE_EXCEEDED` for a device code or a host confirmation code that expired; `CANCELLED` for an `accept-owners` that was not answered `yes`; `ALREADY_EXISTS` for a GitHub account linked to another identity |
| `INTERNAL` | 1 | the CLI could not write the answer, or the plane's answer is unusable, such as a device challenge without a handle |
| `USAGE`, `CONFIG` | 2 | a bad command line or config; clap's own parse errors keep clap's output |
| `UNREACHABLE` | 3 | nothing answered at `address`: the connect failed, within its 5-second connect timeout, or no answer came within `timeout`; a write may still have taken effect |

## Authentication

The Control API's services check no caller yet. While at least one login provider is served, the watch and `AuthService`'s session RPCs need a session ([sessions and the session check](authentication.md#sessions-and-the-session-check)); `ObserveService`, `ControlService`, `IntakeService` and `AttentionService` stay unchecked, so the attention writes take their caller from the request's `session` and check no one's authority, and `ListDrafts` lists the drafts of any `session` it is given; `ObserveService` checks the session of an `authorization` header only to fill availability, and `AttentionService` only to know the caller of the [default view](#attention), and each serves the read without it all the same. A browser presents its session through the session cookie the [HTTP edge](authentication.md#the-http-edge) sets, and a request other than `GET`, `HEAD` or `OPTIONS` that carries it also needs the `x-mintswarm-csrf` header, or is `403` with `CSRF_HEADER_MISSING`. The web UI must be on `public_origin`, listed as an `--api-origin`, behind the one reverse proxy of [where the web UI runs](authentication.md#the-http-edge). The API listener is for loopback only, so publish it on `127.0.0.1` only, as `compose.yaml` does. The CLI sends its stored session on every call, and checks it with `GetSession` before a command's first call ([the CLI](#the-cli)). Authentication and authority of the Control API's services are added by [#1654](https://github.com/mintswarm/mintswarm/issues/1654).

Loopback keeps other machines out, but not a web page open in a browser on the same machine, so the listener judges which pages may call it. These are the pages of its own origin and of each allowed origin, which `serve` is given with the repeatable `--api-origin <origin>`, such as `--api-origin http://localhost:5173`. None is given by default. The rule covers gRPC, gRPC-Web, the annotated routes and the transcoder's own routes, and runs before any service does:

1. **Host.** The request's `Host` is an IP address, `localhost` or the host of an allowed origin, on any port. Any other name could be a DNS name that an attacker's page rebound to the listener's address, so it is refused.
2. **Origin.** The request's `Origin` is an allowed origin, or the listener's own: `http://` followed by its `Host`. Any other is refused, `null` included.
3. **CORS.** Only allowed origins get CORS headers, so only their pages can read an answer across origins. The preflight of any other page gets none, and its browser stops there.

- **The refusal** is `403` with `PERMISSION_DENIED` and the reason `HOST_NOT_ALLOWED` or `ORIGIN_NOT_ALLOWED` over HTTP JSON, and `PERMISSION_DENIED` without an `ErrorInfo` over gRPC and gRPC-Web.
- **A request without `Host`** skips the first step and is judged by its `Origin` alone, which then has to be an allowed one. gRPC clients send none over HTTP/2, whose `:authority` is not judged. Browsers always send one over HTTP/1.1 and speak no cleartext HTTP/2. A reverse proxy that passes browser traffic on as cleartext HTTP/2 has to send `Host`, or the first step does not cover it.
- **A request without `Origin`** passes the second step. Programs such as the CLI and the console MCP send none, but neither do browsers on some `GET`s, such as those of an image or a script. A foreign page can thus make a `GET` run, though it cannot read the answer. On the watch, such a `GET` holds one of the 64 shared streams until it closes. A `GET` route must therefore never change anything.

The rule stops web pages, not programs, which can send any header.

## Reserved for the scheduler

[#1631](https://github.com/mintswarm/mintswarm/issues/1631) designs the scheduler and adds these to `observe.proto` and `watch.proto`, additively in `v1`. None is declared yet.

- **`ListReady`**, `GET /v1/projects/{project}/ready`: the ranked ready list towards an optional `target`, or across the whole graph without one, each entry with its rank key and why it is ready.
- **`GetPlan`**, `GET /v1/projects/{project}/plan`: the whole plan towards the same optional `target`, with its lanes.
- **`plane.ready_set_changed`**, a `watch.v1` kind keyed by the target whose ready set changed, or by the whole graph.

A target is an item's repository and number. It may be any full row of the work-item DAG, of any kind or none: goals are optional and nothing depends on them. A target with no full row is `NOT_FOUND`. Both calls answer from the DAG's lock-free reads and the queue, never from the tracker, and the rank comes from the graph's edges only.
