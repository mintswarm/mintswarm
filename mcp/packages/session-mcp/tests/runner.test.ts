import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { processIdentity, writeRecord } from "../src/marker.js";
import {
  alive,
  buildFake,
  FAKE,
  killFakes,
  launches,
  logs,
  makeTree,
  readMarker,
  starts,
  startInMemory,
  until,
  versionRuns,
  writeBinary,
  type InMemorySession,
  type Tree,
} from "./harness.js";

/** The refusal of a daemon that answers and is not recorded. */
const UNRECORDED =
  "the running daemon is not in build/session-mcp/runner.json, so no session MCP can stop it";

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

  /** The one line a launch check writes on stderr, or none. */
  async function launchCheck(mcp: InMemorySession): Promise<string[]> {
    const write = vi.spyOn(process.stderr, "write").mockReturnValue(true);
    try {
      await mcp.server.runner.checkAtLaunch();
      return write.mock.calls.map(([text]) => String(text));
    } finally {
      write.mockRestore();
    }
  }

  /** Starts the daemon through `mcp` and answers its pid. */
  async function startDaemon(mcp: InMemorySession, on: Tree): Promise<number> {
    const started = await mcp.call("runner_start");
    expect(started.isError, started.text).toBe(false);
    return starts(on).at(-1)?.pid ?? 0;
  }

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
    });
    const [first] = starts(main);
    expect(first?.argv).toEqual(["--work-dir", main.runnerDir, "run"]);
    expect(readMarker(main)).toEqual({
      ...processIdentity(first?.pid ?? 0),
      binary: main.binary,
      binary_sha256: expect.stringMatching(/^[0-9a-f]{64}$/) as string,
    });
    expect(logs(main)).toEqual(["runner.log"]);

    const status = await mcp.call("runner_status");
    expect(status.isError, status.text).toBe(false);
    expect(JSON.parse(status.text)).toMatchObject({ runner_version: "v1" });
    expect(JSON.parse(status.text)).toHaveProperty("plane_connection");

    const again = await mcp.call("runner_start");
    expect(again.isError, again.text).toBe(false);
    expect(launches(main)).toHaveLength(1);

    const stopped = await mcp.call("runner_stop");
    expect(stopped).toEqual({ isError: false, text: "stopped" });
    expect(alive(first?.pid ?? 0)).toBe(false);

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
    });
    expect(alive(firstPid)).toBe(false);
    expect(readMarker(main)["pid"]).toBe(starts(main)[1]?.pid);
  });

  it("restart only starts a daemon when none runs", async () => {
    const main = await tree();
    const mcp = await session(main);
    const restarted = await mcp.call("runner_restart");
    expect(restarted.isError, restarted.text).toBe(false);
    expect(launches(main)).toHaveLength(1);
    expect(versionRuns(main)).toEqual([]);
  });

  it("shares the daemon with another session, which answers, restarts and stops it", async () => {
    const main = await tree();
    const pid = await startDaemon(await session(main), main);
    const other = await session(main);
    expect((await other.call("runner_start")).isError).toBe(false);
    expect(launches(main)).toHaveLength(1);

    expect((await other.call("runner_restart")).isError).toBe(false);
    expect(alive(pid)).toBe(false);
    const second = starts(main)[1]?.pid ?? 0;
    expect(await other.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
    expect(alive(second)).toBe(false);
  });

  it("signals no process whose start time is not the recorded one", async () => {
    const main = await tree();
    const bystander = spawn(process.execPath, ["-e", "setTimeout(() => {}, 60_000)"], {
      stdio: "ignore",
    });
    try {
      writeRecord(main.marker, {
        pid: bystander.pid ?? 0,
        started: "Sat Dec 12 10:00:00 2026",
        binary: main.binary,
        binary_sha256: "0".repeat(64),
      });
      const mcp = await session(main);
      expect(await launchCheck(mcp)).toEqual([]);
      expect((await mcp.call("runner_stop")).text).toMatch(/^the runner is not running: /);
      expect((await mcp.call("runner_restart")).isError).toBe(false);
      expect(alive(bystander.pid ?? 0)).toBe(true);
      expect(bystander.signalCode).toBeNull();
    } finally {
      bystander.kill("SIGKILL");
    }
  });

  describe("at launch", () => {
    it("starts nothing without a record", async () => {
      const main = await tree();
      expect(await launchCheck(await session(main))).toEqual([]);
      expect(launches(main)).toEqual([]);
    });

    it("leaves the daemon alone when the binary has the same content or is missing", async () => {
      const main = await tree();
      const pid = await startDaemon(await session(main), main);
      writeBinary(main, {});
      expect(await launchCheck(await session(main))).toEqual([]);
      await rm(main.binary);
      expect(await launchCheck(await session(main))).toEqual([]);
      expect(launches(main)).toHaveLength(1);
      expect(versionRuns(main)).toEqual([]);
      expect(alive(pid)).toBe(true);
    });

    it("replaces the daemon when the binary was rebuilt", async () => {
      const main = await tree({ version: "v1" });
      const pid = await startDaemon(await session(main), main);
      writeBinary(main, { version: "v2" });
      expect(await launchCheck(await session(main))).toEqual([]);
      expect(alive(pid)).toBe(false);
      expect(starts(main).map((start) => start.version)).toEqual(["v1", "v2"]);
    });

    it("lets two servers replace the daemon at once, with one new daemon", async () => {
      const main = await tree({ version: "v1", stopDelayMs: 200 });
      const pid = await startDaemon(await session(main), main);
      writeBinary(main, { version: "v2" });
      const servers = [await session(main), await session(main)];
      const answers = await Promise.all(servers.map((mcp) => mcp.call("runner_restart")));
      for (const answer of answers) {
        expect(answer.isError, answer.text).toBe(false);
        expect(JSON.parse(answer.text)).toMatchObject({ runner_version: "v2" });
      }
      expect(alive(pid)).toBe(false);
      expect(starts(main)).toHaveLength(2);
      const winner = starts(main)[1]?.pid;
      expect(readMarker(main)["pid"]).toBe(winner);
      expect(alive(winner ?? 0)).toBe(true);
      expect(logs(main)).toEqual(["runner.log"]);
      expect(readFileSync(join(dirname(main.marker), "runner.log"), "utf8")).toContain(
        "mintswarm-runner: running in ",
      );
    });
  });

  it("leaves a daemon of another binary alone at launch, and switches on restart", async () => {
    const main = await tree({ version: "v1" });
    const pid = await startDaemon(await session(main), main);
    const other = { ...main, binary: join(main.root, "other-runner") };
    writeBinary(other, { version: "v2" });
    const mcp = await session(other);
    expect(await launchCheck(mcp)).toEqual([]);
    expect(alive(pid)).toBe(true);
    expect(launches(main)).toHaveLength(1);

    const restarted = await mcp.call("runner_restart");
    expect(JSON.parse(restarted.text)).toMatchObject({ runner_version: "v2" });
    expect(readMarker(main)["binary"]).toBe(other.binary);
  });

  it("starts nothing at launch after the daemon has crashed", async () => {
    const main = await tree();
    const pid = await startDaemon(await session(main), main);
    process.kill(pid, "SIGKILL");
    await until(() => !alive(pid), 5_000, "the daemon's exit");
    writeBinary(main, { version: "v2" });
    expect(await launchCheck(await session(main))).toEqual([]);
    expect(launches(main)).toHaveLength(1);
  });

  it("finishes a marked replacement at launch with the binary the mark names", async () => {
    const main = await tree({ version: "v1" });
    const pid = await startDaemon(await session(main), main);
    const next = { ...main, binary: join(main.root, "next-runner") };
    writeBinary(next, { version: "v2" });
    // As a server leaves the record when it exits right after its SIGTERM.
    writeFileSync(main.marker, JSON.stringify({ ...readMarker(main), replacing: next.binary }));
    expect(await launchCheck(await session(main))).toEqual([]);
    expect(alive(pid)).toBe(false);
    expect(starts(main).map((start) => start.version)).toEqual(["v1", "v2"]);
    expect(readMarker(main)).toMatchObject({
      pid: starts(main)[1]?.pid,
      binary: next.binary,
    });
    expect(readMarker(main)).not.toHaveProperty("replacing");
  });

  describe("with a runner_stop from another session during a replacement", () => {
    const cancelled = {
      isError: true,
      text: "the runner did not start: another session stopped or replaced it meanwhile",
    };

    it("spawns no new daemon while the old one is still stopping", async () => {
      const main = await tree({ stopDelayMs: 2_000 });
      const pid = await startDaemon(await session(main), main);
      const replacing = (await session(main)).call("runner_restart");
      await until(() => "replacing" in readMarker(main), 5_000, "the mark");
      const other = await session(main);
      expect(await other.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
      expect(await replacing).toEqual(cancelled);
      expect(alive(pid)).toBe(false);
      expect(existsSync(main.marker)).toBe(false);
      expect(await launchCheck(await session(main))).toEqual([]);
      expect(launches(main)).toHaveLength(1);
    });

    it("stops a new daemon that is not ready yet", async () => {
      const main = await tree();
      await startDaemon(await session(main), main);
      writeBinary(main, { readyDelayMs: 3_000 });
      const replacing = (await session(main)).call("runner_restart");
      await until(() => starts(main).length === 2, 5_000, "the new daemon's start");
      const other = await session(main);
      expect(await other.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
      expect(await replacing).toEqual(cancelled);
      expect(alive(starts(main)[1]?.pid ?? 0)).toBe(false);
      expect(existsSync(main.marker)).toBe(false);
    });
  });

  // On Linux `/proc` answers, and `ps` is never run.
  it.skipIf(process.platform === "linux")(
    "neither signals the daemon nor reports it stopped when its state cannot be read",
    async () => {
      const main = await tree();
      const pid = await startDaemon(await session(main), main);
      const record = readMarker(main);
      const mcp = await session(main, { stopTimeoutMs: 300 });
      vi.stubEnv("PATH", "/nonexistent");
      try {
        expect(await mcp.call("runner_stop")).toEqual({
          isError: true,
          text: `the runner did not stop: the system did not tell whether process ${String(pid)} runs`,
        });
      } finally {
        vi.unstubAllEnvs();
      }
      expect(alive(pid)).toBe(true);
      expect(readMarker(main)).toEqual(record);
      expect(await mcp.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
      expect(alive(pid)).toBe(false);
    },
  );

  describe("with a rebuilt binary that cannot run", () => {
    it("leaves the daemon running when --version fails", async () => {
      const main = await tree();
      const pid = await startDaemon(await session(main), main);
      writeBinary(main, { versionRun: "fail" });
      const line = `the runner was left running: ${main.binary} --version ended with exit code 3`;
      const mcp = await session(main);
      expect(await launchCheck(mcp)).toEqual([`${line}\n`]);
      expect(await mcp.call("runner_restart")).toEqual({ isError: true, text: line });
      expect(alive(pid)).toBe(true);
      expect(launches(main)).toHaveLength(1);
    });

    it("leaves the daemon running when the binary is no program or is missing", async () => {
      const main = await tree();
      const pid = await startDaemon(await session(main), main);
      const mcp = await session(main);
      writeFileSync(main.binary, Buffer.from([0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0]), {
        mode: 0o755,
      });
      const broken = await mcp.call("runner_restart");
      expect(broken.isError).toBe(true);
      expect(broken.text).toMatch(/^the runner was left running: /);
      await rm(main.binary);
      const missing = await mcp.call("runner_restart");
      expect(missing.isError).toBe(true);
      expect(missing.text).toMatch(/^the runner was left running: /);
      expect(alive(pid)).toBe(true);
    });

    it("ends a --version run that hangs, and answers calls meanwhile", async () => {
      const main = await tree();
      const pid = await startDaemon(await session(main), main);
      writeBinary(main, { versionRun: "hang" });
      const mcp = await session(main, { versionTimeoutMs: 2_000 });
      const pending = mcp.call("runner_restart");
      await until(() => versionRuns(main).length === 1, 5_000, "the --version run");
      const run = versionRuns(main)[0]?.pid ?? 0;
      expect((await mcp.call("runner_status")).isError).toBe(false);
      expect(alive(run)).toBe(true);

      expect(await pending).toEqual({
        isError: true,
        text: `the runner was left running: ${main.binary} --version did not exit within 2 s`,
      });
      await until(() => !alive(run), 5_000, "the --version run's exit");
      expect(alive(pid)).toBe(true);
    });
  });

  it("fails the start and stops the daemon when the record cannot be written", async () => {
    const main = await tree();
    // A directory in the record's place makes the rename fail.
    mkdirSync(join(main.marker, "in-the-way"), { recursive: true });
    const mcp = await session(main);
    const started = await mcp.call("runner_start");
    expect(started.isError).toBe(true);
    expect(started.text).toContain("the runner did not start: ");
    expect(alive(starts(main)[0]?.pid ?? 0)).toBe(false);
    expect(logs(main)).toEqual([]);
  });

  it("keeps the daemon when its log cannot be renamed", async () => {
    const main = await tree();
    mkdirSync(join(dirname(main.marker), "runner.log", "in-the-way"), { recursive: true });
    const mcp = await session(main);
    const pid = await startDaemon(mcp, main);
    expect(readMarker(main)["pid"]).toBe(pid);
    expect(alive(pid)).toBe(true);
  });

  it("stops an unrecorded child on shutdown, and leaves a recorded one", async () => {
    const main = await tree({ readyDelayMs: 1_000 });
    const mcp = await session(main);
    const pending = mcp.call("runner_start");
    await until(() => starts(main).length === 1, 5_000, "the daemon's start");
    mcp.server.runner.shutdown();
    expect((await pending).isError).toBe(true);
    expect(alive(starts(main)[0]?.pid ?? 0)).toBe(false);
    expect(logs(main)).toEqual([]);

    writeBinary(main, {});
    const pid = await startDaemon(mcp, main);
    mcp.server.runner.shutdown();
    expect((await mcp.call("runner_status")).isError).toBe(false);
    expect(alive(pid)).toBe(true);
  });

  describe("with a daemon that is not recorded", () => {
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

    it("answers its status on start, and refuses to stop or restart it", async () => {
      const main = await tree();
      const foreign = await foreignDaemon(main);
      try {
        const mcp = await session(main);
        const status = { runner_version: "foreign", plane_connection: "disconnected" };
        expect(JSON.parse((await mcp.call("runner_start")).text)).toEqual(status);
        expect(JSON.parse((await mcp.call("runner_status")).text)).toEqual(status);
        expect(launches(main)).toEqual([]);
        expect(await mcp.call("runner_stop")).toEqual({ isError: true, text: UNRECORDED });
        expect(await mcp.call("runner_restart")).toEqual({ isError: true, text: UNRECORDED });
        expect(alive(foreign)).toBe(true);
      } finally {
        process.kill(foreign, "SIGKILL");
      }
    });

    it("answers the lock line when that daemon holds the lock and does not answer", async () => {
      const main = await tree();
      const foreign = await foreignDaemon(main, ["--fake-hang-status"]);
      try {
        const mcp = await session(main, { statusTimeoutMs: 200 });
        expect(await mcp.call("runner_start")).toEqual({
          isError: true,
          text: `the runner did not start: mintswarm-runner: the runner directory ${main.runnerDir} is locked by another runner`,
        });
        expect(logs(main)).toEqual([]);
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
    const mcp = await session(main, { startTimeoutMs: 2_000 });
    expect(await mcp.call("runner_start")).toEqual({
      isError: true,
      text: "the runner did not start: no ready line within 2 s",
    });
    expect(launches(main)).toHaveLength(1);
    expect(alive(launches(main)[0]?.pid ?? 0)).toBe(false);
    expect(logs(main)).toEqual([]);
  });

  it("bounds a lifecycle Status call by its deadline", async () => {
    const main = await tree({ hangStatus: true });
    const mcp = await session(main, { statusTimeoutMs: 200 });
    const started = await mcp.call("runner_start");
    expect(started.isError).toBe(true);
    expect(started.text).toMatch(/^the runner failed: DEADLINE_EXCEEDED: /);
    expect(alive(starts(main)[0]?.pid ?? 0)).toBe(false);
  });

  it("answers a missing binary", async () => {
    const main = await tree();
    await rm(main.binary);
    const mcp = await session(main);
    const started = await mcp.call("runner_start");
    expect(started.isError).toBe(true);
    expect(started.text).toMatch(/^the runner did not start: /);
    expect(logs(main)).toEqual([]);
  });
});
