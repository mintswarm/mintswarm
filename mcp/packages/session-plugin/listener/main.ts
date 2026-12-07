#!/usr/bin/env node
// The session listener's entry: parses the command line, then runs the listen loop with real
// timers, a fresh HTTP/2 session per connection and the parent process as it was at start.
// It exits when its stdin closes, on a stop code, when its parent is gone, and quietly when its
// stdout's reader is gone.
import { Http2SessionManager, createGrpcTransport } from "@connectrpc/connect-node";
import { listen, type Connection, type Line } from "./listen";
import { USAGE, UsageError, parseOptions, type Options } from "./options";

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
});
exit(code);
