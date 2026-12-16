import { describe, expect, it } from "vitest";
import type { PendingLine } from "../hooks/api";
import { ADD_TOOL } from "../hooks/attention";
import { emptyEntry, readEntry } from "../hooks/entry";
import { RESUBMIT_NOTE } from "../hooks/render";
import { register } from "../hooks/session";
import { BATCH_CAP_MS, BATCH_MS } from "../hooks/supervisor";
import {
  FakeEngine,
  FakeHost,
  type Hooks,
  directivePending,
  flush,
  maintainerComment,
} from "./fake-mod";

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

describe("a hook", () => {
  const line = { id: "p", text: "- p" };

  it("has returned before the pending lines of a start run again in it are submitted", async () => {
    const url = "https://github.com/example/project/issues/7";
    const uses: ((hooks: Hooks) => Promise<unknown>)[] = [
      (hooks) => hooks.tool(ADD_TOOL, { url, why: "approval" }),
      (hooks) => hooks.command({ args: "toasts on", origin: { kind: "sdk" } }),
    ];
    for (const use of uses) {
      const engine = new FakeEngine(new FakeHost());
      const { host } = engine;
      host.store.set(KEY, { ...emptyEntry(host.time), prompts: true, pending: [line] });
      const get = host.storeGet.bind(host);
      host.storeGet = () => Promise.reject(new Error("store locked"));
      const hooks = engine.hooks(register);
      await hooks.start({ isInteractive: true });
      host.storeGet = get;
      await use(hooks);
      expect(engine.requests).toEqual([]);
      await host.advance(BATCH_MS);
      expect(engine.madeInHook).toEqual([false]);
      expect(readEntry(host.store.get(KEY), 0)?.pending).toEqual([]);
      expect(host.children).toHaveLength(1);
    }
  });

  it("has returned before session.start's pending lines are submitted, and then the listener opens", async () => {
    const engine = new FakeEngine(new FakeHost());
    const { host } = engine;
    host.store.set(KEY, { ...emptyEntry(host.time), prompts: true, pending: [line] });
    let pass: () => void = () => undefined;
    engine.passing = new Promise((resolve) => {
      pass = resolve;
    });
    const hooks = engine.hooks(register);
    const starting = hooks.start({ isInteractive: true });
    await host.advance(BATCH_CAP_MS);
    expect(engine.requests).toEqual([]);
    expect(host.children).toEqual([]);
    pass();
    await starting;
    expect(engine.madeInHook).toEqual([false]);
    expect(host.children).toHaveLength(1);
    expect(host.calls.indexOf("submit")).toBeLessThan(host.calls.indexOf("open"));
  });

  describe("of another plugin that holds session.start up for longer than a batch", () => {
    /** A start with `pending` stored, whose hook returns only once `pass` is called. */
    async function held(pending: PendingLine[]) {
      const engine = new FakeEngine(new FakeHost());
      const { host } = engine;
      host.store.set(KEY, { ...emptyEntry(host.time), prompts: true, pending });
      let pass: () => void = () => undefined;
      engine.passing = new Promise((resolve) => {
        pass = resolve;
      });
      const hooks = engine.hooks(register);
      const starting = hooks.start({ isInteractive: true });
      await flush();
      return { engine, host, hooks, starting, pass };
    }

    it("submits nothing on a classic.SessionStart, with the same key or a new one, until it returns", async () => {
      for (const id of ["session-a", "session-b"]) {
        const { engine, host, hooks, starting, pass } = await held([line]);
        engine.sessionId = id;
        const classic = hooks.classicStart();
        await host.advance(BATCH_CAP_MS);
        expect(engine.requests, id).toEqual([]);
        pass();
        await Promise.all([starting, classic]);
        await host.advance(BATCH_CAP_MS);
        expect(engine.madeInHook, id).toEqual([false]);
        expect(readEntry(host.store.get(`session/${id}`), 0)?.pending, id).toEqual([]);
        expect(host.children, id).toHaveLength(1);
      }
    });

    it("submits nothing on the person's prompt until it returns", async () => {
      const { engine, host, hooks, starting, pass } = await held([line]);
      const prompt = hooks.prompt({ origin: { kind: "composer" } }, {});
      await host.advance(BATCH_CAP_MS);
      expect(engine.requests).toEqual([]);
      pass();
      await Promise.all([starting, prompt]);
      await host.advance(BATCH_CAP_MS);
      expect(engine.madeInHook).toEqual([false]);
      expect(readEntry(host.store.get(KEY), 0)?.pending).toEqual([]);
    });

    it("sends an event that came meanwhile once it returns", async () => {
      const { engine, host, starting, pass } = await held([]);
      host.child().line({ event: maintainerComment({ id: "a" }) });
      await host.advance(BATCH_CAP_MS);
      expect(engine.requests).toEqual([]);
      pass();
      await starting;
      await host.advance(BATCH_MS);
      expect(engine.madeInHook).toEqual([false]);
      expect(readEntry(host.store.get(KEY), 0)?.pending).toEqual([]);
    });
  });

  it("leaves the may-repeat note on a line in flight when the version check stops the start", async () => {
    // The line goes out as the hook returns, or through a classic.SessionStart after it.
    for (const classic of [false, true]) {
      const engine = new FakeEngine(new FakeHost());
      const { host } = engine;
      host.versionText = "2.1.0";
      const flying = { ...line, submitting: true };
      host.store.set(KEY, { ...emptyEntry(host.time), prompts: true, pending: [flying] });
      const hooks = engine.hooks(register);
      await hooks.start({ isInteractive: true });
      expect(engine.requests).toEqual([]);
      if (classic) {
        engine.sessionId = "session-b";
        await hooks.classicStart();
      }
      await host.advance(BATCH_MS);
      expect(engine.requests).toHaveLength(1);
      expect(engine.requests[0]?.text).toContain(`${RESUBMIT_NOTE}\n${line.text}`);
    }
  });

  it("leaves the start to finish when classic.SessionStart comes before it has", async () => {
    const engine = new FakeEngine(new FakeHost());
    const { host } = engine;
    host.store.set(KEY, { ...emptyEntry(host.time), prompts: true, pending: [line] });
    let pass: () => void = () => undefined;
    engine.passing = new Promise((resolve) => {
      pass = resolve;
    });
    const hooks = engine.hooks(register);
    const starting = hooks.start({ isInteractive: true });
    await flush();
    const classic = hooks.classicStart();
    await flush();
    expect(host.children).toEqual([]);
    pass();
    await Promise.all([starting, classic]);
    await host.advance(BATCH_CAP_MS);
    expect(engine.requests).toHaveLength(1);
    expect(host.children).toHaveLength(1);
  });
});

describe("a second session.start", () => {
  it("that fails leaves the supervisor before it working", async () => {
    const { engine, hooks, host } = await started();
    const id = engine.sessionId;
    const make = engine.engine.bind(engine);
    let fails = true;
    engine.engine = () => {
      const $ = make();
      return {
        ...$,
        session: {
          ...$.session,
          id: () => (fails ? Promise.reject(new Error("no id")) : Promise.resolve(id)),
        },
      };
    };
    await hooks.start({ isInteractive: true });
    fails = false;
    expect(host.logs.some((log) => log.includes("no id"))).toBe(true);
    await hooks.classicStart();
    const answer = await hooks.command({ args: "toasts on", origin: { kind: "sdk" } });
    expect(answer.text).toBe("mintswarm: toasts on for this session.");
    expect(host.children.filter((child) => !child.closed)).toHaveLength(1);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
  });

  it("that works leaves one listener open", async () => {
    const { hooks, host } = await started();
    await hooks.start({ isInteractive: true });
    expect(host.children.map((child) => child.closed)).toEqual([true, false]);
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
