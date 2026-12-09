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
  type LineState,
} from "../hooks/entry";
import { maintainerComment } from "./fake-mod";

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
        cursor: "epoch.5",
        cursor_at: 5,
        pending: [{ id: "a", text: "- a", submitting: true, refused: 1 }, { id: 3 }, "junk"],
        recent: ["x", 4, "y"],
        lastError: "boom",
        touched_at: 7,
      },
      NOW,
    );
    expect(entry).toEqual({
      toasts: true,
      cursor: "epoch.5",
      cursor_at: 5,
      pending: [{ id: "a", text: "- a", submitting: true, refused: 1 }],
      recent: ["x", "y"],
      lastError: "boom",
      touched_at: 7,
    });
    expect(readEntry("not an entry", NOW)).toBeUndefined();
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
  it("names toasts, prompts, both or none", () => {
    expect(envSettings("prompts")).toEqual({ toasts: false, prompts: true });
    expect(envSettings(" Toasts , prompts ")).toEqual({ toasts: true, prompts: true });
    expect(envSettings("none")).toEqual({ toasts: false, prompts: false });
    expect(envSettings("")).toEqual({});
    expect(envSettings(undefined)).toEqual({});
  });

  it("gives a fresh entry its settings", () => {
    const entry = applyEnv(emptyEntry(NOW), "prompts");
    expect(entry.prompts).toBe(true);
    expect(entry.toasts).toBe(false);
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
