import { describe, expect, it } from "vitest";
import type { Entry, HolderRecord, ListenerLine, SubmitAnswer } from "../hooks/api";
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
  begin,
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
  await begin(made.supervisor, made.host);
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

/** Every batch's header and the may-repeat note apart, the ids a submission names, in order. */
function idsIn(text: string | undefined): string[] {
  return [...(text ?? "").matchAll(/; id ([A-Za-z0-9-]+)/g)].map((match) => match[1] ?? "");
}

/** The ids of the lines in each submission so far. */
function sent(host: FakeHost): string[][] {
  return host.submissions.map(idsIn);
}

/** Writes a maintainer comment with the event id `id`, and lets the module handle it. */
async function comes(host: FakeHost, id: string, body = "Please look."): Promise<void> {
  host.child().line({ event: maintainerComment({ id, body }) });
  await flush();
}

/** A comment `id` that comes and has its batch run. */
async function batched(host: FakeHost, id: string, body?: string): Promise<void> {
  await comes(host, id, body);
  await host.advance(BATCH_MS);
}

/** A stopped session: every prompt is refused until the returned function lifts the stop. */
function stop(host: FakeHost): () => void {
  host.refusal = () => "the session is stopped";
  return () => {
    host.refusal = () => undefined;
  };
}

/** One submission a test answers by hand. */
interface Call {
  readonly text: string;
  answer(given: SubmitAnswer): Promise<void>;
  fail(message: string): Promise<void>;
}

/** Makes every submission on `host` wait for the test's answer. */
function byHand(host: FakeHost): Call[] {
  const calls: Call[] = [];
  host.submit = (text) => {
    host.submissions.push(text);
    return new Promise((resolve, reject) => {
      calls.push({
        text,
        answer: async (given) => {
          resolve(given);
          await flush();
        },
        fail: async (message) => {
          reject(new Error(message));
          await flush();
        },
      });
    });
  };
  return calls;
}

const delivered = { delivered: true } as const;
const dropped = { dropped: "the session is stopped" } as const;

/** The ids of the stored pending lines, and of those marked `submitting`. */
function waiting(entry: Entry): { pending: string[]; submitting: string[] } {
  return {
    pending: entry.pending.map((line) => line.id),
    submitting: entry.pending.filter((line) => line.submitting === true).map((line) => line.id),
  };
}

describe("a stop", () => {
  it("keeps a refused line pending and unmarked, and submits nothing more on its own", async () => {
    const { host, stored } = await begun({ stored: { prompts: true } });
    stop(host);
    await batched(host, "a");
    expect(sent(host)).toEqual([["a"]]);
    expect(stored().pending).toEqual([{ id: "a", text: expect.any(String) as string }]);
    expect(host.armed()).toEqual([]);
    await host.advance(24 * 3600_000);
    expect(host.submissions).toHaveLength(1);
    expect(waiting(stored()).pending).toEqual(["a"]);
  });

  it("gives each new event one submission, which holds only the new lines", async () => {
    const { host, stored } = await begun({ stored: { prompts: true } });
    stop(host);
    for (const id of ["a", "b", "c"]) {
      await batched(host, id);
    }
    expect(sent(host)).toEqual([["a"], ["b"], ["c"]]);
    expect(waiting(stored()).pending).toEqual(["a", "b", "c"]);
  });

  it("sends every waiting line once, in one prompt, after the person's input", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    const lift = stop(host);
    await batched(host, "a");
    await batched(host, "b");
    lift();
    supervisor.personWrote();
    await host.advance(BATCH_CAP_MS);
    expect(sent(host).slice(2)).toEqual([["a", "b"]]);
    expect(stored().pending).toEqual([]);
  });

  it("does the same for a directive line with directives on alone", async () => {
    const { host, supervisor, stored } = await begun({ stored: { directives: true } });
    const lift = stop(host);
    host.child().line({ event: directivePending() });
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(1);
    expect(stored().pending).toHaveLength(1);
    lift();
    supervisor.personWrote();
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(2);
    expect(host.submissions[1]).toContain("- directive-pending: ");
    expect(stored().pending).toEqual([]);
  });

  it("delivers the next event first and the refused lines after it, when something else lifts it", async () => {
    const { host, stored } = await begun({ stored: { prompts: true } });
    const lift = stop(host);
    await batched(host, "a");
    await batched(host, "b");
    lift();
    await batched(host, "c");
    expect(sent(host).slice(2)).toEqual([["c"], ["a", "b"]]);
    expect(stored().pending).toEqual([]);
  });

  it("submits the refused lines before the listener opens after a restart, and keeps them if refused", async () => {
    const first = await begun({ stored: { prompts: true } });
    stop(first.host);
    await batched(first.host, "a");
    await batched(first.host, "b");
    const host = new FakeHost(first.host.store);
    const lift = stop(host);
    const { supervisor, stored } = await begun({ host });
    expect(sent(host)).toEqual([["a", "b"]]);
    expect(host.submissions[0]).not.toContain(RESUBMIT_NOTE);
    expect(host.calls.indexOf("submit")).toBeLessThan(host.calls.indexOf("open"));
    await host.advance(BATCH_CAP_MS * 3);
    expect(host.submissions).toHaveLength(1);
    expect(waiting(stored())).toEqual({ pending: ["a", "b"], submitting: [] });
    lift();
    supervisor.personWrote();
    await host.advance(BATCH_MS);
    expect(sent(host)).toEqual([
      ["a", "b"],
      ["a", "b"],
    ]);
    expect(stored().pending).toEqual([]);
  });
});

describe("a line refused every time", () => {
  const poison = "rm -rf";
  const refuses = (host: FakeHost): void => {
    host.refusal = (text) => (text.includes(poison) ? "a hook refused it" : undefined);
  };

  it("does not hold up later events, with at most two submissions for each", async () => {
    const { host, stored } = await begun({ stored: { prompts: true } });
    refuses(host);
    await batched(host, "bad", poison);
    await batched(host, "b");
    await batched(host, "c");
    expect(sent(host)).toEqual([["bad"], ["b"], ["bad"], ["c"], ["bad"]]);
    expect(waiting(stored())).toEqual({ pending: ["bad"], submitting: [] });
    expect(stored().pending[0]?.text).toContain(poison);
  });

  it("goes after an event that comes between the person's input and its round, never with it", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    refuses(host);
    await batched(host, "bad", poison);
    supervisor.personWrote();
    await host.advance(1000);
    await batched(host, "b");
    expect(sent(host)).toEqual([["bad"], ["b"], ["bad"]]);
    expect(waiting(stored()).pending).toEqual(["bad"]);
  });

  it("lets the lines refused with it out, having named them once by id and URL in one report with one toast", async () => {
    const { host, stored } = await begun({ stored: { prompts: true, toasts: true } });
    refuses(host);
    await comes(host, "bad", poison);
    await batched(host, "mate", "a secret plan");
    const toasts = (): string[] => host.toasts.filter((toast) => toast.includes("refused again"));
    expect(toasts()).toEqual([]);
    await batched(host, "c");
    expect(waiting(stored()).pending).toEqual(["bad", "mate"]);
    await batched(host, "d");
    await batched(host, "e");
    await host.advance(BATCH_MS);
    expect(waiting(stored()).pending).toEqual(["bad"]);
    expect(toasts()).toHaveLength(1);
    const logs = host.logs.filter((log) => log.includes("refused again"));
    expect(logs).toHaveLength(1);
    expect(stored().lastError).toBe(logs[0]);
    for (const report of [toasts()[0], logs[0]]) {
      expect(idsIn(report?.replaceAll("\n", "; "))).toEqual(["bad", "mate"]);
      expect(report).toContain("https://github.com/example/project/issues/7");
      expect(report).toContain("a hook refused it");
      expect(report).not.toContain(poison);
      expect(report).not.toContain("a secret plan");
    }
  });
});

describe("splitting the refused lines", () => {
  /** A stopped session with `count` refused lines, `e0` first, whose event `bad` is refused always. */
  async function backlog(count: number, bad?: number) {
    const made = await begun({ stored: { prompts: true } });
    const lift = stop(made.host);
    for (let n = 0; n < count; n += 1) {
      await batched(made.host, `e${String(n)}`, n === bad ? "poison" : undefined);
    }
    lift();
    made.host.submissions.length = 0;
    return made;
  }

  /** The person writes, and every round that brings on runs. */
  async function writes({ host, supervisor }: Awaited<ReturnType<typeof backlog>>): Promise<void> {
    supervisor.personWrote();
    await host.advance(BATCH_CAP_MS * 10);
  }

  it("gets every other line out wherever the bad one is, and leaves that one alone", async () => {
    for (const bad of [0, 3, 7]) {
      const made = await backlog(8, bad);
      made.host.refusal = (text) => (text.includes("poison") ? "a hook refused it" : undefined);
      for (let n = 0; n < 5; n += 1) {
        await writes(made);
      }
      expect(waiting(made.stored()).pending, String(bad)).toEqual([`e${String(bad)}`]);
      const before = made.host.submissions.length;
      await batched(made.host, "new");
      await made.host.advance(BATCH_CAP_MS);
      expect(sent(made.host).slice(before), String(bad)).toEqual([["new"], [`e${String(bad)}`]]);
    }
  });

  it("sends what a later stop refused together, before and apart from a line already alone", async () => {
    const made = await backlog(2, 0);
    const refuses = (text: string): string | undefined =>
      text.includes("poison") ? "a hook refused it" : undefined;
    made.host.refusal = refuses;
    for (let n = 0; n < 3; n += 1) {
      await writes(made);
    }
    expect(waiting(made.stored()).pending).toEqual(["e0"]);
    stop(made.host);
    await batched(made.host, "x");
    await batched(made.host, "y");
    made.host.refusal = refuses;
    made.host.submissions.length = 0;
    await writes(made);
    expect(sent(made.host)).toEqual([["x", "y"], ["e0"]]);
    expect(waiting(made.stored()).pending).toEqual(["e0"]);
  });

  it("gets a backlog over a size limit out in smaller prompts", async () => {
    const made = await backlog(40);
    // One input for each group refused, of 40, 20, 20 and four of 10, and one for what is left.
    made.host.refusal = (text) => (text.length > 2000 ? "too long" : undefined);
    for (let n = 0; n < 8; n += 1) {
      await writes(made);
    }
    expect(made.stored().pending).toEqual([]);
  });

  it("sends the next half once the one before it is delivered, with no other event", async () => {
    const made = await backlog(4);
    made.host.refusal = (text) => (idsIn(text).length > 2 ? "too long" : undefined);
    await writes(made);
    expect(sent(made.host)).toEqual([["e0", "e1", "e2", "e3"]]);
    await writes(made);
    expect(sent(made.host).slice(1)).toEqual([
      ["e0", "e1"],
      ["e2", "e3"],
    ]);
  });

  it("keeps the lines together while the session stays stopped", async () => {
    const made = await backlog(3);
    const lift = stop(made.host);
    await made.supervisor.set("prompts", true);
    await made.host.advance(BATCH_MS);
    made.supervisor.personWrote();
    await batched(made.host, "new");
    expect(sent(made.host)).toEqual([["e0", "e1", "e2"], ["new"], ["e0", "e1", "e2"]]);
    lift();
    await writes(made);
    expect(sent(made.host).at(-1)).toEqual(["e0", "e1", "e2", "new"]);
    expect(made.stored().pending).toEqual([]);
  });
});

describe("a submission made in an earlier session", () => {
  /** A session whose submission of `a` is in flight when it goes on under the key `s2`. */
  async function cleared() {
    const made = await begun({ stored: { prompts: true } });
    const calls = byHand(made.host);
    await batched(made.host, "a");
    made.supervisor.end("clear");
    await made.supervisor.rekey("s2");
    const pending = (): string[] =>
      waiting(readEntry(made.host.store.get("session/s2"), 0) ?? emptyEntry(0)).pending;
    return { ...made, calls, pending };
  }

  it("does not hold up the new session when it throws or never answers", async () => {
    for (const throws of [true, false]) {
      const { host, supervisor, calls, pending } = await cleared();
      if (throws) {
        await calls[0]?.fail("no session is bound");
      }
      expect(supervisor.report().suspended).toBeUndefined();
      await batched(host, "b");
      expect(sent(host)).toEqual([["a"], ["a", "b"]]);
      expect(idsIn(calls[1]?.text.split(RESUBMIT_NOTE)[1]?.split("\n\n")[0])).toEqual(["a"]);
      await calls[1]?.answer(delivered);
      expect(pending()).toEqual([]);
      await batched(host, "c");
      expect(sent(host).at(-1)).toEqual(["c"]);
    }
  });

  it("still counts as delivered, so its line is not sent again", async () => {
    const { host, calls, pending } = await cleared();
    await calls[0]?.answer(delivered);
    expect(pending()).toEqual([]);
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(1);
  });

  it("leaves the new session's round alone when its answer comes late", async () => {
    const { host, supervisor, calls, pending } = await cleared();
    await host.advance(BATCH_MS);
    expect(sent(host)).toEqual([["a"], ["a"]]);
    await calls[0]?.answer(dropped);
    expect(supervisor.report().entry.pending[0]?.submitting).toBe(true);
    await batched(host, "b");
    expect(host.submissions).toHaveLength(2);
    await calls[1]?.answer(delivered);
    expect(pending()).toEqual(["b"]);
  });
});

describe("a suspension", () => {
  it("ends with the person's next prompt, unless the session ended", async () => {
    for (const ends of [false, true]) {
      const { host, supervisor } = await begun({ stored: { prompts: true } });
      const calls = byHand(host);
      await batched(host, "a");
      await calls[0]?.fail("no session is bound");
      if (ends) {
        supervisor.end("other");
      }
      supervisor.personWrote();
      await host.advance(BATCH_MS);
      expect(sent(host)).toEqual(ends ? [["a"]] : [["a"], ["a"]]);
      expect(supervisor.report().suspended === undefined).toBe(!ends);
    }
  });
});

describe("the start of a session with pending lines", () => {
  const stored = { prompts: true, pending: [{ id: "p", text: "- p; id p" }] };

  it("opens the listener when its submission throws, and the person's prompt delivers the line", async () => {
    const host = new FakeHost();
    const submit = host.submit.bind(host);
    host.submit = (text) => {
      host.submissions.push(text);
      return Promise.reject(new Error("no session is bound"));
    };
    const made = await begun({ host, stored });
    expect(made.supervisor.report().suspended).toContain("no session is bound");
    expect(host.children).toHaveLength(1);
    await batched(host, "a");
    expect(waiting(made.stored()).pending).toEqual(["p", "a"]);
    host.submit = submit;
    made.supervisor.personWrote();
    await host.advance(BATCH_MS);
    expect(sent(host)).toEqual([["p"], ["p", "a"]]);
    expect(made.stored().pending).toEqual([]);
    expect(host.children).toHaveLength(1);
  });

  it("submits them under a key that comes while they are being marked", async () => {
    const host = new FakeHost();
    const { supervisor } = make({ host, stored });
    const set = host.storeSet.bind(host);
    let moved: Promise<void> | undefined;
    host.storeSet = (key, value) => {
      const marked = (value as Entry).pending.some((line) => line.submitting === true);
      if (marked && moved === undefined) {
        moved = supervisor.rekey("s2");
      }
      return set(key, value);
    };
    await begin(supervisor, host);
    await moved;
    await host.advance(BATCH_MS);
    expect(sent(host)).toEqual([["p"]]);
    expect(readEntry(host.store.get("session/s2"), 0)?.pending).toEqual([]);
    expect(host.children).toHaveLength(1);
  });

  it("opens the listener at the next session start when the session ended during it", async () => {
    const host = new FakeHost();
    const { supervisor } = make({ host, stored });
    const beginning = supervisor.begin();
    await flush();
    supervisor.end("other");
    await host.advance(0);
    await beginning;
    await host.advance(BATCH_CAP_MS);
    expect(host.children).toEqual([]);
    expect(host.submissions).toEqual([]);
    await supervisor.rekey("s1");
    await host.advance(BATCH_MS);
    expect(host.children).toHaveLength(1);
    expect(sent(host)).toEqual([["p"]]);
  });

  it("opens it too when that start comes while the first still runs", async () => {
    const host = new FakeHost();
    const { supervisor } = make({ host, stored });
    const beginning = supervisor.begin();
    await flush();
    supervisor.end("other");
    await supervisor.rekey("s1");
    expect(host.children).toEqual([]);
    await host.advance(0);
    await beginning;
    await host.advance(BATCH_CAP_MS);
    expect(host.children).toHaveLength(1);
    expect(sent(host)).toEqual([["p"]]);
  });

  it("leaves the status alone when an open fails after the session ended", async () => {
    const host = new FakeHost();
    let refuse: () => void = () => undefined;
    const open = host.open.bind(host);
    host.open = () =>
      new Promise((_resolve, reject) => {
        refuse = () => {
          reject(new Error("closed"));
        };
      });
    const { supervisor } = await begun({ host, stored: { prompts: true } });
    supervisor.end("other");
    refuse();
    await flush();
    expect(supervisor.report().status).toBe("off");
    host.open = open;
    await supervisor.rekey("s1");
    expect(host.children).toHaveLength(1);
  });
});

describe("a replaced supervisor", () => {
  it("opens no listener, stores nothing and refuses changes, whatever still reaches it", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true, toasts: true } });
    await comes(host, "a");
    supervisor.replace();
    await supervisor.settled();
    const entry = structuredClone(host.store.get(KEY));
    const url = "https://github.com/example/project/issues/7";
    await supervisor.rekey("s1");
    await supervisor.rekey("s2");
    expect(await supervisor.set("directives", true)).toContain("was not made");
    expect(await supervisor.mark(url, "approval")).toHaveProperty("refused");
    supervisor.note("a late note");
    supervisor.personWrote();
    await host.advance(BATCH_CAP_MS);
    expect(host.children).toHaveLength(1);
    expect(host.submissions).toEqual([]);
    expect(host.store.get(KEY)).toEqual(entry);
    expect(host.store.has("session/s2")).toBe(false);
  });

  it("stores nothing for an event it was still routing", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    const keys = host.storeKeys.bind(host);
    let read: () => void = () => undefined;
    host.storeKeys = () =>
      new Promise((resolve) => {
        read = () => {
          resolve(keys());
        };
      });
    await comes(host, "a");
    supervisor.replace();
    await supervisor.settled();
    const entry = structuredClone(host.store.get(KEY));
    read();
    await host.advance(BATCH_CAP_MS);
    expect(host.store.get(KEY)).toEqual(entry);
    expect(host.submissions).toEqual([]);
  });
});

describe("between the two submissions of a round", () => {
  /** A session with `a` refused and `b` in the first submission of a round, answered by hand. */
  async function inRound(stored: Partial<Entry> = { prompts: true }) {
    const made = await begun({ stored });
    stop(made.host);
    await batched(made.host, "a");
    const calls = byHand(made.host);
    await batched(made.host, "b");
    expect(sent(made.host)).toEqual([["a"], ["b"]]);
    return { ...made, calls };
  }

  it("marks only the submission's own lines, and stores the first answer before the second call", async () => {
    const { calls, stored } = await inRound();
    expect(waiting(stored())).toEqual({ pending: ["a", "b"], submitting: ["b"] });
    await calls[0]?.answer(delivered);
    expect(idsIn(calls[1]?.text)).toEqual(["a"]);
    expect(waiting(stored())).toEqual({ pending: ["a"], submitting: ["a"] });
    await calls[1]?.answer(delivered);
    expect(stored().pending).toEqual([]);
  });

  it("hands over to a new supervisor during either submission, which submits each line once", async () => {
    for (const second of [false, true]) {
      const { host, supervisor, calls } = await inRound();
      if (second) {
        await calls[0]?.answer(delivered);
      }
      const flying = calls.at(-1);
      supervisor.replace();
      await supervisor.settled();
      const next = new FakeHost(host.store);
      const { stored } = await begun({ host: next });
      const left = second ? ["a"] : ["b", "a"];
      expect(sent(next)).toEqual([left]);
      const [plain, noted] = (next.submissions[0] ?? "").split(RESUBMIT_NOTE);
      expect(idsIn(plain)).toEqual([]);
      expect(idsIn(noted?.split("\n\n")[0])).toEqual([left[0]]);
      await batched(next, "c");
      const submissions = host.submissions.length;
      const entry = structuredClone(stored());
      const logs = host.logs.length;
      await flying?.answer(dropped);
      expect(host.logs).toHaveLength(logs);
      await host.advance(BATCH_CAP_MS);
      expect(host.submissions).toHaveLength(submissions);
      expect(stored()).toEqual(entry);
      expect(sent(next)).toEqual([left, ["c"]]);
    }
  });

  it("applies an answer that comes between a session's end and its next start", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    const calls = byHand(host);
    await batched(host, "a");
    supervisor.end("other");
    await calls[0]?.answer(delivered);
    expect(stored().pending).toEqual([]);
    await supervisor.rekey("s1");
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(1);
    await batched(host, "b");
    expect(sent(host)).toEqual([["a"], ["b"]]);
    await calls[1]?.answer(delivered);
    expect(stored().pending).toEqual([]);
  });

  it("makes no second submission once the last setting is off", async () => {
    const { host, supervisor, calls, stored } = await inRound();
    await supervisor.set("prompts", false);
    expect(stored().pending).toEqual([]);
    await calls[0]?.answer(delivered);
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(2);
    expect(stored().pending).toEqual([]);
  });

  it("does not make a call once prompts are off, and sends the lines when they are on again", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true, toasts: true } });
    const set = host.storeSet.bind(host);
    let change: Promise<unknown> | undefined;
    host.storeSet = (key, value) => {
      const marked = (value as Entry).pending.some((line) => line.submitting === true);
      if (marked && change === undefined) {
        change = supervisor.set("prompts", false);
      }
      return set(key, value);
    };
    await batched(host, "a");
    await change;
    expect(host.submissions).toEqual([]);
    expect(waiting(stored())).toEqual({ pending: ["a"], submitting: [] });
    await supervisor.set("prompts", true);
    await host.advance(BATCH_MS);
    expect(sent(host)).toEqual([["a"]]);
    expect(stored().pending).toEqual([]);
  });

  it("leaves the lines of a second submission that throws pending and unmarked", async () => {
    const { host, supervisor, calls, stored } = await inRound();
    await calls[0]?.answer(delivered);
    await calls[1]?.fail("no session is bound");
    expect(waiting(stored())).toEqual({ pending: ["a"], submitting: [] });
    expect(supervisor.report().suspended).toContain("no session is bound");
    await supervisor.rekey("s1");
    await host.advance(BATCH_MS);
    expect(sent(host).slice(3)).toEqual([["a"]]);
  });
});

describe("what sends refused lines again", () => {
  it("sends a line refused while the person writes, the key changes or a setting goes on", async () => {
    const triggers: Record<string, (supervisor: Supervisor) => unknown> = {
      person: (supervisor) => {
        supervisor.personWrote();
      },
      key: (supervisor) => supervisor.rekey("s2"),
      prompts: (supervisor) => supervisor.set("prompts", true),
      directives: (supervisor) => supervisor.set("directives", true),
    };
    for (const [name, trigger] of Object.entries(triggers)) {
      for (const before of [0, BATCH_MS]) {
        const { host, supervisor } = await begun({ stored: { prompts: true } });
        const calls = byHand(host);
        await batched(host, "a");
        await trigger(supervisor);
        // The batch fires during the submission, or only after its refusal.
        await host.advance(before);
        await calls[0]?.answer(dropped);
        await host.advance(BATCH_MS);
        expect(sent(host), name).toEqual([["a"], ["a"]]);
        await calls[1]?.answer(dropped);
        await host.advance(BATCH_CAP_MS);
        expect(host.submissions, name).toHaveLength(2);
      }
    }
  });

  it("sends them at the session start after an end, under the same key", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    const lift = stop(host);
    await batched(host, "a");
    supervisor.end("other");
    lift();
    await supervisor.rekey("s1");
    await host.advance(BATCH_MS);
    expect(sent(host)).toEqual([["a"], ["a"]]);
  });

  it("sends nothing again at a session start that keeps a running session's key", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    stop(host);
    await batched(host, "a");
    await supervisor.rekey("s1");
    await host.advance(BATCH_CAP_MS);
    expect(host.submissions).toHaveLength(1);
  });

  it("sends them after the person's input even when the new lines are refused, and apart from those", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    stop(host);
    await batched(host, "a");
    supervisor.personWrote();
    await batched(host, "b");
    expect(sent(host)).toEqual([["a"], ["b"], ["a"]]);
    expect(waiting(stored()).pending).toEqual(["a", "b"]);
  });

  it("sends a line that comes during a submission in the next round, delivered or refused", async () => {
    for (const answer of [delivered, dropped]) {
      const { host } = await begun({ stored: { prompts: true } });
      const calls = byHand(host);
      await batched(host, "a");
      await batched(host, "b");
      expect(host.submissions).toHaveLength(1);
      await calls[0]?.answer(answer);
      await host.advance(BATCH_MS);
      expect(sent(host)).toEqual([["a"], ["b"]]);
    }
  });

  it("does nothing on the person's input with no refused line, and leaves a waiting batch alone", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    supervisor.personWrote();
    expect(host.armed()).toEqual([]);
    await comes(host, "a");
    await host.advance(1500);
    supervisor.personWrote();
    expect(host.armed()).toEqual([500]);
    await host.advance(500);
    expect(sent(host)).toEqual([["a"]]);
  });

  it("reports the refusals of a stop once, and again after the person's input", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    stop(host);
    const reports = (): string[] =>
      host.logs.filter((log) => log.startsWith("a prompt was refused"));
    await batched(host, "a");
    await batched(host, "b");
    expect(reports()).toHaveLength(1);
    expect(reports()[0]).toContain("the session is stopped");
    expect(reports()[0]).toContain("; id a");
    expect(reports()[0]).not.toContain("Please look.");
    expect(stored().lastError).toBe(reports()[0]);
    supervisor.personWrote();
    await batched(host, "c");
    expect(reports()).toHaveLength(2);
    expect(reports()[1]).toContain("; id c");
  });
});

describe("the line about a wait for the runner", () => {
  const away = { status: "waiting", message: "the runner is not running" } as const;
  const outages = (text: string | undefined): number =>
    (text ?? "").split("\n").filter((line) => line.startsWith("- runner: ")).length;

  it("is not sent once the wait it reported is over", async () => {
    const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
    const lift = stop(host);
    await batched(host, "a");
    host.child().line(away);
    await host.advance(RUNNER_GRACE_MS + BATCH_MS);
    expect(outages(host.submissions.at(-1))).toBe(1);
    host.child().line(FACTS_LINE);
    await batched(host, "b");
    expect(waiting(stored()).pending).toEqual(["a", "b"]);
    lift();
    supervisor.personWrote();
    await host.advance(BATCH_MS);
    expect(outages(host.submissions.at(-1))).toBe(0);
    expect(sent(host).at(-1)).toEqual(["a", "b"]);
  });

  it("does not use up the trigger of the refused lines behind it once its wait is over", async () => {
    // The runner comes back before the round, or only while the round stores its marks.
    for (const late of [false, true]) {
      const { host, supervisor, stored } = await begun({ stored: { prompts: true } });
      const lift = stop(host);
      await batched(host, "a");
      await batched(host, "b");
      lift();
      host.refusal = (text) => (idsIn(text).length > 1 ? "too long" : undefined);
      supervisor.personWrote();
      await host.advance(BATCH_MS);
      stop(host);
      host.child().line(away);
      await host.advance(RUNNER_GRACE_MS + BATCH_MS);
      lift();
      const before = host.submissions.length;
      if (late) {
        const set = host.storeSet.bind(host);
        host.storeSet = async (key, value) => {
          const marked = (value as Entry).pending.find((line) => line.submitting === true);
          if (marked?.id.startsWith("runner-") === true) {
            host.child().line(FACTS_LINE);
            await flush();
          }
          await set(key, value);
        };
      } else {
        host.child().line(FACTS_LINE);
      }
      supervisor.personWrote();
      await host.advance(BATCH_MS);
      if (!late) {
        expect(sent(host).slice(before)).toEqual([["a"]]);
      }
      await host.advance(BATCH_CAP_MS);
      await host.advance(BATCH_CAP_MS);
      await host.advance(BATCH_CAP_MS);
      expect(sent(host).slice(before)).toEqual([["a"], ["b"]]);
      expect(stored().pending).toEqual([]);
    }
  });

  it("is sent only for the wait still going on", async () => {
    const { host, supervisor } = await begun({ stored: { prompts: true } });
    const lift = stop(host);
    host.child().line({ ...away, message: "first wait" });
    await host.advance(RUNNER_GRACE_MS + BATCH_MS);
    host.child().line(FACTS_LINE);
    await flush();
    host.child().line({ ...away, message: "second wait" });
    await host.advance(RUNNER_GRACE_MS + BATCH_MS);
    lift();
    supervisor.personWrote();
    await host.advance(BATCH_MS);
    expect(outages(host.submissions.at(-1))).toBe(1);
    expect(host.submissions.at(-1)).toContain("second wait");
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
      `- prompt delivery: suspended until your next prompt or the next session start: ${unbound}`,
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
    await begin(next, host);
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
    expect(atLeast("2.1.349", MIN_VERSION)).toBe(true);
    expect(atLeast("2.10.0", MIN_VERSION)).toBe(true);
    expect(atLeast("2.1.348", MIN_VERSION)).toBe(false);
    expect(atLeast("2.1.99", MIN_VERSION)).toBe(false);
    expect(atLeast("garbage", MIN_VERSION)).toBe(false);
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
    const beginning = supervisor.begin();
    await flush();
    let answer: string | undefined = "not answered";
    const change = supervisor.set("prompts", true).then((given) => {
      answer = given;
    });
    await flush();
    expect(gates).toHaveLength(1);
    expect(answer).toBe("not answered");
    gates[0]?.();
    await beginning;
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
    await begin(supervisor, host);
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
