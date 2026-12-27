# Session plugin

The session plugin, `mintswarm-session`, is the dogfood session's Claude Code plugin. It carries the session MCP, which starts, stops and restarts the runner daemon the checkout's sessions share and talks to it for the model, the console MCP, which gives the session the plane's login, observe, directive and ticket tools, and the session module, which turns the plane's events into toasts for the person and prompts for the agent, under three opt-ins each session sets for itself, keeps from each session the events on items only other live sessions watch, and keeps the session's attention list in a pane. The design is [#1293](https://github.com/mintswarm/mintswarm/issues/1293).

## Where it lives

The plugin is `mcp/packages/session-plugin/`, installed from the root marketplace in `.claude-plugin/marketplace.json`.

- [`.claude-plugin/plugin.json`](../../mcp/packages/session-plugin/.claude-plugin/plugin.json): the manifest. It declares the `plane_watch_url` option, with the default `http://127.0.0.1:8788`, the session MCP as `mintswarm-session`, and the [console MCP](console-mcp.md) as `mintswarm-console`, whose `env` sets `MSW_PLANE_URL` to `${user_config.plane_watch_url}`, so the option is both the plane's event stream and its Control API address.
- [`launch.mjs`](../../mcp/packages/session-plugin/launch.mjs): the launcher both servers run, as `node ${CLAUDE_PLUGIN_ROOT}/launch.mjs <relative path> ${CLAUDE_PROJECT_DIR}`, with `build/mcp/session-mcp/index.mjs` for `mintswarm-session` and `build/mcp/console-mcp/console-mcp.mjs` for `mintswarm-console`. It imports the bundle at the relative path under the plugin's own root when it is there, as in the plugin archive, and otherwise the one under the project directory, as in a checkout; with neither, it writes one line on stderr naming both paths and exits 1. In a checkout where `pnpm --dir mcp build` has not run, both servers fail at start that way.
- [`hooks/hooks.json`](../../mcp/packages/session-plugin/hooks/hooks.json): loads the session module, `hooks/session.ts`.
- [`hooks/session.ts`](../../mcp/packages/session-plugin/hooks/session.ts): adapts Claude Code's `$` to the supervisor's host and registers the hooks.
- [`hooks/supervisor.ts`](../../mcp/packages/session-plugin/hooks/supervisor.ts): `Supervisor`, which keeps one session's entry, runs the listener, reads its lines, submits prompts and reports failures.
- [`hooks/entry.ts`](../../mcp/packages/session-plugin/hooks/entry.ts): the store entry and what one listener line does to it, as pure functions.
- [`hooks/rules.ts`](../../mcp/packages/session-plugin/hooks/rules.ts): the rule table and the opt-in table.
- [`hooks/render.ts`](../../mcp/packages/session-plugin/hooks/render.ts): toasts, prompt lines and batches.
- [`hooks/command.ts`](../../mcp/packages/session-plugin/hooks/command.ts): `/msw-events` and `/msw-reload`.
- [`hooks/attention.ts`](../../mcp/packages/session-plugin/hooks/attention.ts): the attention list's two tools, their answers, `/msw-attention` and the pane's drawing.
- [`hooks/watch.ts`](../../mcp/packages/session-plugin/hooks/watch.ts): the session watch set, an event's item keys, routing, and the two watch tools.
- [`hooks/api.ts`](../../mcp/packages/session-plugin/hooks/api.ts): the types the module shares, and the part of Claude Code's mod API it uses, declared by hand.
- [`listener/`](../../mcp/packages/session-plugin/listener/): the session listener. [`build.mjs`](../../mcp/packages/session-plugin/build.mjs) bundles it to `build/mcp/session-plugin/listener.mjs`.
- [`tests/`](../../mcp/packages/session-plugin/tests/): the module's tests on a fake mod host, the listener's tests over in-memory transports and a Unix socket, and an end-to-end test that runs the real listener loop into the real supervisor.
- The session MCP is `mcp/packages/session-mcp/`, described in [job-tools.md](job-tools.md#the-session-mcp).

## The layering

- **The plugin runs what it needs.** The session module starts the session listener as a child with `$.process.open` and reads only its lines.
- **The listener talks to the outside.** It reads the runner daemon's [job tools service](job-tools.md) for the project's facts and the runner's state, and the plane's watch stream for events.
- **The session MCP serves the model only.** Its `project_facts` and `runner_status` tools are for the agent.
- **The module serves its own tools.** It registers `attention_add`, `attention_remove`, `watch_add` and `watch_remove` for the model with `$.tool.register` and answers their calls itself, and it draws one pane, `msw-attention`.
- **No plugin or MCP code calls an MCP.** The module makes no MCP call and no network call of its own. `/msw-reload` runs one built-in command, `reload-plugins`, through `$.command.run`, and calls no MCP.
- **`/msw-events` is deterministic command code.** It reads and changes the session's settings and shows its state.

## The session listener

The listener is a Node process with no rules of its own. Its command line is:

```
listener.mjs --plane <url> [--root <dir>] [--after <cursor>] [--heartbeat-seconds <n>]
```

`--plane` is the watch service's base URL, `--root` the checkout root, `--after` the cursor to resume after, and `--heartbeat-seconds` the heartbeat interval it asks of the plane (15 by default, at least 5).

It writes one JSON line on its stdout per thing it learns:

| Line | When |
| --- | --- |
| `{"runner": StatusResponse}` | The runner daemon answered `Status`. |
| `{"facts": ProjectFactsResponse}` | The runner daemon answered `ProjectFacts`. |
| `{"holders": [HolderRecord]}` | After every `facts` line, and on a heartbeat interval when the holder records changed (see [Watch set](#watch-set)). |
| `{"status": "waiting", "message": …}` | Either call failed; the message is the job MCP's error line. |
| `{"server": GetServerInfoResponse}` | The plane answered `GetServerInfo`. |
| `{"status": "connected"}` | The subscription's first message arrived. |
| `{"event": WatchEvent}` and `{"mark": Mark}` | Each message of the subscription. |
| `{"status": "reconnecting", "code"?: …, "message": …}` | The subscription failed, ended or fell silent for three heartbeat intervals. |
| `{"status": "stopped", "code": …, "message": …}` | The plane answered `UNAUTHENTICATED`, `PERMISSION_DENIED` or `INVALID_ARGUMENT`; the listener exits with code 1. |

Every message is in protobuf's JSON form.

**The runner phase.** With `--root`, the listener changes its working directory to the root at start. Before every subscription attempt it makes two unbound calls through the job MCP's `callDaemon`, `Status` and then `ProjectFacts`, each with a 2 s deadline, and writes a `runner` line and a `facts` line. When either fails, it writes a `waiting` line, waits with the backoff and reads again; it subscribes only once it has the facts. Events wait on the plane meanwhile, and the listener resumes from its cursor. Without `--root`, it reads no runner and subscribes at once.

**The holder records.** With `--root`, the listener finds the main checkout at start, as the parent of `git rev-parse --path-format=absolute --git-common-dir` in the root, so a root in a linked worktree finds it too. After each `facts` line it reads every `.mintswarm/worktrees/*/.mintswarm/job/holder.json` under the main checkout and writes a `holders` line, skipping a missing, unreadable or malformed file. At every heartbeat interval it reads them again, and writes a new line only when they changed. A failure to read the records as a whole, other than a missing `.mintswarm/worktrees/`, counts as no records, so every event is delivered, and is reported once on stderr, which the supervisor logs, until a read succeeds again. Without `--root` it reads none and writes no `holders` line; when git cannot name the main checkout it does the same and reports it on stderr.

**The socket's address.** The listener connects to `build/runner/run/tools.sock`, relative to its working directory: the runner's `run/tools.sock` under the runner directory `build/runner`, the file the session MCP reaches by its absolute path. A Unix socket's address holds at most 104 bytes with its NUL on macOS, and a relative name fits at any depth of the checkout. Where nothing listens there, the reading fails with `the runner is not running: …`.

**Reconnecting.** It reconnects after `min(30, 2^n × (1 + r/4))` seconds, for the `n`th retry since the last `CAUGHT_UP` and a random `r` in [0, 1). It resumes after the last cursor it wrote, else after `--after`, else at the head; after a `CAUGHT_UP` with an empty cursor it resumes at the oldest event.

**Ending.** It exits when its stdin closes, when its parent process is gone (checked at every heartbeat and every interval), quietly when its stdout's reader is gone, and after a stop code.

## The session module

The module registers these hooks:

- **`session.start`** checks the Claude Code version, loads the session's entry, applies `MSW_SESSION_EVENTS`, runs housekeeping, submits the pending lines, registers `/msw-events`, `/msw-attention`, `/msw-reload`, the two attention tools and the two watch tools, opens the listener when a setting is on, and opens the attention pane when the stored list is not empty. The work runs under `$.session.waitUntil`, which the hook does not wait for; the pending lines are submitted from a timer once the hook has returned, and the listener opens after them.
- **`classic.SessionStart`** follows a new session key after `/clear` or `/branch`.
- **`session.end`** and **`classic.SessionEnd`** close the listener's stdin, except on the reason `clear`, after which the session goes on.
- **`prompt.submit`** passes every prompt on unchanged, and tells the supervisor of one the person wrote, once it entered: one whose origin kind is `composer` (the terminal), `bridge` (Remote Control) or `sdk` (an SDK host's own turn). Any other kind, an unknown one or a missing origin does not count. The hook submits nothing and waits for no submission.
- **`command.run`** for `/msw-events`, for `/msw-attention`, and for `/msw-reload`.
- **`tool.run`** for `mcp__mintswarm-session__attention_add`, `mcp__mintswarm-session__attention_remove`, `mcp__mintswarm-session__watch_add` and `mcp__mintswarm-session__watch_remove`.
- **`ui.render`** for the `msw-attention` pane.

**The session key** is `CLAUDE_CODE_HOST_SESSION_ID` when the desktop app sets it, else Claude Code's session id. The supervisor lives in module scope, which outlives `/clear` and `/branch`.

**The version check.** Claude Code older than 2.1.349, the version `wait: false` was checked live on, is recorded in `lastError` at `session.start`, and no listener runs. A call the module uses that is missing throws a `TypeError`, which is recorded the same way. A later `/msw-events` setting change in that session is stored, opens no listener, and is answered with the shortfall.

**The plane's URL** is the plugin option as Claude Code exports it (`CLAUDE_PLUGIN_OPTION_PLANE_WATCH_URL`), else the option stored for the plugin in the `pluginConfigs` setting, else the manifest's default, else `http://127.0.0.1:8788`.

**The listener** is opened as `node <bundle> --root <root> --plane <url> [--after <cursor>]`, where the root is the session's repository root. The bundle is `build/mcp/session-plugin/listener.mjs` under the plugin's own root when it is there, as in the plugin archive, and otherwise under the session's repository root. A missing bundle, a refused `$.process.open` or a missing `node` is recorded in `lastError`, and no listener runs.

## Settings and the store

The module keeps its state in `$.store`, which is the plugin's own. Each session has one entry under `session/<key>`:

| Field | Meaning |
| --- | --- |
| `toasts`, `prompts`, `directives` | The three opt-ins; absent until set for the session. All three are off by default. `directives` declares the session an executor that takes directives from the plane. |
| `cursor`, `cursor_at` | The last cursor handled, and when it was stored. Absent on a fresh opt-in, so the listener starts at the head. |
| `pending` | The prompt lines not delivered yet, each with its id, its text, and `submitting` while a submission holds it. |
| `recent` | The ids of the last 50 events handled, to pass over an event delivered twice. |
| `lastError` | The last failure, for `/msw-events`. |
| `attention` | The session attention list, newest last: each item's full URL, its one-line reason and when it was added. Absent until an item is first marked. |
| `watch` | The items added to the session watch set by hand, newest last: each GitHub issue or pull request URL and when it was added. |
| `aliases` | Every other id the session has used: the host id, `$.session.id()` and each earlier key after `/clear`. |
| `learnt` | The pull requests learnt from completed check suites on the session's held branches, each with its repository, branch and number. |
| `live_at` | The liveness stamp: when the listener last gave an event or mark. Dropped when the listener stops and when the session ends other than by `/clear`. |
| `touched_at` | When the entry was last written. |

The shared key `plane` holds the plane's `retention.max_age` from the last `server` line, and when it was stored.

Each listener line gives one new entry, written in one store write, in order behind every earlier write.

**`MSW_SESSION_EVENTS`** is read once at `session.start`. It is a comma list of `toasts`, `prompts` and `directives`, in which a name turns its setting on and `none` turns all three off. It applies only to a setting not yet stored for the session, so it never changes a stored setting.

**`/msw-events`** takes `toasts on|off`, `prompts on|off` or `directives on|off`. The first setting on starts the listener at the head, dropping the cursor. The last setting off stops the listener and clears the cursor and the pending lines. A call whose origin names a source other than the person's input, such as another plugin or an automatic continuation, is refused and changes nothing; Claude Code does not let the model run a mod's command. With no argument it shows:

- the three settings;
- the listener's status: `off`, `waiting for project facts`, `starting`, `connected`, `reconnecting`, `restarting`, `stopped`, `ended` or `not running`;
- the cursor's age;
- the pending lines, and how many are being submitted;
- the watch set: the issues of the jobs this session holds by its holder records, and how many items it watches by hand;
- `lastError`;
- while a thrown submission holds prompt delivery, a line saying it is suspended until the person's next prompt or the next session start, with the submission's message, kept in memory only;
- the runner's state from the listener's last `runner` line, as its version and its plane connection, and after a later `waiting` line that state with `no project facts:` and the line's message, each with the latest line's age, or `no runner line yet`.

**`/msw-reload`** reloads the plugins in one step, so the session MCP and the listener come back on their newest builds. The shared runner daemon keeps running, and is replaced only when its binary was rebuilt (see [job-tools.md](job-tools.md#the-session-mcp)). A call whose origin is not the person's input is refused, as for `/msw-events`, and schedules nothing. Otherwise it answers at once `mintswarm: reloading the plugins`, and runs `reload-plugins` from a `$.clock.after` callback after the hook has returned, since a run made inside the hook the person waits on is refused. A refused run is recorded in `lastError`, logged and toasted, naming `/reload-plugins` as the fallback the person can type. A reload that succeeds unloads the module, so nothing more is said. The bundles come from the plugin's root when it holds them and otherwise from the checkout's `build/mcp/`, so in a checkout a reload picks up a local rebuild; the module's own hooks are read from the plugin's root, so a changed module reaches the session after the marketplace copy updates.

## Attention list

The session attention list holds the items the session has marked for the maintainer's approval or attention. The [session procedure](../../.mintswarm/dogfood/github/README.md#session-procedure) says when the session marks and unmarks an item.

- **Adding.** `attention_add` takes `url`, the item's full URL, and `why`, one line saying what is asked of the maintainer. A URL already listed has its item replaced in place, as when an escalation marks it again with the escalation as its reason; any other is added last. The tool's schema is in the prompt's tool list (`isDeferred: false`).
- **Removing.** `attention_remove` takes `url`. A URL not listed changes nothing: nothing is stored and the pane is not drawn again. The `Dismiss` button on an item in the pane removes it the same way.
- **Answers.** Each tool answers with one line saying what it did and how many items wait. A call without its inputs, or whose `url` is not a full `https` URL, is denied.
- **Refusals.** A change waits for the `session.start` work. When the stored entry was never read, the start runs again first, as for a setting change; if the entry still cannot be read, the tool answers `{ deny }` with the refusal, which is kept in `lastError`, and nothing changes. Before the module has started in the session, both tools deny with `mintswarm: the session module has not started in this session.`, and the pane and `/msw-attention` say so.
- **Registration.** A refused tool registration, or one the host lists under a name other than `mcp__mintswarm-session__<name>`, is recorded in `lastError`.
- **The pane.** The module opens the pane when an item is added and at `session.start` when the stored list is not empty; those opens are placed from 144 columns. `/msw-attention` opens it at any width, and answers whether the pane is open, not placed yet (with the reason), or could not be opened (with the failure's message). The pane draws one row per item, newest last: first a short clickable reference to the item, a link whose `href` is the URL and whose text is `#N` for a GitHub issue, `PR#N` for a pull request (a fragment, such as a comment's, left out) or the URL itself for any other URL, which never wraps or is cut; then its reason, which takes the remaining width and is cut to one line; then a `Dismiss` button. When nothing waits, it draws one line saying so. Until the stored entry has been read, whether the read is still pending or failed, it draws one line saying the attention list is not read yet. Every change draws it again with `$.ui.invalidate("ui.render")`, and so do the end of the `session.start` work and a retried start that reads the entry, so a pane drawn before the stored list was read shows it. A failed automatic open, after an add or at `session.start`, and a refused redraw are recorded in `lastError`; an add whose open failed says so in its result, and the item stays added.
- **The status line.** A `ui.render` hook on the `StatusLine` site, raised on the terminal only, draws the attention row; other surfaces show the list in the pane alone. The hook passes the event to `next(e)` unchanged, so the engine's own line, with a person's `statusLine` command output in it, is drawn as before, and adds one row under it: the dim `waiting for the runner` notice while a wait for the runner is reported (see [Failure handling](#failure-handling)), then one link per waiting item, newest last as in the pane, whose text is the pane's short label, `#N` for a GitHub issue, `PR#N` for a pull request and the URL itself for any other. The row is left out, and the engine's line drawn alone, when nothing waits and no wait is reported, after the session ends other than by `/clear`, and when `maxRows` leaves no row for it under the engine's own rows, counted as the lines of `text`. The status line is drawn again through `$.ui.invalidate("ui.render")`, as the pane is, whenever the list changes, once the start has read the entry, and when a wait is reported or ends.
- **Trust.** `why` is the model's own text, shown to the person only, made one line (white space and the C0 and C1 control characters become one space) and never sent back to the model.

## Watch set

The session watch set holds the items one session watches for watch events, GitHub's and the plane's. The module keeps from a session the events on items that only other live sessions watch, so each session gets what concerns its own jobs.

- **The holder record.** `msw-new-job` writes `.mintswarm/job/holder.json` into each job's worktree, with the holding session's id, the repository, the issue and the branch; it goes with the worktree. The id is `CLAUDE_CODE_HOST_SESSION_ID` when Bash sees it, else `CLAUDE_CODE_SESSION_ID`.
- **The id match.** The session key is the host id when set, else `$.session.id()` (`sessionIds` in `hooks/session.ts`). The entry keeps the other ids in `aliases`: `$.session.id()` beside a host id, and each earlier key after `/clear`. A record names the session when its id is the key or any alias. When the session's own root is a job worktree `.mintswarm/worktrees/mintswarm-<issue>-<slug>` whose record names none of these ids, the mismatch is recorded once in `lastError` and the log.
- **Derivation.** The set holds, as lower-cased keys, `owner/repo#N` for the issue of each job whose record names the session and `owner/repo:<branch>` for its branch; `owner/repo#N` for each learnt pull request; and `owner/repo#N` for each GitHub issue or pull request URL on the attention list and among the hand-added items. Issues and pull requests share one counter, so one key serves both.
- **An event's keys.** A comment, review, `issues` or `issue_dependencies` event has its subject's repository and number. A `check_suite` has its `head_branch` and each number in its `pull_requests` attribute. A `push` has its `ref`. A `plane.merge_refused` event has its pull request, its linked issue when it has one, and its form-checked head branch, so it reaches the session holding the job before the pull request is learnt. A `plane.item_changed`, `plane.pull_changed` or `plane.job_changed` event has its subject's repository and number; a `plane.job_changed` event that names neither an issue nor a pull request has no key and matches no rule, so it is never shown. A `plane.directive_pending` event has no key, so it reaches every session.
- **Routing.** After the rules decide, an event is delivered when the rule is `work-branch-push`, when it has no key, when any key is in this session's set, when no live peer's set holds any of its keys, or when it may be about this session's own job's pull request not learnt yet: its subject is a pull request no live peer holds as a job's issue or learnt pull request, and one of this session's held branches has no pull request learnt on it; a `plane.merge_refused` event that names its head branch never counts as such. Otherwise it is passed over: no toast and no prompt line, while its cursor, `recent`, `touched_at` and `live_at` still move on. Marks are not routed, so a `GAP` reaches every session.
- **Liveness.** Every event and mark sets `live_at`, and heartbeats come every 15 s. A peer counts when any of its three settings is on and its `live_at` is at most 60 s old; an ended or switched-off session counts for none, so its items reach every session.
- **The shared store.** The supervisor reads every other `session/<key>` entry from `$.store` before an event, at most every 15 s, and reads them again before it passes an event over when its snapshot was not read just then, so holding an event back always rests on a fresh read. It derives each live peer's set from its key, its aliases and the holder records of its own last `holders` line. Each supervisor writes only its own entry, so no write overwrites another session's. A stale snapshot therefore errs only toward delivery, and a failed read leaves no peers, so every event is delivered, and is logged.
- **Learning pull requests.** A completed `check_suite` on one of the session's held branches adds its `pull_requests` numbers to `learnt`. A `holders` line drops the learnt pull requests whose branch is no longer held.
- **Hand items.** `watch_add` takes `url`, a GitHub issue or pull request URL, and adds it to `watch`; an item of the same issue or pull request is replaced in place. `watch_remove` takes `url` and removes only a hand-added item: held jobs and attention items stay watched until the job or the item goes. A URL that is no GitHub issue or pull request is denied. Each answers with one line saying what it did and how many items are watched by hand. The tools refuse while the entry is unread, and deny before the module has started, as the attention tools do. A hand item lasts until it is removed, or until housekeeping deletes the whole expired entry.

## Rules

The rules read only the event's fields and the project facts from the listener's `facts` line. They are ordered, and the first that matches decides. A rule that needs an attribute never matches an event without it. Only `github.webhook` events and the plane's `plane.directive_pending`, `plane.merge_refused`, `plane.item_changed`, `plane.pull_changed` and `plane.job_changed` events match.

| Rule | Matches | Outcome |
| --- | --- | --- |
| `directive-pending` | A `plane.directive_pending` event, a job the plane offers as a directive, by the `PLANE` actor class | prompt |
| `merge-refused` | A `plane.merge_refused` event, the keeper's posted merge refusal, by the `PLANE` actor class with a `head_sha` | prompt |
| `item-changed` | A `plane.item_changed` event, a change of the plane's row of an issue, by the `PLANE` actor class | toast |
| `pull-changed` | A `plane.pull_changed` event, a change of the plane's row of a pull request, by the `PLANE` actor class | toast |
| `job-changed` | A `plane.job_changed` event, a job-log row about a plane job, by the `PLANE` actor class, whose subject names an issue or a pull request | toast |
| `maintainer-comment` | A new issue comment, review or review comment (`issue_comment` `created`, `pull_request_review` `submitted`, `pull_request_review_comment` `created`) by `MAINTAINER` | prompt |
| `ci-finished` | `check_suite` `completed` with a `conclusion`, on a job branch `mintswarm/<job id>` | prompt, or a toast when the `conclusion` is `cancelled` |
| `work-branch-push` | `push` with a `head_sha` to the work branch the facts give the event's repository | prompt |
| `issue-state` | `issues` `closed` or `reopened`, whatever the actor, the plane's own logins included, or none | prompt |
| `dependency-change` | `issue_dependencies` `blocked_by_added` or `blocked_by_removed` by a known actor that is not `SELF` | prompt |
| `other-comment` | A new comment or review by `PERSON` or `APP` | toast |
| `unmatched` | Anything else | nothing |

The work branch comes from the facts, never from a constant; `dependency-change` skips every `SELF` actor, whatever its login, while `issue-state`, like `work-branch-push`, reads no actor; and comments by anyone but the maintainer are toasts. A new commit cancels the `gates` run of the commit it replaces, so a cancelled suite asks nothing of the session.

**The change toasts.** `item-changed`, `pull-changed` and `job-changed` give toasts only, never prompts.

- An item no live session watches toasts in every session with toasts on. `plane.item_changed` is the main source, since most issue edits raise the version of the item's row.
- Live toasts are never digested: only toasts held while catching up are.
- One change on GitHub can toast from its webhook rule and again once for each item or pull request row the plane changed. An issue closed or reopened and a submitted review do so, and so does a blocked-by change, which can change both issues' rows and so give three toasts or more. The toasts are not matched with each other, because their event ids differ.
- `/msw-events toasts off` is what stops them.

**The opt-ins.** A prompt outcome is a prompt when prompts are on, and also a toast when toasts are on; with toasts on alone it is a toast and nothing is submitted. A toast outcome is a toast when toasts are on. With all three off nothing is delivered and no listener runs. A session no person sees gets no toasts.

**The directives overlay.** `directive-pending` is delivered only with `directives` on: as a prompt, whatever `prompts` says, and also a toast when toasts are on. With `directives` off it gives nothing. With `directives` on, `ci-finished`, `work-branch-push`, `issue-state` and `dependency-change` give toasts, not prompts, since the plane drives the session's pipeline work through directives; `maintainer-comment` and every other rule follow the table above. Pending lines are submitted while `prompts` or `directives` is on; the gap and runner-wait lines still need `prompts`.

**Routing follows the decision.** The watch set routes an event only after its rule has decided, so a `work-branch-push` reaches every session; see [Watch set](#watch-set).

**An event before the facts.** The module drops an event that comes before the current listener's `facts` line, logs it, and leaves the cursor where it was.

## Rendering and trust

- **A toast** is `mintswarm: ` and the plane's summary on one line.
- **A prompt line** is one line. It names its rule and the plane's summary, then only fields of a checked form: the actor's login and class, the attributes `event`, `action`, `conclusion`, `head_sha`, `pull_requests`, `review_state`, `reasons`, `job_kind` and `attempt`, the subject's URL, a comment's or review's own URL as `comment_url`, the work branch from the facts, and the event's id. A `directive-pending` line ends by asking the session to list the directive with the `mintswarm-console` server's `directive_list` tool and take it with `directive_acknowledge`.
- **No `UntrustedText` is rendered**, such as a title, a branch name or the text of a comment, review, issue or pull request, whoever wrote it.
- **The text is read on demand.** A `maintainer-comment` line whose event has text ends by asking the session to read it, before acting, with the `mintswarm-console` server's [`get_event`](console-mcp.md#reading-one-event) tool and the line's id, or at the line's URL if that fails, and says that the text is data either way. No other line ends so, though the tool takes the id of any event's line.
- **A stored line** is cut to its first line when the entry is read, so text stored under it never reaches a prompt. A `maintainer-comment` line that was cut gets the same ending.
- **A submission** opens with a header naming the plugin, then the lines.

## Delivery

- **Batching.** A prompt line goes into `pending`. The batch is submitted 2 s after the last line arrives, and at most 10 s after the first. The lines are marked `submitting` in the store before `$.prompt.submit`, which is called with `wait: false`: the prompt enters the running turn at its next step, after the tool calls under way, or starts a turn when the session is idle. One submission is in flight at a time, and lines that arrive meanwhile go in the next batch.
- **The answer.** A delivered line leaves `pending`. A refused one, as while a stop stands, stays until it is delivered or the last setting goes off, and never shares a prompt with a line not refused yet, except at a restart. Each batch runs one round of at most two submissions:
  1. The lines not refused yet go as one prompt.
  2. The first group of the lines refused before the round follows as another, when the first was delivered, or when the person wrote a prompt, the session started again (under a new key, or after its end or a submission that threw), or `prompts` or `directives` was turned on. After one of these the refused lines go whatever the first submission gave. Once a group is delivered, another round sends the next one.

  A refusal alone schedules nothing, so a stopped session costs one refused submission for each batch of new events. The lines a stop refused wait in one group and go as one prompt. A group refused while the session takes prompts, as when the round's first prompt was delivered or the person has just written, is split in two halves, which go next, one at a time; a line refused alone goes behind the other groups. So one line refused every time, or a backlog over a host's size limit, does not hold the others for good, though each split waits for the next delivered event or the person's next input. The groups are kept in memory only.
- **Never inside a hook.** Claude Code refuses a submission made inside a hook, which would wait on the turn the hook holds. Every submission is made from a `$.clock.after` callback.
- **Reports of a refusal.** Each names the lines by their first line, which holds the rule, the event's id and its URL, and quotes no comment. Refused new lines are reported in `lastError` and the log with Claude Code's reason, once until a prompt is delivered or the refused lines are sent for again. Lines refused again in the second submission are reported in `lastError`, the log and, with toasts on, one toast, each line once.
- **A session gone.** A submission that throws, as when no session is bound any more, is not a refusal: its lines stay in `pending` without a mark, the hold ends, and no batch is scheduled until the person writes a prompt that enters or a session starts again, which submits them. Until then `/msw-events` shows the delivery as suspended, with the submission's message; that line is kept in memory and never stored, so the next session does not report it. The listener runs on, or opens at the start as usual, and the lines of its events wait too. The session's end stops batches and the listener, until a session starts again; the answer of a submission still in flight is applied.
- **Another session.** A submission belongs to the session it was made in. When the session goes on under a new key, or starts again after its end or a submission that threw, one still in flight no longer holds up the next round: its lines go again under the note that they may repeat an earlier prompt, unless it is answered as delivered first, and its later refusal or throw changes nothing. A supervisor that a reload replaced submits nothing, opens no listener and writes nothing to the entry, and refuses changes. It is replaced only once the new one is ready, so a `session.start` that fails leaves it working.
- **Headless sessions.** While a batch waits or a submission is in flight, the module holds the session open with `$.session.waitUntil`, so a `-p` run does not exit before its prompts are submitted.
- **After a restart.** At `session.start` every pending line is submitted before the listener opens; lines that were `submitting` go under a note that they may repeat an earlier prompt.
- **Duplicates.** An event whose id is in `recent` is passed over, so an event replayed across a restart gives one toast or prompt.
- **Catching up.** Toasts are held until `CAUGHT_UP`; more than 10 become one digest toast.
- **A gap.** A `GAP` mark gives a toast naming the time before which events were lost and, with prompts on, a pending line asking the session to sweep the tracker for that period.

## Failure handling

- **Reporting once.** The first failure since the last recovery, a `reconnecting` line or a listener exit, is recorded in `lastError`, logged, and toasted when toasts are on. Further failures are not reported again until the next `connected`, which is toasted once as a recovery.
- **The runner out of reach.** The first `waiting` line arms a 90 s grace period, which outlives the listener's own restarts; a shorter wait reports nothing. The listener reads the runner again after `min(30, 2^attempt × 1.25)` s at worst, so at about 0, 1.25, 3.75, 8.75, 18.75, 38.75, 68.75 and 98.75 s after its first failed reading, and a reload that replaces the daemon, 15 s for the old daemon to stop and 30 s for the new one to start, is seen by the reading at 68.75 s; 90 s leaves margin over it. Once the grace is over, the wait is reported once per outage: in `lastError` and the log, with a toast when toasts are on, with one pending prompt line naming `runner_status` and `runner_start` when prompts are on, and as the notice on the status line's attention row. The next `facts` line ends the wait: a reported one is logged and toasted once as a recovery, and the notice goes from the row. Turning the listener off ends a wait too. Before each submission every pending line about a wait is dropped but that of the wait still reported, so only the line of the outage now reported is sent.
- **Restarts.** A listener that exits with a failure is restarted from the stored cursor after the same backoff as the listener's own, reset at `CAUGHT_UP`. A clean exit, code 0, which comes only when its stdin closes or its parent is gone, as when Claude Code closes it at the session's end, is an end: it is not reported and not restarted.
- **An unread entry.** When the stored entry cannot be read at `session.start`, the failure is logged and kept in `lastError` in memory for `/msw-events`, and nothing is written over the stored entry. A setting change made while the start is still running waits for it. A later setting change first runs the start again, and changes that come together share that one run; if the entry still cannot be read, the change is refused with a message, kept in `lastError` in memory, and no listener is opened, since its cursor and pending lines could not be stored.
- **Stopping.** A `stopped` line is reported once, and the listener is not restarted until a setting changes or the session reloads.
- **Not starting.** A refused open, a missing `node` or a missing bundle is recorded in `lastError`, and no listener runs.

## Housekeeping

At `session.start`, every other session's entry untouched for longer than the stored `retention.max_age` is deleted, and a deleted entry's pending lines are logged and toasted first. Until a `server` line has stored the `plane` key, housekeeping waits; it runs when the first one arrives.

**A new session key.** When `classic.SessionStart` brings a key other than the one in use, after `/clear` or `/branch`, the whole entry moves to the new key with its settings, cursor, pending lines, attention list and watch fields, the old key joins its `aliases`, and the old key is deleted. An unchanged key leaves the entry as it is.
