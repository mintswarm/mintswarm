import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { MarkKind, SubscribeRequestSchema } from "@gen/mintswarm/watch/v1/watch_pb";
import { create } from "@bufbuild/protobuf";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { createWatchClient } from "../src/watch.js";

const root = fileURLToPath(new URL("../../../../", import.meta.url));

/** Builds and starts the tonic watch_test_server example, resolving with its port. */
function startServer(server: ChildProcess): Promise<number> {
  return new Promise((resolve, reject) => {
    server.once("error", (error: NodeJS.ErrnoException) => {
      reject(
        error.code === "ENOENT"
          ? new Error("cargo is needed to build the tonic watch_test_server for this test")
          : error,
      );
    });
    server.once("exit", (code) => {
      reject(new Error(`watch_test_server exited with ${String(code)} before printing its port`));
    });
    if (server.stdout === null) {
      reject(new Error("watch_test_server has no stdout"));
      return;
    }
    createInterface({ input: server.stdout }).once("line", (line) => {
      resolve(Number.parseInt(line, 10));
    });
  });
}

describe("the generated Connect-ES client against the tonic watch_test_server", () => {
  let server: ChildProcess | undefined;
  let port = 0;

  beforeAll(async () => {
    server = spawn(
      "cargo",
      ["run", "--locked", "--quiet", "-p", "mintswarm-proto", "--example", "watch_test_server"],
      { cwd: root, stdio: ["ignore", "pipe", "inherit"] },
    );
    port = await startServer(server);
  }, 900_000);

  afterAll(() => {
    server?.kill();
  });

  it("receives three events and a CAUGHT_UP mark over h2c", async () => {
    const client = createWatchClient(`http://127.0.0.1:${String(port)}`);
    const received = [];
    for await (const response of client.subscribe(create(SubscribeRequestSchema))) {
      received.push(response.message);
      if (received.length === 4) {
        break;
      }
    }
    expect(received.slice(0, 3).map((message) => message.case)).toEqual([
      "event",
      "event",
      "event",
    ]);
    for (const message of received.slice(0, 3)) {
      expect(message.case === "event" ? message.value.kind : undefined).toBe("github.webhook");
    }
    const mark = received[3];
    expect(mark?.case).toBe("mark");
    expect(mark?.case === "mark" ? mark.value.kind : undefined).toBe(MarkKind.CAUGHT_UP);
  });
});
