import { describe, expect, it } from "vitest";
import type { Entry } from "../hooks/api";
import { emptyEntry, readEntry } from "../hooks/entry";
import { RESUBMIT_NOTE } from "../hooks/render";
import {
  BATCH_CAP_MS,
  BATCH_MS,
  MIN_VERSION,
  Supervisor,
  atLeast,
  backoffMs,
  parseFacts,
  splitLines,
  type SupervisorOptions,
} from "../hooks/supervisor";
import { FakeHost, flush, maintainerComment } from "./fake-mod";

const LISTENER = "/repo/build/mcp/session-plugin/listener.mjs";
const KEY = "session/s1";

function make(
  options: Partial<SupervisorOptions> & { stored?: Partial<Entry>; host?: FakeHost } = {},
) {
  const host = options.host ?? new FakeHost();
  if (options.stored !== undefined) {
    host.store.set(KEY, { ...emptyEntry(host.time), ...options.stored });
  }
  const supervisor = new Supervisor({
    host,
    session: "s1",
    interactive: true,
    listener: LISTENER,
    plane: "http://plane",
    env: undefined,
    random: () => 0,
    ...options,
  });
  const stored = (): Entry => {
    const entry = readEntry(host.store.get(KEY), host.time);
    if (entry === undefined) {
      throw new Error("no entry stored");
    }
    return entry;
  };
  return { host, supervisor, stored };
}

async function begun(options: Parameters<typeof make>[0] = {}) {
  const made = make(options);
  await made.supervisor.begin();
  await flush();
  return made;
}

const caughtUp = { mark: { kind: "MARK_KIND_CAUGHT_UP" as const, cursor: "epoch.0" } };

describe("with both settings off", () => {
  it("runs no listener and shows or submits nothing", async () => {
    for (const stored of [undefined, { toasts: false, prompts: false }]) {
      const { host, supervisor } = await begun(stored === undefined ? {} : { stored });
      expect(host.calls).not.toContain("open");
      expect(host.calls).not.toContain("toast");
      expect(host.calls).not.toContain("submit");
      expect(supervisor.report().status).toBe("off");
    }
  });
});

describe("starting the listener", () => {
  it("opens it at the head on the first setting on, and after the stored cursor on a reload", async () => {
    const fresh = await begun();
    await fresh.supervisor.set("prompts", true);
    await flush();
    expect(fresh.host.child().argv).toEqual(["node", LISTENER, "--plane", "http://plane"]);

    const reload = await begun({ stored: { prompts: true, cursor: "epoch.41", cursor_at: 1 } });
    expect(reload.host.child().argv).toEqual([
      "node",
      LISTENER,
      "--plane",
      "http://plane",
      "--after",
      "epoch.41",
    ]);
  });

  it("reads the project facts before every start", async () => {
    const { host } = await begun({ stored: { prompts: true } });
    expect(host.calls.indexOf("callTool:project_facts")).toBeLessThan(host.calls.indexOf("open"));
    host.child().exit(1);
    await host.advance(1000);
    expect(host.calls.filter((call) => call === "callTool:project_facts")).toHaveLength(2);
    expect(host.children).toHaveLength(2);
  });

  it("calls only the session MCP's project_facts and runner_status, and nothing on the network", async () => {
    const { host } = await begun({ stored: { prompts: true, toasts: true } });
    host.child().line({ server: { retention: { maxAge: "60s" } } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment() });
    await host.advance(BATCH_MS);
    const allowed = new Set<string>([
      "now",
      "after",
      "version",
      "storeGet",
      "storeSet",
      "storeDelete",
      "storeKeys",
      "exists",
      "open",
      "callTool",
      "callTool:project_facts",
      "toast",
      "log",
      "submit",
      "hold",
    ]);
    expect(host.calls.filter((call) => !allowed.has(call))).toEqual([]);
  });
});

describe("delivery", () => {
  it("with toasts on alone, turns a prompt outcome into a toast and submits nothing", async () => {
    const { host } = await begun({ stored: { toasts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment() });
    await host.advance(BATCH_MS * 2);
    expect(host.toasts).toHaveLength(1);
    expect(host.submissions).toEqual([]);
  });

  it("submits lines that arrive within two seconds of each other as one prompt", async () => {
    const { host, stored } = await begun({ stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await host.advance(1000);
    host.child().line({ event: maintainerComment({ id: "b" }) });
    await host.advance(1500);
    expect(host.submissions).toEqual([]);
    await host.advance(500);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("id a");
    expect(host.submissions[0]).toContain("id b");
    expect(stored().pending).toEqual([]);
  });

  it("submits within ten seconds however often lines arrive", async () => {
    const { host } = await begun({ stored: { prompts: true } });
    host.child().line(caughtUp);
    for (let n = 0; n < 8; n += 1) {
      host.child().line({ event: maintainerComment({ id: `e${String(n)}` }) });
      await host.advance(1500);
    }
    expect(host.submissions.length).toBeGreaterThan(0);
    expect(BATCH_CAP_MS).toBe(10_000);
  });

  it("keeps a line pending after one refusal, and drops it with a report after the second", async () => {
    const { host, stored } = await begun({ stored: { prompts: true } });
    host.answers.push({ dropped: "over the cap" }, { dropped: "over the cap" });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
    expect(stored().pending).toEqual([expect.objectContaining({ id: "a", refused: 1 })]);
    expect(stored().pending[0]).not.toHaveProperty("submitting");
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(2);
    expect(stored().pending).toEqual([]);
    expect(stored().lastError).toContain("refused twice (over the cap)");
    expect(host.logs.some((line) => line.includes("refused twice"))).toBe(true);
  });

  it("marks a batch submitting in the store while it is in flight", async () => {
    const host = new FakeHost();
    let seen: unknown;
    const submit = host.submit.bind(host);
    host.submit = (text) => {
      seen = structuredClone(host.store.get(KEY));
      return submit(text);
    };
    const { stored } = await begun({ host, stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await host.advance(BATCH_MS);
    expect(readEntry(seen, 0)?.pending).toEqual([
      expect.objectContaining({ id: "a", submitting: true }),
    ]);
    expect(stored().pending).toEqual([]);
  });

  it("after a restart, submits every pending line first, the in-flight ones under the may-repeat note", async () => {
    const { host, stored } = await begun({
      stored: {
        prompts: true,
        cursor: "epoch.3",
        pending: [
          { id: "plain", text: "- plain line" },
          { id: "flight", text: "- in-flight line", submitting: true },
        ],
      },
    });
    expect(host.submissions).toHaveLength(1);
    expect(host.calls.indexOf("submit")).toBeLessThan(host.calls.indexOf("open"));
    const text = host.submissions[0] ?? "";
    expect(text.indexOf(RESUBMIT_NOTE)).toBeGreaterThan(0);
    expect(text.indexOf("- in-flight line")).toBeGreaterThan(text.indexOf(RESUBMIT_NOTE));
    expect(text.indexOf("- plain line")).toBeGreaterThan(text.indexOf("- in-flight line"));
    expect(stored().pending).toEqual([]);
  });

  it("in a headless session with MSW_SESSION_EVENTS=prompts, submits prompts and shows no toast", async () => {
    for (const env of ["prompts", "toasts,prompts"]) {
      const { host } = await begun({ interactive: false, env });
      host.child().line(caughtUp);
      host.child().line({ event: maintainerComment() });
      host.child().line({ mark: { kind: "MARK_KIND_GAP", prunedBefore: "2026-12-01T00:00:00Z" } });
      host.child().line({ status: "reconnecting", message: "lost" });
      await host.advance(BATCH_MS);
      expect(host.submissions).toHaveLength(1);
      expect(host.calls).not.toContain("toast");
    }
  });

  it("holds a headless exit while a batch waits", async () => {
    const { host } = await begun({ stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment() });
    await flush();
    expect(host.held.length).toBeGreaterThan(0);
    let released = false;
    void Promise.all(host.held).then(() => {
      released = true;
    });
    await host.advance(BATCH_MS);
    expect(released).toBe(true);
  });
});

describe("turning the last setting off", () => {
  it("stops the listener and clears the cursor and the pending batch", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment() });
    await flush();
    expect(stored().pending).toHaveLength(1);
    await supervisor.set("prompts", false);
    await host.advance(BATCH_MS * 2);
    expect(host.child().closed).toBe(true);
    expect(stored().cursor).toBeUndefined();
    expect(stored().pending).toEqual([]);
    expect(host.submissions).toEqual([]);
    expect(supervisor.report().status).toBe("off");
  });
});

describe("the version check", () => {
  it("records an older Claude Code in lastError at the start, and opens no listener", async () => {
    const host = new FakeHost();
    host.versionText = "2.1.335";
    const { stored } = await begun({ host, stored: { prompts: true } });
    expect(stored().lastError).toContain(`older than ${MIN_VERSION}`);
    expect(host.calls).not.toContain("open");
  });

  it("records each missing call the start uses in lastError, and opens no listener", async () => {
    for (const missing of ["storeGet", "version", "storeKeys"] as const) {
      const host = new FakeHost();
      host.missing = missing;
      host.store.set("plane", { max_age_ms: 1000, stored_at: 0 });
      const { stored } = await begun({ host, stored: { prompts: true } });
      expect(stored().lastError, missing).toContain("lacks a call");
      expect(host.calls, missing).not.toContain("open");
    }
  });

  it("compares versions by their numbers", () => {
    expect(atLeast("2.1.340", "2.1.340")).toBe(true);
    expect(atLeast("2.10.0", "2.1.340")).toBe(true);
    expect(atLeast("2.1.99", "2.1.340")).toBe(false);
    expect(atLeast("garbage", "2.1.340")).toBe(false);
  });
});

describe("while project_facts fails", () => {
  it("runs no listener, retries with backoff, and then starts from the stored cursor", async () => {
    const host = new FakeHost();
    let failures = 3;
    const answer = host.facts;
    host.facts = () => {
      if (failures > 0) {
        failures -= 1;
        return { ok: false, error: "the runner daemon is not running" };
      }
      return typeof answer === "function" ? answer() : answer;
    };
    const { stored } = await begun({ host, stored: { prompts: true, cursor: "epoch.7" } });
    expect(host.calls).not.toContain("open");
    expect(stored().lastError).toContain("project_facts failed");
    expect(host.armed()).toEqual([1000]);
    await host.advance(1000);
    expect(host.armed()).toEqual([2000]);
    await host.advance(2000);
    expect(host.armed()).toEqual([4000]);
    expect(host.calls).not.toContain("open");
    await host.advance(4000);
    expect(host.child().argv).toEqual([
      "node",
      LISTENER,
      "--plane",
      "http://plane",
      "--after",
      "epoch.7",
    ]);
  });

  it("reads the facts it is given", () => {
    expect(
      parseFacts(
        '{"repositories":[{"repo_key":"m","owner_name":"o/n","work_branch":"trunk"},{"x":1}]}',
      ),
    ).toEqual({
      repositories: [{ ownerName: "o/n", workBranch: "trunk" }],
    });
    expect(parseFacts("not json")).toContain("JSON");
    expect(parseFacts("{}")).toContain("no repositories");
  });
});

describe("failure reporting", () => {
  it("records a reconnect's first failure once, logs and toasts it once, and toasts the recovery once", async () => {
    const { host, stored } = await begun({ stored: { toasts: true } });
    for (let n = 0; n < 3; n += 1) {
      host.child().line({ status: "reconnecting", code: "UNAVAILABLE", message: "refused" });
    }
    await flush();
    expect(stored().lastError).toContain("reconnecting: UNAVAILABLE refused");
    expect(host.logs.filter((line) => line.includes("reconnecting"))).toHaveLength(1);
    expect(host.toasts.filter((toast) => toast.includes("reconnecting"))).toHaveLength(1);
    host.child().line({ status: "connected" });
    host.child().line({ status: "connected" });
    await flush();
    expect(host.toasts.filter((toast) => toast.includes("flowing again"))).toHaveLength(1);
  });

  it("restarts an exited child after the backoff, and reports repeated exits once", async () => {
    const { host, stored } = await begun({ stored: { prompts: true, cursor: "epoch.2" } });
    host.child().exit(1);
    await host.advance(1000);
    host.child().exit(1);
    await host.advance(2000);
    expect(host.children).toHaveLength(3);
    expect(host.child().argv).toContain("epoch.2");
    expect(host.logs.filter((line) => line.includes("exited"))).toHaveLength(1);
    expect(stored().lastError).toContain("exited with code 1");
  });

  it("reports a stopped listener once and does not restart it", async () => {
    const { host, supervisor, stored } = await begun({ stored: { toasts: true } });
    host.child().line({ status: "stopped", code: "PERMISSION_DENIED", message: "no" });
    host.child().line({ status: "stopped", code: "PERMISSION_DENIED", message: "no" });
    host.child().exit(1);
    await host.advance(60_000);
    expect(host.children).toHaveLength(1);
    expect(host.toasts.filter((toast) => toast.includes("stopped"))).toHaveLength(1);
    expect(stored().lastError).toContain("PERMISSION_DENIED");
    expect(supervisor.report().status).toBe("stopped");
  });

  it("records a refused open, a missing node and a missing bundle, and runs no listener", async () => {
    const refused = new FakeHost();
    refused.openError = new Error("process.open: refused to a container-sandboxed mod");
    const missingNode = new FakeHost();
    missingNode.openError = new Error("spawn node ENOENT");
    const noBundle = new FakeHost();
    noBundle.bundle = false;
    for (const [host, text] of [
      [refused, "refused"],
      [missingNode, "ENOENT"],
      [noBundle, "is missing"],
    ] as const) {
      const { stored, supervisor } = await begun({ host, stored: { prompts: true } });
      await host.advance(60_000);
      expect(stored().lastError).toContain(text);
      expect(host.children).toEqual([]);
      expect(supervisor.report().status).toBe("not running");
    }
  });
});

describe("housekeeping", () => {
  const seed = (host: FakeHost) => {
    host.store.set("session/old", {
      ...emptyEntry(host.time - 10_000),
      pending: [{ id: "x", text: "- lost line" }],
    });
    host.store.set("session/new", { ...emptyEntry(host.time - 10) });
  };

  it("deletes stale entries at the start, reporting their pending lines first", async () => {
    const host = new FakeHost();
    seed(host);
    host.store.set("plane", { max_age_ms: 1000, stored_at: 0 });
    await begun({ host, stored: { toasts: true } });
    expect(host.store.has("session/old")).toBe(false);
    expect(host.store.has("session/new")).toBe(true);
    expect(host.logs.some((line) => line.includes("- lost line"))).toBe(true);
    expect(host.toasts.some((toast) => toast.includes("1 undelivered prompt lines"))).toBe(true);
  });

  it("waits for the first server line when none has been stored", async () => {
    const host = new FakeHost();
    seed(host);
    await begun({ host, stored: { toasts: true } });
    expect(host.store.has("session/old")).toBe(true);
    host.child().line({ server: { retention: { maxAge: "1s" } } });
    await flush();
    expect(host.store.get("plane")).toEqual({ max_age_ms: 1000, stored_at: host.time });
    expect(host.store.has("session/old")).toBe(false);
  });
});

describe("a changed session key", () => {
  it("moves the whole entry to the new key and deletes the old one", async () => {
    const host = new FakeHost();
    host.answers.push({ dropped: "busy" });
    const { supervisor } = await begun({
      host,
      stored: { prompts: true, cursor: "epoch.5", pending: [{ id: "p", text: "- p" }] },
    });
    await supervisor.rekey("s2");
    expect(host.store.has(KEY)).toBe(false);
    expect(readEntry(host.store.get("session/s2"), 0)).toMatchObject({
      prompts: true,
      cursor: "epoch.5",
    });
    expect(readEntry(host.store.get("session/s2"), 0)?.pending).toHaveLength(1);
    expect(supervisor.storeKey).toBe("session/s2");
    expect(host.children).toHaveLength(1);
  });

  it("leaves the entry as it is when the key is unchanged", async () => {
    const { host, supervisor } = await begun({ stored: { toasts: true, cursor: "epoch.5" } });
    const before = structuredClone(host.store.get(KEY));
    const writes = host.calls.filter((call) => call === "storeSet").length;
    await supervisor.rekey("s1");
    expect(host.store.get(KEY)).toEqual(before);
    expect(host.calls.filter((call) => call === "storeSet")).toHaveLength(writes);
  });
});

describe("the session's end", () => {
  it("closes the child on any end but /clear", async () => {
    const cleared = await begun({ stored: { prompts: true } });
    cleared.supervisor.end("clear");
    expect(cleared.host.child().closed).toBe(false);
    cleared.supervisor.end("prompt_input_exit");
    expect(cleared.host.child().closed).toBe(true);
  });

  it("opens the listener again at the next session start after an end", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    supervisor.end("other");
    await supervisor.rekey("s1");
    await flush();
    expect(host.children).toHaveLength(2);
  });
});

describe("reading the child", () => {
  it("joins lines split across chunks", async () => {
    expect(splitLines("", 'a\n{"b"')).toEqual({ lines: ["a"], carry: '{"b"' });
    expect(splitLines('{"b"', ":1}\n\n")).toEqual({ lines: ['{"b":1}'], carry: "" });
    const { host, stored } = await begun({ stored: { prompts: true } });
    const text = `${JSON.stringify(caughtUp)}\n${JSON.stringify({ event: maintainerComment({ cursor: "epoch.77" }) })}\n`;
    host.child().stdout(text.slice(0, 30));
    host.child().stdout(text.slice(30));
    await flush();
    expect(stored().cursor).toBe("epoch.77");
  });

  it("backs off 1, 2, 4 seconds and so on up to 30, with up to a quarter more", () => {
    expect([0, 1, 2, 5, 9].map((attempt) => backoffMs(attempt, 0))).toEqual([
      1000, 2000, 4000, 30_000, 30_000,
    ]);
    expect(backoffMs(0, 0.999)).toBeCloseTo(1250, -1);
  });
});
