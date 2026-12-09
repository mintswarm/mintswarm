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
  StartEvent,
  SubmitAnswer,
  Timer,
  ToolAnswer,
  WatchEventJson,
} from "../hooks/api";

/** Lets every queued promise callback run. */
export async function flush(): Promise<void> {
  for (let round = 0; round < 10; round += 1) {
    await new Promise<void>((resolve) => {
      setImmediate(resolve);
    });
  }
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
  readonly store = new Map<string, unknown>();
  /** Every call by name, in order. */
  readonly calls: string[] = [];
  readonly toasts: string[] = [];
  readonly logs: string[] = [];
  readonly submissions: string[] = [];
  readonly children: FakeChild[] = [];
  readonly held: Promise<void>[] = [];
  /** The paths `exists` was asked about. */
  readonly checked: string[] = [];
  /** Answers `project_facts`; a function is asked on each call. */
  facts: ToolAnswer | (() => ToolAnswer) = {
    ok: true,
    text: JSON.stringify({
      repositories: [{ repo_key: "main", owner_name: "example/project", work_branch: "trunk" }],
    }),
  };
  runner: ToolAnswer = { ok: false, error: "the runner daemon is not running" };
  /** The answers `submit` gives, in turn; once used up, every submission is delivered. */
  readonly answers: SubmitAnswer[] = [];
  versionText = "2.1.340";
  bundle = true;
  openError: Error | undefined;
  /** A host member that throws a TypeError, as on a Claude Code that lacks the call. */
  missing: keyof Host | undefined;
  /** Called on each open; the default gives a plain fake child. */
  onOpen: (argv: readonly string[]) => FakeChild = (argv) => new FakeChild(argv);
  private timers: FakeTimer[] = [];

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
    return Promise.resolve(this.bundle);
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

  callTool(tool: "project_facts" | "runner_status"): Promise<ToolAnswer> {
    this.use("callTool");
    this.calls.push(`callTool:${tool}`);
    if (tool === "runner_status") {
      return Promise.resolve(this.runner);
    }
    return Promise.resolve(typeof this.facts === "function" ? this.facts() : this.facts);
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
    return Promise.resolve(this.answers.shift() ?? { delivered: true });
  }

  hold(work: Promise<void>): void {
    this.calls.push("hold");
    this.held.push(work);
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
  command(e: Omit<CommandEvent, "command">): Promise<{ text: string }>;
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
  readonly servers: string[] = [];
  readonly registered: string[] = [];
  private readonly handles = new Map<string, Child>();

  constructor(host: FakeHost = new FakeHost()) {
    this.host = host;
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
      mcp: {
        call: async ({ server, tool }) => {
          this.servers.push(server);
          const answer = await host.callTool(tool as "project_facts" | "runner_status");
          return answer.ok
            ? { content: [{ type: "text", text: answer.text }] }
            : { content: [{ type: "text", text: answer.error }], isError: true };
        },
      },
      command: {
        register: ({ name }) => {
          if (this.registerError !== undefined) {
            return Promise.reject(this.registerError);
          }
          this.registered.push(name);
          return Promise.resolve();
        },
      },
      prompt: {
        submit: async ({ text }) => {
          const answer = await host.submit(text);
          return "dropped" in answer ? { drop: answer.dropped } : { ok: true };
        },
      },
      ui: {
        toast: (text) => {
          host.toast(text);
        },
        log: (text) => {
          host.log(text);
        },
      },
      clock: { after: (ms, callback) => host.after(ms, callback) },
    };
  }

  /** Registers `register`'s hooks against this engine. */
  hooks(register: (on: On) => void): Hooks {
    const found = new Map<string, unknown>();
    const on = ((event: string, second: unknown, third?: unknown) => {
      found.set(event, third ?? second);
    }) as On;
    register(on);
    const pass = (e: unknown): Promise<unknown> => Promise.resolve(e);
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
      start: (e) => call("session.start", e),
      classicStart: () => call("classic.SessionStart", {}),
      end: async (e) => {
        await call("session.end", e);
        await call("classic.SessionEnd", e);
      },
      command: async (e) => {
        const hook = found.get("command.run") as (
          engine: Engine,
          event: CommandEvent,
        ) => Promise<{ text: string }>;
        const answer = await hook(this.engine(), { command: "msw-events", ...e });
        await flush();
        return answer;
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
}

/** A `github.webhook` event in the listener's JSON form. */
export function webhook(spec: EventSpec): WatchEventJson {
  const attributes: Record<string, string> = { event: spec.event, ...spec.attributes };
  if (spec.action !== undefined) {
    attributes["action"] = spec.action;
  }
  const detail: Record<string, { text: string }> = {};
  for (const [key, text] of Object.entries(spec.detail ?? {})) {
    detail[key] = { text };
  }
  return {
    id: spec.id ?? "0190a5e8-0000-7000-8000-000000000001",
    cursor: spec.cursor ?? "epoch.1",
    kind: spec.kind ?? "github.webhook",
    subject: {
      repository: spec.repository ?? "example/project",
      itemKind: "ITEM_KIND_ISSUE",
      number: "7",
      url: `https://github.com/${spec.repository ?? "example/project"}/issues/7`,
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
      `${spec.login ?? "maintainer"} ${spec.event} ${spec.action ?? ""} on ${spec.repository ?? "example/project"}#7`.trim(),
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
