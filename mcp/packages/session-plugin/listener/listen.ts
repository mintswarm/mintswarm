// The session listener's loop: read the runner's state and the project's facts from the runner
// daemon when it is given a reading, subscribe to the plane's watch feed, write each runner
// state, facts, server info, event, mark and status as one JSON line, and reconnect and resume
// after the last cursor it wrote. It applies no rules. Every outside effect is injected, so tests
// drive it over an in-memory transport with a manual clock.
import { create, toJson } from "@bufbuild/protobuf";
import { Code, ConnectError, createClient, type Transport } from "@connectrpc/connect";
import {
  GetServerInfoResponseSchema,
  MarkKind,
  MarkSchema,
  StartAt,
  SubscribeRequestSchema,
  WatchEventSchema,
  WatchService,
  type GetServerInfoResponseJson,
  type MarkJson,
  type SubscribeRequest,
  type WatchEventJson,
} from "@gen/mintswarm/watch/v1/watch_pb";
import type {
  ProjectFactsResponseJson,
  StatusResponseJson,
} from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import type { HolderRecord } from "./holders";
import { silenceMs, type Options } from "./options";
import type { RunnerReading } from "./runner";

/** One line the listener writes. */
export type Line =
  | { readonly runner: StatusResponseJson }
  | { readonly facts: ProjectFactsResponseJson }
  | { readonly holders: readonly HolderRecord[] }
  | { readonly server: GetServerInfoResponseJson }
  | { readonly event: WatchEventJson }
  | { readonly mark: MarkJson }
  | { readonly status: "connected" }
  | { readonly status: "waiting"; readonly message: string }
  | { readonly status: "reconnecting"; readonly code?: string; readonly message: string }
  | { readonly status: "stopped"; readonly code: string; readonly message: string };

/** One connection to the plane: a transport, and how to close it with its open calls. */
export interface Connection {
  readonly transport: Transport;
  close(): void;
}

/** Timers, injected so tests can run them on a manual clock. */
export interface Clock {
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

/** What the loop does to the outside world. */
export interface Dependencies {
  /** Opens a new connection; called once per attempt, so no stalled session is reused. */
  readonly connect: () => Connection;
  readonly clock: Clock;
  /** A uniform random number in [0, 1), for the backoff's jitter. */
  readonly random: () => number;
  /** Writes one line. */
  readonly write: (line: Line) => void;
  /** Whether the parent process is gone. */
  readonly parentGone: () => boolean;
  /** Ends the loop with exit code 0 when aborted. */
  readonly signal?: AbortSignal;
  /**
   * Reads the runner's state and the project's facts. When given, every attempt reads first and
   * subscribes only once the facts are read; without it, the listener reads no runner.
   */
  readonly readRunner?: () => Promise<RunnerReading>;
  /**
   * Reads the holder records. When given, a `holders` line follows every `facts` line, and each
   * heartbeat tick writes one again when the records changed; without it, the listener reads none.
   */
  readonly readHolders?: () => Promise<readonly HolderRecord[]>;
  /** Reports what the listener cannot say in a line, such as a failed read of the holder records. */
  readonly log?: (message: string) => void;
}

/** The codes that stop the listener: retrying cannot help without a new session or request. */
const STOP_CODES: ReadonlySet<Code> = new Set([
  Code.Unauthenticated,
  Code.PermissionDenied,
  Code.InvalidArgument,
]);

/** The first backoff delay, in seconds. */
const BACKOFF_BASE_SECONDS = 1;

/** The longest backoff delay, in seconds. */
const BACKOFF_CAP_SECONDS = 30;

/**
 * The delay before retry `attempt`, counted from 0 since the last `CAUGHT_UP`, with `random`
 * in [0, 1): `min(30, 2^attempt × (1 + random / 4))` seconds, in milliseconds.
 */
export function backoffMs(attempt: number, random: number): number {
  const seconds = BACKOFF_BASE_SECONDS * 2 ** attempt * (1 + random / 4);
  return Math.min(BACKOFF_CAP_SECONDS, seconds) * 1000;
}

/** A code in its canonical upper-snake form, for example `RESOURCE_EXHAUSTED`. */
export function codeName(code: Code): string {
  return Code[code].replace(/([a-z])([A-Z])/g, "$1_$2").toUpperCase();
}

/** How one attempt ended. */
type Outcome =
  | { readonly kind: "stop"; readonly code: string; readonly message: string }
  | { readonly kind: "retry"; readonly code?: string; readonly message: string }
  | { readonly kind: "ended" };

/** Where the next attempt starts. */
class Resume {
  /** The last non-empty cursor of an event, `CAUGHT_UP` or `HEARTBEAT` the listener wrote. */
  private cursor: string | undefined;
  /** Whether a `CAUGHT_UP` has been written. */
  private caughtUp = false;

  constructor(private readonly after: string | undefined) {}

  /** Records a cursor the listener wrote; an empty one never overwrites a recorded one. */
  record(cursor: string): void {
    if (cursor !== "") {
      this.cursor = cursor;
    }
  }

  markCaughtUp(): void {
    this.caughtUp = true;
  }

  /**
   * The request's start: after the recorded cursor, else after `--after`, else, once a
   * `CAUGHT_UP` came with an empty cursor from an empty store, at the oldest event, so events
   * appended while the listener was away are not skipped; else now.
   */
  start(): SubscribeRequest["start"] {
    const after = this.cursor ?? this.after;
    if (after !== undefined) {
      return { case: "after", value: after };
    }
    return { case: "startAt", value: this.caughtUp ? StartAt.OLDEST : StartAt.NOW };
  }
}

/**
 * Runs the listener until a stop code, a gone parent or `dependencies.signal`, and resolves
 * with the exit code: 1 after a stop code, 0 otherwise.
 */
export async function listen(options: Options, dependencies: Dependencies): Promise<number> {
  const { clock, write, parentGone } = dependencies;
  const heartbeatMs = options.heartbeatSeconds * 1000;
  const silence = silenceMs(options.heartbeatSeconds);
  const resume = new Resume(options.after);
  const stop = new AbortController();
  let exitCode = 0;
  // A function, so the check after an await is not narrowed to the loop condition.
  const ended = (): boolean => stop.signal.aborted;
  const end = (code: number): void => {
    if (!stop.signal.aborted) {
      exitCode = code;
      stop.abort();
    }
  };

  const outside = dependencies.signal;
  const onOutside = (): void => {
    end(0);
  };
  if (outside?.aborted === true) {
    return 0;
  }
  outside?.addEventListener("abort", onOutside, { once: true });

  const checkParent = (): void => {
    if (parentGone()) {
      end(0);
    }
  };
  // The holder records last written, as JSON; undefined before the first `holders` line.
  let holders: string | undefined;
  // Whether the last read of the holder records failed and was reported.
  let holdersFailed = false;
  const writeHolders = async (always: boolean): Promise<void> => {
    const read = dependencies.readHolders;
    if (read === undefined) {
      return;
    }
    // A failed read counts as no records, so every event is delivered; it is reported once
    // until a read succeeds again.
    const records = await read().then(
      (records) => {
        holdersFailed = false;
        return records;
      },
      (error: unknown): readonly HolderRecord[] => {
        if (!holdersFailed) {
          holdersFailed = true;
          dependencies.log?.(
            `could not read the holder records, so every event is delivered: ${error instanceof Error ? error.message : String(error)}`,
          );
        }
        return [];
      },
    );
    const text = JSON.stringify(records);
    if (!ended() && (always || (holders !== undefined && text !== holders))) {
      holders = text;
      write({ holders: records });
    }
  };
  let parentTimer: unknown;
  const tick = (): void => {
    checkParent();
    void writeHolders(false);
    if (!stop.signal.aborted) {
      parentTimer = clock.setTimeout(tick, heartbeatMs);
    }
  };
  parentTimer = clock.setTimeout(tick, heartbeatMs);

  let retries = 0;
  const backOff = async (): Promise<void> => {
    await sleep(clock, backoffMs(retries, dependencies.random()), stop.signal);
    retries += 1;
  };
  try {
    while (!stop.signal.aborted) {
      if (dependencies.readRunner !== undefined) {
        const reading = await untilEnded(
          dependencies.readRunner().catch((error: unknown): RunnerReading => ({
            ok: false,
            message: error instanceof Error ? error.message : String(error),
          })),
          stop.signal,
        );
        if (reading === undefined || ended()) {
          break;
        }
        if (reading.runner !== undefined) {
          write({ runner: reading.runner });
        }
        if (!reading.ok) {
          write({ status: "waiting", message: reading.message });
          await backOff();
          continue;
        }
        write({ facts: reading.facts });
        await writeHolders(true);
        if (ended()) {
          break;
        }
      }
      const outcome = await attempt({
        dependencies,
        heartbeatSeconds: options.heartbeatSeconds,
        silence,
        resume,
        stop: stop.signal,
        caughtUp: () => {
          retries = 0;
        },
        heartbeat: checkParent,
      });
      if (outcome.kind === "ended" || ended()) {
        break;
      }
      if (outcome.kind === "stop") {
        write({ status: "stopped", code: outcome.code, message: outcome.message });
        end(1);
        break;
      }
      write(
        outcome.code === undefined
          ? { status: "reconnecting", message: outcome.message }
          : { status: "reconnecting", code: outcome.code, message: outcome.message },
      );
      await backOff();
    }
  } finally {
    clock.clearTimeout(parentTimer);
    outside?.removeEventListener("abort", onOutside);
  }
  return exitCode;
}

/** What one attempt needs from the loop. */
interface Attempt {
  readonly dependencies: Dependencies;
  readonly heartbeatSeconds: number;
  readonly silence: number;
  readonly resume: Resume;
  /** Aborted when the loop ends. */
  readonly stop: AbortSignal;
  /** Called on each `CAUGHT_UP`, which resets the backoff. */
  readonly caughtUp: () => void;
  /** Called on each `HEARTBEAT`, which checks the parent. */
  readonly heartbeat: () => void;
}

/**
 * One connection: `GetServerInfo`, then `Subscribe` until it ends, fails, falls silent for
 * `silence` milliseconds or the loop ends. The silence timer runs from the start, so a call
 * that never answers is covered too.
 */
async function attempt(context: Attempt): Promise<Outcome> {
  const { dependencies, resume, stop } = context;
  const { clock, write } = dependencies;
  const connection = dependencies.connect();
  const call = new AbortController();
  const onStop = (): void => {
    call.abort();
  };
  stop.addEventListener("abort", onStop, { once: true });
  // An object, so the check after an await is not narrowed to the value set before it.
  const silence = { fell: false };
  let timer: unknown;
  const arm = (): void => {
    clock.clearTimeout(timer);
    timer = clock.setTimeout(() => {
      silence.fell = true;
      call.abort();
    }, context.silence);
  };
  const silenceOutcome = (): Outcome => ({
    kind: "retry",
    message: `no message for ${String(context.silence / 1000)} s`,
  });

  arm();
  try {
    const client = createClient(WatchService, connection.transport);
    const info = await client.getServerInfo({}, { signal: call.signal });
    write({ server: toJson(GetServerInfoResponseSchema, info) });
    const request = create(SubscribeRequestSchema, {
      heartbeatSeconds: context.heartbeatSeconds,
      start: resume.start(),
    });
    let first = true;
    for await (const response of client.subscribe(request, { signal: call.signal })) {
      arm();
      if (first) {
        write({ status: "connected" });
        first = false;
      }
      const message = response.message;
      if (message.case === "event") {
        write({ event: toJson(WatchEventSchema, message.value) });
        resume.record(message.value.cursor);
      } else if (message.case === "mark") {
        const mark = message.value;
        write({ mark: toJson(MarkSchema, mark) });
        if (mark.kind === MarkKind.CAUGHT_UP) {
          resume.record(mark.cursor);
          resume.markCaughtUp();
          context.caughtUp();
        } else if (mark.kind === MarkKind.HEARTBEAT) {
          resume.record(mark.cursor);
          context.heartbeat();
        }
      }
    }
    if (stop.aborted) {
      return { kind: "ended" };
    }
    return silence.fell ? silenceOutcome() : { kind: "retry", message: "the stream ended" };
  } catch (error) {
    if (stop.aborted) {
      return { kind: "ended" };
    }
    if (silence.fell) {
      return silenceOutcome();
    }
    const failure = ConnectError.from(error);
    const code = codeName(failure.code);
    return STOP_CODES.has(failure.code)
      ? { kind: "stop", code, message: failure.rawMessage }
      : { kind: "retry", code, message: failure.rawMessage };
  } finally {
    clock.clearTimeout(timer);
    stop.removeEventListener("abort", onStop);
    connection.close();
  }
}

/** `work`'s value, or undefined as soon as `signal` aborts; `work` never rejects. */
function untilEnded<T>(work: Promise<T>, signal: AbortSignal): Promise<T | undefined> {
  if (signal.aborted) {
    return Promise.resolve(undefined);
  }
  return new Promise((resolve) => {
    const done = (): void => {
      resolve(undefined);
    };
    signal.addEventListener("abort", done, { once: true });
    void work.then((value) => {
      signal.removeEventListener("abort", done);
      resolve(value);
    });
  });
}

/** Waits `ms` milliseconds on `clock`, or less when `signal` aborts. */
function sleep(clock: Clock, ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve();
      return;
    }
    const done = (): void => {
      clock.clearTimeout(handle);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const handle = clock.setTimeout(done, ms);
    signal.addEventListener("abort", done, { once: true });
  });
}
