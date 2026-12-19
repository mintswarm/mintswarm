import { describe, expect, it } from "vitest";
import type { Entry, HolderRecord, WatchEventJson } from "../hooks/api";
import { emptyEntry } from "../hooks/entry";
import { decide } from "../hooks/rules";
import { PLUGIN } from "../hooks/attention";
import {
  LIVE_MS,
  WATCH_ADD,
  WATCH_ADD_TOOL,
  WATCH_REMOVE,
  WATCH_REMOVE_TOOL,
  branchKey,
  eventKeys,
  isLive,
  itemKey,
  learn,
  mayBeOwnPull,
  peerSets,
  pruneLearnt,
  routes,
  urlKey,
  watchInput,
  watchSet,
} from "../hooks/watch";
import {
  directivePending,
  itemChanged,
  jobChanged,
  keylessJobChanged,
  maintainerComment,
  pullChanged,
  webhook,
} from "./fake-mod";

const NOW = 1_800_000_000_000;
const REPO = "example/project";
const facts = { repositories: [{ ownerName: REPO, workBranch: "trunk" }] };

const record = (session: string, issue: number): HolderRecord => ({
  session,
  repository: REPO,
  issue,
  branch: `mintswarm/${String(issue)}-x`,
});

const entry = (fields: Partial<Entry> = {}): Entry => ({ ...emptyEntry(NOW), ...fields });

/** A check suite completed on `branch`, naming `pulls`. */
const suite = (branch: string, pulls: readonly number[] = []): WatchEventJson =>
  webhook({
    event: "check_suite",
    action: "completed",
    number: 0,
    headBranch: branch,
    pullRequests: pulls,
    attributes: { conclusion: "success" },
  });

/** The four events the criteria name, on issue 7, its branch and its pull request 12. */
const events = (): [string, WatchEventJson][] => [
  ["a completed check suite", suite("mintswarm/7-x", [12])],
  [
    "a review",
    webhook({
      event: "pull_request_review",
      action: "submitted",
      actorClass: "ACTOR_CLASS_MAINTAINER",
      number: 12,
    }),
  ],
  ["a maintainer comment", maintainerComment()],
  ["an issue closed", webhook({ event: "issues", action: "closed" })],
];

/** Whether `event` reaches a session holding `own`'s job, with peers holding `peers`' sets. */
function reaches(
  event: WatchEventJson,
  own: ReadonlySet<string>,
  peers: readonly ReadonlySet<string>[],
): boolean {
  return routes(decide(event, facts), eventKeys(event), own, peers);
}

/** Issue 7's job as a peer holds it, with its learnt pull request 12. */
const peerSet = (): Set<string> =>
  watchSet(
    entry({ learnt: [{ repository: REPO, branch: "mintswarm/7-x", number: 12 }] }),
    ["peer"],
    [record("peer", 7)],
  );

describe("keys", () => {
  it("folds case and shares one counter for issues and pull requests", () => {
    expect(itemKey("Example/Project", 7)).toBe("example/project#7");
    expect(branchKey("Example/Project", "Mintswarm/7-X")).toBe("example/project:mintswarm/7-x");
    expect(urlKey("https://github.com/Example/Project/pull/7#issuecomment-1")).toBe(
      "example/project#7",
    );
    expect(urlKey("https://github.com/example/project/issues/7")).toBe("example/project#7");
    expect(urlKey("https://example.com/example/project/issues/7")).toBeUndefined();
    expect(urlKey("https://github.com/example/project/tree/main")).toBeUndefined();
  });

  it("gives a subject's number, a check suite's branch and pull requests, and a push's ref", () => {
    expect(eventKeys(maintainerComment())).toEqual(["example/project#7"]);
    expect(eventKeys(suite("mintswarm/7-x", [12, 13]))).toEqual([
      "example/project:mintswarm/7-x",
      "example/project#12",
      "example/project#13",
    ]);
    expect(eventKeys(webhook({ event: "push", number: 0, detail: { ref: "trunk" } }))).toEqual([
      "example/project:trunk",
    ]);
    expect(eventKeys(webhook({ event: "issues", action: "closed", number: 0 }))).toEqual([]);
  });

  it("derives a set from held jobs, learnt pull requests, attention and hand items", () => {
    const set = watchSet(
      entry({
        learnt: [{ repository: REPO, branch: "mintswarm/7-x", number: 12 }],
        attention: [{ url: "https://github.com/example/project/pull/20", why: "x", at: 1 }],
        watch: [{ url: "https://github.com/Example/Project/issues/30", at: 1 }],
      }),
      ["s-1", "h-1"],
      [record("h-1", 7), record("other", 8)],
    );
    expect([...set].sort()).toEqual([
      "example/project#12",
      "example/project#20",
      "example/project#30",
      "example/project#7",
      "example/project:mintswarm/7-x",
    ]);
  });
});

describe("liveness", () => {
  it("counts a peer with a setting on and a stamp at most 60 s old", () => {
    expect(isLive(entry({ prompts: true, live_at: NOW - 59_000 }), NOW)).toBe(true);
    expect(isLive(entry({ prompts: true, live_at: NOW - 61_000 }), NOW)).toBe(false);
    expect(isLive(entry({ prompts: true }), NOW)).toBe(false);
    expect(isLive(entry({ toasts: false, prompts: false, live_at: NOW }), NOW)).toBe(false);
    expect(LIVE_MS).toBe(60_000);
  });

  it("counts a peer with directives on alone", () => {
    expect(isLive(entry({ directives: true, live_at: NOW - 59_000 }), NOW)).toBe(true);
    expect(isLive(entry({ directives: false, live_at: NOW }), NOW)).toBe(false);
  });
});

describe("routing", () => {
  it.each(events())("keeps %s on a live peer's item only from this session", (_name, event) => {
    expect(reaches(event, new Set(), [peerSet()])).toBe(false);
  });

  it.each(events())(
    "delivers %s on this session's item, even when a peer watches it",
    (_n, event) => {
      expect(reaches(event, peerSet(), [])).toBe(true);
      expect(reaches(event, peerSet(), [peerSet()])).toBe(true);
    },
  );

  it("delivers a comment on an attention URL and on a hand-added URL", () => {
    const attention = entry({
      attention: [{ url: "https://github.com/example/project/issues/7", why: "x", at: 1 }],
    });
    const hand = entry({ watch: [{ url: "https://github.com/example/project/issues/7", at: 1 }] });
    for (const own of [attention, hand]) {
      expect(reaches(maintainerComment(), watchSet(own, ["s-1"], []), [peerSet()])).toBe(true);
    }
  });

  it("delivers a work-branch push even when a live peer watches the work branch", () => {
    const push = webhook({
      event: "push",
      number: 0,
      detail: { ref: "trunk" },
      attributes: { head_sha: "a".repeat(40) },
    });
    expect(decide(push, facts).rule).toBe("work-branch-push");
    expect(reaches(push, new Set(), [new Set([branchKey(REPO, "trunk")])])).toBe(true);
  });

  it("delivers an event on an unwatched item, one with no keys, and one only an ended peer watches", () => {
    expect(reaches(maintainerComment({ number: 99 }), new Set(), [peerSet()])).toBe(true);
    const keyless = webhook({ event: "issues", action: "closed", number: 0 });
    expect(reaches(keyless, new Set(), [peerSet()])).toBe(true);
    const held = [record("peer", 7)];
    for (const peer of [
      entry({ prompts: true, live_at: NOW - 61_000 }),
      entry({ toasts: false, prompts: false, live_at: NOW }),
    ]) {
      const sets = peerSets([{ ids: ["peer"], entry: peer }], held, NOW);
      expect(sets).toEqual([]);
      expect(reaches(maintainerComment(), new Set(), sets)).toBe(true);
    }
    const live = peerSets(
      [{ ids: ["peer"], entry: entry({ prompts: true, live_at: NOW }) }],
      held,
      NOW,
    );
    expect(reaches(maintainerComment(), new Set(), live)).toBe(false);
  });
});

describe("learning pull requests", () => {
  it("learns a completed check suite's pull requests on a held branch only", () => {
    const held = [record("s-1", 7)];
    const learnt = learn(entry(), suite("mintswarm/7-x", [12]), ["s-1"], held);
    expect(learnt.learnt).toEqual([{ repository: REPO, branch: "mintswarm/7-x", number: 12 }]);
    expect(learn(learnt, suite("mintswarm/7-x", [12]), ["s-1"], held)).toBe(learnt);
    const other = entry();
    expect(learn(other, suite("mintswarm/8-x", [13]), ["s-1"], held)).toBe(other);
  });

  it("prunes what was learnt on a branch no longer held", () => {
    const learnt = entry({ learnt: [{ repository: REPO, branch: "mintswarm/7-x", number: 12 }] });
    expect(pruneLearnt(learnt, ["s-1"], [record("s-1", 7)])).toBe(learnt);
    expect(pruneLearnt(learnt, ["s-1"], []).learnt).toEqual([]);
  });
});

describe("the watch tools' input", () => {
  it("are listed under the plugin's name", () => {
    expect(WATCH_ADD_TOOL).toBe(`mcp__${PLUGIN}__${WATCH_ADD}`);
    expect(WATCH_REMOVE_TOOL).toBe(`mcp__${PLUGIN}__${WATCH_REMOVE}`);
  });

  it("takes a GitHub issue or pull request URL and refuses any other", () => {
    expect(watchInput({ tool: "t", url: " https://github.com/o/n/pull/3 " })).toEqual({
      url: "https://github.com/o/n/pull/3",
    });
    expect(watchInput({ tool: "t", url: "https://example.com/x" })).toHaveProperty("refused");
    expect(watchInput({ tool: "t" })).toHaveProperty("refused");
  });
});

const SHA = "0123456789abcdef0123456789abcdef01234567";

/** The keeper's `plane.merge_refused` event on pull request 12, for issue 7 on its branch. */
const mergeRefused = (
  body: { issue?: string; headBranch?: { text: string } } = {
    issue: "7",
    headBranch: { text: "mintswarm/7-x" },
  },
): WatchEventJson => ({
  id: "0190a5e8-0000-7000-8000-000000000009",
  cursor: "epoch.9",
  kind: "plane.merge_refused",
  subject: {
    repository: REPO,
    itemKind: "ITEM_KIND_PULL_REQUEST",
    number: "12",
    url: `https://github.com/${REPO}/pull/12`,
  },
  actor: { login: "keeper[bot]", type: "ACTOR_TYPE_PLANE", class: "ACTOR_CLASS_PLANE" },
  attributes: { head_sha: SHA, reasons: "NotMergeable" },
  summary: `plane.merge_refused ${REPO}#12 head ${SHA} by keeper[bot]`,
  mergeRefused: { headSha: SHA, reasons: ["NotMergeable"], commentId: "42", ...body },
});

describe("a merge refusal", () => {
  /** The watch set of a session holding issue `issue`'s job, its pull request not learnt. */
  const holding = (session: string, issue: number): Set<string> =>
    watchSet(entry(), [session], [record(session, issue)]);

  it("is keyed by its pull request, its linked issue and its head branch", () => {
    expect(eventKeys(mergeRefused())).toEqual([
      "example/project#12",
      "example/project#7",
      "example/project:mintswarm/7-x",
    ]);
    expect(eventKeys(mergeRefused({}))).toEqual(["example/project#12"]);
    expect(eventKeys({ ...mergeRefused(), subject: { number: "12" } })).toEqual([]);
  });

  it("reaches the session holding its job by the issue or by the branch", () => {
    const own = holding("s-1", 7);
    const peer = holding("peer", 8);
    expect(reaches(mergeRefused(), own, [peer])).toBe(true);
    expect(reaches(mergeRefused({ issue: "7" }), own, [peer])).toBe(true);
    expect(reaches(mergeRefused({ headBranch: { text: "mintswarm/7-x" } }), own, [peer])).toBe(
      true,
    );
  });

  it("is passed over by a peer holding another job", () => {
    const holders = [record("s-1", 7), record("peer", 8)];
    const own = holding("s-1", 7);
    const peer = holding("peer", 8);
    expect(reaches(mergeRefused(), peer, [own])).toBe(false);
    const ownHeld = new Set([itemKey(REPO, 7), branchKey(REPO, "mintswarm/7-x")]);
    expect(mayBeOwnPull(mergeRefused(), entry(), ["peer"], holders, ownHeld)).toBe(false);
  });
});

describe("a pending directive", () => {
  it("has no item key, so it reaches every session whatever its peers watch", () => {
    expect(eventKeys(directivePending())).toEqual([]);
    const holders = [record("s-1", 7), record("peer", 7)];
    const own = watchSet(entry(), ["s-1"], holders);
    const peer = watchSet(entry(), ["peer"], holders);
    expect(reaches(directivePending(), new Set(), [peer])).toBe(true);
    expect(reaches(directivePending(), own, [peer])).toBe(true);
    expect(reaches(directivePending(), new Set(), [])).toBe(true);
  });
});

describe("the plane's change events", () => {
  const changes = [
    { kind: "plane.item_changed", event: itemChanged(), number: 7 },
    { kind: "plane.pull_changed", event: pullChanged(), number: 12 },
    { kind: "plane.job_changed", event: jobChanged(), number: 7 },
  ];

  it.each(changes)("keys $kind by its subject's repository and number", ({ event, number }) => {
    const key = `example/project#${String(number)}`;
    expect(eventKeys(event)).toEqual([key]);
    const mixed = { ...event, subject: { ...event.subject, repository: "Example/Project" } };
    expect(eventKeys(mixed)).toEqual([key]);
  });

  it.each(changes)("passes over $kind on an item only a live peer watches", ({ event }) => {
    expect(reaches(event, new Set(), [peerSet()])).toBe(false);
  });

  it.each(changes)(
    "delivers $kind on this session's item, with and without a peer",
    ({ event }) => {
      expect(reaches(event, peerSet(), [])).toBe(true);
      expect(reaches(event, peerSet(), [peerSet()])).toBe(true);
    },
  );

  it.each(changes)("delivers $kind on an item no session watches", ({ event }) => {
    const unwatched = { ...event, subject: { ...event.subject, number: "99" } };
    expect(reaches(event, new Set(), [])).toBe(true);
    expect(reaches(unwatched, new Set(), [peerSet()])).toBe(true);
  });

  it("gives a job change without a work item no key, and no rule matches it", () => {
    expect(eventKeys(keylessJobChanged())).toEqual([]);
    expect(decide(keylessJobChanged(), facts).rule).toBe("unmatched");
  });
});
