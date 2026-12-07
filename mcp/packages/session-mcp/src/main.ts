#!/usr/bin/env node
import { constants } from "node:os";
import { join } from "node:path";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { checkGuard } from "./guard.js";
import type { RunnerTimeouts } from "./runner.js";
import { createRefusingServer, createServer } from "./server.js";

/**
 * How long the daemon gets to write its ready line, to exit after SIGTERM (its own grace and its
 * runtime's shutdown timeout, 5 s each, with margin), and to answer a lifecycle `Status` call.
 */
const TIMEOUTS: RunnerTimeouts = {
  startTimeoutMs: 30_000,
  stopTimeoutMs: 15_000,
  statusTimeoutMs: 2_000,
};

/** The signals that stop the daemon and then the server. */
const SIGNALS = ["SIGTERM", "SIGINT", "SIGHUP"] as const;

/**
 * Serves the session MCP on stdio from the working directory, the session's project directory.
 * Where the guard fails, every tool refuses and no daemon is started. Otherwise the daemon this
 * server starts is stopped when stdin closes, on a signal, and on any other exit.
 */
async function main(): Promise<void> {
  const root = process.cwd();
  const guard = await checkGuard(root);
  if (!guard.ok) {
    await createRefusingServer(guard.line).connect(new StdioServerTransport());
    return;
  }
  const runnerDir = join(root, "build", "runner");
  const { mcp, runner } = createServer({
    root,
    binary: join(root, "build", "target", "debug", "mintswarm-runner"),
    runnerDir,
    socket: join(runnerDir, "run", "tools.sock"),
    ...TIMEOUTS,
  });
  let exiting = false;
  const exitAfterShutdown = (code: number) => {
    if (exiting) {
      return;
    }
    exiting = true;
    void runner.shutdown().then(() => process.exit(code));
  };
  process.stdin.once("end", () => {
    exitAfterShutdown(0);
  });
  process.stdin.once("close", () => {
    exitAfterShutdown(0);
  });
  for (const signal of SIGNALS) {
    process.once(signal, () => {
      exitAfterShutdown(128 + constants.signals[signal]);
    });
  }
  process.once("exit", () => {
    runner.killNow();
  });
  await mcp.connect(new StdioServerTransport());
}

await main();
