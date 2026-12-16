import { describe, expect, it } from "vitest";
import { readEntry } from "../hooks/entry";
import { register } from "../hooks/session";
import { BATCH_CAP_MS, BATCH_MS } from "../hooks/supervisor";
import { FakeEngine, FakeHost, directivePending, flush, maintainerComment } from "./fake-mod";

const KEY = "session/session-a";

/** A started module on a fake `$`, with `MSW_SESSION_EVENTS` set to `events`. */
async function started(events = "prompts") {
  const engine = new FakeEngine(new FakeHost());
  engine.env.set("MSW_SESSION_EVENTS", events);
  const hooks = engine.hooks(register);
  await hooks.start({ isInteractive: true });
  const { host } = engine;
  const comes = async (id: string): Promise<void> => {
    host.child().line({ event: maintainerComment({ id }) });
    await host.advance(BATCH_MS);
  };
  const pending = (): string[] =>
    (readEntry(host.store.get(KEY), 0)?.pending ?? []).map((line) => line.id);
  return { engine, host, hooks, comes, pending };
}

describe("a submission", () => {
  it("carries wait: false, for an event and for a directive", async () => {
    const { engine, host, comes } = await started("prompts,directives");
    await comes("a");
    host.child().line({ event: directivePending() });
    await host.advance(BATCH_MS);
    expect(engine.requests.map((request) => request.wait)).toEqual([false, false]);
    expect(engine.requests[1]?.text).toContain("- directive-pending: ");
  });

  it("enters a running turn at its next step, and a line that comes before it goes in the next round", async () => {
    const { engine, comes, pending } = await started();
    engine.startTurn();
    await comes("a");
    expect(engine.requests).toHaveLength(1);
    await comes("b");
    expect(engine.requests).toHaveLength(1);
    expect(pending()).toEqual(["a", "b"]);
    await engine.step();
    expect(engine.isInTurn).toBe(true);
    expect(pending()).toEqual(["b"]);
    await engine.host.advance(BATCH_MS);
    expect(engine.requests).toHaveLength(2);
    expect(engine.requests[1]?.text).toContain("id b");
    expect(engine.requests[1]?.text).not.toContain("id a");
    await engine.step();
    expect(pending()).toEqual([]);
  });

  it("enters as the turn ends when no step comes", async () => {
    const { engine, comes, pending } = await started();
    engine.startTurn();
    await comes("a");
    expect(pending()).toEqual(["a"]);
    await engine.endTurn();
    expect(pending()).toEqual([]);
  });
});

describe("the person's own input", () => {
  /** A session with one refused line, which takes prompts again from now on. */
  async function refused() {
    const made = await started();
    made.host.answers.push({ dropped: "the session is stopped" });
    await made.comes("a");
    expect(made.pending()).toEqual(["a"]);
    return made;
  }

  it("sends refused lines again from composer, bridge and sdk", async () => {
    for (const kind of ["composer", "bridge", "sdk"]) {
      const { hooks, host, pending } = await refused();
      await hooks.prompt({ origin: { kind } }, {});
      await host.advance(BATCH_MS);
      expect(host.submissions, kind).toHaveLength(2);
      expect(pending(), kind).toEqual([]);
    }
  });

  it("is no other origin, no unknown one and no missing one", async () => {
    const kinds = [
      "plugin",
      "channel",
      "peer",
      "peer-send-message",
      "projects-relay",
      "coordinator",
      "scheduled-trigger",
      "task-notification",
      "auto-continuation",
      "observer",
      "observer-activity",
      "slack-ping",
      "unclassified",
      "a kind added later",
    ];
    const origins: unknown[] = [
      ...kinds.map((kind) => ({ kind })),
      { kind: "plugin", asUser: true },
      {},
      null,
      "composer",
      undefined,
    ];
    for (const origin of origins) {
      const { hooks, host, pending } = await refused();
      await hooks.prompt({ origin }, {});
      expect(host.armed(), JSON.stringify(origin)).toEqual([]);
      await host.advance(BATCH_CAP_MS);
      expect(host.submissions, JSON.stringify(origin)).toHaveLength(1);
      expect(pending(), JSON.stringify(origin)).toEqual(["a"]);
    }
  });

  it("does not count when the prompt was itself dropped", async () => {
    const { hooks, host } = await refused();
    await hooks.prompt({ origin: { kind: "composer" } }, { drop: "a hook refused it" });
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(1);
  });

  it("is answered with what next gave, before any submission is made", async () => {
    const { engine, hooks, host } = await refused();
    for (const entered of [{ turnId: "t1" }, { drop: "no" }, undefined]) {
      expect(await hooks.prompt({ origin: { kind: "composer" } }, entered)).toBe(entered);
      await flush();
      expect(engine.requests).toHaveLength(1);
    }
    await host.advance(BATCH_MS);
    expect(engine.requests).toHaveLength(2);
  });
});
