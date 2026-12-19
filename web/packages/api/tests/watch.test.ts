import { describe, expect, it } from "vitest";
import {
  ControlApiError,
  subscribe,
  type SubscribeOptions,
  type SubscribeResponseJson,
  WatchStreamError,
} from "../src/index";

const baseUrl = "http://plane.test";

/** A `fetch` whose body is `chunks`, held open after them unless `close`. */
function stubStream(chunks: readonly (string | Uint8Array)[], close = true) {
  const encoder = new TextEncoder();
  const requests: Request[] = [];
  const state = { cancelled: false };
  const fetch: typeof globalThis.fetch = (input, init) => {
    requests.push(new Request(input, init));
    const body = new ReadableStream<Uint8Array>({
      start(controller) {
        for (const chunk of chunks) {
          controller.enqueue(typeof chunk === "string" ? encoder.encode(chunk) : chunk);
        }
        if (close) {
          controller.close();
        }
      },
      cancel() {
        state.cancelled = true;
      },
    });
    return Promise.resolve(new Response(body, { status: 200 }));
  };
  return { fetch, requests, state };
}

/** Reads the subscription to its end, and gives its messages and the error that ended it. */
async function readAll(options: Omit<SubscribeOptions, "baseUrl">) {
  const messages: SubscribeResponseJson[] = [];
  try {
    for await (const message of subscribe({ baseUrl, ...options })) {
      messages.push(message);
    }
  } catch (error: unknown) {
    return { messages, error };
  }
  return { messages, error: undefined };
}

const mark: SubscribeResponseJson = { mark: { kind: "MARK_KIND_CAUGHT_UP", cursor: "e.1" } };
const event: SubscribeResponseJson = {
  event: { id: "2", kind: "plane.item_changed", subject: { number: "42", repository: "ö/r" } },
};

describe("subscribe", () => {
  it("yields each line in order, whichever chunks the bytes are split across", async () => {
    const bytes = new TextEncoder().encode(
      `${JSON.stringify(mark)}\n\n${JSON.stringify(event)}\r\n${JSON.stringify(mark)}`,
    );
    // One byte a chunk, so that a chunk also ends inside the two-byte letter.
    const { fetch } = stubStream(Array.from(bytes, (byte) => Uint8Array.of(byte)));
    expect(await readAll({ fetch })).toEqual({ messages: [mark, event, mark], error: undefined });

    const whole = stubStream([bytes]);
    expect((await readAll({ fetch: whole.fetch })).messages).toEqual([mark, event, mark]);
  });

  it("throws a WatchStreamError on the terminal Status line, after the messages before it", async () => {
    const status = {
      "@type": "type.googleapis.com/google.rpc.Status",
      code: 14,
      message: "the server is stopping",
    };
    const { fetch } = stubStream([`${JSON.stringify(mark)}\n${JSON.stringify(status)}\n`]);

    const { messages, error } = await readAll({ fetch });

    expect(messages).toEqual([mark]);
    expect(error).toBeInstanceOf(WatchStreamError);
    expect(error).toMatchObject({ code: 14, message: "the server is stopping" });
  });

  it("throws a ControlApiError when the subscription is refused", async () => {
    const fetch: typeof globalThis.fetch = () =>
      Promise.resolve(Response.json({ code: 8, message: "64 streams" }, { status: 429 }));

    const { error } = await readAll({ fetch });

    expect(error).toBeInstanceOf(ControlApiError);
    expect(error).toMatchObject({ status: 429, code: 8 });
  });

  it("sends the options in the query, by their proto names", async () => {
    const { fetch, requests } = stubStream([]);

    await readAll({
      fetch,
      clientName: "ui",
      kinds: ["plane.item_changed", "github.*"],
      repositories: ["o/r"],
      actors: ["octocat"],
      actorClasses: ["ACTOR_CLASS_PLANE"],
      includeOptIn: ["bots"],
      includeDropped: true,
      after: "e.1",
      startAt: "START_AT_OLDEST",
      heartbeatSeconds: 5,
      includePayload: false,
    });

    const url = new URL(requests[0]?.url ?? "");
    expect(url.origin + url.pathname).toBe(`${baseUrl}/v1/watch/events:subscribe`);
    expect([...url.searchParams]).toEqual([
      ["filter.kinds", "plane.item_changed"],
      ["filter.kinds", "github.*"],
      ["filter.repositories", "o/r"],
      ["filter.actors", "octocat"],
      ["filter.actor_classes", "ACTOR_CLASS_PLANE"],
      ["filter.include_opt_in", "bots"],
      ["filter.include_dropped", "true"],
      ["after", "e.1"],
      ["start_at", "START_AT_OLDEST"],
      ["heartbeat_seconds", "5"],
      ["include_payload", "false"],
    ]);
    expect(requests[0]?.headers.get("accept")).toBe("application/x-ndjson");
    expect(requests[0]?.headers.get("x-mintswarm-client")).toBe("ui");
  });

  it("ends without an error, and cancels the body, when the signal aborts", async () => {
    const { fetch, state } = stubStream([`${JSON.stringify(mark)}\n`], false);
    const abort = new AbortController();
    const stream = subscribe({ baseUrl, fetch, signal: abort.signal });
    expect(await stream.next()).toEqual({ done: false, value: mark });

    const pending = stream.next();
    abort.abort();

    expect(await pending).toEqual({ done: true, value: undefined });
    expect(state.cancelled).toBe(true);
  });

  it("cancels the body when the loop is left", async () => {
    const { fetch, state } = stubStream([`${JSON.stringify(mark)}\n`], false);

    for await (const message of subscribe({ baseUrl, fetch })) {
      expect(message).toEqual(mark);
      break;
    }

    expect(state.cancelled).toBe(true);
  });
});
