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
import { backoffMs, codeName, listen, type Line } from "../listener/listen";
import type { Options } from "../listener/options";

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
  extra: { random?: number; parentGone?: () => boolean } = {},
) {
  const lines: Line[] = [];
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
    },
  );

  return {
    lines,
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
