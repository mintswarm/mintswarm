import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { rm } from "node:fs/promises";
import { createServer, type Http2Server, type ServerHttp2Session } from "node:http2";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import type { MessageInitShape } from "@bufbuild/protobuf";
import { ConnectError, type ConnectRouter, type HandlerContext } from "@connectrpc/connect";
import { connectNodeAdapter } from "@connectrpc/connect-node";
import {
  JobToolsService,
  type RecallRequest,
  type RecallResponseSchema,
  type SaveMemoryRequest,
  type SaveMemoryResponseSchema,
} from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { expect } from "vitest";

/** The repository root, where the tests start the bundle. */
export const ROOT = fileURLToPath(new URL("../../../../", import.meta.url));

/** The job MCP's bundle, written by the package's `build.mjs`. */
export const BUNDLE = join(ROOT, "build", "mcp", "job-mcp", "index.mjs");

/** The binding every test client is started with. */
export const BINDING = { job: "job-1397", step: "implement" } as const;

/** The longest socket path, in bytes, that fits `sun_path` on every platform the tests run on. */
const MAX_SOCKET_PATH_BYTES = 103;

/** A scripted answer to one method: a value, or an error the fake answers with. */
export type Scripted<T> = { readonly value: T } | { readonly error: ConnectError };

/** The answer the fake gives to `SaveMemory`. */
export type SaveAnswer = Scripted<MessageInitShape<typeof SaveMemoryResponseSchema>>;

/** The answer the fake gives to `Recall`. */
export type RecallAnswer = Scripted<MessageInitShape<typeof RecallResponseSchema>>;

/** One call the fake received, with its binding metadata. */
export type RecordedCall =
  | {
      readonly method: "saveMemory";
      readonly request: SaveMemoryRequest;
      readonly job: string | null;
      readonly step: string | null;
    }
  | {
      readonly method: "recall";
      readonly request: RecallRequest;
      readonly job: string | null;
      readonly step: string | null;
    };

/** The methods the fake scripts. */
type Method = RecordedCall["method"];

/** The path a successful save answers with. */
export const SAVED_PATH = "memories/project/a-lesson.md";

/** The match a successful recall answers with. */
export const MATCH = {
  path: "memories/stage/implement/a-lesson.md",
  title: "A lesson",
  appliesWhen: "when implementing",
  scope: { scope: { case: "stage", value: { step: "implement" } } },
  text: "---\ntitle: A lesson\n---\nThe body.\n",
  sha256: "0".repeat(64),
} as const;

/** Fails `path` loudly when it does not fit a Unix socket's address. */
function checkSocketPath(path: string): void {
  if (Buffer.byteLength(path) > MAX_SOCKET_PATH_BYTES) {
    throw new Error(
      `the socket path ${path} is longer than ${String(MAX_SOCKET_PATH_BYTES)} bytes`,
    );
  }
}

/** Rejects when `context`'s call is aborted, so a hung handler never outlives its stream. */
function untilAborted(context: HandlerContext): Promise<never> {
  return new Promise((_, reject) => {
    const abort = () => {
      reject(new ConnectError("the call was aborted"));
    };
    if (context.signal.aborted) {
      abort();
    } else {
      context.signal.addEventListener("abort", abort, { once: true });
    }
  });
}

/**
 * A scripted `JobToolsService` on a Unix socket, served with `connectNodeAdapter` over
 * `node:http2`. It answers each method with its scripted answer, or hangs the next call when told
 * to, and records every call with its binding metadata.
 */
export class FakeDaemon {
  /** The calls received since the last `reset`. */
  readonly calls: RecordedCall[] = [];
  /** The answer to `SaveMemory`. */
  saveAnswer: SaveAnswer = { value: {} };
  /** The answer to `Recall`. */
  recallAnswer: RecallAnswer = { value: {} };

  private server: Http2Server | undefined;
  private readonly sessions = new Set<ServerHttp2Session>();
  private readonly hangs = new Map<Method, () => void>();

  constructor(readonly socket: string) {
    checkSocketPath(socket);
    this.reset();
  }

  /** Restores the default answers and forgets the recorded calls. */
  reset(): void {
    this.calls.length = 0;
    this.hangs.clear();
    this.saveAnswer = { value: { outcome: { case: "accepted", value: { path: SAVED_PATH } } } };
    this.recallAnswer = { value: { matches: [MATCH] } };
  }

  /**
   * Makes the next call of `method` hang until its stream is aborted. The returned promise
   * resolves once the handler has the call.
   */
  hangNext(method: Method): Promise<void> {
    return new Promise((resolve) => {
      this.hangs.set(method, resolve);
    });
  }

  /** Starts serving on the socket, removing an entry left at its path, once it listens. */
  async start(): Promise<void> {
    if (this.server !== undefined) {
      throw new Error("the fake daemon is already serving");
    }
    await rm(this.socket, { force: true });
    const server = createServer(
      connectNodeAdapter({
        routes: (router) => {
          this.routes(router);
        },
      }),
    );
    server.on("session", (session) => {
      this.sessions.add(session);
      session.on("close", () => {
        this.sessions.delete(session);
      });
    });
    this.server = server;
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(this.socket, () => {
        server.off("error", reject);
        resolve();
      });
    });
  }

  /** Destroys every open session, as a daemon dropping its connections, and keeps serving. */
  destroySessions(): void {
    for (const session of this.sessions) {
      session.destroy();
    }
  }

  /** Destroys every open session and stops serving; the socket's file is removed. */
  async stop(): Promise<void> {
    const server = this.server;
    if (server === undefined) {
      return;
    }
    this.server = undefined;
    this.destroySessions();
    await new Promise<void>((resolve, reject) => {
      server.close((error) => {
        if (error === undefined) {
          resolve();
        } else {
          reject(error);
        }
      });
    });
  }

  private routes(router: ConnectRouter): void {
    router.service(JobToolsService, {
      saveMemory: async (request, context) => {
        this.calls.push({ method: "saveMemory", request, ...this.binding(context) });
        await this.hangIfTold("saveMemory", context);
        return this.answer(this.saveAnswer);
      },
      recall: async (request, context) => {
        this.calls.push({ method: "recall", request, ...this.binding(context) });
        await this.hangIfTold("recall", context);
        return this.answer(this.recallAnswer);
      },
    });
  }

  private binding(context: HandlerContext): { job: string | null; step: string | null } {
    return {
      job: context.requestHeader.get("x-mintswarm-job"),
      step: context.requestHeader.get("x-mintswarm-step"),
    };
  }

  private async hangIfTold(method: Method, context: HandlerContext): Promise<void> {
    const received = this.hangs.get(method);
    if (received === undefined) {
      return;
    }
    this.hangs.delete(method);
    received();
    await untilAborted(context);
  }

  private answer<T>(scripted: Scripted<T>): T {
    if ("error" in scripted) {
      throw scripted.error;
    }
    return scripted.value;
  }
}

/**
 * Leaves a stale socket at `path`: a child `node` listens there and is killed with SIGKILL, so
 * its socket file stays behind with nothing listening, as a daemon killed the same way leaves it.
 */
export async function leaveStaleSocket(path: string): Promise<void> {
  checkSocketPath(path);
  const script =
    'require("node:net").createServer().listen(process.argv[1], () => console.log("ready"));';
  const child = spawn(process.execPath, ["-e", script, path], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  const exited = new Promise<void>((resolve) => {
    child.once("exit", () => {
      resolve();
    });
  });
  await new Promise<void>((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", (code) => {
      reject(
        new Error(`the stale socket's listener exited with ${String(code)} before it was ready`),
      );
    });
    createInterface({ input: child.stdout }).once("line", (line) => {
      if (line === "ready") {
        resolve();
      } else {
        reject(new Error(`the stale socket's listener printed ${JSON.stringify(line)}`));
      }
    });
  });
  child.kill("SIGKILL");
  await exited;
  expect(existsSync(path)).toBe(true);
}

/** A started MCP client of the bundle. */
export interface StartedClient {
  readonly client: Client;
  /** Calls `name` and returns its result's text and whether it is an error. */
  call(name: string, args: Record<string, unknown>): Promise<{ isError: boolean; text: string }>;
  close(): Promise<void>;
}

/**
 * Starts the bundle bound to `BINDING` and `socket`, through the SDK's `StdioClientTransport`.
 * That transport merges the SDK's default environment (`HOME`, `LOGNAME`, `PATH`, `SHELL`, `TERM`
 * and `USER`) into the `env` it is given, so the containment test spawns the bundle itself.
 */
export async function startClient(socket: string): Promise<StartedClient> {
  const transport = new StdioClientTransport({
    command: process.execPath,
    args: [BUNDLE, "--job", BINDING.job, "--step", BINDING.step, "--socket", socket],
    cwd: ROOT,
    stderr: "inherit",
  });
  const client = new Client({ name: "job-mcp-test", version: "0.0.0" });
  await client.connect(transport);
  return {
    client,
    async call(name, args) {
      const result = await client.callTool({ name, arguments: args });
      const content = result.content as { type: string; text?: string }[];
      expect(content).toHaveLength(1);
      expect(content[0]?.type).toBe("text");
      return { isError: result.isError === true, text: content[0]?.text ?? "" };
    },
    close: () => client.close(),
  };
}
