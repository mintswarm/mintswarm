#!/usr/bin/env node
// The session listener's entry: parses the command line, changes to the checkout root when it is
// given one and finds that root's main checkout for the holder records, then runs the listen
// loop with real timers, a fresh HTTP/2 session per connection, the runner daemon's socket under
// the root, and the parent process as it was at start.
// It exits when its stdin closes, on a stop code, when its parent is gone, and quietly when its
// stdout's reader is gone.
import { Http2SessionManager, createGrpcTransport } from "@connectrpc/connect-node";
import { mainCheckout, readHolders } from "./holders";
import { listen, type Connection, type Line } from "./listen";
import { USAGE, UsageError, parseOptions, type Options } from "./options";
import { RUNNER_SOCKET, readRunner } from "./runner";

const initialPpid = process.ppid;

function options(): Options {
  try {
    return parseOptions(process.argv.slice(2));
  } catch (error) {
    if (error instanceof UsageError) {
      process.stderr.write(`listener: ${error.message}\n${USAGE}\n`);
      process.exit(2);
    }
    throw error;
  }
}

const parsed = options();
if (parsed.root !== undefined) {
  // The socket is named relative to the root, so its address fits the Unix limit at any depth.
  try {
    process.chdir(parsed.root);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`listener: cannot change to --root: ${message}\n`);
    process.exit(2);
  }
}
/** Reports one line on stderr, which the supervisor logs. */
function log(message: string): void {
  process.stderr.write(`listener: ${message}\n`);
}

// The main checkout, whose job worktrees hold the holder records; none without --root, or when
// git cannot name it, which is reported.
const main =
  parsed.root === undefined
    ? undefined
    : await mainCheckout(parsed.root).catch((error: unknown) => {
        log(
          `could not find the main checkout, so no holder records are read and every event is delivered: ${error instanceof Error ? error.message : String(error)}`,
        );
        return undefined;
      });
let exiting = false;

/**
 * Exits with `code` once every line written so far is flushed: the empty write's callback runs
 * after them, so a last `stopped` line is never lost, and the exit ends the process while
 * stdin and timers would keep it alive.
 */
function exit(code: number): void {
  if (exiting) {
    return;
  }
  exiting = true;
  process.stdout.write("", () => process.exit(code));
}

process.stdout.on("error", (error: NodeJS.ErrnoException) => {
  if (error.code === "EPIPE") {
    process.exit(0);
  }
  throw error;
});
process.stdin.on("end", () => {
  exit(0);
});
process.stdin.on("close", () => {
  exit(0);
});
process.stdin.resume();

function connect(): Connection {
  const sessionManager = new Http2SessionManager(parsed.plane);
  return {
    // The gRPC transport is HTTP/2 only; over an http:// base URL that is h2c.
    transport: createGrpcTransport({ baseUrl: parsed.plane, sessionManager }),
    close: () => {
      sessionManager.abort();
    },
  };
}

function write(line: Line): void {
  if (!exiting) {
    process.stdout.write(`${JSON.stringify(line)}\n`);
  }
}

const code = await listen(parsed, {
  connect,
  clock: {
    setTimeout: (callback, ms) => setTimeout(callback, ms),
    clearTimeout: (handle) => {
      clearTimeout(handle as ReturnType<typeof setTimeout>);
    },
  },
  random: Math.random,
  write,
  parentGone: () => process.ppid !== initialPpid,
  ...(parsed.root === undefined ? {} : { readRunner: () => readRunner(RUNNER_SOCKET) }),
  ...(main === undefined ? {} : { readHolders: () => readHolders(main) }),
  log,
});
exit(code);
