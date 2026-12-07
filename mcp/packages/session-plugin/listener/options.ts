// The session listener's command line:
//
//   listener.mjs --plane <url> [--after <cursor>] [--heartbeat-seconds <n>]
//
// `--plane` is the watch service's base URL, `--after` the cursor to resume after, and
// `--heartbeat-seconds` the heartbeat interval asked of the server. The last is for tests: the
// default is 15, and a value below the server's minimum of 5 is refused.

/** The heartbeat interval, in seconds, when `--heartbeat-seconds` is not given. */
export const HEARTBEAT_SECONDS_DEFAULT = 15;

/** The server's shortest heartbeat interval, in seconds; a lower `--heartbeat-seconds` is refused. */
export const HEARTBEAT_SECONDS_MIN = 5;

/** The parsed command line. */
export interface Options {
  /** The watch service's base URL, for example `http://127.0.0.1:8788`. */
  readonly plane: string;
  /** The cursor to resume after, when given. */
  readonly after?: string;
  /** The heartbeat interval the listener asks for, in seconds. */
  readonly heartbeatSeconds: number;
}

/** A command line the listener refuses; its message says why. */
export class UsageError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "UsageError";
  }
}

/** How to call the listener, for a usage error. */
export const USAGE =
  "usage: listener.mjs --plane <url> [--after <cursor>] [--heartbeat-seconds <n>]";

/**
 * Parses `argv`, the arguments after the script, as `--name value` or `--name=value`.
 *
 * Throws a {@link UsageError} for a missing `--plane`, an unknown or repeated option, an option
 * with no value, and a `--heartbeat-seconds` that is not an integer or is below
 * {@link HEARTBEAT_SECONDS_MIN}.
 */
export function parseOptions(argv: readonly string[]): Options {
  const values = new Map<string, string>();
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index] ?? "";
    const equals = argument.indexOf("=");
    const name = equals === -1 ? argument : argument.slice(0, equals);
    if (name !== "--plane" && name !== "--after" && name !== "--heartbeat-seconds") {
      throw new UsageError(`unknown option ${JSON.stringify(argument)}`);
    }
    if (values.has(name)) {
      throw new UsageError(`${name} is given more than once`);
    }
    let value: string | undefined;
    if (equals === -1) {
      index += 1;
      value = argv[index];
    } else {
      value = argument.slice(equals + 1);
    }
    if (value === undefined || value === "") {
      throw new UsageError(`${name} needs a value`);
    }
    values.set(name, value);
  }

  const plane = values.get("--plane");
  if (plane === undefined) {
    throw new UsageError("--plane is required");
  }
  const after = values.get("--after");
  const heartbeatSeconds = heartbeat(values.get("--heartbeat-seconds"));
  return after === undefined ? { plane, heartbeatSeconds } : { plane, after, heartbeatSeconds };
}

/** The `--heartbeat-seconds` value, or the default when it is absent. */
function heartbeat(value: string | undefined): number {
  if (value === undefined) {
    return HEARTBEAT_SECONDS_DEFAULT;
  }
  if (!/^[0-9]+$/.test(value)) {
    throw new UsageError(`--heartbeat-seconds must be a whole number, not ${value}`);
  }
  const seconds = Number.parseInt(value, 10);
  if (seconds < HEARTBEAT_SECONDS_MIN) {
    throw new UsageError(
      `--heartbeat-seconds must be at least ${String(HEARTBEAT_SECONDS_MIN)}, not ${value}`,
    );
  }
  return seconds;
}

/**
 * How long the listener waits for a message before it reconnects: three heartbeat intervals,
 * in milliseconds.
 */
export function silenceMs(heartbeatSeconds: number): number {
  return 3 * heartbeatSeconds * 1000;
}
