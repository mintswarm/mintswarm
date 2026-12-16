import { spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { rm } from "node:fs/promises";
import { dirname, join } from "node:path";
import { createInterface } from "node:readline";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { acquireLock, processIdentity, writeRecord } from "../src/marker.js";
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

/** How long a wait for a process or a file takes at most on a loaded machine. */
const WAIT_MS = 20_000;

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
      // Not even the lock's file is made.
      expect(existsSync(dirname(main.marker))).toBe(false);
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

    it("lets two servers launch at once after a rebuild, with one new daemon", async () => {
      const main = await tree({ version: "v1", stopDelayMs: 200 });
      const pid = await startDaemon(await session(main), main);
      writeBinary(main, { version: "v2" });
      const servers = [await session(main), await session(main)];
      const checks = servers.map((mcp) => mcp.server.runner.checkAtLaunch());
      // Queued behind each server's check, and answered by the one new daemon.
      const answers = await Promise.all(servers.map((mcp) => mcp.call("runner_start")));
      await Promise.all(checks);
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
    await until(() => !alive(pid), WAIT_MS, "the daemon's exit");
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

  it("lets a runner_stop wait for another session's replacement, and stops the new daemon", async () => {
    const main = await tree({ version: "v1" });
    await startDaemon(await session(main), main);
    writeBinary(main, { version: "v2", readyDelayMs: 2_000 });
    const replacing = (await session(main)).call("runner_restart");
    await until(() => starts(main).length === 2, WAIT_MS, "the new daemon's start");
    const other = await session(main);
    const stopping = other.call("runner_stop");
    // The status never waits for the lock: the fake answers before its ready line, and the
    // replacement, which holds the lock, still waits for that line.
    expect((await other.call("runner_status")).isError).toBe(false);
    expect(readMarker(main)["replacing"]).toBe(main.binary);
    expect(alive(starts(main)[1]?.pid ?? 0)).toBe(true);

    expect(JSON.parse((await replacing).text)).toMatchObject({ runner_version: "v2" });
    expect(await stopping).toEqual({ isError: false, text: "stopped" });
    expect(alive(starts(main)[1]?.pid ?? 0)).toBe(false);
    expect(existsSync(main.marker)).toBe(false);
    expect(await launchCheck(await session(main))).toEqual([]);
    expect(launches(main)).toHaveLength(2);
  });

  it("gives up when another session holds the lock for too long", async () => {
    const main = await tree();
    const release = await acquireLock(join(dirname(main.marker), "runner.lock"), 0);
    try {
      const mcp = await session(main, { lockTimeoutMs: 200 });
      expect(await mcp.call("runner_start")).toEqual({
        isError: true,
        text: "another session MCP is still starting or stopping the runner",
      });
      expect(launches(main)).toEqual([]);
    } finally {
      release?.();
    }
  });

  it("keeps a replacement that is ready when only its Status call is slow", async () => {
    const main = await tree({ version: "v1" });
    const first = await session(main);
    const old = await startDaemon(first, main);
    writeBinary(main, { version: "v2", hangStatus: true });
    const restarted = await (
      await session(main, { statusTimeoutMs: 1_000 })
    ).call("runner_restart");
    expect(restarted.isError).toBe(true);
    expect(restarted.text).toMatch(
      /^the runner started and keeps running, but does not answer yet: the runner failed: DEADLINE_EXCEEDED: /,
    );
    expect(alive(old)).toBe(false);
    const pid = starts(main)[1]?.pid ?? 0;
    expect(alive(pid)).toBe(true);
    expect(readMarker(main)["pid"]).toBe(pid);
    expect(readMarker(main)).not.toHaveProperty("replacing");

    // The next launch finds the daemon, and replaces it only for a rebuilt binary.
    expect(await launchCheck(await session(main))).toEqual([]);
    expect(alive(pid)).toBe(true);
    writeBinary(main, { version: "v3" });
    expect(await launchCheck(await session(main))).toEqual([]);
    expect(alive(pid)).toBe(false);
    expect(starts(main).at(-1)?.version).toBe("v3");
  });

  it("spawns nothing while the recorded daemon runs and does not answer", async () => {
    const main = await tree({ hangStatus: true });
    const mcp = await session(main, { statusTimeoutMs: 500 });
    await mcp.call("runner_start");
    const pid = starts(main)[0]?.pid ?? 0;
    const again = await mcp.call("runner_start");
    expect(again.isError).toBe(true);
    expect(again.text).toContain(
      `process ${String(pid)} is the recorded daemon and does not answer`,
    );
    expect(launches(main)).toHaveLength(1);
    expect(await mcp.call("runner_stop")).toEqual({ isError: false, text: "stopped" });
    expect(alive(pid)).toBe(false);
  });

  it("finishes a replacement at the next launch after the new daemon did not start", async () => {
    const main = await tree({ version: "v1" });
    await startDaemon(await session(main), main);
    writeBinary(main, { version: "v2", readyDelayMs: 60_000 });
    const restarted = await (await session(main, { startTimeoutMs: 1_000 })).call("runner_restart");
    expect(restarted.text).toBe("the runner did not start: no ready line within 1 s");
    expect(readMarker(main)["replacing"]).toBe(main.binary);

    writeBinary(main, { version: "v3" });
    expect(await launchCheck(await session(main))).toEqual([]);
    expect(starts(main).at(-1)?.version).toBe("v3");
    expect(readMarker(main)).not.toHaveProperty("replacing");
  });

  it("takes the mark off on runner_start when the new daemon already answers", async () => {
    const main = await tree();
    const mcp = await session(main);
    const pid = await startDaemon(mcp, main);
    const record = readMarker(main);
    writeFileSync(main.marker, JSON.stringify({ ...record, replacing: main.binary }));
    expect((await mcp.call("runner_start")).isError).toBe(false);
    expect(readMarker(main)).toEqual(record);
    expect(alive(pid)).toBe(true);
    expect(launches(main)).toHaveLength(1);
  });

  describe("with a mark on a daemon that still runs, and a marked binary that cannot run", () => {
    it("leaves the daemon running and takes the mark off when it is not stopping", async () => {
      const main = await tree();
      const pid = await startDaemon(await session(main), main);
      const gone = join(main.root, "gone-runner");
      writeFileSync(main.marker, JSON.stringify({ ...readMarker(main), replacing: gone }));
      const [line] = await launchCheck(await session(main, { stopTimeoutMs: 500 }));
      expect(line).toContain(`the runner was left running: ${gone} --version`);
      expect(alive(pid)).toBe(true);
      expect(readMarker(main)).not.toHaveProperty("replacing");
      expect(launches(main)).toHaveLength(1);
    });

    it("keeps the mark when the daemon was stopping", async () => {
      const main = await tree({ stopDelayMs: 1_000 });
      const pid = await startDaemon(await session(main), main);
      const next = { ...main, binary: join(main.root, "next-runner") };
      writeFileSync(main.marker, JSON.stringify({ ...readMarker(main), replacing: next.binary }));
      process.kill(pid, "SIGTERM");
      const [line] = await launchCheck(await session(main, { stopTimeoutMs: 20_000 }));
      expect(line).toMatch(/^the runner did not start: /);
      expect(readMarker(main)["replacing"]).toBe(next.binary);
      writeBinary(next, { version: "v2" });
      expect(await launchCheck(await session(main))).toEqual([]);
      expect(starts(main).at(-1)?.version).toBe("v2");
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

      // A restart that cannot tell either takes its mark off again.
      vi.stubEnv("PATH", "/nonexistent");
      try {
        expect((await mcp.call("runner_restart")).text).toMatch(/^the runner did not stop: /);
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
      await until(() => versionRuns(main).length === 1, WAIT_MS, "the --version run");
      const run = versionRuns(main)[0]?.pid ?? 0;
      expect((await mcp.call("runner_status")).isError).toBe(false);
      expect(alive(run)).toBe(true);

      expect(await pending).toEqual({
        isError: true,
        text: `the runner was left running: ${main.binary} --version did not exit within 2 s`,
      });
      await until(() => !alive(run), WAIT_MS, "the --version run's exit");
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
    for (const launched of launches(main)) {
      expect(alive(launched.pid)).toBe(false);
    }
  });

  it("stops a child that is not ready on shutdown, and leaves a ready one", async () => {
    const main = await tree({ readyDelayMs: 1_000 });
    const mcp = await session(main);
    const pending = mcp.call("runner_start");
    await until(() => starts(main).length === 1, WAIT_MS, "the daemon's start");
    mcp.server.runner.shutdown();
    expect((await pending).isError).toBe(true);
    expect(alive(starts(main)[0]?.pid ?? 0)).toBe(false);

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

        // Nor while a cut-off replacement's mark stands, whose daemon has gone.
        const marked = () => {
          writeRecord(main.marker, {
            pid: foreign,
            started: "Sat Dec 12 10:00:00 2026",
            binary: main.binary,
            binary_sha256: "0".repeat(64),
            replacing: main.binary,
          });
        };
        marked();
        expect(await launchCheck(mcp)).toEqual([`${UNRECORDED}\n`]);
        expect(await mcp.call("runner_restart")).toEqual({ isError: true, text: UNRECORDED });
        expect(await mcp.call("runner_stop")).toEqual({ isError: true, text: UNRECORDED });
        expect(existsSync(main.marker)).toBe(false);
        expect(launches(main)).toEqual([]);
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
    // The record, written at the spawn, names it however late the fake itself comes up.
    const pid = readMarker(main)["pid"] as number;
    expect(pid).toBeGreaterThan(0);
    expect(alive(pid)).toBe(false);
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
