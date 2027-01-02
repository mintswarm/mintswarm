# mintswarm-server

The control-plane server binary. `serve` runs the control plane, which receives the GitHub Apps' webhooks into its watch log, serves that log to watch clients and keeps each issue's `msw-state` in step from them, judges the approvals given on the tracker, merges the factory pull requests a person approved and, as the keeper, files the ticket drafts submitted through the Control API in each project's tracker repository; `state-sync` applies the `msw-state` rule once to the issues it is given, through a running `serve`; `approvals` judges the approvals of the issues and the pull requests it is given once, through a running `serve`, and `approvals commands` prints a package's Commands section; `migrate` applies its database migrations, and `migrate check` checks a branch's migration tree against its merge base without a database; `secret set` loads a file's bytes, such as an App's private key, as a new version of an entry in the SecretStore; `webhooks` receives the same webhooks and appends each verified delivery to a log file; `check` checks the plane's own files in the repository; `token` mints an installation token for one repository; `comment` posts a comment as the keeper; `assign` and `release` assign and release an issue's owner as the keeper; `request-review` requests a pull request's review from a covering set of its code owners as the keeper; `reclassify` re-types a split implementation issue as a plan, and checks a parent's type, as the keeper; `tool` runs the plane's jobs and built-ins for one subject, `tool file-tickets` filing an approved decomposition's children as the keeper, `tool land` landing a pull request as the keeper through the keeper's land operation, `tool close-issue` closing an issue a merged pull request delivered, or another issue replaced, as the keeper, `tool settle-threads` resolving a pull request's settled review threads as the keeper before approval is asked, and `tool tag-release` tagging a release on a commit of the work branch as the keeper; `cla rows`, `cla record` and `cla mark-evidence` move the plane's CLA records between its database and the files `tool cla check` reads and prints; `login-tokens create`, `login-tokens revoke`, `login-tokens remove` and `login-tokens list` manage the static login tokens of the plane's token login providers; `confirm` confirms an administration action on the plane's host with a one-time code; `project setup settings` fills in a project setup file's settings location and writes the default repository settings documents, after reading each code repository's fork status with the operator's own token; `project setup memories` creates the memory store branch as the bee and protects it with two rulesets made as the envoy's signed-in user; `project setup landing` requires `mintswarm/landing` and the always-run CI checks on a repository's work branch through a ruleset made as the envoy's signed-in user; and `project fields setup`, `project fields check` and `project fields status` create a tracker's missing issue fields and options, check its field roles and its settings location, and print its field roles' states, with the operator's own token.

## Running the control plane

```sh
mintswarm-server serve --config mintswarm.yaml
```

`--config` defaults to `mintswarm.yaml` in the current directory; `mintswarm-server serve --help` lists the other options and their defaults. On start, `serve`:

1. loads the settings and refuses a `development_runner` project with no code repository, a zero retention bound, two projects that name one repository, in any role, with an error naming both, a project with a code repository when the settings give no `apps.keeper`, and a github login provider when they give no `apps.sign-in.client_id`, each before it connects or binds anything, then builds the client of GitHub's status page with the `github_status` settings;
2. loads the webhook secret, as `webhooks` does (see [The webhook secret](#the-webhook-secret)), then opens the SecretStore from `secret_store`, before it connects or binds anything, and exits 1 with one line naming `secret_store.key` when the key cannot be read or is not the base64 of 32 bytes;
3. when there are projects and one has a code repository or `apps.keeper` is set, or `development_runner` is set, opens a pool, waits for the database, with one `{"at":"…","watch_log":"waiting_to_open","error":"…"}` line whenever its failure changes, and, once the [descent gate](#the-descent-gate)'s first check has passed, reads the App keys' SecretStore entries, the keeper's and, with `development_runner`, the bee's, in one transaction, then exits 1 when the keeper's cannot be used, or goes on (see [the keeper's key](#webhooks-and-the-watch) and [the development runner](#the-development-runner)), all before it binds anything; a stop while it waits exits 0. With neither, it neither connects nor waits here. Then, with `--log`, it opens the delivery log, as `webhooks` does: in append mode, created if absent, in a directory that must exist;
4. binds `listen` and `--api-listen`, and prints `mintswarm-server serve: listening on http://<addr>` and `mintswarm-server serve: serving the API on http://<addr>` on stderr, and with `--log` `mintswarm-server serve: appending deliveries to <path>`; with `development_runner` set, it also binds its `listen`, prints `mintswarm-server serve: serving the development RunnerService on http://<addr>` and serves it there (see [The development runner](#the-development-runner)), and without it binds nothing more;
5. starts receiving webhooks on `listen`, and waits for the descent gate's first check to pass and for the watch log's tables, trying every second, then ingests and prunes, and once the job queue's tables exist too, serves the watch, the Control API and the fact feed's `FactsService` on `--api-listen` (see [Webhooks and the watch](#webhooks-and-the-watch));
6. once the descent gate's first check has passed, takes the leader lock, a Postgres session advisory lock held on a connection of its own;
7. applies the database migrations, as `migrate` does, the descent gate checking the ledger under the migration lock before any migration runs, recording each pending migration's code floor, and then checks the descent gate again, over every code floor row, the ones it has just applied included; with `--strict-code-floors`, a pending migration whose code-floor header does not resolve refuses the start before any migration runs;
8. reconciles `projects:` in the settings into the project tables (see [The settings](#the-settings));
9. starts the readiness probe.

Beside these steps, once the descent gate's first check has passed and the leader's migrations have made the job queue's tables, every instance runs the plane executor, which plans and runs the attempt-log prune, the job-log fold and the GitHub status poll. The fold, once a day, turns each attempt whose job-log events are all older than 90 days into one summary row. The poll reads `github_status.endpoint` every `github_status.interval` and records each GitHub component's state, and the outages it finds, in Postgres.

Every instance also runs the assigner loop, on the executor's job queue and so after the descent gate's first check, which gives each ready runner job to a runner that fits it, on each job-queue notification and every 10 seconds (see "Assignment" in [the job queue](../../docs/architecture/job-queue.md#assignment)). An assignment its runner has not claimed within `queue.assignment_timeout` moves to another fitting runner. A job no runner fits gets one `capacity` job on the attention list. No runner stream is served yet, so until one is, every planned runner job gets one. A job bound to a pipeline run's home runner waits for that home while it is away, up to `pipeline.affinity_grace`, 15m by default; the plane does not yet read that setting per project, so every project waits the default. After a pass commits, each `capacity` job it raised for a job a console session may take is appended to the watch log as one `plane.directive_pending` plane event (see "The watch stream" in [the Control API](../../docs/architecture/control-api.md#the-watch-stream)). A pass that changed something, a failed pass, a failed notification connection and a failed directive event are each one JSON line on stderr, such as `{"at":"…","assigner":"assigned","detail":"1 assigned, 0 moved, 0 capacity raised, 0 capacity deleted, 0 homes away, 0 homes back"}`; a failed directive event is `"assigner":"directive_event_failed"`, its detail the error, after the event's delivery key when an append failed.

Beside the assigner, every instance runs the job-log follower, also on the executor's job queue and so after the descent gate's first check, which appends one `plane.job_changed` plane event to the watch log for each job-log row that names a plane job, on each job-log notification and every 10 seconds (see "The job-log follower" in [the job log](../../docs/architecture/job-log.md#the-job-log-follower)). It reads on from a checkpoint stored in the database, so rows stored while no instance ran get their events at the next start, and several instances append each row's event once. A failed pass, which is tried again, and a failed notification connection are each one JSON line on stderr, such as `{"at":"…","job_log_follower":"pass_failed","error":"…"}`; a failed connection is `"job_log_follower":"listen_failed"`.

Beside the assigner and the job-log follower, every instance keeps its running totals, counters and histograms of its own under the `service.instance.id` it draws, and once the descent gate's first check has passed and the job queue's tables exist flushes them to the shared `totals` table on a pool of their own every 30 seconds, the first at start, and once more on stop (see "The plane's running totals" in [the metrics](../../docs/architecture/metrics.md#the-planes-running-totals)). A failed flush, which the next tick tries again, is one JSON line on stderr, `{"at":"…","totals":"flush_failed","error":"…"}`.

The plane's database must be Postgres 16 or later, built with ICU (the default from 16 on): the assigner reads runner-supplied times only after checking them with `pg_input_is_valid`, which Postgres 16 added, and `SearchTickets` folds the case of titles under the ICU collation `und-x-icu`, whatever the database's locale.

Only one instance leads at a time. A second `serve` against the same database is a standby: it tries for the lock every second and answers `/readyz` with `503` until the leader's database session ends, then takes over and goes through steps 7 to 9. A standby still takes part in steps 3 to 5: once its start's read of the App keys has succeeded, it receives webhooks, ingests once the descent gate's first check has passed and the leader's migrations have made the watch log's tables, and serves the API listener once the watch log and its read pool on the job queue have both opened. A standby whose binary the descent gate refuses exits 1 before it ingests or serves the API. Until then, verified deliveries wait in the receiver's queue and calls to the API listener, watch calls included, wait for it to start serving. While the database cannot be reached, `serve` keeps trying every second instead of exiting. A leader whose lock session ends or stops answering exits 1, so it must run under a supervisor that restarts it, such as compose with a restart policy; it comes back as a standby.

It runs until Ctrl-C (SIGINT) or SIGTERM, standby or leader. It then stops serving HTTP, waiting for the requests in progress for at most twice `--read-timeout`; closes the receiver's queue and drains it into the watch log, for at most twice `--read-timeout` again, after which every delivery still queued is reported on stderr as not stored; with `--log`, stops the delivery log's writer within the same bound, once it has written what it holds, and a writer still writing then is reported as `{"at":"…","delivery_log":"writer_timeout"}` and fails the stop; stops the API listener, ending open `Subscribe` streams with `UNAVAILABLE`, within 2 seconds more, after which the calls still open are cut; releases the lock; with `development_runner` set, stops the development `RunnerService`, ending open `Connect` streams with `UNAVAILABLE` and dropping credential requests still being minted, within 2 seconds more, after which whatever still runs is aborted; makes the running totals' stop flush, within 5 seconds more, after which the flush is aborted and what was counted since the last flush is lost; gives a delivery log writer still writing 1 second more; and exits 0, or 1 in one of the cases below. A stop therefore takes at most four times `--read-timeout` plus 7 seconds, 47 seconds by default, 2 seconds more with `development_runner` set, and 1 second more when the delivery log's writer does not drain in time: 50 seconds by default with both. It exits 1 on a settings error, a status-page client that cannot be built, a missing or empty webhook secret, a development runner project that is unknown or has no code repository, a delivery log that cannot be opened, a plane source repository reader that cannot be built, a log writer that ends or does not drain in time, projects that share a repository, a project with a code repository and no usable keeper (see [the keeper's key](#webhooks-and-the-watch)), a github login provider without `apps.sign-in.client_id`, a zero retention bound, a refusal of the [descent gate](#the-descent-gate), a failed migration or reconciliation, a lost lock, a watch log recreated under it, or an API listener that fails.

### Health

- `GET /healthz` answers `200` while the process runs.
- `GET /readyz` answers `200` when this instance holds the leader lock, the database answers and every migration is applied. Otherwise it answers `503` with a one-line body naming the failing checks, such as `not ready: leader, migrations`. The database and migration checks run every 2 seconds in the background, each bounded by 2 seconds, so the answer is at most a few seconds old and a hung database never holds a request.

### The development runner

`development_runner` in the settings serves the runner protocol's `RunnerService` for one project, relaxed for development as [the runner protocol](../../docs/architecture/runner-protocol.md#development-mode) describes: `Register` and `Authenticate` are answered without checks, `Connect` takes no access token, and the only writes to the database are the pushed heads runners report and the `Telemetry` samples they send, kept in the [telemetry sink](../../docs/architecture/metrics.md#runner-telemetry). It is absent by default, and `serve` then serves no `RunnerService`. Every instance serves it, standby or leader, once its start's read of the App keys has succeeded and the descent gate's first check has passed, without waiting for the migrations.

- **Its project.** `Register` and `HelloAccepted` carry the project's code repositories, each with its remote `https://<git>/<owner/name>.git`, on the git host `github.git` (`github.com` by default), and its work branch, and its memory store's remote and branch. A project with no code repository is refused at start, with an error naming it.
- **Credentials.** A credential request for the memory store is answered with a bee installation token from the memory store's installation, for the store's repository only and narrowed to the request's intention; a request for a code repository is answered the same way, from that repository's installation and for that repository only. The bee's key is the SecretStore entry `apps.bee.private_key` names, read once at start and held in `serve`'s memory only, and its tokens are minted as the App id `apps.bee.id`; no key store and no bee role config is read. When its token client cannot be set up, because `apps.bee` is absent, its entry has no version or cannot be read, or its key does not sign an App JWT, one JSON line says why, naming the entry, such as `{"at":"…","development_runner":"tokens_unavailable","error":"…"}`, `serve` keeps running, and every credential request is refused with `UNAVAILABLE`.
- **Exposure.** Nothing checks who calls the address: anything that reaches it can mint tokens for the project's code repositories and its memory store, `contents: write` and `pull_requests: write` among them. It is for a development machine only, so publish it on `127.0.0.1` only.

### Webhooks and the watch

- **The receiver.** `serve` serves the same receiver as `webhooks` on `listen`, beside the health routes, with the same secret and bounds options; each role path verifies against its App's `webhook_secret`, the SecretStore entry `apps.<role>.webhook_secret` names, with the shared secret of `--secret-env` or `--key-store` as fallback, whose variable may be unset only when every role with an `apps` entry has a `webhook_secret`: the role paths and `/github/webhook` (see [Receiving webhooks](#receiving-webhooks)), the signature check, `401`, `413`, `408` and `429`, and the unexpected-event warning. A verified delivery is answered `202` at once and queued; `--max-queued` bounds how many wait while the watch log opens or an append is retried.
- **The HTTP edge.** `serve` also answers the browser sign-in routes on `listen`: `GET /auth/github/start`, `GET /auth/github/callback`, `GET /auth/oidc/start`, `GET /auth/oidc/callback`, `GET /auth/proxy/start`, `POST /auth/github/device/poll` and `POST /auth/logout`, which set and clear the session and pre-session cookies; `GET /auth/proxy/start` signs a browser in through a proxy provider from its header, read only from a trusted proxy address; the callback also completes a `purpose=link` flow, linking the signed-in identity's GitHub account without a new session cookie. Until the API services resolve they answer `503`. The two POSTs need the `x-mintswarm-csrf` header and answer credentialed CORS to `installation.public_origin`'s own origin and each `--api-origin`; another `Origin` gets `403`. When a provider of kind `github` is served, `serve` reads `apps.sign-in.client_secret` from the SecretStore at start; without it the edge signs in through the web device fallback, and a failed read gives one warning line. See [the HTTP edge](../../docs/architecture/authentication.md#the-http-edge).
- **Ingest.** Each queued delivery is normalised into a `github.webhook` event, routed to the project that names its repository, and appended to the watch log in Postgres in one transaction. An append that fails on a lost connection or another transient database error is retried every second for up to 30 seconds. An append one of whose statements got no answer from the database within the answer limit, 30 seconds at the defaults, may have happened, and is tried once more even after the 30 seconds, unless the stop's deadline passes first. A pool wait of up to 20 seconds and up to 30 seconds for each answer can pass before that try starts, and a repeat of a stored delivery is a duplicate. A delivery not stored after its `202`, because its append failed or its body is not a JSON object, is reported on stderr as one JSON line, such as `{"received_at":"…","error":"the watch log store failed: …","app":"keeper","delivery":"…","event":"…"}`, and must be redelivered by hand; a redelivery is safe, since a delivery id is stored once.
- **Routing.** A delivery's repository routes to the project that names it as a code repository, a tracker, a definitions or settings location or its memory store, compared without case. A delivery from a repository no project names is dropped, never stored, and reported as one JSON line, such as `{"received_at":"…","dropped":"unknown_repository","repository":"acme/other","app":"keeper","delivery":"…","event":"…"}`; it needs no redelivery. A delivery that names no repository, such as `ping` or `installation`, is stored as usual.
- **The keeper's plane events.** Each merge refusal the keeper posts on a pull request is appended to the watch log as one `plane.merge_refused` plane event, naming the pull request, the refused head, every reason, the linked issue and the head branch, keyed by the refusal comment's id, so a refusal the keeper does not post again is not appended again. The append goes through a watch log of its own beside ingest's, shared with the assigner's directive events, which the state-sync loader waits for before it loads a project, and is retried as ingest's is: an append that got no answer is tried once more after the 30 seconds too, with no stop deadline. The keeper's evaluation line says what became of it in `plane_event`: `appended`, `duplicate`, `failed` with `plane_event_error`, `off` when there is no watch log to append to, or `null` when no refusal was posted. A failed append is lost, the evaluation is not tried again for it, and the next refusal the keeper posts streams as usual.
- **Across instances.** Every instance ingests what it receives; the store's advisory lock orders the appends, and each instance reads the store's head every second, so a watch client on any instance sees what every instance ingested within about a second. Every instance also prunes, under the same lock.
- **Senders.** Each event's sender is classed MAINTAINER when a non-empty author list of the project its repository routes to names them, or, with no authors listed, when their permission on the project's tracking tracker that the event's repository is meets the trust permission; else SELF when it is one of the `--self-login` logins, else APP for a bot and PERSON otherwise. Logins and repositories are compared without case. Ingest awaits that permission lookup, through the collaborator permission cache, before it normalises the delivery; the body's author is looked up the same way. A delivery's lookups share a budget of 5 seconds from the start of its lookup, so one slow read never holds the deliveries queued behind it. Once a stop begins they end sooner, 1 second (`APPEND_ALLOWANCE`) before the stop's deadline, also a lookup already in flight then, which leaves that second for the delivery's append. A lookup that fails, that the keeper cannot make, or that is still pending when the budget or that cut passes is unknown, and the sender is then SELF, APP or PERSON. When the budget cuts a lookup the delivery is still stored; when a stop's cut does, it is stored if its append is done by the stop's deadline, and otherwise reported undrained like any delivery not stored by then. An own login is never looked up, and an event from a repository that is no tracking tracker of its project gets no lookup.
  - **The trust read.** Every instance reads each project's intake trust at the head of its settings location's ref, never the default branch, through the keeper App's installation on that location's repository, with a token that reads contents and metadata only. It goes through the settings-only read, with the plane's slug-to-role pairs from `apps`, and reads no path outside the settings location: the trusted labels, authors and `trusted.permission` of `trust.yaml` `ingest`, which classes the project's events in every repository it names, with the issue kinds, state, short title and component label template and per-name labels of the admission tracker's mapping, the de-admission grace and the actions. The actions are read per code repository: the project's approvals from `settings.yaml` and `approve_pr` and `merge` from the repository's own `repository-settings/<repo-key>.yaml`, each App role counting only when the project record has an installation of that role on the repository's account, and then trusting the slugs `apps` pairs with the role; a role that resolves to nothing trusts no App. A repository that is not a code repository gets the project's approvals and trusts no one with `approve_pr` and `merge`. It keeps the result in memory, cached by commit, and nothing is stored. It reads the location's head again every 5 minutes, and at once when a stored `push` to the location's repository and ref reaches this instance; an unchanged head reads no settings file, and a new head is read and replaces the trust and the admission settings, while a failed read keeps those read before. A push received by another instance is seen here at the next 5-minute check. The component names are read apart, once, at the head of the definitions location's ref, through the definitions-only read, and that read's commit is kept apart from the settings commit, which admission records. Admission and work use the admission settings only once the project's probe has passed too; a project the probe holds waits as one whose settings have not loaded (see the probe below).
  - **The keeper's key.** It is the SecretStore entry `apps.keeper.private_key` names, which [`secret set`](#loading-a-secret-with-secret-set) loads. `serve` reads it once at start, before it binds anything, whenever there are projects and one has a code repository or `apps.keeper` is set, waiting while the database cannot be reached, checks it by signing an App JWT, and holds it in its memory only; it mints as the App id `apps.keeper.id`, within the plane permission set, and a key rotated with `secret set` is used from the next start. No key store and no keeper role config (`MSW_KEEPER_CONFIG`) is read. With a project that has a code repository, `serve` exits 1 at start with one stderr line naming the keeper App: before it connects anything when the settings give no `apps.keeper`, and before it binds anything when the entry has no version, cannot be read, as on a database not migrated yet, or holds a key that does not sign. With no such project it starts without the keeper when its entry cannot be used, and otherwise holds it for the projects' tracked repositories, pins, state-sync and accepted states. The keeper's bot login is `apps.keeper.slug` and `[bot]`, and the bee's bot login is `apps.bee.slug` and `[bot]`, which the pipeline pull request rule and [intake trust](../../docs/architecture/project-trackers.md#intake-trust) read; with no `apps.bee`, no issue whose trusted label the bee set is eligible, the keeper's skipped poster is off and each loaded project reports `{"at":"…","project":"…","state_sync":"skipped_poster_off","error":"…"}`.
  - **Retries.** A rate limit, a transport error, a token request whose retries ran out or a 5xx answer to it is retried after the larger of the host's `retry_after` and 30 seconds; any other error, such as a missing or invalid settings document, after 10 minutes. Each change of error class of a read is one JSON line on stderr, such as `{"at":"…","project":"mintswarm","trust":"failing","class":"settings_missing","error":"…"}`, and the component names' read fails with classes of its own, such as `components_missing`; each new settings commit read is one `loaded` line with the number of trusted authors.
  - **The SELF-only fallback.** Until a project's read succeeds, its events are classed as if it had no trusted author, and the other projects' events are classed and ingested as usual. A project with no code repository has no read: one `failing` line of class `no_repository` is written, and it stays SELF-only.
- **The probe.** Every instance runs the [project probe](../../docs/architecture/project-trackers.md#the-serve-probe) for each project at start, one task per project beside its trust read, reading as the keeper and, when the bee's key was read for the development runner and its client builds, as the bee. Until a run passes, the project is held: it is not observed, and gets no admission and no new work, as for settings that have not loaded ([the probe hold](../../docs/architecture/projects.md#the-probe-hold)). The probe runs again on a stored `push` to the repository and ref of the project's definitions or settings location, and on a stored `installation` or `installation_repositories` change of one of its installations, on the instance that received it; a run whose failures are all rate limits or transport errors runs again after the larger of the host's `retry_after` and 30 seconds. When a run's failures, warnings or serves reports change, each is one JSON line naming its check and subject, or its tracker, such as `{"at":"…","project":"mintswarm","probe":"failure","check":"missing_ref","subject":"settings location acme/widgets ref mintswarm-settings (can be created as an orphan branch)"}`, `{"at":"…","project":"mintswarm","probe":"warning","check":"unresolved_role","subject":"…"}` and `{"at":"…","project":"mintswarm","probe":"serves","tracker":"mintswarm--mintswarm","serves":["tracking","source"],"missing":[]}`. Every run ends with one verdict line, such as `{"at":"…","project":"mintswarm","probe":"held","failures":1,"warnings":0,"rerun_in_s":45}` or `{"at":"…","project":"mintswarm","probe":"passed","failures":0,"warnings":0}`. Without the keeper each project gets one `{"at":"…","project":"…","probe":"off","error":"…"}` line and stays held.
- **The delivery log.** With `--log <path>`, each delivery `serve` accepts is also appended to that file, beside ingest, one line per delivery in the form of [The log](#the-log), as `webhooks` writes it; without it, nothing is written. A delivery is answered `202` only once both the ingest queue and the log's queue have taken it, and when either is full it gets `429` and neither gains it. So while the store cannot keep up, such as while the database is down or the leader's migrations have not run, `serve` answers `429` after `--max-queued` deliveries and the log stops taking deliveries with it. A log write that fails is reported on stderr as for `webhooks` (see [Receiving webhooks](#receiving-webhooks)), and a log writer that ends, such as by panicking, stops `serve` with exit 1.
- **The API listener.** `--api-listen`, `127.0.0.1:8788` by default, serves the watch service, `mintswarm.watch.v1.WatchService`, the Control API's `ObserveService`, `ControlService`, `IntakeService` and `AttentionService` of `mintswarm.control.v1`, `mintswarm.auth.v1.AuthService` and the fact feed, `mintswarm.facts.v1.FactsService`, as gRPC over cleartext HTTP/2, and the four, `FactsService` and the watch's `Subscribe` also as HTTP JSON at their annotated routes, `Subscribe` streamed as newline-delimited JSON or server-sent events, with the OpenAPI document at `/openapi.json`; see [the Control API](../../docs/architecture/control-api.md), its [watch stream](../../docs/architecture/control-api.md#the-watch-stream) and its [facts](../../docs/architecture/control-api.md#facts). `FactsService`'s `ListFacts` pages the facts table after a cursor, its `GetReport` answers the tool's report over the facts table, and its `GetTotals` serves the totals snapshot from the totals table and the telemetry sink. `AuthService`'s `ListProviders` and its login RPCs answer without a session, and its other RPCs need one, as `authorization: Bearer <token>` metadata; its nine annotated RPCs, `ListProviders`, `GetSession`, `ListSessions`, `RevokeSession`, `Unlink`, `GetLink`, `BeginHostConfirm`, `GetAcceptedState` and `AcceptOwners`, also answer as HTTP JSON at their routes in [the `AuthService` table](../../docs/architecture/authentication.md#authservice). While at least one login provider is served, every `WatchService` RPC and every `FactsService` RPC need a session too, as `authorization: Bearer <token>` metadata, and an open `Subscribe` stream ends with `UNAUTHENTICATED` once its session no longer passes the check. The HTTP JSON routes forward `authorization` too, and turn the edge's session cookie into it on a request without one of its own; a request other than `GET`, `HEAD` or `OPTIONS` that carries the cookie also needs the `x-mintswarm-csrf` header, or gets `403`. With no provider served, the watch and the fact feed answer without a session. See [sessions and the session check](../../docs/architecture/authentication.md#sessions-and-the-session-check). Web pages of its own origin may call it, and those of each origin `--api-origin` names, such as `--api-origin http://localhost:5173`; the flag may be repeated, and none is given by default. A page of any other origin gets `403`, and so does a request whose `Host` is a DNS name other than `localhost` and the hosts of those origins; see [the rule](../../docs/architecture/control-api.md#authentication). The listener closes a connection idle for 60 seconds, a stream in progress keeping it open, and sends no HTTP/2 keepalive pings, so a `Subscribe` stream whose client vanished stays open until TCP notices. An HTTP client that closes its connection frees its slot once the server notices the close, at the latest on a heartbeat write after it. gRPC is not served on `listen`, and `/healthz` and `/readyz` stay on `listen`.
- **Availability.** The Control API's item and pull reads that carry an `authorization` header get each action's availability for that session ([Availability](../../docs/architecture/authentication.md#availability)). Acting as the person is off unless `act_as_user` is `true`, so every write an interactive session is offered opens GitHub with `acting_disabled`; a non-interactive session, such as a token login's, gets every action hidden. With `apps.sign-in`, the envoy's grants are read with the person's user token and cached for 10 minutes, and each stored delivery of an R14 `installation` or `installation_repositories` action, as [Reading the granted permissions](../../docs/architecture/authentication.md#reading-the-granted-permissions) lists them, drops its installation's cached grants. With `apps.sign-in` too, each stored `github_app_authorization` `revoked` delivery on `/github/webhook/envoy` revokes the sender's GitHub link and deletes its entry, and every link change appends an `availability.link_changed` event that only that identity's sessions see ([the GitHub link](../../docs/architecture/authentication.md#the-github-link)). With `apps.sign-in` too, each stored `member`, `membership`, `organization` or `team` delivery on `/github/webhook/envoy` awaits the membership hook: an `organization` `member_removed` revokes the sessions that organisation admitted for the person, and every change drops the RepoRole entries it names and appends an `availability.role_changed` for each served repository it affects. On every path, each stored `issues` or `pull_request` delivery that changes an item's labels, assignees or state is followed by an `availability.item_changed` for the item.
- **Accepted states.** With the keeper, each project with a code repository gets one accepted-state loop ([Accepted states and config owners](../../docs/architecture/authentication.md#accepted-states-and-config-owners)), which recomputes the project's accepted states once at start and again on each stored `push` to its first code repository's default branch, or to its settings location's ref, which this instance received; a push to that repository before its default branch's name is known wakes it too. Its keeper reads mint tokens for the project's first code repository and its settings location's repository only, with contents, metadata, issues and pull requests, all read. A run that changes nothing because an ownership read is unavailable writes one `{"at":"…","project":"…","accepted_states":"unavailable","read":"…","error":"…"}` line, and one whose store failed the same line with `failed` and the read `store`; the next push tries again. Availability reads CODEOWNERS ownership at the accepted commit these loops keep.
- **Pruning.** The log is pruned to `--retention-age` and `--retention-events` at start and every 10 minutes. Both bounds must be positive, and there is no unlimited form.
- **Store reports.** A failed prune, the head reads starting to fail or recovering, and the watch log not opening yet, or the start's read of the App keys not reaching the database yet, are each one JSON line on stderr, such as `{"at":"…","watch_log":"waiting_to_open","error":"…"}`. A watch log recreated under a running `serve` ends it with exit 1, so its supervisor restarts it on the new store. A locked transaction of the job queue or the work-item DAG, on any queue or DAG `serve` builds, that waited one second or longer for the job queue's lock writes one JSON line with the wait, in whole milliseconds rounded up, such as `{"at":"…","job_queue":"lock_wait","wait_ms":1204}`; a shorter wait writes nothing. One whose wait ran out, however short, writes `{"at":"…","job_queue":"lock_not_granted","wait_ms":10000}` and fails with the retryable lock error. A writer task writes these lines outside the lock.

### State-sync

`serve` keeps each tracked issue's `msw-state` in step with its close and its open blockers, as [state-sync.md](../../docs/architecture/state-sync.md) describes, and on the same `evaluate` jobs judges the approvals given on the tracker and runs the keeper's merge of the factory pull requests a person approved, as [approvals.md](../../docs/architecture/approvals.md) describes.

- **Load.** A `serve` that serves a project with a code repository always holds the keeper. Once a project's first trust read and its component names succeed and a probe run has passed, whichever comes last, the instance's executor builds the project's evaluators from that read's mapping `state` and the actions of the repository the project tracks, writing as the keeper with the tracker's write set, the union of the permissions of the clients that token serves: the decision-write set, `issues` and `pull_requests` write and `metadata` read, with `checks` and `statuses` read, for the project's repository only, and says so as `{"at":"…","project":"mintswarm","state_sync":"loaded"}`. A project whose admission mapping has no `state`, or whose tracker cannot be built, gets one `off` line with the reason and no evaluator, and its deliveries are still planned as `reconcile` jobs. A project that tracks no GitHub repository gets one `off` line and nothing else. A project the probe held before the executor read it gets one `off` line and is built at its next passing run. A change of the mapping's `state` at the settings location is read at the next start. At start `serve` also resolves each project's sources from its record with the keeper's token, reading its code repositories' GitHub parents only when it names a source tracker, as [the record options](#the-record-options) describe; every text its trackers write is neutralised against them. A project whose parent read fails gets one `sources_off` line with the reason, and is reconciled only, with no evaluators and no ticket filer, until `serve` starts again.
- **Deliveries.** Each delivery stored for a project is handed to its evaluations off the ingest path, so an evaluation never holds back a `202` or an append. Each delivery plans the `reconcile` of every number it names, which re-reads it into the work-item DAG. A close or reopen, a blocker added or removed, and a `queued` written by anyone but the keeper each also plan one evaluation of the issue, which waits for its `reconcile` and repeats once a minute later. A delivery whose subject is an item of one of the project's source trackers plans no pick-up and no approvals evaluation, so it never admits, approves or steers; the reconciles it names still run.
- **Sweeps.** A project is swept when it loads, every hour after, and whenever a delivery was answered `202` but may not have reached its evaluations: a delivery reported lost marks every loaded project, and a full hand-off or a failed one marks its own. A sweep that cannot be planned is one `sweep_failed` line and is tried again every 30 seconds; a failed hand-off is one `hand_off_failed` line. Every job a sweep plans runs below every other plane job. A sweep lists the trusted issues and their blockers a hundred at a time and plans jobs only for the issues that differ from the work-item DAG or need a check ([item-dag.md](../../docs/architecture/item-dag.md#the-sweeps-rules)), so a restart's sweep costs about as much as an hourly one. Every tracked project is swept and its marks plan a sweep, one without a mapping `state` included, whose sweep plans `reconcile` and `reconcile_pull` jobs and no evaluation; only a project whose tracker could not be built has its mark cleared with no sweep.
- **The first full pass.** With no checkpoint yet, the first sweep reconciles every trusted issue, open or closed, and the stubs of the work-item DAG's active set into the DAG, and the code repositories' open and recently closed pull requests into its pull rows, and evaluates every open trusted issue; on a large tracker this takes hours, its rate-limited GitHub calls each waiting up to about 2 minutes. Watch it with `docker compose logs -f serve`; it is over when `mintswarm.state_sync_checkpoint` holds a row for the repository (`docker compose exec postgres psql -U mintswarm -c 'select * from mintswarm.state_sync_checkpoint'`).
- **Approvals and the keeper.** Every evaluator is built with approvals and the keeper on, for the project's work branch, its required CI checks, the `required_ci` of the tracked repository's entry, and the bee's logins. Comments, the `plan approved` label and pull request events, `opened`, `reopened` and a retarget among them, plan an issue's pair or a pull request's evaluation, and each sweep plans the approvals of the issues that await approval or changed since the last one, and every open pull request. The keeper merges a ready pipeline pull request, a `mintswarm/` head by the bee, and posts `mintswarm/landing` `skipped` on the head of any other open pull request into the work branch, unless a keeper App's `mintswarm/landing` is already there ([approvals.md](../../docs/architecture/approvals.md#the-keeper-module)). Approval commands created before `approvals.since` are left unanswered.
- **Evaluation lines.** Each evaluation is one JSON line on stderr, such as `{"evaluator":"state_sync","issue":523,"cause":"triggered","value_before":"queued","value_after":"blocked","outcome":"written",…}`; an evaluation that ends `failed` or `deferred` is retried by the job queue, and so is an approvals evaluation whose line says `"retry":true`.
- **Sweep lines.** Each sweep is one JSON line on stderr with the GitHub requests it sent and the quota left, such as `{"evaluator":"sweep","project":"mintswarm",…,"requests":{"rest":12,"graphql":7,"not_modified":0},"quota":{"core":{"remaining":4988,"limit":5000},…},"issues":650,…,"jobs":9}` ([item-dag.md](../../docs/architecture/item-dag.md#the-sweeps-log-line)); a step that failed is a `step_failed` line before it.

### Warnings

Every subcommand writes each warning and error its code raises to stderr as one JSON line, such as `{"at":"…","level":"WARN","target":"mintswarm_core::observe","message":"a Control API read failed","error":"…"}`, in the form [the plane's log](../../docs/architecture/metrics.md#the-planes-log) gives. stdout never carries one.

- Where this document promises one line on stderr for an exit, it means the command's own line; warnings may come before it.
- The `file` key store gives one warning at each read of a key.
- A 5xx answer over HTTP JSON also gives a line whose target starts with `tower_http`, beside the warning that says what failed.
- `serve` gives one warning at start, when a provider of kind `github`, `oidc` or `proxy` is configured and `installation.public_origin` is `http` on a host that is not a loopback address: it names `installation.public_origin` and says web sign-in needs `https`, since browsers drop the edge's `Secure` cookies there.
- `serve` gives one warning at start, after its `listening on` and `serving the API on` lines, when `installation.public_origin` is a loopback address and an App role has no `installation.webhook_url`: it names the roles and points to [forwarding GitHub webhooks to a local plane](../../docs/architecture/authentication.md#forwarding-github-webhooks-to-a-local-plane). It reflects only whether `installation.webhook_url` is set, not whether the App's hook was updated; [`setup apps webhook --check`](#setting-and-checking-an-apps-webhook-with-setup-apps-webhook) says that.

### The settings

```yaml
listen: 127.0.0.1:8080          # required: the address and port serve listens on
database:
  url: postgres://mintswarm@db:5432/mintswarm   # required: a Postgres connection string
  password: …                   # optional: replaces the URL's password
projects:                       # optional: the projects the plane serves
  - project_id: mintswarm       # required, unique
    name: mintswarm             # optional: the display name, the id by default
    owner:                      # optional: who answers for the project
      kind: organisation        # person or organisation
      id: 12345                 # its GitHub numeric id
    weight: 1                   # optional: a positive integer, 1 by default
    installations:              # optional: the GitHub App installations the project uses
      - host: github            # optional: github, the only host for now
        installation_id: 12345678
        account: mintswarm      # the account the App is installed on
        role: keeper            # required: bee, keeper or sign-in
    repositories:               # required: the code repositories, possibly none
      - repo_key: mintswarm--mintswarm    # required: unique in the project, one path component
        repo: mintswarm/mintswarm         # required: owner/name
        host: github                      # optional: github by default
        installation_id: 12345678         # optional: one of installations
        work_branch: master               # required: the branch the factory integrates into, not assumed to be the default branch
        required_ci: [gates]              # optional: the CI checks github-actions posts on every PR into the work branch, which the keeper's merge requires; [gates] when absent, [] for none
      - repo_key: mintswarm--tenets
        repo: mintswarm/tenets
        work_branch: main
    trackers:                   # required: at least one, one with the tracking role
      - tracker_key: mintswarm--mintswarm # required: unique in the project
        repo: mintswarm/mintswarm         # required: the issues' repository, owner/name
        kind: github                      # optional: github by default
        role: tracking                    # optional: tracking (read and written) or source (read only), tracking by default
        mapping: default                  # required: the name of the tracker mapping, one path component
        field_account: mintswarm          # optional: the account that holds the tracker's field ids
        installation_id: 12345678         # optional: one of installations
      - tracker_key: upstream
        repo: acme/upstream
        role: source
        mapping: default
        target: mintswarm--mintswarm      # required on a source tracker, refused on a tracking one: the tracking tracker it sends its work to
    locations:                  # required: where the factory definitions and settings are kept
      definitions:
        repo: mintswarm/mintswarm         # required: owner/name, any repository
        ref: master                       # required: a branch
        path: .mintswarm                  # required: a relative directory, '' for the root
        host: github                      # optional
        installation_id: 12345678         # optional
      settings:
        repo: mintswarm/mintswarm
        ref: mintswarm-settings
        path: ''
    memories:                   # optional: the memory store, the settings location's repository on mintswarm-memories by default
      backend: github-branch            # optional: github-branch, the only backend for now
      repo: mintswarm/mintswarm         # optional: the settings location's repository by default
      branch: mintswarm-memories        # optional: mintswarm-memories by default
      installation_id: 12345678         # optional
    decision_tracker: mintswarm--mintswarm   # required: a tracker with the tracking role, where Decision issues are filed
    priority_scores:            # optional: each priority level's score, which orders phase-1 stages and weighs phase-2 entries, 8, 4, 2 and 1 by default
      urgent: 8                 # required in the mapping, as is each level: an integer from 1 to 16
      high: 4
      medium: 2
      low: 1
    priority_knee: 16           # optional: a whole number from 1 to 1024, 16 by default; a score up to the knee weighs as itself in the phase-2 stride, past it logarithmically
    phase2_guard: 1800          # optional: whole seconds from 1 to 86400 (one day), 1800 by default; the longest the next phase-2 entry waits behind phase-1 stages
github_status:                  # optional: how the plane polls GitHub's status page
  interval: 60                  # optional: whole seconds between polls, from 1 to 86400 (one day), 60 by default
  endpoint: https://www.githubstatus.com/api/v2/components.json   # optional: an absolute http or https URL, this one by default
queue:                          # optional: the job queue's settings
  assignment_timeout: 120       # optional: whole seconds a runner has to claim an assigned job before it may move, from 1 to 86400 (one day), 120 by default
development_runner:             # optional, absent by default: serve the relaxed development RunnerService
  listen: 127.0.0.1:7443        # required: its address and port
  project_id: mintswarm         # required: one of projects, with at least one code repository
approvals:                      # optional: the plane's approval settings
  since: 2026-12-12T00:00:00Z   # optional: a UTC time YYYY-MM-DDTHH:MM:SSZ; approval commands created before it are left unanswered, every comment counts when absent
act_as_user: false              # optional: true or false, false by default; whether availability offers the plane acting as the person, or opens GitHub with acting_disabled
github:                         # optional: where the plane reaches GitHub, each key GitHub's own value by default
  api: https://api.github.com   # optional: the REST base, an absolute http or https URL, any trailing / trimmed
  web: https://github.com       # optional: the base of the sign-in pages, an absolute http or https URL
  git: github.com               # optional: the git host remotes are on, hostname[:port]
apps:                           # optional: the installation's GitHub Apps by role, checked at load and not read yet; each role optional
  bee:                          # the roles are bee, keeper and sign-in, from APP_ROLE_SUFFIXES; any other key is refused
    slug: acme-bee              # required: the App's slug
    id: 101                     # required: the App's numeric id, a positive integer
    private_key: bee-key        # required for bee and keeper: the SecretStore entry holding the App's private key
    webhook_secret: hooks       # optional on every role: the SecretStore entry holding the App's webhook secret
  keeper:
    slug: acme-keeper
    id: 102
    private_key: keeper-key
  sign-in:                      # the envoy, the App people sign in with
    slug: acme
    id: 103
    client_id: Iv23liAcme       # optional, sign-in only: the App's OAuth client id, which a github provider's device flow needs
    client_secret: envoy-client # optional, sign-in only: the SecretStore entry holding its client secret
    private_key: envoy-key      # optional here: kept only for the App's own hook configuration (see setup apps webhook below); nothing in serve reads it
secret_store:                   # required: the settings serve opens the SecretStore with, at start
  key:                          # required unless MINTSWARM_SECRET_STORE_KEY gives the key: the key-store entry holding the store's key
    store: file                 # required: keychain, secret-service, pass, systemd-creds or file
    service: mintswarm-secret-store   # required: [A-Za-z0-9][A-Za-z0-9._-]*
    account: plane              # required: the same rule
installation:                   # optional: how browsers and GitHub reach the plane, and which served repository administers it
  public_origin: https://plane.example.test   # required unless listen is a loopback address, which is then the default: an http or https origin with no path, query or fragment
  webhook_url:                  # optional: the URL GitHub posts each App's webhooks to, used exactly as given; each role optional, never a loopback host
    bee: https://smee.io/abc    # the roles are bee, keeper and envoy (the sign-in App), the receiver's path segments; any other key is refused
    keeper: https://smee.io/def # a role without one gets public_origin followed by /github/webhook/<role> unless the origin is a loopback address
    envoy: https://smee.io/ghi
  config_repository: mintswarm/mintswarm      # required when the projects serve several repositories, the one served repository by default; matched ignoring ASCII case
  ownership:                    # optional: the ownership policy; absent or null records none
    changes: reviewed           # optional: github (the default) or reviewed
    bypass_by_owner: true       # optional: only under changes: reviewed, false there by default
    stated:                     # optional: the branch rules the operator stated, per branch
      default_branch: { code_owner_review: true, dismiss_stale_approvals: true }   # each rule required, true or false
      settings_branch: { code_owner_review: true, dismiss_stale_approvals: true }
  admin_window: 7200            # optional: how long an admin window stays open, whole seconds above 0; 2 hours by default
providers:                      # optional: the login providers by id
  github:                       # the provider id
    kind: github                # required: github, oidc, token or proxy
    admission:                  # required for github: at least one of organisations, logins and role
      organisations: [mintswarm]                # optional: a non-empty list of organisations whose members are admitted
      logins: [alice]                           # optional: a non-empty list of GitHub logins admitted
      role: write                               # optional: the least role on a served repository that admits: write, maintain or admin
    session_limits:             # optional on every kind: each limit whole seconds above 0
      idle: 86400               # optional: 24 hours by default
      absolute: 1209600         # optional: 14 days by default
  sso:
    kind: oidc
    issuer: https://id.example.test/realms/acme # required for oidc: https, or http on a loopback host; no user info, query or fragment
    client_id: mintswarm        # required for oidc: the plane's client id at the issuer
    client_secret: oidc-sso     # optional: the entry in the SecretStore holding the client secret; a public client without it
    scopes: [profile, groups]   # optional: the scopes asked for beside openid
    admission:                  # required for oidc
      claims:                   # required: claim names to the values that admit; any one listed value admits
        groups: [engineers, ops]
  ci:
    kind: token                 # a token provider takes only kind and session_limits
  proxy:
    kind: proxy                 # only in mintswarm.yaml, never in installation.yaml; browsers only
    header: X-Forwarded-User    # required for proxy: the header the proxy sets, a gRPC metadata key the plane does not read itself
    trusted_proxies: [172.30.87.2]              # required for proxy: a non-empty list of IP addresses or CIDR ranges; serve refuses to start without it
bootstrap_operators:            # optional: who may administer the plane before the config repository's owners do
  - github:12345                # github:<user id>, token:<name> or oidc:<issuer>#<subject>
  - token:ci
  - oidc:https://id.example.test#u-1
source_repository:              # optional: the plane source repository, the repository mintswarm-server itself is built from
  repo: mintswarm/mintswarm     # optional: owner/name, mintswarm/mintswarm by default, also when repo is left out or null
  token: ghp_example            # optional: the token its reads are sent with, a non-empty string; MINTSWARM_SOURCE_TOKEN wins over it
```

`installation`, `providers` and `bootstrap_operators` are checked when the file loads, each refusing an unknown key at its own path; the webhook warning under [Warnings](#warnings) reads them, and the API listener's `AuthService` serves the token, github, oidc and proxy entries of `providers`: the token entries' static login tokens [`login-tokens`](#managing-static-login-tokens) manages, the github entries sign in through the sign-in App's device flow, the oidc entries through their issuer's device grant or a loopback redirect, and a browser through [the HTTP edge](#webhooks-and-the-watch), the proxy entries only there, from their header read only from their trusted proxy addresses ([the proxy login provider](../../docs/architecture/authentication.md#the-proxy-login-provider)). `serve` reads each oidc entry's `client_secret` from the SecretStore at start; a missing, empty or unreadable entry leaves that provider unserved, with one warning line naming `providers.<id>.client_secret`. [The installation settings](../../docs/architecture/authentication.md#the-installation-settings) and [login providers, bootstrap operators and session limits](../../docs/architecture/authentication.md#login-providers-bootstrap-operators-and-session-limits) describe them, and [forwarding GitHub webhooks to a local plane](../../docs/architecture/authentication.md#forwarding-github-webhooks-to-a-local-plane) sets the webhook URLs up for a local plane. `installation.ownership` and `installation.admin_window` are checked when the file loads; the `AuthService` and availability read `installation.admin_window`, the admin window's length, and the accepted-state recompute reads `installation.ownership`'s policy.

`apps` and `secret_store` are checked when the file loads. `serve` opens the SecretStore from `secret_store` at start, and exits 1 when its key cannot be read. Of `apps`, `serve` reads the sign-in App's `client_id`, which the github login providers' device flow starts with, and exits 1, naming `apps.sign-in.client_id`, when a github provider is configured and the sign-in App has none. It mints the keeper's and the bee's installation tokens from the private keys in the entries `apps.keeper.private_key` and `apps.bee.private_key` name, as the App ids `apps.keeper.id` and `apps.bee.id`, and takes their bot logins from the `apps` slugs (see [the keeper's key](#webhooks-and-the-watch) and [the development runner](#the-development-runner)). [`secret set`](#loading-a-secret-with-secret-set) writes the entries that `apps` names, such as each App's `private_key`. The key, whether in the entry or in `MINTSWARM_SECRET_STORE_KEY`, is the base64 of exactly 32 random bytes, such as `head -c 32 /dev/urandom | base64` makes. [App roles and the secret_store settings](../../docs/architecture/authentication.md#app-roles-and-the-secret_store-settings) describes them.

`github.api` is the base every REST client of the plane uses: the keeper's trust reads, `reconcile` reads and `pin` host, the development runner's bee mints, the github login provider's user-token client, and the keeper's role reads for that provider's RepoRole cache. `github.git` is the host of every remote the plane derives, `https://<git>/<owner/name>.git`, and the host the runner registry reads runners' remotes on. It is checked when the file loads: DNS labels of ASCII letters, digits and inner hyphens, 1 to 63 bytes each and at most 253 in all, separated by dots, with an optional port from 1 to 65535 written without a leading zero; anything else, such as `https://git.example.test`, `git.example.test/x`, `user@git.example.test` or `git.example.test:0`, is refused with an error at `github.git`. It is kept and compared in ASCII lower case, with a `:443` port dropped. `ca_file` is the runner's key alone, and refused here. See [GitHub host settings](../../docs/architecture/runner-protocol.md#github-host-settings).

`source_repository` names the plane source repository, the repository mintswarm-server itself is built from, as `owner/name`: `mintswarm/mintswarm` by default, also when the mapping leaves `repo` out. It is checked when the file loads, and a value that is not two non-empty parts without whitespace split by one `/` is refused at `source_repository.repo`. The plane reads the merge commits of its merged changes and the ancestry of its commits through the hosting integration at `github.api`, so a GitHub Enterprise plane names a repository that is there. The reads need neither `apps`, nor an installation, nor `secret_store`. Without a token they are unauthenticated, within GitHub's budget of about 60 reads an hour per address; `source_repository.token`, or `MINTSWARM_SOURCE_TOKEN`, lifts that budget, and is needed to read a private source repository. A commit that the repository does not show, such as one of a local or fork build, cannot be read.

Any other key is refused at every level, so an entry with a top-level `repo` or `work_branch`, the shape before projects had several repositories, is refused as an unknown key. An invalid `work_branch` is refused with its name, and an entry that breaks a rule of the project record, such as a decision tracker that is not one of its trackers, an installation id it does not list, a source tracker without a `target`, a target that is not one of its tracking trackers, or two installations on one account with the same `role`, with the rule. A project's mode is not a key. An installation without `role` is refused, naming its key path, such as `projects[0].installations[1].role`.

On each start the leader reconciles the entries into the project tables in one transaction, writing only what differs, as [the project record](../../docs/architecture/projects.md) describes. A project without a row is added as `observed`; a stored project keeps its mode. Its name, owner, weight and decision tracker are updated when they changed, its repositories, trackers and locations are added, changed and removed to match the entry, with each tracker's target, and its installations are added, a stored account and role taking the file's. A project whose entry was removed from the file is left as it is. `priority_scores`, `priority_knee` and `phase2_guard` are not stored: the plane takes them from the file at each start, and its runner takes and assigner passes order each project's jobs by them, as [the claim order](../../docs/architecture/job-queue.md#claim-order) describes. Two projects naming one repository, in the file or against a stored project the file no longer names, and two entries giving one installation two accounts or two roles stop the start with an error naming both; nothing is written.

These variables override keys of the file, and a key given only by its variable need not be in the file:

| Variable | Key |
| --- | --- |
| `MINTSWARM_LISTEN` | `listen` |
| `MINTSWARM_DATABASE_URL` | `database.url` |
| `MINTSWARM_DATABASE_PASSWORD` | `database.password` |
| `MINTSWARM_SECRET_STORE_KEY` | `secret_store.key` |
| `MINTSWARM_SOURCE_TOKEN` | `source_repository.token` |

Each also has a `_FILE` form, such as `MINTSWARM_DATABASE_PASSWORD_FILE`, that names a file holding the value, for secrets mounted as files. One trailing newline is removed from the file's text. Setting both forms of one variable, an empty value, or a file that cannot be read or is empty is an error that names the variable. `MINTSWARM_SECRET_STORE_KEY` gives the SecretStore's key itself, not a key-store entry, and wins over `secret_store.key`. `MINTSWARM_SOURCE_TOKEN`, or `MINTSWARM_SOURCE_TOKEN_FILE`, gives the plane source repository's token and wins over `source_repository.token`. The database URL and password, the SecretStore key and the source repository's token are never printed, in errors either.

### Running it with compose

`docker/compose.yaml` is the base compose for an installation: `serve` against its `postgres`, with the Postgres SecretStore, whose key is the compose secret `secret-store-key`, and the `setup` service of [`setup apps`](#creating-the-apps-with-setup-apps). It names none of our own Apps and passes no `--self-login`. `setup` creates the installation's sign-in, keeper and bee Apps and writes `apps.sign-in`, `apps.keeper` and `apps.bee`, whose keys it stores in the SecretStore, so `serve` starts on them with no `secret set`. Its settings directory is `${MINTSWARM_HOME:-./mintswarm}` beside the file, holding `mintswarm.yaml` and `secret-store-key`, the base64 of 32 random bytes such as `openssl rand -base64 32` gives:

```sh
docker compose -f docker/compose.yaml run --rm --service-ports setup --base-name mintswarm-acme
docker compose -f docker/compose.yaml up -d serve
```

`serve` publishes `listen` on the host's `127.0.0.1:8787`; a forwarder or a reverse proxy brings GitHub's webhooks and the browsers to it. Stop it with `docker compose -f docker/compose.yaml down`.

`docker/compose.proxy.yaml` is an override with an example authenticating reverse proxy, for a [proxy login provider](../../docs/architecture/authentication.md#the-proxy-login-provider). Its `proxy` service runs Caddy with `docker/proxy/Caddyfile`, published on the host's `127.0.0.1:8080` only:

- **The addresses.** The override adds the `proxy` network on `172.30.87.0/24`. The proxy is on it alone at `172.30.87.2`, so `serve` always sees it from that address, and that address is the provider's one trusted proxy address. A reverse proxy on the host reaches a container from the bridge's gateway address, never `127.0.0.1`, so a loopback address would never match; and a direct call to the published `127.0.0.1:8787` carries no trusted header. `serve` stays on the default network beside `postgres` and joins `proxy` at `172.30.87.3`.
- **The command.** Compose replaces a command from an override rather than merging it, and `--api-listen` has no environment variable, so the override restates `serve`'s command in full with `--api-listen 0.0.0.0:8788`; the API listener is not published, and only the proxy reaches it. When the base file's command changes, the override's must follow.
- **The routes.** The webhook receiver's routes, `/github/webhook` and `/github/webhook/*`, `/healthz` and `/readyz` go to `listen` without authentication, with `X-Forwarded-User` removed. `/auth/` goes to `listen` and `/v1/` to the API listener, unbuffered, and every other path to the UI build in `build/web/ui` (`pnpm --dir web build`), each behind basic auth, with `X-Forwarded-User` set to the signed-in user over any value the client sent.
- **The credentials.** The basic auth admits the one user `MINTSWARM_PROXY_USER`, whose bcrypt hash `MINTSWARM_PROXY_PASSWORD_HASH` holds, as `docker run --rm caddy:2 caddy hash-password --plaintext '<password>'` prints it. Both are read from the environment, never from a file; the hash holds `$`, so set it in single quotes.

With the settings directory's `mintswarm.yaml` naming the proxy's address:

```yaml
installation:
  public_origin: http://localhost:8080
providers:
  proxy:
    kind: proxy
    header: X-Forwarded-User
    trusted_proxies: [172.30.87.2]
```

start both and open `http://localhost:8080`:

```sh
export MINTSWARM_PROXY_USER=alice
export MINTSWARM_PROXY_PASSWORD_HASH='<the hash>'
docker compose -f docker/compose.yaml -f docker/compose.proxy.yaml up -d serve proxy
```

Both compose files pass `MINTSWARM_BUILD_COMMIT` to the image build, empty when it is unset. It is the build commit, a full commit id that `mintswarm-server --version` shows in brackets after the version; `.git` never enters the build context, so the commit comes only from the variable. Build from a clean checkout:

```sh
MINTSWARM_BUILD_COMMIT=$(git rev-parse HEAD) docker compose build
```

Without the variable, or with it empty, the binary has no build commit. A value that is not 40 lower-case hex digits fails the build.

The rest of this section is the factory's own development compose. The root `compose.yaml` runs `serve` as the service `serve`, against the compose `postgres`, and an ngrok agent forwarding its endpoint to it as the service `ngrok`. All three, `serve`, `ngrok` and `postgres`, restart unless stopped, so they come back after a crash, a Docker restart or the machine waking, and `serve` after a lost leader lock too. Docker with Compose v2.24 or later and BuildKit is needed.

- **The command.** `serve` runs with `--config /home/msw/.config/mintswarm/serve.yaml`, `--api-listen 0.0.0.0:8788`, `--api-origin http://localhost:5173` for the UI's development server, `--log /var/log/mintswarm/webhooks.jsonl`, `--secret-env MSW_KEEPER_WEBHOOK_SECRET` and the keeper's and the bee's bot logins as `--self-login`. Compose sets `listen` and the database through `MINTSWARM_LISTEN=0.0.0.0:8787` and `MINTSWARM_DATABASE_URL`, which names the compose `postgres`.
- **Ports.** The API listener, `8788`, and the development runner, `7443`, are published on the host's `127.0.0.1` only, since nothing checks who calls them. `listen`, `8787`, is not published: only ngrok reaches it. Through the tunnel, `/healthz` and `/readyz` are reachable along with the webhook paths and the `/auth/` routes of [the HTTP edge](#webhooks-and-the-watch); the probes tell only whether `serve` is live and ready. Since `listen` is reached only through the tunnel, sign-in in compose goes through the tunnel origin, which needs no path prefix: a tunnel under a prefix, such as the one whose policy below strips `/msw`, serves the webhooks but not the edge, since `installation.public_origin` holds no path.
- **The delivery log.** It is `build/webhooks/webhooks.jsonl` on the host, mounted into the container (see [Webhooks and the watch](#webhooks-and-the-watch)).

It reads these on the host at run time; none is copied into the repository or an image:

- `~/.config/mintswarm/compose/`, mounted read-only as the container's `~/.config/mintswarm`: the settings and the SecretStore's key (see below). The App keys are SecretStore entries in the compose `postgres`.
- `~/.config/mintswarm/webhook-secret`, read as an env file: its line `MSW_KEEPER_WEBHOOK_SECRET=<value>` sets the variable `serve` reads with `--secret-env MSW_KEEPER_WEBHOOK_SECRET`. As with any environment variable, anyone who can run `docker inspect` on the machine can see it.
- `~/.config/mintswarm/ngrok-domain`: the endpoint URL the agent holds, such as a reserved domain or an internal endpoint like `https://msw.wip.internal`, mounted into the ngrok container.
- `~/.config/mintswarm/ngrok-policy.yml`: the agent's [traffic policy](https://ngrok.com/docs/traffic-policy/), mounted into the ngrok container. When the webhooks arrive under a path prefix, such as `https://wip.bandf.team/msw/github/webhook/keeper`, its `url-rewrite` strips the prefix so that `serve` sees `/github/webhook/keeper`:

  ```yaml
  on_http_request:
    - expressions:
        - "req.url.path.startsWith('/msw/')"
      actions:
        - type: url-rewrite
          config:
            from: "^([^:]+://[^/]+)/msw(/.*)$"
            to: "$1$2"
  ```

  With no prefix, the file holds an empty policy, `{}`.
- ngrok's own `ngrok.yml`, which holds the auth token, mounted read-only into the ngrok container. Its default path is the macOS one, `~/Library/Application Support/ngrok/ngrok.yml`; elsewhere set `NGROK_CONFIG` to its path, such as `~/.config/ngrok/ngrok.yml` on Linux.

Set `~/.config/mintswarm/compose/` up once:

- `keys/mintswarm-secret-store@plane`: the SecretStore's key, which `secret_store.key` below names: the base64 of 32 random bytes, made with `head -c 32 /dev/urandom | base64 > keys/mintswarm-secret-store@plane`, `600` in the `700` `keys` directory, both owned by `MSW_UID`. Without it `serve` exits 1 at start, naming `secret_store.key`.
- `serve.yaml`, the settings, with no `listen` or `database`, which compose sets, with `apps`, whose bee and keeper each name the SecretStore entry of their private key, and with `secret_store.key`, unless `MINTSWARM_SECRET_STORE_KEY` or its `_FILE` form is set in `serve`'s environment:

  ```yaml
  # listen and database come from compose: MINTSWARM_LISTEN and MINTSWARM_DATABASE_URL.
  secret_store:
    key: { store: file, service: mintswarm-secret-store, account: plane }
  apps:
    bee: { slug: acme-bee, id: 33333333, private_key: bee-private-key }
    keeper: { slug: acme-keeper, id: 44444444, private_key: keeper-private-key }
  installation:
    public_origin: https://<your ngrok domain>
  projects:
    - project_id: acme
      installations:
        - { installation_id: 11111111, account: acme, role: bee }
        - { installation_id: 22222222, account: acme, role: keeper }
      repositories:
        - { repo_key: acme--widgets, repo: acme/widgets, work_branch: main, installation_id: 11111111 }
      trackers:
        - { tracker_key: acme--widgets, repo: acme/widgets, mapping: default }
      locations:
        definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
        settings:    { repo: acme/widgets, ref: mintswarm-settings, path: '' }
      memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories, installation_id: 11111111 }
      decision_tracker: acme--widgets
  development_runner:
    listen: 0.0.0.0:7443
    project_id: acme
  ```

Each App's private key is then loaded into the SecretStore once, under the name its `private_key` gives, with [`secret set`](#loading-a-secret-with-secret-set) against the compose `postgres` after `migrate`, such as `mintswarm-server secret set keeper-private-key --from-file <keeper's PEM>`; without the keeper's entry, `serve` exits 1 at start naming it.

Compose's `listen`, `0.0.0.0:8787`, is not a loopback address, so the plane is not a local one and `installation.public_origin` is required: the tunnel's origin, which also derives each App's webhook URL, `https://<your ngrok domain>/github/webhook/<role>`. `installation.config_repository` is required too when the projects serve several repositories. Without them `serve` refuses to start at load.

The `file` key store refuses a key unless `keys/` and the key are owned by the uid `serve` runs as and have no group or other permission bits (`700` and `600`); otherwise `serve` exits 1 at start with one line naming `secret_store.key`. `serve` runs as uid and gid 1000 unless `MSW_UID` and `MSW_GID` say otherwise. On Docker Desktop for macOS the bind mount was seen to show the files as uid 1000 with their `600` and `700` kept. On other hosts, set `MSW_UID` and `MSW_GID` to the files' owner, or `chown` them to 1000. Check what the container sees with:

```sh
docker compose run --rm --no-deps --entrypoint stat serve -c '%u %a %n' \
  /home/msw/.config/mintswarm/keys /home/msw/.config/mintswarm/keys/*
```

On a Linux host, `build/webhooks` must also be writable by that uid, and `ngrok.yml` readable by uid 1000, which the ngrok agent runs as.

Only one agent can hold the endpoint, and only one receiver should write the log, so first stop any receiver or ngrok agent already running for it, such as an earlier `webhooks` service; `--remove-orphans` removes that service's container. Then, from the repository root:

```sh
mkdir -p build/webhooks
docker compose up -d --build --remove-orphans serve ngrok
```

After the first start, `docker compose logs serve` shows a `"trust":"loaded"` line for each project, and no `tokens_unavailable` line. Tail the delivery log, or the services' own output, with:

```sh
tail -n 0 -F build/webhooks/webhooks.jsonl
docker compose logs -f serve ngrok
```

`docker compose logs ngrok` shows the tunnel online with the domain's forwarding address.

Stop them with `docker compose stop serve ngrok`. It sends SIGTERM, so `serve` stops as described above, draining its queues into the store and the log; a stop takes at most four times `--read-timeout` plus 10 seconds, 50 seconds by default with the development runner and a delivery log writer that does not drain in time, and `compose.yaml` gives it 60 seconds before a SIGKILL. To start a new log, move the file and run `docker compose restart serve`.

## Applying the migrations

```sh
mintswarm-server migrate --config mintswarm.yaml
```

It applies the migrations built into the binary to the database of the settings, prints how many it applied, and exits 0, or 1 with the error on stderr. Its warnings, such as a migration the ledger records that the binary has no file for, are lines of the form under [Warnings](#warnings). It uses only `database`, `github.api` and `source_repository`, but the whole file must load, `listen` included, with the same overrides as `serve`; `migrate down` uses only `database`. Two runs at once, or a run beside `serve`, are safe: each takes the migration lock in turn. `migrate new <name>` creates an empty migration in the source tree instead.

An up migration may carry the header `-- migrate: code-floor #N`, naming the merged change `N` that is its code floor; `N` is a positive number without leading zeros, and any other value is a tree error naming the file and line. Before any migration runs, each pending migration's header is resolved to the change's merge commit on the plane source repository, `source_repository.repo` read at `github.api`, once per change, and the migration ledger row records the change, the merge commit and the repository in `floor_change`, `floor_commit` and `floor_source`. A migration without the header leaves the three empty. When the change is not merged, is not found, or its read fails, the migration is still applied, its row records the change and the repository with an empty `floor_commit`, and a warning line names the file. With `--strict-code-floors`, the run instead refuses before any migration runs and the migration ledger gains no row; a GitHub outage or rate limit then stops an apply that has a headered migration pending. `serve` takes the same flag.

### The code floor rule

Under the migration lock, right after the plan and before the descent gate and any migration, the code floor rule judges the pending migrations. It refuses two cases, each on an error line naming the file, and then nothing runs:

- a pending file the lexer cannot split;
- in a file without a `code-floor` header whose version is above the code floor cut-over, the constant `CODE_FLOOR_CUT_OVER` in `crates/core/src/migrations/apply.rs`, a narrowing change of an object that existed before the pending migrations, naming the statement, the object, the cut-over and the header the file needs. An object existed before them in any of three ways:
  - the database's catalog holds it;
  - an earlier pending statement renamed, moved or otherwise brought it into place without creating it;
  - a pending statement may bring objects it does not name, such as a schema rename, and no pending statement creates it.

  In each, a column or constraint counts by its table or type, and names are compared as Postgres stores them, cut to 63 bytes.

A narrowing in a file with the header, of an object the pending migrations create, or in a file at or below the cut-over, is applied. A `DROP … CASCADE`, a `DROP OWNED` or a write to a system catalog also narrows the objects it reaches without naming them, and those always count as existing, so above the cut-over such a statement needs the header even when the pending migrations create its target. An added check or foreign key on a table that existed before the pending migrations is a warning line.

### The descent gate

The descent gate refuses a binary whose build commit it cannot show descends, on the plane source repository, from the `floor_commit` of every code floor row of the migration ledger, the rows with `floor_change` set, so that an old standby or a rolled-back binary never serves or migrates a schema a later change narrowed. `migrate` and the store check of `setup apps` run it under the migration lock, over the ledger as they read it there and before any migration runs; `migrate` does not check again after applying. `serve` runs its first check when it starts, before anything of it reads or writes the database, runs it again under the migration lock before it applies as leader, and once more after applying, over every code floor row, the ones it has just applied included. `migrate down`, `migrate check` and `migrate new` do not run it.

- **No code floor row.** A ledger without a code floor row, or no ledger at all, passes, and a binary without a build commit (see `--version`) then migrates and serves as before. Nothing is read from the source repository.
- **Re-resolution.** A row recorded with an empty `floor_commit`, because its change did not resolve when it was applied, is resolved again through the change's merge commit, and the commit is written back to the row under the migration lock. A row that still does not resolve refuses.
- **Descent.** For each distinct `floor_commit`, the gate asks the source repository, `source_repository.repo` at `github.api`, whether the build commit is that commit or descends from it.
- **Network.** With any code floor row, the gate needs the source repository to answer, so it needs the network: a GitHub outage refuses the start.

Each refusal is one line that names the row's schema, version, change and commit, the build commit, or that there is none, and the source repository, and gives the way out: a binary whose build commit descends from the row's commit, or restored access to the source repository. It refuses:

- a binary without a build commit, on a database with any code floor row;
- a row recorded on another repository than `source_repository.repo`, whose way out also names the repository to configure;
- a row whose `floor_commit` is empty and whose change is still not merged, not found, or cannot be read;
- a build commit that does not descend from a row's commit, or whose ancestry read fails; a local or fork build's commit, which the source repository does not show, is refused this way.

A refusal caused by a rate-limited read says that the source repository's rate limit was hit, and that `MINTSWARM_SOURCE_TOKEN` or `source_repository.token` lifts it.

While the database cannot be reached, or its migration ledger cannot be read, `serve`'s first check tries again every second, with the `{"at":"…","watch_log":"waiting_to_open","error":"…"}` line whenever the failure's class changes, and reads nothing of the source repository until the ledger has been read; a stop while it waits exits 0. Binding does not wait for it, but every use of the database does. `migrate` and `setup apps` fail at once instead, as they do on any connect error.

**Reads per start.** One start spends at most one merge-commit read for each distinct change whose row has an empty `floor_commit`, plus one ancestry read for each distinct `floor_commit`, and keeps each answer for the rest of the start, so `serve`'s later checks ask only about rows applied since. Each read may take up to 4 requests on transient failures. Without a token these come out of GitHub's unauthenticated budget of about 60 requests an hour per address. A refused `serve` that compose restarts spends them again on each start, so a lasting refusal can drain the budget and then refuse for the rate limit; `MINTSWARM_SOURCE_TOKEN` lifts the budget.

### Checking a branch's migrations with `migrate check`

```sh
mintswarm-server migrate check --base origin/master [--tree crates/core/migrations]
```

It checks the migration tree on disk, under `--tree`, as the branch, against the tree at the merge base of `--base` and `HEAD`, which it finds with `git merge-base` and reads through git, so a file changed on the base branch after the branch point is never reported against the branch. It needs no database. A `--base` starting with `-` is refused, so git never reads it as an option. It refuses:

- a file present at the merge base that is deleted, renamed or edited on the branch, up and down files alike; a new down for a base migration is allowed;
- anything the tree validation refuses, such as a new file whose version is not a 14-digit timestamp;
- a `GRANT`, `REVOKE` or other grant statement in any up or down file, base files included, naming the file and the statement, and a file the lexer cannot split;
- an `irreversible-enum` header whose schema, type and value match no `ALTER TYPE … ADD VALUE` of its file. The schema and type are compared as Postgres folds an unquoted name, so write them in lower case for an unquoted type, and the value must be a lone plain `'…'` literal;
- a code floor narrowing, a narrowing in a new up file of an object that existed at the merge base, in a file without a `code-floor` header, naming the file, the object and the header the file needs, `-- migrate: code-floor #N` with N the merged change that stopped using the object;
- a `code-floor` header on a new up file that holds no code floor narrowing.

The check validates only the `code-floor` header's presence and form, and resolves nothing: it runs offline through git. It requires the header on every new up file that holds a code floor narrowing, whatever its version, and a code floor narrowing whose file has the header passes. An object existing at the merge base includes one the base's migration files created conditionally, renamed or moved into place, or got implicitly, such as a primary key index or an identity sequence; a narrowing of an object the branch's new up files create, in any order, is a code floor narrowing only when the base brings the object, or the table or type holding it, into being too. A `DROP … CASCADE`, a `DROP OWNED` or a write to a system catalog also narrows the objects it reaches without naming them, which always count as existing at the merge base, so its file needs the header even when the branch creates its target.

It warns on a new migration without a down, and on a statement of a new down that deletes or truncates rows when its up carries the header. Its notices are each check or foreign key a new up file adds to a table that existed at the merge base, and each enum value a new up file adds that no header declares, or whose value is not a lone plain literal. The order, the code floor rules and the enum rules need the planner, so they run only when no base file changed and the tree validation passes.

On stdout it prints the new up files, one per line, relative to the tree, in the order they would be applied. On stderr it prints each finding as an `error: `, `warning: ` or `notice: ` line, in that order, then `mintswarm-server migrate check: <n> new migration(s) against merge base <sha>; <e> error(s), <w> warning(s), <x> notice(s)`. It exits 0 when there is no error, warnings and notices included, 1 when the branch is refused, and 2 when it cannot check: a bad argument, a tree that is missing or outside a git work tree, a revision that names no commit, a merge base tree this binary's validation refuses, or no merge base. A shallow clone may lack the merge base, so fetch enough history first.

## Loading a secret with `secret set`

```sh
mintswarm-server secret set bee-key --config mintswarm.yaml --from-file bee.private-key.pem
```

It writes the bytes of the `--from-file` file, unchanged and trailing newline included, as a new version of the SecretStore entry the name gives, such as the `private_key` of an `apps` entry, in a transaction of its own. It uses `database` and `secret_store`, but the whole file must load, `listen` included, with the same overrides as `serve`, `MINTSWARM_SECRET_STORE_KEY` among them. It reads the file, then opens the SecretStore from `secret_store` as `serve` does, and only then connects, so a refusal writes nothing. On success it prints `set <name> version <uuid>` on stdout and exits 0; it never prints the value, in errors either. It exits 2 for a bad argument, an empty name among them, settings that do not load, a file that cannot be read or is empty, and a `secret_store.key` that cannot be read or is not the base64 of 32 bytes, all before the database is reached, and 1 when the database fails. A commit that got no answer may have written the version all the same, and the error says so. Setting a name again only adds a newer version, which reads then give, so a retry is harmless. On a fresh database, run [`migrate`](#applying-the-migrations) first.

An oidc provider of the installation document, `installation.yaml`, names its client secret only under `oidc-clients/`, such as `oidc-clients/corp`. Store there only client secrets meant for those providers, which the config repository's owners may use, and never those of `mintswarm.yaml`'s own oidc providers, which name entries outside it.

## Creating the Apps with `setup apps`

```sh
mintswarm-server setup apps --config mintswarm.yaml --base-name mintswarm-acme [--owner acme] [--page-listen 127.0.0.1:8765]
```

It creates the installation's own three Apps through GitHub's manifest flow, in this order, each from its role's spec in `crates/config`:

- **The sign-in App**, named `--base-name` itself, since the sign-in role takes no suffix, such as `mintswarm-acme`;
- **the keeper App**, `--base-name` with the keeper's suffix, such as `mintswarm-acme-keeper`, subscribed to the repository events the receiver expects from the keeper;
- **the bee App**, `--base-name` with the bee's suffix, such as `mintswarm-acme-bee`, subscribed to no event.

The suffixes are the role-to-suffix list of `crates/config`. Each App is owned by the organisation `--owner`, or else by the person who confirms it, on `github.web` and `github.api` of the settings. The whole file must load, with the same overrides as `serve`, `MINTSWARM_SECRET_STORE_KEY` among them. Only the roles without an `apps` entry are created: it prints `apps.<role> is set: creating nothing for it` for each of the others.

Every step prints its report, from the step-report model in `mintswarm_github::app_creation` that [`setup app-report`](#printing-a-step-report-with-setup-app-report) prints too: `STEP: done: …` or `STEP: waiting: …` on stdout, and a failure on stderr as four lines, `STEP: failed: REASON`, `on GitHub: …`, `here: …` and `next: …`, the next safe action. Each line follows `mintswarm-server setup apps: `, and each report names the App it is about.

1. **The checks before the page**, for every App it is to create. Each refusal exits 2 with nothing created:
   - `manifest`: the fields of the built manifest that GitHub's form would refuse;
   - `key-store`: it opens the SecretStore from `secret_store`, applies the embedded migrations as [`migrate`](#applying-the-migrations) does, after the [descent gate](#the-descent-gate) as `migrate`'s do, and writes a probe version of every entry of those Apps in a transaction it rolls back. Its done report counts the migrations it applied;
   - `settings`: the settings file can take each App's `apps` block;
   - `name`: `GET /apps/NAME`, with no credential, answered 200 means a public App holds the name. Any other answer reports waiting, since GitHub's form shows whether a private App, or a renamed App's held slug, holds it.
   Settings that do not load, `apps.sign-in` without its `client_id`, and a bad `--owner`, are refused with exit 2 before them.
2. **One round per App**, the next starting only once the last one's block is written, on the address the first bind of `--page-listen` gave:
   1. **The page.** It binds the page listener (`page not-served` when it cannot) and prints the page URL, which posts that App's manifest to GitHub with a fresh state. It also writes the same page to `setup-apps-page.html`, mode 0600, in the settings file's directory. The `form` report says to open it, with an `ssh -L` hint for a browser on another machine. The page file is removed once the code is in, and on every exit. Without the role's `installation.webhook_url` on a loopback origin, the manifest has no webhook and the App is created with its webhook inactive; the warning naming `installation.webhook_url` is printed once.
   2. **The code.** GitHub redirects to `http://127.0.0.1:<port>/callback`. When that cannot load, paste the redirect address, or the code alone, at the prompt. A code with the right state that is not of GitHub's form is reported as `code malformed` and never sent; its next step is to paste the redirect's address again, since the command keeps waiting. After end of input it keeps waiting for the redirect, and a stop before a code is `redirect no-redirect`. The first valid code is converted once, whatever the answer: `conversion spent` for a 404, `refused` with GitHub's status, `unreachable` or `malformed-answer`, each naming the recovery. The code, the state and the secrets are never printed.
   3. **The writes.** It stores the App's private key and webhook secret, a random one when GitHub sends none, as `<slug>-private-key` and `<slug>-webhook-secret`, and for the sign-in App alone its client secret as `<slug>-client-secret`; the keeper's and the bee's client secrets are dropped, since neither role uses one, and can be generated again on the App's settings page. It then adds the App's block to the settings file, read again for each try, every other line kept: `apps.sign-in` with the slug, the id, the client id and the three references, and `apps.keeper` or `apps.bee` with the slug, the id, `private_key` and `webhook_secret`. Each write is retried three times a second apart and then on each Enter, with a waiting report giving the reason. At end of input, `settings write-failed` names the `--recover` command that finishes the App from the stored entries, and `key-store write-failed` names the recovery with a new private key.
   4. **The permissions.** What GitHub created is compared with the role's permissions and events. A difference is `permissions differ`, naming each field and the App's settings page. An answer that lists them in another shape keeps the App and its secrets, and is `permissions uncompared`. The command goes on either way.
3. **Device Flow.** Once every App is written, it prints the steps that tick **Expire user authorization tokens** and **Enable Device Flow** on the sign-in App's settings page, and on each Enter makes a device-code request with the sign-in App's client id until one succeeds.

It exits 0 once Device Flow is confirmed, 2 for a refusal before anything is created and 1 after, once this run has written an `apps` block included. A SIGINT or SIGTERM stops it with the `stopped` report of the step it is at; in the Device Flow walk-through it says to run `setup apps` again. Once this run has written a block, a failed or stopped step's report is followed by a line naming the `apps` entries written, and saying that a rerun creates only the Apps whose `apps` entry is not set.

Running `setup apps` again creates only the roles still missing, then runs the Device Flow check; with every `apps` entry set, and `apps.sign-in` with its `client_id`, it creates nothing and runs only that check. It installs none of the Apps: each App's settings page has its install link. Under [compose](#running-it-with-compose), the `setup` service runs it with `--page-listen 0.0.0.0:8765` published on the host's `127.0.0.1:8765`, the settings directory mounted read-write, and the database and SecretStore key of `serve`.

### Finishing a half-stored App with `--recover`

```sh
mintswarm-server setup apps --config mintswarm.yaml --base-name mintswarm-acme [--owner acme] --recover --client-id Iv23li... [--key mintswarm-acme.private-key.pem]
```

It finishes an App that exists on GitHub without stored credentials or settings, and never sends a code again. The App is the first of sign-in, keeper and bee without an `apps` entry, the one a stopped run stopped at, and `--client-id` is copied from its settings page; the keeper's and the bee's client ids only sign in as the App and are never written. It refuses while every `apps` entry is set, runs the checks before the page for the roles after it, and then:

1. **The key** (`app-key`). It reads `--key`, a private key generated and downloaded on the App's settings page, once, and never prints it; without `--key` it takes the stored `<slug>-private-key`. With neither it reports `app-key no-key`.
2. **The App check.** `GET /app` under a JWT the client id issues must answer the App's name as slug, the given client id, and `--owner` when given, compared ignoring case. A refused key is `app-key refused`, with GitHub's status, and another App is `app-key other-app`; either stores nothing.
3. **The client secret**, for the sign-in App alone. It takes the stored one, or else asks for one generated under **Client secrets** on the App's settings page, pasted at the prompt.
4. **The webhook secret** (`webhook-secret`). It takes the stored one, or else stores a generated one and sets it with `PATCH /app/hook/config`, the secret only, when the role's `installation.webhook_url` is set.
5. **The writes and the permissions**, as a created App has them. It then creates the roles still missing and runs Device Flow, as a run without `--recover` does.

It exits 2 while nothing was stored and nothing changed on GitHub, and 1 after. Under compose, put the `--key` file in the mounted settings directory and name it by its path in the container. When no key can be had, delete the App at its settings page and create it again.

### Printing a step report with `setup app-report`

```sh
mintswarm-server setup app-report conversion spent --name mintswarm-acme --owner acme
```

It prints one step's report, as `setup apps` renders it, for tools that drive the manifest flow themselves, such as the dogfood `store-credentials.sh create`. The positional arguments are the step and its state: `done`, `waiting`, or a failure outcome of that step. The facts are `--name` (required), `--owner`, `--web` (default `https://github.com`), `--id`, `--status`, `--field` (repeatable), `--page-file`, `--page-url`, `--rerun`, `--recover`, `--cleanup`, `--detail` and the flag `--keyless`, for an App kept without its key and secrets, whose reports say only its key-less config is stored; none is a secret. It reads no stdin, environment or file. It exits 0 with the report on stdout, and 2 with one `mintswarm-server setup app-report: ` line for an unknown step or state, a state the step does not have, or a fact the outcome needs that is missing.

```sh
mintswarm-server setup app-fields manifest MANIFEST
jq -c '{permissions, events}' answer.json | mintswarm-server setup app-fields differences MANIFEST
```

`setup app-fields` prints, one per line, the fields the `manifest invalid` and `permissions differ` reports list, from the same Rust checks, so such a tool never words or computes them itself. `manifest` gives the fields a manifest whose redirect a loopback listener takes is refused for: the name, the URLs and the hook as `setup apps` checks them, a `redirect_url` of `http://127.0.0.1:PORT/` with PORT from 1024 to 65535, and `public` false. `differences` reads an App record's `permissions` and `events` as JSON on stdin, and nothing else of the answer need be given, and prints those that differ from the manifest's `default_permissions` and `default_events`. It exits 0 with the fields, none when it passes, 3 when the record lists them in another shape (`permissions uncompared`), and 2 with one `mintswarm-server setup app-fields: ` line for a manifest or record that is not JSON of the expected shape.

## Setting and checking an App's webhook with `setup apps webhook`

```sh
mintswarm-server setup apps webhook --config mintswarm.yaml [--role bee|keeper|sign-in] [--check]
```

It sets or changes an existing App's own webhook, its URL and its secret, without recreating the App: the other way to do the last step of [forwarding webhooks to a local plane](../../docs/architecture/authentication.md#forwarding-github-webhooks-to-a-local-plane), beside the by-hand update in the App's settings. It acts on the App `--role` names, or on every role with an `apps` entry, and prints a line for each role it skips. Each App's call is signed with that App's own JWT, from the key its `private_key` names in the SecretStore. The whole file must load, with the same overrides as `serve`, `MINTSWARM_SECRET_STORE_KEY` among them. The file is only read.

- **The refusals.** Before it contacts GitHub at all, it refuses, with exit 2: settings that do not load, a loopback `installation.webhook_url` among them, named by its key; a role without a webhook URL, naming its `installation.webhook_url` key (`envoy` for the sign-in App); a role without `webhook_secret`, naming `apps.<role>.webhook_secret`, for a write; `--role sign-in` when `apps.sign-in` has no `private_key` (without `--role` that App is skipped); and a store entry with no version, an empty one, or a key that does not sign an App JWT, naming its settings key. The store is read in a transaction that is rolled back, and no migration runs.
- **The write.** It sends `PATCH /app/hook/config` with the role's webhook URL and the webhook secret stored for the App, which `setup apps` generated when GitHub sent none. GitHub's API cannot mark a webhook active, so it then prints the one manual step: tick **Active** under **Webhook** in the App's settings on GitHub.
- **The check.** With `--check` it only reads `GET /app/hook/config`, and prints, per App, whether the hook's URL matches, differs from or is not set against `installation.webhook_url`. It says that GitHub does not report whether the hook is active, and that the secret is masked, so it is not compared. It writes nothing to GitHub, the SecretStore or the settings. `serve`'s start-up warning says only whether `installation.webhook_url` is set, not whether the App's hook was updated; this check says that.

No line holds a URL, a secret, a key or a JWT. A GitHub failure names the endpoint and its status, and the run goes on to the next App. It exits 0 when every App was set, or matches under `--check`, 2 for a refusal before GitHub, and 1 for a GitHub failure or a hook that does not match. Under [compose](#running-it-with-compose), run it on the `setup` service with its entrypoint replaced:

```sh
docker compose -f docker/compose.yaml run --rm --entrypoint mintswarm-server setup \
  setup apps webhook --config /home/msw/.config/mintswarm/mintswarm.yaml --check
```

[Setting an App's webhook](../../docs/architecture/authentication.md#setting-an-apps-webhook-setup-apps-webhook) gives the order and R22's finding on the hook-config endpoints.

## Choosing the ownership policy with `setup ownership`

```sh
mintswarm-server setup ownership --config mintswarm.yaml
```

It chooses `installation.ownership` for the project whose first code repository is `installation.config_repository`, on the host, as the keeper, with the keeper's key read from the SecretStore within 30 seconds and the operator's name from `USER`, else `LOGNAME`. The whole file must load, with the same overrides as `serve`.

1. **The branch rules.** It prints the rules of the default branch, and of a separate settings branch, read from their rulesets with a metadata-read token, and says that classic branch protection is not read, so the facts may be partial. Where they cannot be read, or no ruleset `pull_request` rule applies, it asks `yes` or `no` for Code Owners review and for dismissing stale approvals.
2. **The policy.** It asks `changes`, `github` by default or `reviewed`, and `bypass_by_owner` only under `reviewed`.
3. **The owners.** It prints the config owners of `.mintswarm/config.yaml` at the default branch's accepted state, or at its head when there is none, with a warning when there are none.
4. **The writes.** Only `yes` goes on. With no accepted state it records the shown head as the default branch's first accepted state, origin `onboarding`, under the project's lock, and writes nothing if one was recorded meanwhile or the file changed since it was read, printing the block to add by hand for the latter. It then edits `installation.ownership` into the file at its real path, every other line kept, with `stated` only for the branches it could not read. A file changed after the record, a failed write, or a flow-style or repeated `installation` prints the block to add by hand.

It exits 0 once written, 2 for a refusal before the first prompt, and 1 for a decline or a failure after it. Restart `serve` to use the policy. [Setting up ownership](../../docs/architecture/authentication.md#setting-up-ownership-setup-ownership) gives the order and R21's finding on reading a branch's rules.

## Applying the `msw-state` rule once

```sh
mintswarm-server state-sync --config mintswarm.yaml --repo OWNER/NAME 523 524
```

It finds the project that names the repository, plans each issue's pair on the plane's job queue, ahead of any sweep: a `reconcile` of the issue in the repository the project tracks, and one evaluation blocked by it. It prints `planned reconcile:<project>:<repository>#<n> <job id>`, then `planned evaluate:<project>:<n> <job id>`, per issue. It evaluates nothing itself: a running `serve` that has loaded the project runs them, with the keeper's token, one evaluation per issue at a time. It exits 0 once they are planned, 2 for a bad argument, settings that do not load, a repository no project names or a project that tracks no GitHub repository, and 1 when the database fails.

## Judging approvals once

```sh
mintswarm-server approvals --config mintswarm.yaml --repo OWNER/NAME 523 524 --pr 610
```

It finds the project that names the repository and plans, on the plane's job queue at the priority of triggered evaluations, each issue's pair, a `reconcile` and the `evaluate` it blocks, with the sweep's state-sync cause and the approvals cause, and each `--pr` pull request's `evaluate` alone, which the keeper runs. It prints `planned reconcile:<project>:<repository>#<n> <job id>`, then `planned evaluate:<project>:<n> <job id>`, per issue, then `planned evaluate:<project>:<n> <job id>` per pull request. It evaluates nothing itself: a running `serve` that has loaded the project runs them. It needs at least one issue or `--pr`, and exits 0 once they are planned, 2 for a bad argument, settings that do not load, a repository no project names or a project that tracks no GitHub repository, and 1 when the database fails.

```sh
mintswarm-server approvals commands plan --definitions .mintswarm
```

`approvals commands plan|design|decomposition` prints the Commands section of an approval package of that context, rendered by the message template `commands.md` (`render::commands` in `crates/rules`): the default built into the binary, the one the plane renders, or, with `--definitions DIR`, the edited one at `pipelines/templates/messages/commands.md` under DIR, read at each call. The session passes its own checkout's `.mintswarm` and ends its packages with the section. A missing edited template gives the default; one that cannot be read, does not parse, does not render or drops or moves a line code reads back, and a DIR that is no directory, give the default with one `mintswarm-server approvals: ` line on stderr naming it, and still exit 0. It reads nothing else. Any other context exits 2.

## Checking the plane's live files

```sh
mintswarm-server check --config .mintswarm/config.yaml \
  --keeper-manifest .mintswarm/dogfood/github/manifests/mintswarm-dev-keeper.json \
  --authentication docs/architecture/authentication.md --metrics docs/architecture/metrics.md \
  --stage-result-schema api/schemas/runner/v1/stage_result.schema.json \
  --frontmatter-schemas api/schemas/runner/v1/frontmatter \
  --data-schemas api/schemas/runner/v1/data --openapi api/openapi \
  --project-setup .mintswarm/dogfood/project-setup.yaml
```

Each flag names one file, or for `--frontmatter-schemas`, `--data-schemas` and `--openapi` one directory, and runs its own check, which reads only that path, except that `--project-setup` also reads the `--config` and `--keeper-manifest` files, which it requires; at least one is required.

| Flag | The file must |
| --- | --- |
| `--config` | load as a repository config, list `escalated` in `tracker.state`, and give state names the state rule settles in one step |
| `--keeper-manifest` | list in `default_events` exactly the events the keeper subscribes to, in order |
| `--authentication` | map every `ActionKind` value to its design row, name every `AuthService` method and the contract's enums and messages, and name no internal trait |
| `--metrics` | show in its "Journal lines" section one line that the OTLP codec decodes and writes back byte for byte, and link the codec without restating its rules |
| `--stage-result-schema` | hold, byte for byte, the schema the descriptors generate |
| `--frontmatter-schemas` | hold, as a directory, one `<kind>.schema.json` per artefact kind with frontmatter, each byte for byte the schema the descriptors generate, and no other `*.schema.json` |
| `--data-schemas` | hold, as a directory, one `<data_kind>.schema.json` per data shape, a message carrying the `data_kind` option, each byte for byte the schema the descriptors generate, and no other `*.schema.json` |
| `--openapi` | hold, as a directory, `mintswarm.control.v1.openapi.json`, byte for byte the OpenAPI document of the `mintswarm.control.v1` routes the descriptors generate, and no other `*.json` |
| `--project-setup` | load as a project setup, with `--config` and `--keeper-manifest` beside it, and give every code repository its repository settings document `repository-settings/<repo-key>.yaml` once the `--config` file, served as the `config.yaml` of both of the setup's locations, is loaded through the transitional split with the pair of the `--keeper-manifest` `name` and the keeper role |

Each finding is one line on stdout, `<flag>: <message>`, and the run exits 1. With no finding it prints nothing and exits 0. A file that cannot be read, a text input that is not UTF-8, or a schema or an OpenAPI document that does not generate exits 2 with the reason on stderr, as do usage errors.

`--write` writes the generated files instead of checking them, creating any missing directories: `--stage-result-schema PATH` to `PATH`, `--frontmatter-schemas DIR` into `DIR`, removing any `*.schema.json` there that no kind generates, `--data-schemas DIR` into `DIR`, removing any `*.schema.json` there that no data shape generates, and `--openapi DIR` into `DIR`, removing any other `*.json` there. It needs at least one of the four generated-file flags and takes none of the other flags. The `plane-check` gate in `.mintswarm/config.yaml` runs the check on the repository's files.

## Minting an installation token

```sh
msw_token="$(mintswarm-server token --role bee --repo OWNER/NAME --project-setup .mintswarm/dogfood/project-setup.yaml --permissions '{"contents":"write","issues":"read"}')"
```

`token` mints an installation token as one of the factory's GitHub Apps and prints it. Every option is required, and so is one of the record options:

- `--role bee|keeper`: the App to mint as. The bee's App config is the file `MSW_APP_CONFIG` names, or `~/.config/mintswarm/bee-app.json`. The keeper's is the file `MSW_KEEPER_CONFIG` names, or `~/.config/mintswarm/keeper-app.json`; it is refused when it is missing, has no usable slug, is the bee's file, or has the bee's slug or the bee's app id or client id, before any key is read or GitHub contacted. The App's private key is read from the key store its config names, as `MSW_KEY_STORE_TIMEOUT` bounds.
- `--repo OWNER/NAME`: the one repository the token is for. The token request names this repository alone.
- `--permissions JSON`: a JSON object of permission names to `"read"` or `"write"`, each name once, such as `{"contents":"write","issues":"read"}`. The token request asks for exactly these. An empty object, a repeated name or any other level is refused, so a token is never minted with the installation's full permissions.
- `--project-setup PATH` or `--config PATH`, exactly one ("The record options"): the project records whose source trackers the token client is built with. A token for a source tracker's repository may ask only for `issues: read` and `metadata: read`; for a source the same record also names as a code repository, for anything but `issues: write` (`docs/architecture/projects.md`, "Tracker handles"). With neither option, every request is refused, whatever its permissions.

stdout carries the token and a newline, nothing else, so callers capture it into a variable and never run the command bare where its output is seen. Neither the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: the token is on stdout.
- `2`: refused before GitHub is reached: neither record option, or records that do not load; a bad argument or permission set; a permission beyond what a source tracker's repository allows; an unusable environment (no `HOME`, a bad `MSW_KEY_STORE_TIMEOUT`), a role config that is missing, invalid or, for the keeper, has no usable slug or is the bee's (its file, slug, app id or client id), a key that cannot be read or is not an RSA private key, or an HTTP client or runtime that cannot start. Nothing is on stdout, and one `mintswarm-server token: ` line on stderr says why.
- `1`: a failure while reaching GitHub or answered by it: a request whose retries ran out, an error status, such as GitHub's refusal of a permission the App's installation does not grant, or a response that is not an installation token; or the token could not be written to stdout. Nothing is on stdout, and one `mintswarm-server token: ` line on stderr says why.

## Posting a comment as the keeper

```sh
mintswarm-server comment --repo OWNER/NAME (--config PATH | --project-setup PATH) --issue N --body-file PATH [--marker steer] [--key KEY] [--external]
```

`comment` posts the body file's text as one comment on an issue or a pull request as the keeper, the control plane's App, and prints the comment's URL.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `--issue N`: the issue's number, 1 or more. A pull request's comments are its issue's, so a PR number is passed as `--issue`.
- `--body-file PATH`: the comment's body, UTF-8 and not blank, posted as it is.
- `--marker steer`: opens the body with the line `<!-- mintswarm: steer -->` and a newline, unless the body's first line, trimmed, already is it, so the line is never doubled. Approval records already carry their own marker lines and are posted without `--marker`.
- `--key KEY`: opens the body with the line `<!-- mintswarm: KEY -->` and a newline, unless the body's first line, trimmed, already is it, and edits the keeper's newest comment holding that line in place. When that comment's body equals the one sent (CRLF read as LF, trailing whitespace trimmed), nothing is written; when the keeper has no such comment, one is posted as below. The URL printed is the edited, unchanged or posted comment's.
- `--external`: the comment is a keeper post on an external pull request, under the marker guard: a body holding a line, trimmed, that opens `<!-- mintswarm:` and is not the key's marker is refused with exit 2 before any request. Without `--key` no marker line is allowed, so `--marker steer` with `--external` is refused. Without `--external`, the body is posted as before, whatever marker lines it holds.

The keeper's App config is the file `MSW_KEEPER_CONFIG` names, or `~/.config/mintswarm/keeper-app.json`. It is checked in this order, and the first refusal wins: it is the bee's file (`MSW_APP_CONFIG` or `~/.config/mintswarm/bee-app.json`); it is missing or does not load; it has no usable slug; it has the bee's slug; it has the bee's app id, then the bee's client id. The token is minted in process from that config, with `issues` and `pull_requests` write and `metadata` read for this repository only; an inherited `MSW_TOKEN` is never read.

A body with a key line, such as a decision record's `<!-- mintswarm: answer <id> -->`, is posted keyed: after an attempt that may have landed, the keeper's newest comment since the call with that key line and the body sent is taken as the posted one. Any other body is posted unkeyed, and its probe takes the keeper's newest comment since the call whose body equals the one sent. Both probes compare bodies with CRLF read as LF and trailing whitespace trimmed, so a body that quotes another record's marker line never takes that record for its own. Either way an ambiguous attempt is never posted twice. The posted comment's author must be the keeper's bot login, `<slug>[bot]` from its config.

stdout carries the comment's URL and a newline, nothing else. Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: the comment was posted, and its URL is on stdout.
- `2`: refused before GitHub is reached: a bad argument, a body file that cannot be read, is not UTF-8 or is blank, a body the marker guard refuses under `--external`, records that refuse the repository as [the record options](#the-record-options) say, an unusable environment, a keeper config refused as above, a key that cannot be read, or an HTTP client or runtime that cannot start. Nothing is on stdout, and one `mintswarm-server comment: ` line on stderr says why.
- `1`: a failure while reaching GitHub or answered by it, such as a request whose retries ran out or an error status, or an attempt that may have landed and could not be confirmed. Nothing is on stdout, and one `mintswarm-server comment: ` line on stderr says why.

Two exit-1 lines say the comment was posted and give its URL. A comment by another login than the keeper's means the config's slug does not match the App that posted it, so the config needs fixing. A URL that could not be written to stdout means only the output was lost. Do not post the comment again after either.

## Reading a PR snapshot as the keeper

```sh
mintswarm-server pr snapshot --repo OWNER/NAME (--config PATH | --project-setup PATH) PR
```

`pr snapshot` reads pull request `PR` as the keeper and prints its PR snapshot, the CLA check's input, as one JSON document and a newline: the pull request in the `pull_request` shape, its commits (at most 250) with their count and whether the list was cut, the edit history of its description, its comments with their edit histories, and its timeline label events. The snapshot carries no membership.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `PR`: the pull request's number, 1 or more.

The keeper's App config is checked as `comment` checks it. The token is minted in process with `pull_requests`, `issues` and `metadata` read for this repository only; an inherited `MSW_TOKEN` is never read. Exit codes:

- `0`: the snapshot is on stdout.
- `2`: refused before GitHub is reached: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, an unusable environment, a keeper config refused as for `comment`, a key that cannot be read, or an HTTP client or runtime that cannot start. One `mintswarm-server pr snapshot: ` line on stderr says why.
- `1`: a failure while reaching GitHub or answered by it, or a snapshot that could not be written to stdout. One `mintswarm-server pr snapshot: ` line on stderr says why.

## Adding and removing a label as the keeper

```sh
mintswarm-server label add --repo OWNER/NAME (--config PATH | --project-setup PATH) N LABEL
mintswarm-server label remove --repo OWNER/NAME (--config PATH | --project-setup PATH) N LABEL
```

`label add` adds `LABEL` to issue or pull request `N` as the keeper, with the re-add rule. A label the item does not carry is added. A label whose newest `labeled` event the keeper's bot login made (compared ASCII case-insensitively) is left as it is, and nothing is written. A label another sender added last is removed and added again, so its newest `labeled` event is the keeper's. `label remove` removes `LABEL`, and writes nothing when the item does not carry it. Label names are compared without regard to case. Neither prints anything.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `N`: the issue's or pull request's number, 1 or more.
- `LABEL`: the label's name.

The keeper's App config is checked as `comment` checks it. The token is minted in process with `issues` write, and for `label add` `pull_requests` and `issues` read, with `metadata` read, for this repository only. Exit codes:

- `0`: done.
- `2`: refused before GitHub is reached, as for `pr snapshot`. One `mintswarm-server label add: ` or `label remove: ` line on stderr says why.
- `1`: a failure while reaching GitHub or answered by it. One line on stderr says why.

## Setting a check run as the keeper

```sh
mintswarm-server check-run --repo OWNER/NAME (--config PATH | --project-setup PATH) PR --name NAME --state STATE --summary-file PATH \
  [--sha SHA] [--title TEXT] [--text-file PATH] [--external-id ID] [--details-url URL] \
  [--annotations-file PATH]
```

`check-run` sets the keeper App's check run `NAME` on a commit of pull request `PR` to `STATE`, with a title, the summary file's text, and the optional text, external id, details URL and annotations. It prints nothing.

The commit is `--sha`, or without it the pull request's head, as GitHub's read of the pull request gives it. A `--sha` must be a commit of the pull request: its head, or a commit the head descends from that the pull request's base branch does not contain. Any other commit is refused, a commit a merge of the base brought into the branch among them. The head is taken as it is; any other commit is tested with two compare reads, `compare/SHA...HEAD`, which must be `ahead` or `identical`, and `compare/BASE...SHA`, which must be ahead by at least one commit.

The title is `--title` with the template escaping table's entities decoded, trimmed, and on one line, each line break a space; without `--title`, a fixed title per state.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `PR`: the pull request's number, 1 or more.
- `--name NAME`: the check run's name.
- `--state STATE`: one of `in_progress`, `success`, `failure`, `action_required`, `neutral` and `skipped`.
- `--sha SHA`: the full commit id of the pull request's commit to set the run on.
- `--title TEXT`: the run's title, decoded, trimmed and put on one line.
- `--summary-file PATH`: the run's summary, UTF-8.
- `--text-file PATH`: the run's text, UTF-8.
- `--external-id ID`: the run's external id.
- `--details-url URL`: the run's details URL.
- `--annotations-file PATH`: the run's line annotations, a JSON list in the shape below.

Each annotation is an object with these keys and no others:

```json
[
  {
    "path": "src/lib.rs",
    "start_line": 3,
    "end_line": 5,
    "level": "warning",
    "title": "Unchecked index",
    "message": "The index is not checked."
  }
]
```

`level` is one of `notice`, `warning` and `failure`, and `title` may be left out. `start_line` is 1 or more and `end_line` at least `start_line`.

A run that already holds the name, commit, state, title and summary, and the text, external id and details URL where the call gives them, and whose annotation count is at least the number of annotations given, is left as it is, and nothing is written. An optional field the call leaves out is neither sent nor compared, so the run keeps what it holds. The count alone decides the annotations: a run with as many annotations as the call gives, or more, is not sent them again, whatever they say.

GitHub appends the annotations a request carries to the run's, so they go in batches of 50: batch k holds annotations 50·k to 50·k+49, and is sent only while the run's annotation count is 50·k. A new run's create carries the first batch, and each later batch is a request of its own that also carries the other fields. Before any retry of a batch, the run's count is read again: a count that covers the batch is the batch landed, and it is not sent again. A call interrupted after some batches, run again, sends only the rest. A count that matches no batch, for example one left by an earlier call with other annotations, sets the other fields and fails with exit 1 rather than resend or drop annotations.

The title, each of its lines after decoding and before the breaks become spaces as well as the title as sent, the summary, the text, and every annotation's title and message are under the marker guard: a line, trimmed, that opens `<!-- mintswarm:` is refused. A blank title, a title, summary or text longer than GitHub's 65,535 characters, a `--sha` that is not a full commit id and an annotation with no valid span of lines are refused too, all before any request. The keeper's App config is checked as `comment` checks it. The token is minted in process with `checks` write and `pull_requests` and `metadata` read for this repository only, and `contents` read as well with `--sha`; the keeper installation must have accepted `checks` write, and `contents` for `--sha`. Exit codes:

- `0`: done.
- `2`: refused before GitHub is reached: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, a `--sha` that is not a full commit id, a summary, text or annotations file that cannot be read or is not UTF-8, an annotations file that is not a JSON list of annotations, a blank title, a title, summary, text or annotation the marker guard refuses, a title, summary or text too long, an annotation with no valid span of lines, or a refusal as for `pr snapshot`. One `mintswarm-server check-run: ` line on stderr says why.
- `1`: a failure while reaching GitHub or answered by it, a `--sha` that is not a commit of the pull request, or a run whose annotation count matches no batch. One `mintswarm-server check-run: ` line on stderr says why.

## Closing and reopening a pull request as the keeper

```sh
mintswarm-server pr close|reopen --repo OWNER/NAME (--config PATH | --project-setup PATH) PR
```

`pr close` closes pull request `PR`, and `pr reopen` reopens it, each with one `PATCH` of its `state`; a pull request already in that state stays in it. Neither prints anything.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `PR`: the pull request's number, 1 or more.

The keeper's App config is checked as `comment` checks it. The token is minted in process with `pull_requests` write and `metadata` read for this repository only. GitHub refuses a reopen with a 422, for example when the head branch was force-pushed or deleted while the pull request was closed, or its fork is gone; that refusal is told by its status alone. Exit codes:

- `0`: done.
- `3`: `pr reopen` only: GitHub refused the reopen. One `mintswarm-server pr reopen: ` line on stderr says so.
- `2`: refused before GitHub is reached: a bad argument, or a refusal as for `pr snapshot`. One `mintswarm-server pr close: ` or `mintswarm-server pr reopen: ` line on stderr says why.
- `1`: any other failure while reaching GitHub or answered by it. One line on stderr says why.

## Approving a pull request's waiting workflow runs as the keeper

```sh
mintswarm-server workflow-runs approve --repo OWNER/NAME (--config PATH | --project-setup PATH) PR --head COMMIT
```

`workflow-runs approve` approves the workflow runs that wait for approval on commit `COMMIT`, as a pull request from a fork's runs do, and prints them on stdout as one `workflow_runs` JSON document and a newline: `approved`, each run's `id`, `name` and `url`, in the order approved. Only runs waiting on the given `--head` are approved: GitHub lists the runs of that commit, and a run is approved only when its `status` or `conclusion` is `action_required`. With none waiting it sends no approval and prints `{"approved":[]}`. A run GitHub lists without a name is printed with an empty `name`. No pull request is read: the head is the caller's.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `PR`: the pull request's number, 1 or more.
- `--head COMMIT`: the head whose waiting runs are approved, a full commit id.

The keeper's App config is checked as `comment` checks it. The token is minted in process with `actions` write and `metadata` read for this repository only; the keeper installation must have accepted `actions` write. Exit codes:

- `0`: done; the approved runs are on stdout.
- `2`: refused before GitHub is reached: a bad argument, a `--head` that is not a full commit id, or a refusal as for `pr snapshot`. One `mintswarm-server workflow-runs approve: ` line on stderr says why.
- `1`: a failure while reaching GitHub or answered by it, or a document that could not be written to stdout. One line on stderr says why.

## Posting a review as the keeper

```sh
mintswarm-server review post --repo OWNER/NAME (--config PATH | --project-setup PATH) PR --head COMMIT --base COMMIT --setup FILE --review FILE --body-file FILE [--lines FILE]
```

`review post` posts one review on pull request `PR` as the keeper, pinned to the judged head `--head` as its `commit_id`, and prints `event: comment` or `event: request_changes`, then `review: URL`, each with a newline.

- `--repo OWNER/NAME`: the repository.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `PR`: the pull request's number, 1 or more.
- `--head COMMIT`: the judged head, a full commit id.
- `--base COMMIT`: the base commit `pipeline.clear` is read at, a full commit id.
- `--setup FILE`: the project setup file the project record is read from.
- `--review FILE`: a review document; its frontmatter's `findings` are read.
- `--body-file FILE`: the report, UTF-8, posted as the review's body as it is.
- `--lines FILE`: optional line texts, a `texts` JSON document; each text's `index` names a finding of `--review`.

What is sent:

- The event is `REQUEST_CHANGES` when a finding's severity is at or above `pipeline.clear`, and `COMMENT` otherwise, with no findings among them. `pipeline.clear` is read from the project config of `--setup`'s record loaded at `--base`, for both its definitions and its settings, in the view of the repository `--repo`; an absent key reads as `major`. A `config.yaml` there loads through the transitional split with the keeper App config's slug paired with `keeper` and each loaded bee config's slug with `bee`, so a `tracker.actions` slug none of them names is refused, with exit 2. `APPROVE` is never sent: the event type has only these two values.
- Before a `COMMENT` review, the keeper's own earlier reviews in state `CHANGES_REQUESTED` on the pull request are dismissed with one fixed line; reviews by every other account, and the keeper's other reviews, are left alone. A `REQUEST_CHANGES` review dismisses nothing.
- The diff rule: a finding's position is its `location` read as `path:line`, on the new side of the diff. The diff is GitHub's comparison of the pull request's base branch with `--head`. A line text gets a line comment only when its finding's position is an added or context line of that file's patch; a file GitHub lists without a patch, a location of another form, and a line outside the diff get none, and the finding stays only in the report. The comments go in the same review.
- The marker guard: a report or line text with a line, trimmed, that opens `<!-- mintswarm:` is refused before any request. The keeper renders nothing: every text is sent as given.

The keeper's App config is checked as `comment` checks it. The project config is read with a token for `contents` read; the review with one for `pull_requests` write and `contents` and `metadata` read, for this repository only. Exit codes:

- `0`: posted; the event and the review's URL are on stdout.
- `2`: refused before GitHub is reached or an unusable input: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, a `--head` or `--base` that is not a full commit id, a file that cannot be read or is not UTF-8, an unusable setup file, a `--review` that is not a review document, a `--lines` that is not a texts document, a line text whose index names no finding, a text the marker guard refuses, a `--repo` that is not a repository of the project, a project config the loader refuses, or a refusal as for `pr snapshot`. A project config read that fails is classed as `reclassify` classes its mapping read. One `mintswarm-server review post: ` line on stderr says why.
- `1`: anything else: a failure while reaching GitHub or answered by it. One line on stderr says why.

## Assigning and releasing an issue's owner as the keeper

```sh
mintswarm-server assign --repo OWNER/NAME (--config PATH | --project-setup PATH) [--base COMMIT] N REASON
mintswarm-server release --repo OWNER/NAME (--config PATH | --project-setup PATH) N REASON
```

`assign` assigns issue `N` to the people it waits on, as the keeper, and prints their logins. `release` removes the assignments the plane made on it. Both check `--repo` against the project records `--config` or `--project-setup` gives, exactly one of them, before anything is sent ([the record options](#the-record-options)). `N` is the issue's number, 1 or more, and `REASON` is one of the eight assignment reasons:

- `plan`, `design`, `decomposition`, `needs_input`, `external_steps` and `escalation` wait on the issue's owner. `assign` assigns the issue's author, or for a bot-filed issue the author of the nearest ancestor up its parent chain that a person filed, the same owner the approvals evaluator assigns. An issue with neither is unowned, and `assign` assigns its root code owners: the individual logins of the last CODEOWNERS rule whose pattern covers every path (`*`, `**` or `/**`), read at `--base`, a full commit id, with teams, e-mail owners and bots left out. A login already assigned is not assigned again.
- `pr` and `merge` wait on the code owners `#358` chooses, which does not exist yet. `assign` refuses them before any key is read or request sent.
- `release` takes every reason, and whatever the reason removes the assignments that the keeper's or the bee's bot login made, or that were made through either App, and keeps the ones a person made. The bee counts when its config loads from `MSW_APP_CONFIG` or `~/.config/mintswarm/bee-app.json`.

The keeper's App config is found and checked as for [`comment`](#posting-a-comment-as-the-keeper), and refused in the same order. The token is minted in process from that config, with `issues` and `pull_requests` write and `metadata` read for this repository only; an inherited `MSW_TOKEN` is never read.

On success `assign` prints each login assigned and a newline on stdout, and `release` prints nothing. Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: done; for `assign`, the logins assigned are on stdout.
- `2`: refused before GitHub is reached: a bad argument, a `--base` that is not a full commit id among them, `assign` with `pr` or `merge` (the line names `#358` and says nothing was sent), records that refuse the repository as [the record options](#the-record-options) say, an unusable environment, a keeper config refused as above, a key that cannot be read, or an HTTP client or runtime that cannot start. Nothing is on stdout, and one `mintswarm-server assign: ` or `mintswarm-server release: ` line on stderr says why.
- `1`: anything else: a failure while reaching GitHub or answered by it; an unowned issue without `--base`, whose line names the issue, says no one was assigned and that `--base` is needed; an unowned issue whose CODEOWNERS at `--base` names no root code owners, whose line names the issue and says no one was assigned; an unowned issue with a `--base` GitHub does not show, whose line names the commit; an owner walk that loops or ends at a login that is not valid; GitHub leaving an assignee unchanged, as it does for a login it cannot assign; or a login that could not be written to stdout after the assignment. Nothing is on stdout, and one line on stderr says why.

## The record options

Every keeper command (`comment`, `assign`, `release`, `pr snapshot|close|reopen`, `label add|remove`, `check-run`, `workflow-runs approve`, `review post`, `request-review`, `reclassify split|check-parent`, and `tool file-tickets`, `land`, `settle-threads`, `close-issue` and `tag-release`) writes to a repository only when the project records name it, and never to a source tracker (`docs/architecture/projects.md`, "Tracker handles"). Each takes exactly one of two options, as `token` does; giving both is a usage error, exit 2. `tool file-tickets` takes only `--config`, whose database also stores its facts:

- `--project-setup PATH`: one project setup file, such as `.mintswarm/dogfood/project-setup.yaml`, read as `load_project_setup` reads it, and its project record.
- `--config PATH`: the plane's `mintswarm.yaml`: the `projects` it holds, and the trackers its `database` holds in `project_trackers`, each with its role. The store is read once, waiting at most 30 s for the connection and the answer.

`--repo` is matched, ignoring ASCII case, against the locators of the records' GitHub trackers, and the write handle is taken from that project's handle registry by the tracker's key. A tracker the records name as a source is refused with its key, as is a locator the config and the store name with different roles. A repository the records name only as a code repository, such as the one a pull request is in, is written as one. One exception: `tool land --glossary` is given the handle of a repository the records name as a source tracker when the same project's record also names it as a code repository, and lands the glossary pull request there as that code repository, its texts still neutralised with the project's sources; every other command, and `tool land` without `--glossary`, refuses such a repository.

Every token client these commands and `token` build carries the records' source trackers: a token for a source tracker's repository may ask only for `issues: read` and `metadata: read`, or, for a source the record also names as a code repository, for anything but `issues: write`, and any other request is refused before GitHub is reached.

Each of these exits 2 with nothing sent and one line on stderr: neither option given; a file that cannot be read or does not load; a config whose `database` is not a connection string, or whose store cannot be reached; a repository the records do not name; and a source tracker's repository, whose line names the tracker's key.

The records also give the project's sources, its GitHub source trackers' repositories. When it has any, the command reads each of its code repositories' GitHub parent with a metadata-read keeper token, and a code repository whose parent is a source is that source's fork. Every text the command then writes, a comment, a review's report and line comments, an issue's title and body or an artefact, passes the neutraliser first, so each source reference in it is dropped before it is sent; on a fork of a source a bare `#N` stays as written. Check runs and the merge are written unchanged. A project with no source reads no parent and sends every text byte-identical. A parent read that fails exits 1 with nothing sent, and its line says the project's sources could not be resolved.

## Requesting review as the keeper

```sh
mintswarm-server request-review --repo OWNER/NAME (--config PATH | --project-setup PATH) --base COMMIT PR
```

`request-review` requests review of pull request `PR`, 1 or more, in repository `OWNER/NAME`, from a covering set of its code owners, as the keeper, and prints their logins. `--base`, a full commit id, is required: it is the commit CODEOWNERS is read at, through the keeper's shared base-ref reader, never from a worktree. `.mintswarm/config.yaml` is not read.

Who is chosen:

- The pull request's changed paths, a rename's previous path too, fall into approval groups: one for each CODEOWNERS rule that is the last match of a changed path, and one for the paths no rule owns.
- The user code owners of the groups are the candidates. The pull request's author, bots and owners without write access are left out first, each with a note on stderr; each other owner's role is read once.
- From the rest, the covering set is chosen: greedily, the owner in the most groups still without a reviewer, ties to the lowest login, and then every pick the others already cover is dropped. Every group a user can cover has one of the chosen, and none of them can be dropped. It is not always the smallest such set.
- Paths no rule owns are covered by anyone chosen, since everyone chosen has write access. A group with a team or e-mail owner and no user to choose is left to GitHub, which requests those owners itself, with a note.
- Everyone chosen is requested, in one request, whether or not they reviewed, approved or were requested before; nothing reads the reviews or the pending requests.

The keeper's App config is found and checked as for [`comment`](#posting-a-comment-as-the-keeper), and refused in the same order. Each token is minted in process from that config for this repository only: `issues` and `pull_requests` write and `metadata` read for the pull request, changed files and role reads, `contents` and `metadata` read for CODEOWNERS, and `pull_requests` write and `metadata` read for the request. An inherited `MSW_TOKEN` is never read.

Each owner left out, each invalid CODEOWNERS line and each group without a chosen reviewer gets one `mintswarm-server request-review: note: ` line on stderr. A group is named by its CODEOWNERS line and pattern, as `the approval group of CODEOWNERS line 3 (/docs/)`, with why each of its owners was left out. Once GitHub's answer names everyone chosen, each login and a newline are printed on stdout. Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: done; the logins requested are on stdout.
- `3`: requested in part: the logins requested are on stdout, but a group whose owners are all users or bots had none who could be asked, as when its only owner opened the pull request or has no write access. Its note names it, and a last `mintswarm-server request-review: review requested in part: ` line says how many such groups there are. Running the command again does not change it: it takes a change to CODEOWNERS or to someone's access.
- `2`: refused before GitHub is reached: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, a `--repo` that is not `OWNER/NAME` or a `--base` that is not a full commit id among them, an unusable environment, a keeper config refused as above, a key that cannot be read, or an HTTP client or runtime that cannot start. Nothing is on stdout, and one `mintswarm-server request-review: ` line on stderr says why.
- `1`: anything else, and nothing is on stdout: a failure while reaching GitHub or answered by it, a refused request among them; a `--base` GitHub does not show, whose line names the commit; a pull request that changes no path; a CODEOWNERS at `--base` that owns none of the changed paths, as when there is none; no code owner left to ask; a login GitHub's answer does not name, which the line names; or logins requested that could not be written to stdout. Nothing is sent in the cases before the request. One line on stderr says why, after any notes.

## Recording CLA signatures and commits

```sh
mintswarm-server cla rows --repo OWNER/NAME PR signatures|commits [--config PATH]
mintswarm-server cla record --repo OWNER/NAME PR --from PATH [--config PATH]
mintswarm-server cla mark-evidence --repo OWNER/NAME --from PATH --url URL [--config PATH]
```

The three subcommands move the plane's CLA records between its database and the files `mintswarm-runner tool cla check` reads and prints. They send nothing to GitHub.

- `--repo OWNER/NAME`: a repository on GitHub. Its project is the one whose code repositories hold it, compared in ASCII lower case, and its rows carry the repository as the project spells it.
- `PR`: the pull request number, 1 or more.
- `--config PATH`: the plane's settings, `mintswarm.yaml` in the current directory by default. The whole file must load, as for [`migrate`](#applying-the-migrations), though only `database` is used.

Two tables hold the records, and neither row is ever changed once written, except as `mark-evidence` says:

- `cla_signature`: one row per signer and CLA version in a project on GitHub, with the pull request and text it was found in.
- `cla_commit`: one row per commit of a pull request, with the time the plane first saw it there.

The subcommands:

- `rows ... signatures` prints every signature of the project, as the `cla_signatures` data shape `tool cla check --signatures` reads. `rows ... commits` prints pull request `PR`'s commits, as the `ClaCommitsSeen` shape `tool cla check --commits` reads. Signatures are listed in the order recorded, commits in the order first seen.
- `record` reads the `--from` file as `tool cla check` printed it, unchanged. In one transaction it records each signature in its `signatures` against pull request `PR`, and each commit in its `commits`. A signature whose signer and version already have a row, and a commit the pull request already has a row for, leave that row as it is. Then it prints the pull request's signatures whose evidence URL is still unset, those of an earlier run included, as `cla_signatures`.
- `mark-evidence` reads the `--from` file as `record` printed it, and sets the evidence URL to `--url` on each signature it lists, by signer id and version, where it is still unset. A URL already set is never overwritten. It prints nothing.

Times are the plane's: a signature's recorded time and a commit's first-seen time are when `record` stored them, whatever time the tool output gives. They are printed as UTC `YYYY-MM-DDTHH:MM:SSZ`, in whole seconds.

`rows` and `record` print their JSON and a newline on stdout; `mark-evidence` prints nothing. Exit codes:

- `0`: done; for `rows` and `record`, the rows are on stdout.
- `2`: refused before the database is reached: a bad argument, a `--from` file that cannot be read or does not parse as its shape, settings that do not load, or a runtime that cannot start. Nothing is on stdout, and one `mintswarm-server cla rows: `, `mintswarm-server cla record: ` or `mintswarm-server cla mark-evidence: ` line on stderr says why.
- `1`: anything else: a database that cannot be reached or fails, a repository no project holds, or rows that could not be written to stdout. Nothing is on stdout, and one line on stderr says why.

## Importing the fact journal with `facts import`

```sh
mintswarm-server facts import [--journal DIR] [--config PATH]
```

The subcommand loads the fact journal's day files into the plane's [facts table](../../docs/architecture/metrics.md#the-planes-facts-table). It sends nothing to GitHub.

- `--journal DIR`: the journal's directory, holding its `<YYYY-MM-DD>.jsonl` day files. Left out, it is resolved as the runner resolves it (`proto::otlp::journal::directory`): `MINTSWARM_JOURNAL` when set and not empty, else `~/mintswarm-data/journal/`, and neither naming a directory is refused. Other files in it are left alone. A missing path, or one that is not a directory, is an error.
- `--config PATH`: the plane's settings, `mintswarm.yaml` in the current directory by default. The whole file must load, as for [`migrate`](#applying-the-migrations), though only `database` is used.

It reads every day file, through `proto::otlp::journal::read`, before it reaches the database, so a journal that cannot be read stores nothing. It then takes one connection, so a database that cannot be reached fails the import whatever the journal holds, an empty journal included. It then appends the days in journal write order: the oldest day first, each day's lines in file order, one `PgFacts::append` per day file. The table stores each exact copy once, so importing the same journal again stores nothing and reports every record as already there.

A line that does not decode and a trailing partial line are skipped, never repaired, and do not stop the import. On success stdout holds one line per skipped line, in write order, `<day file>: undecodable line N` or `<day file>: a trailing partial line`, then `stored S, already there A, skipped K`. Nothing is on stderr.

A database failure after some days were stored leaves those days stored; running the import again completes it, since the days already stored are reported as already there.

Exit codes:

- `0`: imported, skipped lines included; the report is on stdout.
- `2`: no journal directory (`--journal` left out and neither `MINTSWARM_JOURNAL` nor `HOME` set), settings that do not load, or a runtime that cannot start. Nothing is on stdout, and one `mintswarm-server facts import: ` line on stderr says why.
- `1`: a journal that is missing or cannot be read, or a database that cannot be reached or fails. Nothing is on stdout, and one line on stderr says why.

## Managing static login tokens

```sh
mintswarm-server login-tokens create --provider ID --name NAME [--expires-in DAYS] [--config PATH]
mintswarm-server login-tokens revoke NAME [--config PATH]
mintswarm-server login-tokens remove NAME [--config PATH]
mintswarm-server login-tokens list [--config PATH]
```

The four subcommands manage the static login tokens a token login provider signs in with, in the plane's `login_tokens` table; see [the token login provider](../../docs/architecture/authentication.md#the-token-login-provider). They send nothing to GitHub, and a running `serve` sees each change at its next request, without a restart.

- `--config PATH`: the plane's settings, `mintswarm.yaml` in the current directory by default. The whole file must load; `database` is used, and `create` also reads `providers`.
- `create` makes a token of 256 random bits for provider `ID`, which must be a `token` provider of the settings, named `NAME`, unique across the installation and not empty, lasting `DAYS` whole days, from 1 to 36500, 90 by default; a `DAYS` outside that range is a bad argument, refused with exit 2. It prints the token as base64url without padding, alone on its line, once: only its SHA-256 is stored, so a token that is lost is removed and created again.
- `revoke` revokes token `NAME`, keeping an earlier revocation, and `remove` removes it. Either ends the token's sessions at their next request.
- `list` prints one tab-separated line per token, by name: its name, provider, creation, expiry and state, `active`, `revoked` or `expired`, with times in UTC RFC 3339. It never prints a token or a hash.

Exit codes:

- `0`: done; for `create` the token is on stdout, for `list` the tokens.
- `2`: refused before the database is reached: a bad argument, settings that do not load, a provider that the settings do not name or that is not a token provider, or a runtime that cannot start. Nothing is on stdout, and one `mintswarm-server login-tokens <sub>: ` line on stderr says why.
- `1`: anything else: a database that cannot be reached or fails, a name already taken, an unknown name, or output that could not be written to stdout. Nothing is on stdout, and one line on stderr says why.

## Confirming an administration action with `confirm`

```sh
mintswarm-server confirm CODE [--config PATH]
```

`confirm` confirms an administration action on the plane's host with the one-time code `CODE` that `BeginHostConfirm` gave a session, and opens that session's admin window for the code's purpose alone, opened by `host_confirmation`; see [the host confirmation command](../../docs/architecture/authentication.md#the-host-confirmation-command). It sends nothing to GitHub.

- `CODE`: the code, not empty.
- `--config PATH`: the plane's settings, `mintswarm.yaml` in the current directory by default. The whole file must load; `database` is used.

It first reads the code, its session and the session's identity without writing, and refuses an unknown, used or expired code, a purpose that is not a plane administration action, and a session or identity that is gone, before it asks anything. It then prints one line each: `identity:` with the display name and id, `provider:`, `client kind:`, `host:` (`none` when there is none), `created:` in UTC RFC 3339 and `purpose:`, such as `login_token`, and asks for `yes` on stdin. Only `yes`, trimmed and in any ASCII case, goes on: in one transaction it uses the code, checking it again, and opens the window, then prints that the window is open for the purpose. Any other answer, or the end of input, writes nothing and leaves the code unused.

Exit codes:

- `0`: confirmed; the window is open for the code's purpose.
- `2`: refused before the database is reached: a bad argument, settings that do not load, or a runtime that cannot start. One `mintswarm-server confirm: ` line on stderr says why.
- `1`: anything else: an unknown, used or expired code, a purpose that is not a plane administration action, a session or identity that is gone, a declined prompt, a database that cannot be reached or fails, or output that could not be written. Nothing is written, and one `mintswarm-server confirm: ` line on stderr says why.

## Re-classifying a split issue as the keeper

```sh
mintswarm-server reclassify split N --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --analysis FILE --analysis-artefact N --base COMMIT
mintswarm-server reclassify check-parent N --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --base COMMIT
```

`split` re-types implementation issue `N` as a plan issue when its analysis proposes a split, so it goes to decomposition, and records it in one comment. `check-parent` checks that issue `N` may have children filed under it: it is a plan or a design issue. Both act as the keeper.

- `N`: the issue's number, 1 or more.
- `--repo OWNER/NAME`: the repository the issue is in. Its tracker's mapping gives the issue types.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `--setup FILE`: the project setup file the project record is read from. It must name a settings location, and the tracker whose repository is `--repo`.
- `--base COMMIT`: the full commit id of the settings location the mapping is read at.
- `--analysis FILE` (`split` only): the published analysis. Its frontmatter's `split` is read through the frontmatter reader, which checks it; its prose is never read.
- `--analysis-artefact N` (`split` only): the analysis artefact's number on the issue, 1 or more, the third field of the binding line the publish helper printed for it. The comment's link to the analysis is rendered from `--repo`, `N` and this number.

The issue types are the `kinds` of the mapping of the tracker on `--repo`, read at `--base` through the tracker mapping loader, from `mappings/<mapping-name>.yaml` when that commit holds `settings.yaml`, or split from `config.yaml` when it holds that file alone. Every file is read as the keeper through GitHub at that commit, never from a worktree, and only from the `--repo` repository. The mapping must read kinds from issue types, not labels, and name the types the subcommand needs: the implementation and plan types for `split`, the plan and design types for `check-parent`.

`split` reads the split before anything is sent. With `proposed: false` it prints `kind: implementation` and sends nothing. Otherwise it reads the issue's type:

- the implementation type: it sets the issue's type to the plan type, checks that GitHub's answer names it, and posts one comment opened by `<!-- mintswarm: reclassified -->` with the old and new types, the reason, the components, the finding and the link to the analysis artefact. A type GitHub did not take posts no comment.
- the plan type already: it sets no type, and posts the comment only when no comment on the issue, by any author, holds the marker, so a re-run after a failed comment finishes the re-classification and a later re-run writes nothing.
- any other type, or none: refused, and nothing is written.

After a re-classification, and on a re-run, `split` prints four lines on stdout:

```text
kind: plan
state: Decomposing (re-classified as plan)
comment: <the comment's URL>
package: Re-classified from <old> to <new>: <finding> (<the comment's URL>)
```

`check-parent` prints `#N is a <type> issue: children may be filed under it` on stdout when the parent is of the plan or the design type. Otherwise it prints `mintswarm-server reclassify: refusing to file children under #N: type <type or none> is neither <plan> nor <design>` on stderr.

The keeper's App config is found and checked as for [`comment`](#posting-a-comment-as-the-keeper), and refused in the same order. The tokens are minted in process from that config: `contents` and `metadata` read for the mapping read, and `issues` and `pull_requests` write with `metadata` read for the issue; an inherited `MSW_TOKEN` is never read. Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: done, or nothing left to do; the lines above are on stdout.
- `2`: refused: a bad argument, including a `--base` that is not a full commit id or an `--analysis-artefact` that is not a number of 1 or more; records that refuse the repository as [the record options](#the-record-options) say; an analysis that cannot be read, is another kind's or holds no split; a setup file that cannot be read or loaded or names no settings location; a project with no tracker on `--repo`; a mapping that is refused, missing at `--base`, outside the `--repo` repository, in labels mode or naming no type the subcommand needs; for `split`, an issue that is neither the implementation nor the plan type; a keeper config refused as above, a key that cannot be read, or an HTTP client or runtime that cannot start.
- `1`: a parent that is neither the plan nor the design type; a type GitHub did not take; any other failure while reaching GitHub or answered by it; or lines that could not be written to stdout.

A mapping read that fails is classed by the keeper error behind it when there is one, such as a refused mint (`2`) or a commit GitHub does not show (`1`). Otherwise a location outside the repository, a revision that is not a full commit id or a path no read can take exit `2`, any other read error exits `1`, and any other refusal of the loader exits `2`. Every non-zero exit prints nothing on stdout and one `mintswarm-server reclassify: ` line on stderr.

## Running a plane job: `tool`

`mintswarm-server tool` is the plane's own tool group. Each entry runs one plane job or built-in for one subject, named after it, by calling the same code the plane runs, as `mintswarm-runner tool` does for the runner's tools. The dogfood session reaches a plane job through it, never through a code path of its own.

### Filing a decomposition's children: `tool file-tickets`

```sh
mintswarm-server tool file-tickets N --repo OWNER/NAME --config PATH --setup FILE --base COMMIT --record-url URL [--artefact NUMBER]
```

It runs the `file_tickets` built-in (`crates/core/src/file_tickets.rs`) for parent issue `N`, as the keeper: each child of the approved decomposition is filed with its issue type and labels, linked as a sub-issue of `N`, and given a blocked-by link for each sibling its `depends_on` names and each issue its `external_waits` numbers. A child with `existing` is filed as none and not linked; its blocked-by links go on that issue.

- `N`: the parent's number, 1 or more. It must be a plan or a design issue.
- `--repo OWNER/NAME`: the repository the parent is in.
- `--config PATH`: the plane's `mintswarm.yaml`, as [the record options](#the-record-options) read it: the project records the repository is checked against before anything is sent, and the database whose facts table stores the facts of the links. `--project-setup` is refused, as is a run with neither, with exit 2 before any request.
- `--setup FILE`: the project setup file the project record is read from.
- `--base COMMIT`: the full commit id the project config is read at. Its intake trust gives the labels every child carries (`tracker.ingest.trusted.labels`), and the repository's view the issue types (`tracker.kinds`) and the component labels: the label template and per-name labels `tracker.components` gives (`label` and `labels`), in either mode, with `component:{name}` the template only when none is set outside labels mode.
- `--record-url URL`: the approval record, `https://github.com/OWNER/NAME/issues/N#issuecomment-ID`. It must be the keeper's `decomposition approved` record on `N`.
- `--artefact NUMBER`: the decomposition artefact's number on `N`. A record with a binding list names it, and `--artefact` must then agree; a record that binds only its digest needs it.

The artefact is read from `N` and put in canonical form, and refused unless its sha256 is the one the record binds. Each child's issue is titled with the child's `title`, and its body opens with ``Child of #N, key `k`, after: …`` and the approval sentence: `The maintainer approved the decomposition (<the approving comment>).` for a record that names the approving comment, else the record's ruling sentence with the record's URL. The body goes on with the child's `### <key>` section, its headings shifted up two levels.

Re-running is safe: the built-in finds the children an earlier run filed by that first line, among `N`'s sub-issues and the keeper's own issues updated since the approval record, and files, links and edges only what is missing. GitHub's issue listing lags a few seconds behind a create, so while a child is unaccounted for it reads the listing again after 5 s and 10 s. Two issues for one key, and a found child whose type or labels are not the rendered ones, are refused for a person to fix.

Once the round returns, whatever its outcome, the tool appends one `link_changed` fact per link it added, with provenance `live` and source `plane`: `sub_issue` on the parent and `blocked_by` on the blocked issue, with the other issue as the target, op `added` and the time the link was added. The item's kind and components come from the issue as the round read or filed it, and an issue `tracker.kinds` maps to no kind gets no fact. The facts go into the facts table of the `--config` database with one `PgFacts::append`, a transaction of its own after the tracker writes that takes no lock but `facts_head`, written by a fresh writer instance per run. A link that was already there records nothing, so a rerun stores nothing. A failed append never undoes a link.

It prints one line per child with an issue, then the outcome:

```text
ticket <key> #<n> <url> filed|found|existing
outcome: done|partial
```

The keeper's App config is found and checked as for [`comment`](#posting-a-comment-as-the-keeper). The tokens are minted in process from that config, `issues` and `pull_requests` write with `metadata` read for every read and write of the issues, and an inherited `MSW_TOKEN` is never read. Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: `outcome: done`, every fact stored.
- `3`: `outcome: partial`: a tracker write failed part-way. The lines are on stdout, and one `mintswarm-server tool file-tickets: ` line on stderr names the failure; run it again.
- `4`: `outcome: done`, but a fact was not recorded: the append failed or was refused, or an issue maps to no kind. The filing stands. The lines are on stdout, and one `mintswarm-server tool file-tickets: ` line on stderr says how many of how many facts were lost and why, or that they may have been recorded when the commit got no answer.
- `5`: `outcome: partial`, and a fact of a link the round added was not recorded, as for `4`. The lines are on stdout, and one `mintswarm-server tool file-tickets: ` line on stderr names the tracker failure and the lost facts. Run it again as for `3`, and report the lost facts: a rerun adds those links no more, so no later round records them.
- `1`: a parent that is neither a plan nor a design issue, or a failure while reaching GitHub or answered by it before any write.
- `2`: refused before any write: a bad argument, no `--config` or a `--project-setup`, settings whose `database` is not a connection string, records that refuse the repository as [the record options](#the-record-options) say; an unusable setup file or project config; an artefact, record or decomposition that is refused (another digest, no decomposition approval by the keeper, an unknown sibling, a cycle, a missing section); two issues for one key, or a found child whose type or labels differ; or a keeper config refused before any request. A project config read that fails is classed as `reclassify` classes its mapping read.

Exits `0`, `3`, `4` and `5` print the lines on stdout; every other exit prints nothing on stdout and one `mintswarm-server tool file-tickets: ` line on stderr.

### Landing a pull request as the keeper: `tool land`

```sh
mintswarm-server tool land PR --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --base REF --sha SHA --issue N \
  [--address-artefact N]... [--review-artefact N]... [--dry-run] [--retry-delay SECONDS]
mintswarm-server tool land PR --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --base REF --sha SHA --issue N --judged N \
  [--address-artefact N]... [--review-artefact N]... [--dry-run] [--retry-delay SECONDS]
mintswarm-server tool land PR --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --base REF --sha SHA --glossary [--dry-run]
```

It runs the keeper's land operation (`mintswarm_core::keeper::land`) on pull request `PR` of `OWNER/NAME`, as the keeper of the config `MSW_KEEPER_CONFIG` names, minting a token for each kind of call: an issues-read token for the comment and artefact reads, a read-only token for the pull request, check, review and permission reads, a token with the merge's permissions (`pull_requests` and `contents` write, `metadata` read) for thread replies and resolutions, since GitHub lets only an account with write access resolve a conversation, and the merge token for the merge. A thread whose reply is already posted is only resolved, so a rerun never posts a second reply. Before anything is minted it reads the work branch and required CI checks of `OWNER/NAME` from the project setup file, refuses the keeper's config as the other keeper subcommands do, needs a bee config, and reads the `tracker.actions.merge` row from `.mintswarm/config.yaml` at `--base` with `git show` in the current directory: the keeper's slug must be among its `apps`.

The operation lands the pull request at `--sha`, the head the maintainer approved, on the keeper's approval steer, or with `--glossary` a glossary PR on the source comment it cites. Before the thread check it resolves the bee's review threads that an address artefact given with `--address-artefact` answered `fixed`, and those the latest passing review round given with `--review-artefact` accepted, but none in which anyone but the bee and the keeper commented after the first comment; `--dry-run` writes nothing and counts them resolved. It requires each check the repository's `required_ci` names (the CI aggregate check `gates` when the setup file lists none) by `github-actions` on the head, every check run and suite and status passed, no unresolved thread, and the approval steer or the glossary conditions. The keeper checks are skipped: the check suites of the merge row's `apps`, and their check runs outside the row's `required_checks`; a listed run must pass when it is there. Right before the squash merge it reads every fact again and refuses when any changed. After the merge token's mint and right before the squash merge, a pipeline pull request's head (a `mintswarm/` head by the bee) gets `mintswarm/landing` at `success` from the keeper, written with a check-run token (`checks` write, `metadata` read), unless the keeper's own run there already has it; a `--glossary` landing posts nothing. A merge that lands nothing sets it back to its earlier conclusion, or `action_required` when the head had none, but leaves a check that someone else changed meanwhile as it is, and a post that still fails after its retry is a `refused:` line, with no merge asked for. While GitHub has not worked out whether the pull request is mergeable it reads it again up to 5 times, `--retry-delay` seconds apart (3 by default).

With `--judged N` the keeper approves the pull request itself, under the judged landing policy of the config at `--base`: `approval.landing` in `judged` mode with its threshold, and the waived hard triggers and protected paths of `pipeline.landing`. Before any write it checks the landing decision record, artefact `N` of the issue (its tool and version, its pull request and head, a usable floor without a hit but one of `steers` that the judge's steer verdicts settle, a `followed` steer verdict on each steer the record lists and no other steer verdict, the confidence at the threshold, no unwaived hard trigger, no unsafe safety verdict, and a safe one on each waived hard trigger it lists), the changed files (at least one, and a safe verdict in the record on each protected one) and every guard above. It also compares the steers the record lists with the live ones, and refuses:

- on the pull request, a steer of any age that the record does not list with the same text, its own approval steer of the head aside;
- on the issue, such a steer made or edited at or after the plan's approval, the approval record itself aside;
- a steer the record lists that is there no more, the keeper's approval steer of the head aside, and a review in another state than the record gives, as when it is dismissed;
- whatever its verdict, a reject command or a line that starts with `reject`, a rejection record, and a review of a person that still requests changes.

Then it posts its approving review and the approval steer and lands. The comparison runs again in the guards after that approval and right before the merge, so a steer given or taken back in between stops the landing. A person's inline comment opens a thread that only a person resolves, and an open thread stops the landing even when its steer is followed.

The experimental exemption applies when every changed path, on both sides of a rename, lies in a folder of `pipeline.experimental_folders` at `--base`. The judgement is then ignored, an unusable one included, but for its steer verdicts, and so is every floor rule but `checks`, `review`, `steers` and `review-requests`, each of which must have been evaluated. Everything else still counts: the record's binding, the safe verdict a protected path needs, a `followed` verdict from a usable judgement on each steer of the record, the steer comparison and the land operation's guards. The review and the steer name the exemption as their ground.

On a merge it prints `merged #PR at SHA`, then `merge_commit_sha:`, `merged_by:`, `merged_at:` and `closes:` (`#N` when a line of the body, trimmed, is exactly `Closes #N`, else `none`), then one `head_branch:` line saying what became of the head branch: `deleted`, `kept at SHA` when it is still there after the wait, or `unknown (REASON)` when it could not be read. While the head branch still reads after the merge it is read again up to 5 times, `--retry-delay` seconds apart, as GitHub deletes it shortly after the merge; a head read that finds nothing counts as deleted only when the base branch then reads and the head still does not, so a refused read is never taken for a deletion. These reads use a read-only repository token (`contents` and `metadata` read). Whatever the line says, the merge stands and the exit code is 0. A passing dry run prints one line saying nothing was merged. Each thread resolved prints a `resolved:` line, or `would resolve:` in a dry run. Each refusal is one `mintswarm-server tool land: refused: ` line on stderr, followed by one saying the pull request was not merged. No token is ever printed.

Exit codes:

- `0`: merged, or a dry run passed.
- `1`: a guard refused, a `--glossary` landing on a source tracker's repository whose `Source:` cites an issue's comment, or a comment that GitHub does not place on the pull request cited, among them (no issue of a source tracker is an approval; a `Source:` on a pull request's comment that is there lands as before), GitHub refused the merge call (the keeper removed from the ruleset's bypass list, the kill switch, among them), or reaching GitHub failed.
- `2`: a bad argument, records that refuse the repository as [the record options](#the-record-options) say (with `--glossary`, a source tracker's repository that the project's record also names as a code repository is not refused), an unusable setup file, a refused keeper config or no bee config, a `--base` whose `.mintswarm/config.yaml` cannot be read or does not load, a keeper slug not in its merge.apps, outside `--glossary` an `OWNER/NAME` that the setup names as a source tracker's repository, whose line names the tracker's key (no issue, steer or landing decision record is read from a source tracker; with `--glossary` the `Source:` is read from the pull request's body, so a cited issue comment is refused under `1`), or any other refusal before GitHub is reached. Nothing is minted.

### Settling a pull request's review threads as the keeper: `tool settle-threads`

```sh
mintswarm-server tool settle-threads PR --repo OWNER/NAME (--config PATH | --project-setup PATH) --issue N [--address-artefact N]... [--review-artefact N]...
```

It resolves the settled review threads of pull request `PR`, as the keeper of the config `MSW_KEEPER_CONFIG` names, before its approval is asked. `msw-pr-ready` runs it. The rule and the replies are `tool land`'s (`crates/core/src/keeper/threads.rs`): only open threads of the bee count, a thread whose finding an address round answered `fixed` gets `Fixed in SHA (address round N).`, SHA being the pull request's head, and one that a later review round without findings accepted gets a reply that names that round and links to it. A thread whose reply is already posted is only resolved. A thread in which anyone but the bee and the keeper commented after the first comment is never settled and stays open, whatever the rounds say, and so does one with 100 comments or more, which one read does not show whole. The thread read does not tell who reopened a thread, so one reopened without a comment is resolved again like any other settled thread. It then reads the threads again and says which are still open.

- `PR`: the pull request, 1 or more. It must be open, with a head branch `mintswarm/N-…` in the repository; any other is refused before an artefact or a thread is read.
- `--repo OWNER/NAME`: the repository it is in.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `--issue N`: the issue the pull request is for, whose artefacts the options below name.
- `--address-artefact N`: an address round's artefact on the issue, by number; given once for each.
- `--review-artefact N`: a review round's artefact on the issue, by number; given once for each.

It reads no setup file and no project config. Before anything is minted it checks the arguments, refuses the keeper's config as the other keeper subcommands do, and needs a bee config, for the bee's login.

On stdout it prints one `resolved: THREAD (FINDING)` line for each thread it resolved. On stderr it prints one line for each artefact it could not use, then one `mintswarm-server tool settle-threads: open: THREAD (FINDING, by AUTHOR)` line for each thread still open. `FINDING` is `no finding` when the thread names none, and `AUTHOR` is `unknown` when the host names none. A thread of the bee that a later comment by anyone else, or its 100 comments or more, keeps from being settled ends `, held by a later comment)`: only a person's resolution closes it. When a later write or read fails, the lines of what was done before it are still printed.

It mints what `tool land` mints for the same step: the read-only set for the pull request and its threads, the issues-read set for the artefacts, and `pull_requests` and `contents` write with `metadata` read for the replies and resolutions. No token is ever printed. Exit codes:

- `0`: no thread is open.
- `1`: the pull request is not open or not issue `N`'s, one `mintswarm-server tool settle-threads: refused: ` line on stderr; reaching GitHub failed or GitHub refused; or the lines could not be written to stdout.
- `2`: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, a refused keeper config or no bee config, or any other refusal before GitHub is reached. Nothing is minted.
- `3`: another thread is open; the settled ones are resolved all the same.

### Closing a delivered or replaced issue as the keeper: `tool close-issue`

```sh
mintswarm-server tool close-issue N --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --record-url URL --delivered-by PR
mintswarm-server tool close-issue N --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --record-url URL --superseded-by M
```

It runs the keeper's issue close (`mintswarm_core::keeper::close_issue`) on issue `N`, as the keeper of the config `MSW_KEEPER_CONFIG` names. The session runs it after it posts a keeper Q&A record whose answer closes a work issue as delivered by a merged pull request, which landed without a closing reference, or as replaced by another issue.

- `N`: the issue to close, 1 or more.
- `--repo OWNER/NAME`: the repository the issue is in.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `--setup FILE`: the project setup file the work branch of `OWNER/NAME` is read from, as for `tool land`.
- `--record-url URL`: the keeper's Q&A record that decided the close, `https://github.com/OWNER/NAME/issues/M#issuecomment-ID` or `https://github.com/OWNER/NAME/pull/M#issuecomment-ID`, in `OWNER/NAME`, on `N` or on another item.
- `--delivered-by PR`: close as completed, citing the merged pull request `PR`.
- `--superseded-by M`: close as not planned, citing issue `M` of `OWNER/NAME`, which replaced `N`.

Exactly one of `--delivered-by` and `--superseded-by` is given. Before anything is minted it checks the arguments, reads the work branch, and refuses the keeper's config as the other keeper subcommands do; no bee config is read. It then checks, in this order, and writes nothing until every check holds:

1. The issue: one already closed is left alone and reported.
2. The record: the comment of the URL's id must be at that URL, by the keeper, with the steer marker on a line of its own.
3. With `--delivered-by`, the pull request must be merged, with the work branch as its base. With `--superseded-by`, issue `M` must exist and must not be `N`.

It then posts a keeper note on `N`, keyed by `<!-- mintswarm: issue closed -->` after the note marker, citing the pull request and its merge commit or the replacing issue, and the record; and closes `N` with one PATCH, as `completed` or as `not_planned`. A note the keeper already posted on `N` with the same text, left by a run whose close failed, is reused, so a rerun closes the issue without a second note. The not-planned close is a work issue's: it is not a decision's superseded state, which closes as a duplicate, and a Decision issue is never closed this way.

It prints:

```text
closed: #N as completed|not_planned
comment: <the note's URL>
```

or, for an issue already closed, `already closed: #N (REASON)`, `REASON` being the issue's state reason or `none`.

The tokens are minted in process from the keeper's config, and an inherited `MSW_TOKEN` is never read:

- the issue, record and replacing-issue reads mint the issues-read set: `issues` and `metadata` read (`GitHubTracker::issue_read_permissions`);
- the note and the close mint the tracker's write set, the union of the permissions of the clients that token serves: the decision-write set, `issues` and `pull_requests` write and `metadata` read, with `checks` and `statuses` read (`GitHubTracker::permissions`);
- the pull request read mints the read-only set, the union of the permissions of the clients that token serves: `issues`, `pull_requests`, `contents`, `checks`, `statuses` and `metadata` read (`GitHubTracker::read_permissions`).

Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: closed, or already closed.
- `1`: a check refused, one `mintswarm-server tool close-issue: refused: ` line on stderr, or reaching GitHub failed or GitHub refused.
- `2`: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, an unusable setup file, a repository the setup file does not name, or a keeper config refused before any request. Nothing is sent.

Every exit but `0` prints nothing on stdout and one `mintswarm-server tool close-issue: ` line on stderr.

### Tagging a release as the keeper: `tool tag-release`

```sh
mintswarm-server tool tag-release TAG --commit SHA --issue N --repo OWNER/NAME (--config PATH | --project-setup PATH) --setup FILE --record-url URL
```

It runs the keeper's release tag (`mintswarm_core::keeper::release_tag`), as the keeper of the config `MSW_KEEPER_CONFIG` names: the annotated tag `TAG` on commit `SHA` of the work branch. The session runs it after it posts a keeper Q&A record of the maintainer's request to tag a release or a pre-release.

- `TAG`: the tag, `vX.Y.Z` or `vX.Y.Z-PRE`: `v` and a SemVer version, numeric parts with no leading zeros, an optional pre-release of dot-separated identifiers of `[0-9A-Za-z-]`, and no build metadata.
- `--commit SHA`: the commit to tag, a full commit id.
- `--issue N`: the issue the result note is posted on, 1 or more, such as the release's version issue.
- `--repo OWNER/NAME`: the repository to tag.
- `--config PATH` or `--project-setup PATH`, exactly one of them: the [record options](#the-record-options), the project records the repository is checked against before anything is sent.
- `--setup FILE`: the project setup file the work branch of `OWNER/NAME` is read from, as for `tool close-issue`.
- `--record-url URL`: the keeper's Q&A record of the maintainer's request, `https://github.com/OWNER/NAME/issues/M#issuecomment-ID` or `https://github.com/OWNER/NAME/pull/M#issuecomment-ID`, in `OWNER/NAME`, on `N` or on another item.

Before anything is minted it checks the arguments and reads the work branch. It then builds the keeper's client once the records resolve the repository: the keeper's config is checked first, as the other keeper subcommands do, and the bee configs are then read only for the client's own logins, a missing or unloadable one skipped and refusing nothing. It then checks, in this order, and writes nothing until every check holds:

1. The record: the comment of the URL's id must be at that URL, by the keeper, with the steer marker on a line of its own.
2. Issue `N` must exist.
3. The tag must not exist, lightweight or annotated, even on `SHA`; the refusal names the commit it marks.
4. `SHA` must be on the work branch: the branch's head is `SHA` or descends from it. A commit GitHub does not show, and one that shares no history with the head, are refused too.
5. The root `Cargo.toml` at `SHA` must have a `[workspace.package] version` equal to `TAG` without its `v`.

It then creates the tag object, whose message is `TAG` and which names no tagger, so GitHub records the keeper's App, and the ref `refs/tags/TAG` pointing at it; a lost answer on the ref is settled by reading the ref back. Creating the ref starts the release workflow, `.github/workflows/release.yml`, which then waits on the `release` environment's approval. It then posts a keeper note on `N`, keyed by `<!-- mintswarm: release tagged -->` after the note marker, citing the tag, the commit, the work branch, the tag object and the record. A run again after the tag landed is refused as an existing tag.

It prints:

```text
tagged: TAG on SHA
tag: <the tag object>
comment: <the note's URL>
```

The tokens are minted in process from the keeper's config, and an inherited `MSW_TOKEN` is never read:

- the record and issue reads mint the issues-read set: `issues` and `metadata` read (`GitHubTracker::issue_read_permissions`);
- the tag, branch, comparison and `Cargo.toml` reads mint `contents` and `metadata` read (`GitHubRepoReads::permissions`);
- the tag object and its ref mint `contents` write and `metadata` read (`GitDataWrites::permissions`);
- the note mints the keeper's write set, `issues` and `pull_requests` write and `metadata` read (`KeeperClient::write_permissions`).

Neither the token, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: tagged.
- `1`: a check refused, one `mintswarm-server tool tag-release: refused: ` line on stderr; reaching GitHub failed or GitHub refused; or the note failed after the tag was made, in a line naming the tag, the commit and the tag object, which the session records since a run again is refused.
- `2`: a bad argument, records that refuse the repository as [the record options](#the-record-options) say, an unusable setup file, a repository the setup file does not name, or a keeper config or token refused before any request. Nothing is sent.

Every exit but `0` prints nothing on stdout and one `mintswarm-server tool tag-release: ` line on stderr.

## Proposing the settings location and writing the default repository settings

```sh
mintswarm-server project setup settings --setup FILE --dir DIR --token-file FILE [--definitions-on-main] [--github-api URL]
```

`project setup settings` is the setup step that proposes a project's settings location and writes the default repository settings document of each code repository (see [The settings location](../../docs/architecture/project-trackers.md#the-settings-location)), with fork onboarding (see [Fork onboarding](../../docs/architecture/project-trackers.md#fork-onboarding)). Every request it sends is a `GET`.

- `--setup FILE`: the project setup file, loaded as `load_project_setup` loads it. It may omit `locations.settings`.
- `--dir DIR`: a checkout of the settings location, or an empty directory when the location does not exist yet. It must exist. The settings location's path is joined under it, and the documents go below that.
- `--definitions-on-main`: the project chose its main branch for its factory definitions, so its settings are kept at the definitions location.
- `--token-file FILE`: the file holding the operator's own token, required. Surrounding whitespace is trimmed.
- `--github-api URL`: GitHub's REST API, `https://api.github.com` by default.

The step first reads the setup file's repositories and trackers, then each code repository with the operator's token, `GET /repos/{owner}/{repo}`, in file order, for whether it is a fork, its parent, whether its issues are on and the operator's role on it.

When no tracker in the file has the tracking role, `trackers: []` included, and a code repository is a fork, the step reads, for each fork, its parent with the operator's token, then the keeper's installation on the fork and on the parent, `GET /repos/{owner}/{repo}/installation` with an App JWT. The keeper's role config is read from `MSW_KEEPER_CONFIG` or `~/.config/mintswarm/keeper-app.json` and its key from the key store only then; no token is minted. It prints the finding on stdout and refuses:

- `finding fork F: a fork of P, and no tracker in the setup file has the tracking role`;
- when the keeper's installation on the parent holds `issues` at write and the parent's issues are on, two `offer:` lines, the fork's with `; it needs: ...` for what it lacks, and `(recommended: ...)` on one: the fork when the operator does not maintain the parent, the parent when they do;
- otherwise, when the keeper's installation on the fork holds `issues` at write, the `fix:` lines: `fix: turn issues on in F` when they are off, `fix: add F as a tracking tracker and as the decision tracker` and `fix: add P as a source tracker whose target is F's tracker`;
- otherwise a `cannot serve tracking: R: ...` line for the fork and for the parent.

A file with no tracking tracker and no fork is refused by the loader.

When the file names `locations.settings`, the step leaves the file's bytes as they are, whatever `--definitions-on-main` says. Otherwise it adds one line as the last entry of the block-style `locations` mapping, with the block's indentation and the `locations:` line's ending, and leaves every other line's bytes as they are:

- with a fork among the code repositories, the settings branch at the root of the fork, never a location in its parent: the first fork whose repository or parent holds the definitions, otherwise the first fork. With `--definitions-on-main`, the definitions location instead, unless the definitions are in that fork's parent, which a `definitions in the parent: ` line says;
- without a fork and without `--definitions-on-main`, the settings branch at the root of the definitions repository: `settings: { repo: <definitions repo>, ref: mintswarm-settings, path: "" }`;
- without a fork and with `--definitions-on-main`, the definitions location's `repo`, `ref` and `path`, also when that ref is a code repository's work branch.

A value that would not read back as itself in the flow mapping is double-quoted, and `path` always is. The edited text is checked before it is written: it must parse as the original with `locations.settings` added, and load into a project record with that settings location. It then replaces the file through a temporary file beside it, renamed over it, with the original's permissions.

Then, for each code repository in the file's order, the step writes `repository-settings/<repo-key>.yaml` under the location's path in `DIR` when nothing is there:

```yaml
actions:
  approve_pr: { people: codeowners, apps: [] }
  merge:      { people: none, apps: [keeper] }
```

A document already there, or a symlink, is never read or overwritten, and is reported as kept.

stdout carries one line per outcome, the location first, and nothing else:

- `definitions in the parent: ...`, when it applies, then `settings location kept: repo R, ref F, path "P"` or `settings location added: repo R, ref F, path "P"`;
- `repository settings written: REL` or `repository settings kept: REL` for each code repository, with `REL` the document's path relative to `DIR`;
- `advice settings: ...` when the settings location is on the work branch of a code repository that is a fork, and `advice definitions: ...` when the definitions location is: every pull request from the work branch carries them upstream to the parent. A repository that is not a fork gets neither.

Exit codes:

- `0`: done.
- `2`: refused before anything is written: a token file that cannot be read or holds no token; a setup file that cannot be read, is not UTF-8 or does not load; a repository read that fails; a fork's setup file with no tracking tracker, after the finding on stdout, or a keeper role config, key store or installation read, other than a 404, that fails for it; a `locations` that is not a block mapping, such as a flow mapping, or an edit that does not read back as intended; a `DIR` that is missing or not a directory; or a directory on the way to the documents, from the location's path segments to `repository-settings`, that is a symlink or not a directory. Nothing but the fork finding is on stdout, and one `mintswarm-server project setup settings: ` line on stderr says why.
- `1`: a write failed after the checks. One `mintswarm-server project setup settings: ` line on stderr says why, and the stdout lines already printed say what was done.

The step writes nothing to GitHub. It commits and pushes nothing, and creates no branch: committing the documents is the setup PR's work.

## Creating and protecting the memory store branch

```sh
mintswarm-server project setup memories --setup FILE [--github-api URL] [--github-web URL]
```

`project setup memories` is the setup step that creates a project's memory store branch and protects it (see [The record](../../docs/architecture/projects.md#the-record)). It runs while the project's admin signs in through the envoy App, and needs the bee, the keeper and the envoy role configs.

- `--setup FILE`: the project setup file, loaded as `load_project_setup` loads it; its `memories` gives the store's repository and branch.
- `--github-api URL`: GitHub's REST API, `https://api.github.com` by default.
- `--github-web URL`: GitHub's web host, which serves the device flow's `/login/device/code` and `/login/oauth/access_token`, `https://github.com` by default.

Every check runs before the first write, in this order:

1. The bee's App config (the file `MSW_APP_CONFIG` names, or `~/.config/mintswarm/bee-app.json`), the keeper's, found and checked as for [`comment`](#posting-a-comment-as-the-keeper), and the envoy's key-less role config (the file `MSW_ENVOY_CONFIG` names, or `~/.config/mintswarm/envoy-app.json`) load.
2. As the bee, the step looks up the bee App's installation on the store's repository, mints a token there with `contents` write and `metadata` read, and reads the store branch's ref.
3. The envoy's device flow starts with the envoy's client id alone. The step prints `sign in: open <verification URL> and enter <code>` on stdout and polls at GitHub's interval, handling `authorization_pending` and `slow_down`, until the person authorises the envoy. The user token is held in memory for this run only, and never printed or stored.
4. With the user token, `GET /user/installations` must hold the envoy App's installation, granted `administration: write`, and `GET /user/installations/{id}/repositories` must include the store's repository.
5. With the user token, the repository's own rulesets are listed. A ruleset already named `mintswarm-memory-store` or `mintswarm-memory-change-branches` is read by id and compared with the expected one by target, enforcement, ref patterns, rule types, `pull_request` parameters and bypass actors, whatever their order. A difference is named and nothing is written.

Then the writes, each only where it is missing:

- **The store branch,** as the bee: an orphan branch whose one commit has no parents and git's empty tree. A branch that exists is left exactly as it is.
- **`mintswarm-memory-store`,** as the envoy user, on `refs/heads/<branch>`: the rules `deletion`, `non_fast_forward`, `update` and `pull_request`, with `required_approving_review_count: 0` and `dismiss_stale_reviews_on_push`, `require_code_owner_review`, `require_last_push_approval` and `required_review_thread_resolution` all `false`. Its one bypass actor is the keeper App, in pull-request mode, so only the keeper merges into the store, through PRs.
- **`mintswarm-memory-change-branches`,** as the envoy user, on `refs/heads/mintswarm-memory-change/**`: the rules `creation`, `update` and `non_fast_forward`, and no `deletion`, so the keeper can delete a merged change branch. Its one bypass actor is the bee App, always, so only the bee writes the change branches.

A read-back then checks that the rules GitHub applies to the store branch include the store ruleset's four, that those on `mintswarm-memory-change/000000000000` include the change ruleset's three, and that each ruleset, read by id, still matches, its `pull_request` parameters and bypass actor included.

stdout carries the sign-in line, then one line per outcome, each printed as soon as it is done:

- `branch <name> <head> created` or `branch <name> <head> already present`;
- `bee installation <id>`: the bee's installation id on the store's repository, for the plane settings;
- `ruleset <name> <id> created` or `ruleset <name> <id> already present`, for each ruleset.

Neither the tokens, the device code, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: done.
- `2`: refused before anything is written: a setup or config error; a mint refused before GitHub was reached; the device flow refused, declined, expired or disabled; a missing envoy installation, `administration: write` or repository; or a differing ruleset. One `mintswarm-server project setup memories: ` line on stderr says why.
- `1`: any other GitHub failure, before or after the writes, a failed read-back among them. One `mintswarm-server project setup memories: ` line on stderr says why, and the stdout lines already printed say what was done.

## Requiring the landing check on the work branch

```sh
mintswarm-server project setup landing --setup FILE --repo OWNER/NAME [--github-api URL] [--github-web URL]
```

`project setup landing` is the setup step that makes `mintswarm/landing`, and the CI checks that run on every pull request, required checks on a repository's work branch (see [The setup file](../../docs/architecture/projects.md#the-setup-file)). It runs while the project's admin signs in through the envoy App, and needs the keeper and the envoy role configs.

- `--setup FILE`: the project setup file, loaded as `load_project_setup` loads it.
- `--repo OWNER/NAME`: the code repository whose entry gives the work branch and `required_ci`, matched ignoring ASCII case.
- `--github-api URL`: GitHub's REST API, `https://api.github.com` by default.
- `--github-web URL`: GitHub's web host, which serves the device flow, `https://github.com` by default.

The CI checks it requires are exactly the names the repository's `required_ci` lists, `[gates]` when the key is absent and none for `required_ci: []`. List only checks that run on every pull request into the work branch: a matrix job's own check, such as a `gate` job's `${{ matrix.name }}`, and a check of a path-filtered or conditional workflow never report on a pull request that does not select them, and would hold it pending for ever.

Every check runs before the first write, in this order:

1. The keeper's App config, found and checked as for [`comment`](#posting-a-comment-as-the-keeper), and the envoy's key-less role config (the file `MSW_ENVOY_CONFIG` names, or `~/.config/mintswarm/envoy-app.json`) load.
2. **The bootstrap check.** GitHub offers a check tied to an App only once that App has posted it recently, so with a keeper token of `checks`, `pull_requests` and `metadata` read the step lists the pull requests into the work branch, of any state, most recently updated first, at most three pages of 100. It keeps those whose `updated_at` is within the last seven days, and reads all the check runs on each one's head, newest first and each head once, until every check has passed. `mintswarm/landing` passes with a run by the keeper App, and each `required_ci` name with a run by github-actions, each completed within the seven days. The `app.id` of the most recent github-actions run of a name is that name's integration id in the ruleset, so no App id is a constant. Each passed check prints `bootstrap <check> <integration id> <completed_at>` on stdout. A failed check refuses with exit 2 before anyone is asked to sign in, naming each check with no recent run, its App and the date of the latest older run, or that none was found, and saying that the step can run once the keeper has completed a `mintswarm/landing` on a pull request into the work branch.
3. The envoy's device flow and the envoy's installation, `administration: write` and repository, checked as `project setup memories` checks them, with the same sign-in line.
4. With the user token, the repository's own rulesets are listed. A ruleset already named `mintswarm-landing` is read by id and compared with the expected one as `project setup memories` compares, its required checks as a set of context and integration id whatever their order, and its `strict_required_status_checks_policy` and `do_not_enforce_on_create`. A difference is named and nothing is written.

Then, when it is missing, the write: **`mintswarm-landing`,** as the envoy user, on `refs/heads/<work_branch>`, with one `required_status_checks` rule. Its checks are `mintswarm/landing` with the keeper App's id and each `required_ci` name with the github-actions id the bootstrap check found, and `strict_required_status_checks_policy` and `do_not_enforce_on_create` are both `false`. Its one bypass actor is the keeper App, in pull-request mode. A read-back then checks that the rules GitHub applies to the work branch include its `required_status_checks` rule, and that the ruleset, read by id, still matches.

stdout carries the bootstrap lines, the sign-in line, then `ruleset mintswarm-landing <id> created` or `ruleset mintswarm-landing <id> already present`.

- **A re-run** against a matching ruleset writes nothing and exits 0, but it needs the same recent runs: the bootstrap check runs first whatever exists, since the ruleset's CI integration ids come from it, and otherwise exits 2.
- **A recent run on an older pull request.** Posting a check run does not move a pull request's `updated_at`, so a recent run on a pull request last updated before the seven days is not seen. A fresh keeper run, for example after a push to a pull request into the work branch, clears the refusal.
- **The window's edge.** A run just inside the seven days at the check may be outside it by the create, and GitHub then refuses the integration id, exit 1. Run the step again once the keeper has posted again.
- **The skipped poster.** Once the ruleset exists, every pull request into the work branch needs a `mintswarm/landing` from the keeper. The step requires the plane's skipped poster to be running, a `serve` with `apps.bee` in its settings and so no `skipped_poster_off` line, or every person's, glossary and fork pull request into the work branch stays pending. The step cannot check this.

Neither the tokens, the device code, the App JWT nor any part of the private key appears on stdout or stderr. Exit codes:

- `0`: done.
- `2`: refused before anything is written: a setup or config error; a `--repo` the setup file does not list; a mint refused before GitHub was reached; a failed bootstrap check; the device flow refused, declined, expired or disabled; a missing envoy installation, `administration: write` or repository; or a differing ruleset. One `mintswarm-server project setup landing: ` line on stderr says why.
- `1`: any other GitHub failure, before or after the write, a failed read-back among them. One `mintswarm-server project setup landing: ` line on stderr says why, and the stdout lines already printed say what was done.

## A tracker's issue fields and field roles: `project fields`

```sh
mintswarm-server project fields setup PROJECT --tracker KEY --token-file FILE [--config FILE] [--github-api URL]
mintswarm-server project fields check PROJECT --tracker KEY --token-file FILE [--config FILE] [--github-api URL]
mintswarm-server project fields status PROJECT [--tracker KEY] [--config FILE]
```

The operator's commands on a tracker's [field roles](../../docs/architecture/field-maps.md) and its settings location. They are the one place the server lists a field's options, and they list and write with the operator's own token only.

- `PROJECT`: the project, by its id in the settings' `projects`.
- `--tracker KEY`: the tracker, by its key in the project's record; required by `setup` and `check`, and every tracker of the project for `status` when not given.
- `--token-file FILE`: the file holding the operator's GitHub token, trimmed of surrounding white space; required by `setup` and `check`, whose usage error without it sends no request. The token is never printed.
- `--config FILE`: the plane's settings, `mintswarm.yaml` by default. Its `projects` give the project's record; `check` and `status` use its `database`, and `check` its `secret_store` and `apps` too. `check` records into a plane that already holds the project, as `serve` writes it from the settings: against a database without the project's row, each field role fails with `the mapping cannot be resolved`.
- `--github-api URL`: GitHub's REST API; the settings' `github.api` when not given, which is `https://api.github.com` by default.

**`setup`** reads the tracker's mapping at the head of the settings location and takes the fields it names in field mode: the state's options, the five bands of each verdict, each field role's map options, and the short title as a text field. It lists the field account's issue fields, creates each missing field with all its options, and adds each missing option to a present single-select field in one write that keeps every option the field holds by id, so none is renamed or removed. Labels, and a field-mode components field, are left out. A create or an add answered 422 is followed by a second listing: what is now there is `present`, and what is not is refused. It prints `present`, `created` or `refused <status>` per field (`<word> field "<name>"`) and option (`<word> option "<field>" "<option>"`). It opens no database and writes no file, document or id, so a run whose database cannot be reached still succeeds.

**`check`** goes through each field role of the tracker's mapping that is not `off`, resolved at the head of the settings location, and lists the field's options, from the field account's issue field in field mode and the tracker's labels in labels mode. With every mapped option listed and nothing else, it records the pass in the plane's database, the role `ok` with `full_checked_at` set and its mapping findings cleared, and prints `<tracker> <role> ok`. Otherwise it records the findings, the role `drifted`, and prints `<tracker> <role> drifted` with one `  <finding> "<option>"` line each: `option_missing` for a mapped name not listed, `option_unmapped` for a listed name not mapped, `option_renamed` beside `option_missing` when a listed option holds the id the row recorded under the missing name, and `field_missing` when the field is not there. A role that is `off` prints `<tracker> <role> off, not checked`. It then checks the settings location, printing `ok <check>`, `warning <check>: <what>` or `error <check>: <what>`:

- `codeowners`: a CODEOWNERS file at the settings head has a rule with owners covering each of the location's documents: `settings.yaml`, each tracker's `mappings/<mapping>.yaml`, `trust.yaml`, each code repository's `repository-settings/<repo-key>.yaml` and a path under `permissions/`, or `config.yaml` alone in the legacy shape. A missing file is an error, and so is an uncovered path, every one named.
- `code_owner_review`: a ruleset rule on the settings ref requires code-owner review. Only rulesets count, as `project setup landing` and `project setup memories` protect branches with them: classic branch protection is not read, and the error says so.
- `fork` and `fork_definitions`: when the settings, or the definitions, are on the work branch of a code repository that is a fork, a warning naming the parent, never an error, since every pull request from the work branch carries them upstream to it. Each repository's parent is read once.
- `roles`: with `apps.keeper` in the settings, the keeper's key, and the bee's when `apps.bee` is set, are read once from the SecretStore and used only for the [project probe](../../docs/architecture/project-trackers.md#the-serve-probe), whose serves report prints `serves <tracker> <roles>` with one `  missing <role> <capability>` line each. A tracker whose serves report lacks its record role is an error, `error roles: tracker <key> cannot serve its record role <role>: <capabilities>`, whatever the probe failure behind it, an uncovered tracker or a mapping that is missing or does not load among them, each printed as `  probe <check>: <subject>`. Without `apps.keeper`, a warning that the roles were not checked.

The CODEOWNERS and review errors give the reason: settings steer the factory, so a change to them needs a code owner's review. No key, no token and no detail of a key's error appears on stdout or stderr.

**`status`** prints one line per (tracker, field role): `<tracker> <role> <state> full_checked_at=<time>`, `never` before any passing check, or `<tracker> <role> none` when the role has no row yet; then one indented line per active finding, with its option, its issue (`#<n>`) or, for a nameless option finding, the issues it holds a fallback for (`on #<n> …`).

Exit codes:

- `0`: everything passed; warnings may have been printed.
- `1`: an error-level finding, a refusal from GitHub, or a write or record that failed; the stdout lines already printed say what was done.
- `2`: a usage error, or a refusal before anything is written: settings that do not load, an unknown project or tracker, an unreadable token file, or a field-mode mapping on a user account, whose issue fields are not resolved yet (#2518). One `mintswarm-server project fields <command>: ` line on stderr says why.

## Testing the memory store end to end

`tests/memory_e2e.rs` runs the memory store from an empty database and an empty remote, with every part a real child process: `serve` with the development runner, the runner daemon that the session MCP starts, `mintswarm-runner tool job-agent` and the job MCP, against the fake GitHub on an empty bare repository. It is compiled only with the `memory-e2e` feature, which enables `pg-tests`, and only the `rust-test-memory-e2e` gate turns it on and runs it, alone.

- **What the gate builds first.** It installs the web dependencies with `web-install.sh`, generates the MCP code with `mcp/scripts/generate.mjs`, bundles `build/mcp/session-mcp/index.mjs` and `build/mcp/job-mcp/index.mjs`, and builds `mintswarm-runner`. The test finds the runner beside its own executable and the bundles under the repository's `build/mcp/`, and fails naming the gate when one is missing.
- **Its world.** One short base directory, made in the system temp directory with the prefix `msw-`, holds four siblings: `h/`, the temporary `HOME` of every child but `serve`, with the bee, keeper and envoy configs and the bee's key, generated with `openssl`, in a `file` key store; `s/`, `serve`'s own empty `HOME`, with no config and no key store; `r/`, the checkout root; and `f/`, the fake GitHub's directory. The base lies outside any git work tree, so the `file` key store accepts the keys, and it is short, so the job tools socket's path fits the runner's 103-byte limit; a longer `TMPDIR` fails the test before anything starts. The checkout root holds `git init`, `.mintswarm/dogfood/project-setup.yaml` naming the fake's `acme/widgets` and its store, one stage of the test's own under `.mintswarm/pipelines/agents/`, a link to the built runner where the session MCP looks for it, a copy of the job MCP bundle, and `build/runner/`, made a runner directory with `join`, whose `runner.yaml` names the plane and the fake's API, git host and root, and enables no harness (`harnesses: {}`), so the daemon runs no real Claude Code or Codex. Postgres comes from the pg harness; the test migrates it and loads the bee's and the keeper's keys as the SecretStore entries the settings' `apps` names before `serve` starts, so `serve` mints only from those entries. Every GitHub address of the plane, the runner and the setup step points at the fake, and GitHub's status page at a closed loopback port.
- **The run.** `serve` starts with the development runner. Through the session MCP, `runner_start` starts the daemon, and `project_facts` is polled until it names the repository. A bind with `tool job-agent` then fails, exit 2, naming the missing `mintswarm-memories`. `project setup memories` creates the store branch, the test commits one memory onto it, and the bind pins the job to that commit. The test then commits a later memory onto the branch, so the head moves past the pin. Through the job MCP, run as the rendered agent names it, `save_memory` opens one pull request from a `mintswarm-memory-change/` branch, and `recall` at the pin returns only the first memory. `tool job-agent --remove` then deletes the agent and the job's binding. The session MCP then ends and a second one starts, as on a plugin reload: the daemon still answers and is the same process, and the second one's `runner_stop` stops it. Last, the repository's own `build/runner/` must hold the same entries with the same modification times as before the test.
- **Clean-up.** Each child runs in its own process group with a cleared environment: `PATH`, the temporary `HOME` `h/`, `MSW_APP_CONFIG`, `MSW_KEEPER_CONFIG` and `MSW_ENVOY_CONFIG`; `serve` gets `PATH`, its `HOME` `s/`, `MSW_APP_CONFIG` and `MSW_KEEPER_CONFIG` naming files that do not exist there, `MSW_WEBHOOK_SECRET` and the SecretStore's key. Every wait is bounded. The job MCP, the first session MCP, the second, which stops the daemon first, and `serve` are ended in that order, with SIGTERM and then SIGKILL. A watchdog child, as the pg harness has, waits for the test process to end, normally or killed, then ends every process group the test started, and the daemon's own, which it reads from `build/session-mcp/runner.json` in the checkout root while `runner_stop` has not removed that file, and removes the base.
- **What it needs.** `node`, `pnpm`, `git`, `openssl` and a Postgres the pg harness can start. It needs no GitHub and no `~/.config/mintswarm`.

## Receiving webhooks

```sh
mintswarm-server webhooks --listen 127.0.0.1:8787 --log ~/.local/state/mintswarm/webhooks.jsonl
```

- It accepts `POST /github/webhook/bee`, `/github/webhook/keeper` and `/github/webhook/envoy`, one path per GitHub App role, and `POST /github/webhook` as the keeper's. `webhooks` verifies all of them against its one webhook secret; under `serve`, each role path verifies against its App's own `webhook_secret` when the settings name one, and against the shared secret otherwise, and a path with neither answers `401`. It checks `X-Hub-Signature-256` against that secret in constant time.
- The path says which App sent the delivery. Every App is expected to send `installation`, `installation_repositories`, `github_app_authorization` and `ping`, the keeper also the events of its subscription (see [Setting up the GitHub App](#setting-up-the-github-app)), and the envoy also `branch_protection_rule`, `branch_protection_configuration`, `repository_ruleset`, `member`, `membership`, `organization`, `team` and `projects_v2_item`, its subscribed list, `SIGN_IN_EVENTS` in `crates/config` (#634 decisions [17](https://github.com/mintswarm/mintswarm/issues/634#issuecomment-7253990384) and [21](https://github.com/mintswarm/mintswarm/issues/634#issuecomment-7254627711)). A verified event its App is not expected to send is still accepted and logged, with one stderr line, as a likely App misconfiguration: `{"received_at":"…","warning":"unexpected_event","app":"bee","delivery":"…","event":"issues"}`.
- A verified delivery is answered `202` at once and put on a queue as it came; only the signature check runs before the answer. A separate task builds each delivery's JSON line and drains the queue to the `--log` file, one line per delivery. The file is opened in append mode and created if absent; its directory must exist.
- A missing or bad signature, or a path with no secret, gets `401` and one JSON line on stderr without the body, such as `{"received_at":"…","rejected":"bad_signature","delivery":"…","event":"ping"}`, with `"rejected":"no_secret"` for a path with no secret.
- A body over 25 MiB gets `413` and is not logged.
- A log write that fails happens after GitHub got its `202`, so GitHub shows the delivery as delivered. The failure is reported on stderr as one JSON line, such as `{"received_at":"…","error":"cannot append to the delivery log …: the disk is full","delivery":"…","event":"…"}`, and is not retried. Redeliver it by hand from **Recent Deliveries** (see below) after fixing the cause. If the failure left part of a line, that part stays in the log as a line that does not parse, and the next line starts on a line of its own. The same holds when a receiver was killed part-way through a line: on start, a log that does not end in a newline gets one before the next line.
- Three bounds refuse a request rather than wait or drop it silently:
  - `--max-in-flight` (default 16): the most requests whose bodies are read and checked at once. A request holds its body, up to 25 MiB, until its signature is checked, so this bounds what callers without the secret can make the receiver hold: 16 x 25 MiB = 400 MiB. GitHub sends each delivery as one request and the receiver answers as soon as the signature is checked, so GitHub's own requests rarely overlap. One request more gets `429 Too Many Requests` before its body is read.
  - `--max-queued` (default 256): the most verified deliveries waiting for the log. Only deliveries with a valid signature are queued, and the writer only falls behind while the disk stalls; 256 covers a burst such as a push that updates many pull requests at once. A verified delivery that finds the queue full gets `429`, plus a stderr line with `"rejected":"queue_full"`, and GitHub shows it as failed, to be redelivered by hand.
  - `--read-timeout` (default 10 seconds): how long a request may take, from taking its place among `--max-in-flight` to its answer, most of which is reading the body. The default is GitHub's own delivery timeout: GitHub gives up on a delivery not answered within 10 seconds and shows it as failed, so a request still arriving after that is either not from GitHub or one GitHub no longer waits for. A slower request gets `408 Request Timeout` and a stderr line with `"rejected":"read_timeout"`, and gives its place back, so callers that send headers and then stall cannot hold every place and make GitHub's deliveries get `429`.
- Every verified event is logged, `ping` and unexpected ones included.
- On start it prints one line on stderr with the address and the log path; on a secret, log or address error it exits 1 before listening. A usage error, such as `--secret-env` with `--key-store` or a bound of 0, exits 2.
- It runs until Ctrl-C (SIGINT) or SIGTERM. It then stops accepting and waits for the requests in progress, for at most twice `--read-timeout` (20 seconds by default): one `--read-timeout` for a request head still arriving when the stop came, since the read timeout only starts once the head is complete, and one for the body read after it. A second Ctrl-C or SIGTERM ends the wait at once. Requests still open when the wait ends, such as a connection that stalled part-way through its head, are left unanswered; one of them that passes its signature check after that gets `500` and a stderr line with `"error":"the log writer has stopped"`. Either way it then drains the queue, so every delivery answered `202` is in the log, or reported on stderr if its write failed, and exits 0. Its last stderr line says how the stop ended: every request answered, the deadline passed, or a second signal came. If the log writer failed instead, for example by panicking, deliveries it still held were answered `202` but may be missing from the log, and every verified delivery after it failed got `500` and a stderr line with `"error":"the log writer has stopped"`; the stop then ends with a stderr line saying the log writer failed, and exits 1. SIGKILL skips all this: deliveries still queued are lost, and GitHub shows them as delivered.
- The log is never rotated. To start a new one, stop the receiver, move the file and start it again.

### The webhook secret

The secret is never logged. Either form works; the key store is safer, since an environment variable is visible to other processes of the same user.

- **Key store:** store it once with `.mintswarm/dogfood/github/key-store.sh`, then name the store, service and account:

  ```sh
  printf '%s' "$SECRET" | .mintswarm/dogfood/github/key-store.sh put mintswarm-webhook github
  mintswarm-server webhooks --listen 127.0.0.1:8787 --log "$LOG" \
    --key-store keychain --key-service mintswarm-webhook --key-account github
  ```

  `--key-store` takes `keychain`, `secret-service`, `pass`, `systemd-creds` or `file`, the backend `key-store.sh backend` prints, and needs `--key-service` and `--key-account`. When it is given, the variable is not read, and `--secret-env` is refused.

- **Environment variable:** export `MSW_WEBHOOK_SECRET`, or name another variable with `--secret-env`.

One trailing newline is removed from the value; an empty value is refused. Generate a secret with, for example, `openssl rand -hex 32`.

- **Per App, under `serve`:** an `apps` entry's `webhook_secret` names a SecretStore entry, loaded with [`secret set`](#loading-a-secret-with-secret-set) or written by [`setup apps`](#creating-the-apps-with-setup-apps), such as `mintswarm-acme-webhook-secret`. `serve` reads each one at start and exits 1, naming `apps.<role>.webhook_secret`, when it has no version, is empty or cannot be read. That role's path verifies against it, and every other path against the shared secret above, which may be left unset when every role with an `apps` entry has its own.

## Forwarding to a local receiver

GitHub must reach the receiver over HTTPS. Use one of these forwarders.

- **smee.io** (no account). Open <https://smee.io/new> to get a channel URL, then run:

  ```sh
  npx smee-client --url https://smee.io/<channel> --target http://127.0.0.1:8787/github/webhook/keeper
  ```

  smee.io sees every payload, and anyone who has the channel URL can read the stream, so the channel URL is the only secret: keep it out of issues, logs and recordings. The signature still protects the receiver from forged deliveries. If every delivery through smee gets `401` while a direct `curl` with a correct signature gets `202`, the forwarder changed the body; switch to ngrok.

- **ngrok** (needs an account and its auth token). Once, `ngrok config add-authtoken <token>`; then:

  ```sh
  ngrok http 127.0.0.1:8787
  ```

  The webhook URL is the `https://…` forwarding address it prints, followed by `/github/webhook/keeper`. Without a reserved domain the address changes on every start, and the App's webhook URL must be updated. With a reserved domain, compose runs the agent and serve together; see [Running it with compose](#running-it-with-compose).

## Setting up the GitHub App

The webhook goes to the keeper App, the control plane's identity (see `.mintswarm/dogfood/github/README.md`, Roles, for the App while dogfooding). The bee App, the runner's, has no webhook.

In the keeper App's settings (**Settings → Developer settings → GitHub Apps → the App → General**):

1. Tick **Active** under **Webhook**.
2. Set **Webhook URL** to the forwarder's URL ending in `/github/webhook/keeper`. A URL ending in `/github/webhook` still works, as the keeper's.
3. Set **Webhook secret** to the secret the receiver reads.
4. Under **Permissions & events → Subscribe to events**, subscribe to:
   - Issues
   - Issue comment
   - Sub issues and Issue dependencies, if offered
   - Pull request
   - Pull request review
   - Pull request review comment
   - Pull request review thread
   - Check suite
   - Check run
   - Status
   - Push
   - Workflow run
   - Workflow job
   - Merge group

   An event is offered only when the App has the matching read permission (Issues, Pull requests, Checks, Commit statuses, Contents, Actions for Workflow run and Workflow job, Merge queues for Merge group). The keeper needs the Issues permission for the issue and issue comment events.

GitHub Apps always send `application/json`. A webhook whose content type is `application/x-www-form-urlencoded` is still logged, with the body as a string in `payload`, so set **Content type** to `application/json` where the setting exists.

**Advanced → Recent Deliveries** in the App's settings shows each delivery, the receiver's answer, and a **Redeliver** button; GitHub sends a `ping` when the webhook is first set.

## The log

Each line is one compact JSON object with these keys, in this order:

| Key | Value |
| --- | --- |
| `received_at` | when the receiver got it, RFC 3339 in UTC with milliseconds |
| `delivery` | the `X-GitHub-Delivery` header |
| `event` | the `X-GitHub-Event` header, such as `issue_comment` |
| `action` | `payload.action`, such as `created` |
| `installation` | `payload.installation.id` |
| `repository` | `payload.repository.full_name`, such as `owner/name` |
| `payload` | the body as parsed JSON, or as a string if it is not JSON |

A header or payload key that is absent is `null`. Each line is written whole under a lock, so readers see complete lines; a very large line may arrive in parts, which `jq` waits for. After a failed write reported on stderr, or a receiver that was killed part-way through a line, a line that does not parse may come before the next one.

Only `payload` is authenticated: the signature covers the body and nothing else. `delivery` and `event` come from the `X-GitHub-Delivery` and `X-GitHub-Event` headers, which are not signed, so a line's `event` and `delivery` may not be what GitHub sent. A valid delivery can also be replayed: anyone who has seen one, for example through the smee channel, can post it again and it is logged again as a new line. Consumers that act on lines should deduplicate on ids inside `payload`, such as `payload.comment.id`, not on `delivery`, and should read the kind of event from `payload` rather than trust `event` alone.

Follow new comments on one repository:

```sh
tail -n 0 -F "$LOG" | jq -c --unbuffered '
  select(.repository == "owner/name" and .event == "issue_comment" and .action == "created")
  | {at: .received_at, issue: .payload.issue.number, by: .payload.comment.user.login,
     body: .payload.comment.body}'
```
