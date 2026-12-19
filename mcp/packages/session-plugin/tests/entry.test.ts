import { describe, expect, it } from "vitest";
import type { Entry, ProjectFacts } from "../hooks/api";
import {
  DIGEST_ABOVE,
  RECENT_MAX,
  applyEnv,
  durationMs,
  emptyEntry,
  envSettings,
  handleEvent,
  handleMark,
  planeOf,
  readEntry,
  setSetting,
  staleEntries,
  submits,
  unwatchItem,
  watchItem,
  withoutLive,
  type LineState,
} from "../hooks/entry";
import { TEXT_ASK } from "../hooks/render";
import { heldKeys, watchSet, type Routing } from "../hooks/watch";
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
const facts: ProjectFacts = {
  repositories: [{ ownerName: "example/project", workBranch: "trunk" }],
};

const state = (entry: Partial<Entry>, catchingUp = false): LineState => ({
  entry: { ...emptyEntry(NOW), ...entry },
  catchingUp,
  held: [],
});

const personComment = (n: number) =>
  maintainerComment({
    id: `id-${String(n)}`,
    cursor: `epoch.${String(n)}`,
    actorClass: "ACTOR_CLASS_PERSON",
  });

describe("reading the store", () => {
  it("reads a stored entry and drops what it cannot read", () => {
    const entry = readEntry(
      {
        toasts: true,
        prompts: "yes",
        directives: true,
        cursor: "epoch.5",
        cursor_at: 5,
        pending: [{ id: "a", text: "- a", submitting: true }, { id: 3 }, "junk"],
        recent: ["x", 4, "y"],
        lastError: "boom",
        touched_at: 7,
      },
      NOW,
    );
    expect(entry).toEqual({
      toasts: true,
      directives: true,
      cursor: "epoch.5",
      cursor_at: 5,
      pending: [{ id: "a", text: "- a", submitting: true }],
      recent: ["x", "y"],
      lastError: "boom",
      touched_at: 7,
    });
    expect(readEntry("not an entry", NOW)).toBeUndefined();
  });

  it("cuts the quote of a line stored with one, and points to a maintainer's comment's text", () => {
    const comment = "- maintainer-comment: zmij commented; id a";
    const closed = "- issue-state: zmij closed; id b";
    const quote = "zmij (MAINTAINER) wrote:\n```\nThe whole text.\n```";
    const plain = "- work-branch-push: someone push; id c";
    const stored = {
      pending: [
        { id: "a", text: `${comment}\n${quote}`, submitting: true },
        { id: "b", text: `${closed}\n${quote}` },
        { id: "c", text: plain },
      ],
    };
    const entry = readEntry(stored, NOW);
    expect(entry?.pending).toEqual([
      { id: "a", text: `${comment}; ${TEXT_ASK}`, submitting: true },
      { id: "b", text: closed },
      { id: "c", text: plain },
    ]);
    expect(readEntry(entry, NOW)?.pending).toEqual(entry?.pending);
  });

  it("reads the plane's retention age from a server line", () => {
    expect(durationMs("604800s")).toBe(604_800_000);
    expect(durationMs("1.5s")).toBe(1500);
    expect(durationMs("7 days")).toBeUndefined();
    expect(planeOf({ retention: { maxAge: "60s" } }, NOW)).toEqual({
      max_age_ms: 60_000,
      stored_at: NOW,
    });
    expect(planeOf({}, NOW)).toBeUndefined();
  });
});

describe("MSW_SESSION_EVENTS", () => {
  it("names toasts, prompts, directives, any of them or none", () => {
    expect(envSettings("prompts")).toEqual({ toasts: false, prompts: true, directives: false });
    expect(envSettings(" Toasts , prompts ")).toEqual({
      toasts: true,
      prompts: true,
      directives: false,
    });
    expect(envSettings("directives")).toEqual({ toasts: false, prompts: false, directives: true });
    expect(envSettings("toasts,Directives")).toEqual({
      toasts: true,
      prompts: false,
      directives: true,
    });
    expect(envSettings("none")).toEqual({ toasts: false, prompts: false, directives: false });
    expect(envSettings("")).toEqual({});
    expect(envSettings(undefined)).toEqual({});
  });

  it("gives a fresh entry its settings", () => {
    const entry = applyEnv(emptyEntry(NOW), "prompts");
    expect(entry.prompts).toBe(true);
    expect(entry.toasts).toBe(false);
    expect(entry.directives).toBe(false);
    expect(applyEnv(emptyEntry(NOW), "directives")).toMatchObject({
      toasts: false,
      prompts: false,
      directives: true,
    });
  });

  it("never changes a setting already stored, for any value", () => {
    for (const stored of [
      { toasts: true, prompts: false },
      { toasts: false, prompts: true },
      { toasts: false, prompts: false },
      { toasts: true, prompts: true },
    ]) {
      for (const value of ["prompts", "toasts", "toasts,prompts", "none", "", undefined]) {
        const entry = applyEnv({ ...emptyEntry(NOW), ...stored }, value);
        expect({ toasts: entry.toasts, prompts: entry.prompts }).toEqual(stored);
      }
    }
    for (const directives of [true, false]) {
      for (const value of ["directives", "none", "prompts"]) {
        const entry = applyEnv({ ...emptyEntry(NOW), directives }, value);
        expect(entry.directives).toBe(directives);
      }
    }
  });

  it("fills only the setting that was never stored", () => {
    const entry = applyEnv({ ...emptyEntry(NOW), toasts: false }, "toasts,prompts");
    expect(entry).toMatchObject({ toasts: false, prompts: true });
  });
});

describe("settings", () => {
  it("starts the listener at the head on the first setting on", () => {
    const change = setSetting(
      { ...emptyEntry(NOW), cursor: "old", cursor_at: 1 },
      "prompts",
      true,
      NOW,
    );
    expect(change.start).toBe(true);
    expect(change.entry.cursor).toBeUndefined();
    expect(change.entry.prompts).toBe(true);
  });

  it("stops the listener and clears the cursor and the pending batch on the last setting off", () => {
    const on = {
      ...emptyEntry(NOW),
      prompts: true,
      toasts: false,
      cursor: "c",
      cursor_at: 1,
      pending: [{ id: "a", text: "- a" }],
    };
    const change = setSetting(on, "prompts", false, NOW);
    expect(change.stop).toBe(true);
    expect(change.entry).not.toHaveProperty("cursor");
    expect(change.entry).not.toHaveProperty("cursor_at");
    expect(change.entry.pending).toEqual([]);
  });

  it("starts the listener on directives on from all off, and counts directives as on", () => {
    const change = setSetting(
      { ...emptyEntry(NOW), cursor: "old", cursor_at: 1 },
      "directives",
      true,
      NOW,
    );
    expect(change).toMatchObject({ start: true, stop: false });
    expect(change.entry.directives).toBe(true);
    expect(change.entry.cursor).toBeUndefined();
    expect(setSetting(change.entry, "directives", false, NOW).stop).toBe(true);
  });

  it("submits pending lines with prompts or directives on, and not with toasts alone", () => {
    expect(submits({ ...emptyEntry(NOW), prompts: true })).toBe(true);
    expect(submits({ ...emptyEntry(NOW), directives: true })).toBe(true);
    expect(submits({ ...emptyEntry(NOW), toasts: true })).toBe(false);
    expect(submits(emptyEntry(NOW))).toBe(false);
  });

  it("leaves the listener alone when another setting stays on", () => {
    const both = { ...emptyEntry(NOW), prompts: true, toasts: true, cursor: "c" };
    const change = setSetting(both, "toasts", false, NOW);
    expect(change).toMatchObject({ start: false, stop: false });
    expect(change.entry.cursor).toBe("c");
  });
});

describe("handling a line", () => {
  it("puts a maintainer comment's prompt line into pending and stores the event's cursor", () => {
    const result = handleEvent(
      state({ prompts: true }),
      maintainerComment({ id: "e1", cursor: "epoch.9" }),
      facts,
      NOW,
    );
    expect(result.prompted).toBe(true);
    expect(result.state.entry.pending).toHaveLength(1);
    expect(result.state.entry.pending[0]?.id).toBe("e1");
    expect(result.state.entry).toMatchObject({ cursor: "epoch.9", cursor_at: NOW, recent: ["e1"] });
    expect(result.toasts).toEqual([]);
  });

  it("puts a pending directive's line into pending with directives on alone", () => {
    const result = handleEvent(state({ directives: true }), directivePending(), facts, NOW);
    expect(result.prompted).toBe(true);
    expect(result.toasts).toEqual([]);
    expect(result.state.entry.pending).toHaveLength(1);
    expect(result.state.entry.pending[0]?.text).toContain("- directive-pending: ");
    const toasted = handleEvent(
      state({ directives: true, toasts: true }),
      directivePending(),
      facts,
      NOW,
    );
    expect(toasted.prompted).toBe(true);
    expect(toasted.toasts).toHaveLength(1);
  });

  it("gives no line and no toast for a pending directive with directives off", () => {
    for (const settings of [
      { prompts: true, toasts: true },
      { prompts: true, toasts: true, directives: false },
    ]) {
      const result = handleEvent(state(settings), directivePending(), facts, NOW);
      expect(result.prompted).toBe(false);
      expect(result.toasts).toEqual([]);
      expect(result.state.entry.pending).toEqual([]);
    }
  });

  it("turns a prompt outcome into a toast and no prompt with toasts on alone", () => {
    const result = handleEvent(state({ toasts: true }), maintainerComment(), facts, NOW);
    expect(result.prompted).toBe(false);
    expect(result.state.entry.pending).toEqual([]);
    expect(result.toasts).toHaveLength(1);
  });

  it("passes over an event already in recent, but still stores its cursor", () => {
    const first = handleEvent(
      state({ prompts: true, toasts: true }),
      maintainerComment({ id: "e1", cursor: "c1" }),
      facts,
      NOW,
    );
    const again = handleEvent(
      first.state,
      maintainerComment({ id: "e1", cursor: "c2" }),
      facts,
      NOW + 1,
    );
    expect(again.prompted).toBe(false);
    expect(again.toasts).toEqual([]);
    expect(again.state.entry.pending).toHaveLength(1);
    expect(again.state.entry.cursor).toBe("c2");
  });

  it("keeps only the last 50 ids", () => {
    let current = state({ toasts: true });
    for (let n = 0; n < RECENT_MAX + 5; n += 1) {
      current = handleEvent(current, personComment(n), facts, NOW).state;
    }
    expect(current.entry.recent).toHaveLength(RECENT_MAX);
    expect(current.entry.recent[0]).toBe("id-5");
  });

  it("stores the cursor of a CAUGHT_UP or HEARTBEAT mark", () => {
    expect(
      handleMark(state({}), { kind: "MARK_KIND_HEARTBEAT", cursor: "h1" }, NOW).state.entry.cursor,
    ).toBe("h1");
    expect(
      handleMark(state({}), { kind: "MARK_KIND_CAUGHT_UP", cursor: "u1" }, NOW).state.entry.cursor,
    ).toBe("u1");
    expect(
      handleMark(state({ cursor: "kept" }), { kind: "MARK_KIND_HEARTBEAT" }, NOW).state.entry
        .cursor,
    ).toBe("kept");
  });
});

describe("catch-up", () => {
  const catchUp = (count: number): string[] => {
    let current = state({ toasts: true }, true);
    for (let n = 0; n < count; n += 1) {
      const result = handleEvent(current, personComment(n), facts, NOW);
      expect(result.toasts).toEqual([]);
      current = result.state;
    }
    return [...handleMark(current, { kind: "MARK_KIND_CAUGHT_UP", cursor: "u" }, NOW).toasts];
  };

  it("turns more than 10 catch-up toasts into one digest toast", () => {
    expect(catchUp(DIGEST_ABOVE + 1)).toEqual([
      "mintswarm: 11 events arrived while the session was away",
    ]);
  });

  it("shows 10 catch-up toasts one by one", () => {
    const toasts = catchUp(DIGEST_ABOVE);
    expect(toasts).toHaveLength(10);
    expect(toasts.every((toast) => toast.startsWith("mintswarm: "))).toBe(true);
  });

  it("shows toasts at once after CAUGHT_UP", () => {
    const after = handleMark(
      state({ toasts: true }, true),
      { kind: "MARK_KIND_CAUGHT_UP" },
      NOW,
    ).state;
    expect(handleEvent(after, personComment(1), facts, NOW).toasts).toHaveLength(1);
  });
});

describe("a GAP mark", () => {
  const gap = {
    kind: "MARK_KIND_GAP" as const,
    gapReason: "GAP_REASON_CURSOR_EXPIRED" as const,
    prunedBefore: "2026-12-01T00:00:00Z",
  };

  it("gives a gap toast and, with prompts on, a pending line asking for a sweep", () => {
    const result = handleMark(state({ toasts: true, prompts: true }), gap, NOW);
    expect(result.toasts).toEqual(["mintswarm: events lost before 2026-12-01T00:00:00Z"]);
    expect(result.prompted).toBe(true);
    expect(result.state.entry.pending[0]?.text).toContain("sweep the tracker");
  });

  it("gives no sweep line with prompts off, and no toast with toasts off", () => {
    const toastsOnly = handleMark(state({ toasts: true }), gap, NOW);
    expect(toastsOnly.state.entry.pending).toEqual([]);
    const promptsOnly = handleMark(state({ prompts: true }), gap, NOW);
    expect(promptsOnly.toasts).toEqual([]);
    expect(promptsOnly.state.entry.pending).toHaveLength(1);
  });
});

describe("housekeeping", () => {
  const plane = { max_age_ms: 1000, stored_at: NOW };
  const entries = new Map<string, unknown>([
    ["session/own", { ...emptyEntry(NOW - 5000) }],
    ["session/stale", { ...emptyEntry(NOW - 5000), pending: [{ id: "p", text: "- p" }] }],
    ["session/fresh", { ...emptyEntry(NOW - 500) }],
    ["session/unreadable", "junk"],
    ["plane", plane],
  ]);

  it("deletes other entries untouched for longer than the retention age, with their pending lines", () => {
    expect(staleEntries(entries, "session/own", plane, NOW)).toEqual([
      { key: "session/stale", pending: [{ id: "p", text: "- p" }] },
      { key: "session/unreadable", pending: [] },
    ]);
  });

  it("deletes nothing until a server line has been stored", () => {
    expect(staleEntries(entries, "session/own", undefined, NOW)).toEqual([]);
  });
});

describe("the watch set in the entry", () => {
  const REPO = "example/project";
  const held = [{ session: "s-1", repository: REPO, issue: 7, branch: "mintswarm/7-x" }];
  const peerHeld = [{ session: "peer", repository: REPO, issue: 7, branch: "mintswarm/7-x" }];
  const peerEntry = {
    ...emptyEntry(NOW),
    learnt: [{ repository: REPO, branch: "mintswarm/7-x", number: 12 }],
  };
  const peer = watchSet(peerEntry, ["peer"], peerHeld);
  const away: Routing = {
    ids: ["s-1"],
    holders: peerHeld,
    peers: [peer],
    peersHeld: heldKeys(peerEntry, ["peer"], peerHeld),
  };
  const home: Routing = { ids: ["s-1"], holders: held, peers: [peer], peersHeld: new Set() };
  const events = [
    webhook({
      id: "e-1",
      cursor: "epoch.1",
      event: "check_suite",
      action: "completed",
      number: 0,
      headBranch: "mintswarm/7-x",
      pullRequests: [12],
      attributes: { conclusion: "success" },
    }),
    webhook({
      id: "e-2",
      cursor: "epoch.2",
      event: "pull_request_review",
      action: "submitted",
      actorClass: "ACTOR_CLASS_MAINTAINER",
      number: 12,
      pull: true,
    }),
    maintainerComment({ id: "e-3", cursor: "epoch.3" }),
    webhook({ id: "e-4", cursor: "epoch.4", event: "issues", action: "closed" }),
  ];

  it("reads the watch fields and drops malformed ones", () => {
    const entry = readEntry(
      {
        watch: [{ url: "https://github.com/o/n/issues/1", at: 2 }, { url: 3 }],
        aliases: ["h-1", 4, ""],
        learnt: [{ repository: "o/n", branch: "b", number: 5 }, { number: "6" }],
        live_at: 9,
        touched_at: 7,
      },
      NOW,
    );
    expect(entry).toMatchObject({
      watch: [{ url: "https://github.com/o/n/issues/1", at: 2 }],
      aliases: ["h-1"],
      learnt: [{ repository: "o/n", branch: "b", number: 5 }],
      live_at: 9,
    });
    expect(readEntry({ live_at: "now" }, NOW)).not.toHaveProperty("live_at");
    expect(withoutLive({ ...emptyEntry(NOW), live_at: NOW })).not.toHaveProperty("live_at");
  });

  it("stamps liveness on every event and mark", () => {
    const later = NOW + 5;
    expect(handleEvent(state({}), personComment(1), facts, later).state.entry.live_at).toBe(later);
    const mark = handleMark(state({}), { kind: "MARK_KIND_HEARTBEAT", cursor: "" }, later);
    expect(mark.state.entry.live_at).toBe(later);
  });

  it("passes over the events only a live peer watches, moving the cursor and recent on", () => {
    let line = state({ toasts: true, prompts: true });
    for (const event of events) {
      const result = handleEvent(line, event, facts, NOW, away);
      expect(result.toasts).toEqual([]);
      expect(result.prompted).toBe(false);
      line = result.state;
    }
    expect(line.entry.pending).toEqual([]);
    expect(line.entry.cursor).toBe("epoch.4");
    expect(line.entry.recent).toEqual(["e-1", "e-2", "e-3", "e-4"]);
    expect(line.entry.learnt ?? []).toEqual([]);
  });

  it("delivers the events on this session's held job, learning its pull request first", () => {
    let line = state({ toasts: true, prompts: true });
    for (const event of events) {
      const result = handleEvent(line, event, facts, NOW, home);
      expect(result.prompted).toBe(true);
      line = result.state;
    }
    expect(line.entry.pending.map((pending) => pending.id)).toEqual(["e-1", "e-2", "e-3", "e-4"]);
    expect(line.entry.learnt).toEqual([{ repository: REPO, branch: "mintswarm/7-x", number: 12 }]);
  });

  it("delivers the events on a held job's pull request not learnt yet that a peer's attention item covers", () => {
    const watcher = {
      ...emptyEntry(NOW),
      attention: [{ url: "https://github.com/example/project/pull/12", why: "review", at: 1 }],
    };
    const routing = (peerLearnt: readonly number[]): Routing => {
      const peerEntry = {
        ...watcher,
        learnt: peerLearnt.map((number) => ({ repository: REPO, branch: "mintswarm/8-y", number })),
      };
      const holders = [
        ...held,
        { session: "peer", repository: REPO, issue: 8, branch: "mintswarm/8-y" },
      ];
      return {
        ids: ["s-1"],
        holders,
        peers: [watchSet(peerEntry, ["peer"], holders)],
        peersHeld: heldKeys(peerEntry, ["peer"], holders),
      };
    };
    const review = webhook({
      id: "r-1",
      event: "pull_request_review",
      action: "submitted",
      actorClass: "ACTOR_CLASS_MAINTAINER",
      number: 12,
      pull: true,
    });
    const at = (learnt: readonly number[]) =>
      state({
        prompts: true,
        learnt: learnt.map((number) => ({ repository: REPO, branch: "mintswarm/7-x", number })),
      });
    // Not learnt yet: the review on what may be the held job's pull request is delivered.
    expect(handleEvent(at([]), review, facts, NOW, routing([])).prompted).toBe(true);
    // The peer holds pull request 12 as its own job's: it is not this session's.
    const theirs = handleEvent(at([]), review, facts, NOW, routing([12]));
    expect(theirs.prompted).toBe(false);
    expect(theirs.heldBack).toBe(true);
    // The held job's pull request is learnt as 13, so 12 is only the peer's attention item.
    expect(handleEvent(at([13]), review, facts, NOW, routing([])).heldBack).toBe(true);
    // An issue the peer watches is no pull request, so it stays the peer's.
    const comment = maintainerComment({ id: "c-1", number: 9 });
    const watching = {
      ...emptyEntry(NOW),
      attention: [{ url: "https://github.com/example/project/issues/9", why: "x", at: 1 }],
    };
    const issue: Routing = {
      ids: ["s-1"],
      holders: held,
      peers: [watchSet(watching, ["peer"], held)],
      peersHeld: new Set(),
    };
    expect(handleEvent(at([]), comment, facts, NOW, issue).heldBack).toBe(true);
  });

  it("keeps a hand-watched item until it is removed, and never removes a derived one", () => {
    const url = "https://github.com/example/project/issues/7";
    let entry = watchItem(emptyEntry(NOW), { url, at: NOW }, NOW);
    entry = readEntry(JSON.parse(JSON.stringify(entry)), NOW) ?? emptyEntry(NOW);
    entry = handleEvent(state(entry), personComment(1), facts, NOW).state.entry;
    expect(entry.watch).toEqual([{ url, at: NOW }]);
    expect(watchItem(entry, { url: `${url}#c`, at: 1 }, NOW).watch).toHaveLength(1);
    const delivered = handleEvent(
      state({ ...entry, prompts: true }),
      maintainerComment({ id: "x" }),
      facts,
      NOW,
      away,
    );
    expect(delivered.prompted).toBe(true);
    expect(unwatchItem(entry, url, NOW).watch).toEqual([]);

    const holding = emptyEntry(NOW);
    const kept = unwatchItem(holding, url, NOW);
    expect(kept.watch).toBeUndefined();
    expect(watchSet(kept, ["s-1"], held).has("example/project#7")).toBe(true);
  });

  describe("the plane's change events", () => {
    const changes = [
      { kind: "plane.item_changed", event: itemChanged() },
      { kind: "plane.pull_changed", event: pullChanged() },
      { kind: "plane.job_changed", event: jobChanged() },
    ];
    // Issue 7 is this session's by its held job, and pull request 12 by the learnt entry.
    const watching = {
      learnt: [{ repository: REPO, branch: "mintswarm/7-x", number: 12 }],
    };

    it.each(changes)("gives one summary toast for $kind with toasts on", ({ event }) => {
      const on = handleEvent(state({ ...watching, toasts: true }), event, facts, NOW, home);
      expect(on.toasts).toEqual([`mintswarm: ${event.summary ?? ""}`]);
      const off = handleEvent(state({ ...watching, prompts: true }), event, facts, NOW, home);
      expect(off.toasts).toEqual([]);
      expect(off.heldBack).toBeUndefined();
    });

    it.each(changes)("never prompts for $kind, whatever the opt-ins", ({ event }) => {
      for (const toasts of [false, true]) {
        for (const prompts of [false, true]) {
          for (const directives of [false, true]) {
            const settings = { ...watching, toasts, prompts, directives };
            const result = handleEvent(state(settings), event, facts, NOW, home);
            expect(result.prompted).toBe(false);
            expect(result.state.entry.pending).toEqual([]);
            expect(result.toasts).toHaveLength(toasts ? 1 : 0);
          }
        }
      }
    });

    it.each(changes)("passes over $kind on an item only a live peer watches", ({ event }) => {
      const result = handleEvent(state({ toasts: true }), event, facts, NOW, away);
      expect(result.toasts).toEqual([]);
      expect(result.heldBack).toBe(true);
      expect(result.state.entry.cursor).toBe(event.cursor);
      expect(result.state.entry.recent).toEqual([event.id]);
    });

    it.each(changes)("gives one toast for $kind on an item no session watches", ({ event }) => {
      const unwatched = { ...event, subject: { ...event.subject, number: "99" } };
      const result = handleEvent(state({ toasts: true }), unwatched, facts, NOW, away);
      expect(result.toasts).toHaveLength(1);
      expect(result.prompted).toBe(false);
    });

    it("gives nothing for a job change without a work item, in any session", () => {
      for (const routing of [undefined, home, away]) {
        const settings = { toasts: true, prompts: true, directives: true };
        const result = handleEvent(state(settings), keylessJobChanged(), facts, NOW, routing);
        expect(result.toasts).toEqual([]);
        expect(result.prompted).toBe(false);
        expect(result.state.entry.pending).toEqual([]);
      }
    });

    it("toasts an issue's close and the plane's change of its row both", () => {
      const closed = webhook({ id: "c-1", cursor: "c.1", event: "issues", action: "closed" });
      const first = handleEvent(state({ toasts: true }), closed, facts, NOW, home);
      const second = handleEvent(first.state, itemChanged(), facts, NOW, home);
      expect([...first.toasts, ...second.toasts]).toEqual([
        `mintswarm: ${closed.summary ?? ""}`,
        "mintswarm: plane.item_changed example/project#7",
      ]);
    });
  });
});
