// The session's store entry and what one listener line does to it, as pure functions: each line
// gives one new entry, written in one store write, and the toasts to show.
import type {
  AttentionItem,
  Entry,
  GetServerInfoResponseJson,
  LearntPull,
  MarkJson,
  PendingLine,
  PlaneRecord,
  ProjectFacts,
  WatchEventJson,
  WatchItem,
} from "./api";
import { TEXT_ASK, digestToast, gapLine, gapToast, promptLine, toastText } from "./render";
import { decide, deliver } from "./rules";
import { eventKeys, learn, mayBeOwnPull, routes, urlKey, watchSet, type Routing } from "./watch";

/** The store key prefix of a session's entry. */
export const SESSION_PREFIX = "session/";

/** The shared store key that holds the plane's retention. */
export const PLANE_KEY = "plane";

/** How many event ids an entry keeps to pass over an event delivered twice. */
export const RECENT_MAX = 50;

/** Up to this many catch-up toasts are shown one by one; more become one digest toast. */
export const DIGEST_ABOVE = 10;

/** The three settings. */
export type Setting = "toasts" | "prompts" | "directives";

/** The store key of the session `id`'s entry. */
export function entryKey(id: string): string {
  return `${SESSION_PREFIX}${id}`;
}

/** A new entry: no setting stored, nothing pending. */
export function emptyEntry(now: number): Entry {
  return { pending: [], recent: [], touched_at: now };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * A stored line's text as it may be submitted. Every line the plugin renders is one line, so one
 * stored with more holds a quoted body under its first line: the quote is cut, and a maintainer's
 * comment gets the pointer to its text instead.
 */
function unquoted(text: string): string {
  const end = text.indexOf("\n");
  if (end === -1) {
    return text;
  }
  const line = text.slice(0, end);
  return line.startsWith("- maintainer-comment: ") ? `${line}; ${TEXT_ASK}` : line;
}

function readPending(value: unknown): PendingLine[] {
  if (!Array.isArray(value)) {
    return [];
  }
  const lines: PendingLine[] = [];
  for (const item of value as unknown[]) {
    if (isRecord(item) && typeof item["id"] === "string" && typeof item["text"] === "string") {
      lines.push({
        id: item["id"],
        text: unquoted(item["text"]),
        ...(item["submitting"] === true ? { submitting: true } : {}),
      });
    }
  }
  return lines;
}

function readAttention(value: unknown): AttentionItem[] {
  const items: AttentionItem[] = [];
  for (const item of value as unknown[]) {
    if (
      isRecord(item) &&
      typeof item["url"] === "string" &&
      typeof item["why"] === "string" &&
      typeof item["at"] === "number"
    ) {
      items.push({ url: item["url"], why: item["why"], at: item["at"] });
    }
  }
  return items;
}

function readWatch(value: unknown): WatchItem[] {
  const items: WatchItem[] = [];
  for (const item of value as unknown[]) {
    if (isRecord(item) && typeof item["url"] === "string" && typeof item["at"] === "number") {
      items.push({ url: item["url"], at: item["at"] });
    }
  }
  return items;
}

function readLearnt(value: unknown): LearntPull[] {
  const pulls: LearntPull[] = [];
  for (const item of value as unknown[]) {
    if (
      isRecord(item) &&
      typeof item["repository"] === "string" &&
      typeof item["branch"] === "string" &&
      typeof item["number"] === "number"
    ) {
      pulls.push({
        repository: item["repository"],
        branch: item["branch"],
        number: item["number"],
      });
    }
  }
  return pulls;
}

/** The entry a store value holds; anything unreadable in it is left out, never thrown. */
export function readEntry(value: unknown, now: number): Entry | undefined {
  if (!isRecord(value)) {
    return undefined;
  }
  const recent = Array.isArray(value["recent"])
    ? (value["recent"] as unknown[]).filter((id): id is string => typeof id === "string")
    : [];
  return {
    ...(typeof value["toasts"] === "boolean" ? { toasts: value["toasts"] } : {}),
    ...(typeof value["prompts"] === "boolean" ? { prompts: value["prompts"] } : {}),
    ...(typeof value["directives"] === "boolean" ? { directives: value["directives"] } : {}),
    ...(typeof value["cursor"] === "string" && value["cursor"] !== ""
      ? { cursor: value["cursor"] }
      : {}),
    ...(typeof value["cursor_at"] === "number" ? { cursor_at: value["cursor_at"] } : {}),
    pending: readPending(value["pending"]),
    recent: recent.slice(-RECENT_MAX),
    ...(typeof value["lastError"] === "string" ? { lastError: value["lastError"] } : {}),
    ...(Array.isArray(value["attention"]) ? { attention: readAttention(value["attention"]) } : {}),
    ...(Array.isArray(value["watch"]) ? { watch: readWatch(value["watch"]) } : {}),
    ...(Array.isArray(value["aliases"])
      ? {
          aliases: (value["aliases"] as unknown[]).filter(
            (id): id is string => typeof id === "string" && id !== "",
          ),
        }
      : {}),
    ...(Array.isArray(value["learnt"]) ? { learnt: readLearnt(value["learnt"]) } : {}),
    ...(typeof value["live_at"] === "number" ? { live_at: value["live_at"] } : {}),
    touched_at: typeof value["touched_at"] === "number" ? value["touched_at"] : now,
  };
}

/**
 * `entry` with `item` on its attention list: a URL already listed is replaced in place, any
 * other is added last.
 */
export function markItem(entry: Entry, item: AttentionItem, now: number): Entry {
  const list = entry.attention ?? [];
  const at = list.findIndex((listed) => listed.url === item.url);
  const attention =
    at === -1 ? [...list, item] : list.map((listed, index) => (index === at ? item : listed));
  return { ...entry, attention, touched_at: now };
}

/** `entry` without the item `url` keys; a URL not listed changes nothing but the time. */
export function unmarkItem(entry: Entry, url: string, now: number): Entry {
  const list = entry.attention ?? [];
  if (!list.some((listed) => listed.url === url)) {
    return { ...entry, touched_at: now };
  }
  return { ...entry, attention: list.filter((listed) => listed.url !== url), touched_at: now };
}

/**
 * `entry` with `item` among its hand-watched items: an item of the same issue or pull request is
 * replaced in place, any other is added last.
 */
export function watchItem(entry: Entry, item: WatchItem, now: number): Entry {
  const list = entry.watch ?? [];
  const key = urlKey(item.url);
  const at = list.findIndex((listed) => urlKey(listed.url) === key);
  const watch =
    at === -1 ? [...list, item] : list.map((listed, index) => (index === at ? item : listed));
  return { ...entry, watch, touched_at: now };
}

/**
 * `entry` without the hand-watched item of `url`'s issue or pull request; an item not watched by
 * hand changes nothing but the time, so a held job's or attention item's stays watched.
 */
export function unwatchItem(entry: Entry, url: string, now: number): Entry {
  const list = entry.watch ?? [];
  const key = urlKey(url);
  if (!list.some((listed) => urlKey(listed.url) === key)) {
    return { ...entry, touched_at: now };
  }
  return {
    ...entry,
    watch: list.filter((listed) => urlKey(listed.url) !== key),
    touched_at: now,
  };
}

/** `entry` without its liveness stamp, once its listener stopped or its session ended. */
export function withoutLive(entry: Entry): Entry {
  const copy: { -readonly [K in keyof Entry]: Entry[K] } = { ...entry };
  delete copy.live_at;
  return copy;
}

/** The `plane` record a store value holds. */
export function readPlane(value: unknown): PlaneRecord | undefined {
  if (!isRecord(value) || typeof value["max_age_ms"] !== "number") {
    return undefined;
  }
  return {
    max_age_ms: value["max_age_ms"],
    stored_at: typeof value["stored_at"] === "number" ? value["stored_at"] : 0,
  };
}

/** A protobuf JSON duration, such as `604800s` or `1.5s`, in milliseconds. */
export function durationMs(value: string | undefined): number | undefined {
  const match = /^(\d+)(\.\d+)?s$/.exec(value ?? "");
  if (match === null) {
    return undefined;
  }
  return Math.round(Number.parseFloat(`${match[1] ?? "0"}${match[2] ?? ""}`) * 1000);
}

/** The `plane` record a `server` line gives, when it carries a retention age. */
export function planeOf(server: GetServerInfoResponseJson, now: number): PlaneRecord | undefined {
  const maxAge = durationMs(server.retention?.maxAge);
  return maxAge === undefined ? undefined : { max_age_ms: maxAge, stored_at: now };
}

/** Whether any setting is on. */
export function isOn(entry: Entry): boolean {
  return entry.toasts === true || entry.prompts === true || entry.directives === true;
}

/** Whether pending lines are submitted: prompts or directives are on. */
export function submits(entry: Entry): boolean {
  return entry.prompts === true || entry.directives === true;
}

/**
 * The settings `MSW_SESSION_EVENTS` names: a comma list of `toasts`, `prompts` and `directives`,
 * in which a name turns its setting on and `none` turns all three off. Unknown names are ignored,
 * and an unset or empty variable names nothing.
 */
export function envSettings(value: string | undefined): {
  toasts?: boolean;
  prompts?: boolean;
  directives?: boolean;
} {
  const names = (value ?? "")
    .split(",")
    .map((name) => name.trim().toLowerCase())
    .filter((name) => name !== "");
  if (names.length === 0) {
    return {};
  }
  return {
    toasts: names.includes("toasts"),
    prompts: names.includes("prompts"),
    directives: names.includes("directives"),
  };
}

/** `entry` with the settings `MSW_SESSION_EVENTS` names, only where none is stored. */
export function applyEnv(entry: Entry, value: string | undefined): Entry {
  const named = envSettings(value);
  return {
    ...entry,
    ...(entry.toasts === undefined && named.toasts !== undefined ? { toasts: named.toasts } : {}),
    ...(entry.prompts === undefined && named.prompts !== undefined
      ? { prompts: named.prompts }
      : {}),
    ...(entry.directives === undefined && named.directives !== undefined
      ? { directives: named.directives }
      : {}),
  };
}

/** What a setting change does to the listener. */
export interface SettingChange {
  readonly entry: Entry;
  /** The first setting went on: the listener starts at the head. */
  readonly start: boolean;
  /** The last setting went off: the listener stops. */
  readonly stop: boolean;
}

/** `entry` with no cursor, so the listener starts at the head. */
function withoutCursor(entry: Entry): Entry {
  const copy: { -readonly [K in keyof Entry]: Entry[K] } = { ...entry };
  delete copy.cursor;
  delete copy.cursor_at;
  return copy;
}

/**
 * Sets `setting`. The first setting on starts the listener at the head, so the cursor is
 * dropped; the last one off stops it and clears the cursor and the pending lines.
 */
export function setSetting(
  entry: Entry,
  setting: Setting,
  on: boolean,
  now: number,
): SettingChange {
  const wasOn = isOn(entry);
  const next: Entry = { ...entry, [setting]: on, touched_at: now };
  const nowOn = isOn(next);
  if (!wasOn && nowOn) {
    return { entry: withoutCursor(next), start: true, stop: false };
  }
  if (wasOn && !nowOn) {
    return { entry: { ...withoutCursor(next), pending: [] }, start: false, stop: true };
  }
  return { entry: next, start: false, stop: false };
}

/** The state one listener connection carries between lines. */
export interface LineState {
  readonly entry: Entry;
  /** Whether the connection has not seen `CAUGHT_UP` yet. */
  readonly catchingUp: boolean;
  /** The toasts held back while catching up. */
  readonly held: readonly string[];
}

/** What one line did. */
export interface LineResult {
  readonly state: LineState;
  /** The toasts to show now. */
  readonly toasts: readonly string[];
  /** Whether a prompt line was added to `pending`. */
  readonly prompted: boolean;
  /** Set when the event was passed over because only live peers watch it. */
  readonly heldBack?: true;
}

/** `entry` with a new cursor, when `cursor` is not empty, and the liveness stamp. */
function withCursor(entry: Entry, cursor: string | undefined, now: number): Entry {
  return cursor === undefined || cursor === ""
    ? { ...entry, touched_at: now, live_at: now }
    : { ...entry, cursor, cursor_at: now, touched_at: now, live_at: now };
}

/**
 * Handles one event: an event already in `recent` is passed over; any other goes through the
 * rules, then, with `routing`, its check suite's pull requests are learnt and an event that only
 * live peers watch, and that is not about a pull request that may be this session's own job's
 * not learnt yet, is passed over and marked `heldBack`; otherwise its toast is shown or held while catching up, and its
 * prompt line goes into `pending`. The cursor and `recent` move on either way.
 */
export function handleEvent(
  state: LineState,
  event: WatchEventJson,
  facts: ProjectFacts,
  now: number,
  routing?: Routing,
): LineResult {
  let entry = withCursor(state.entry, event.cursor, now);
  const id = event.id ?? "";
  if (id !== "" && state.entry.recent.includes(id)) {
    return { state: { ...state, entry }, toasts: [], prompted: false };
  }
  const recent = id === "" ? entry.recent : [...entry.recent, id].slice(-RECENT_MAX);
  const decision = decide(event, facts);
  if (routing !== undefined) {
    entry = learn(entry, event, routing.ids, routing.holders);
    const own = watchSet(entry, routing.ids, routing.holders);
    if (
      !routes(decision, eventKeys(event), own, routing.peers) &&
      !mayBeOwnPull(event, entry, routing.ids, routing.holders, routing.peersHeld)
    ) {
      return {
        state: { ...state, entry: { ...entry, recent } },
        toasts: [],
        prompted: false,
        heldBack: true,
      };
    }
  }
  const delivery = deliver(decision, {
    toasts: entry.toasts === true,
    prompts: entry.prompts === true,
    directives: entry.directives === true,
  });
  const pending = delivery.prompt
    ? [
        ...entry.pending,
        { id: id === "" ? `event-${String(now)}` : id, text: promptLine(event, decision) },
      ]
    : entry.pending;
  const toast = delivery.toast ? [toastText(event)] : [];
  return {
    state: {
      entry: { ...entry, recent, pending },
      catchingUp: state.catchingUp,
      held: state.catchingUp ? [...state.held, ...toast] : state.held,
    },
    toasts: state.catchingUp ? [] : toast,
    prompted: delivery.prompt,
  };
}

/**
 * Handles one mark. A `GAP` gives a toast and, with prompts on, a pending line asking for a
 * sweep. `CAUGHT_UP` ends the catch-up: more than ten held toasts become one digest. Every
 * mark's cursor is stored.
 */
export function handleMark(state: LineState, mark: MarkJson, now: number): LineResult {
  const entry = withCursor(state.entry, mark.cursor, now);
  switch (mark.kind) {
    case "MARK_KIND_GAP": {
      const sweep = entry.prompts === true;
      return {
        state: {
          ...state,
          entry: sweep
            ? {
                ...entry,
                pending: [...entry.pending, { id: `gap-${String(now)}`, text: gapLine(mark) }],
              }
            : entry,
        },
        toasts: entry.toasts === true ? [gapToast(mark)] : [],
        prompted: sweep,
      };
    }
    case "MARK_KIND_CAUGHT_UP": {
      const toasts =
        state.held.length > DIGEST_ABOVE ? [digestToast(state.held.length)] : state.held;
      return { state: { entry, catchingUp: false, held: [] }, toasts, prompted: false };
    }
    default:
      return { state: { ...state, entry }, toasts: [], prompted: false };
  }
}

/** An entry housekeeping deletes. */
export interface Stale {
  readonly key: string;
  readonly pending: readonly PendingLine[];
}

/**
 * The entries housekeeping deletes: every session entry but `ownKey` untouched for longer than
 * the plane's retention age. Nothing is deleted before a `server` line has been stored.
 */
export function staleEntries(
  entries: ReadonlyMap<string, unknown>,
  ownKey: string,
  plane: PlaneRecord | undefined,
  now: number,
): Stale[] {
  if (plane === undefined) {
    return [];
  }
  const stale: Stale[] = [];
  for (const [key, value] of entries) {
    if (!key.startsWith(SESSION_PREFIX) || key === ownKey) {
      continue;
    }
    const entry = readEntry(value, now);
    const touched = entry?.touched_at ?? 0;
    if (now - touched > plane.max_age_ms) {
      stale.push({ key, pending: entry?.pending ?? [] });
    }
  }
  return stale;
}
