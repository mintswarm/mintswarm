#!/usr/bin/env node
import { homedir } from "node:os";
import { join } from "node:path";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { refusalOf } from "./errors.js";
import { parentIdentity } from "./identity.js";
import { systemScheduler } from "./leases.js";
import { readLimits, runnerBinary, type Limits } from "./limits.js";
import { createClients, planeUrl, SignIn } from "./plane.js";
import { startConsole } from "./server.js";
import { configDirectory, createTokenStore } from "./token-store.js";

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
 * The sign-in for the plane at `url`, its token store in the keychain or the user's config
 * directory, with the stored token read and taken as current. A failed read is one stderr line,
 * and the console MCP starts signed out.
 */
async function signInTo(url: URL): Promise<SignIn> {
  const store = createTokenStore({
    platform: process.platform,
    path: process.env["PATH"] ?? "",
    configDir: configDirectory(process.env["XDG_CONFIG_HOME"], homedir()),
    warn,
  });
  const signIn = new SignIn({ store, origin: url.origin, warn });
  try {
    const token = await store.read(url.origin);
    if (token !== undefined) {
      signIn.use(token);
    }
  } catch (error) {
    warn(
      `console-mcp: the session token could not be read, so it starts signed out: ${error instanceof Error ? error.message : "failed"}`,
    );
  }
  return signIn;
}

/**
 * Starts the server on stdio over the plane at `MSW_PLANE_URL`, or exits with 1 and one line on
 * stderr when the address is unset or not an absolute http(s) URL. The value is never echoed. The
 * root is the working directory, the session's project directory. The stored session token is
 * read before the server connects. Every other start failure is one stderr line, and the server
 * goes on.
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
  const signIn = await signInTo(url);
  const { mcp, leases } = startConsole({
    root,
    identity,
    scheduler: systemScheduler,
    clients: createClients(url, signIn),
    signIn,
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
