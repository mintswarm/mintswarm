// The types the session module shares: the listener's lines, the project facts, the store entry
// and the host the core runs against. Types only, so Claude Code's type stripping erases the
// whole file; the generated `*Json` types come in through `import type` for the same reason.
import type {
  ProjectFactsResponseJson,
  StatusResponseJson,
} from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import type {
  GetServerInfoResponseJson,
  MarkJson,
  WatchEventJson,
} from "@gen/mintswarm/watch/v1/watch_pb";

export type {
  GetServerInfoResponseJson,
  MarkJson,
  ProjectFactsResponseJson,
  StatusResponseJson,
  WatchEventJson,
};

/** One JSON line the session listener writes on its stdout. */
export type ListenerLine =
  | { readonly runner: StatusResponseJson }
  | { readonly facts: ProjectFactsResponseJson }
  | { readonly holders: readonly HolderRecord[] }
  | { readonly server: GetServerInfoResponseJson }
  | { readonly event: WatchEventJson }
  | { readonly mark: MarkJson }
  | { readonly status: "connected" }
  | { readonly status: "waiting"; readonly message: string }
  | { readonly status: "reconnecting"; readonly code?: string; readonly message: string }
  | { readonly status: "stopped"; readonly code: string; readonly message: string };

/** One repository of the project, as the listener's `facts` line gives it. */
export interface Repository {
  /** `owner/name`. */
  readonly ownerName: string;
  /** The branch the factory integrates into. */
  readonly workBranch: string;
}

/** The project facts the rules read: each repository with its work branch. */
export interface ProjectFacts {
  readonly repositories: readonly Repository[];
}

/** One line waiting to be submitted to the agent. */
export interface PendingLine {
  /** The event's id, or a made-up id for a note such as a sweep request. */
  readonly id: string;
  /** The rendered line. */
  readonly text: string;
  /** Set while a submission holding the line is in flight. */
  readonly submitting?: boolean;
}

/** One item on the session's attention list: something waiting on the maintainer. */
export interface AttentionItem {
  /** The item's full URL, which keys it on the list. */
  readonly url: string;
  /** What is asked of the maintainer, in one line, such as `plan approval`. */
  readonly why: string;
  /** When it was added, in milliseconds since the epoch. */
  readonly at: number;
}

/** One holder record, as the listener's `holders` line gives it: the session holding a job. */
export interface HolderRecord {
  readonly session: string;
  /** `owner/name`. */
  readonly repository: string;
  readonly issue: number;
  readonly branch: string;
}

/** One item the session added to its watch set by hand. */
export interface WatchItem {
  /** The GitHub issue's or pull request's URL, as it was added. */
  readonly url: string;
  /** When it was added, in milliseconds since the epoch. */
  readonly at: number;
}

/** A pull request learnt from a completed check suite on one of the session's held branches. */
export interface LearntPull {
  /** `owner/name`. */
  readonly repository: string;
  /** The held branch the check suite ran on. */
  readonly branch: string;
  readonly number: number;
}

/** The session's entry in `$.store`, under `session/<key>`. */
export interface Entry {
  /** Whether toasts are on; absent when never set for this session. */
  readonly toasts?: boolean;
  /** Whether prompts are on; absent when never set for this session. */
  readonly prompts?: boolean;
  /** Whether the session takes directives; absent when never set for this session. */
  readonly directives?: boolean;
  /** The last cursor handled; absent on a fresh opt-in, so the listener starts at the head. */
  readonly cursor?: string;
  /** When `cursor` was stored, in milliseconds since the epoch. */
  readonly cursor_at?: number;
  /** The prompt lines not delivered yet. */
  readonly pending: readonly PendingLine[];
  /** The ids of the last events handled, newest last. */
  readonly recent: readonly string[];
  /** The last failure, for `/msw-events`. */
  readonly lastError?: string;
  /** The session's attention list, newest last; absent when nothing was ever marked. */
  readonly attention?: readonly AttentionItem[];
  /** The items the session added to its watch set by hand, newest last. */
  readonly watch?: readonly WatchItem[];
  /** Every other id the session has used: the host id, `$.session.id()` and earlier keys. */
  readonly aliases?: readonly string[];
  /** The pull requests learnt from check suites on the session's held branches. */
  readonly learnt?: readonly LearntPull[];
  /** The liveness stamp: when the listener last gave an event or mark; absent once it stopped. */
  readonly live_at?: number;
  /** When the entry was last written, in milliseconds since the epoch. */
  readonly touched_at: number;
}

/** The shared `plane` key: the plane's retention, from the last `server` line. */
export interface PlaneRecord {
  /** `retention.max_age`, in milliseconds. */
  readonly max_age_ms: number;
  /** When it was stored, in milliseconds since the epoch. */
  readonly stored_at: number;
}

/** What a rule decides an event becomes, before the opt-ins apply. */
export type Outcome = "prompt" | "toast" | "nothing";

/** How the opt-ins deliver an outcome. */
export interface Delivery {
  readonly toast: boolean;
  readonly prompt: boolean;
}

/** One chunk the host read from the listener. */
export type Chunk =
  | { readonly kind: "stdout"; readonly text: string }
  | { readonly kind: "stderr"; readonly text: string }
  | { readonly kind: "end"; readonly code?: number };

/** A running listener, as the host opened it. */
export interface Child {
  /** The next chunk; an `end` chunk once the child is gone. */
  read(): Promise<Chunk>;
  /** Ends the child: its stdin is closed, so it exits. */
  close(): Promise<void>;
}

/** What `$.prompt.submit` answered: delivered, or refused with a reason. */
export type SubmitAnswer = { readonly delivered: true } | { readonly dropped: string };

/** A timer that has not fired yet. */
export interface Timer {
  cancel(): void;
}

/**
 * The calls of Claude Code's mod API the core uses, adapted by `session.ts`. Every member may
 * throw a `TypeError` when the running Claude Code lacks the call.
 */
export interface Host {
  now(): number;
  after(ms: number, callback: () => void): Timer;
  version(): Promise<string>;
  storeGet(key: string): Promise<unknown>;
  storeSet(key: string, value: unknown): Promise<void>;
  storeDelete(key: string): Promise<void>;
  storeKeys(): Promise<readonly string[]>;
  exists(path: string): Promise<boolean>;
  open(argv: readonly string[]): Promise<Child>;
  toast(text: string): void;
  log(text: string): void;
  submit(text: string): Promise<SubmitAnswer>;
  /** Keeps a headless session from exiting before `work` settles. */
  hold(work: Promise<void>): void;
  /** Draws the module's pane and status line again; rejects when the host refused. */
  redraw(): Promise<void>;
}

/** The handle `$.process.open` answers. */
export interface ProcessHandle {
  readonly pid: number;
  readonly token: string;
}

/** What a `$.tool.register` call declares. */
export interface ToolSpec {
  readonly name: string;
  readonly description: string;
  readonly inputSchema: Readonly<Record<string, unknown>>;
  readonly isDeferred: boolean;
}

/** What `ui.render` draws: the frozen plain data an element constructor answers. */
export type RenderNode = object;

/** What an element takes as its children. */
export type RenderChildren = RenderNode | string | readonly RenderChildren[];

/** An element constructor `$.ui.resolve(e)` hands out: props, children among them, to a node. */
export type ElementConstructor<P> = (
  props: P & { readonly children?: RenderChildren },
) => RenderNode;

/** The elements the attention pane draws with, as `$.ui.resolve(e)` hands them out. */
export interface Elements {
  readonly Box: ElementConstructor<{
    readonly flexDirection?: "row" | "column";
    readonly gap?: number;
    readonly flexGrow?: number;
    readonly flexShrink?: number;
  }>;
  readonly Text: ElementConstructor<{
    readonly dimColor?: boolean;
    readonly wrap?: "wrap" | "truncate";
  }>;
  readonly Link: ElementConstructor<{ readonly href: string }>;
  readonly Button: ElementConstructor<{
    readonly key?: string;
    readonly onPress: () => unknown;
  }>;
}

/**
 * The members of Claude Code's `$` the module calls, as the live checks up to 2.1.349 found them.
 * Claude Code supplies its own types for its `claude-code` module; they are not in this
 * repository, so the used surface is declared here.
 */
export interface Engine {
  readonly plugin: { readonly name: string; readonly root: string };
  readonly session: {
    id(): Promise<string>;
    repo(): Promise<{ readonly root: string } | null>;
    root(): Promise<string>;
    version(): Promise<{ readonly version: string }>;
    waitUntil(work: Promise<unknown>): unknown;
  };
  readonly env: { get(name: string): Promise<string | undefined> };
  readonly settings: { read(request: { key: string }): Promise<unknown> };
  readonly store: {
    get(key: string): Promise<unknown>;
    set(key: string, value: unknown): Promise<void>;
    delete(key: string): Promise<void>;
    keys(): Promise<readonly string[]>;
  };
  readonly fs: {
    read(path: string): Promise<string>;
    stat(path: string, options: { resolve: boolean }): Promise<{ readonly kind: string }>;
  };
  readonly process: {
    open(request: { argv: string[] }): Promise<ProcessHandle>;
    read(handle: ProcessHandle): Promise<unknown>;
    close(handle: ProcessHandle): Promise<unknown>;
  };
  readonly command: {
    register(request: {
      name: string;
      description: string;
      argumentHint?: string;
    }): Promise<unknown>;
    /** Runs a slash command as if the person typed it, built-in ones included. */
    run(request: { command: string; args?: string }): Promise<{ readonly text?: string }>;
  };
  readonly tool: { register(spec: ToolSpec): Promise<{ readonly tool: string }> };
  readonly prompt: {
    /**
     * Submits a prompt. With `wait: false` it enters the running turn at its next step, or starts
     * a turn when the session is idle, and the call resolves as it enters.
     */
    submit(request: { text: string; wait: false }): Promise<unknown>;
  };
  readonly ui: {
    /** Pins a status text; the module only ever clears it, passing `undefined`. */
    status(text: string | undefined): unknown;
    toast(text: string): unknown;
    log(text: string): unknown;
    open(pane: { id: string; title: string }): Promise<unknown>;
    invalidate(event: "ui.render"): unknown;
    resolve(e: RenderEvent | StatusLineEvent): Elements;
  };
  readonly clock: { after(ms: number, callback: () => void): Timer };
}

/** The `session.start` event. */
export interface StartEvent {
  readonly isInteractive?: boolean;
}

/** A `session.end` or `classic.SessionEnd` event. */
export interface EndEvent {
  readonly reason?: string;
}

/** A `prompt.submit` event: a prompt on its way into the session, from any source. */
export interface PromptEvent {
  readonly origin?: unknown;
}

/** A `command.run` event. */
export interface CommandEvent {
  readonly command: string;
  readonly args: string;
  readonly origin?: unknown;
}

/** A `tool.run` event: the tool's full name, its arguments beside it. */
export interface ToolRunEvent {
  readonly tool: string;
  readonly [argument: string]: unknown;
}

/** What a `tool.run` hook answers: the call's result, or its error. */
export type ToolRunAnswer = { readonly result: string } | { readonly deny: string };

/** A `ui.render` event. */
export interface RenderEvent {
  readonly component: string;
  readonly requestId: string;
}

/**
 * A `ui.render` event on the `StatusLine` site, the status line under the prompt, raised on the
 * terminal only; its props as Claude Code 2.1.336 declares them.
 */
export interface StatusLineEvent {
  readonly component: "StatusLine";
  readonly requestId: string;
  readonly props: {
    /** The `statusLine` command's output; null with no command or no output yet. */
    readonly text: string | null;
    /** Whether managed settings name the command, whose output is drawn above the site. */
    readonly isManaged: boolean;
    /** Whether a model turn is running. */
    readonly isWorking: boolean;
    /** The rows an answer is cut at: five at most, none where no row is to spare. */
    readonly maxRows: number;
    /** The columns of the footer's row. */
    readonly columns: number;
  };
}

/** A hook that passes the event on. */
export type Hook<E> = ($: Engine, e: E, next: (e: E) => Promise<unknown>) => Promise<unknown>;

/** How a module registers its hooks. */
export interface On {
  (event: "session.start", hook: Hook<StartEvent>): void;
  (event: "classic.SessionStart", hook: Hook<unknown>): void;
  (event: "session.end" | "classic.SessionEnd", hook: Hook<EndEvent>): void;
  (event: "prompt.submit", hook: Hook<PromptEvent>): void;
  (
    event: "command.run",
    matcher: { command: string },
    hook: ($: Engine, e: CommandEvent) => Promise<{ text: string }>,
  ): void;
  (
    event: "tool.run",
    matcher: { tool: string },
    hook: ($: Engine, e: ToolRunEvent) => Promise<ToolRunAnswer>,
  ): void;
  (
    event: "ui.render",
    matcher: { component: "Pane"; requestId: string },
    hook: ($: Engine, e: RenderEvent) => Promise<RenderNode>,
  ): void;
  (
    event: "ui.render",
    matcher: { component: "StatusLine" },
    hook: (
      $: Engine,
      e: StatusLineEvent,
      next: (e: StatusLineEvent) => Promise<RenderNode>,
    ) => Promise<RenderNode>,
  ): void;
}
