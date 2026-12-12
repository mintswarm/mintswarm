#!/usr/bin/env node
import { constants } from "node:os";
import { join } from "node:path";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { parentIdentity } from "./marker.js";
import type { RunnerTimeouts } from "./runner.js";
import { createRefusingServer, createServer } from "./server.js";

/**
 * How long the daemon gets to write its ready line, to exit after SIGTERM (its own grace and its
 * runtime's shutdown timeout, 5 s each, with margin), and to answer a lifecycle `Status` call;
 * and how long a start again after a restart keeps trying, once a second: 45 s covers the old
 * server's daemon stopping (up to the 15 s stop timeout) and one 30 s start, so the worst case is
 * 45 s plus one start timeout, 75 s.
 */
const TIMEOUTS: RunnerTimeouts = {
  startTimeoutMs: 30_000,
  stopTimeoutMs: 15_000,
  statusTimeoutMs: 2_000,
  resumeTimeoutMs: 45_000,
  resumeRetryMs: 1_000,
};

/** The signals that stop the daemon and then the server. */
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
  return binDir === "" ? null : join(binDir, "mintswarm-runner");
}

/**
 * Serves the session MCP on stdio from the working directory, the session's project directory.
 * When `MSW_BIN_DIR` is set but empty, every tool refuses and no daemon is started. Otherwise the
 * daemon this server starts is stopped when stdin closes, on a signal, and on any other exit; and
 * once connected, the server starts it again when its restart record names this server's parent,
 * the Claude Code process it ran under before its restart.
 */
async function main(): Promise<void> {
  const root = process.cwd();
  const binary = runnerBinary(root, process.env["MSW_BIN_DIR"]);
  if (binary === null) {
    await createRefusingServer(EMPTY_BIN_DIR_LINE).connect(new StdioServerTransport());
    return;
  }
  const runnerDir = join(root, "build", "runner");
  const identity = parentIdentity();
  if (identity === undefined) {
    process.stderr.write(
      "the session MCP cannot read its parent process, so it will not start the runner again after a restart\n",
    );
  }
  const { mcp, runner } = createServer({
    root,
    binary,
    runnerDir,
    socket: join(runnerDir, "run", "tools.sock"),
    marker: join(root, "build", "session-mcp", "runner.json"),
    identity,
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
  void runner.resume();
}

await main();
