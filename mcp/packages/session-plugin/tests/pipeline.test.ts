// End to end through the real listener code: the session listener's listen() runs over an
// in-memory WatchService with an injected runner reading, and its lines reach the supervisor
// through a fake child. The listener's clock runs ten times faster than real time, so its backoff
// while the runner cannot be read takes a fraction of a second.
import type { MessageInitShape } from "@bufbuild/protobuf";
import { createRouterTransport } from "@connectrpc/connect";
import { ActorClass } from "@gen/mintswarm/watch/v1/common_pb";
import {
  GapReason,
  ItemKind,
  MarkKind,
  StartAt,
  WatchService,
  type SubscribeRequest,
  type SubscribeResponseSchema,
} from "@gen/mintswarm/watch/v1/watch_pb";
import { describe, expect, it } from "vitest";
import { listen } from "../listener/listen";
import { parseOptions } from "../listener/options";
import type { RunnerReading } from "../listener/runner";
import { emptyEntry, readEntry } from "../hooks/entry";
import { TEXT_ASK } from "../hooks/render";
import { Supervisor } from "../hooks/supervisor";
import { FakeChild, FakeHost, flush } from "./fake-mod";

type Response = MessageInitShape<typeof SubscribeResponseSchema>;

const KEY = "session/s1";

/** How many times faster than real time the listener's clock runs. */
const SPEED = 10;
const LISTENER = "/repo/build/mcp/session-plugin/listener.mjs";

/** An in-memory plane: a log of events, cursors that have expired, and live subscribers. */
class Plane {
  readonly events: Response[] = [];
  readonly requests: SubscribeRequest[] = [];
  /** Cursors the plane has pruned: a subscription after one gets a GAP mark first. */
  readonly expired = new Set<string>();
  /** Whether a subscription after a cursor serves that cursor's event again. */
  replay = false;
  /** How many runner readings fail before one answers. */
  runnerFailures = 0;
  /** How many runner readings were made. */
  readings = 0;
  private readonly wakers = new Set<() => void>();

  /** Appends a maintainer comment numbered `n`, cursor `epoch.<n>`. */
  comment(n: number): void {
    this.events.push({
      message: {
        case: "event",
        value: {
          cursor: `epoch.${String(n)}`,
          id: `0190a5e8-0000-7000-8000-${String(n).padStart(12, "0")}`,
          kind: "github.webhook",
          subject: {
            repository: "example/project",
            itemKind: ItemKind.ISSUE,
            number: 7n,
            url: "https://github.com/example/project/issues/7",
            title: { text: "a title" },
          },
          actor: { login: "zmij", class: ActorClass.MAINTAINER },
          attributes: { event: "issue_comment", action: "created" },
          summary: `zmij commented on example/project#7 (${String(n)})`,
          body: {
            case: "githubWebhook",
            value: {
              event: "issue_comment",
              action: "created",
              body: { text: `comment number ${String(n)}` },
            },
          },
        },
      },
    });
    for (const wake of this.wakers) {
      wake();
    }
  }

  /** The runner reading the listener is given: it fails `runnerFailures` times, then answers. */
  readRunner(): Promise<RunnerReading> {
    this.readings += 1;
    if (this.runnerFailures > 0) {
      this.runnerFailures -= 1;
      return Promise.resolve({ ok: false, message: "the runner is not running: ENOENT" });
    }
    return Promise.resolve({
      ok: true,
      runner: { runnerVersion: "0.9.0-test", planeConnection: "PLANE_CONNECTION_STATE_CONNECTED" },
      facts: {
        repositories: [{ repoKey: "main", ownerName: "example/project", workBranch: "trunk" }],
      },
    });
  }

  private cursorOf(index: number): string {
    const event = this.events[index]?.message;
    return event?.case === "event" ? (event.value.cursor ?? "") : "";
  }

  private from(request: SubscribeRequest): { index: number; gap: boolean } {
    if (request.start.case === "after") {
      const after = request.start.value;
      if (this.expired.has(after)) {
        return { index: 0, gap: true };
      }
      const at = this.events.findIndex((_event, index) => this.cursorOf(index) === after);
      return { index: at === -1 ? 0 : this.replay ? at : at + 1, gap: false };
    }
    return { index: request.start.value === StartAt.OLDEST ? 0 : this.events.length, gap: false };
  }

  transport() {
    return createRouterTransport(({ service }) => {
      service(WatchService, {
        getServerInfo: () => ({
          storeEpoch: "epoch",
          protocolMinor: 1,
          retention: { maxAge: { seconds: 604_800n } },
        }),
        subscribe: (request, context) => this.subscribe(request, context.signal),
      });
    });
  }

  private async *subscribe(
    request: SubscribeRequest,
    signal: AbortSignal,
  ): AsyncGenerator<Response> {
    this.requests.push(request);
    const start = this.from(request);
    if (start.gap) {
      yield {
        message: {
          case: "mark",
          value: {
            kind: MarkKind.GAP,
            gapReason: GapReason.CURSOR_EXPIRED,
            prunedBefore: { seconds: 1_796_000_000n },
          },
        },
      };
    }
    let index = start.index;
    let caughtUp = false;
    while (!signal.aborted) {
      while (index < this.events.length) {
        const event = this.events[index];
        index += 1;
        if (event !== undefined) {
          yield event;
        }
      }
      if (!caughtUp) {
        caughtUp = true;
        yield {
          message: {
            case: "mark",
            value: { kind: MarkKind.CAUGHT_UP, cursor: this.cursorOf(index - 1) },
          },
        };
      }
      await new Promise<void>((resolve) => {
        const wake = (): void => {
          this.wakers.delete(wake);
          resolve();
        };
        this.wakers.add(wake);
        signal.addEventListener("abort", wake, { once: true });
      });
    }
  }
}

/** A fake child that runs the real listen() against `plane`. */
class ListenerChild extends FakeChild {
  private readonly stop = new AbortController();

  constructor(argv: readonly string[], plane: Plane) {
    super(argv);
    const options = parseOptions(argv.slice(2));
    void listen(options, {
      connect: () => ({ transport: plane.transport(), close: () => undefined }),
      ...(options.root === undefined ? {} : { readRunner: () => plane.readRunner() }),
      clock: {
        setTimeout: (callback, ms) => setTimeout(callback, ms / SPEED),
        clearTimeout: (handle) => {
          clearTimeout(handle as ReturnType<typeof setTimeout>);
        },
      },
      random: () => 0,
      write: (line) => {
        this.line(line);
      },
      parentGone: () => false,
      signal: this.stop.signal,
    });
  }

  override close(): Promise<void> {
    this.stop.abort();
    return super.close();
  }

  /** Ends the child as a crash would. */
  kill(): void {
    this.stop.abort();
    this.exit(1);
  }
}

/** Waits, with real time for the in-memory stream, until `done` holds. */
async function until(done: () => boolean): Promise<void> {
  for (let round = 0; round < 200 && !done(); round += 1) {
    await flush();
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  expect(done()).toBe(true);
}

function setup(plane: Plane, host = new FakeHost()) {
  host.onOpen = (argv) => new ListenerChild(argv, plane);
  const supervisor = (interactive = true) =>
    new Supervisor({
      host,
      session: "s1",
      interactive,
      root: "/repo",
      listener: LISTENER,
      plane: "http://plane",
      env: undefined,
      random: () => 0,
    });
  const entry = () => readEntry(host.store.get(KEY), 0);
  return { host, supervisor, entry };
}

describe("the pipeline from the watch stream to the session", () => {
  it("delivers nothing while the runner cannot be read, then a maintainer comment as one prompt with its id and without its text, after /msw-events prompts on", async () => {
    const plane = new Plane();
    plane.comment(1);
    plane.runnerFailures = 2;
    const { host, supervisor, entry } = setup(plane);
    const current = supervisor();
    await current.begin();
    await current.set("prompts", true);
    expect(host.children[0]?.argv).toEqual([
      "node",
      LISTENER,
      "--root",
      "/repo",
      "--plane",
      "http://plane",
    ]);
    await until(() => current.report().runner?.kind === "waiting");
    expect(current.report().status).toBe("waiting for project facts");
    expect(plane.requests).toEqual([]);
    await until(() => plane.requests.length === 1);
    expect(plane.readings).toBe(3);
    expect(current.report().runner?.kind).toBe("state");
    expect(plane.requests[0]?.start).toEqual({ case: "startAt", value: StartAt.NOW });
    await until(() => current.report().status === "connected");
    // A wait shorter than the grace period is never reported.
    expect(entry()?.lastError).toBeUndefined();
    plane.comment(2);
    await until(() => current.report().entry.pending.length === 1);
    await host.advance(2000);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]).toContain("commented on example/project#7 (2)");
    expect(host.submissions[0]).toContain("; id 0190a5e8-0000-7000-8000-000000000002; ");
    expect(host.submissions[0]).toContain(TEXT_ASK);
    expect(host.submissions[0]).not.toContain("comment number");
    expect(host.submissions[0]).not.toContain("example/project#7 (1)");
    current.end("other");
  });

  it("delivers events appended while the session was closed after a reload, from the stored cursor", async () => {
    const plane = new Plane();
    const { host, supervisor, entry } = setup(plane);
    host.store.set(KEY, { ...emptyEntry(host.time), prompts: true });
    const first = supervisor();
    await first.begin();
    await until(() => first.report().status === "connected");
    plane.comment(1);
    await until(() => entry()?.cursor === "epoch.1");
    await host.advance(2000);
    first.end("prompt_input_exit");
    plane.comment(2);
    plane.comment(3);

    const second = supervisor();
    await second.begin();
    await until(() => entry()?.cursor === "epoch.3");
    expect(host.child().argv).toEqual([
      "node",
      LISTENER,
      "--root",
      "/repo",
      "--plane",
      "http://plane",
      "--after",
      "epoch.1",
    ]);
    expect(plane.requests.at(-1)?.start).toEqual({ case: "after", value: "epoch.1" });
    await host.advance(2000);
    expect(host.submissions).toHaveLength(2);
    expect(host.submissions[1]).toContain("example/project#7 (2)");
    expect(host.submissions[1]).toContain("example/project#7 (3)");
    expect(host.submissions[1]).not.toContain("example/project#7 (1)");
    second.end("other");
  });

  it("gives a gap toast and a sweep line after a forced expiry of the stored cursor", async () => {
    const plane = new Plane();
    plane.comment(1);
    plane.expired.add("epoch.old");
    const { host, supervisor, entry } = setup(plane);
    host.store.set(KEY, {
      ...emptyEntry(host.time),
      prompts: true,
      toasts: true,
      cursor: "epoch.old",
      cursor_at: 1,
    });
    const current = supervisor();
    await current.begin();
    await until(() => entry()?.cursor === "epoch.1");
    expect(
      host.toasts.some((toast) => toast.startsWith("mintswarm: events lost before 2026-")),
    ).toBe(true);
    expect(entry()?.pending.some((line) => line.text.includes("sweep the tracker"))).toBe(true);
    await host.advance(2000);
    expect(host.submissions[0]).toContain("GAP_REASON_CURSOR_EXPIRED");
    current.end("other");
  });

  it("delivers an event replayed across a listener restart once", async () => {
    const plane = new Plane();
    plane.replay = true;
    const { host, supervisor, entry } = setup(plane);
    host.store.set(KEY, { ...emptyEntry(host.time), prompts: true, toasts: true });
    const current = supervisor();
    await current.begin();
    await until(() => current.report().status === "connected");
    plane.comment(1);
    await until(() => entry()?.cursor === "epoch.1");
    const crashed = host.child();
    expect(crashed).toBeInstanceOf(ListenerChild);
    if (crashed instanceof ListenerChild) {
      crashed.kill();
    }
    await host.advance(1000);
    await until(() => host.children.length === 2 && plane.requests.length === 2);
    expect(plane.requests[1]?.start).toEqual({ case: "after", value: "epoch.1" });
    await until(() => current.report().status === "connected");
    await host.advance(2000);
    expect(host.toasts.filter((toast) => toast.includes("commented"))).toHaveLength(1);
    expect(host.submissions).toHaveLength(1);
    expect(host.submissions[0]?.match(/example\/project#7 \(1\)/g)).toHaveLength(1);
    current.end("other");
  });
});
