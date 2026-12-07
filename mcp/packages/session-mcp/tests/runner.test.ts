import { spawn } from "node:child_process";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import {
  alive,
  buildFake,
  calls,
  FAKE,
  killFakes,
  makeTree,
  starts,
  startInMemory,
  until,
  writeBinary,
  type InMemorySession,
  type Tree,
} from "./harness.js";

describe("the session MCP's daemon lifecycle", () => {
  const trees: Tree[] = [];
  const sessions: InMemorySession[] = [];

  /** A fresh tree, cleaned up after the test. */
  async function tree(options: Parameters<typeof makeTree>[0] = {}): Promise<Tree> {
    const made = await makeTree(options);
    trees.push(made);
    return made;
  }

  /** A fresh in-memory session on `on`, closed after the test. */
  async function session(
    on: Tree,
    timeouts: Parameters<typeof startInMemory>[1] = {},
  ): Promise<InMemorySession> {
    const started = await startInMemory(on, timeouts);
    sessions.push(started);
    return started;
  }

  beforeAll(async () => {
    await buildFake();
  });

  afterEach(async () => {
    for (const started of sessions.splice(0)) {
      await started.close();
    }
    for (const made of trees.splice(0)) {
      killFakes(made);
      await rm(made.root, { recursive: true, force: true });
    }
  });

  it("starts, reports and stops", async () => {
    const main = await tree({ version: "v1" });
    const mcp = await session(main);

    const started = await mcp.call("runner_start");
    expect(started.isError, started.text).toBe(false);
    expect(JSON.parse(started.text)).toEqual({
      runner_version: "v1",
      plane_connection: "disconnected",
      started_by_this_session: true,
    });
    const [first] = starts(main);
    expect(first?.argv).toEqual(["--work-dir", main.runnerDir, "run"]);
    expect(first?.pid).toBe(mcp.server.runner.pid);

    const status = await mcp.call("runner_status");
    expect(status.isError, status.text).toBe(false);
    expect(JSON.parse(status.text)).toMatchObject({ runner_version: "v1" });
    expect(JSON.parse(status.text)).toHaveProperty("plane_connection");

    const again = await mcp.call("runner_start");
    expect(again.isError, again.text).toBe(false);
    expect(starts(main)).toHaveLength(1);

    const stopped = await mcp.call("runner_stop");
    expect(stopped).toEqual({ isError: false, text: "stopped" });
    expect(alive(first?.pid ?? 0)).toBe(false);
    expect(mcp.server.runner.pid).toBeUndefined();

    const after = await mcp.call("runner_status");
    expect(after.isError).toBe(true);
    expect(after.text).toMatch(/^the runner is not running: /);
  });

  it("restart runs the rebuilt binary", async () => {
    const main = await tree({ version: "v1" });
    const mcp = await session(main);
    expect((await mcp.call("runner_start")).isError).toBe(false);
    const firstPid = starts(main)[0]?.pid ?? 0;

    writeBinary(main, { version: "v2" });
    const restarted = await mcp.call("runner_restart");
    expect(restarted.isError, restarted.text).toBe(false);
    expect(JSON.parse(restarted.text)).toMatchObject({ runner_version: "v2" });

    const status = await mcp.call("runner_status");
    expect(JSON.parse(status.text)).toMatchObject({
      runner_version: "v2",
      started_by_this_session: true,
    });
    expect(alive(firstPid)).toBe(false);
    expect(starts(main)[1]?.pid).toBe(mcp.server.runner.pid);
  });

  describe("with a daemon this session did not start", () => {
    /** Starts the fake directly in `on`'s runner directory and waits for its ready line. */
    async function foreignDaemon(on: Tree, flags: string[] = []): Promise<number> {
      const child = spawn(
        process.execPath,
        [
          FAKE,
          "--fake-state",
          join(on.root, "foreign-state"),
          "--fake-version",
          "foreign",
          ...flags,
          "--work-dir",
          on.runnerDir,
          "run",
        ],
        { stdio: ["ignore", "ignore", "pipe"] },
      );
      await new Promise<void>((resolve, reject) => {
        child.once("exit", (code) => {
          reject(new Error(`the foreign daemon exited with ${String(code)}`));
        });
        createInterface({ input: child.stderr }).on("line", (line) => {
          if (line.startsWith("mintswarm-runner: running in ")) {
            resolve();
          }
        });
      });
      const pid = child.pid ?? 0;
      return pid;
    }

    it("refuses a held lock and keeps no child", async () => {
      const main = await tree();
      const foreign = await foreignDaemon(main);
      try {
        const mcp = await session(main);
        const started = await mcp.call("runner_start");
        expect(started.isError).toBe(true);
        expect(started.text).toBe(
          `the runner did not start: mintswarm-runner: the runner directory ${main.runnerDir} is locked by another runner`,
        );
        expect(mcp.server.runner.pid).toBeUndefined();
        const exited = starts(main);
        expect(exited).toEqual([]);
      } finally {
        process.kill(foreign, "SIGKILL");
      }
    });

    it("spawns no daemon when a shutdown begins while a restart probes the socket", async () => {
      const main = await tree();
      // The foreign daemon never answers Status, so the restart's probe waits for its deadline.
      const foreign = await foreignDaemon(main, ["--fake-hang-status"]);
      try {
        const mcp = await session(main, { statusTimeoutMs: 2_000 });
        const restarted = mcp.server.runner.restart();
        const foreignCalls = () =>
          calls({ ...main, state: join(main.root, "foreign-state") }).length;
        await until(() => foreignCalls() === 1, 5_000, "the restart's probe");
        await mcp.server.runner.shutdown();
        expect(await restarted).toEqual({
          ok: false,
          line: "the runner did not restart: the session MCP is shutting down",
        });
        expect(mcp.server.runner.pid).toBeUndefined();
      } finally {
        process.kill(foreign, "SIGKILL");
      }
    });

    it("refuses to stop or restart it, and reports its status", async () => {
      const main = await tree();
      const foreign = await foreignDaemon(main);
      try {
        const mcp = await session(main);
        expect(await mcp.call("runner_stop")).toEqual({
          isError: true,
          text: "the running daemon was not started by this session",
        });
        expect(await mcp.call("runner_restart")).toEqual({
          isError: true,
          text: "the running daemon was not started by this session",
        });
        const status = await mcp.call("runner_status");
        expect(JSON.parse(status.text)).toEqual({
          runner_version: "foreign",
          plane_connection: "disconnected",
          started_by_this_session: false,
        });
        expect(alive(foreign)).toBe(true);
      } finally {
        process.kill(foreign, "SIGKILL");
      }
    });
  });

  it("answers stop with the not-running line when nothing runs", async () => {
    const mcp = await session(await tree());
    const stopped = await mcp.call("runner_stop");
    expect(stopped.isError).toBe(true);
    expect(stopped.text).toMatch(/^the runner is not running: /);
  });

  it("kills a daemon that ignores SIGTERM after the stop timeout", async () => {
    const main = await tree({ ignoreSigterm: true });
    const mcp = await session(main, { stopTimeoutMs: 300 });
    expect((await mcp.call("runner_start")).isError).toBe(false);
    const pid = starts(main)[0]?.pid ?? 0;

    expect(await mcp.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
    expect(alive(pid)).toBe(false);
  });

  it("stops a daemon with no ready line after the start timeout", async () => {
    const main = await tree({ readyDelayMs: 60_000 });
    const mcp = await session(main, { startTimeoutMs: 300 });
    const pending = mcp.call("runner_start");
    await until(() => mcp.server.runner.pid !== undefined, 5_000, "the spawned child");
    const pid = mcp.server.runner.pid ?? 0;
    expect(await pending).toEqual({
      isError: true,
      text: "the runner did not start: no ready line within 0.3 s",
    });
    expect(alive(pid)).toBe(false);
    expect(mcp.server.runner.pid).toBeUndefined();
  });

  it("bounds a lifecycle Status call by its deadline", async () => {
    const main = await tree({ hangStatus: true });
    const mcp = await session(main, { statusTimeoutMs: 200 });
    const started = await mcp.call("runner_start");
    expect(started.isError).toBe(true);
    expect(started.text).toMatch(/^the runner failed: DEADLINE_EXCEEDED: /);
    expect(alive(starts(main)[0]?.pid ?? 0)).toBe(false);
    expect(mcp.server.runner.pid).toBeUndefined();
  });

  it("answers a missing binary", async () => {
    const main = await tree();
    await rm(main.binary);
    const mcp = await session(main);
    const started = await mcp.call("runner_start");
    expect(started.isError).toBe(true);
    expect(started.text).toMatch(/^the runner did not start: /);
  });

  it("spawns no daemon when a shutdown begins while a restart stops the old one", async () => {
    const main = await tree();
    const mcp = await session(main);
    expect((await mcp.call("runner_start")).isError).toBe(false);
    const firstPid = starts(main)[0]?.pid ?? 0;

    const restarted = mcp.server.runner.restart();
    // The restart has sent SIGTERM to the old daemon and waits for its exit.
    await Promise.resolve();
    await mcp.server.runner.shutdown();
    expect(await restarted).toEqual({
      ok: false,
      line: "the runner did not restart: the session MCP is shutting down",
    });
    expect(starts(main)).toHaveLength(1);
    expect(alive(firstPid)).toBe(false);
    expect(mcp.server.runner.pid).toBeUndefined();
  });

  it("refuses lifecycle calls once shut down", async () => {
    const main = await tree();
    const mcp = await session(main);
    await mcp.server.runner.shutdown();
    expect(await mcp.call("runner_start")).toEqual({
      isError: true,
      text: "the runner did not start: the session MCP is shutting down",
    });
    expect(starts(main)).toEqual([]);
  });
});
