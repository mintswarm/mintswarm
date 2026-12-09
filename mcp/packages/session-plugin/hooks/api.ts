// The types the session module shares: the listener's lines, the project facts, the store entry
// and the host the core runs against. Types only, so Claude Code's type stripping erases the
// whole file; the generated `*Json` types come in through `import type` for the same reason.
import type {
  GetServerInfoResponseJson,
  MarkJson,
  WatchEventJson,
} from "@gen/mintswarm/watch/v1/watch_pb";

export type { GetServerInfoResponseJson, MarkJson, WatchEventJson };

/** One JSON line the session listener writes on its stdout. */
export type ListenerLine =
  | { readonly server: GetServerInfoResponseJson }
  | { readonly event: WatchEventJson }
  | { readonly mark: MarkJson }
  | { readonly status: "connected" }
  | { readonly status: "reconnecting"; readonly code?: string; readonly message: string }
  | { readonly status: "stopped"; readonly code: string; readonly message: string };

/** One repository of the project, as `project_facts` answers it. */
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
  /** How many submissions holding the line were refused. */
  readonly refused?: number;
}

/** The session's entry in `$.store`, under `session/<key>`. */
export interface Entry {
  /** Whether toasts are on; absent when never set for this session. */
  readonly toasts?: boolean;
  /** Whether prompts are on; absent when never set for this session. */
  readonly prompts?: boolean;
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

/** What the answer to one `$.mcp.call` came to: its text, or a failure line. */
export type ToolAnswer =
  { readonly ok: true; readonly text: string } | { readonly ok: false; readonly error: string };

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
  callTool(tool: "project_facts" | "runner_status"): Promise<ToolAnswer>;
  toast(text: string): void;
  log(text: string): void;
  submit(text: string): Promise<SubmitAnswer>;
  /** Keeps a headless session from exiting before `work` settles. */
  hold(work: Promise<void>): void;
}

/** The handle `$.process.open` answers. */
export interface ProcessHandle {
  readonly pid: number;
  readonly token: string;
}

/**
 * The members of Claude Code's `$` the module calls, as the live check on 2.1.340 found them.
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
  readonly mcp: { call(request: { server: string; tool: string }): Promise<unknown> };
  readonly command: {
    register(request: {
      name: string;
      description: string;
      argumentHint?: string;
    }): Promise<unknown>;
  };
  readonly prompt: { submit(request: { text: string }): Promise<unknown> };
  readonly ui: { toast(text: string): unknown; log(text: string): unknown };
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

/** A `command.run` event. */
export interface CommandEvent {
  readonly command: string;
  readonly args: string;
  readonly origin?: unknown;
}

/** A hook that passes the event on. */
export type Hook<E> = ($: Engine, e: E, next: (e: E) => Promise<unknown>) => Promise<unknown>;

/** How a module registers its hooks. */
export interface On {
  (event: "session.start", hook: Hook<StartEvent>): void;
  (event: "classic.SessionStart", hook: Hook<unknown>): void;
  (event: "session.end" | "classic.SessionEnd", hook: Hook<EndEvent>): void;
  (
    event: "command.run",
    matcher: { command: string },
    hook: ($: Engine, e: CommandEvent) => Promise<{ text: string }>,
  ): void;
}
