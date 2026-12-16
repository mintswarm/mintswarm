import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { listenerPath, register } from "../hooks/session";
import { FakeEngine, FakeHost } from "./fake-mod";

const LAUNCHER = fileURLToPath(new URL("../launch.mjs", import.meta.url));

/** A stub bundle that prints `name` on stdout. */
function stub(path: string, name: string): void {
  mkdirSync(join(path, ".."), { recursive: true });
  writeFileSync(path, `process.stdout.write(${JSON.stringify(name)});\n`);
}

/** The two bundles the manifest's servers run, relative to the plugin root or the checkout. */
const BUNDLES = ["build/mcp/session-mcp/index.mjs", "build/mcp/console-mcp/console-mcp.mjs"];

describe("the launcher", () => {
  const dirs: string[] = [];

  afterEach(() => {
    for (const dir of dirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  /** A plugin root holding a copy of the launcher, and a checkout for its fallback. */
  function layout(): { plugin: string; project: string } {
    const dir = mkdtempSync(join(tmpdir(), "msw-launch-"));
    dirs.push(dir);
    const plugin = join(dir, "plugin");
    mkdirSync(plugin);
    copyFileSync(LAUNCHER, join(plugin, "launch.mjs"));
    return { plugin, project: join(dir, "repo") };
  }

  /** Runs the plugin's launcher with `args`. */
  function launch(plugin: string, ...args: string[]) {
    return spawnSync(process.execPath, [join(plugin, "launch.mjs"), ...args], {
      encoding: "utf8",
    });
  }

  describe.each(BUNDLES)("for %s", (relative) => {
    it("runs the bundle under the plugin's root when it is there", () => {
      const { plugin, project } = layout();
      stub(join(plugin, relative), "own");
      stub(join(project, relative), "fallback");
      const run = launch(plugin, relative, project);
      expect(run.status, run.stderr).toBe(0);
      expect(run.stdout).toBe("own");
    });

    it("runs the checkout's bundle when the plugin's root has none", () => {
      const { plugin, project } = layout();
      stub(join(project, relative), "fallback");
      const run = launch(plugin, relative, project);
      expect(run.status, run.stderr).toBe(0);
      expect(run.stdout).toBe("fallback");
    });

    it("exits 1 with one stderr line naming both paths when there is neither", () => {
      const { plugin, project } = layout();
      const run = launch(plugin, relative, project);
      expect(run.status).toBe(1);
      expect(run.stdout).toBe("");
      const lines = run.stderr.split("\n").filter((line) => line !== "");
      expect(lines).toHaveLength(1);
      expect(lines[0]).toContain(join(plugin, relative));
      expect(lines[0]).toContain(join(project, relative));
    });
  });

  it("exits 1 with one stderr line when given no path", () => {
    const { plugin } = layout();
    const run = launch(plugin);
    expect(run.status).toBe(1);
    expect(run.stderr.split("\n").filter((line) => line !== "")).toHaveLength(1);
  });

  it("does not look under the checkout when given no project directory", () => {
    const { plugin } = layout();
    const run = launch(plugin, BUNDLES[0] ?? "");
    expect(run.status).toBe(1);
    expect(run.stderr.split("\n").filter((line) => line !== "")).toHaveLength(1);
  });
});

describe("the listener's path", () => {
  it("is the plugin root's bundle when it exists", async () => {
    const path = await listenerPath("/plugin", "/repo", () => Promise.resolve(true));
    expect(path).toBe("/plugin/build/mcp/session-plugin/listener.mjs");
  });

  it("is the repository's bundle when the plugin root has none", async () => {
    const path = await listenerPath("/plugin", "/repo", (asked) =>
      Promise.resolve(!asked.startsWith("/plugin/")),
    );
    expect(path).toBe("/repo/build/mcp/session-plugin/listener.mjs");
  });
});

describe("session.start", () => {
  /** Starts a session whose `exists` answers `existsAt`, with prompts on so a listener opens. */
  async function opened(existsAt: (path: string) => boolean): Promise<readonly string[]> {
    const engine = new FakeEngine(new FakeHost());
    engine.host.existsAt = existsAt;
    engine.env.set("MSW_SESSION_EVENTS", "prompts");
    await engine.hooks(register).start({ isInteractive: true });
    return engine.host.child().argv;
  }

  it("opens the listener under the plugin's root when it exists", async () => {
    const argv = await opened(() => true);
    expect(argv[1]).toBe("/plugin/build/mcp/session-plugin/listener.mjs");
  });

  it("opens the repository's listener otherwise", async () => {
    const argv = await opened((path) => !path.startsWith("/plugin/"));
    expect(argv[1]).toBe("/repo/build/mcp/session-plugin/listener.mjs");
  });
});
