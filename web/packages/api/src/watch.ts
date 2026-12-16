import type {
  SubscribeRequestJson,
  SubscribeResponseJson,
  WatchFilterJson,
} from "@gen/es/mintswarm/watch/v1/watch_pb";
import { type ClientOptions, isRecord, openGet, readStatus, type StatusFields } from "./client";

const ROUTE = "/v1/watch/events:subscribe";
const STATUS_TYPE = "type.googleapis.com/google.rpc.Status";

/**
 * What to subscribe to. A filter option needs at least one of `kinds`, and `after` excludes
 * `startAt`; the server refuses anything else with `400`.
 */
export interface SubscribeOptions
  extends
    ClientOptions,
    Pick<
      WatchFilterJson,
      "kinds" | "repositories" | "actors" | "actorClasses" | "includeOptIn" | "includeDropped"
    >,
    Pick<SubscribeRequestJson, "after" | "startAt" | "heartbeatSeconds" | "includePayload"> {
  /** Ends the subscription when aborted. */
  readonly signal?: AbortSignal;
}

/** The error the server ended an open stream with, such as `UNAVAILABLE` (14) when it stops. */
export class WatchStreamError extends Error {
  override readonly name = "WatchStreamError";
  /** The numeric gRPC code. */
  readonly code: number | undefined;

  constructor(fields: StatusFields) {
    super(fields.message ?? "the server ended the watch stream with an error");
    this.code = fields.code;
  }
}

/** The non-blank lines of `reader`'s bytes, whichever chunks they are split across. */
async function* readLines(reader: ReadableStreamDefaultReader<Uint8Array>): AsyncGenerator<string> {
  const decoder = new TextDecoder();
  let rest = "";
  for (;;) {
    const { done, value } = await reader.read();
    rest += done ? decoder.decode() : decoder.decode(value, { stream: true });
    const lines = rest.split("\n");
    rest = done ? "" : (lines.pop() ?? "");
    yield* lines.filter((line) => line.trim() !== "");
    if (done) {
      return;
    }
  }
}

/** One line as a message of the stream; throws when it is the terminal error. */
function parseLine(line: string): SubscribeResponseJson {
  const value: unknown = JSON.parse(line);
  if (isRecord(value) && value["@type"] === STATUS_TYPE) {
    throw new WatchStreamError(readStatus(value));
  }
  // Every other line is a SubscribeResponse in ProtoJSON.
  return value as SubscribeResponseJson;
}

/**
 * Subscribes to the watch: the stored events after the start point, then live events, interleaved
 * with marks, as they arrive. The request is sent when the iteration starts.
 *
 * Throws a `ControlApiError` when the server refuses the subscription, and a
 * {@link WatchStreamError} when it ends the open stream with an error. Aborting `signal` ends the
 * iteration without an error, and breaking out of the loop closes the stream.
 *
 * It does not reconnect: to resume, subscribe again with `after` set to the last cursor handled,
 * and de-duplicate on `WatchEvent.id`.
 */
export async function* subscribe(options: SubscribeOptions): AsyncGenerator<SubscribeResponseJson> {
  const { signal } = options;
  let reader: ReadableStreamDefaultReader<Uint8Array> | undefined;
  // Cancelling a stream that has already failed rejects with its failure, which the read reports.
  const cancel = () => reader?.cancel().catch(() => undefined);
  const onAbort = () => void cancel();
  signal?.addEventListener("abort", onAbort);
  try {
    const query = {
      "filter.kinds": options.kinds,
      "filter.repositories": options.repositories,
      "filter.actors": options.actors,
      "filter.actor_classes": options.actorClasses,
      "filter.include_opt_in": options.includeOptIn,
      "filter.include_dropped": options.includeDropped,
      after: options.after,
      start_at: options.startAt,
      heartbeat_seconds: options.heartbeatSeconds,
      include_payload: options.includePayload,
    };
    const response = await openGet(options, ROUTE, query, "application/x-ndjson", signal);
    reader = response.body?.getReader();
    if (reader === undefined) {
      return;
    }
    for await (const line of readLines(reader)) {
      if (signal?.aborted) {
        return;
      }
      yield parseLine(line);
    }
  } catch (error: unknown) {
    if (!signal?.aborted) {
      throw error;
    }
  } finally {
    signal?.removeEventListener("abort", onAbort);
    await cancel();
  }
}
