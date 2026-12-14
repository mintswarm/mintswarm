// The listener's reading of the holder records, in a real git repository with linked worktrees,
// and of the runner daemon, over a real Unix socket served by a fake
// JobToolsService in a directory too deep for an absolute socket address. The test changes its
// working directory, which Vitest's default forks pool allows, and restores it afterwards.
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { createServer, type Http2Server } from "node:http2";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Code, ConnectError } from "@connectrpc/connect";
import { connectNodeAdapter } from "@connectrpc/connect-node";
import { JobToolsService, PlaneConnectionState } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { HOLDER_FILE, WORKTREES, mainCheckout, readHolders } from "../listener/holders";
import { RUNNER_SOCKET, readRunner } from "../listener/runner";

/** The longest absolute socket path, in bytes, a Unix socket's address holds on macOS. */
const SOCKET_PATH_LIMIT = 103;

/** What the fake daemon answers. */
interface Script {
  facts: "answer" | "unavailable";
  calls: string[];
}

let root: string;
let before: string;
let server: Http2Server | undefined;
const script: Script = { facts: "answer", calls: [] };

/** Serves the fake daemon at the relative socket path, from the current directory. */
async function serve(): Promise<void> {
  const started = createServer(
    connectNodeAdapter({
      routes: (router) => {
        router.service(JobToolsService, {
          status: () => {
            script.calls.push("status");
            return {
              runnerVersion: "9.9.9-test",
              planeConnection: PlaneConnectionState.CONNECTED,
            };
          },
          projectFacts: () => {
            script.calls.push("projectFacts");
            if (script.facts === "unavailable") {
              throw new ConnectError("no HelloAccepted yet", Code.Unavailable);
            }
            return {
              repositories: [
                { repoKey: "main", ownerName: "example/project", workBranch: "trunk" },
              ],
            };
          },
        });
      },
    }),
  );
  server = started;
  await new Promise<void>((resolve, reject) => {
    started.once("error", reject);
    started.listen(RUNNER_SOCKET, () => {
      started.off("error", reject);
      resolve();
    });
  });
}

beforeEach(async () => {
  before = process.cwd();
  root = await mkdtemp(join(tmpdir(), "listener-runner-"));
  while (Buffer.byteLength(join(root, RUNNER_SOCKET)) <= SOCKET_PATH_LIMIT) {
    root = join(root, "a-directory-deep-enough-to-pass-the-limit");
  }
  await mkdir(join(root, "build", "runner", "run"), { recursive: true });
  process.chdir(root);
  script.facts = "answer";
  script.calls = [];
});

afterEach(async () => {
  const running = server;
  server = undefined;
  if (running !== undefined) {
    await new Promise<void>((resolve) => {
      running.close(() => {
        resolve();
      });
    });
  }
  process.chdir(before);
  await rm(root, { recursive: true, force: true });
});

describe("readRunner", () => {
  it("names the socket relative to the checkout root", () => {
    expect(RUNNER_SOCKET).toBe("build/runner/run/tools.sock");
    expect(Buffer.byteLength(join(root, RUNNER_SOCKET))).toBeGreaterThan(SOCKET_PATH_LIMIT);
  });

  it("reads the runner's state, then the facts, past the socket path limit", async () => {
    await serve();
    expect(await readRunner(RUNNER_SOCKET)).toEqual({
      ok: true,
      runner: {
        runnerVersion: "9.9.9-test",
        planeConnection: "PLANE_CONNECTION_STATE_CONNECTED",
      },
      facts: {
        repositories: [{ repoKey: "main", ownerName: "example/project", workBranch: "trunk" }],
      },
    });
    expect(script.calls).toEqual(["status", "projectFacts"]);
  });

  it("keeps the runner's state when ProjectFacts answers UNAVAILABLE", async () => {
    script.facts = "unavailable";
    await serve();
    const reading = await readRunner(RUNNER_SOCKET);
    expect(reading.ok).toBe(false);
    expect(reading.runner?.runnerVersion).toBe("9.9.9-test");
    expect(reading.ok ? "" : reading.message).toMatch(/^the runner is not connected to the plane/);
  });

  it("says the runner is not running when nothing listens at the socket", async () => {
    const reading = await readRunner(RUNNER_SOCKET);
    expect(reading).not.toHaveProperty("runner");
    expect(reading.ok ? "" : reading.message).toMatch(/^the runner is not running/);
  });
});

/** Runs git in `cwd` with no global or system configuration. */
function git(cwd: string, ...args: string[]): void {
  execFileSync("git", ["-C", cwd, ...args], {
    env: { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" },
    stdio: "ignore",
  });
}

describe("holder records", () => {
  it("finds the main checkout from a linked worktree and reads the records under its job worktrees", async () => {
    const top = await realpath(await mkdtemp(join(tmpdir(), "listener-holders-")));
    try {
      const main = join(top, "main");
      await mkdir(main);
      git(main, "init", "-q", "-b", "trunk");
      git(
        main,
        "-c",
        "user.name=t",
        "-c",
        "user.email=t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "x",
      );
      const job = join(main, WORKTREES, "mintswarm-1-x");
      git(main, "worktree", "add", "-q", "-b", "mintswarm/1-x", job);
      const outside = join(top, "outside");
      git(main, "worktree", "add", "-q", "-b", "feat/2-y", outside);
      expect(await mainCheckout(outside)).toBe(main);
      expect(await mainCheckout(main)).toBe(main);
      await expect(mainCheckout(top)).rejects.toThrow();

      const record = { session: "s-1", repository: "o/n", issue: 1, branch: "mintswarm/1-x" };
      await mkdir(join(job, ".mintswarm", "job"), { recursive: true });
      await writeFile(join(job, HOLDER_FILE), JSON.stringify(record));
      for (const [name, body] of [
        ["mintswarm-2-broken", "{not json"],
        ["mintswarm-3-array", "[1]"],
        ["mintswarm-4-none", undefined],
      ] as const) {
        await mkdir(join(main, WORKTREES, name, ".mintswarm", "job"), { recursive: true });
        if (body !== undefined) {
          await writeFile(join(main, WORKTREES, name, HOLDER_FILE), body);
        }
      }
      expect(await readHolders(main)).toEqual([record]);
      expect(await readHolders(outside)).toEqual([]);
      // A job worktrees' path that cannot be listed is a failed read, not an empty one.
      const blocked = join(top, "blocked");
      await mkdir(join(blocked, ".mintswarm"), { recursive: true });
      await writeFile(join(blocked, WORKTREES), "");
      await expect(readHolders(blocked)).rejects.toThrow();
    } finally {
      await rm(top, { recursive: true, force: true });
    }
  });
});
