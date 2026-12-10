import { existsSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const packageDir = fileURLToPath(new URL("..", import.meta.url));
const repositoryRoot = fileURLToPath(new URL("../../../../", import.meta.url));

function readJson(path: string): unknown {
  return JSON.parse(readFileSync(path, "utf8")) as unknown;
}

function asRecord(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new Error("expected a JSON object");
  }
  return value as Record<string, unknown>;
}

function asArray(value: unknown): unknown[] {
  if (!Array.isArray(value)) {
    throw new Error("expected a JSON array");
  }
  return value as unknown[];
}

describe("plugin manifest", () => {
  const manifest = asRecord(readJson(`${packageDir}.claude-plugin/plugin.json`));

  it("names the mintswarm-session plugin with no version", () => {
    expect(manifest["name"]).toBe("mintswarm-session");
    expect(manifest).not.toHaveProperty("version");
  });

  it("declares one MCP server, mintswarm-session, run by the launcher with the checkout's bundle", () => {
    const servers = asRecord(manifest["mcpServers"]);
    expect(Object.keys(servers)).toEqual(["mintswarm-session"]);
    const server = asRecord(servers["mintswarm-session"]);
    expect(server["command"]).toBe("node");
    expect(server["args"]).toEqual([
      "${CLAUDE_PLUGIN_ROOT}/launch.mjs",
      "${CLAUDE_PROJECT_DIR}/build/mcp/session-mcp/index.mjs",
    ]);
  });

  it("has one user option, plane_watch_url, defaulting to the local plane", () => {
    const userConfig = asRecord(manifest["userConfig"]);
    expect(Object.keys(userConfig)).toEqual(["plane_watch_url"]);
    expect(asRecord(userConfig["plane_watch_url"])["default"]).toBe("http://127.0.0.1:8788");
  });
});

describe("session MCP bundle", () => {
  it("is written where the plugin's server runs it from", () => {
    const build = readFileSync(`${repositoryRoot}mcp/packages/session-mcp/build.mjs`, "utf8");
    expect(build).toContain("outfile: `${root}build/mcp/session-mcp/index.mjs`");
  });
});

describe("plugin hooks", () => {
  it("names only module files that exist under hooks/", () => {
    const hooks = asRecord(readJson(`${packageDir}hooks/hooks.json`));
    const modules = asArray(hooks["modules"]);
    expect(modules.length).toBeGreaterThan(0);
    for (const module of modules) {
      expect(typeof module).toBe("string");
      expect(existsSync(`${packageDir}hooks/${String(module)}`)).toBe(true);
    }
  });

  it("exports a register function from the session module", async () => {
    const session: Record<string, unknown> = await import("../hooks/session");
    expect(typeof session["register"]).toBe("function");
  });
});

describe("marketplace", () => {
  it("lists the plugin from this package", () => {
    const marketplace = asRecord(readJson(`${repositoryRoot}.claude-plugin/marketplace.json`));
    expect(marketplace["name"]).toBe("mintswarm");
    const plugins = asArray(marketplace["plugins"]).map(asRecord);
    expect(plugins.map((plugin) => plugin["name"])).toEqual(["mintswarm-session"]);
    const source = plugins[0]?.["source"];
    expect(source).toBe("./mcp/packages/session-plugin");
    expect(existsSync(`${repositoryRoot}${String(source)}/.claude-plugin/plugin.json`)).toBe(true);
  });
});
