import { spawn, type ChildProcess } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { createClient, type Client } from "@connectrpc/connect";
import { createGrpcTransport, Http2SessionManager } from "@connectrpc/connect-node";
import { JobToolsService, PlaneConnectionState } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { afterAll, beforeAll, describe, expect, it } from "vitest";

const root = fileURLToPath(new URL("../../../../", import.meta.url));
const stubPath = join(root, "build", "target", "debug", "examples", "job_tools_stub");
const buildCommand = "make -f Makefile cargo-build -- -p mintswarm-proto --example job_tools_stub";

/** How long the stub has to print its ready line. */
const READY_TIMEOUT_MS = 30_000;

/** Resolves when the stub prints its one `ready` line; rejects on an exit, an error or a timeout. */
function ready(stub: ChildProcess): Promise<void> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new Error(`job_tools_stub printed no ready line in ${String(READY_TIMEOUT_MS)} ms`));
    }, READY_TIMEOUT_MS);
    const fail = (error: Error) => {
      clearTimeout(timer);
      reject(error);
    };
    stub.once("error", fail);
    stub.once("exit", (code) => {
      fail(new Error(`job_tools_stub exited with ${String(code)} before it was ready`));
    });
    if (stub.stdout === null) {
      fail(new Error("job_tools_stub has no stdout"));
      return;
    }
    createInterface({ input: stub.stdout }).once("line", (line) => {
      clearTimeout(timer);
      if (line === "ready") {
        resolve();
      } else {
        reject(new Error(`job_tools_stub printed ${JSON.stringify(line)}, not ready`));
      }
    });
  });
}

/** Kills `stub` and resolves once it has exited. */
function stop(stub: ChildProcess): Promise<void> {
  if (stub.exitCode !== null || stub.signalCode !== null) {
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    stub.once("exit", () => {
      resolve();
    });
    stub.kill();
  });
}

describe("the generated Connect for Node client against job_tools_stub over a Unix socket", () => {
  let dir: string | undefined;
  let stub: ChildProcess | undefined;
  let session: Http2SessionManager | undefined;
  let client: Client<typeof JobToolsService>;

  beforeAll(async () => {
    if (!existsSync(stubPath)) {
      throw new Error(`${stubPath} is missing; build it with: ${buildCommand}`);
    }
    // A short directory under the system's temporary one: a socket path must fit sun_path.
    dir = await mkdtemp(join(tmpdir(), "msw-job-mcp-"));
    const socket = join(dir, "tools.sock");
    stub = spawn(stubPath, [socket], { stdio: ["ignore", "pipe", "inherit"] });
    await ready(stub);
    // The authority is only the :authority of the requests; createConnection opens the socket.
    session = new Http2SessionManager("http://localhost", undefined, {
      createConnection: () => connect(socket),
    });
    client = createClient(
      JobToolsService,
      createGrpcTransport({ baseUrl: "http://localhost", sessionManager: session }),
    );
  });

  afterAll(async () => {
    try {
      session?.abort();
      if (stub !== undefined) {
        await stop(stub);
      }
    } finally {
      if (dir !== undefined) {
        await rm(dir, { recursive: true, force: true });
      }
    }
  });

  it("answers Status with the stub's version and CONNECTED", async () => {
    const status = await client.status({});
    expect(status.runnerVersion).toBe("job-tools-stub");
    expect(status.planeConnection).toBe(PlaneConnectionState.CONNECTED);
  });

  it("carries the job binding metadata to the stub on Recall", async () => {
    const response = await client.recall(
      { query: "interop" },
      { headers: { "x-mintswarm-job": "job-1396", "x-mintswarm-step": "plan" } },
    );
    expect(response.matches.map((match) => match.path)).toEqual(["bound/job-1396/plan.md"]);
    expect(response.matches[0]?.title).toBe("job job-1396 step plan");
  });

  it("answers an unbound Recall from the store's head", async () => {
    const response = await client.recall({ query: "interop" });
    expect(response.matches.map((match) => match.path)).toEqual(["unbound.md"]);
  });
});
