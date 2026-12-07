import { rm } from "node:fs/promises";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import {
  buildFake,
  calls,
  killFakes,
  makeTree,
  sayHello,
  startInMemory,
  TOOL_NAMES,
  type InMemorySession,
  type Tree,
} from "./harness.js";

describe("the session MCP's tools against a running fake", () => {
  let main: Tree;
  let mcp: InMemorySession;

  beforeAll(async () => {
    await buildFake();
    main = await makeTree();
    mcp = await startInMemory(main);
    const started = await mcp.call("runner_start");
    expect(started.isError, started.text).toBe(false);
  });

  afterAll(async () => {
    await mcp.close();
    killFakes(main);
    await rm(main.root, { recursive: true, force: true });
  });

  it("lists its seven tools, the job MCP's two among them", async () => {
    const { tools } = await mcp.client.listTools();
    expect(tools.map((tool) => tool.name)).toEqual([...TOOL_NAMES]);
    for (const tool of tools.slice(0, 5)) {
      expect(tool.inputSchema).toMatchObject({ type: "object", additionalProperties: false });
    }
    expect(tools.find((tool) => tool.name === "project_facts")?.annotations).toEqual({
      readOnlyHint: true,
    });
    expect(tools.find((tool) => tool.name === "save_memory")?.description).toBe(
      "Save a lesson as soon as you learn it, one lesson per call, for later stages to recall.",
    );
  });

  it("makes an unbound save_memory and recall", async () => {
    const saved = await mcp.call("save_memory", {
      title: "A lesson",
      applies_when: "always",
      body: "The body.",
      scope: { kind: "project" },
    });
    expect(saved).toEqual({ isError: false, text: "memories/project/a.md" });

    const recalled = await mcp.call("recall", { query: "lesson" });
    expect(recalled.isError, recalled.text).toBe(false);
    expect(JSON.parse(recalled.text)).toEqual([
      {
        path: "memories/project/a.md",
        title: "A lesson",
        applies_when: "always",
        scope: { kind: "project" },
        text: "The body.\n",
        sha256: "0".repeat(64),
      },
    ]);

    const memoryCalls = calls(main).filter(
      (call) => call.method === "saveMemory" || call.method === "recall",
    );
    expect(memoryCalls).toEqual([
      { method: "saveMemory", job: null, step: null },
      { method: "recall", job: null, step: null },
    ]);
  });

  it("answers project_facts only once the daemon has a HelloAccepted", async () => {
    const before = await mcp.call("project_facts");
    expect(before.isError).toBe(true);
    expect(before.text).toMatch(/^the runner is not connected to the plane: /);

    sayHello(main);
    const after = await mcp.call("project_facts");
    expect(after.isError, after.text).toBe(false);
    expect(JSON.parse(after.text)).toEqual({
      repositories: [
        { repo_key: "mintswarm", owner_name: "mintswarm/mintswarm", work_branch: "master" },
      ],
    });
    const status = await mcp.call("runner_status");
    expect(JSON.parse(status.text)).toMatchObject({ plane_connection: "connected" });
  });

  it.each(["runner_start", "runner_stop", "runner_restart", "runner_status", "project_facts"])(
    "refuses an extra argument to %s",
    async (name) => {
      const answer = await mcp.call(name, { extra: 1 });
      expect(answer.isError).toBe(true);
      expect(answer.text).toMatch(/^invalid argument: /);
    },
  );

  it("refuses a save_memory without its arguments", async () => {
    const answer = await mcp.call("save_memory", {});
    expect(answer.isError).toBe(true);
    expect(answer.text).toMatch(/^invalid argument: /);
  });

  it("answers an unknown tool", async () => {
    expect(await mcp.call("tool_job_agent")).toEqual({
      isError: true,
      text: "unknown tool: tool_job_agent",
    });
  });
});
