import { spawn } from "node:child_process";
import { readdirSync, writeFileSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { parentIdentity, RestartMarker } from "../src/marker.js";

describe("the restart record", () => {
  const dirs: string[] = [];

  afterEach(async () => {
    for (const dir of dirs.splice(0)) {
      await rm(dir, { recursive: true, force: true });
    }
  });

  /** A record under a fresh directory, whose parent directory does not exist yet. */
  async function marker(): Promise<{ dir: string; path: string; marker: RestartMarker }> {
    const dir = await mkdtemp(join(tmpdir(), "msw-marker-"));
    dirs.push(dir);
    const path = join(dir, "session-mcp", "runner.json");
    return { dir, path, marker: new RestartMarker(path) };
  }

  it("matches the identity it was written with, and nothing once removed", async () => {
    const { marker: record } = await marker();
    const identity = { pid: 4242, started: "Sat Dec 12 10:00:00 2026" };
    expect(record.matches(identity)).toBe(false);

    record.write(identity);
    expect(record.matches(identity)).toBe(true);
    expect(record.matches({ ...identity, pid: 4243 })).toBe(false);
    expect(record.matches({ ...identity, started: "Sat Dec 12 10:00:01 2026" })).toBe(false);
    expect(record.matches(undefined)).toBe(false);

    record.remove();
    expect(record.matches(identity)).toBe(false);
    record.remove();
  });

  it("does not match a malformed record", async () => {
    const { marker: record, path } = await marker();
    const identity = { pid: 1, started: "1" };
    record.write(identity);
    writeFileSync(path, "{not json");
    expect(record.matches(identity)).toBe(false);
    writeFileSync(path, "null\n");
    expect(record.matches(identity)).toBe(false);
  });

  it("leaves no temporary file after a write", async () => {
    const { marker: record, dir } = await marker();
    record.write({ pid: 7, started: "7" });
    record.write({ pid: 8, started: "8" });
    expect(readdirSync(join(dir, "session-mcp"))).toEqual(["runner.json"]);
  });
});

describe("a process's identity", () => {
  it("is the same for one process each time it is read", () => {
    const first = parentIdentity(process.pid);
    expect(first?.pid).toBe(process.pid);
    expect(first?.started).not.toBe("");
    expect(parentIdentity(process.pid)).toEqual(first);
  });

  it("is the parent's by default", () => {
    expect(parentIdentity()?.pid).toBe(process.ppid);
  });

  it("is unknown for a process that has exited", async () => {
    const child = spawn(process.execPath, ["-e", ""], { stdio: "ignore" });
    const pid = child.pid ?? 0;
    await new Promise((resolve) => child.once("exit", resolve));
    expect(parentIdentity(pid)).toBeUndefined();
  });
});
