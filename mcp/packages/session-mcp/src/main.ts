#!/usr/bin/env node
import { constants } from "node:os";
import { join, resolve } from "node:path";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import type { RunnerTimeouts } from "./runner.js";
import { createRefusingServer, createServer } from "./server.js";

/**
 * How long the daemon gets to write its ready line, to exit after SIGTERM (its own grace and its
 * runtime's shutdown timeout, 5 s each, with margin), and to answer a lifecycle `Status` call;
 * and how long the binary gets to answer `--version`, which the system may first scan when the
 * binary is new. The lock's limit covers a whole replacement by another server.
 */
const TIMEOUTS: RunnerTimeouts = {
  startTimeoutMs: 30_000,
  stopTimeoutMs: 15_000,
  statusTimeoutMs: 2_000,
  versionTimeoutMs: 10_000,
  lockTimeoutMs: 120_000,
};

/** The signals that end the server. */
const SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP"] as const;

/** The line every tool answers with when `MSW_BIN_DIR` is set but empty. */
const EMPTY_BIN_DIR_LINE = "the session MCP cannot start the runner: MSW_BIN_DIR is empty";

/**
 * The runner binary: `$MSW_BIN_DIR/mintswarm-runner` when `MSW_BIN_DIR` is set and non-empty,
 * the checkout's `build/target/debug/mintswarm-runner` under `root` when it is unset, and null
 * when it is set but empty.
 */
function runnerBinary(root: string, binDir: string | undefined): string | null {
  if (binDir === undefined) {
    return join(root, "build", "target", "debug", "mintswarm-runner");
  }
  return binDir === "" ? null : resolve(root, binDir, "mintswarm-runner");
}

/**
 * Serves the session MCP on stdio from the working directory, the session's project directory.
 * When `MSW_BIN_DIR` is set but empty, every tool refuses and no daemon is started. Otherwise the
 * server exits at once when stdin closes or on a signal, and leaves the checkout's recorded daemon
 * running; once connected, it finishes a replacement that another server's exit cut off, and replaces
 * the daemon when its binary has been rebuilt.
 */
async function main(): Promise<void> {
  const root = process.cwd();
  const binary = runnerBinary(root, process.env["MSW_BIN_DIR"]);
  if (binary === null) {
    await createRefusingServer(EMPTY_BIN_DIR_LINE).connect(new StdioServerTransport());
    return;
  }
  const runnerDir = join(root, "build", "runner");
  const { mcp, runner } = createServer({
    root,
    binary,
    runnerDir,
    socket: join(runnerDir, "run", "tools.sock"),
    marker: join(root, "build", "session-mcp", "runner.json"),
    ...TIMEOUTS,
  });
  process.once("exit", () => {
    runner.shutdown();
  });
  for (const event of ["end", "close"] as const) {
    process.stdin.once(event, () => process.exit(0));
  }
  for (const signal of SIGNALS) {
    process.once(signal, () => process.exit(128 + constants.signals[signal]));
  }
  await mcp.connect(new StdioServerTransport());
  void runner.checkAtLaunch();
}

await main();
