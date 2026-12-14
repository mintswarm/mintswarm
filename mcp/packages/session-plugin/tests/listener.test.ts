import type { MessageInitShape } from "@bufbuild/protobuf";
import { Code, ConnectError, createRouterTransport, type Transport } from "@connectrpc/connect";
import {
  MarkKind,
  StartAt,
  WatchService,
  type SubscribeRequest,
  type SubscribeResponseSchema,
} from "@gen/mintswarm/watch/v1/watch_pb";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HolderRecord } from "../listener/holders";
import { backoffMs, codeName, listen, type Line } from "../listener/listen";
import type { Options } from "../listener/options";
import type { RunnerReading } from "../listener/runner";
import type {
  ProjectFactsResponseJson,
  StatusResponseJson,
} from "@gen/mintswarm/runner/local/v1/job_tools_pb";

type Response = MessageInitShape<typeof SubscribeResponseSchema>;

/** What one connection's server does. */
interface Script {
  /** `GetServerInfo` never answers. */
  readonly hangInfo?: boolean;
  /** The calls fail as a connection that cannot be made would, before reaching any handler. */
  readonly unreachable?: boolean;
  /** The stream's messages, in order. */
  readonly messages?: readonly Response[];
  /** How the stream ends after its messages: an error, silence, or a plain end when absent. */
  readonly end?: ConnectError | "silence";
}

function event(cursor: string): Response {
  return { message: { case: "event", value: { cursor, kind: "github.webhook" } } };
}

function mark(kind: MarkKind, cursor: string): Response {
  return { message: { case: "mark", value: { kind, cursor } } };
}

const caughtUp = (cursor: string): Response => mark(MarkKind.CAUGHT_UP, cursor);
const heartbeat = (cursor: string): Response => mark(MarkKind.HEARTBEAT, cursor);
const unavailable = (): ConnectError => new ConnectError("going away", Code.Unavailable);

/** Resolves when `signal` aborts. */
function aborted(signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve();
    }
    signal.addEventListener("abort", () => {
      resolve();
    });
  });
}

/** A transport whose every call fails with a plain error, as a refused connection does. */
function unreachableTransport(): Transport {
  const refused = (): never => {
    throw new Error("connect ECONNREFUSED 127.0.0.1:1");
  };
  return { unary: refused, stream: refused };
}

/**
 * Runs `listen` over `scripts`, one per connection, the last repeating, with a manual clock.
 * `stop` ends it; `result` is its exit code.
 */
function run(
  scripts: readonly Script[],
  options: Partial<Options> = {},
  extra: {
    random?: number;
    parentGone?: () => boolean;
    readRunner?: () => Promise<RunnerReading>;
    readHolders?: () => Promise<readonly HolderRecord[]>;
  } = {},
) {
  const lines: Line[] = [];
  const logs: string[] = [];
  const requests: SubscribeRequest[] = [];
  const connects: number[] = [];
  let closes = 0;
  let index = 0;
  const stopper = new AbortController();

  const connect = () => {
    const script = scripts[Math.min(index, scripts.length - 1)] ?? {};
    index += 1;
    connects.push(Date.now());
    const transport = script.unreachable
      ? unreachableTransport()
      : createRouterTransport(({ service }) => {
          service(WatchService, {
            async getServerInfo(_request, context) {
              if (script.hangInfo === true) {
                await aborted(context.signal);
              }
              return { storeEpoch: "epoch", protocolMinor: 1 };
            },
            async *subscribe(request, context) {
              requests.push(request);
              for (const message of script.messages ?? []) {
                yield message;
              }
              if (script.end === "silence") {
                await aborted(context.signal);
              } else if (script.end !== undefined) {
                throw script.end;
              }
            },
          });
        });
    return {
      transport,
      close: () => {
        closes += 1;
      },
    };
  };

  const result = listen(
    { plane: "http://plane", heartbeatSeconds: 15, ...options },
    {
      connect,
      clock: {
        setTimeout: (callback, ms) => setTimeout(callback, ms),
        clearTimeout: (handle) => {
          clearTimeout(handle as ReturnType<typeof setTimeout>);
        },
      },
      random: () => extra.random ?? 0,
      write: (line) => {
        lines.push(line);
      },
      parentGone: extra.parentGone ?? (() => false),
      signal: stopper.signal,
      ...(extra.readRunner === undefined ? {} : { readRunner: extra.readRunner }),
      ...(extra.readHolders === undefined ? {} : { readHolders: extra.readHolders }),
      log: (message) => {
        logs.push(message);
      },
    },
  );

  return {
    lines,
    logs,
    requests,
    connects,
    closes: () => closes,
    result,
    stop: async () => {
      stopper.abort();
      return result;
    },
  };
}

/** Each code with its canonical name first, for test titles. */
function named(codes: readonly Code[]): [string, Code][] {
  return codes.map((code) => [codeName(code), code]);
}

/** The status lines among `lines`. */
function statuses(lines: readonly Line[]): Line[] {
  return lines.filter((line) => "status" in line);
}

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
});

describe("listen", () => {
  it("writes the server line before every subscribe, then connected, events and marks", async () => {
    const harness = run([{ messages: [event("e.1"), caughtUp("e.1")], end: unavailable() }]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(harness.lines.slice(0, 5)).toEqual([
      { server: { storeEpoch: "epoch", protocolMinor: 1 } },
      { status: "connected" },
      { event: { cursor: "e.1", kind: "github.webhook" } },
      { mark: { kind: "MARK_KIND_CAUGHT_UP", cursor: "e.1" } },
      { status: "reconnecting", code: "UNAVAILABLE", message: "going away" },
    ]);
    expect(harness.lines[5]).toHaveProperty("server");
    expect(harness.requests.length).toBe(2);
    expect(harness.closes()).toBe(2);
  });

  it("asks for the heartbeat interval and starts now without --after", async () => {
    const harness = run([{ end: "silence" }], { heartbeatSeconds: 5 });
    await vi.advanceTimersByTimeAsync(10);
    await harness.stop();
    expect(harness.requests[0]?.heartbeatSeconds).toBe(5);
    expect(harness.requests[0]?.start).toEqual({ case: "startAt", value: StartAt.NOW });
  });

  it("starts after the --after cursor", async () => {
    const harness = run([{ end: "silence" }], { after: "e.7" });
    await vi.advanceTimersByTimeAsync(10);
    await harness.stop();
    expect(harness.requests[0]?.start).toEqual({ case: "after", value: "e.7" });
  });

  it("resumes after the last event's cursor", async () => {
    const harness = run([
      { messages: [caughtUp("e.1"), event("e.2"), event("e.3")], end: unavailable() },
      { end: "silence" },
    ]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(harness.requests[1]?.start).toEqual({ case: "after", value: "e.3" });
  });

  it("resumes after a mark's cursor", async () => {
    const harness = run(
      [{ messages: [caughtUp("e.1"), heartbeat("e.4")], end: unavailable() }, { end: "silence" }],
      { after: "e.0" },
    );
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(harness.requests[1]?.start).toEqual({ case: "after", value: "e.4" });
  });

  it("resumes at the oldest event after a CAUGHT_UP with an empty cursor", async () => {
    const harness = run([{ messages: [caughtUp("")], end: unavailable() }, { end: "silence" }]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(harness.requests[0]?.start).toEqual({ case: "startAt", value: StartAt.NOW });
    expect(harness.requests[1]?.start).toEqual({ case: "startAt", value: StartAt.OLDEST });
  });

  it("keeps the event's cursor past a HEARTBEAT with an empty cursor", async () => {
    const harness = run([
      { messages: [caughtUp(""), event("e.1"), heartbeat("")], end: unavailable() },
      { end: "silence" },
    ]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(harness.requests[1]?.start).toEqual({ case: "after", value: "e.1" });
  });

  it.each(named([Code.Unauthenticated, Code.PermissionDenied, Code.InvalidArgument]))(
    "stops on %s with a stopped line and exit code 1",
    async (_name, code) => {
      const harness = run([{ end: new ConnectError("refused", code) }]);
      await vi.advanceTimersByTimeAsync(10);
      await expect(harness.result).resolves.toBe(1);
      expect(statuses(harness.lines)).toEqual([
        { status: "stopped", code: codeName(code), message: "refused" },
      ]);
      expect(harness.connects.length).toBe(1);
    },
  );

  it.each(named([Code.Unavailable, Code.ResourceExhausted, Code.DeadlineExceeded]))(
    "retries on %s with a reconnecting line",
    async (_name, code) => {
      const harness = run([{ end: new ConnectError("busy", code) }, { end: "silence" }]);
      await vi.advanceTimersByTimeAsync(1_500);
      await harness.stop();
      expect(statuses(harness.lines)).toEqual([
        { status: "reconnecting", code: codeName(code), message: "busy" },
      ]);
      expect(harness.connects.length).toBe(2);
    },
  );

  it("retries a stream that ends without an error", async () => {
    const harness = run([{ messages: [caughtUp("e.1")] }, { end: "silence" }]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(statuses(harness.lines)).toEqual([
      { status: "connected" },
      { status: "reconnecting", message: "the stream ended" },
    ]);
    expect(harness.connects.length).toBe(2);
  });

  it("retries a connection error", async () => {
    const harness = run([{ unreachable: true }, { end: "silence" }]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    const [line] = statuses(harness.lines);
    expect(line).toMatchObject({ status: "reconnecting" });
    expect(harness.connects.length).toBe(2);
  });

  it("waits 1, 2, 4, 8, 16, 30 and 30 seconds between failed attempts", async () => {
    const harness = run([{ end: unavailable() }]);
    await vi.advanceTimersByTimeAsync(100_000);
    await harness.stop();
    const gaps = harness.connects.slice(1, 8).map((at, i) => at - (harness.connects[i] ?? 0));
    expect(gaps).toEqual([1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000]);
  });

  it("adds up to a quarter of jitter and never passes 30 seconds", () => {
    expect(backoffMs(0, 0.999)).toBeCloseTo(1_249.75);
    expect(backoffMs(3, 0.999)).toBeCloseTo(9_998);
    expect(backoffMs(4, 0.999)).toBeCloseTo(19_996);
    expect(backoffMs(5, 0.999)).toBe(30_000);
    expect(backoffMs(20, 0.999)).toBe(30_000);
  });

  it("resets the backoff after CAUGHT_UP", async () => {
    const harness = run([
      { end: unavailable() },
      { end: unavailable() },
      { messages: [caughtUp("e.1")], end: unavailable() },
      { end: "silence" },
    ]);
    await vi.advanceTimersByTimeAsync(10_000);
    await harness.stop();
    const gaps = harness.connects.slice(1, 4).map((at, i) => at - (harness.connects[i] ?? 0));
    expect(gaps).toEqual([1_000, 2_000, 1_000]);
  });

  it("reconnects after 45 seconds of silence by default and resumes after its cursor", async () => {
    const harness = run([{ messages: [caughtUp("e.3")], end: "silence" }, { end: "silence" }]);
    await vi.advanceTimersByTimeAsync(44_900);
    expect(statuses(harness.lines)).toEqual([{ status: "connected" }]);
    await vi.advanceTimersByTimeAsync(200);
    expect(statuses(harness.lines)).toEqual([
      { status: "connected" },
      { status: "reconnecting", message: "no message for 45 s" },
    ]);
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(harness.requests[1]?.start).toEqual({ case: "after", value: "e.3" });
    expect(harness.closes()).toBe(2);
  });

  it("restarts the silence timer on every message", async () => {
    const harness = run([{ messages: [caughtUp("e.1")], end: "silence" }], { heartbeatSeconds: 5 });
    await vi.advanceTimersByTimeAsync(14_900);
    expect(statuses(harness.lines)).toEqual([{ status: "connected" }]);
    await vi.advanceTimersByTimeAsync(200);
    await harness.stop();
    expect(statuses(harness.lines)).toEqual([
      { status: "connected" },
      { status: "reconnecting", message: "no message for 15 s" },
    ]);
  });

  it("reconnects after 45 seconds when GetServerInfo never answers", async () => {
    const harness = run([{ hangInfo: true }, { end: "silence" }]);
    await vi.advanceTimersByTimeAsync(44_900);
    expect(harness.lines).toEqual([]);
    await vi.advanceTimersByTimeAsync(200);
    await harness.stop();
    expect(statuses(harness.lines)).toEqual([
      { status: "reconnecting", message: "no message for 45 s" },
    ]);
  });

  it("exits 0 on a HEARTBEAT when the parent is gone", async () => {
    const harness = run(
      [{ messages: [caughtUp("e.1"), heartbeat("e.1")], end: "silence" }],
      {},
      { parentGone: () => true },
    );
    await vi.advanceTimersByTimeAsync(10);
    await expect(harness.result).resolves.toBe(0);
    expect(harness.lines.at(-1)).toEqual({
      mark: { kind: "MARK_KIND_HEARTBEAT", cursor: "e.1" },
    });
  });

  it("exits 0 on the interval tick when the parent is gone, even in backoff", async () => {
    let gone = false;
    const harness = run([{ end: unavailable() }], {}, { parentGone: () => gone });
    await vi.advanceTimersByTimeAsync(14_000);
    gone = true;
    await vi.advanceTimersByTimeAsync(1_000);
    await expect(harness.result).resolves.toBe(0);
  });
});

const RUNNER: StatusResponseJson = {
  runnerVersion: "9.9.9",
  planeConnection: "PLANE_CONNECTION_STATE_CONNECTED",
};
const FACTS: ProjectFactsResponseJson = {
  repositories: [{ repoKey: "main", ownerName: "o/n", workBranch: "trunk" }],
};
const good = (): RunnerReading => ({ ok: true, runner: RUNNER, facts: FACTS });
const down = (): RunnerReading => ({ ok: false, message: "the runner is not running: ENOENT" });

/** A reading that fails `failures` times, then answers, counting its calls. */
function reading(failures: number) {
  const state = { calls: 0, at: [] as number[] };
  const read = (): Promise<RunnerReading> => {
    state.calls += 1;
    state.at.push(Date.now());
    return Promise.resolve(state.calls <= failures ? down() : good());
  };
  return { state, read };
}

describe("listen with a runner reading", () => {
  it("writes waiting at backoff intervals and calls the plane not at all while the reading fails", async () => {
    const runner = reading(Number.POSITIVE_INFINITY);
    const harness = run([{ end: "silence" }], {}, { readRunner: runner.read });
    await vi.advanceTimersByTimeAsync(7_500);
    await harness.stop();
    expect(harness.connects).toEqual([]);
    expect(harness.lines).toEqual([
      { status: "waiting", message: "the runner is not running: ENOENT" },
      { status: "waiting", message: "the runner is not running: ENOENT" },
      { status: "waiting", message: "the runner is not running: ENOENT" },
      { status: "waiting", message: "the runner is not running: ENOENT" },
    ]);
    const gaps = runner.state.at.slice(1).map((at, i) => at - (runner.state.at[i] ?? 0));
    expect(gaps).toEqual([1_000, 2_000, 4_000]);
  });

  it("writes the runner's state before waiting when only the facts failed", async () => {
    const harness = run(
      [{ end: "silence" }],
      {},
      {
        readRunner: () =>
          Promise.resolve({ ok: false, runner: RUNNER, message: "the runner is not connected" }),
      },
    );
    await vi.advanceTimersByTimeAsync(10);
    await harness.stop();
    expect(harness.lines).toEqual([
      { runner: RUNNER },
      { status: "waiting", message: "the runner is not connected" },
    ]);
  });

  it("on the first good reading writes runner, facts, then server, and subscribes after --after", async () => {
    const runner = reading(2);
    const harness = run(
      [{ messages: [caughtUp("e.7")], end: "silence" }],
      { after: "e.5" },
      { readRunner: runner.read },
    );
    await vi.advanceTimersByTimeAsync(3_100);
    await harness.stop();
    expect(harness.lines).toEqual([
      { status: "waiting", message: "the runner is not running: ENOENT" },
      { status: "waiting", message: "the runner is not running: ENOENT" },
      { runner: RUNNER },
      { facts: FACTS },
      { server: { storeEpoch: "epoch", protocolMinor: 1 } },
      { status: "connected" },
      { mark: { kind: "MARK_KIND_CAUGHT_UP", cursor: "e.7" } },
    ]);
    expect(harness.connects).toHaveLength(1);
    expect(harness.requests[0]?.start).toEqual({ case: "after", value: "e.5" });
  });

  it("reads the runner again before every reconnect", async () => {
    const runner = reading(0);
    const harness = run(
      [{ messages: [caughtUp("e.1")], end: unavailable() }, { end: "silence" }],
      {},
      { readRunner: runner.read },
    );
    await vi.advanceTimersByTimeAsync(1_500);
    await harness.stop();
    expect(runner.state.calls).toBe(2);
    const kinds = harness.lines.map((line) => Object.keys(line)[0]);
    expect(kinds.slice(0, 7)).toEqual([
      "runner",
      "facts",
      "server",
      "status",
      "mark",
      "status",
      "runner",
    ]);
    expect(harness.requests[1]?.start).toEqual({ case: "after", value: "e.1" });
  });

  it("stops on a stop code after a good reading", async () => {
    const runner = reading(0);
    const harness = run(
      [{ end: new ConnectError("refused", Code.PermissionDenied) }],
      {},
      {
        readRunner: runner.read,
      },
    );
    await vi.advanceTimersByTimeAsync(10);
    await expect(harness.result).resolves.toBe(1);
    expect(harness.lines.at(-1)).toEqual({
      status: "stopped",
      code: "PERMISSION_DENIED",
      message: "refused",
    });
  });

  it("exits 0 while waiting when the parent is gone", async () => {
    let gone = false;
    const runner = reading(Number.POSITIVE_INFINITY);
    const harness = run(
      [{ end: "silence" }],
      {},
      {
        readRunner: runner.read,
        parentGone: () => gone,
      },
    );
    await vi.advanceTimersByTimeAsync(14_000);
    gone = true;
    await vi.advanceTimersByTimeAsync(1_000);
    await expect(harness.result).resolves.toBe(0);
    expect(harness.connects).toEqual([]);
  });

  it("ends on an abort while waiting, and while a reading hangs", async () => {
    const waiting = run([{ end: "silence" }], {}, { readRunner: reading(Infinity).read });
    await vi.advanceTimersByTimeAsync(10);
    await expect(waiting.stop()).resolves.toBe(0);

    const hanging = run(
      [{ end: "silence" }],
      {},
      {
        readRunner: () => new Promise<RunnerReading>(() => undefined),
      },
    );
    await vi.advanceTimersByTimeAsync(10);
    await expect(hanging.stop()).resolves.toBe(0);
    expect(hanging.lines).toEqual([]);
    expect(hanging.connects).toEqual([]);
  });

  it("without a reading, writes no runner or facts line and keeps the base's order", async () => {
    const harness = run([{ messages: [caughtUp("e.1")], end: "silence" }]);
    await vi.advanceTimersByTimeAsync(10);
    await harness.stop();
    expect(harness.lines.map((line) => Object.keys(line)[0])).toEqual(["server", "status", "mark"]);
  });
});

describe("listen with holder records", () => {
  const held = (issue: number): HolderRecord => ({
    session: "s-1",
    repository: "o/n",
    issue,
    branch: `mintswarm/${String(issue)}-x`,
  });

  it("writes a holders line after each facts line, and on a tick only when the records changed", async () => {
    let records: HolderRecord[] = [held(1)];
    const harness = run(
      [{ messages: [caughtUp("e.1")], end: unavailable() }, { end: "silence" }],
      {},
      { readRunner: reading(0).read, readHolders: () => Promise.resolve(records) },
    );
    await vi.advanceTimersByTimeAsync(1_500);
    const kinds = harness.lines.map((line) => Object.keys(line)[0]);
    expect(kinds.slice(0, 3)).toEqual(["runner", "facts", "holders"]);
    expect(harness.lines[2]).toEqual({ holders: [held(1)] });
    expect(kinds.slice(7, 10)).toEqual(["runner", "facts", "holders"]);
    const before = harness.lines.length;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(harness.lines.slice(before).filter((line) => "holders" in line)).toEqual([]);
    records = [held(1), held(2)];
    await vi.advanceTimersByTimeAsync(15_000);
    expect(harness.lines.slice(before).filter((line) => "holders" in line)).toEqual([
      { holders: [held(1), held(2)] },
    ]);
    await harness.stop();
  });

  it("reports a failed read once until a read succeeds, and writes no records for it", async () => {
    let failing = true;
    const harness = run(
      [{ end: "silence" }],
      {},
      {
        readRunner: reading(0).read,
        readHolders: () =>
          failing ? Promise.reject(new Error("EACCES")) : Promise.resolve([held(1)]),
      },
    );
    await vi.advanceTimersByTimeAsync(1_500);
    expect(harness.lines.filter((line) => "holders" in line)).toEqual([{ holders: [] }]);
    expect(harness.logs).toHaveLength(1);
    expect(harness.logs[0]).toContain("holder records");
    await vi.advanceTimersByTimeAsync(30_000);
    expect(harness.logs).toHaveLength(1);
    failing = false;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(harness.lines.filter((line) => "holders" in line).at(-1)).toEqual({
      holders: [held(1)],
    });
    failing = true;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(harness.logs).toHaveLength(2);
    await harness.stop();
  });

  it("writes no holders line without the dependency", async () => {
    const harness = run([{ end: "silence" }], {}, { readRunner: reading(0).read });
    await vi.advanceTimersByTimeAsync(16_000);
    await harness.stop();
    expect(harness.lines.filter((line) => "holders" in line)).toEqual([]);
  });
});
