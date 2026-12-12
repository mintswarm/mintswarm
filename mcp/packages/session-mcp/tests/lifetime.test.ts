import { rm } from "node:fs/promises";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import {
  alive,
  buildBundle,
  buildFake,
  killFakes,
  makeTree,
  spawnBundle,
  starts,
  until,
  writeBinary,
  type Tree,
} from "./harness.js";

/** The bundle's stop timeout, with margin for its own exit. */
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

  it("stops the daemon when its stdin closes", async () => {
    const main = await tree();
    const mcp = await spawnBundle(main.root);
    const started = await mcp.call("runner_start");
    expect(started.isError, started.text).toBe(false);
    const pid = starts(main)[0]?.pid ?? 0;
    expect(alive(pid)).toBe(true);

    mcp.child.stdin?.end();
    expect(await mcp.exited).toBe(0);
    await until(() => !alive(pid), STOP_MS, "the daemon's exit");
  });

  it("stops the daemon on SIGTERM", async () => {
    const main = await tree();
    const mcp = await spawnBundle(main.root);
    expect((await mcp.call("runner_start")).isError).toBe(false);
    const pid = starts(main)[0]?.pid ?? 0;

    mcp.child.kill("SIGTERM");
    expect(await mcp.exited).toBe(143);
    await until(() => !alive(pid), STOP_MS, "the daemon's exit");
  });

  it("stops a daemon still waiting for its ready line when its stdin closes", async () => {
    const main = await tree({ readyDelayMs: 60_000 });
    const mcp = await spawnBundle(main.root);
    const pending = mcp.call("runner_start");
    await until(() => starts(main).length === 1, STOP_MS, "the daemon's start");
    const pid = starts(main)[0]?.pid ?? 0;

    mcp.child.stdin?.end();
    expect(await mcp.exited).toBe(0);
    await until(() => !alive(pid), STOP_MS, "the daemon's exit");
    // The start is never answered: the server exited first.
    void pending.catch(() => undefined);
  });
  it("starts the rebuilt daemon again when it restarts in the same session", async () => {
    const main = await tree({ version: "v1", stopDelayMs: 1_000 });
    const first = await spawnBundle(main.root);
    const started = await first.call("runner_start");
    expect(started.isError, started.text).toBe(false);
    const old = starts(main)[0]?.pid ?? 0;

    // A rebuild, then a reload: the old server stops while a new one starts under the same parent.
    writeBinary(main, { version: "v2", stopDelayMs: 1_000 });
    first.child.stdin?.end();
    const second = await spawnBundle(main.root);
    await until(() => starts(main).length === 2, STOP_MS, "the daemon's second start");
    expect(starts(main)[1]?.version).toBe("v2");
    expect(await first.exited).toBe(0);
    expect(alive(old)).toBe(false);
    const pid = starts(main)[1]?.pid ?? 0;
    expect(alive(pid)).toBe(true);

    const status = await second.call("runner_status");
    expect(status.isError, status.text).toBe(false);
    expect(JSON.parse(status.text)).toMatchObject({
      runner_version: "v2",
      started_by_this_session: true,
    });

    second.child.stdin?.end();
    expect(await second.exited).toBe(0);
    await until(() => !alive(pid), STOP_MS, "the daemon's exit");
  });

  it("starts nothing after a restart when the daemon was stopped", async () => {
    const main = await tree();
    const first = await spawnBundle(main.root);
    expect((await first.call("runner_start")).isError).toBe(false);
    expect(await first.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
    first.child.stdin?.end();
    expect(await first.exited).toBe(0);

    const second = await spawnBundle(main.root);
    const status = await second.call("runner_status");
    expect(status.isError).toBe(true);
    expect(starts(main)).toHaveLength(1);
    second.child.stdin?.end();
    expect(await second.exited).toBe(0);
  });
});
