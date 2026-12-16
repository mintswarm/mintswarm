import { describe, expect, it } from "vitest";
import type { Entry, HolderRecord, ListenerLine } from "../hooks/api";
import { statusText } from "../hooks/command";
import { emptyEntry, readEntry } from "../hooks/entry";
import { RESUBMIT_NOTE, runnerBackToast } from "../hooks/render";
import {
  BATCH_CAP_MS,
  BATCH_MS,
  MIN_VERSION,
  RUNNER_GRACE_MS,
  Supervisor,
  atLeast,
  backoffMs,
  parseFacts,
  splitLines,
  type SupervisorOptions,
} from "../hooks/supervisor";
import { register } from "../hooks/session";
import { WATCH_ADD_TOOL } from "../hooks/watch";
import {
  FACTS_LINE,
  FakeEngine,
  FakeHost,
  RUNNER_LINE,
  directivePending,
  flush,
  maintainerComment,
  webhook,
} from "./fake-mod";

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
    root: "/repo",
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
    expect(fresh.host.child().argv).toEqual([
      "node",
      LISTENER,
      "--root",
      "/repo",
      "--plane",
      "http://plane",
    ]);

    const reload = await begun({ stored: { prompts: true, cursor: "epoch.41", cursor_at: 1 } });
    expect(reload.host.child().argv).toEqual([
      "node",
      LISTENER,
      "--root",
      "/repo",
      "--plane",
      "http://plane",
      "--after",
      "epoch.41",
    ]);
  });

  it("calls only the store, the clock, the child and the session's UI, and nothing on the network", async () => {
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
      "toast",
      "log",
      "submit",
      "hold",
    ]);
    expect(host.calls.filter((call) => !allowed.has(call))).toEqual([]);
  });
});

describe("directives", () => {
  const ciFinished = webhook({
    id: "ci-1",
    event: "check_suite",
    action: "completed",
    actorClass: "ACTOR_CLASS_APP",
    login: "github-actions[bot]",
    attributes: { conclusion: "success" },
    headBranch: "mintswarm/7-x",
  });

  it("with MSW_SESSION_EVENTS=directives, opens the listener and submits a pending directive", async () => {
    const { host, stored } = await begun({ env: "directives" });
    expect(stored()).toMatchObject({ directives: true, prompts: false, toasts: false });
    expect(host.calls).toContain("open");
    host.child().line(caughtUp);
    host.child().line({ event: directivePending() });
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("- directive-pending: ");
    expect(host.submissions[0]).toContain("directive_acknowledge");
    expect(host.toasts).toEqual([]);
    expect(stored().pending).toEqual([]);
  });

  it("with /msw-events directives on, opens the listener and submits a pending directive", async () => {
    const { host, supervisor, stored } = await begun();
    expect(host.calls).not.toContain("open");
    expect(await supervisor.set("directives", true)).toBeUndefined();
    await flush();
    expect(stored().directives).toBe(true);
    expect(host.calls).toContain("open");
    host.child().line(caughtUp);
    host.child().line({ event: directivePending() });
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("- directive-pending: ");
  });

  it("submits pending lines once directives go on while the listener already runs", async () => {
    const { host, supervisor } = await begun({
      stored: { toasts: true, pending: [{ id: "a", text: "- a" }] },
    });
    await host.advance(BATCH_MS);
    expect(host.submissions).toEqual([]);
    await supervisor.set("directives", true);
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("- a");
  });

  it("with directives, prompts and toasts on, toasts a CI result and still submits a maintainer comment", async () => {
    const { host } = await begun({ stored: { toasts: true, prompts: true, directives: true } });
    host.child().line(caughtUp);
    host.child().line({ event: ciFinished });
    await host.advance(BATCH_MS * 2);
    expect(host.toasts).toHaveLength(1);
    expect(host.submissions).toEqual([]);
    host.child().line({ event: maintainerComment({ id: "m1" }) });
    await host.advance(BATCH_MS);
    expect(host.toasts).toHaveLength(2);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("- maintainer-comment: ");
    expect(host.submissions[0]).not.toContain("ci-finished");
  });

  it("with directives off, gives no prompt and no toast for a pending directive", async () => {
    const { host } = await begun({ stored: { toasts: true, prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: directivePending() });
    await host.advance(BATCH_MS * 2);
    expect(host.toasts).toEqual([]);
    expect(host.submissions).toEqual([]);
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

describe("a session gone", () => {
  const unbound = "not available in this mode: no session is bound in this process";

  it("keeps the lines of a submission that throws pending, unmarked and unrefused, for the next session start", async () => {
    const host = new FakeHost();
    const submit = host.submit.bind(host);
    let throws = true;
    host.submit = (text) => {
      if (throws) {
        host.calls.push("submit");
        host.submissions.push(text);
        return Promise.reject(new Error(unbound));
      }
      return submit(text);
    };
    const { supervisor, stored } = await begun({ host, stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
    expect(stored().pending).toEqual([{ id: "a", text: expect.any(String) as string }]);
    expect(stored().lastError).toBeUndefined();
    expect(supervisor.report().suspended).toContain(unbound);
    expect(statusText(supervisor.report())).toContain(
      `- prompt delivery: suspended until the next session start: ${unbound}`,
    );
    let released = false;
    void Promise.all(host.held).then(() => {
      released = true;
    });
    await flush();
    expect(released).toBe(true);

    host.child().line({ event: maintainerComment({ id: "b" }) });
    await host.advance(BATCH_CAP_MS * 3);
    expect(host.submissions).toHaveLength(1);
    expect(stored().pending.map((line) => line.id)).toEqual(["a", "b"]);

    throws = false;
    const next = new Supervisor({
      host,
      session: "s1",
      interactive: true,
      root: "/repo",
      listener: LISTENER,
      plane: "http://plane",
      env: undefined,
      random: () => 0,
    });
    await next.begin();
    await flush();
    expect(host.submissions).toHaveLength(2);
    expect(host.submissions[1]).not.toContain(RESUBMIT_NOTE);
    expect(stored().pending).toEqual([]);
    expect(next.report().suspended).toBeUndefined();
    expect(statusText(next.report())).not.toContain("prompt delivery");
  });

  it("shows no suspension once a session start rebinds the session", async () => {
    const host = new FakeHost();
    const submit = host.submit.bind(host);
    let throws = true;
    host.submit = (text) => {
      if (throws) {
        return Promise.reject(new Error(unbound));
      }
      return submit(text);
    };
    const { supervisor } = await begun({ host, stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await host.advance(BATCH_MS);
    await flush();
    expect(supervisor.report().suspended).toContain(unbound);
    throws = false;
    await supervisor.rekey("s1");
    expect(supervisor.report().suspended).toBeUndefined();
  });

  it("schedules no batch after the session's end", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    host.child().line(caughtUp);
    host.child().line({ event: maintainerComment({ id: "a" }) });
    await flush();
    supervisor.end("prompt_input_exit");
    await host.advance(BATCH_CAP_MS * 3);
    expect(host.submissions).toEqual([]);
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
      const { stored, supervisor } = await begun({ host, stored: { prompts: true } });
      expect(supervisor.report().entry.lastError, missing).toContain("lacks a call");
      // An entry that could not be read is never written over; one that was read keeps the error.
      expect(stored().lastError, missing).toBe(
        missing === "storeGet" ? undefined : supervisor.report().entry.lastError,
      );
      expect(host.calls, missing).not.toContain("open");
    }
  });

  it("stores a setting change on an older Claude Code, opens no listener and answers with the shortfall", async () => {
    const host = new FakeHost();
    host.versionText = "2.1.0";
    const { supervisor, stored } = await begun({ host, stored: { prompts: true } });
    for (const [setting, on] of [
      ["toasts", true],
      ["prompts", false],
    ] as const) {
      const answer = await supervisor.set(setting, on);
      await supervisor.settled();
      expect(answer, setting).toContain("no listener runs");
      expect(answer, setting).toContain(`older than ${MIN_VERSION}`);
      expect(stored()[setting], setting).toBe(on);
    }
    expect(host.children).toEqual([]);
    expect(host.calls).not.toContain("open");
    expect(supervisor.report().status).toBe("not running");
  });

  it("compares versions by their numbers", () => {
    expect(atLeast("2.1.340", "2.1.340")).toBe(true);
    expect(atLeast("2.10.0", "2.1.340")).toBe(true);
    expect(atLeast("2.1.99", "2.1.340")).toBe(false);
    expect(atLeast("garbage", "2.1.340")).toBe(false);
  });
});

describe("the project facts and the runner's state from the listener", () => {
  const waiting = { status: "waiting", message: "the runner is not running: ENOENT" } as const;

  it("reports nothing for a wait for the runner shorter than the grace period", async () => {
    const host = new FakeHost();
    host.opening = [];
    const { stored, supervisor } = await begun({ host, stored: { toasts: true, prompts: true } });
    expect(supervisor.report().status).toBe("waiting for project facts");
    const redraws = host.redraws;
    for (let n = 0; n < 3; n += 1) {
      host.child().line(waiting);
      await host.advance(RUNNER_GRACE_MS / 4);
    }
    host.child().line(RUNNER_LINE);
    host.child().line(FACTS_LINE);
    host.child().line({ status: "connected" });
    await host.advance(RUNNER_GRACE_MS);
    expect(stored().lastError).toBeUndefined();
    expect(host.toasts).toEqual([]);
    expect(host.submissions).toEqual([]);
    expect(stored().pending).toEqual([]);
    expect(host.redraws).toBe(redraws);
    expect(supervisor.statusView()).toEqual({ items: [], waitingForRunner: false });
    expect(supervisor.report().status).toBe("connected");
  });

  describe("past the grace period", () => {
    /** A started supervisor whose listener has written waiting lines for longer than the grace. */
    async function waited(
      stored: Partial<Entry>,
      options: Parameters<typeof make>[0] = {},
    ): Promise<ReturnType<typeof make>> {
      const host = new FakeHost();
      host.opening = [];
      const made = await begun({ host, stored, ...options });
      host.child().line(waiting);
      await host.advance(RUNNER_GRACE_MS / 2);
      host.child().line(waiting);
      await host.advance(RUNNER_GRACE_MS / 2);
      await made.supervisor.settled();
      return made;
    }

    it("tells the session once, with a prompt, a toast and the status line", async () => {
      const { host, stored, supervisor } = await waited({ toasts: true, prompts: true });
      await host.advance(BATCH_MS);
      expect(host.submissions).toHaveLength(1);
      expect(host.submissions[0]).toContain("runner_start");
      expect(host.submissions[0]).toContain(waiting.message);
      expect(host.toasts).toHaveLength(1);
      expect(host.toasts[0]).toContain(waiting.message);
      expect(stored().lastError).toContain(waiting.message);
      expect(supervisor.statusView()).toEqual({ items: [], waitingForRunner: true });
      const redraws = host.redraws;

      // More waiting lines and a restart of the listener report nothing more about the runner.
      host.child().line(waiting);
      host.child().exit(1);
      await host.advance(RUNNER_GRACE_MS * 2);
      host.child().line(waiting);
      await host.advance(RUNNER_GRACE_MS * 2);
      expect(host.children.length).toBeGreaterThan(1);
      expect(host.submissions).toHaveLength(1);
      expect(host.toasts.filter((toast) => toast.includes(waiting.message))).toHaveLength(1);
      expect(host.redraws).toBe(redraws);
      expect(supervisor.statusView()).toEqual({ items: [], waitingForRunner: true });
    });

    it("adds no prompt line with prompts off, and no toast with toasts off or headless", async () => {
      const quiet = await waited({ toasts: true, prompts: false });
      await quiet.host.advance(BATCH_MS);
      expect(quiet.host.submissions).toEqual([]);
      expect(quiet.stored().pending).toEqual([]);
      expect(quiet.host.toasts).toHaveLength(1);

      const untoasted = await waited({ toasts: false, prompts: true });
      await untoasted.host.advance(BATCH_MS);
      expect(untoasted.host.toasts).toEqual([]);
      expect(untoasted.host.submissions).toHaveLength(1);

      const headless = await waited({ toasts: true, prompts: true }, { interactive: false });
      expect(headless.host.toasts).toEqual([]);
      expect(headless.host.redraws).toBeGreaterThan(0);
      expect(headless.supervisor.statusView()).toEqual({ items: [], waitingForRunner: true });
    });

    it("keeps the attention items on the status line during the wait, and after the facts line", async () => {
      const attention = [
        { url: "https://github.com/o/n/issues/1", why: "a", at: 1 },
        { url: "https://github.com/o/n/issues/2", why: "b", at: 2 },
      ];
      const { host, supervisor } = await waited({ toasts: true, attention });
      expect(supervisor.statusView()).toEqual({ items: attention, waitingForRunner: true });
      const redraws = host.redraws;
      host.child().line(FACTS_LINE);
      await flush();
      expect(host.redraws).toBe(redraws + 1);
      expect(supervisor.statusView()).toEqual({ items: attention, waitingForRunner: false });
    });

    it("clears the notice at the facts line, toasts the recovery once, and reports a new wait again", async () => {
      const { host, supervisor } = await waited({ toasts: true });
      expect(host.toasts).toHaveLength(1);
      const redraws = host.redraws;
      host.child().line(RUNNER_LINE);
      host.child().line(FACTS_LINE);
      host.child().line({ status: "connected" });
      await flush();
      expect(host.redraws).toBe(redraws + 1);
      expect(supervisor.statusView()).toEqual({ items: [], waitingForRunner: false });
      expect(host.toasts).toHaveLength(2);
      expect(host.toasts[1]).toBe(runnerBackToast());

      host.child().line(waiting);
      await host.advance(RUNNER_GRACE_MS);
      expect(host.toasts).toHaveLength(3);
      expect(host.redraws).toBe(redraws + 2);
      expect(supervisor.statusView()).toEqual({ items: [], waitingForRunner: true });
    });
  });

  it("drops an event that comes before the facts, without moving the cursor", async () => {
    const host = new FakeHost();
    host.opening = [];
    const { stored } = await begun({
      host,
      stored: { prompts: true, cursor: "epoch.4", cursor_at: 1 },
    });
    host.child().line({ event: maintainerComment({ id: "early", cursor: "epoch.5" }) });
    await host.advance(BATCH_MS * 2);
    expect(stored().cursor).toBe("epoch.4");
    expect(stored().pending).toEqual([]);
    expect(host.submissions).toEqual([]);
    expect(host.logs.some((line) => line.includes("before the project facts"))).toBe(true);
  });

  it("delivers events once the facts line has come, by the facts it names", async () => {
    const host = new FakeHost();
    host.opening = [];
    const { stored } = await begun({ host, stored: { prompts: true } });
    host.child().line(FACTS_LINE);
    host.child().line(caughtUp);
    const push = (id: string, ref: string) =>
      webhook({
        id,
        cursor: `epoch.${id}`,
        event: "push",
        attributes: { head_sha: "0".repeat(40) },
        detail: { ref },
      });
    host.child().line({ event: push("6", "trunk") });
    host.child().line({ event: push("7", "master") });
    await host.advance(BATCH_MS);
    expect(stored().cursor).toBe("epoch.7");
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("id 6");
    expect(host.submissions[0]).not.toContain("id 7");
  });

  it("forgets the facts when the listener restarts, until the new child writes them", async () => {
    const host = new FakeHost();
    const { stored } = await begun({ host, stored: { prompts: true, cursor: "epoch.2" } });
    host.opening = [];
    host.child().exit(1);
    await host.advance(1000);
    expect(host.children).toHaveLength(2);
    host.child().line({ event: maintainerComment({ id: "x", cursor: "epoch.3" }) });
    await flush();
    expect(stored().cursor).toBe("epoch.2");
  });

  it("keeps the runner's last line and its age for the report", async () => {
    const host = new FakeHost();
    host.opening = [];
    const { supervisor } = await begun({ host, stored: { toasts: true } });
    expect(supervisor.report().runner).toBeUndefined();
    host.child().line(RUNNER_LINE);
    await flush();
    await host.advance(5000);
    expect(supervisor.report().runner).toEqual({ kind: "state", state: RUNNER_LINE.runner });
    expect(supervisor.report().runnerAgeMs).toBe(5000);
    host.child().line(waiting);
    await flush();
    expect(supervisor.report().runner).toEqual({
      kind: "waiting",
      message: waiting.message,
      state: RUNNER_LINE.runner,
    });
    expect(supervisor.report().runnerAgeMs).toBe(0);
  });

  it("reads the facts from the line's JSON", () => {
    expect(
      parseFacts({
        repositories: [{ repoKey: "m", ownerName: "o/n", workBranch: "trunk" }, { x: 1 }],
      }),
    ).toEqual({ repositories: [{ ownerName: "o/n", workBranch: "trunk" }] });
    expect(parseFacts({})).toEqual({ repositories: [] });
    expect(parseFacts(null)).toEqual({ repositories: [] });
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

  it("ends without a report or a restart when the child exits cleanly", async () => {
    const { host, supervisor, stored } = await begun({
      stored: { toasts: true, cursor: "epoch.2" },
    });
    host.child().line({ status: "connected" });
    await flush();
    host.child().exit(0);
    await host.advance(60_000);
    expect(host.children).toHaveLength(1);
    expect(stored().lastError).toBeUndefined();
    expect(host.logs.filter((line) => line.includes("exited"))).toEqual([]);
    expect(host.toasts).toEqual([]);
    expect(supervisor.report().status).toBe("ended");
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

describe("an entry that cannot be read", () => {
  it("writes nothing over it, and keeps the failure for the status", async () => {
    const host = new FakeHost();
    const kept = { ...emptyEntry(host.time), prompts: true, cursor: "epoch.9" };
    host.store.set(KEY, structuredClone(kept));
    const get = host.storeGet.bind(host);
    host.storeGet = (key) => (key === KEY ? Promise.reject(new Error("store locked")) : get(key));
    const { supervisor } = await begun({ host });
    await supervisor.rekey("s2");
    await supervisor.settled();
    expect(host.store.get(KEY)).toEqual(kept);
    expect(host.store.has("session/s2")).toBe(false);
    expect(supervisor.report().entry.lastError).toContain("store locked");
    expect(host.logs.some((line) => line.includes("store locked"))).toBe(true);
    expect(supervisor.report().status).toBe("not running");
  });

  it("refuses a setting change while the entry still cannot be read, storing nothing and opening no listener", async () => {
    const host = new FakeHost();
    host.storeGet = () => Promise.reject(new Error("store locked"));
    const { supervisor } = await begun({ host });
    const answer = await supervisor.set("prompts", true);
    await supervisor.settled();
    expect(answer).toContain("cannot be read");
    expect(answer).toContain("store locked");
    expect(supervisor.report().entry.lastError).toContain("cannot be read");
    expect(supervisor.report().entry.prompts).not.toBe(true);
    expect(host.children).toEqual([]);
    expect(host.store.size).toBe(0);
  });

  it("makes the change when the read succeeds on the retry", async () => {
    const host = new FakeHost();
    const get = host.storeGet.bind(host);
    let locked = true;
    host.storeGet = (key) => (locked ? Promise.reject(new Error("store locked")) : get(key));
    const { supervisor, stored } = await begun({ host });
    locked = false;
    const answer = await supervisor.set("prompts", true);
    await supervisor.settled();
    expect(answer).toBeUndefined();
    expect(stored().prompts).toBe(true);
    expect(host.children).toHaveLength(1);
  });
});

describe("a setting change during the start", () => {
  /** A host whose reads of the session's entry wait until the returned gate opens. */
  const gated = () => {
    const host = new FakeHost();
    const get = host.storeGet.bind(host);
    const gates: (() => void)[] = [];
    host.storeGet = (key) => {
      if (key !== KEY) {
        return get(key);
      }
      const read = get(key);
      return new Promise((resolve) => {
        gates.push(() => {
          resolve(read);
        });
      });
    };
    return { host, gates };
  };

  it("waits for the start's own read, so the entry it read never lands over the change", async () => {
    const { host, gates } = gated();
    host.store.set("plane", { max_age_ms: 1000, stored_at: 0 });
    const { supervisor, stored } = make({ host, stored: { toasts: false } });
    const begin = supervisor.begin();
    await flush();
    let answer: string | undefined = "not answered";
    const change = supervisor.set("prompts", true).then((given) => {
      answer = given;
    });
    await flush();
    expect(gates).toHaveLength(1);
    expect(answer).toBe("not answered");
    gates[0]?.();
    await begin;
    await change;
    await supervisor.settled();
    await flush();
    expect(answer).toBeUndefined();
    expect(supervisor.report().entry.prompts).toBe(true);
    expect(stored().prompts).toBe(true);
    expect(host.children).toHaveLength(1);
    expect(host.calls.filter((call) => call === "version")).toHaveLength(1);
    expect(host.calls.filter((call) => call === "storeKeys")).toHaveLength(1);
  });

  it("runs one retry for changes that come together after an unread entry", async () => {
    const host = new FakeHost();
    const get = host.storeGet.bind(host);
    let locked = true;
    let reads = 0;
    host.storeGet = (key) => {
      if (key === KEY) {
        reads += 1;
      }
      return locked ? Promise.reject(new Error("store locked")) : get(key);
    };
    const { supervisor, stored } = await begun({ host });
    locked = false;
    const answers = await Promise.all([
      supervisor.set("prompts", true),
      supervisor.set("toasts", true),
    ]);
    await supervisor.settled();
    await flush();
    expect(answers).toEqual([undefined, undefined]);
    expect(reads).toBe(2);
    expect(stored().prompts).toBe(true);
    expect(stored().toasts).toBe(true);
    expect(host.calls.filter((call) => call === "version")).toHaveLength(1);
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

describe("the watch set", () => {
  const PLANE = "http://plane";
  const held = (session: string, issue: number): HolderRecord => ({
    session,
    repository: "example/project",
    issue,
    branch: `mintswarm/${String(issue)}-x`,
  });
  const heartbeat: ListenerLine = { mark: { kind: "MARK_KIND_HEARTBEAT", cursor: "" } };
  let next = 0;
  /** A maintainer comment on issue `number`, with a fresh id. */
  const comment = (number = 7) => {
    next += 1;
    return { event: maintainerComment({ id: `w-${String(next)}`, number }) };
  };

  /** A supervisor for session `key` on `host`, toasts on, begun and, with `catchUp`, caught up. */
  async function session(
    host: FakeHost,
    key: string,
    options: Partial<SupervisorOptions> = {},
    stored: Partial<Entry> = { toasts: true },
    catchUp = true,
  ) {
    host.store.set(`session/${key}`, { ...emptyEntry(host.time), ...stored });
    const supervisor = new Supervisor({
      host,
      session: key,
      interactive: true,
      root: "/repo",
      listener: LISTENER,
      plane: PLANE,
      env: undefined,
      random: () => 0,
      ...options,
    });
    await supervisor.begin();
    await flush();
    if (catchUp) {
      host.child().line(caughtUp);
      await flush();
    }
    const write = async (line: ListenerLine): Promise<void> => {
      host.child().line(line);
      await flush();
    };
    return { host, supervisor, write };
  }

  /** Two sessions on one store with one clock's time. */
  function hosts(): [FakeHost, FakeHost] {
    const store = new Map<string, unknown>();
    return [new FakeHost(store), new FakeHost(store)];
  }

  async function advance(ms: number, ...all: FakeHost[]): Promise<void> {
    for (const host of all) {
      await host.advance(ms);
    }
  }

  it("keeps from this session a comment on a live peer's held issue, the peer named by an alias", async () => {
    const [ha, hb] = hosts();
    const b = await session(hb, "h-b", { aliases: ["s-b"] });
    await b.write({ holders: [held("s-b", 7)] });
    await b.write(heartbeat);
    const a = await session(ha, "s-a");
    await a.write({ holders: [held("s-b", 7)] });
    await a.write(comment());
    expect(ha.toasts).toEqual([]);
    const entry = readEntry(ha.store.get("session/s-a"), ha.time);
    expect(entry?.recent).toContain(`w-${String(next)}`);
    await b.write(comment());
    expect(hb.toasts).toHaveLength(1);
  });

  it("delivers a maintainer comment on the session's own held issue as a prompt", async () => {
    const host = new FakeHost();
    const own = await session(host, "s-1", {}, { prompts: true });
    await own.write({ holders: [held("s-1", 7), held("x-9", 8)] });
    await own.write(comment());
    await host.advance(BATCH_MS);
    expect(host.submissions).toHaveLength(1);
    expect(own.supervisor.report().held).toEqual([7]);
    expect(statusText(own.supervisor.report())).toContain("held jobs #7");
    expect(host.logs).toEqual([]);
  });

  it("holds a job whose record names $.session.id() when the key is the host id", async () => {
    const host = new FakeHost();
    const own = await session(host, "h-1", { aliases: ["s-1"] });
    await own.write({ holders: [held("s-1", 7)] });
    expect(own.supervisor.report().held).toEqual([7]);
  });

  it("reports once when the record of its own job worktree names another session", async () => {
    const host = new FakeHost();
    const root = "/main/.mintswarm/worktrees/mintswarm-1-x";
    const own = await session(host, "s-1", { root });
    await own.write({ holders: [held("x-9", 1)] });
    await own.write({ holders: [held("x-9", 1), held("x-9", 2)] });
    expect(host.logs.filter((log) => log.includes("x-9"))).toHaveLength(1);
    expect(readEntry(host.store.get("session/s-1"), 0)?.lastError).toContain("x-9");
    expect(own.supervisor.report().held).toEqual([]);
  });

  it("delivers a work-branch push and a gap even when a live peer holds every item", async () => {
    const [ha, hb] = hosts();
    const b = await session(hb, "b");
    await b.write({ holders: [held("b", 7)] });
    await b.write(heartbeat);
    const a = await session(ha, "a", {}, { toasts: true, prompts: true });
    await a.write({ holders: [held("b", 7)] });
    await a.write({
      event: webhook({
        id: "push-1",
        event: "push",
        number: 0,
        attributes: { head_sha: "0".repeat(40) },
        detail: { ref: "trunk" },
      }),
    });
    await a.write({ mark: { kind: "MARK_KIND_GAP", prunedBefore: "2026-12-01T00:00:00Z" } });
    expect(ha.toasts).toHaveLength(2);
    await ha.advance(BATCH_MS);
    expect(ha.submissions).toHaveLength(1);
    expect(ha.submissions[0]).toContain("id push-1");
  });

  it("watches a hand-added URL until it is removed, and denies a URL that is no GitHub item", async () => {
    const [ha, hb] = hosts();
    const b = await session(hb, "b");
    await b.write({ holders: [held("b", 7)] });
    await b.write(heartbeat);
    const a = await session(ha, "a");
    await a.write({ holders: [held("b", 7)] });
    const url = "https://github.com/example/project/issues/7";
    expect(await a.supervisor.watch(url)).toEqual({ listed: false, count: 1 });
    await a.write(comment());
    expect(ha.toasts).toHaveLength(1);
    expect(await a.supervisor.unwatch(url)).toEqual({ listed: true, count: 0 });
    await a.write(comment());
    expect(ha.toasts).toHaveLength(1);

    const engine = new FakeEngine(new FakeHost());
    const hooks = engine.hooks(register);
    await hooks.start({ isInteractive: true });
    expect(await hooks.tool(WATCH_ADD_TOOL, { url: "https://example.com/x" })).toHaveProperty(
      "deny",
    );
    expect(await hooks.tool(WATCH_ADD_TOOL, { url })).toHaveProperty("result");
    expect(readEntry(engine.host.store.get("session/session-a"), 0)?.watch).toHaveLength(1);
  });

  it("drops the liveness stamp when the listener stops and when the session ends", async () => {
    const host = new FakeHost();
    const own = await session(host, "s-1");
    await own.write(heartbeat);
    expect(readEntry(host.store.get("session/s-1"), 0)?.live_at).toBe(host.time);
    own.supervisor.end("prompt_input_exit");
    await own.supervisor.settled();
    expect(readEntry(host.store.get("session/s-1"), 0)).not.toHaveProperty("live_at");
  });

  it("routes by snapshots up to 15 s old, read again before an event is held back", async () => {
    const [ha, hb] = hosts();
    // A has not caught up yet, so it has written no stamp.
    const a = await session(ha, "a", {}, { toasts: true }, false);
    const b = await session(hb, "b");
    const holders: ListenerLine = { holders: [held("a", 7)] };
    await a.write(holders);
    await b.write(holders);
    // t0: B's first snapshot comes before A has written its stamp.
    await b.write(comment());
    expect(hb.toasts).toHaveLength(1);
    // t0 + 1 s: A's first mark writes its stamp; B's write in between leaves it alone.
    await advance(1_000, ha, hb);
    await a.write(caughtUp);
    await b.write(heartbeat);
    await a.write(comment());
    expect(ha.toasts).toHaveLength(1);
    expect(readEntry(ha.store.get("session/a"), 0)?.live_at).toBe(ha.time);
    await b.write(comment());
    expect(hb.toasts).toHaveLength(2);
    // t0 + 16 s: B reads the peers again and sees A live.
    await advance(15_000, ha, hb);
    await b.write(comment());
    expect(hb.toasts).toHaveLength(2);
    await b.write(comment(99));
    expect(hb.toasts).toHaveLength(3);
    await a.write(comment());
    expect(ha.toasts).toHaveLength(2);
    // t0 + 20 s: A turns its toasts off and drops its stamp. B's snapshot is still the old one,
    // but it would hold the comment back, so B reads the peers again first and delivers it.
    await a.write(comment());
    expect(ha.toasts).toHaveLength(3);
    await advance(4_000, ha, hb);
    await a.supervisor.set("toasts", false);
    await b.write(comment());
    expect(hb.toasts).toHaveLength(4);
    // t0 + 31 s: A still does not count.
    await advance(11_000, ha, hb);
    await b.write(comment());
    expect(hb.toasts).toHaveLength(5);
    await b.write(comment(99));
    expect(hb.toasts).toHaveLength(6);
  });

  it("reads the peers again before holding an event back, so it never rests on a stale snapshot", async () => {
    const [ha, hb] = hosts();
    const a = await session(ha, "a", {}, { toasts: true });
    const b = await session(hb, "b");
    const holders: ListenerLine = { holders: [held("a", 7)] };
    await a.write(holders);
    await a.write(heartbeat);
    await b.write(holders);
    // B's snapshot sees A live, and holds A's item back on a read made just now.
    await b.write(comment());
    expect(hb.toasts).toHaveLength(0);
    const reads = (): number => hb.calls.filter((name) => name === "storeKeys").length;
    const before = reads();
    // One second on, A switches its toasts off; B's cached snapshot would still count A.
    await advance(1_000, ha, hb);
    await a.supervisor.set("toasts", false);
    await b.write(comment());
    expect(hb.toasts).toHaveLength(1);
    expect(reads()).toBe(before + 1);
    // An event no peer watches is delivered from the cached snapshot, with no read.
    const cached = reads();
    await b.write(comment(99));
    expect(hb.toasts).toHaveLength(2);
    expect(reads()).toBe(cached);
  });
});
