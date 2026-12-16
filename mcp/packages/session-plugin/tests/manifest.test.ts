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

  it("declares mintswarm-session and mintswarm-console, both run by the launcher", () => {
    const servers = asRecord(manifest["mcpServers"]);
    expect(Object.keys(servers)).toEqual(["mintswarm-session", "mintswarm-console"]);
    const session = asRecord(servers["mintswarm-session"]);
    expect(session["command"]).toBe("node");
    expect(session["args"]).toEqual([
      "${CLAUDE_PLUGIN_ROOT}/launch.mjs",
      "build/mcp/session-mcp/index.mjs",
      "${CLAUDE_PROJECT_DIR}",
    ]);
    expect(session).not.toHaveProperty("env");
  });

  it("gives mintswarm-console the console bundle and the plane address as MSW_PLANE_URL", () => {
    const servers = asRecord(manifest["mcpServers"]);
    const consoleServer = asRecord(servers["mintswarm-console"]);
    expect(consoleServer["command"]).toBe("node");
    expect(consoleServer["args"]).toEqual([
      "${CLAUDE_PLUGIN_ROOT}/launch.mjs",
      "build/mcp/console-mcp/console-mcp.mjs",
      "${CLAUDE_PROJECT_DIR}",
    ]);
    expect(consoleServer["env"]).toEqual({ MSW_PLANE_URL: "${user_config.plane_watch_url}" });
  });

  it("has one user option, plane_watch_url, defaulting to the local plane", () => {
    const userConfig = asRecord(manifest["userConfig"]);
    expect(Object.keys(userConfig)).toEqual(["plane_watch_url"]);
    const option = asRecord(userConfig["plane_watch_url"]);
    expect(option["default"]).toBe("http://127.0.0.1:8788");
    expect(option["description"]).toBe(
      "The plane's address: the event stream the session's listener connects to, and the Control API address the mintswarm-console server gets as MSW_PLANE_URL.",
    );
  });
});

describe("MCP bundles", () => {
  it("are written where the plugin's servers run them from", () => {
    const session = readFileSync(`${repositoryRoot}mcp/packages/session-mcp/build.mjs`, "utf8");
    expect(session).toContain("outfile: `${root}build/mcp/session-mcp/index.mjs`");
    const consoleBuild = readFileSync(
      `${repositoryRoot}mcp/packages/console-mcp/build.mjs`,
      "utf8",
    );
    expect(consoleBuild).toContain("outfile: `${root}build/mcp/console-mcp/console-mcp.mjs`");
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
