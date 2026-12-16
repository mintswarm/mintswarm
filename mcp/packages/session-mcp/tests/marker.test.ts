import { spawn } from "node:child_process";
import { readdirSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  acquireLock,
  binarySha256,
  parseProcStat,
  parsePs,
  processIdentity,
  processState,
  readRecord,
  writeRecord,
  type DaemonRecord,
} from "../src/marker.js";

const dirs: string[] = [];

afterEach(async () => {
  vi.unstubAllEnvs();
  for (const dir of dirs.splice(0)) {
    await rm(dir, { recursive: true, force: true });
  }
});

/** A fresh temporary directory, removed after the test. */
async function temporary(): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), "msw-marker-"));
  dirs.push(dir);
  return dir;
}

/** A record of this very process, which runs. */
function own(): DaemonRecord {
  const identity = processIdentity(process.pid);
  if (identity === undefined) {
    throw new Error("this process has no identity");
  }
  return { ...identity, binary: "/bin/runner", binary_sha256: "ab".repeat(32) };
}

describe("the daemon's record", () => {
  it("gives back what was written, with and without a mark, and leaves no temporary file", async () => {
    const dir = join(await temporary(), "session-mcp");
    const path = join(dir, "runner.json");
    expect(readRecord(path)).toBeUndefined();
    writeRecord(path, { ...own(), replacing: "/bin/next" });
    expect(readRecord(path)).toEqual({ ...own(), replacing: "/bin/next" });
    writeRecord(path, own());
    expect(readRecord(path)).toEqual(own());
    expect(readdirSync(dir)).toEqual(["runner.json"]);
  });

  it.each([
    ["is not JSON", "{not json"],
    ["is null", "null"],
    ["names a parent, in the old form", JSON.stringify({ parent_pid: 1, parent_started: "1" })],
    ["has no binary", JSON.stringify({ pid: process.pid, started: own().started })],
    ["names a process group", JSON.stringify({ ...own(), pid: -process.pid })],
    ["names pid 0", JSON.stringify({ ...own(), pid: 0 })],
  ])("is none when it %s", async (_, text) => {
    const path = join(await temporary(), "runner.json");
    writeFileSync(path, text);
    expect(readRecord(path)).toBeUndefined();
  });
});

describe("the lifecycle's lock", () => {
  it("is held by one at a time, and waits for its release", async () => {
    const path = join(await temporary(), "session-mcp", "runner.lock");
    const first = await acquireLock(path, 0);
    expect(first).toBeDefined();
    expect(await acquireLock(path, 100)).toBeUndefined();
    const second = acquireLock(path, 20_000);
    first?.();
    const release = await second;
    expect(release).toBeDefined();
    release?.();
  });

  it("is freed when its holder is killed", async () => {
    const path = join(await temporary(), "runner.lock");
    const holder = spawn(
      process.execPath,
      [
        "-e",
        `const { DatabaseSync } = require("node:sqlite");
         const database = new DatabaseSync(process.argv[1]);
         database.exec("BEGIN EXCLUSIVE");
         process.stdout.write("held");
         setTimeout(() => {}, 60_000);`,
        path,
      ],
      { stdio: ["ignore", "pipe", "ignore"] },
    );
    try {
      await new Promise((resolve) => holder.stdout.once("data", resolve));
      expect(await acquireLock(path, 100)).toBeUndefined();
    } finally {
      holder.kill("SIGKILL");
    }
    const release = await acquireLock(path, 20_000);
    expect(release).toBeDefined();
    release?.();
  });
});

describe("a process's identity", () => {
  it("is the same for one process each time it is read, in any time zone", () => {
    vi.stubEnv("TZ", "Asia/Tokyo");
    const first = processIdentity(process.pid);
    expect(first?.pid).toBe(process.pid);
    expect(first?.started).not.toBe("");
    vi.stubEnv("TZ", "America/New_York");
    expect(processIdentity(process.pid)).toEqual(first);
  });

  it("is unknown for a process that has exited", async () => {
    const child = spawn(process.execPath, ["-e", ""], { stdio: "ignore" });
    const pid = child.pid ?? 0;
    await new Promise((resolve) => child.once("exit", resolve));
    expect(processIdentity(pid)).toBeUndefined();
  });
});

describe("a process's state", () => {
  it("is running for this process, and gone when its pid has another start time", () => {
    expect(processState(own())).toBe("running");
    expect(processState({ ...own(), started: "Sat Dec 12 10:00:00 2026" })).toBe("gone");
  });

  it("is gone for a zombie", async () => {
    // The shell's child exits at once, and the `sleep` that replaces the shell never reaps it.
    const parent = spawn("sh", ["-c", "sleep 1 & echo $!; exec sleep 30"], {
      stdio: ["ignore", "pipe", "ignore"],
    });
    try {
      const line = await new Promise<string>((resolve) => {
        parent.stdout.once("data", (data: Buffer) => {
          resolve(data.toString());
        });
      });
      const identity = processIdentity(Number(line));
      if (identity === undefined) {
        throw new Error("the child has no identity");
      }
      expect(processState(identity)).toBe("running");
      await vi.waitFor(
        () => {
          expect(processState(identity)).toBe("gone");
        },
        { timeout: 5_000 },
      );
      expect(parent.exitCode).toBeNull();
    } finally {
      parent.kill("SIGKILL");
    }
  });

  it("reads the state and the start time of a /proc line and of a ps line", () => {
    const stat = (state: string) =>
      `8 (a (odd) name) ${state} 6 1 1 0 -1 4227084 56 0 0 0 0 0 0 0 20 0 1 0 86012701 0`;
    expect(parseProcStat(stat("S"))).toEqual({ started: "86012701" });
    expect(parseProcStat(stat("Z"))).toBe("gone");
    expect(parseProcStat(stat("X"))).toBe("gone");
    expect(parseProcStat("")).toBe("unknown");
    const started = "Sat Dec  5 10:00:00 2026";
    expect(parsePs(`Ss   ${started}    \n`)).toEqual({ started });
    expect(parsePs(`Z+   ${started}\n`)).toBe("gone");
    expect(parsePs("")).toBe("unknown");
  });

  // On Linux `/proc` answers, and `ps` is never run.
  it.skipIf(process.platform === "linux")("is unknown when ps cannot run", () => {
    const self = own();
    vi.stubEnv("PATH", "/nonexistent");
    expect(processState(self)).toBe("unknown");
    expect(processIdentity(process.pid)).toBeUndefined();
  });
});

describe("a binary's hash", () => {
  it("is equal for equal content after a rewrite, and differs for other content", async () => {
    const path = join(await temporary(), "binary");
    writeFileSync(path, "one");
    const first = await binarySha256(path);
    await rm(path);
    writeFileSync(path, "one");
    expect(await binarySha256(path)).toBe(first);
    writeFileSync(path, "two");
    expect(await binarySha256(path)).not.toBe(first);
  });

  it("rejects for a missing binary", async () => {
    await expect(binarySha256(join(await temporary(), "none"))).rejects.toThrow();
  });
});
