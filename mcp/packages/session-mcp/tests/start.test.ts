import { existsSync, writeFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import {
  buildBundle,
  buildFake,
  killFakes,
  launches,
  makeTree,
  spawnBundle,
  starts,
  TOOL_NAMES,
  type SpawnedBundle,
  type Tree,
  type TreeOptions,
} from "./harness.js";

/** The line every tool answers with when `MSW_BIN_DIR` is set but empty. */
const EMPTY_LINE = "the session MCP cannot start the runner: MSW_BIN_DIR is empty";

describe("the session MCP's runner binary", () => {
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
  async function tree(options: TreeOptions = {}): Promise<Tree> {
    const made = await makeTree(options);
    trees.push(made);
    return made;
  }

  /** Starts the daemon through `mcp`, then closes the bundle and waits for its exit. */
  async function startAndClose(mcp: SpawnedBundle): Promise<void> {
    const started = await mcp.call("runner_start");
    expect(started.isError, started.text).toBe(false);
    mcp.child.stdin?.end();
    expect(await mcp.exited).toBe(0);
  }

  it("starts the runner from MSW_BIN_DIR when it is set", async () => {
    const made = await tree({ binDir: true });
    const mcp = await spawnBundle(made.root, { MSW_BIN_DIR: join(made.root, "bin") });
    await startAndClose(mcp);
    expect(starts(made)).toHaveLength(1);
    expect(existsSync(join(made.root, "build", "target", "debug"))).toBe(false);
  });

  it("starts the checkout's build/target/debug runner when MSW_BIN_DIR is unset", async () => {
    const made = await tree();
    const mcp = await spawnBundle(made.root);
    await startAndClose(mcp);
    expect(starts(made)).toHaveLength(1);
  });

  it("refuses every tool and starts no daemon when MSW_BIN_DIR is empty", async () => {
    const made = await tree();
    const mcp = await spawnBundle(made.root, { MSW_BIN_DIR: "" });
    const listed = await mcp.request("tools/list", {});
    expect(listed.result?.tools?.map((tool) => tool.name)).toEqual([...TOOL_NAMES]);
    for (const name of TOOL_NAMES) {
      const answer = await mcp.call(name);
      expect(answer.isError, name).toBe(true);
      expect(answer.text).toBe(EMPTY_LINE);
    }
    mcp.child.stdin?.end();
    expect(await mcp.exited).toBe(0);
    expect(launches(made)).toEqual([]);
  });

  it.each([
    [
      "a linked worktree, whose .git is a file",
      (made: Tree) => {
        writeFileSync(join(made.root, ".git"), "gitdir: /elsewhere/.git/worktrees/job\n");
      },
    ],
    ["a directory with no .git and no setup file", () => undefined],
  ])("starts the daemon in %s", async (_, shape) => {
    const made = await tree();
    shape(made);
    const mcp = await spawnBundle(made.root);
    await startAndClose(mcp);
    expect(starts(made)).toHaveLength(1);
  });
});
