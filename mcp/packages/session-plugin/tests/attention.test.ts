import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  ADD,
  ADD_TOOL,
  COMMAND,
  NOT_STARTED,
  PANE,
  PLUGIN,
  REMOVE,
  REMOVE_TOOL,
  UNREAD,
  WAITING_FOR_RUNNER,
  engineRows,
  oneLine,
  shortLabel,
  statusTree,
} from "../hooks/attention";
import type { On } from "../hooks/api";
import { emptyEntry, markItem, readEntry, unmarkItem } from "../hooks/entry";
import { register } from "../hooks/session";
import { WATCH_ADD, WATCH_REMOVE } from "../hooks/watch";
import {
  FakeEngine,
  FakeHost,
  STATUS_MARKER,
  flush,
  type FakeElement,
  type StatusLineCall,
} from "./fake-mod";

const KEY = "session/session-a";
const PLAN = "https://github.com/example/project/issues/7";
const PR = "https://github.com/example/project/pull/8";
const PANE_EVENT = { component: "Pane", requestId: PANE } as const;

/** A started module on a fake `$`. */
async function started(
  setup: (engine: FakeEngine) => void = () => undefined,
  module: (on: On) => void = register,
) {
  const engine = new FakeEngine(new FakeHost());
  setup(engine);
  const hooks = engine.hooks(module);
  await hooks.start({ isInteractive: true });
  return {
    engine,
    host: engine.host,
    hooks,
    entry: () => readEntry(engine.host.store.get(KEY), 0),
  };
}

/** Every text an element tree holds, depth first. */
function texts(node: unknown): string[] {
  if (typeof node === "string") {
    return [node];
  }
  if (Array.isArray(node)) {
    return node.flatMap(texts);
  }
  if (typeof node === "object" && node !== null && "props" in node) {
    return texts((node as FakeElement).props["children"]);
  }
  return [];
}

/** Every element of `type` in a tree, depth first. */
function elements(node: unknown, type: string): FakeElement[] {
  if (Array.isArray(node)) {
    return node.flatMap((child) => elements(child, type));
  }
  if (typeof node === "object" && node !== null && "props" in node) {
    const element = node as FakeElement;
    return [
      ...(element.type === type ? [element] : []),
      ...elements(element.props["children"], type),
    ];
  }
  return [];
}

/** The labels of the attention row's links, or nothing when the hook answered the engine's line. */
function rowLabels(call: StatusLineCall): string[] {
  if (call.tree === STATUS_MARKER) {
    return [];
  }
  return elements(call.tree, "Link").flatMap((link) => texts(link.props["children"]));
}

describe("the module before it starts", () => {
  it("denies both tools, and the pane and /msw-attention say it has not started", async () => {
    vi.resetModules();
    const fresh = (await import("../hooks/session")) as { register: (on: On) => void };
    const engine = new FakeEngine(new FakeHost());
    const hooks = engine.hooks(fresh.register);
    expect(await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" })).toEqual({
      deny: `mintswarm: ${NOT_STARTED}`,
    });
    expect(await hooks.tool(REMOVE_TOOL, { url: PLAN })).toEqual({
      deny: `mintswarm: ${NOT_STARTED}`,
    });
    expect(texts(await hooks.render(PANE_EVENT))).toEqual([`mintswarm: ${NOT_STARTED}`]);
    expect((await hooks.command({ args: "" }, COMMAND)).text).toBe(`/${COMMAND}: ${NOT_STARTED}`);
    expect((await hooks.statusLine({ text: "branch main" })).tree).toBe(STATUS_MARKER);
    expect(engine.host.store.size).toBe(0);
  });
});

describe("the status pin", () => {
  it("is cleared when the module starts", async () => {
    const engine = new FakeEngine(new FakeHost());
    const hooks = engine.hooks(register);
    await hooks.start({});
    expect(engine.statuses).toEqual([undefined]);
  });

  it("does not stop the start when the engine refuses to clear it", async () => {
    const engine = new FakeEngine(new FakeHost());
    engine.statusError = new Error("no status pin here");
    const hooks = engine.hooks(register);
    await hooks.start({});
    expect(engine.statuses).toEqual([]);
    expect(engine.tools.map((tool) => tool.name)).toEqual([ADD, REMOVE, WATCH_ADD, WATCH_REMOVE]);
    expect(engine.registered).toContain(COMMAND);
    expect(engine.host.logs.filter((text) => text.includes("could not start"))).toEqual([]);
  });
});

describe("the tools", () => {
  it("are registered at the session's start with their schemas in the prompt", async () => {
    const { engine, entry } = await started();
    expect(engine.tools.map((tool) => tool.name)).toEqual([ADD, REMOVE, WATCH_ADD, WATCH_REMOVE]);
    expect(engine.tools.every((tool) => !tool.isDeferred)).toBe(true);
    expect(entry()?.lastError).toBeUndefined();
  });

  it("are listed under the manifest's plugin name", () => {
    const manifest = JSON.parse(
      readFileSync(
        fileURLToPath(new URL("../.claude-plugin/plugin.json", import.meta.url)),
        "utf8",
      ),
    ) as { name: string };
    expect(manifest.name).toBe(PLUGIN);
    expect(ADD_TOOL).toBe(`mcp__${PLUGIN}__${ADD}`);
    expect(REMOVE_TOOL).toBe(`mcp__${PLUGIN}__${REMOVE}`);
  });

  it("notes a tool the host listed under another name", async () => {
    const { entry } = await started((engine) => {
      engine.toolName = (name) => (name === REMOVE ? name : `mcp__${PLUGIN}__${name}`);
    });
    expect(entry()?.lastError).toContain(`registered as ${REMOVE}, not ${REMOVE_TOOL}`);
  });

  it("notes a refused tool registration", async () => {
    const { entry } = await started((engine) => {
      engine.toolError = new Error("the session is not bound");
    });
    expect(entry()?.lastError).toContain("could not be registered: the session is not bound");
  });

  it("adds an item to the session's entry, opens the pane and draws it again", async () => {
    const { hooks, engine, host, entry } = await started();
    expect(host.redraws).toBe(1);
    const answer = await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    expect(answer).toEqual({
      result: `${PLAN} was added to the attention list; 1 item waits.`,
    });
    expect(entry()?.attention?.map(({ url, why }) => ({ url, why }))).toEqual([
      { url: PLAN, why: "plan approval" },
    ]);
    expect(typeof entry()?.attention?.[0]?.at).toBe("number");
    expect(engine.opened).toEqual([PANE]);
    expect(host.redraws).toBe(2);
  });

  it("replaces the item of a URL already listed, in place", async () => {
    const { hooks, entry } = await started();
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    await hooks.tool(ADD_TOOL, { url: PR, why: "ready PR" });
    const answer = await hooks.tool(ADD_TOOL, { url: PLAN, why: "escalated:\nno answer" });
    expect(answer).toEqual({
      result: `${PLAN} was replaced on the attention list; 2 items wait.`,
    });
    expect(entry()?.attention?.map((item) => [item.url, item.why])).toEqual([
      [PLAN, "escalated: no answer"],
      [PR, "ready PR"],
    ]);
  });

  it("removes an item, and a URL not listed changes nothing and stores nothing", async () => {
    const { hooks, host, entry } = await started();
    const redraws = host.redraws;
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    expect(await hooks.tool(REMOVE_TOOL, { url: PLAN })).toEqual({
      result: `${PLAN} was removed from the attention list; 0 items wait.`,
    });
    expect(entry()?.attention).toEqual([]);
    expect(await hooks.tool(REMOVE_TOOL, { url: PR })).toEqual({
      result: `${PR} was not on the attention list; 0 items wait.`,
    });
    expect(entry()?.attention).toEqual([]);
    expect(host.redraws).toBe(redraws + 2);
  });

  it("denies a call without its inputs", async () => {
    const { hooks, host } = await started();
    const before = structuredClone(host.store.get(KEY));
    expect(await hooks.tool(ADD_TOOL, { url: PLAN })).toHaveProperty("deny");
    expect(await hooks.tool(ADD_TOOL, { why: "plan approval" })).toHaveProperty("deny");
    expect(await hooks.tool(REMOVE_TOOL, { url: 7 })).toHaveProperty("deny");
    for (const url of ["#1669", "github.com/example/project/issues/7", "http://example.com/7"]) {
      expect(await hooks.tool(ADD_TOOL, { url, why: "plan approval" }), url).toHaveProperty("deny");
    }
    expect(host.store.get(KEY)).toEqual(before);
  });

  it("refuses a change while the stored entry cannot be read, and stores nothing", async () => {
    const { hooks, host } = await started((engine) => {
      engine.host.storeGet = () => Promise.reject(new Error("store locked"));
    });
    const redraws = host.redraws;
    const answer = await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    expect(answer).toHaveProperty("deny");
    expect((answer as { deny: string }).deny).toContain("cannot be read");
    expect(host.store.has(KEY)).toBe(false);
    expect(host.redraws).toBe(redraws);
  });

  it("keeps the list when /clear moves the entry to a new key", async () => {
    const { hooks, engine, host } = await started();
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    await hooks.end({ reason: "clear" });
    engine.sessionId = "session-b";
    await hooks.classicStart();
    expect(host.store.has(KEY)).toBe(false);
    expect(readEntry(host.store.get("session/session-b"), 0)?.attention?.[0]?.url).toBe(PLAN);
  });
});

describe("the entry's attention list", () => {
  it("leaves out malformed items", () => {
    const entry = readEntry(
      {
        attention: [
          { url: PLAN, why: "plan approval", at: 1 },
          { url: PR, why: "ready PR" },
          { url: 8, why: "ready PR", at: 2 },
          "nothing",
        ],
      },
      0,
    );
    expect(entry?.attention).toEqual([{ url: PLAN, why: "plan approval", at: 1 }]);
  });

  it("is absent from an entry that never had one", () => {
    expect(readEntry({}, 0)).not.toHaveProperty("attention");
  });

  it("stays absent when a URL is removed from an entry with no list", () => {
    const entry = unmarkItem(emptyEntry(0), PLAN, 5);
    expect(entry).not.toHaveProperty("attention");
    expect(entry.touched_at).toBe(5);
  });

  it("stores nothing and draws nothing when an unlisted URL is removed from an entry with no list", async () => {
    const { hooks, host, entry } = await started();
    const writes = host.calls.filter((call) => call === "storeSet").length;
    const redraws = host.redraws;
    await hooks.tool(REMOVE_TOOL, { url: PLAN });
    expect(host.calls.filter((call) => call === "storeSet").length).toBe(writes);
    expect(host.redraws).toBe(redraws);
    expect(entry()).not.toHaveProperty("attention");
  });

  it("adds, replaces and removes by URL", () => {
    const one = markItem(emptyEntry(0), { url: PLAN, why: "a", at: 1 }, 1);
    const two = markItem(one, { url: PR, why: "b", at: 2 }, 2);
    const replaced = markItem(two, { url: PLAN, why: "c", at: 3 }, 3);
    expect(replaced.attention?.map((item) => item.why)).toEqual(["c", "b"]);
    expect(unmarkItem(replaced, PLAN, 4).attention?.map((item) => item.url)).toEqual([PR]);
    expect(unmarkItem(replaced, "elsewhere", 4).attention).toEqual(replaced.attention);
  });

  it("makes text one line", () => {
    expect(oneLine("  plan\n\tapproval\u0007 ")).toBe("plan approval");
    expect(oneLine("plan\u0085approval\u009b")).toBe("plan approval");
  });
});

describe("the pane", () => {
  it("draws one row per item with a short link, its reason and a Dismiss button", async () => {
    const { hooks } = await started();
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    await hooks.tool(ADD_TOOL, { url: PR, why: "ready PR" });
    const tree = await hooks.render(PANE_EVENT);
    expect(texts(tree)).toEqual(["#7", "plan approval", "Dismiss", "PR#8", "ready PR", "Dismiss"]);
    const links = elements(tree, "Link");
    expect(links.map((link) => [link.props["href"], link.props["children"]])).toEqual([
      [PLAN, "#7"],
      [PR, "PR#8"],
    ]);
    expect(elements(tree, "Text").map((text) => text.props["wrap"])).toEqual([
      "truncate",
      "truncate",
    ]);
    const rows = elements(tree, "Box").filter((box) => box.props["flexDirection"] === "row");
    const cells = rows.map((row) =>
      (row.props["children"] as FakeElement[]).map((cell) => [
        cell.type,
        cell.props["flexGrow"],
        cell.props["flexShrink"],
      ]),
    );
    expect(cells).toEqual([
      [
        ["Box", undefined, 0],
        ["Box", 1, 1],
        ["Button", undefined, undefined],
      ],
      [
        ["Box", undefined, 0],
        ["Box", 1, 1],
        ["Button", undefined, undefined],
      ],
    ]);
    expect(elements(tree, "Button").map((button) => button.props["key"])).toEqual([PLAN, PR]);
  });

  it("draws one line when nothing waits", async () => {
    const { hooks } = await started();
    expect(texts(await hooks.render(PANE_EVENT))).toEqual(["Nothing waits on the maintainer."]);
  });

  it("removes an item when Dismiss is pressed, and draws again", async () => {
    const { hooks, host, entry } = await started();
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    await hooks.tool(ADD_TOOL, { url: PR, why: "ready PR" });
    const [first] = elements(await hooks.render(PANE_EVENT), "Button");
    const redraws = host.redraws;
    await (first?.props["onPress"] as () => Promise<unknown>)();
    expect(entry()?.attention?.map((item) => item.url)).toEqual([PR]);
    expect(host.redraws).toBe(redraws + 1);
  });

  it("opens on /msw-attention", async () => {
    const { hooks, engine } = await started();
    const answer = await hooks.command({ args: "" }, COMMAND);
    expect(answer.text).toBe("mintswarm: the attention pane is open; 0 items wait.");
    expect(engine.opened).toEqual([PANE]);
  });

  it("says when /msw-attention's pane is not placed, with the reason", async () => {
    const { hooks } = await started((engine) => {
      engine.openAnswer = () => Promise.resolve({ isPlaced: false, reason: "too narrow" });
    });
    const answer = await hooks.command({ args: "" }, COMMAND);
    expect(answer.text).toBe(
      "mintswarm: the attention pane is not placed yet: too narrow; 0 items wait.",
    );
  });

  it("says when /msw-attention's open failed, with its message", async () => {
    const { hooks } = await started((engine) => {
      engine.openAnswer = () => Promise.reject(new Error("the pane is held by another plugin"));
    });
    const answer = await hooks.command({ args: "" }, COMMAND);
    expect(answer.text).toBe(
      "mintswarm: the attention pane could not be opened: the pane is held by another plugin; 0 items wait.",
    );
  });

  it("draws the unread line until the start has read the stored list, then draws it again", async () => {
    const engine = new FakeEngine(new FakeHost());
    const host = engine.host;
    host.store.set(KEY, {
      ...emptyEntry(host.time),
      attention: [{ url: PLAN, why: "plan approval", at: 1 }],
    });
    const get = host.storeGet.bind(host);
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    host.storeGet = async (key) => {
      if (key === KEY) {
        await gate;
      }
      return get(key);
    };
    const hooks = engine.hooks(register);
    await hooks.start({ isInteractive: true });
    expect(texts(await hooks.render(PANE_EVENT))).toEqual([`mintswarm: ${UNREAD}`]);
    const redraws = host.redraws;
    release();
    await flush();
    expect(host.redraws).toBeGreaterThan(redraws);
    expect(texts(await hooks.render(PANE_EVENT))).toEqual(["#7", "plan approval", "Dismiss"]);
  });

  it("records a failed open after an add, and says so in the tool's result", async () => {
    const { hooks, entry } = await started((engine) => {
      engine.openAnswer = () => Promise.reject(new Error("the pane is held by another plugin"));
    });
    const answer = await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    expect(answer).toEqual({
      result: `${PLAN} was added to the attention list; 1 item waits. The attention pane could not be opened: the pane is held by another plugin`,
    });
    expect(entry()?.attention?.map((item) => item.url)).toEqual([PLAN]);
    expect(entry()?.lastError).toBe(
      "the attention pane could not be opened: the pane is held by another plugin",
    );
  });

  it("records a failed open at the start with a stored list", async () => {
    const { entry } = await started((engine) => {
      engine.host.store.set(KEY, {
        ...emptyEntry(engine.host.time),
        attention: [{ url: PLAN, why: "plan approval", at: 1 }],
      });
      engine.openAnswer = () => Promise.reject(new Error("no surface"));
    });
    expect(entry()?.lastError).toBe("the attention pane could not be opened: no surface");
  });

  it("records a refused redraw", async () => {
    const { hooks, entry } = await started((engine) => {
      engine.invalidateError = new TypeError("$.ui.invalidate is not a function");
    });
    expect(entry()?.lastError).toContain("the attention pane could not be drawn again");
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    expect(entry()?.attention?.map((item) => item.url)).toEqual([PLAN]);
    expect(entry()?.lastError).toBe(
      "the attention pane could not be drawn again: $.ui.invalidate is not a function",
    );
  });

  it("draws the status line's row after an add, follows a replace and removes, and draws the engine's line alone when nothing waits", async () => {
    const { hooks } = await started();
    expect((await hooks.statusLine()).tree).toBe(STATUS_MARKER);
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    expect(rowLabels(await hooks.statusLine())).toEqual(["#7"]);
    await hooks.tool(ADD_TOOL, { url: PR, why: "ready PR" });
    expect(rowLabels(await hooks.statusLine())).toEqual(["#7", "PR#8"]);
    await hooks.tool(ADD_TOOL, { url: PR, why: "escalated" });
    expect(rowLabels(await hooks.statusLine())).toEqual(["#7", "PR#8"]);
    await hooks.tool(REMOVE_TOOL, { url: PLAN });
    expect(rowLabels(await hooks.statusLine())).toEqual(["PR#8"]);
    await hooks.tool(REMOVE_TOOL, { url: PR });
    expect((await hooks.statusLine()).tree).toBe(STATUS_MARKER);
  });

  it("keeps a statusLine command's output as the engine draws it, above the row", async () => {
    const { hooks } = await started();
    await hooks.tool(ADD_TOOL, { url: PLAN, why: "plan approval" });
    const call = await hooks.statusLine({ text: "branch main" });
    expect(call.seen?.props.text).toBe("branch main");
    const [column] = elements(call.tree, "Box");
    expect((column?.props["children"] as unknown[])[0]).toBe(STATUS_MARKER);
    const unchanged = await hooks.statusLine({ text: "branch main", maxRows: 1 });
    expect(unchanged.seen?.props.text).toBe("branch main");
    expect(unchanged.tree).toBe(STATUS_MARKER);
  });

  it("draws the row at the start from a stored list, keeps it after /clear, and drops it when the session ends", async () => {
    const { hooks } = await started((engine) => {
      engine.host.store.set(KEY, {
        ...emptyEntry(engine.host.time),
        attention: [{ url: PLAN, why: "plan approval", at: 1 }],
      });
    });
    expect(rowLabels(await hooks.statusLine())).toEqual(["#7"]);
    await hooks.end({ reason: "clear" });
    expect(rowLabels(await hooks.statusLine())).toEqual(["#7"]);
    await hooks.end({ reason: "exit" });
    expect((await hooks.statusLine()).tree).toBe(STATUS_MARKER);
  });

  it("draws the unread line when the stored entry cannot be read", async () => {
    const { hooks } = await started((engine) => {
      engine.host.storeGet = () => Promise.reject(new Error("store locked"));
    });
    expect(texts(await hooks.render(PANE_EVENT))).toEqual([`mintswarm: ${UNREAD}`]);
  });

  it("draws the list again once a retried start reads the stored entry", async () => {
    let locked = true;
    const { hooks, host } = await started((engine) => {
      const host = engine.host;
      host.store.set(KEY, {
        ...emptyEntry(host.time),
        attention: [{ url: PLAN, why: "plan approval", at: 1 }],
      });
      const get = host.storeGet.bind(host);
      host.storeGet = (key) =>
        locked && key === KEY ? Promise.reject(new Error("store locked")) : get(key);
    });
    expect(texts(await hooks.render(PANE_EVENT))).toEqual([`mintswarm: ${UNREAD}`]);
    locked = false;
    const redraws = host.redraws;
    expect(await hooks.tool(REMOVE_TOOL, { url: PR })).toEqual({
      result: `${PR} was not on the attention list; 1 item waits.`,
    });
    expect(host.redraws).toBe(redraws + 1);
    expect(texts(await hooks.render(PANE_EVENT))).toEqual(["#7", "plan approval", "Dismiss"]);
  });

  it("opens at the session's start when the stored list is not empty, and not when it is", async () => {
    const empty = await started();
    expect(empty.engine.opened).toEqual([]);
    const stored = await started((engine) => {
      engine.host.store.set(KEY, {
        ...emptyEntry(engine.host.time),
        attention: [{ url: PLAN, why: "plan approval", at: 1 }],
      });
    });
    expect(stored.engine.opened).toEqual([PANE]);
  });
});

describe("the short label", () => {
  it("is #N for an issue and PR#N for a pull request", () => {
    expect(shortLabel("https://github.com/example/project/issues/1710")).toBe("#1710");
    expect(shortLabel("https://github.com/example/project/pull/1711")).toBe("PR#1711");
    expect(shortLabel("https://github.com/example/project/issues/1710/")).toBe("#1710");
    expect(shortLabel("https://github.com/example/project/pull/1711/")).toBe("PR#1711");
  });

  it("keeps the same label for a URL with a fragment", () => {
    expect(shortLabel("https://github.com/example/project/issues/1710#issuecomment-123")).toBe(
      "#1710",
    );
    expect(shortLabel("https://github.com/example/project/pull/1711#discussion_r456")).toBe(
      "PR#1711",
    );
  });

  it("is the URL itself for any other https URL", () => {
    for (const url of [
      "https://example.com/issues/7",
      "https://github.com/example/project",
      "https://github.com/example/project/pull/8/files",
      "https://github.com/example/project/issues/new",
      "https://github.com/example/project/issues/7?q=open",
      "https://claude.ai/code/session_1",
    ]) {
      expect(shortLabel(url), url).toBe(url);
    }
  });
});

describe("the status line", () => {
  const OTHER = "https://example.com/runs/9";
  const ENGINE = Object.freeze({ type: "engine" });
  const item = (url: string, at: number) => ({ url, why: "asked", at });
  const elementsOf = () =>
    new FakeEngine().engine().ui.resolve({ component: "Pane", requestId: "x" });
  const tree = (
    items: readonly ReturnType<typeof item>[],
    waitingForRunner = false,
    props: { text: string | null; maxRows: number } = { text: null, maxRows: 5 },
  ) => statusTree(elementsOf(), ENGINE, { items, waitingForRunner }, props);
  const row = (node: unknown): FakeElement => {
    const [column, inner] = elements(node, "Box");
    expect(column?.props["flexDirection"]).toBe("column");
    expect((column?.props["children"] as unknown[])[0]).toBe(ENGINE);
    if (inner === undefined) {
      throw new Error("no attention row");
    }
    expect(inner.props["flexDirection"]).toBe("row");
    return inner;
  };

  it("is the engine's line alone when nothing waits and no wait is reported", () => {
    expect(tree([])).toBe(ENGINE);
  });

  it("links each item by its short label, in list order, with no markdown syntax", () => {
    const links = elements(row(tree([item(PLAN, 1), item(PR, 2), item(OTHER, 3)])), "Link");
    expect(links.map((link) => link.props["href"])).toEqual([PLAN, PR, OTHER]);
    expect(links.map((link) => link.props["children"])).toEqual(["#7", "PR#8", OTHER]);
    for (const text of texts(tree([item(PLAN, 1), item(PR, 2), item(OTHER, 3)]))) {
      expect(text).not.toMatch(/\[|\]\(|\)/);
    }
  });

  it("puts the dim runner notice first, alone when nothing waits", () => {
    const alone = row(tree([], true));
    expect(alone.props["children"]).toEqual([
      { type: "Text", props: { dimColor: true, children: WAITING_FOR_RUNNER } },
    ]);
    const both = row(tree([item(PLAN, 1)], true)).props["children"] as FakeElement[];
    expect(both.map((child) => child.type)).toEqual(["Text", "Link"]);
    expect(both[0]?.props["dimColor"]).toBe(true);
  });

  it("adds the row only when maxRows leaves room under the engine's lines", () => {
    const items = [item(PLAN, 1)];
    expect(tree(items, false, { text: null, maxRows: 0 })).toBe(ENGINE);
    expect(tree(items, false, { text: null, maxRows: 1 })).not.toBe(ENGINE);
    expect(tree(items, false, { text: "a\nb", maxRows: 2 })).toBe(ENGINE);
    expect(tree(items, false, { text: "a\nb", maxRows: 3 })).not.toBe(ENGINE);
    expect(tree(items, false, { text: "a\n", maxRows: 2 })).not.toBe(ENGINE);
  });

  it("counts the engine's rows from the command's output", () => {
    expect(engineRows(null)).toBe(0);
    expect(engineRows("")).toBe(0);
    expect(engineRows("a")).toBe(1);
    expect(engineRows("a\n")).toBe(1);
    expect(engineRows("a\nb")).toBe(2);
  });
});
