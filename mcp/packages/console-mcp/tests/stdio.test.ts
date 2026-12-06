import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import manifest from "../package.json" with { type: "json" };

const packageDir = fileURLToPath(new URL("..", import.meta.url));
const buildScript = fileURLToPath(new URL("../build.mjs", import.meta.url));
const bundle = fileURLToPath(
  new URL("../../../../build/mcp/console-mcp/console-mcp.mjs", import.meta.url),
);

describe("the console MCP bundle", () => {
  const client = new Client({ name: "stdio-test", version: "0.0.0" });

  beforeAll(() => {
    execFileSync(process.execPath, [buildScript], { cwd: packageDir, stdio: "inherit" });
  }, 120_000);

  afterAll(async () => {
    await client.close();
  });

  it("starts with a node shebang", () => {
    const [first] = readFileSync(bundle, "utf8").split("\n");
    expect(first).toBe("#!/usr/bin/env node");
  });

  it("answers initialize over stdio", async () => {
    await client.connect(new StdioClientTransport({ command: process.execPath, args: [bundle] }));
    expect(client.getServerVersion()?.name).toBe(manifest.name);
  });
});
