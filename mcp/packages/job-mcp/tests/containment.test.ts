import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { BINDING, BUNDLE, ROOT } from "./fake-daemon.js";

const SRC = fileURLToPath(new URL("../src/", import.meta.url));

/**
 * What no source may hold: the process and file modules as specifiers, with or without `node:`,
 * a call starting with spawn, exec or fork, and any read of `process.env`.
 */
const FORBIDDEN =
  /["'](?:node:)?(?:child_process|fs)(?:\/promises)?["']|\b(?:spawn|exec|fork)\w*|process\s*(?:\.\s*env|\[)|readFile|createReadStream/;

/** A JSON-RPC response, as the server writes one per line. */
interface Response {
  id: number;
  result?: { content?: { type: string; text: string }[]; isError?: boolean };
  error?: unknown;
}

describe("the job MCP's containment", () => {
  let dir: string;

  beforeAll(async () => {
    dir = await mkdtemp(join(tmpdir(), "msw-jm-"));
  });

  afterAll(async () => {
    await rm(dir, { recursive: true, force: true });
  });

  it("never starts mintswarm-runner, with only PATH in its environment", async () => {
    // A mintswarm-runner in its own directory, first on PATH, that leaves a marker when started.
    const bin = join(dir, "bin");
    const marker = join(dir, "started");
    mkdirSync(bin);
    writeFileSync(join(bin, "mintswarm-runner"), `#!/bin/sh\ntouch '${marker}'\n`, { mode: 0o755 });

    const socket = join(dir, "absent.sock");
    const child = spawn(
      process.execPath,
      [BUNDLE, "--job", BINDING.job, "--step", BINDING.step, "--socket", socket],
      {
        cwd: ROOT,
        env: { PATH: `${bin}${delimiter}${process.env["PATH"] ?? ""}` },
        stdio: ["pipe", "pipe", "inherit"],
      },
    );
    const exited = new Promise<number | null>((resolve) => {
      child.once("exit", (code) => {
        resolve(code);
      });
    });
    const responses = new Map<number, (response: Response) => void>();
    createInterface({ input: child.stdout }).on("line", (line) => {
      const response = JSON.parse(line) as Response;
      responses.get(response.id)?.(response);
    });
    const request = (id: number, method: string, params: unknown): Promise<Response> => {
      const answered = new Promise<Response>((resolve) => {
        responses.set(id, resolve);
      });
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
      return answered;
    };

    const init = await request(1, "initialize", {
      protocolVersion: "2025-06-18",
      capabilities: {},
      clientInfo: { name: "job-mcp-containment", version: "0.0.0" },
    });
    expect(init.error).toBeUndefined();
    child.stdin.write(
      `${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`,
    );

    const calls = [
      { name: "recall", arguments: { query: "lesson" } },
      {
        name: "save_memory",
        arguments: { title: "t", applies_when: "w", body: "b", scope: { kind: "project" } },
      },
    ];
    for (const [index, params] of calls.entries()) {
      const response = await request(index + 2, "tools/call", params);
      expect(response.result?.isError).toBe(true);
      expect(response.result?.content?.[0]?.text).toMatch(/^the runner is not running: /);
    }

    child.stdin.end();
    expect(await exited).toBe(0);
    expect(existsSync(marker)).toBe(false);
  });

  it("catches every sample of a process start, an environment read or a file read", () => {
    for (const sample of [
      'import { spawnSync } from "child_process";',
      'import { execFileSync } from "node:child_process";',
      "import { fork } from 'child_process';",
      'import { openSync, readSync } from "fs";',
      'import { open } from "node:fs/promises";',
      'import { readFile } from "fs/promises";',
      "const e = process.env;",
      'const e = process["env"];',
      "const e = process . env;",
    ]) {
      expect(sample).toMatch(FORBIDDEN);
    }
  });

  it("has no source that starts a process, reads the environment or reads a file", () => {
    const sources = readdirSync(SRC).filter((name) => name.endsWith(".ts"));
    expect(sources.length).toBeGreaterThan(0);
    for (const name of sources) {
      expect(readFileSync(join(SRC, name), "utf8"), name).not.toMatch(FORBIDDEN);
    }
  });
});
