// The session watch set: the items one session watches for watch events, GitHub's and the
// plane's, derived from the
// holder records naming it, the pull requests learnt on its held branches, its attention list and
// the items it added by hand. An event is routed by its item keys against this session's set and
// every live peer's: it is passed over only when live peers alone watch it. The two tools that
// keep the hand-added items are declared here too, with their inputs and answers.
import type { Entry, HolderRecord, ToolRunEvent, ToolSpec, WatchEventJson } from "./api";
import { oneLine } from "./attention";
import { CHANGE_RULES, MERGE_REFUSED_KIND, type Decision } from "./rules";

/** A peer's watch set counts while its liveness stamp is at most this old, in milliseconds. */
export const LIVE_MS = 60_000;

/** The peers' watch sets are read from the store again at most this often, in milliseconds. */
export const PEERS_MS = 15_000;

/** The key of an issue or pull request, which share one counter: `owner/repo#N`, lower-cased. */
export function itemKey(repository: string, number: number | string): string {
  return `${repository}#${String(number)}`.toLowerCase();
}

/** The key of a branch: `owner/repo:branch`, lower-cased. */
export function branchKey(repository: string, branch: string): string {
  return `${repository}:${branch}`.toLowerCase();
}

/** A GitHub issue's or pull request's path, with anything after the number. */
const GITHUB_ITEM = /^\/([^/]+\/[^/]+)\/(?:issues|pull)\/([1-9][0-9]*)(?:\/.*)?$/;

/** The item key of a GitHub issue or pull request URL; undefined for any other URL. */
export function urlKey(url: string): string | undefined {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return undefined;
  }
  const match =
    parsed.protocol === "https:" && parsed.host === "github.com"
      ? GITHUB_ITEM.exec(parsed.pathname)
      : null;
  return match === null ? undefined : itemKey(match[1] ?? "", match[2] ?? "");
}

/** The pull request numbers a check suite names in its `pull_requests` attribute. */
function pullNumbers(event: WatchEventJson): number[] {
  return (event.attributes?.["pull_requests"] ?? "")
    .split(",")
    .map((part) => Number.parseInt(part.trim(), 10))
    .filter((number) => number > 0);
}

/** A merge refusal's keys: its pull request, its linked issue and its head branch. */
function mergeRefusedKeys(event: WatchEventJson, repository: string): string[] {
  const keys: string[] = [];
  const pull = Number.parseInt(event.subject?.number ?? "0", 10);
  if (pull > 0) {
    keys.push(itemKey(repository, pull));
  }
  const issue = Number.parseInt(event.mergeRefused?.issue ?? "0", 10);
  if (issue > 0) {
    keys.push(itemKey(repository, issue));
  }
  const branch = event.mergeRefused?.headBranch?.text ?? "";
  if (branch !== "") {
    keys.push(branchKey(repository, branch));
  }
  return keys;
}

/** The key of the subject's number in `repository`; none when it has no number. */
function subjectKeys(event: WatchEventJson, repository: string): string[] {
  const number = Number.parseInt(event.subject?.number ?? "0", 10);
  return number > 0 ? [itemKey(repository, number)] : [];
}

/**
 * The event's item keys: its subject's number, a check suite's branch and pull requests, a
 * push's ref, and a merge refusal's pull request, linked issue and head branch. The plane's
 * `plane.item_changed`, `plane.pull_changed` and `plane.job_changed` events have their subject's
 * number; a job change that names neither an issue nor a pull request has no key.
 */
export function eventKeys(event: WatchEventJson): string[] {
  const repository = event.subject?.repository ?? "";
  if (repository === "") {
    return [];
  }
  if (event.kind === MERGE_REFUSED_KIND) {
    return mergeRefusedKeys(event, repository);
  }
  if (CHANGE_RULES.has(event.kind ?? "")) {
    return subjectKeys(event, repository);
  }
  if (event.kind !== "github.webhook") {
    return [];
  }
  const name = event.attributes?.["event"];
  const branch = (key: "head_branch" | "ref"): string[] => {
    const text = event.githubWebhook?.detail?.[key]?.text ?? "";
    return text === "" ? [] : [branchKey(repository, text)];
  };
  if (name === "check_suite") {
    return [
      ...branch("head_branch"),
      ...pullNumbers(event).map((number) => itemKey(repository, number)),
    ];
  }
  if (name === "push") {
    return branch("ref");
  }
  return subjectKeys(event, repository);
}

/** The holder records naming one of `ids`. */
export function heldBy(ids: readonly string[], holders: readonly HolderRecord[]): HolderRecord[] {
  return holders.filter((record) => ids.includes(record.session));
}

/** The session's held items: its held jobs' issues and branches and the pull requests learnt on them. */
export function heldKeys(
  entry: Entry,
  ids: readonly string[],
  holders: readonly HolderRecord[],
): Set<string> {
  const keys = new Set<string>();
  for (const record of heldBy(ids, holders)) {
    keys.add(itemKey(record.repository, record.issue));
    keys.add(branchKey(record.repository, record.branch));
  }
  for (const pull of entry.learnt ?? []) {
    keys.add(itemKey(pull.repository, pull.number));
  }
  return keys;
}

/** The session's watch set: its held items, its attention list and its hand-added items. */
export function watchSet(
  entry: Entry,
  ids: readonly string[],
  holders: readonly HolderRecord[],
): Set<string> {
  const keys = heldKeys(entry, ids, holders);
  for (const item of [...(entry.attention ?? []), ...(entry.watch ?? [])]) {
    const key = urlKey(item.url);
    if (key !== undefined) {
      keys.add(key);
    }
  }
  return keys;
}

/** Whether a peer's watch set counts: a setting is on and its stamp is at most `LIVE_MS` old. */
export function isLive(entry: Entry, now: number): boolean {
  const on = entry.toasts === true || entry.prompts === true || entry.directives === true;
  return on && entry.live_at !== undefined && now - entry.live_at <= LIVE_MS;
}

/** One peer session's entry, with the ids it has used: its store key's id and its aliases. */
export interface Peer {
  readonly ids: readonly string[];
  readonly entry: Entry;
}

/** The watch sets of the live peers among `peers`; an ended or switched-off peer counts for none. */
export function peerSets(
  peers: readonly Peer[],
  holders: readonly HolderRecord[],
  now: number,
): Set<string>[] {
  return peers
    .filter((peer) => isLive(peer.entry, now))
    .map((peer) => watchSet(peer.entry, peer.ids, holders));
}

/** The held items of the live peers among `peers`, in one set. */
export function peersHeld(
  peers: readonly Peer[],
  holders: readonly HolderRecord[],
  now: number,
): Set<string> {
  const keys = new Set<string>();
  for (const peer of peers.filter((p) => isLive(p.entry, now))) {
    for (const key of heldKeys(peer.entry, peer.ids, holders)) {
      keys.add(key);
    }
  }
  return keys;
}

/**
 * What routing needs besides the entry: this session's ids, the holder records, the live peers'
 * watch sets, and the live peers' held items.
 */
export interface Routing {
  readonly ids: readonly string[];
  readonly holders: readonly HolderRecord[];
  readonly peers: readonly ReadonlySet<string>[];
  readonly peersHeld: ReadonlySet<string>;
}

/**
 * Whether an event's pull request may be this session's own job's, not learnt yet: the event is
 * about a pull request no live peer holds, and one of this session's held branches has no pull
 * request learnt on it. Such an event reaches this session whatever a peer's attention list or
 * hand-added items say, until its job's pull request is learnt. A merge refusal that names its
 * head branch never may be: its branch key routes it to the session that holds the branch.
 */
export function mayBeOwnPull(
  event: WatchEventJson,
  entry: Entry,
  ids: readonly string[],
  holders: readonly HolderRecord[],
  held: ReadonlySet<string>,
): boolean {
  const repository = event.subject?.repository ?? "";
  const number = Number.parseInt(event.subject?.number ?? "0", 10);
  if (
    (event.kind === MERGE_REFUSED_KIND && (event.mergeRefused?.headBranch?.text ?? "") !== "") ||
    event.subject?.itemKind !== "ITEM_KIND_PULL_REQUEST" ||
    repository === "" ||
    !(number > 0) ||
    held.has(itemKey(repository, number))
  ) {
    return false;
  }
  const learnt = new Set(
    (entry.learnt ?? []).map((pull) => branchKey(pull.repository, pull.branch)),
  );
  return heldBy(ids, holders).some(
    (record) => !learnt.has(branchKey(record.repository, record.branch)),
  );
}

/**
 * Whether an event reaches this session: a work-branch push and an event with no key reach every
 * session, as does one with a key in `own` or with no key in any live peer's set.
 */
export function routes(
  decision: Decision,
  keys: readonly string[],
  own: ReadonlySet<string>,
  peers: readonly ReadonlySet<string>[],
): boolean {
  if (decision.rule === "work-branch-push" || keys.length === 0) {
    return true;
  }
  if (keys.some((key) => own.has(key))) {
    return true;
  }
  return !peers.some((peer) => keys.some((key) => peer.has(key)));
}

/** `entry` with the pull requests of a completed check suite on one of its held branches learnt. */
export function learn(
  entry: Entry,
  event: WatchEventJson,
  ids: readonly string[],
  holders: readonly HolderRecord[],
): Entry {
  const repository = event.subject?.repository ?? "";
  const branch = event.githubWebhook?.detail?.["head_branch"]?.text ?? "";
  if (
    event.attributes?.["event"] !== "check_suite" ||
    event.attributes["action"] !== "completed" ||
    !heldBy(ids, holders).some(
      (record) => branchKey(record.repository, record.branch) === branchKey(repository, branch),
    )
  ) {
    return entry;
  }
  const learnt = [...(entry.learnt ?? [])];
  for (const number of pullNumbers(event)) {
    const key = itemKey(repository, number);
    if (!learnt.some((pull) => itemKey(pull.repository, pull.number) === key)) {
      learnt.push({ repository, branch, number });
    }
  }
  return learnt.length === (entry.learnt ?? []).length ? entry : { ...entry, learnt };
}

/** `entry` without the learnt pull requests whose branch none of its holder records holds now. */
export function pruneLearnt(
  entry: Entry,
  ids: readonly string[],
  holders: readonly HolderRecord[],
): Entry {
  const held = new Set(heldBy(ids, holders).map((r) => branchKey(r.repository, r.branch)));
  const learnt = (entry.learnt ?? []).filter((pull) =>
    held.has(branchKey(pull.repository, pull.branch)),
  );
  return learnt.length === (entry.learnt ?? []).length ? entry : { ...entry, learnt };
}

/** The tool that adds a hand-watched item. */
export const WATCH_ADD = "watch_add";

/** The tool that removes a hand-watched item. */
export const WATCH_REMOVE = "watch_remove";

/** `watch_add`'s full name, which its `tool.run` hook matches. */
export const WATCH_ADD_TOOL = "mcp__mintswarm-session__watch_add";

/** `watch_remove`'s full name, which its `tool.run` hook matches. */
export const WATCH_REMOVE_TOOL = "mcp__mintswarm-session__watch_remove";

const URL_INPUT = {
  type: "object",
  properties: { url: { type: "string", description: "The issue's or pull request's GitHub URL." } },
  required: ["url"],
  additionalProperties: false,
};

/** The `watch_add` tool. */
export const WATCH_ADD_SPEC: ToolSpec = {
  name: WATCH_ADD,
  description:
    "Adds a GitHub issue or pull request to this session's watch set, so its events reach this " +
    "session even when another session watches it too. The session's held jobs and attention list " +
    "are watched already. `url` is the item's GitHub URL; it stays watched until watch_remove.",
  inputSchema: URL_INPUT,
  isDeferred: false,
};

/** The `watch_remove` tool. */
export const WATCH_REMOVE_SPEC: ToolSpec = {
  name: WATCH_REMOVE,
  description:
    "Removes a GitHub issue or pull request this session added with watch_add from its watch set. " +
    "Held jobs and attention items stay watched until the job or the item goes.",
  inputSchema: URL_INPUT,
  isDeferred: false,
};

/** A watch tool's `url`, or why the call is refused. */
export function watchInput(
  e: ToolRunEvent,
): { readonly url: string } | { readonly refused: string } {
  const url = typeof e["url"] === "string" ? oneLine(e["url"]) : "";
  return urlKey(url) === undefined
    ? { refused: "`url` must be a GitHub issue's or pull request's URL." }
    : { url };
}

/** `count` hand-watched items, in words. */
function watched(count: number): string {
  return count === 1 ? "1 item is watched by hand" : `${String(count)} items are watched by hand`;
}

/** The answer to `watch_add`. */
export function watchedText(url: string, listed: boolean, count: number): string {
  return `${listed ? "Already watched" : "Watched"}: ${url}. ${watched(count)}.`;
}

/** The answer to `watch_remove`. */
export function unwatchedText(url: string, listed: boolean, count: number): string {
  return `${listed ? "No longer watched by hand" : "Not watched by hand"}: ${url}. ${watched(count)}.`;
}
