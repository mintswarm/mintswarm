import { readFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import { dirname, join } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import {
  alive,
  buildBundle,
  buildFake,
  killFakes,
  launches,
  makeTree,
  readMarker,
  spawnBundle,
  starts,
  until,
  writeBinary,
  type SpawnedBundle,
  type Tree,
} from "./harness.js";

/** The bundle's stop timeout, with margin. */
const STOP_MS = 20_000;

describe("the session MCP's lifetime", () => {
  const trees: Tree[] = [];

  beforeAll(async () => {
    buildBundle();
    await buildFake();
  });

  afterEach(async () => {
    for (const made of trees.splice(0)) {
      killFakes(made);
      await rm(made.root, { recursive: true, force: true });
    }
  });

  /** A fresh tree, cleaned up after the test. */
  async function tree(options: Parameters<typeof makeTree>[0] = {}): Promise<Tree> {
    const made = await makeTree(options);
    trees.push(made);
    return made;
  }

  /** Starts the daemon through `mcp` and answers its pid. */
  async function startDaemon(mcp: SpawnedBundle, on: Tree): Promise<number> {
    const started = await mcp.call("runner_start");
    expect(started.isError, started.text).toBe(false);
    return starts(on).at(-1)?.pid ?? 0;
  }

  /** Closes the bundle's stdin and waits for its exit. */
  async function close(mcp: SpawnedBundle): Promise<void> {
    mcp.child.stdin?.end();
    expect(await mcp.exited).toBe(0);
  }

  it("keeps the daemon running through a reload of the session that started it", async () => {
    const main = await tree();
    const first = await spawnBundle(main.root);
    const pid = await startDaemon(first, main);

    // Claude Code sends SIGINT to the server on a reload, then starts the new one.
    first.child.kill("SIGINT");
    expect(await first.exited).toBe(130);
    const second = await spawnBundle(main.root);
    const status = await second.call("runner_status");
    expect(status.isError, status.text).toBe(false);
    // A lifecycle call runs after the launch check, so the check has replaced nothing either.
    expect((await second.call("runner_start")).isError).toBe(false);
    expect(launches(main).map((launched) => launched.pid)).toEqual([pid]);
    expect(readMarker(main)["pid"]).toBe(pid);
    expect(alive(pid)).toBe(true);
    await close(second);
    expect(alive(pid)).toBe(true);
  });

  it("keeps the daemon running when its stdin closes", async () => {
    const main = await tree();
    const mcp = await spawnBundle(main.root);
    const pid = await startDaemon(mcp, main);
    await close(mcp);
    const next = await spawnBundle(main.root);
    expect((await next.call("runner_status")).isError).toBe(false);
    expect(alive(pid)).toBe(true);
    await close(next);
  });

  it("keeps the daemon running when the server's whole process group is signalled", async () => {
    const main = await tree();
    const mcp = await spawnBundle(main.root, {}, [], true);
    const pid = await startDaemon(mcp, main);
    const group = mcp.child.pid ?? 0;
    expect(group).toBeGreaterThan(1);
    process.kill(-group, "SIGHUP");
    expect(await mcp.exited).toBe(129);
    const next = await spawnBundle(main.root);
    expect((await next.call("runner_status")).isError).toBe(false);
    expect(alive(pid)).toBe(true);
    await close(next);
  });

  it("answers another session throughout the first one's reload", async () => {
    const main = await tree();
    const first = await spawnBundle(main.root);
    const other = await spawnBundle(main.root);
    await startDaemon(first, main);

    const reload = { done: false };
    const reloaded = (async () => {
      first.child.kill("SIGINT");
      await first.exited;
      const second = await spawnBundle(main.root);
      await second.call("runner_start");
      reload.done = true;
      return second;
    })();
    let answered = 0;
    while (!reload.done) {
      const status = await other.call("runner_status");
      expect(status.isError, status.text).toBe(false);
      answered += 1;
    }
    expect(answered).toBeGreaterThan(0);
    await close(await reloaded);
    await close(other);
  });

  it("replaces the daemon once when a reload brings a rebuilt binary", async () => {
    const main = await tree({ version: "v1" });
    const first = await spawnBundle(main.root);
    const old = await startDaemon(first, main);
    writeBinary(main, { version: "v2" });
    first.child.kill("SIGINT");
    await first.exited;

    const second = await spawnBundle(main.root);
    const status = await second.call("runner_start");
    expect(status.isError, status.text).toBe(false);
    expect(JSON.parse(status.text)).toMatchObject({ runner_version: "v2" });
    expect(alive(old)).toBe(false);
    expect(launches(main)).toHaveLength(2);
    await close(second);

    const third = await spawnBundle(main.root);
    expect((await third.call("runner_start")).isError).toBe(false);
    expect(launches(main)).toHaveLength(2);
    await close(third);
  });

  it.each([
    ["while the old daemon is stopping", { stopDelayMs: 3_000 }, {}, 1],
    ["before the new daemon is ready", {}, { readyDelayMs: 3_000 }, 2],
  ])("finishes a replacement cut off %s at the next launch", async (_, before, after, count) => {
    const main = await tree({ version: "v1", ...before });
    const first = await spawnBundle(main.root);
    const old = await startDaemon(first, main);
    await close(first);

    writeBinary(main, { version: "v2", ...after });
    const second = await spawnBundle(main.root);
    await until(
      () => "replacing" in readMarker(main) && starts(main).length === count,
      STOP_MS,
      "the replacement",
    );
    second.child.kill("SIGINT");
    expect(await second.exited).toBe(130);
    // No daemon is left, and none is recorded as running.
    await until(
      () => !alive(old) && launches(main).every((launched) => !alive(launched.pid)),
      STOP_MS,
      "every daemon's exit",
    );
    expect(launches(main)).toHaveLength(count);

    const third = await spawnBundle(main.root);
    await until(() => !("replacing" in readMarker(main)), STOP_MS, "the new daemon's record");
    const status = await third.call("runner_status");
    expect(JSON.parse(status.text)).toMatchObject({ runner_version: "v2" });
    expect(launches(main)).toHaveLength(count + 1);
    expect(readMarker(main)["pid"]).toBe(starts(main).at(-1)?.pid);
    await close(third);
  });

  it("stops the daemon from a session that did not start it, and starts none later", async () => {
    const main = await tree();
    const first = await spawnBundle(main.root);
    const pid = await startDaemon(first, main);
    await close(first);

    const second = await spawnBundle(main.root);
    expect(await second.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
    expect(alive(pid)).toBe(false);
    await close(second);

    const third = await spawnBundle(main.root);
    // A stop runs after the launch check, and finds nothing the check would have started.
    const stopped = await third.call("runner_stop");
    expect(stopped.isError).toBe(true);
    expect(stopped.text).toMatch(/^the runner is not running: /);
    expect(launches(main)).toHaveLength(1);
    await close(third);
  });

  it("stops a daemon still waiting for its ready line when it exits", async () => {
    const main = await tree({ readyDelayMs: 60_000 });
    const mcp = await spawnBundle(main.root);
    // Never answered: the server exits first.
    void mcp.call("runner_start");
    await until(() => starts(main).length === 1, STOP_MS, "the daemon's start");
    const pid = starts(main)[0]?.pid ?? 0;

    mcp.child.kill("SIGINT");
    expect(await mcp.exited).toBe(130);
    await until(() => !alive(pid), STOP_MS, "the daemon's exit");
  });

  it("finishes a replacement when the next server starts while the cut-off one still winds down", async () => {
    const main = await tree({ version: "v1" });
    const first = await spawnBundle(main.root);
    await startDaemon(first, main);
    await close(first);
    writeBinary(main, { version: "v2", readyDelayMs: 60_000, stopDelayMs: 2_000 });
    const second = await spawnBundle(main.root);
    await until(() => starts(main).length === 2, STOP_MS, "the new daemon's start");
    second.child.kill("SIGINT");
    await second.exited;

    // The cut-off daemon still holds the runner directory's lock.
    writeBinary(main, { version: "v3" });
    const third = await spawnBundle(main.root);
    const started = await third.call("runner_start");
    expect(JSON.parse(started.text)).toMatchObject({ runner_version: "v3" });
    expect(alive(starts(main)[1]?.pid ?? 0)).toBe(false);
    await close(third);
  });

  it("keeps the new daemon at the next launch when its replacing server was killed", async () => {
    const main = await tree({ version: "v1" });
    const first = await spawnBundle(main.root);
    await startDaemon(first, main);
    writeBinary(main, { version: "v2", readyDelayMs: 2_000 });
    // Never answered: the server is killed first.
    void first.call("runner_restart");
    await until(() => readMarker(main)["pid"] === starts(main)[1]?.pid, STOP_MS, "the new record");
    first.child.kill("SIGKILL");
    await first.exited;
    const log = join(dirname(main.marker), "runner.log");
    await until(() => readFileSync(log, "utf8").includes("running in"), STOP_MS, "the ready line");
    const pid = starts(main)[1]?.pid ?? 0;
    expect(readMarker(main)).toHaveProperty("replacing");

    const next = await spawnBundle(main.root);
    await until(() => !("replacing" in readMarker(main)), STOP_MS, "the mark's removal");
    expect((await next.call("runner_start")).isError).toBe(false);
    expect(launches(main)).toHaveLength(2);
    expect(readMarker(main)["pid"]).toBe(pid);
    expect(alive(pid)).toBe(true);
    await close(next);
  });

  it("stops and restarts a new daemon whose replacing server was killed", async () => {
    const main = await tree({ version: "v1" });
    const first = await spawnBundle(main.root);
    await startDaemon(first, main);
    writeBinary(main, { version: "v2", readyDelayMs: 2_000 });
    // Never answered: the server is killed first.
    void first.call("runner_restart");
    await until(() => readMarker(main)["pid"] === starts(main)[1]?.pid, STOP_MS, "the new record");
    const other = await spawnBundle(main.root, { MSW_BIN_DIR: dirname(main.binary) });
    first.child.kill("SIGKILL");
    await first.exited;

    const restarted = await other.call("runner_restart");
    expect(restarted.isError, restarted.text).toBe(false);
    expect(alive(starts(main)[1]?.pid ?? 0)).toBe(false);
    const last = starts(main).at(-1)?.pid ?? 0;
    expect(readMarker(main)["pid"]).toBe(last);
    expect(await other.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
    expect(alive(last)).toBe(false);
    expect((await other.call("runner_status")).isError).toBe(true);
    await close(other);
  });
});
