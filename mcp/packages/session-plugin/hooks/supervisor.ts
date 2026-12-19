// The session module's supervisor: it keeps one session's entry, opens the session listener when
// a setting is on, turns each of its lines into one store write, toasts and pending prompt lines,
// submits the pending lines in batches, and reports failures once. It reaches Claude Code only
// through the injected host, and the plane and the runner only through the listener's lines: the
// project facts come from its `facts` line, the runner's state from its `runner` line, and the
// holder records from its `holders` line. Each event is routed against the live peers' watch sets,
// read from the shared store at most every 15 s.
import type {
  AttentionItem,
  Child,
  Entry,
  HolderRecord,
  Host,
  ListenerLine,
  PendingLine,
  ProjectFacts,
  StatusResponseJson,
  SubmitAnswer,
} from "./api";
import {
  PLANE_KEY,
  SESSION_PREFIX,
  applyEnv,
  emptyEntry,
  handleEvent,
  handleMark,
  isOn,
  markItem,
  planeOf,
  readEntry,
  readPlane,
  setSetting,
  staleEntries,
  submits,
  unmarkItem,
  unwatchItem,
  watchItem,
  withoutLive,
  type LineState,
  type Setting,
} from "./entry";
import { PEERS_MS, heldBy, peerSets, peersHeld, pruneLearnt, urlKey, type Peer } from "./watch";
import type { StatusView } from "./attention";
import {
  TOAST_PREFIX,
  batchText,
  runnerBackToast,
  runnerWaitLine,
  runnerWaitToast,
} from "./render";

/** The oldest Claude Code the module runs on: `wait: false` from a timer was checked live on it. */
export const MIN_VERSION = "2.1.349";

/** How long the module waits for more prompt lines before it submits a batch. */
export const BATCH_MS = 2_000;

/** The longest a prompt line waits for a batch, however often more lines arrive. */
export const BATCH_CAP_MS = 10_000;

/**
 * How long the listener may wait for the runner before the session is told. The listener reads
 * the runner again after `min(30, 2^attempt × 1.25)` s at worst, so at about 0, 1.25, 3.75, 8.75,
 * 18.75, 38.75, 68.75 and 98.75 s after its first failed reading. A reload that replaces the
 * daemon, the old one stopping (15 s) and the new one starting (30 s), 45 s in all, is seen by the
 * reading at 68.75 s at the latest; 90 s leaves margin over that reading, so such a reload is never
 * reported.
 */
export const RUNNER_GRACE_MS = 90_000;

/** Why a replaced supervisor refuses a change. */
const RELOADING_NOW = "the session module is being reloaded; try again";

/** What the ids of the pending lines about a wait for the runner start with. */
const RUNNER_LINE_PREFIX = "runner-";

/** The listener's state, as `/msw-events` shows it. */
export type ListenerStatus =
  | "off"
  | "waiting for project facts"
  | "starting"
  | "connected"
  | "reconnecting"
  | "restarting"
  | "stopped"
  | "ended"
  | "not running";

/** What the supervisor is started with. */
export interface SupervisorOptions {
  readonly host: Host;
  /** The session's id; its entry is `session/<id>`. */
  readonly session: string;
  /** The other ids the session goes by, such as `$.session.id()` beside the host id. */
  readonly aliases?: readonly string[];
  /** Whether a person sees the session: headless sessions get no toasts. */
  readonly interactive: boolean;
  /** The session's checkout root, whose runner daemon the listener reads. */
  readonly root: string;
  /** The listener bundle, `build/mcp/session-plugin/listener.mjs` under the plugin or checkout root. */
  readonly listener: string;
  /** The plane's watch URL. */
  readonly plane: string;
  /** `MSW_SESSION_EVENTS`, read once at the start. */
  readonly env: string | undefined;
  /** A uniform random number in [0, 1), for the backoff's jitter. */
  readonly random?: () => number;
}

/**
 * The runner's state as the listener last wrote it: a `runner` line, or a `waiting` line with
 * the state of the `runner` line before it, when one came.
 */
export type RunnerState =
  | { readonly kind: "state"; readonly state: StatusResponseJson }
  | { readonly kind: "waiting"; readonly message: string; readonly state?: StatusResponseJson };

/** What `/msw-events` shows of the supervisor. */
export interface Report {
  readonly entry: Entry;
  readonly status: ListenerStatus;
  /** The cursor's age in milliseconds, when there is a cursor. */
  readonly cursorAgeMs?: number;
  /** The runner's state from the listener's last `runner` or `waiting` line, when one came. */
  readonly runner?: RunnerState;
  /** The age of that line in milliseconds, when one came. */
  readonly runnerAgeMs?: number;
  /** Why prompt delivery waits for the person's next prompt or the next session start, when a submission threw. */
  readonly suspended?: string;
  /** The issues of the jobs the holder records say this session holds. */
  readonly held: readonly number[];
  /** How many items the session watches by hand. */
  readonly watching: number;
}

/**
 * What a change to the attention list did: refused, with the message to answer, or made, with
 * whether the URL was listed before and how many items wait now.
 */
export type AttentionChange =
  { readonly refused: string } | { readonly listed: boolean; readonly count: number };

/** How one submission of a round went: `stopped` ends the round, a refusal names its lines. */
type Submission =
  | { readonly went: "nothing to send" | "delivered" | "stopped" }
  | { readonly went: "refused"; readonly lines: readonly PendingLine[]; readonly reason: string };

/** `line` without its `submitting` mark. */
function unmarked(line: PendingLine): PendingLine {
  return { id: line.id, text: line.text };
}

/**
 * The first line of each line's text, for a report: it holds the rule, the event's id and its URL,
 * and never a quoted comment.
 */
function named(lines: readonly PendingLine[]): string {
  return lines.map((line) => line.text.split("\n", 1)[0] ?? "").join("\n");
}

/** One round of submissions. */
interface Round {
  /** Set when the batch timer fires during the round, whose end then schedules one batch. */
  again: boolean;
}

/** Refused lines that are sent again together. */
interface RefusedGroup {
  readonly ids: readonly string[];
  /** Whether it was split off a group refused while the session took prompts; others may join it if not. */
  readonly split: boolean;
}

/** The delay before retry `attempt`: 1, 2, 4 seconds and so on, up to 30, with a quarter jitter. */
export function backoffMs(attempt: number, random: number): number {
  return Math.min(30, 2 ** attempt * (1 + random / 4)) * 1000;
}

/** Whether version `have` is at least `need`, both `major.minor.patch`. */
export function atLeast(have: string, need: string): boolean {
  const parse = (version: string): number[] =>
    (/^(\d+)\.(\d+)\.(\d+)/.exec(version) ?? []).slice(1).map((part) => Number.parseInt(part, 10));
  const a = parse(have);
  const b = parse(need);
  if (a.length !== 3 || b.length !== 3) {
    return false;
  }
  for (let index = 0; index < 3; index += 1) {
    const difference = (a[index] ?? 0) - (b[index] ?? 0);
    if (difference !== 0) {
      return difference > 0;
    }
  }
  return true;
}

/**
 * The project facts in a `facts` line's value, the runner's `ProjectFacts` answer in its JSON
 * form; a repository without its `owner/name` or its work branch is left out.
 */
export function parseFacts(value: unknown): ProjectFacts {
  const repositories = (value as { repositories?: unknown } | null)?.repositories;
  const read = [];
  for (const item of Array.isArray(repositories) ? (repositories as unknown[]) : []) {
    const { ownerName, workBranch } = (item ?? {}) as Record<string, unknown>;
    if (typeof ownerName === "string" && typeof workBranch === "string") {
      read.push({ ownerName, workBranch });
    }
  }
  return { repositories: read };
}

/** The holder records in a `holders` line's value; a malformed record is left out. */
export function parseHolders(value: unknown): HolderRecord[] {
  const records: HolderRecord[] = [];
  for (const item of Array.isArray(value) ? (value as unknown[]) : []) {
    const { session, repository, issue, branch } = (item ?? {}) as Record<string, unknown>;
    if (
      typeof session === "string" &&
      typeof repository === "string" &&
      typeof issue === "number" &&
      typeof branch === "string"
    ) {
      records.push({ session, repository, issue, branch });
    }
  }
  return records;
}

/** The job branch of a job worktree root, `<main>/.mintswarm/worktrees/mintswarm-<issue>-<slug>`. */
export function jobBranchOf(root: string): string | undefined {
  const match = /\/\.mintswarm\/worktrees\/mintswarm-([^/]+)\/?$/.exec(root);
  return match === null ? undefined : `mintswarm/${match[1] ?? ""}`;
}

/** `entry` with `ids` among its aliases. */
function withAliases(entry: Entry, ids: readonly string[]): Entry {
  const aliases = [...new Set([...(entry.aliases ?? []), ...ids.filter((id) => id !== "")])];
  return aliases.length === (entry.aliases ?? []).length ? entry : { ...entry, aliases };
}

/** A failure's message, for `lastError` and the log. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Whether `error` says Claude Code lacks a call: reaching for a missing member throws a TypeError. */
function isMissingCall(error: unknown): boolean {
  return error instanceof TypeError;
}

/** The lines `chunk` completes, after `carry`; the incomplete rest is the new carry. */
export function splitLines(carry: string, chunk: string): { lines: string[]; carry: string } {
  const parts = `${carry}${chunk}`.split("\n");
  const rest = parts.pop() ?? "";
  return { lines: parts.filter((line) => line.trim() !== ""), carry: rest };
}

/** One session's supervisor. */
export class Supervisor {
  private host: Host;
  private readonly options: SupervisorOptions;
  private readonly random: () => number;
  private key: string;
  private entry: Entry;
  private status: ListenerStatus = "off";
  private child: Child | undefined;
  /** The facts from the current child's `facts` line; its events wait for them. */
  private facts: ProjectFacts | undefined;
  private runner: { readonly state: RunnerState; readonly at: number } | undefined;
  /** The holder records from the listener's last `holders` line. */
  private holders: readonly HolderRecord[] = [];
  /** The peers' entries, as last read from the store, and when. */
  private peers: { readonly at: number; readonly list: readonly Peer[] } | undefined;
  /** Whether a holder record naming another session for this session's own worktree was reported. */
  private holderMissReported = false;
  private line: LineState;
  /** Bumped whenever the listener stops, so the loops of an older child end. */
  private generation = 0;
  private attempt = 0;
  private retry: { cancel(): void } | undefined;
  private batch: { cancel(): void } | undefined;
  private batchSince: number | undefined;
  /** Ends the hold on a headless exit that a waiting batch keeps. */
  private release: (() => void) | undefined;
  /**
   * The running round of submissions. A round that is no longer this one was made in an earlier
   * session, or by a supervisor since replaced.
   */
  private running: Round | undefined;
  /**
   * The lines refused since the module started, in the groups they are sent again in, the next one
   * first; kept in memory only. They go apart from the lines not refused yet, so they never hold
   * one up.
   */
  private refused: readonly RefusedGroup[] = [];
  /** The ids of the refused lines already named in a report of a repeated refusal. */
  private readonly reported = new Set<string>();
  /** Whether the next round sends the refused lines whatever happens to the new ones. */
  private sendRefused = false;
  /** Whether the session was just seen taking prompts, so a refusal is the refused group's own. */
  private takesPrompts = false;
  /** Whether a refusal was reported since the last delivery or the last `resend`. */
  private refusalReported = false;
  /** Set until the `session.start` hook has returned: nothing is submitted inside it. */
  private inStartHook = false;
  /**
   * Set when the session ended other than by `/clear`, until the next `classic.SessionStart`:
   * nothing is submitted and no listener opens.
   */
  private ended = false;
  /**
   * Set for good when a new supervisor took the session over, with its stored entry: this one
   * stays ended and stores nothing more.
   */
  private replaced = false;
  /**
   * The message of a submission that threw: nothing is submitted until the person's next prompt or
   * the next session start, while the listener goes on. It is kept in memory, never stored, so the
   * next session does not report it.
   */
  private suspended: string | undefined;
  /** Whether the stored entry was read; until it is, nothing is written over it. */
  private loaded = false;
  /**
   * The `session.start` work while it runs, which a setting change waits for before it reads
   * `loaded`, and which opens the listener itself.
   */
  private starting: Promise<void> | undefined;
  /** A start run again after an unread entry, shared by the setting changes that wait on it. */
  private retrying: Promise<void> | undefined;
  /**
   * Why this Claude Code cannot run the listener, from the version check or a missing call at
   * the start; while it is set, a setting change is stored but opens no listener.
   */
  private shortfall: string | undefined;
  private failing = false;
  /**
   * The listener's wait for the runner, from its first `waiting` line to the next `facts` line:
   * the runner's last message, the grace timer, whether the wait was reported, and the id of the
   * pending line that reported it. It outlives the listener's own restarts, apart from `failing`,
   * which covers reconnects and exits only.
   */
  private runnerWait:
    | { message: string; readonly timer: { cancel(): void }; reported: boolean; line?: string }
    | undefined;
  private stopReported = false;
  private housekeepingWaits = false;
  /** The ids of lines that were in flight when the session last stopped. */
  private readonly resubmit = new Set<string>();
  private writes: Promise<void> = Promise.resolve();

  constructor(options: SupervisorOptions) {
    this.options = options;
    this.host = options.host;
    this.random = options.random ?? Math.random;
    this.key = `${SESSION_PREFIX}${options.session}`;
    this.entry = emptyEntry(options.host.now());
    this.line = { entry: this.entry, catchingUp: true, held: [] };
  }

  /** The session's store key. */
  get storeKey(): string {
    return this.key;
  }

  /**
   * The `session.start` work: the version check, the stored entry with `MSW_SESSION_EVENTS`
   * where nothing is stored, housekeeping, pending lines submitted first, then the listener.
   * A setting change made meanwhile waits for it. Claude Code refuses a submission made inside a
   * hook, so the pending lines wait until `returned` says the `session.start` hook has returned.
   */
  begin(returned: Promise<void> = Promise.resolve()): Promise<void> {
    this.inStartHook = true;
    void returned.then(() => {
      this.inStartHook = false;
      // The start submits its own lines; these came after it was done, while the hook still ran.
      if (this.starting === undefined && this.entry.pending.length > 0) {
        this.scheduleBatch();
      }
    });
    const starting = this.run(returned).finally(() => {
      this.starting = undefined;
      void this.ensureListener();
    });
    this.starting = starting;
    return starting;
  }

  /**
   * One run of the start work, after which the listener opens. Without `returned` it runs again inside a command or tool hook,
   * which waits for it, so the pending lines are left to the batch timer.
   */
  private async run(returned?: Promise<void>): Promise<void> {
    this.shortfall = undefined;
    this.status = "off";
    try {
      const stored = readEntry(await this.host.storeGet(this.key), this.host.now());
      this.loaded = true;
      this.entry = withAliases(applyEnv(stored ?? emptyEntry(this.host.now()), this.options.env), [
        this.options.session,
        ...(this.options.aliases ?? []),
      ]);
      // Before anything below can stop the start: the lines are submitted even then.
      for (const line of this.entry.pending) {
        if (line.submitting === true) {
          this.resubmit.add(line.id);
        }
      }
      const version = await this.host.version();
      if (!atLeast(version, MIN_VERSION)) {
        this.shortfall = `Claude Code ${version} is older than ${MIN_VERSION}, which the session module needs`;
        this.record(this.shortfall);
        this.status = "not running";
        return;
      }
      await this.housekeeping();
    } catch (error) {
      if (isMissingCall(error)) {
        this.shortfall = `this Claude Code lacks a call the session module uses: ${messageOf(error)}`;
      }
      this.record(this.shortfall ?? `the session module could not start: ${messageOf(error)}`);
      this.status = "not running";
      return;
    }
    this.persist();
    if (submits(this.entry) && this.entry.pending.length > 0) {
      if (returned === undefined) {
        this.resend();
      } else {
        await returned;
        await new Promise<void>((handed) => {
          this.host.after(0, () => {
            void this.deliver().finally(handed);
          });
        });
      }
    }
  }

  /** Points the supervisor at the host of the latest hook. */
  rebind(host: Host): void {
    this.host = host;
  }

  /** Records a failure the wiring met, such as a refused command registration. */
  note(message: string): void {
    this.record(message);
  }

  /** What `/msw-events` shows. */
  report(): Report {
    const at = this.entry.cursor_at;
    const runner = this.runner;
    return {
      entry: this.entry,
      status: this.status,
      ...(this.entry.cursor !== undefined && at !== undefined
        ? { cursorAgeMs: this.host.now() - at }
        : {}),
      ...(runner === undefined
        ? {}
        : { runner: runner.state, runnerAgeMs: this.host.now() - runner.at }),
      ...(this.suspended === undefined ? {} : { suspended: this.suspended }),
      held: heldBy(this.ids(), this.holders).map((record) => record.issue),
      watching: (this.entry.watch ?? []).length,
    };
  }

  /** Every id the session goes by: its store key's id and its aliases. */
  private ids(): string[] {
    return [...new Set([this.key.slice(SESSION_PREFIX.length), ...(this.entry.aliases ?? [])])];
  }

  /**
   * Changes one setting, starting the listener at the head or stopping it as the change says.
   * When the stored entry was never read, the start is tried again first; if the entry still
   * cannot be read, the change is refused, since neither it nor the listener's cursor and pending
   * lines could be stored, and the refusal is returned and kept in the in-memory `lastError`.
   * When this Claude Code cannot run the listener, the setting is stored, no listener opens and
   * the shortfall is returned. The change waits for the `session.start` work first, so the entry
   * that work reads never lands over it.
   */
  async set(setting: Setting, on: boolean): Promise<string | undefined> {
    await this.starting;
    if (this.replaced) {
      return `mintswarm: ${setting} ${on ? "on" : "off"} was not made: ${RELOADING_NOW}`;
    }
    if (!this.loaded && !(await this.retryStart())) {
      const message = `the session's stored entry cannot be read, so ${setting} ${on ? "on" : "off"} was not made: ${this.entry.lastError ?? "unknown failure"}`;
      this.record(message);
      return `mintswarm: ${message}`;
    }
    const change = setSetting(this.entry, setting, on, this.host.now());
    this.entry = change.entry;
    this.line = { ...this.line, entry: this.entry };
    if (this.shortfall !== undefined) {
      this.persist();
      await this.writes;
      return `mintswarm: ${setting} ${on ? "on" : "off"} was stored, but no listener runs in this session: ${this.shortfall}`;
    }
    if (change.stop) {
      this.refused = [];
      this.reported.clear();
      this.stopListener();
      this.status = "off";
    }
    this.persist();
    await this.writes;
    if (change.start) {
      this.stopListener();
      await this.startListener();
    } else if (
      (setting === "prompts" || setting === "directives") &&
      on &&
      this.entry.pending.length > 0
    ) {
      this.resend();
    }
    return undefined;
  }

  /** Whether the session's stored entry has been read, so `items()` holds the stored list. */
  get isLoaded(): boolean {
    return this.loaded;
  }

  /**
   * Draws the attention pane and the status line again, both of which read `items()` and
   * `statusView()`; a refused redraw is recorded in `lastError`.
   */
  redraw(): void {
    let drawn: Promise<void>;
    try {
      drawn = this.host.redraw();
    } catch (error) {
      drawn = Promise.reject(error instanceof Error ? error : new Error(String(error)));
    }
    drawn.catch((error: unknown) => {
      this.record(`the attention pane could not be drawn again: ${messageOf(error)}`);
    });
  }

  /**
   * What the status line's attention row shows: the waiting items and whether a wait for the
   * runner is reported; nothing once the session ended other than by `/clear`.
   */
  statusView(): StatusView {
    if (this.ended) {
      return { items: [], waitingForRunner: false };
    }
    return { items: this.items(), waitingForRunner: this.runnerWait?.reported === true };
  }

  /** The session's attention list, newest last. */
  items(): readonly AttentionItem[] {
    return this.entry.attention ?? [];
  }

  /** Adds `url` to the attention list, or replaces its item when it is listed. */
  async mark(url: string, why: string): Promise<AttentionChange> {
    return this.changeList(
      "attention",
      `${url} was not added`,
      (entry, now) => markItem(entry, { url, why, at: now }, now),
      (item) => item.url === url,
    );
  }

  /** Removes `url` from the attention list; a URL not listed changes nothing and stores nothing. */
  async unmark(url: string): Promise<AttentionChange> {
    return this.changeList(
      "attention",
      `${url} was not removed`,
      (entry, now) => unmarkItem(entry, url, now),
      (item) => item.url === url,
    );
  }

  /** Adds `url`'s issue or pull request to the hand-watched items, or replaces its item. */
  async watch(url: string): Promise<AttentionChange> {
    return this.changeList(
      "watch",
      `${url} was not watched`,
      (entry, now) => watchItem(entry, { url, at: now }, now),
      (item) => urlKey(item.url) === urlKey(url),
    );
  }

  /** Removes `url`'s issue or pull request from the hand-watched items; derived items stay. */
  async unwatch(url: string): Promise<AttentionChange> {
    return this.changeList(
      "watch",
      `${url} was not unwatched`,
      (entry, now) => unwatchItem(entry, url, now),
      (item) => urlKey(item.url) === urlKey(url),
    );
  }

  /**
   * One change to the attention list or the hand-watched items. It waits for the `session.start`
   * work, and when the stored entry was never read it runs the start again; if the entry still
   * cannot be read, the change is refused and recorded, as a setting change is. Otherwise the
   * entry is stored, in order behind earlier writes, and an attention change draws the pane again.
   */
  private async changeList(
    field: "attention" | "watch",
    refusal: string,
    change: (entry: Entry, now: number) => Entry,
    matches: (item: { readonly url: string }) => boolean,
  ): Promise<AttentionChange> {
    await this.starting;
    if (this.replaced) {
      return { refused: `mintswarm: ${refusal}: ${RELOADING_NOW}` };
    }
    if (!this.loaded && !(await this.retryStart())) {
      const message = `the session's stored entry cannot be read, so ${refusal}: ${this.entry.lastError ?? "unknown failure"}`;
      this.record(message);
      return { refused: `mintswarm: ${message}` };
    }
    const count = (): number => (this.entry[field] ?? []).length;
    const listed = (this.entry[field] ?? []).some(matches);
    const next = change(this.entry, this.host.now());
    if (next[field] === this.entry[field]) {
      return { listed, count: count() };
    }
    this.entry = next;
    this.line = { ...this.line, entry: this.entry };
    this.persist();
    await this.writes;
    if (field === "attention") {
      this.redraw();
    }
    return { listed, count: count() };
  }

  /**
   * Runs the start again after the stored entry could not be read; true once it was read. A run
   * that reads it draws the pane again, which showed the list as not read yet.
   * Changes that come while a run is going wait for that run rather than starting another.
   */
  private async retryStart(): Promise<boolean> {
    this.retrying ??= this.run().finally(() => {
      this.retrying = undefined;
      void this.ensureListener();
    });
    const wasLoaded = this.loaded;
    await this.retrying;
    if (!wasLoaded && this.loaded) {
      this.redraw();
    }
    return this.loaded;
  }

  /**
   * The session ended. After `/clear` the session goes on under a new key, so the listener
   * stays; on any other end its stdin is closed and it exits.
   */
  end(reason: string | undefined): void {
    if (reason === "clear") {
      return;
    }
    this.ended = true;
    this.stopListener();
    this.persist();
    this.status = "off";
    this.redraw();
  }

  /**
   * A new supervisor takes the session over: this one ends with its last write, and does nothing
   * more, whatever hook still reaches it, since the stored entry is the new one's.
   */
  replace(): void {
    this.end("reload");
    this.replaced = true;
    this.running = undefined;
  }

  /**
   * The person wrote a prompt, which lifts a stop: the refused lines are sent again. The prompt
   * entered, so it also ends a suspension, and the lines that waited for it are sent. It only arms
   * the batch timer, and does nothing unless a line was refused, may be by the round running, or
   * waits with no batch armed.
   */
  personWrote(): void {
    if (!this.ended) {
      this.suspended = undefined;
    }
    if (
      this.running !== undefined ||
      this.refusedGroups().length > 0 ||
      (this.entry.pending.length > 0 && this.batch === undefined)
    ) {
      this.takesPrompts = true;
      this.resend();
    }
  }

  /**
   * A `classic.SessionStart`: when the session's key changed, its entry moves to the new key
   * with everything in it; then the pending lines are submitted, those refused before too when the
   * key changed or the session had ended or was suspended, and the listener runs again if a setting
   * is on and it is not running, unless the `session.start` work still runs, which opens it.
   */
  async rekey(session: string, aliases: readonly string[] = []): Promise<void> {
    if (this.replaced) {
      return;
    }
    const fresh =
      this.ended || this.suspended !== undefined || `${SESSION_PREFIX}${session}` !== this.key;
    if (fresh) {
      this.abandon();
    }
    this.ended = false;
    this.suspended = undefined;
    const next = `${SESSION_PREFIX}${session}`;
    if (next !== this.key && !this.loaded) {
      this.key = next;
    } else if (next !== this.key) {
      const from = this.key;
      this.key = next;
      // The aliases move with the entry: a job held under an earlier key stays held.
      const ids = [from.slice(SESSION_PREFIX.length), session, ...aliases];
      this.entry = { ...withAliases(this.entry, ids), touched_at: this.host.now() };
      this.line = { ...this.line, entry: this.entry };
      this.writes = this.writes
        .then(async () => {
          await this.host.storeSet(next, this.entry);
          await this.host.storeDelete(from);
        })
        .catch((error: unknown) => {
          this.host.log(`could not move the session's entry from ${from}: ${messageOf(error)}`);
        });
      await this.writes;
    }
    if (submits(this.entry) && this.entry.pending.length > 0) {
      if (fresh) {
        this.resend();
      } else {
        this.scheduleBatch();
      }
    }
    if (this.starting === undefined) {
      await this.ensureListener();
    }
  }

  /**
   * Opens the listener when a setting is on and none runs, is about to restart or is known not to
   * run until a setting changes.
   */
  private async ensureListener(): Promise<void> {
    if (
      isOn(this.entry) &&
      this.child === undefined &&
      this.retry === undefined &&
      this.status !== "stopped" &&
      this.status !== "not running"
    ) {
      await this.startListener();
    }
  }

  /** Waits for every store write made so far. */
  async settled(): Promise<void> {
    await this.writes;
  }

  /** Records `message` in `lastError` and the log. */
  private record(message: string): void {
    this.entry = { ...this.entry, lastError: message, touched_at: this.host.now() };
    this.line = { ...this.line, entry: this.entry };
    this.host.log(message);
    this.persist();
  }

  /** Shows a toast when a person sees the session and toasts are on. */
  private toast(text: string): void {
    if (this.options.interactive && this.entry.toasts === true) {
      this.host.toast(text);
    }
  }

  /**
   * Writes the entry, in order behind every earlier write; never before the stored one was read,
   * nor after a new supervisor took it over.
   */
  private persist(): void {
    if (!this.loaded || this.replaced) {
      return;
    }
    const key = this.key;
    const entry = this.entry;
    this.writes = this.writes
      .then(() => this.host.storeSet(key, entry))
      .catch((error: unknown) => {
        this.host.log(`could not store the session's entry: ${messageOf(error)}`);
      });
  }

  /**
   * Deletes the session entries untouched for longer than the plane's retention age, reporting
   * a deleted entry's pending lines first. With no `plane` stored yet, it waits for a `server` line.
   */
  private async housekeeping(): Promise<void> {
    const plane = readPlane(await this.host.storeGet(PLANE_KEY));
    if (plane === undefined) {
      this.housekeepingWaits = true;
      return;
    }
    this.housekeepingWaits = false;
    const values = new Map<string, unknown>();
    for (const key of await this.host.storeKeys()) {
      if (key.startsWith(SESSION_PREFIX) && key !== this.key) {
        values.set(key, await this.host.storeGet(key));
      }
    }
    for (const stale of staleEntries(values, this.key, plane, this.host.now())) {
      if (stale.pending.length > 0) {
        const message = `an expired session entry (${stale.key}) had ${String(stale.pending.length)} undelivered prompt lines; they were not delivered`;
        this.host.log(`${message}:\n${stale.pending.map((line) => line.text).join("\n")}`);
        this.toast(`${TOAST_PREFIX}${message}`);
      }
      await this.host.storeDelete(stale.key);
    }
  }

  /**
   * Opens the listener on the checkout root, after the stored cursor when there is one. The
   * listener reads the project facts from the runner itself; its events wait for its `facts` line.
   * An ended session opens none; `rekey` does once the session starts again.
   */
  private async startListener(): Promise<void> {
    if (this.ended) {
      return;
    }
    this.closeChild();
    this.stopReported = false;
    this.facts = undefined;
    const generation = this.generation;
    this.status = "waiting for project facts";
    try {
      const found = await this.host.exists(this.options.listener);
      if (generation !== this.generation) {
        return;
      }
      if (!found) {
        this.record(
          `no listener runs: its bundle ${this.options.listener} is missing; build the mcp workspace`,
        );
        this.status = "not running";
        return;
      }
      const argv = [
        "node",
        this.options.listener,
        "--root",
        this.options.root,
        "--plane",
        this.options.plane,
      ];
      if (this.entry.cursor !== undefined) {
        argv.push("--after", this.entry.cursor);
      }
      const child = await this.host.open(argv);
      if (generation !== this.generation) {
        void child.close();
        return;
      }
      this.child = child;
      this.line = { entry: this.entry, catchingUp: true, held: [] };
      void this.pump(child, generation);
    } catch (error) {
      if (generation !== this.generation) {
        return;
      }
      this.record(`no listener runs: it could not be opened (${messageOf(error)})`);
      this.status = "not running";
    }
  }

  /** Closes the child and cancels a pending restart; the loops of the old child end. */
  private closeChild(): void {
    this.generation += 1;
    this.retry?.cancel();
    this.retry = undefined;
    const child = this.child;
    this.child = undefined;
    if (child !== undefined) {
      void child.close().catch((error: unknown) => {
        this.host.log(`could not close the listener: ${messageOf(error)}`);
      });
    }
  }

  /**
   * Stops the listener outright: the child, the restart and the batch timer; reports start over.
   * The liveness stamp is dropped, so peers stop counting this session's watch set.
   */
  private stopListener(): void {
    this.entry = withoutLive(this.entry);
    this.line = { ...this.line, entry: this.entry };
    this.closeChild();
    this.endRunnerWait(false);
    this.batch?.cancel();
    this.batch = undefined;
    this.batchSince = undefined;
    this.unhold();
    this.attempt = 0;
    this.failing = false;
    this.stopReported = false;
  }

  /** Restarts the listener after the backoff, unless it was stopped meanwhile. */
  private scheduleRetry(generation: number): void {
    const delay = backoffMs(this.attempt, this.random());
    this.attempt += 1;
    this.retry = this.host.after(delay, () => {
      this.retry = undefined;
      if (generation === this.generation) {
        void this.startListener();
      }
    });
  }

  /**
   * The grace period of a wait for the runner is over: the wait is reported once, in `lastError`,
   * the log, a toast, a pending prompt line with prompts on, and the status line.
   */
  private reportRunnerWait(): void {
    const wait = this.runnerWait;
    if (wait === undefined || wait.reported) {
      return;
    }
    wait.reported = true;
    this.record(
      `no events are delivered: the listener has not reached the runner for ${String(RUNNER_GRACE_MS / 1000)} s (${wait.message})`,
    );
    this.toast(runnerWaitToast(wait.message));
    if (this.entry.prompts === true) {
      const now = this.host.now();
      const pending = {
        id: `${RUNNER_LINE_PREFIX}${String(now)}`,
        text: runnerWaitLine(wait.message, RUNNER_GRACE_MS),
      };
      wait.line = pending.id;
      this.entry = { ...this.entry, pending: [...this.entry.pending, pending], touched_at: now };
      this.line = { ...this.line, entry: this.entry };
      this.persist();
      this.scheduleBatch();
    }
    this.redraw();
  }

  /**
   * Ends a wait for the runner: its timer is cancelled, and a reported wait has its notice taken
   * off the status line; with `recovered`, as at a `facts` line, the recovery is also logged and toasted once.
   */
  private endRunnerWait(recovered: boolean): void {
    const wait = this.runnerWait;
    if (wait === undefined) {
      return;
    }
    this.runnerWait = undefined;
    wait.timer.cancel();
    if (!wait.reported) {
      return;
    }
    if (recovered) {
      this.host.log("the listener reaches the runner again");
      this.toast(runnerBackToast());
    }
    this.redraw();
  }

  /** Records the first failure since the last recovery: `lastError`, the log and a toast. */
  private fail(message: string): void {
    if (this.failing) {
      return;
    }
    this.failing = true;
    this.record(message);
    this.toast(`${TOAST_PREFIX}${message}`);
  }

  /** Reads the child's chunks until it ends. */
  private async pump(child: Child, generation: number): Promise<void> {
    let carry = "";
    for (;;) {
      let chunk;
      try {
        chunk = await child.read();
      } catch (error) {
        chunk = { kind: "end" as const, error: messageOf(error) };
      }
      if (generation !== this.generation) {
        return;
      }
      if (chunk.kind === "stderr") {
        this.host.log(`listener: ${chunk.text.trimEnd()}`);
        continue;
      }
      if (chunk.kind === "end") {
        this.exited(generation, chunk.code);
        return;
      }
      const split = splitLines(carry, chunk.text);
      carry = split.carry;
      for (const text of split.lines) {
        await this.handle(text);
        if (generation !== this.generation) {
          return;
        }
      }
    }
  }

  /**
   * The child ended. A clean exit, code 0, comes only when its stdin closed or its parent is gone,
   * as when Claude Code closes it at the session's end: that is an end, not a failure, and it is
   * not restarted. A stopped child is not restarted either; any other exit restarts after the
   * backoff.
   */
  private exited(generation: number, code: number | undefined): void {
    this.child = undefined;
    if (this.status === "stopped") {
      return;
    }
    if (code === 0) {
      this.status = "ended";
      return;
    }
    this.status = "restarting";
    this.fail(
      `the listener exited${code === undefined ? "" : ` with code ${String(code)}`}; it restarts from the stored cursor`,
    );
    this.scheduleRetry(generation);
  }

  /** Handles one line of the listener. */
  private async handle(text: string): Promise<void> {
    let line: ListenerLine;
    try {
      line = JSON.parse(text) as ListenerLine;
    } catch {
      this.host.log(`listener wrote a line that is not JSON: ${text.slice(0, 200)}`);
      return;
    }
    if ("server" in line) {
      const plane = planeOf(line.server, this.host.now());
      if (plane !== undefined) {
        this.writes = this.writes
          .then(() => this.host.storeSet(PLANE_KEY, plane))
          .catch((error: unknown) => {
            this.host.log(`could not store the plane's retention: ${messageOf(error)}`);
          });
        if (this.housekeepingWaits) {
          await this.writes;
          await this.housekeeping().catch((error: unknown) => {
            this.host.log(`housekeeping failed: ${messageOf(error)}`);
          });
        }
      }
      return;
    }
    if ("runner" in line) {
      this.runner = { state: { kind: "state", state: line.runner }, at: this.host.now() };
      return;
    }
    if ("facts" in line) {
      this.facts = parseFacts(line.facts);
      this.status = "starting";
      this.endRunnerWait(true);
      return;
    }
    if ("status" in line) {
      this.onStatus(line);
      return;
    }
    if ("holders" in line) {
      this.onHolders(parseHolders(line.holders));
      return;
    }
    let result;
    if ("event" in line) {
      const facts = this.facts;
      if (facts === undefined) {
        this.host.log(
          `the listener wrote an event before the project facts; it was dropped (${line.event.id ?? "no id"})`,
        );
        return;
      }
      const event = line.event;
      const route = (peers: readonly Peer[]) => {
        const now = this.host.now();
        return handleEvent(this.line, event, facts, now, {
          ids: this.ids(),
          holders: this.holders,
          peers: peerSets(peers, this.holders, now),
          peersHeld: peersHeld(peers, this.holders, now),
        });
      };
      result = route(await this.readPeers());
      if (result.heldBack === true && this.peers?.at !== this.host.now()) {
        // Holding an event back rests on a fresh read: a cached snapshot may still count a peer
        // that has stopped watching, while a stale snapshot can only err toward delivery.
        result = route(await this.readPeers(true));
      }
    } else {
      result = handleMark(this.line, line.mark, this.host.now());
    }
    if ("mark" in line && line.mark.kind === "MARK_KIND_CAUGHT_UP") {
      this.attempt = 0;
    }
    this.line = result.state;
    this.entry = result.state.entry;
    this.persist();
    for (const toast of result.toasts) {
      this.toast(toast);
    }
    if (result.prompted) {
      this.scheduleBatch();
    }
  }

  /**
   * A `holders` line: the records are kept, the pull requests learnt on branches no longer held
   * are dropped, and a record for this session's own job worktree that names none of its ids is
   * reported once.
   */
  private onHolders(holders: readonly HolderRecord[]): void {
    this.holders = holders;
    const pruned = pruneLearnt(this.entry, this.ids(), holders);
    if (pruned !== this.entry) {
      this.entry = pruned;
      this.line = { ...this.line, entry: this.entry };
      this.persist();
    }
    const branch = jobBranchOf(this.options.root);
    const own = holders.find((record) => record.branch === branch);
    if (own !== undefined && !this.ids().includes(own.session) && !this.holderMissReported) {
      this.holderMissReported = true;
      this.record(
        `the holder record of this session's job worktree names session ${own.session}, none of this session's ids (${this.ids().join(", ")}), so its events are routed as another session's`,
      );
    }
  }

  /**
   * The peers' entries, read from the store again once `PEERS_MS` have passed since the last
   * read, or whenever `fresh` is set. A failed read leaves no peers, so every event is delivered,
   * and is logged.
   */
  private async readPeers(fresh = false): Promise<readonly Peer[]> {
    const now = this.host.now();
    if (!fresh && this.peers !== undefined && now - this.peers.at < PEERS_MS) {
      return this.peers.list;
    }
    const list: Peer[] = [];
    try {
      for (const key of await this.host.storeKeys()) {
        if (key.startsWith(SESSION_PREFIX) && key !== this.key) {
          const entry = readEntry(await this.host.storeGet(key), now);
          if (entry !== undefined) {
            list.push({ ids: [key.slice(SESSION_PREFIX.length), ...(entry.aliases ?? [])], entry });
          }
        }
      }
    } catch (error) {
      list.length = 0;
      this.host.log(
        `could not read the other sessions' watch sets, so every event is delivered: ${messageOf(error)}`,
      );
    }
    this.peers = { at: now, list };
    return list;
  }

  /**
   * A `status` line: failures are reported once, recovery once, and `stopped` once; a `waiting`
   * line is reported only once the wait outlasts its grace period.
   */
  private onStatus(line: Extract<ListenerLine, { status: string }>): void {
    switch (line.status) {
      case "connected":
        this.status = "connected";
        if (this.failing) {
          this.failing = false;
          this.host.log("the listener is connected again");
          this.toast(`${TOAST_PREFIX}plane events are flowing again`);
        }
        return;
      case "waiting":
        this.status = "waiting for project facts";
        this.runner = {
          state: {
            kind: "waiting",
            message: line.message,
            ...(this.runner?.state.state === undefined ? {} : { state: this.runner.state.state }),
          },
          at: this.host.now(),
        };
        if (this.runnerWait === undefined) {
          this.runnerWait = {
            message: line.message,
            timer: this.host.after(RUNNER_GRACE_MS, () => {
              this.reportRunnerWait();
            }),
            reported: false,
          };
        } else {
          this.runnerWait.message = line.message;
        }
        return;
      case "reconnecting":
        this.status = "reconnecting";
        this.fail(`the listener is reconnecting: ${line.code ?? "no code"} ${line.message}`.trim());
        return;
      case "stopped":
        this.status = "stopped";
        if (!this.stopReported) {
          this.stopReported = true;
          const message = `the listener stopped (${line.code}: ${line.message}); it waits for a setting change or a reload`;
          this.record(message);
          this.toast(`${TOAST_PREFIX}${message}`);
        }
        return;
      default:
        return;
    }
  }

  /** Arms the batch timer: two seconds after the last line, and at most ten after the first. */
  private scheduleBatch(): void {
    if (this.halted()) {
      return;
    }
    const now = this.host.now();
    this.batchSince ??= now;
    if (this.release === undefined) {
      this.host.hold(
        new Promise<void>((resolve) => {
          this.release = resolve;
        }),
      );
    }
    this.batch?.cancel();
    const wait = Math.max(0, Math.min(BATCH_MS, this.batchSince + BATCH_CAP_MS - now));
    this.batch = this.host.after(wait, () => {
      this.batch = undefined;
      this.batchSince = undefined;
      void this.deliver();
    });
  }

  /** Whether nothing may be submitted now: no session takes prompts yet or any more, or none are wanted. */
  private halted(): boolean {
    return this.inStartHook || this.ended || this.suspended !== undefined || !submits(this.entry);
  }

  /**
   * Leaves the round running to the session it was made in: the next round need not wait for an
   * answer that may never come, and sends the lines in flight under the may-repeat note.
   */
  private abandon(): void {
    if (this.running === undefined) {
      return;
    }
    this.running = undefined;
    const flying = this.entry.pending.filter((line) => line.submitting === true);
    for (const line of flying) {
      this.resubmit.add(line.id);
    }
    this.change(new Set(flying.map((line) => line.id)), unmarked);
    this.persist();
  }

  /** The groups of refused lines still pending. */
  private refusedGroups(): readonly RefusedGroup[] {
    const pending = new Set(this.entry.pending.map((line) => line.id));
    this.refused = this.refused
      .map((group) => ({ ...group, ids: group.ids.filter((id) => pending.has(id)) }))
      .filter((group) => group.ids.length > 0);
    return this.refused;
  }

  /**
   * Puts lines refused for the first time in the group not split yet, or in a new one, which goes
   * first: a line refused every time never delays what a later stop refused.
   */
  private addRefused(lines: readonly PendingLine[]): void {
    const ids = lines.map((line) => line.id);
    const whole = this.refused.find((group) => !group.split);
    this.refused =
      whole === undefined
        ? [{ ids, split: false }, ...this.refused]
        : this.refused.map((group) =>
            group === whole ? { ids: [...whole.ids, ...ids], split: false } : group,
          );
  }

  /**
   * The first group was refused by a session that takes prompts: its halves go next, one at a
   * time, so a line refused every time ends up alone. A line alone goes last, behind the others.
   */
  private splitFirst(): void {
    const [first, ...rest] = this.refusedGroups();
    if (first === undefined) {
      return;
    }
    const half = Math.ceil(first.ids.length / 2);
    this.refused =
      first.ids.length === 1
        ? [...rest, { ids: first.ids, split: true }]
        : [
            { ids: first.ids.slice(0, half), split: true },
            { ids: first.ids.slice(half), split: true },
            ...rest,
          ];
  }

  /** Schedules a batch that sends the refused lines too, and reports their next refusal again. */
  private resend(): void {
    this.sendRefused = true;
    this.refusalReported = false;
    this.scheduleBatch();
  }

  /**
   * Runs one round of submissions, unless one is running: that one then schedules a batch at its
   * end. Resolves once the round's first submission is handed to the host, or the round ended
   * without one; the answers are handled after that.
   */
  private async deliver(): Promise<void> {
    if (this.running !== undefined) {
      this.running.again = true;
    }
    if (this.running !== undefined || this.halted()) {
      this.unhold();
      return;
    }
    const round: Round = { again: false };
    this.running = round;
    await new Promise<void>((handed) => {
      this.host.hold(this.runRound(round, handed));
      this.unhold();
    });
  }

  /**
   * One round: the lines not refused yet go as one prompt, then the first group of refused lines
   * as another. The refused group goes only when the new lines were delivered or `resend` asked
   * for it, so a stopped session costs one refused submission for each batch of new events. A
   * delivered group brings on a round for the next one; a refusal alone schedules nothing, since a
   * stop lasts until the person acts. `handed` is called once the first submission is made, and at
   * the round's end at the latest.
   */
  private async runRound(round: Round, handed: () => void): Promise<void> {
    const asked = this.sendRefused;
    const takes = this.takesPrompts;
    this.sendRefused = false;
    this.takesPrompts = false;
    this.dropOldRunnerLines();
    const groups = this.refusedGroups();
    const refused = new Set(groups.flatMap((group) => group.ids));
    const group = new Set(groups[0]?.ids);
    try {
      const first = await this.submit(round, (line) => !refused.has(line.id), handed);
      if (first.went === "refused" && first.lines.length > 0) {
        this.addRefused(first.lines);
        this.reportRefusal(first.lines, first.reason);
      }
      await this.writes;
      if (first.went === "stopped" || (first.went !== "delivered" && !asked)) {
        return;
      }
      const second = await this.submit(round, (line) => group.has(line.id), handed);
      if (second.went === "refused") {
        if (first.went === "delivered" || (takes && first.went === "nothing to send")) {
          this.splitFirst();
        }
        this.reportRepeat(second.lines, second.reason);
      } else if (second.went !== "stopped" && group.size > 0 && this.refusedGroups().length > 0) {
        // The group is gone from `pending`, so this ends: each such round leaves fewer lines.
        this.takesPrompts = second.went === "delivered";
        this.resend();
      }
      await this.writes;
    } finally {
      handed();
      if (this.isRunning(round)) {
        this.running = undefined;
        if (round.again) {
          this.scheduleBatch();
        }
      }
    }
  }

  /**
   * Submits the pending lines `wanted` picks as one prompt, and applies the answer to them. The
   * lines are marked `submitting` in the store first. A delivered line leaves `pending`; a refused
   * one stays, unmarked. Once `round` is no longer the one running, only a delivery still counts, so its lines are not sent again: the next round has the lines otherwise.
   */
  private async submit(
    round: Round,
    wanted: (line: PendingLine) => boolean,
    handed: () => void,
  ): Promise<Submission> {
    if (!this.isRunning(round) || this.halted()) {
      return { went: "stopped" };
    }
    const ids = new Set(this.entry.pending.filter(wanted).map((line) => line.id));
    if (ids.size === 0) {
      return { went: "nothing to send" };
    }
    this.change(ids, (line) => ({ ...line, submitting: true }));
    this.persist();
    await this.writes;
    if (!this.isRunning(round)) {
      return { went: "stopped" };
    }
    if (this.halted()) {
      this.change(ids, unmarked);
      this.persist();
      return { went: "stopped" };
    }
    // The wait for the store leaves time for a line to go, as when the runner came back.
    this.dropOldRunnerLines();
    const lines = this.entry.pending.filter((line) => ids.has(line.id));
    if (lines.length === 0) {
      return { went: "nothing to send" };
    }
    let answer: Promise<SubmitAnswer>;
    try {
      answer = this.host.submit(batchText(lines, this.resubmit));
    } catch (error) {
      answer = Promise.reject(error instanceof Error ? error : new Error(String(error)));
    }
    handed();
    let given: SubmitAnswer;
    try {
      given = await answer;
    } catch (error) {
      if (this.isRunning(round)) {
        this.suspend(ids, messageOf(error));
      }
      return { went: "stopped" };
    }
    if ("dropped" in given) {
      if (!this.isRunning(round)) {
        return { went: "stopped" };
      }
      const kept = this.entry.pending.filter((line) => ids.has(line.id));
      this.change(ids, unmarked);
      this.persist();
      return { went: "refused", lines: kept, reason: given.dropped };
    }
    for (const id of ids) {
      this.resubmit.delete(id);
      this.reported.delete(id);
    }
    this.refusalReported = false;
    this.change(ids, () => undefined);
    this.persist();
    return { went: this.isRunning(round) ? "delivered" : "stopped" };
  }

  /** Whether `round` is still the session's own, read again after a wait. */
  private isRunning(round: Round): boolean {
    return this.running === round;
  }

  /** Changes the pending lines of `ids` in memory; a line changed to nothing leaves `pending`. */
  private change(
    ids: ReadonlySet<string>,
    to: (line: PendingLine) => PendingLine | undefined,
  ): void {
    const pending = this.entry.pending.flatMap((line) =>
      ids.has(line.id) ? (to(line) ?? []) : [line],
    );
    this.entry = { ...this.entry, pending, touched_at: this.host.now() };
    this.line = { ...this.line, entry: this.entry };
  }

  /**
   * Drops every pending line about a wait for the runner but the one that reported the wait still
   * going on, so a line kept through refusals never reports an outage that is over.
   */
  private dropOldRunnerLines(): void {
    const old = this.entry.pending
      .map((line) => line.id)
      .filter((id) => id.startsWith(RUNNER_LINE_PREFIX) && id !== this.runnerWait?.line);
    if (old.length > 0) {
      this.change(new Set(old), () => undefined);
      this.persist();
    }
  }

  /**
   * A submission threw, as when no session is bound any more. That is not a refusal: the session
   * takes none, so its lines stay pending, unmarked, for the person's next prompt or the next
   * session start, and no further batch is scheduled.
   */
  private suspend(ids: ReadonlySet<string>, message: string): void {
    this.suspended = message;
    this.host.log(
      `a prompt could not be submitted (${message}); its lines wait for the person's next prompt or the next session start`,
    );
    this.change(ids, unmarked);
    this.persist();
    this.batch?.cancel();
    this.batch = undefined;
    this.batchSince = undefined;
    this.unhold();
  }

  /** Reports new lines refused, once until a prompt is delivered or `resend` is called. */
  private reportRefusal(lines: readonly PendingLine[], reason: string): void {
    if (this.refusalReported || lines.length === 0) {
      return;
    }
    this.refusalReported = true;
    this.record(
      `a prompt was refused (${reason}); its lines wait, and go again after the person's next input or the next delivered event:\n${named(lines)}`,
    );
  }

  /** Reports lines refused again though the session took prompts, naming each line once. */
  private reportRepeat(lines: readonly PendingLine[], reason: string): void {
    const fresh = lines.filter((line) => !this.reported.has(line.id));
    if (fresh.length === 0) {
      return;
    }
    for (const line of fresh) {
      this.reported.add(line.id);
    }
    const message = `waiting lines were refused again (${reason}); they stay pending:\n${named(fresh)}`;
    this.record(message);
    this.toast(`${TOAST_PREFIX}${message}`);
  }

  /** Ends the hold a waiting batch keeps on a headless exit. */
  private unhold(): void {
    const release = this.release;
    this.release = undefined;
    release?.();
  }
}
