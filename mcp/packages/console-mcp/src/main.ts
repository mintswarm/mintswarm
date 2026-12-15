#!/usr/bin/env node
import { join } from "node:path";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { refusalOf } from "./errors.js";
import { parentIdentity } from "./identity.js";
import { systemScheduler } from "./leases.js";
import { readLimits, runnerBinary, type Limits } from "./limits.js";
import { createClients, planeUrl } from "./plane.js";
import { startConsole } from "./server.js";

/** Writes `line` to stderr as one line. */
function warn(line: string): void {
  process.stderr.write(`${line.replace(/[\r\n]+/g, " ")}\n`);
}

/** The hold limits by `tool wall-clock`, or null after one stderr line saying why not. */
async function holdLimits(root: string): Promise<Limits | null> {
  const binary = runnerBinary(root, process.env["MSW_BIN_DIR"]);
  if (binary === null) {
    warn("console-mcp: MSW_BIN_DIR is empty, so no hold limit is read and no directive is held");
    return null;
  }
  const read = await readLimits(binary, join(root, "build", "runner"));
  if (!read.ok) {
    warn(read.line);
    return null;
  }
  return read.limits;
}

/**
 * Starts the server on stdio over the plane at `MSW_PLANE_URL`, or exits with 1 and one line on
 * stderr when the address is unset or not an absolute http(s) URL. The value is never echoed. The
 * root is the working directory, the session's project directory. Every other start failure is
 * one stderr line, and the server goes on.
 */
async function main(): Promise<void> {
  const url = planeUrl(process.env["MSW_PLANE_URL"]);
  if (url === null) {
    process.stderr.write("console-mcp: MSW_PLANE_URL is unset or not an absolute http(s) URL\n");
    process.exitCode = 1;
    return;
  }
  const root = process.cwd();
  const limits = await holdLimits(root);
  const identity = parentIdentity();
  if (identity === undefined) {
    warn(
      "console-mcp: cannot read its parent process, so it takes a new session identity and keeps no session record",
    );
  }
  const { mcp, leases } = startConsole({
    root,
    identity,
    scheduler: systemScheduler,
    clients: createClients(url),
    limits,
  });
  await mcp.connect(new StdioServerTransport());
  try {
    await leases.start();
  } catch (error) {
    const { code, message } = refusalOf(error);
    warn(
      `console-mcp: the start renewal failed, so held leases are re-adopted once a renewal answers: ${code}: ${message}`,
    );
  }
}

await main();
