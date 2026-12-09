import { describe, expect, it } from "vitest";
import { COMMAND, fromPerson, parse, statusText } from "../hooks/command";
import { emptyEntry, readEntry } from "../hooks/entry";
import {
  DEFAULT_PLANE,
  chunkOf,
  planeUrl,
  register,
  serverName,
  submitAnswer,
  toolAnswer,
} from "../hooks/session";
import { FakeEngine, FakeHost, flush } from "./fake-mod";

const KEY = "session/session-a";

/** A started module on a fake `$`. */
async function started(setup: (engine: FakeEngine) => void = () => undefined) {
  const engine = new FakeEngine(new FakeHost());
  setup(engine);
  const hooks = engine.hooks(register);
  await hooks.start({ isInteractive: true });
  return {
    engine,
    host: engine.host,
    hooks,
    entry: () => readEntry(engine.host.store.get(KEY), 0),
  };
}

describe("the command's arguments", () => {
  it("parses toasts|prompts on|off and no argument", () => {
    expect(parse("")).toEqual({ kind: "status" });
    expect(parse("  ")).toEqual({ kind: "status" });
    expect(parse("prompts on")).toEqual({ kind: "set", setting: "prompts", on: true });
    expect(parse("Toasts  OFF")).toEqual({ kind: "set", setting: "toasts", on: false });
    for (const wrong of ["prompts", "prompts maybe", "toasts on now", "all on"]) {
      expect(parse(wrong)).toEqual({ kind: "usage" });
    }
  });
});

describe("person-only", () => {
  it("registers /msw-events at the session's start", async () => {
    const { engine } = await started();
    expect(engine.registered).toEqual([COMMAND]);
  });

  it("changes a setting on the person's own input", async () => {
    const { hooks, host, entry } = await started();
    const answer = await hooks.command({ args: "prompts on", origin: { kind: "sdk" } });
    expect(answer.text).toBe("mintswarm: prompts on for this session.");
    expect(entry()?.prompts).toBe(true);
    expect(host.children).toHaveLength(1);
    await hooks.command({ args: "toasts on", origin: { kind: "human" } });
    expect(entry()?.toasts).toBe(true);
  });

  it("refuses a call that did not come from the person, and changes no setting", async () => {
    for (const kind of [
      "plugin",
      "peer",
      "channel",
      "task-notification",
      "auto-continuation",
      "model",
    ]) {
      const { hooks, host, engine } = await started();
      const before = structuredClone(host.store.get(KEY));
      const answer = await hooks.command({ args: "prompts on", origin: { kind } });
      expect(answer.text, kind).toContain("refused and changed nothing");
      expect(host.store.get(KEY), kind).toEqual(before);
      expect(host.children, kind).toEqual([]);
      expect(engine.registered).toEqual([COMMAND]);
    }
  });

  it("reads a call with no origin, or the person's own kinds, as the person's", () => {
    expect(fromPerson(undefined)).toBe(true);
    expect(fromPerson({ kind: "sdk" })).toBe(true);
    expect(fromPerson({ kind: "human" })).toBe(true);
    expect(fromPerson({ kind: "plugin" })).toBe(false);
  });

  it("records a refused registration in lastError", async () => {
    const { entry } = await started((engine) => {
      engine.registerError = new Error("a command named msw-events is already registered");
    });
    expect(entry()?.lastError).toContain(
      "could not be registered: a command named msw-events is already registered",
    );
  });
});

describe("the status", () => {
  it("shows the settings, the listener, the cursor's age, the pending batch, lastError and the runner", async () => {
    const { hooks, host } = await started((engine) => {
      engine.host.store.set(KEY, {
        ...emptyEntry(engine.host.time),
        prompts: true,
        cursor: "epoch.3",
        cursor_at: engine.host.time - 90_000,
        pending: [
          { id: "a", text: "- a" },
          { id: "b", text: "- b", submitting: true },
        ],
        lastError: "the listener is reconnecting",
      });
      engine.host.answers.push({ dropped: "busy" });
    });
    host.runner = { ok: true, text: '{"plane_connection":"CONNECTED"}' };
    const text = (await hooks.command({ args: "", origin: { kind: "sdk" } })).text;
    expect(text).toContain("toasts: off; prompts: on");
    expect(text).toContain("listener: starting");
    expect(text).toMatch(/cursor: stored \d+ s ago/);
    expect(text).toContain("pending prompt lines: 2");
    expect(text).toContain("last error: the listener is reconnecting");
    expect(text).toContain('runner: {"plane_connection":"CONNECTED"}');
  });

  it("says when the runner's state cannot be read", async () => {
    const { hooks } = await started();
    const text = (await hooks.command({ args: "" })).text;
    expect(text).toContain("runner: unavailable (the runner daemon is not running)");
    expect(text).toContain("listener: off");
    expect(text).toContain("cursor: none");
  });

  it("formats the report with every field", () => {
    const text = statusText(
      { entry: { ...emptyEntry(0), toasts: true }, status: "connected", cursorAgeMs: 3 * 3600_000 },
      "stopped",
    );
    expect(text.split("\n")).toHaveLength(7);
    expect(text).toContain("stored 3 h ago");
  });
});

describe("the wiring", () => {
  it("calls the session MCP by the plugin's own name, and opens the repository's listener on the manifest's URL", async () => {
    const { hooks, engine, host } = await started();
    await hooks.command({ args: "prompts on" });
    expect(engine.servers).toEqual(["plugin:mintswarm-session-check:mintswarm-session"]);
    expect(host.child().argv).toEqual([
      "node",
      "/repo/build/mcp/session-plugin/listener.mjs",
      "--plane",
      "http://127.0.0.1:9999",
    ]);
    expect(serverName("mintswarm-session")).toBe("plugin:mintswarm-session:mintswarm-session");
    expect(host.checked).toEqual(["/repo/build/mcp/session-plugin/listener.mjs"]);
  });

  it("applies MSW_SESSION_EVENTS at the start of a fresh session", async () => {
    const { host, entry } = await started((engine) =>
      engine.env.set("MSW_SESSION_EVENTS", "prompts"),
    );
    expect(entry()?.prompts).toBe(true);
    expect(host.children).toHaveLength(1);
  });

  it("reads the listener's lines through $.process.read", async () => {
    const { hooks, host, entry } = await started();
    await hooks.command({ args: "prompts on" });
    host.child().line({ mark: { kind: "MARK_KIND_CAUGHT_UP", cursor: "epoch.12" } });
    await flush();
    expect(entry()?.cursor).toBe("epoch.12");
  });

  it("moves the entry when classic.SessionStart brings a new key, and keeps the listener across /clear", async () => {
    const { hooks, host, engine } = await started();
    await hooks.command({ args: "prompts on" });
    await hooks.end({ reason: "clear" });
    engine.sessionId = "session-b";
    await hooks.classicStart();
    expect(host.store.has(KEY)).toBe(false);
    expect(readEntry(host.store.get("session/session-b"), 0)?.prompts).toBe(true);
    expect(host.children).toHaveLength(1);
    expect(host.child().closed).toBe(false);
  });

  it("closes the listener when the session ends", async () => {
    const { hooks, host } = await started();
    await hooks.command({ args: "prompts on" });
    await hooks.end({ reason: "prompt_input_exit" });
    expect(host.child().closed).toBe(true);
  });
});

describe("adapting the mod API's answers", () => {
  it("reads process chunks, and an end in any form", () => {
    expect(chunkOf({ stream: "stdout", text: "a\n" })).toEqual({ kind: "stdout", text: "a\n" });
    expect(chunkOf({ stream: "stderr", text: "e" })).toEqual({ kind: "stderr", text: "e" });
    expect(chunkOf(null)).toEqual({ kind: "end" });
    expect(chunkOf(undefined)).toEqual({ kind: "end" });
    expect(chunkOf({ stream: "exit", code: 2 })).toEqual({ kind: "end", code: 2 });
    expect(chunkOf({ exitCode: 0 })).toEqual({ kind: "end", code: 0 });
  });

  it("reads tool answers and prompt answers", () => {
    expect(
      toolAnswer({
        content: [
          { type: "text", text: "a" },
          { type: "text", text: "b" },
        ],
      }),
    ).toEqual({ ok: true, text: "a\nb" });
    expect(toolAnswer({ content: [{ type: "text", text: "down" }], isError: true })).toEqual({
      ok: false,
      error: "down",
    });
    expect(toolAnswer("plain")).toEqual({ ok: true, text: "plain" });
    expect(submitAnswer({ drop: "over the cap" })).toEqual({ dropped: "over the cap" });
    expect(submitAnswer(undefined)).toEqual({ delivered: true });
  });

  it("reads the plane's URL from the option, the stored plugin config, the manifest, or the default", () => {
    const manifest = JSON.stringify({
      userConfig: { plane_watch_url: { default: "http://manifest" } },
    });
    const configs = {
      "mintswarm-session@mintswarm": { options: { plane_watch_url: "http://config" } },
    };
    expect(planeUrl("http://option", configs, "mintswarm-session", manifest)).toBe("http://option");
    expect(planeUrl(undefined, configs, "mintswarm-session", manifest)).toBe("http://config");
    expect(planeUrl(undefined, configs, "other", manifest)).toBe("http://manifest");
    expect(planeUrl("", undefined, "x", undefined)).toBe(DEFAULT_PLANE);
  });
});
