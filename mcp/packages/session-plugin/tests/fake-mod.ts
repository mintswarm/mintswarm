// A fake mod host for the session module's tests: a manual clock, an in-memory store, fake
// listener children and recorded calls, plus a fake `$` over the same state for the wiring.
import type {
  Child,
  Chunk,
  CommandEvent,
  EndEvent,
  Engine,
  Host,
  ListenerLine,
  On,
  ProcessHandle,
  PromptEvent,
  RenderEvent,
  RenderNode,
  StartEvent,
  StatusLineEvent,
  SubmitAnswer,
  Timer,
  ToolRunAnswer,
  ToolSpec,
  WatchEventJson,
} from "../hooks/api";

/** The runner line the fake listener writes first by default. */
export const RUNNER_LINE = {
  runner: { runnerVersion: "0.9.0-test", planeConnection: "PLANE_CONNECTION_STATE_CONNECTED" },
} as const satisfies ListenerLine;

/** The facts line the fake listener writes after the runner line by default. */
export const FACTS_LINE = {
  facts: { repositories: [{ repoKey: "main", ownerName: "example/project", workBranch: "trunk" }] },
} as const satisfies ListenerLine;

/** Lets every queued promise callback run. */
export async function flush(): Promise<void> {
  for (let round = 0; round < 10; round += 1) {
    await new Promise<void>((resolve) => {
      setImmediate(resolve);
    });
  }
}

/** Runs a supervisor's start work, whose pending lines are submitted from a timer. */
export async function begin(supervisor: { begin(): Promise<void> }, host: FakeHost): Promise<void> {
  const begun = supervisor.begin();
  await host.advance(0);
  await begun;
}

/** A listener child whose chunks the test writes. */
export class FakeChild implements Child {
  readonly argv: readonly string[];
  closed = false;
  private readonly chunks: Chunk[] = [];
  private waiting: ((chunk: Chunk) => void) | undefined;

  constructor(argv: readonly string[]) {
    this.argv = argv;
  }

  /** Writes one listener line on stdout. */
  line(line: ListenerLine): void {
    this.push({ kind: "stdout", text: `${JSON.stringify(line)}\n` });
  }

  /** Writes raw stdout text, which may hold part of a line. */
  stdout(text: string): void {
    this.push({ kind: "stdout", text });
  }

  /** Ends the child with `code`. */
  exit(code?: number): void {
    this.push(code === undefined ? { kind: "end" } : { kind: "end", code });
  }

  push(chunk: Chunk): void {
    const waiting = this.waiting;
    if (waiting !== undefined) {
      this.waiting = undefined;
      waiting(chunk);
    } else {
      this.chunks.push(chunk);
    }
  }

  read(): Promise<Chunk> {
    const next = this.chunks.shift();
    if (next !== undefined) {
      return Promise.resolve(next);
    }
    return new Promise((resolve) => {
      this.waiting = resolve;
    });
  }

  close(): Promise<void> {
    this.closed = true;
    this.exit(0);
    return Promise.resolve();
  }
}

interface FakeTimer {
  readonly at: number;
  readonly callback: () => void;
  cancelled: boolean;
}

/** The fake host's recorded state and its knobs. */
export class FakeHost implements Host {
  time = 1_800_000_000_000;
  readonly store: Map<string, unknown>;
  /** Every call by name, in order. */
  readonly calls: string[] = [];
  readonly toasts: string[] = [];
  readonly logs: string[] = [];
  readonly submissions: string[] = [];
  readonly children: FakeChild[] = [];
  readonly held: Promise<void>[] = [];
  /** How many times the pane and the status line were asked to draw again. */
  redraws = 0;
  /** The paths `exists` was asked about. */
  readonly checked: string[] = [];
  /**
   * The lines each new fake child writes before any the test writes, as the listener does once
   * it has read the runner: by default a runner line and a facts line.
   */
  opening: ListenerLine[] = [RUNNER_LINE, FACTS_LINE];
  /** The answers `submit` gives, in turn; once used up, every submission is delivered. */
  readonly answers: SubmitAnswer[] = [];
  /** Why a prompt is refused, by its text, once `answers` is used up; nothing delivers it. */
  refusal: (text: string) => string | undefined = () => undefined;
  versionText = "2.1.349";
  bundle = true;
  /** Whether a path exists, path by path; when unset, `bundle` answers for every path. */
  existsAt: ((path: string) => boolean) | undefined;
  openError: Error | undefined;
  /** A host member that throws a TypeError, as on a Claude Code that lacks the call. */
  missing: keyof Host | undefined;
  /** Called on each open; the default gives a fake child that writes the opening lines. */
  onOpen: (argv: readonly string[]) => FakeChild = (argv) => {
    const child = new FakeChild(argv);
    for (const line of this.opening) {
      child.line(line);
    }
    return child;
  };
  private timers: FakeTimer[] = [];

  /** A host over `store`, which another host may share as two sessions share `$.store`. */
  constructor(store = new Map<string, unknown>()) {
    this.store = store;
  }

  private use(name: keyof Host): void {
    this.calls.push(name);
    if (this.missing === name) {
      throw new TypeError(`$.${name} is not a function`);
    }
  }

  now(): number {
    return this.time;
  }

  after(ms: number, callback: () => void): Timer {
    this.use("after");
    const timer: FakeTimer = { at: this.time + ms, callback, cancelled: false };
    this.timers.push(timer);
    return {
      cancel: () => {
        timer.cancelled = true;
      },
    };
  }

  /** The delays of the timers still armed, from now. */
  armed(): number[] {
    return this.timers.filter((timer) => !timer.cancelled).map((timer) => timer.at - this.time);
  }

  /** Moves the clock on by `ms`, firing every timer that falls due, in order. */
  async advance(ms: number): Promise<void> {
    const until = this.time + ms;
    for (;;) {
      await flush();
      const due = this.timers
        .filter((timer) => !timer.cancelled && timer.at <= until)
        .sort((a, b) => a.at - b.at)[0];
      if (due === undefined) {
        break;
      }
      due.cancelled = true;
      this.time = Math.max(this.time, due.at);
      due.callback();
    }
    this.time = until;
    await flush();
  }

  version(): Promise<string> {
    this.use("version");
    return Promise.resolve(this.versionText);
  }

  storeGet(key: string): Promise<unknown> {
    this.use("storeGet");
    return Promise.resolve(structuredClone(this.store.get(key)));
  }

  storeSet(key: string, value: unknown): Promise<void> {
    this.use("storeSet");
    this.store.set(key, structuredClone(value));
    return Promise.resolve();
  }

  storeDelete(key: string): Promise<void> {
    this.use("storeDelete");
    this.store.delete(key);
    return Promise.resolve();
  }

  storeKeys(): Promise<readonly string[]> {
    this.use("storeKeys");
    return Promise.resolve([...this.store.keys()]);
  }

  exists(path: string): Promise<boolean> {
    this.use("exists");
    this.checked.push(path);
    return Promise.resolve(this.existsAt?.(path) ?? this.bundle);
  }

  open(argv: readonly string[]): Promise<Child> {
    this.use("open");
    if (this.openError !== undefined) {
      return Promise.reject(this.openError);
    }
    const child = this.onOpen(argv);
    this.children.push(child);
    return Promise.resolve(child);
  }

  toast(text: string): void {
    this.use("toast");
    this.toasts.push(text);
  }

  log(text: string): void {
    this.calls.push("log");
    this.logs.push(text);
  }

  submit(text: string): Promise<SubmitAnswer> {
    this.use("submit");
    this.submissions.push(text);
    const refused = this.refusal(text);
    return Promise.resolve(
      this.answers.shift() ?? (refused === undefined ? { delivered: true } : { dropped: refused }),
    );
  }

  hold(work: Promise<void>): void {
    this.calls.push("hold");
    this.held.push(work);
  }

  redraw(): Promise<void> {
    this.calls.push("redraw");
    this.redraws += 1;
    return Promise.resolve();
  }

  /** The last child opened. */
  child(): FakeChild {
    const child = this.children.at(-1);
    if (child === undefined) {
      throw new Error("no child was opened");
    }
    return child;
  }
}

/** The hooks a module registered, by event. */
export interface Hooks {
  start(e: StartEvent): Promise<void>;
  classicStart(): Promise<void>;
  end(e: EndEvent): Promise<void>;
  /** Runs the `prompt.submit` hook, whose `next` answers `entered`; the hook's own answer. */
  prompt(e: PromptEvent, entered: unknown): Promise<unknown>;
  /** Runs a command's hook: `/msw-events` unless `name` says otherwise. */
  command(e: Omit<CommandEvent, "command">, name?: string): Promise<{ text: string }>;
  /** Runs the `tool.run` hook on the tool's full name `name`, with `input` as its arguments. */
  tool(name: string, input: Record<string, unknown>): Promise<ToolRunAnswer>;
  /** Runs the `ui.render` hook on the pane `requestId`. */
  render(e: RenderEvent): Promise<RenderNode>;
  /**
   * Runs the `ui.render` hook on the StatusLine site, with `props` over defaults: no command
   * output, five rows, 120 columns and the flags false. Its `next` answers `STATUS_MARKER`.
   */
  statusLine(props?: Partial<StatusLineEvent["props"]>): Promise<StatusLineCall>;
}

/** The node the fake engine's StatusLine `next` answers, its own drawing of the line. */
export const STATUS_MARKER: RenderNode = Object.freeze({ type: "engine status line" });

/** What a StatusLine hook call gives: its answer, and the event its `next` received. */
export interface StatusLineCall {
  readonly tree: RenderNode;
  readonly seen: StatusLineEvent | undefined;
}

/** A plain element, as the fake `$.ui.resolve` builds them. */
export interface FakeElement {
  readonly type: string;
  readonly props: Record<string, unknown>;
}

/** The fake element constructors: each answers its type and props as plain data. */
function fakeElements(): Record<
  "Box" | "Text" | "Link" | "Button",
  (props: object) => FakeElement
> {
  const of =
    (type: string) =>
    (props: object): FakeElement => ({ type, props: { ...props } });
  return { Box: of("Box"), Text: of("Text"), Link: of("Link"), Button: of("Button") };
}

/** A fake `$` over a fake host, with the calls the wiring makes recorded. */
export class FakeEngine {
  readonly host: FakeHost;
  readonly env = new Map<string, string>();
  sessionId = "session-a";
  pluginName = "mintswarm-session-check";
  manifest: string | undefined = JSON.stringify({
    userConfig: { plane_watch_url: { default: "http://127.0.0.1:9999" } },
  });
  registerError: Error | undefined;
  /** The one command whose registration is refused, when set; `registerError` refuses them all. */
  refusedCommand: string | undefined;
  /** The commands registered, by name. */
  readonly registered: string[] = [];
  /** The commands `$.command.run` was asked to run, in order. */
  readonly ran: { command: string; args?: string }[] = [];
  /** What `$.command.run` answers; by default the command runs and shows nothing. */
  runAnswer: () => Promise<{ readonly text?: string }> = () => Promise.resolve({});
  /** The tools registered, by their specs. */
  readonly tools: ToolSpec[] = [];
  toolError: Error | undefined;
  /** The full name a tool registration answers; by default `mcp__mintswarm-session__<name>`. */
  toolName: (name: string) => string = (name) => `mcp__mintswarm-session__${name}`;
  /** The panes opened, by id, in order. */
  readonly opened: string[] = [];
  /** What `ui.invalidate` throws, when set. */
  invalidateError: Error | undefined;
  /** The texts `ui.status` was called with, in order; `undefined` clears the pin. */
  readonly statuses: (string | undefined)[] = [];
  /** What `ui.status` throws, when set. */
  statusError: Error | undefined;
  /** What `ui.open` answers; by default the pane is placed. */
  openAnswer: () => Promise<unknown> = () => Promise.resolve({ isPlaced: true });
  /** Every `$.prompt.submit` request, as it was made, in order. */
  readonly requests: { readonly text: string; readonly wait?: boolean }[] = [];
  /** For each request, whether one of the module's hooks had not returned yet when it was made. */
  readonly madeInHook: boolean[] = [];
  /** What the `next` of a passing hook waits for, as for another plugin's hook. */
  passing: Promise<void> = Promise.resolve();
  /** How many of the module's hooks have not returned yet. */
  private hooksOpen = 0;
  private readonly handles = new Map<string, Child>();
  /** The running turn's waiting submissions: those for its next step, and those for its end. */
  private turn: { readonly step: (() => void)[]; readonly end: (() => void)[] } | undefined;

  constructor(host: FakeHost = new FakeHost()) {
    this.host = host;
  }

  /** Whether a turn is running. */
  get isInTurn(): boolean {
    return this.turn !== undefined;
  }

  /** Starts a turn: until it ends, a submission waits for a step or for the end. */
  startTurn(): void {
    this.turn = { step: [], end: [] };
  }

  /** The running turn's next step: every `wait: false` submission made so far enters. */
  async step(): Promise<void> {
    const entering = this.turn?.step.splice(0) ?? [];
    for (const enter of entering) {
      enter();
    }
    await flush();
  }

  /** Ends the running turn: every submission still waiting enters. */
  async endTurn(): Promise<void> {
    const turn = this.turn;
    this.turn = undefined;
    for (const enter of [...(turn?.step ?? []), ...(turn?.end ?? [])]) {
      enter();
    }
    await flush();
  }

  /** The `$` the module's hooks are given. */
  engine(): Engine {
    const host = this.host;
    return {
      plugin: { name: this.pluginName, root: "/plugin" },
      session: {
        id: () => Promise.resolve(this.sessionId),
        repo: () => Promise.resolve({ root: "/repo" }),
        root: () => Promise.resolve("/repo"),
        version: async () => ({ version: await host.version() }),
        waitUntil: (work) => {
          host.hold(work.then(() => undefined));
        },
      },
      env: { get: (name) => Promise.resolve(this.env.get(name)) },
      settings: { read: () => Promise.resolve(undefined) },
      store: {
        get: (key) => host.storeGet(key),
        set: (key, value) => host.storeSet(key, value),
        delete: (key) => host.storeDelete(key),
        keys: () => host.storeKeys(),
      },
      fs: {
        read: () =>
          this.manifest === undefined
            ? Promise.reject(new Error("no such file"))
            : Promise.resolve(this.manifest),
        stat: async (path) => {
          if (!(await host.exists(path))) {
            throw new Error("no such file");
          }
          return { kind: "file" };
        },
      },
      process: {
        open: async ({ argv }): Promise<ProcessHandle> => {
          const child = await host.open(argv);
          const token = `t${String(this.handles.size)}`;
          this.handles.set(token, child);
          return { pid: this.handles.size, token };
        },
        read: async (handle) => {
          const chunk = await this.handles.get(handle.token)?.read();
          if (chunk === undefined || chunk.kind === "end") {
            return chunk?.code === undefined ? null : { stream: "exit", code: chunk.code };
          }
          return { stream: chunk.kind, text: chunk.text };
        },
        close: (handle) => this.handles.get(handle.token)?.close() ?? Promise.resolve(),
      },
      command: {
        register: ({ name }) => {
          if (this.registerError !== undefined) {
            return Promise.reject(this.registerError);
          }
          if (this.refusedCommand === name) {
            return Promise.reject(new Error(`a command named ${name} is already registered`));
          }
          this.registered.push(name);
          return Promise.resolve();
        },
        run: (request) => {
          this.ran.push({ ...request });
          return this.runAnswer();
        },
      },
      tool: {
        register: (spec) => {
          if (this.toolError !== undefined) {
            return Promise.reject(this.toolError);
          }
          this.tools.push(spec);
          return Promise.resolve({ tool: this.toolName(spec.name) });
        },
      },
      prompt: {
        submit: async (request) => {
          const asked: { readonly text: string; readonly wait?: boolean } = { ...request };
          this.requests.push(asked);
          this.madeInHook.push(this.hooksOpen > 0);
          const turn = this.turn;
          if (turn !== undefined) {
            await new Promise<void>((resolve) => {
              (asked.wait === false ? turn.step : turn.end).push(resolve);
            });
          }
          const answer = await host.submit(asked.text);
          return "dropped" in answer ? { drop: answer.dropped } : { ok: true };
        },
      },
      ui: {
        status: (text) => {
          if (this.statusError !== undefined) {
            throw this.statusError;
          }
          this.statuses.push(text);
        },
        toast: (text) => {
          host.toast(text);
        },
        log: (text) => {
          host.log(text);
        },
        open: ({ id }) => {
          this.opened.push(id);
          return this.openAnswer();
        },
        invalidate: () => {
          if (this.invalidateError !== undefined) {
            throw this.invalidateError;
          }
          return host.redraw();
        },
        resolve: () => fakeElements(),
      },
      clock: { after: (ms, callback) => host.after(ms, callback) },
    };
  }

  /** Registers `register`'s hooks against this engine. */
  hooks(register: (on: On) => void): Hooks {
    // Keyed by event and matcher, so hooks on one event with different matchers coexist.
    const found = new Map<string, unknown>();
    const keyOf = (event: string, matcher?: unknown): string =>
      matcher === undefined ? event : `${event} ${JSON.stringify(matcher)}`;
    const on = ((event: string, second: unknown, third?: unknown) => {
      const hook = (third ?? second) as (...args: unknown[]) => Promise<unknown>;
      const counted = async (...args: unknown[]): Promise<unknown> => {
        this.hooksOpen += 1;
        try {
          return await hook(...args);
        } finally {
          this.hooksOpen -= 1;
        }
      };
      found.set(third === undefined ? keyOf(event) : keyOf(event, second), counted);
    }) as On;
    register(on);
    const pass = async (e: unknown): Promise<unknown> => {
      await this.passing;
      return e;
    };
    type Passing = (
      engine: Engine,
      e: unknown,
      next: (e: unknown) => Promise<unknown>,
    ) => Promise<unknown>;
    const call = async (event: string, e: unknown): Promise<void> => {
      await (found.get(event) as Passing)(this.engine(), e, pass);
      await flush();
    };
    return {
      start: async (e) => {
        await call("session.start", e);
        await this.host.advance(0);
      },
      classicStart: () => call("classic.SessionStart", {}),
      end: async (e) => {
        await call("session.end", e);
        await call("classic.SessionEnd", e);
      },
      prompt: (e, entered) =>
        (found.get("prompt.submit") as Passing)(this.engine(), e, () => Promise.resolve(entered)),
      command: async (e, name = "msw-events") => {
        const hook = found.get(keyOf("command.run", { command: name })) as (
          engine: Engine,
          event: CommandEvent,
        ) => Promise<{ text: string }>;
        const answer = await hook(this.engine(), { command: name, ...e });
        await flush();
        return answer;
      },
      tool: async (name, input) => {
        const hook = found.get(keyOf("tool.run", { tool: name })) as (
          engine: Engine,
          event: unknown,
        ) => Promise<ToolRunAnswer>;
        const answer = await hook(this.engine(), { ...input, tool: name });
        await flush();
        return answer;
      },
      render: async (e) => {
        const hook = found.get(
          keyOf("ui.render", { component: e.component, requestId: e.requestId }),
        ) as (engine: Engine, event: RenderEvent) => Promise<RenderNode>;
        return hook(this.engine(), e);
      },
      statusLine: async (props = {}) => {
        const hook = found.get(keyOf("ui.render", { component: "StatusLine" })) as (
          engine: Engine,
          event: StatusLineEvent,
          next: (e: StatusLineEvent) => Promise<RenderNode>,
        ) => Promise<RenderNode>;
        let seen: StatusLineEvent | undefined;
        const e: StatusLineEvent = {
          component: "StatusLine",
          requestId: "site:status-line",
          props: {
            text: null,
            isManaged: false,
            isWorking: false,
            maxRows: 5,
            columns: 120,
            ...props,
          },
        };
        const tree = await hook(this.engine(), e, (received) => {
          seen = received;
          return Promise.resolve(STATUS_MARKER);
        });
        return { tree, seen };
      },
    };
  }
}

/** What a test event is built from. */
export interface EventSpec {
  readonly id?: string;
  readonly cursor?: string;
  readonly event: string;
  readonly action?: string;
  readonly actorClass?: string;
  readonly login?: string;
  readonly repository?: string;
  readonly attributes?: Record<string, string>;
  readonly detail?: Record<string, string>;
  readonly body?: string;
  readonly title?: string;
  readonly kind?: string;
  /** The subject's number; 7 by default, 0 for none. */
  readonly number?: number;
  /** A check suite's head branch, put in `detail.head_branch`. */
  readonly headBranch?: string;
  /** A check suite's pull requests, put in the `pull_requests` attribute. */
  readonly pullRequests?: readonly number[];
  /** Whether the subject is a pull request rather than an issue. */
  readonly pull?: boolean;
}

/** A `github.webhook` event in the listener's JSON form. */
export function webhook(spec: EventSpec): WatchEventJson {
  const attributes: Record<string, string> = { event: spec.event, ...spec.attributes };
  if (spec.action !== undefined) {
    attributes["action"] = spec.action;
  }
  if (spec.pullRequests !== undefined) {
    attributes["pull_requests"] = spec.pullRequests.join(",");
  }
  const detail: Record<string, { text: string }> = {};
  for (const [key, text] of Object.entries(spec.detail ?? {})) {
    detail[key] = { text };
  }
  if (spec.headBranch !== undefined) {
    detail["head_branch"] = { text: spec.headBranch };
  }
  const number = String(spec.number ?? 7);
  return {
    id: spec.id ?? "0190a5e8-0000-7000-8000-000000000001",
    cursor: spec.cursor ?? "epoch.1",
    kind: spec.kind ?? "github.webhook",
    subject: {
      repository: spec.repository ?? "example/project",
      itemKind: spec.pull === true ? "ITEM_KIND_PULL_REQUEST" : "ITEM_KIND_ISSUE",
      number,
      url: `https://github.com/${spec.repository ?? "example/project"}/${spec.pull === true ? "pull" : "issues"}/${number}`,
      title: { text: spec.title ?? "A title" },
    },
    actor: {
      login: spec.login ?? "maintainer",
      ...(spec.actorClass === undefined
        ? {}
        : { class: spec.actorClass as "ACTOR_CLASS_MAINTAINER" }),
    },
    attributes,
    summary:
      `${spec.login ?? "maintainer"} ${spec.event} ${spec.action ?? ""} on ${spec.repository ?? "example/project"}#${number}`.trim(),
    githubWebhook: {
      event: spec.event,
      ...(spec.action === undefined ? {} : { action: spec.action }),
      ...(spec.body === undefined ? {} : { body: { text: spec.body } }),
      detail,
    },
  };
}

/** A maintainer's new issue comment. */
export function maintainerComment(overrides: Partial<EventSpec> = {}): WatchEventJson {
  return webhook({
    event: "issue_comment",
    action: "created",
    actorClass: "ACTOR_CLASS_MAINTAINER",
    body: "Please look at this.",
    ...overrides,
  });
}

/**
 * The plane's `plane.directive_pending` event for an offered implement job on issue 7, shaped as
 * `crates/core/src/watch/directive_pending.rs` builds it.
 */
export function directivePending(fields: Partial<WatchEventJson> = {}): WatchEventJson {
  return {
    id: "0190a5e8-0000-7000-8000-00000000000d",
    cursor: "epoch.13",
    kind: "plane.directive_pending",
    subject: {
      repository: "example/project",
      itemKind: "ITEM_KIND_ISSUE",
      number: "7",
      url: "https://github.com/example/project/issues/7",
      jobId: "42",
    },
    actor: { type: "ACTOR_TYPE_PLANE", class: "ACTOR_CLASS_PLANE" },
    attributes: { job_kind: "JOB_KIND_IMPLEMENT", attempt: "2" },
    summary: "plane.directive_pending example/project#7 JOB_KIND_IMPLEMENT attempt 2",
    directivePending: {},
    ...fields,
  };
}

/** The plane's `plane.item_changed` event on issue 7, shaped as `crates/core/src/watch/item_events.rs` builds it. */
export function itemChanged(fields: Partial<WatchEventJson> = {}): WatchEventJson {
  return {
    id: "0190a5e8-0000-7000-8000-00000000000e",
    cursor: "epoch.14",
    kind: "plane.item_changed",
    subject: { repository: "example/project", itemKind: "ITEM_KIND_ISSUE", number: "7" },
    actor: { type: "ACTOR_TYPE_PLANE", class: "ACTOR_CLASS_PLANE" },
    summary: "plane.item_changed example/project#7",
    planeItemChanged: {},
    ...fields,
  };
}

/**
 * The plane's `plane.pull_changed` event on pull request 12, linked to issue 7, shaped as
 * `crates/core/src/watch/item_events.rs` builds it.
 */
export function pullChanged(fields: Partial<WatchEventJson> = {}): WatchEventJson {
  return {
    id: "0190a5e8-0000-7000-8000-00000000000f",
    cursor: "epoch.15",
    kind: "plane.pull_changed",
    subject: { repository: "example/project", itemKind: "ITEM_KIND_PULL_REQUEST", number: "12" },
    actor: { type: "ACTOR_TYPE_PLANE", class: "ACTOR_CLASS_PLANE" },
    summary: "plane.pull_changed example/project#12",
    planePullChanged: { item: { repository: "example/project", number: "7" } },
    ...fields,
  };
}

/** The row every `plane.job_changed` test event comes from. */
const JOB_ROW = {
  jobId: "42",
  itemSeq: "0193a1b2-0000-7000-8000-000000000004",
  logKind: "priority_changed",
} as const;

/**
 * The plane's `plane.job_changed` event for implement job 42 on issue 7, shaped as
 * `crates/core/src/watch/job_changed.rs` builds it.
 */
export function jobChanged(fields: Partial<WatchEventJson> = {}): WatchEventJson {
  return {
    id: "0190a5e8-0000-7000-8000-000000000010",
    cursor: "epoch.16",
    kind: "plane.job_changed",
    subject: {
      repository: "example/project",
      itemKind: "ITEM_KIND_ISSUE",
      number: "7",
      url: "https://github.com/example/project/issues/7",
      jobId: "42",
    },
    actor: { type: "ACTOR_TYPE_PLANE", class: "ACTOR_CLASS_PLANE" },
    attributes: { job_kind: "JOB_KIND_IMPLEMENT", log_kind: "priority_changed" },
    summary: "plane.job_changed example/project#7 JOB_KIND_IMPLEMENT priority_changed",
    planeJobChanged: JOB_ROW,
    ...fields,
  };
}

/** A `plane.job_changed` event for a sweep job, whose subject names the job and no work item. */
export function keylessJobChanged(fields: Partial<WatchEventJson> = {}): WatchEventJson {
  return jobChanged({
    id: "0190a5e8-0000-7000-8000-000000000011",
    cursor: "epoch.17",
    subject: { itemKind: "ITEM_KIND_NONE", jobId: "42" },
    attributes: { job_kind: "JOB_KIND_SWEEP", log_kind: "priority_changed" },
    summary: "plane.job_changed 42 JOB_KIND_SWEEP priority_changed",
    ...fields,
  });
}
