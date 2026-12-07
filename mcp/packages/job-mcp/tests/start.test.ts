import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { BUNDLE, ROOT } from "./fake-daemon.js";

/** Starts the bundle with `args` and its stdin closed, and returns how it ended. */
function start(args: string[]) {
  return spawnSync(process.execPath, [BUNDLE, ...args], {
    cwd: ROOT,
    encoding: "utf8",
    env: { PATH: process.env["PATH"] ?? "" },
    timeout: 10_000,
  });
}

describe("starting the job MCP", () => {
  it("is built to build/mcp/job-mcp/index.mjs", () => {
    expect(existsSync(BUNDLE)).toBe(true);
  });

  it.each([
    ["without --job", ["--step", "implement", "--socket", "/nonexistent/tools.sock"]],
    [
      "with an empty --job",
      ["--job=", "--step", "implement", "--socket", "/nonexistent/tools.sock"],
    ],
    ["without --step", ["--job", "job-1397", "--socket", "/nonexistent/tools.sock"]],
    ["without --socket", ["--job", "job-1397", "--step", "implement"]],
    [
      "with an unknown flag",
      [
        "--job",
        "job-1397",
        "--step",
        "implement",
        "--socket",
        "/nonexistent/tools.sock",
        "--token",
        "t",
      ],
    ],
  ])("exits with 2, one stderr line and nothing on stdout %s", (_, args) => {
    const result = start(args);
    expect(result.error).toBeUndefined();
    expect(result.status).toBe(2);
    expect(result.stdout).toBe("");
    expect(result.stderr).toMatch(/^job-mcp: [^\n]+\n$/);
  });
});
