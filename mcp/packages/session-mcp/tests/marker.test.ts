import { spawn } from "node:child_process";
import { readdirSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  binarySha256,
  processIdentity,
  recordedDaemon,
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
  return { ...identity, binary_sha256: "ab".repeat(32) };
}

describe("the daemon's record", () => {
  it("gives back a running daemon, and leaves no temporary file", async () => {
    const dir = join(await temporary(), "session-mcp");
    const path = join(dir, "runner.json");
    expect(recordedDaemon(path)).toBeUndefined();
    writeRecord(path, { ...own(), binary_sha256: "cd".repeat(32) });
    writeRecord(path, own());
    expect(recordedDaemon(path)).toEqual(own());
    expect(readdirSync(dir)).toEqual(["runner.json"]);
  });

  it("is none when the pid has another start time", async () => {
    const path = join(await temporary(), "runner.json");
    writeRecord(path, { ...own(), started: "Sat Dec 12 10:00:00 2026" });
    expect(recordedDaemon(path)).toBeUndefined();
  });

  it.each([
    ["is not JSON", "{not json"],
    ["is null", "null"],
    ["names a parent, in the old form", JSON.stringify({ parent_pid: 1, parent_started: "1" })],
    ["has no binary hash", JSON.stringify({ pid: process.pid, started: own().started })],
    ["names a process group", JSON.stringify({ ...own(), pid: -process.pid })],
    ["names pid 0", JSON.stringify({ ...own(), pid: 0 })],
  ])("is none when it %s", async (_, text) => {
    const path = join(await temporary(), "runner.json");
    writeFileSync(path, text);
    expect(recordedDaemon(path)).toBeUndefined();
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
