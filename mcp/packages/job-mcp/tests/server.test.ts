import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Code, ConnectError } from "@connectrpc/connect";
import { MemoryRefusalReason } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import {
  BINDING,
  FakeDaemon,
  leaveStaleSocket,
  MATCH,
  SAVED_PATH,
  startClient,
  type StartedClient,
} from "./fake-daemon.js";

const SAVE_DESCRIPTION =
  "Save a lesson as soon as you learn it, one lesson per call, for later stages to recall.";
const RECALL_DESCRIPTION =
  "Search the saved memories before you act on something past jobs may have learned.";

const PLANE_LINE = "the runner is not connected to the plane";
const NOT_RUNNING_LINE = "the runner is not running";

/** Arguments of a save that passes the tool's own checks. */
const SAVE_ARGS = {
  title: "A lesson",
  applies_when: "when implementing",
  body: "The body.",
  scope: { kind: "project" },
};

/** A JSON Schema object, as `tools/list` gives one. */
interface ObjectSchema {
  type: string;
  properties: Record<string, Record<string, unknown>>;
  required?: string[];
  additionalProperties?: boolean;
}

/** Every property name in `schema`, at any depth. */
function propertyNames(schema: unknown): string[] {
  if (Array.isArray(schema)) {
    return schema.flatMap(propertyNames);
  }
  if (schema === null || typeof schema !== "object") {
    return [];
  }
  return Object.entries(schema as Record<string, unknown>).flatMap(([key, value]) =>
    key === "properties" && value !== null && typeof value === "object"
      ? [...Object.keys(value), ...propertyNames(value)]
      : propertyNames(value),
  );
}

/** The scope variants a scope's schema admits, as their `kind` and their properties. */
function scopeVariants(schema: Record<string, unknown>): [unknown, string[], boolean][] {
  const variants = (schema["oneOf"] ?? schema["anyOf"]) as ObjectSchema[];
  return variants.map((variant) => [
    variant.properties["kind"]?.["const"],
    Object.keys(variant.properties),
    variant.additionalProperties === false,
  ]);
}

describe("the job MCP against a scripted daemon", () => {
  let dir: string;
  let socket: string;
  let fake: FakeDaemon;
  let mcp: StartedClient;

  /** Asserts that a recall served by the fake succeeds in the same session. */
  async function recallSucceeds(): Promise<void> {
    const result = await mcp.call("recall", { query: "lesson" });
    expect(result.isError).toBe(false);
  }

  beforeAll(async () => {
    // A short directory under the system's temporary one: a socket path must fit sun_path.
    dir = await mkdtemp(join(tmpdir(), "msw-jm-"));
    socket = join(dir, "tools.sock");
    fake = new FakeDaemon(socket);
    await fake.start();
    mcp = await startClient(socket);
  });

  afterAll(async () => {
    try {
      await mcp.close();
      await fake.stop();
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  beforeEach(() => {
    fake.reset();
  });

  describe("tools/list", () => {
    it("lists save_memory and recall with the design's descriptions", async () => {
      const { tools } = await mcp.client.listTools();
      expect(tools.map((tool) => [tool.name, tool.description])).toEqual([
        ["save_memory", SAVE_DESCRIPTION],
        ["recall", RECALL_DESCRIPTION],
      ]);
    });

    it("gives save_memory the design's arguments", async () => {
      const { tools } = await mcp.client.listTools();
      const schema = tools.find((tool) => tool.name === "save_memory")?.inputSchema as ObjectSchema;
      expect(Object.keys(schema.properties)).toEqual([
        "title",
        "applies_when",
        "body",
        "scope",
        "paths",
        "evidence",
      ]);
      expect(schema.required).toEqual(["title", "applies_when", "body", "scope"]);
      expect(schema.additionalProperties).toBe(false);
      expect(schema.properties["paths"]).toMatchObject({
        type: "array",
        items: { type: "string" },
      });
      expect(schema.properties["evidence"]).toMatchObject({ type: "string" });
      const scope = schema.properties["scope"];
      expect(scope).toBeDefined();
      expect(scopeVariants(scope ?? {})).toEqual([
        ["project", ["kind"], true],
        ["stage", ["kind", "step"], true],
        ["component", ["kind", "name"], true],
      ]);
    });

    it("gives recall the design's arguments, with limit 1 to 20 and default 5", async () => {
      const { tools } = await mcp.client.listTools();
      const schema = tools.find((tool) => tool.name === "recall")?.inputSchema as ObjectSchema;
      expect(Object.keys(schema.properties)).toEqual(["query", "scopes", "limit"]);
      expect(schema.required).toEqual(["query"]);
      expect(schema.additionalProperties).toBe(false);
      expect(schema.properties["limit"]).toMatchObject({
        type: "integer",
        minimum: 1,
        maximum: 20,
        default: 5,
      });
      const items = (schema.properties["scopes"]?.["items"] ?? {}) as Record<string, unknown>;
      expect(scopeVariants(items).map(([kind]) => kind)).toEqual(["project", "stage", "component"]);
    });

    it("names no job in any argument", async () => {
      const { tools } = await mcp.client.listTools();
      for (const tool of tools) {
        expect(propertyNames(tool.inputSchema).filter((name) => name.includes("job"))).toEqual([]);
      }
    });
  });

  describe("the binding", () => {
    it("sends the job and the step on every call", async () => {
      expect((await mcp.call("save_memory", SAVE_ARGS)).isError).toBe(false);
      expect((await mcp.call("recall", { query: "lesson" })).isError).toBe(false);
      expect(
        (await mcp.call("recall", { query: "lesson", scopes: [{ kind: "component", name: "x" }] }))
          .isError,
      ).toBe(false);
      expect(fake.calls.map((call) => [call.method, call.job, call.step])).toEqual([
        ["saveMemory", BINDING.job, BINDING.step],
        ["recall", BINDING.job, BINDING.step],
        ["recall", BINDING.job, BINDING.step],
      ]);
    });

    it("refuses a job argument without calling the daemon", async () => {
      const result = await mcp.call("recall", { query: "lesson", job: "another" });
      expect(result.isError).toBe(true);
      expect(result.text).toMatch(/^invalid argument: [^\n]*job/);
      expect(fake.calls).toEqual([]);
    });
  });

  describe("successful calls", () => {
    it("answers save_memory with the memory's path and sends every argument", async () => {
      const result = await mcp.call("save_memory", {
        ...SAVE_ARGS,
        scope: { kind: "stage", step: "implement" },
        paths: ["a.rs", "b.rs"],
        evidence: "the review",
      });
      expect(result).toEqual({ isError: false, text: SAVED_PATH });
      const call = fake.calls[0];
      expect(call?.method).toBe("saveMemory");
      if (call?.method !== "saveMemory") {
        return;
      }
      expect(call.request.title).toBe("A lesson");
      expect(call.request.appliesWhen).toBe("when implementing");
      expect(call.request.body).toBe("The body.");
      expect(call.request.scope?.scope).toEqual({
        case: "stage",
        value: expect.objectContaining({ step: "implement" }) as unknown,
      });
      expect(call.request.paths).toEqual(["a.rs", "b.rs"]);
      expect(call.request.evidence).toBe("the review");
    });

    it("answers recall with every field of each match, and [] for none", async () => {
      const result = await mcp.call("recall", { query: "lesson" });
      expect(result.isError).toBe(false);
      expect(JSON.parse(result.text)).toEqual([
        {
          path: MATCH.path,
          title: MATCH.title,
          applies_when: MATCH.appliesWhen,
          scope: { kind: "stage", step: "implement" },
          text: MATCH.text,
          sha256: MATCH.sha256,
        },
      ]);
      fake.recallAnswer = { value: { matches: [] } };
      expect(await mcp.call("recall", { query: "nothing" })).toEqual({
        isError: false,
        text: "[]",
      });
    });

    it("sends a limit of 5 when recall has none, and the given one otherwise", async () => {
      await recallSucceeds();
      expect((await mcp.call("recall", { query: "lesson", limit: 20 })).isError).toBe(false);
      expect(
        fake.calls.map((call) => (call.method === "recall" ? call.request.limit : undefined)),
      ).toEqual([5, 20]);
    });
  });

  describe("argument failures", () => {
    it.each([0, 21, 2.5])("refuses a limit of %s in one line naming limit", async (limit) => {
      const result = await mcp.call("recall", { query: "lesson", limit });
      expect(result.isError).toBe(true);
      expect(result.text).toMatch(/^invalid argument: limit: [^\n]+$/);
      expect(fake.calls).toEqual([]);
    });

    it("gives one line for two bad fields", async () => {
      const result = await mcp.call("save_memory", {
        ...SAVE_ARGS,
        title: 7,
        scope: { kind: "job" },
      });
      expect(result.isError).toBe(true);
      expect(result.text).not.toContain("\n");
      expect(result.text).toMatch(/^invalid argument: title: .*; scope/);
      expect(fake.calls).toEqual([]);
    });

    it("refuses an unknown tool in one line", async () => {
      expect(await mcp.call("save", {})).toEqual({ isError: true, text: "unknown tool: save" });
    });
  });

  describe("daemon answers", () => {
    it("gives a refused save's reason", async () => {
      fake.saveAnswer = {
        value: {
          outcome: {
            case: "refused",
            value: { reason: MemoryRefusalReason.SECRET, detail: "the body holds a token" },
          },
        },
      };
      expect(await mcp.call("save_memory", SAVE_ARGS)).toEqual({
        isError: true,
        text: "refused: secret: the body holds a token",
      });
      await recallSucceeds();
    });

    it("gives a dropped save's path", async () => {
      fake.saveAnswer = {
        value: { outcome: { case: "dropped", value: { path: "stage/implement/gates.md" } } },
      };
      expect(await mcp.call("save_memory", SAVE_ARGS)).toEqual({
        isError: true,
        text: "dropped: stage/implement/gates.md",
      });
      await recallSucceeds();
    });

    it.each([
      [
        Code.InvalidArgument,
        "the limit 30 is above 20",
        "invalid argument: the limit 30 is above 20",
      ],
      [
        Code.FailedPrecondition,
        "job job-1397 has not bound step implement",
        "this job or step is not bound; the session must run tool job-agent: job job-1397 has not bound step implement",
      ],
      [
        Code.Unavailable,
        "the memory store\ncannot be fetched",
        `${PLANE_LINE}: the memory store cannot be fetched`,
      ],
      [
        Code.Unimplemented,
        "SaveMemory is not built",
        "the runner failed: UNIMPLEMENTED: SaveMemory is not built",
      ],
    ])("maps the daemon's %s to its line and keeps serving", async (code, message, line) => {
      fake.saveAnswer = { error: new ConnectError(message, code) };
      expect(await mcp.call("save_memory", SAVE_ARGS)).toEqual({ isError: true, text: line });
      await recallSucceeds();
    });
  });

  describe("the daemon's socket", () => {
    it("says the runner is not running when the socket is absent", async () => {
      await fake.stop();
      try {
        const result = await mcp.call("recall", { query: "lesson" });
        expect(result.isError).toBe(true);
        expect(result.text).not.toContain("\n");
        expect(result.text.startsWith(`${NOT_RUNNING_LINE}: `)).toBe(true);
      } finally {
        await fake.start();
      }
      await recallSucceeds();
    });

    it("says the runner is not running when a killed daemon left its socket", async () => {
      await fake.stop();
      try {
        await leaveStaleSocket(socket);
        const result = await mcp.call("save_memory", SAVE_ARGS);
        expect(result.isError).toBe(true);
        expect(result.text).not.toContain("\n");
        expect(result.text.startsWith(`${NOT_RUNNING_LINE}: `)).toBe(true);
      } finally {
        await fake.start();
      }
      await recallSucceeds();
    });

    it("gives one line that is not the plane line when the daemon drops a call", async () => {
      const received = fake.hangNext("recall");
      const pending = mcp.call("recall", { query: "lesson" });
      await received;
      fake.destroySessions();
      const result = await pending;
      expect(result.isError).toBe(true);
      expect(result.text).not.toContain("\n");
      expect(result.text.startsWith(PLANE_LINE)).toBe(false);
      await recallSucceeds();
    });

    it("reaches a restarted daemon on the next call", async () => {
      await recallSucceeds();
      await fake.stop();
      await fake.start();
      await recallSucceeds();
      expect(fake.calls).toHaveLength(2);
    });
  });
});
