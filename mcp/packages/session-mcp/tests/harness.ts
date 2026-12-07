import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { build } from "esbuild";
import { expect } from "vitest";
import { createServer, type SessionServer } from "../src/server.js";

/** The repository root. */
export const ROOT = fileURLToPath(new URL("../../../../", import.meta.url));

/** The session MCP's bundle, written by the package's `build.mjs`. */
export const BUNDLE = join(ROOT, "build", "mcp", "session-mcp", "index.mjs");

/** The fake runner's bundle. */
export const FAKE = join(ROOT, "build", "cache", "session-mcp-test", "fake-runner.mjs");

/** The seven tools the session MCP lists, in order. */
export const TOOL_NAMES = [
  "runner_start",
  "runner_stop",
  "runner_restart",
  "runner_status",
  "project_facts",
  "save_memory",
  "recall",
] as const;

/** Builds the session MCP's bundle with its own `build.mjs`. */
export function buildBundle(): void {
  const result = spawnSync(process.execPath, [join(ROOT, "mcp/packages/session-mcp/build.mjs")], {
    stdio: "inherit",
  });
  expect(result.status).toBe(0);
}

/** Bundles the fake runner. */
export async function buildFake(): Promise<void> {
  await build({
    entryPoints: [fileURLToPath(new URL("fake-runner.ts", import.meta.url))],
    bundle: true,
    platform: "node",
    format: "esm",
    target: "node24",
    tsconfig: join(ROOT, "mcp", "tsconfig.json"),
    outfile: FAKE,
    logLevel: "warning",
  });
}

/** How the fake runner a tree's binary starts behaves. */
export interface FakeOptions {
  readonly version?: string;
  readonly readyDelayMs?: number;
  readonly ignoreSigterm?: boolean;
  readonly hangStatus?: boolean;
}

/** One start of the fake runner, as it recorded it. */
export interface FakeStart {
  readonly pid: number;
  readonly version: string;
  readonly argv: string[];
}

/** One call the fake runner received, with its binding metadata. */
export interface FakeCall {
  readonly method: string;
  readonly job: string | null;
  readonly step: string | null;
}

/** A temporary checkout with the fake runner as its built binary. */
export interface Tree {
  readonly root: string;
  readonly binary: string;
  readonly runnerDir: string;
  readonly socket: string;
  /** Where the fake records its starts and calls. */
  readonly state: string;
}

/** The fake's flags for `options`, after its state directory. */
function fakeFlags(state: string, options: FakeOptions): string[] {
  return [
    "--fake-state",
    state,
    "--fake-version",
    options.version ?? "v1",
    ...(options.readyDelayMs === undefined
      ? []
      : ["--fake-ready-delay-ms", String(options.readyDelayMs)]),
    ...(options.ignoreSigterm === true ? ["--fake-ignore-sigterm"] : []),
    ...(options.hangStatus === true ? ["--fake-hang-status"] : []),
  ];
}

/** Quotes `value` for `sh`. */
function shellQuote(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

/**
 * Writes the tree's binary: a shell script that `exec`s the fake runner, so the fake replaces the
 * shell and its pid is the pid the server spawned.
 */
export function writeBinary(tree: Tree, options: FakeOptions): void {
  const command = [process.execPath, FAKE, ...fakeFlags(tree.state, options)]
    .map(shellQuote)
    .join(" ");
  writeFileSync(tree.binary, `#!/bin/sh\nexec ${command} "$@"\n`, { mode: 0o755 });
}

/**
 * Makes a temporary main working tree: a `.git` directory, a `project-setup.yaml`, and the fake
 * runner as `build/target/debug/mintswarm-runner`. Its root is short, so the socket path fits.
 */
export async function makeTree(options: FakeOptions = {}): Promise<Tree> {
  const root = await mkdtemp(join(tmpdir(), "msw-sm-"));
  mkdirSync(join(root, ".git"));
  mkdirSync(join(root, ".mintswarm", "dogfood"), { recursive: true });
  writeFileSync(join(root, ".mintswarm", "dogfood", "project-setup.yaml"), "work_branch: master\n");
  mkdirSync(join(root, "build", "target", "debug"), { recursive: true });
  const runnerDir = join(root, "build", "runner");
  const tree: Tree = {
    root,
    binary: join(root, "build", "target", "debug", "mintswarm-runner"),
    runnerDir,
    socket: join(runnerDir, "run", "tools.sock"),
    state: join(root, "fake-state"),
  };
  mkdirSync(tree.state);
  writeBinary(tree, options);
  return tree;
}

/** The JSON lines of `file` in the tree's state directory; none when it does not exist. */
function jsonLines<T>(tree: Tree, file: string): T[] {
  const path = join(tree.state, file);
  if (!existsSync(path)) {
    return [];
  }
  return readFileSync(path, "utf8")
    .split("\n")
    .filter((line) => line !== "")
    .map((line) => JSON.parse(line) as T);
}

/** The fake's starts in `tree`, oldest first. */
export function starts(tree: Tree): FakeStart[] {
  return jsonLines<FakeStart>(tree, "starts.jsonl");
}

/** The calls the fake received in `tree`, oldest first. */
export function calls(tree: Tree): FakeCall[] {
  return jsonLines<FakeCall>(tree, "calls.jsonl");
}

/** Marks the fake in `tree` as having a `HelloAccepted`. */
export function sayHello(tree: Tree): void {
  writeFileSync(join(tree.state, "hello"), "");
}

/** Whether a process with `pid` exists. */
export function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** Polls `check` every 20 ms until it holds, failing after `ms`. */
export async function until(check: () => boolean, ms: number, what: string): Promise<void> {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) {
      throw new Error(`timed out waiting for ${what}`);
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
}

/** Kills every fake started in `tree` that is still alive. */
export function killFakes(tree: Tree): void {
  for (const start of starts(tree)) {
    if (alive(start.pid)) {
      process.kill(start.pid, "SIGKILL");
    }
  }
}

/** A tool call's text and whether it is an error. */
export interface ToolAnswer {
  readonly isError: boolean;
  readonly text: string;
}

/** An in-memory MCP client of `createServer`. */
export interface InMemorySession {
  readonly server: SessionServer;
  readonly client: Client;
  call(name: string, args?: Record<string, unknown>): Promise<ToolAnswer>;
  close(): Promise<void>;
}

/** The timeouts the in-process tests use, short so failures show quickly. */
export const SHORT_TIMEOUTS = {
  startTimeoutMs: 10_000,
  stopTimeoutMs: 3_000,
  statusTimeoutMs: 1_000,
};

/** The text of a tool result with one text block. */
function answer(result: Record<string, unknown>): ToolAnswer {
  const content = result["content"] as { type: string; text?: string }[];
  expect(content).toHaveLength(1);
  expect(content[0]?.type).toBe("text");
  return { isError: result["isError"] === true, text: content[0]?.text ?? "" };
}

/** Starts `createServer` on `tree` with an in-memory client. */
export async function startInMemory(
  tree: Tree,
  timeouts: Partial<typeof SHORT_TIMEOUTS> = {},
): Promise<InMemorySession> {
  const server = createServer({
    root: tree.root,
    binary: tree.binary,
    runnerDir: tree.runnerDir,
    socket: tree.socket,
    ...SHORT_TIMEOUTS,
    ...timeouts,
  });
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await server.mcp.connect(serverSide);
  const client = new Client({ name: "session-mcp-test", version: "0.0.0" });
  await client.connect(clientSide);
  return {
    server,
    client,
    async call(name, args = {}) {
      return answer(await client.callTool({ name, arguments: args }));
    },
    async close() {
      await server.runner.shutdown();
      await client.close();
    },
  };
}

/** A JSON-RPC response, as the server writes one per line. */
interface Response {
  readonly id: number;
  readonly result?: {
    content?: { type: string; text: string }[];
    isError?: boolean;
    tools?: { name: string }[];
    serverInfo?: { name: string };
  };
  readonly error?: unknown;
}

/** The bundle, spawned on its own and spoken to in JSON-RPC over its stdio. */
export interface SpawnedBundle {
  readonly child: ChildProcess;
  /** Resolves with the exit code, or the signal's name. */
  readonly exited: Promise<number | string | null>;
  request(method: string, params: unknown): Promise<Response>;
  call(name: string, args?: Record<string, unknown>): Promise<ToolAnswer>;
}

/** Spawns the bundle with `cwd`, and completes its `initialize`. */
export async function spawnBundle(cwd: string): Promise<SpawnedBundle> {
  const child = spawn(process.execPath, [BUNDLE], { cwd, stdio: ["pipe", "pipe", "inherit"] });
  const exited = new Promise<number | string | null>((resolve) => {
    child.once("exit", (code, signal) => {
      resolve(code ?? signal);
    });
  });
  const pending = new Map<number, (response: Response) => void>();
  createInterface({ input: child.stdout }).on("line", (line) => {
    const response = JSON.parse(line) as Response;
    pending.get(response.id)?.(response);
  });
  let next = 1;
  const request = (method: string, params: unknown): Promise<Response> => {
    const id = next++;
    const answered = new Promise<Response>((resolve) => {
      pending.set(id, resolve);
    });
    child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    return answered;
  };
  const init = await request("initialize", {
    protocolVersion: "2025-06-18",
    capabilities: {},
    clientInfo: { name: "session-mcp-test", version: "0.0.0" },
  });
  expect(init.error).toBeUndefined();
  child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
  return {
    child,
    exited,
    request,
    async call(name, args = {}) {
      const response = await request("tools/call", { name, arguments: args });
      expect(response.error).toBeUndefined();
      return answer(response.result ?? {});
    },
  };
}
