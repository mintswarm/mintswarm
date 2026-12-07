import { mkdirSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import {
  buildBundle,
  buildFake,
  makeTree,
  spawnBundle,
  starts,
  TOOL_NAMES,
  type Tree,
} from "./harness.js";

const GUARD_LINE = "the session MCP works only in the main working tree of a mintswarm checkout: ";

describe("the session MCP's guard", () => {
  const trees: Tree[] = [];

  beforeAll(async () => {
    buildBundle();
    await buildFake();
  });

  afterEach(async () => {
    for (const made of trees.splice(0)) {
      await rm(made.root, { recursive: true, force: true });
    }
  });

  /** A main tree that `spoil` turns into one the guard fails. */
  async function spoiled(spoil: (tree: Tree, setup: string) => void): Promise<Tree> {
    const made = await makeTree();
    trees.push(made);
    spoil(made, join(made.root, ".mintswarm", "dogfood", "project-setup.yaml"));
    return made;
  }

  it.each([
    [
      "a job worktree, whose .git is a file",
      (tree: Tree) => {
        rmSync(join(tree.root, ".git"), { recursive: true });
        writeFileSync(join(tree.root, ".git"), "gitdir: /elsewhere/.git/worktrees/job\n");
      },
    ],
    [
      "a tree without project-setup.yaml",
      (_: Tree, setup: string) => {
        rmSync(setup);
      },
    ],
    [
      "a tree whose project-setup.yaml is a symlink",
      (tree: Tree, setup: string) => {
        const real = join(tree.root, "elsewhere.yaml");
        writeFileSync(real, "work_branch: master\n");
        rmSync(setup);
        symlinkSync(real, setup);
      },
    ],
    [
      "a tree whose .git is a symlink to a directory",
      (tree: Tree) => {
        const real = join(tree.root, "real-git");
        mkdirSync(real);
        rmSync(join(tree.root, ".git"), { recursive: true });
        symlinkSync(real, join(tree.root, ".git"));
      },
    ],
  ])("refuses every tool and starts no daemon in %s", async (_, spoil) => {
    const tree = await spoiled(spoil);
    const mcp = await spawnBundle(tree.root);
    const listed = await mcp.request("tools/list", {});
    expect(listed.result?.tools?.map((tool) => tool.name)).toEqual([...TOOL_NAMES]);
    for (const name of TOOL_NAMES) {
      const answer = await mcp.call(name);
      expect(answer.isError, name).toBe(true);
      expect(answer.text.startsWith(GUARD_LINE), answer.text).toBe(true);
    }
    mcp.child.stdin?.end();
    expect(await mcp.exited).toBe(0);
    expect(starts(tree)).toEqual([]);
  });
});
