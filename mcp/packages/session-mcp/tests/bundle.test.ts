import { existsSync, readdirSync, readFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { beforeAll, describe, expect, it } from "vitest";
import { BUNDLE, buildBundle } from "./harness.js";

const PACKAGE = fileURLToPath(new URL("../", import.meta.url));
const SRC = join(PACKAGE, "src");

/** The package manifest at `path`, with its dependencies of both kinds. */
function deps(path: string): Record<string, string> {
  const manifest = JSON.parse(readFileSync(path, "utf8")) as {
    dependencies?: Record<string, string>;
    devDependencies?: Record<string, string>;
  };
  return { ...manifest.dependencies, ...manifest.devDependencies };
}

describe("the session MCP's bundle", () => {
  beforeAll(() => {
    buildBundle();
  });

  it("is built to build/mcp/session-mcp/index.mjs and initialises with its name", async () => {
    expect(existsSync(BUNDLE)).toBe(true);
    const cwd = await mkdtemp(join(tmpdir(), "msw-sm-"));
    try {
      const client = new Client({ name: "session-mcp-test", version: "0.0.0" });
      await client.connect(
        new StdioClientTransport({ command: process.execPath, args: [BUNDLE], cwd }),
      );
      expect(client.getServerVersion()?.name).toBe("@mintswarm/session-mcp");
      await client.close();
    } finally {
      await rm(cwd, { recursive: true, force: true });
    }
  });

  it("uses the job MCP's generated client and Connect stack", () => {
    const own = deps(join(PACKAGE, "package.json"));
    const jobMcp = deps(join(PACKAGE, "..", "job-mcp", "package.json"));
    for (const name of ["@connectrpc/connect", "@connectrpc/connect-node", "@bufbuild/protobuf"]) {
      expect(own[name], name).toBe(jobMcp[name]);
    }
    expect(own["@mintswarm/job-mcp"]).toBe("workspace:*");

    const sources = readdirSync(SRC)
      .filter((name) => name.endsWith(".ts"))
      .map((name) => readFileSync(join(SRC, name), "utf8"));
    expect(sources.some((text) => text.includes('from "@mintswarm/job-mcp/daemon"'))).toBe(true);
    for (const text of sources) {
      expect(text).not.toMatch(/createClient|createGrpcTransport|@connectrpc\/connect-node/);
    }
  });
});
