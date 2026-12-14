import { execFileSync, spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import manifest from "../package.json" with { type: "json" };
import { FakeObserve } from "./fake-observe.js";
import { fakeRunner, temporaryRoot } from "./harness.js";

const packageDir = fileURLToPath(new URL("..", import.meta.url));
const buildScript = fileURLToPath(new URL("../build.mjs", import.meta.url));
const bundle = fileURLToPath(
  new URL("../../../../build/mcp/console-mcp/console-mcp.mjs", import.meta.url),
);

/** The test's environment without `MSW_PLANE_URL`, so a spawn sets it or leaves it unset. */
function environment(): Record<string, string> {
  const env: Record<string, string> = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value !== undefined && key !== "MSW_PLANE_URL") {
      env[key] = value;
    }
  }
  return env;
}

describe("the console MCP bundle", () => {
  const fake = new FakeObserve();
  const client = new Client({ name: "stdio-test", version: "0.0.0" });
  const root = temporaryRoot();
  const binDir = join(root, "bin");
  fakeRunner(binDir, { implement: 30, default: 3600 });

  beforeAll(async () => {
    execFileSync(process.execPath, [buildScript], { cwd: packageDir, stdio: "inherit" });
    await fake.start();
  }, 120_000);

  afterAll(async () => {
    await client.close();
    await fake.close();
  });

  it("starts with a node shebang", () => {
    const [first] = readFileSync(bundle, "utf8").split("\n");
    expect(first).toBe("#!/usr/bin/env node");
  });

  it("answers initialize over stdio", async () => {
    await client.connect(
      new StdioClientTransport({
        command: process.execPath,
        args: [bundle],
        cwd: root,
        env: { ...environment(), MSW_PLANE_URL: fake.url.href, MSW_BIN_DIR: binDir },
      }),
    );
    expect(client.getServerVersion()?.name).toBe(manifest.name);
    // The bundle runs the fake runner before it connects, and a first run is slow on some systems.
  }, 30_000);

  it("calls the Control API at MSW_PLANE_URL", async () => {
    fake.reset();
    const result = await client.callTool({ name: "list_projects", arguments: {} });
    expect(result.isError).not.toBe(true);
    // The start renewal may land at any time after the connect, so it is left out.
    expect(
      fake.calls.map((call) => call.method).filter((method) => method !== "renewDirectives"),
    ).toEqual(["listProjects"]);
  });

  it("runs tool wall-clock in the root's build/runner", () => {
    expect(readFileSync(join(binDir, "runner-args"), "utf8").split("\n")).toEqual([
      "--work-dir",
      join(root, "build", "runner"),
      "tool",
      "wall-clock",
      "",
    ]);
  });

  it.each([
    ["unset", undefined],
    ["an unexpanded placeholder", "${MSW_PLANE_URL}"],
    ["an ftp URL", "ftp://host"],
  ])("exits 1 with one stderr line when MSW_PLANE_URL is %s", (_, value) => {
    const env = environment();
    if (value !== undefined) {
      env["MSW_PLANE_URL"] = value;
    }
    const result = spawnSync(process.execPath, [bundle], {
      cwd: root,
      env,
      input: "",
      encoding: "utf8",
      timeout: 30_000,
    });
    expect(result.status).toBe(1);
    expect(result.stderr).toMatch(/^[^\n]+\n$/);
    expect(result.stderr).toContain("MSW_PLANE_URL");
  });
});
