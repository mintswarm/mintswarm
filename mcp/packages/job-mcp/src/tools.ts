import type { MessageInitShape } from "@bufbuild/protobuf";
import type {
  MemoryScope,
  MemoryScopeSchema,
  RecallMatch,
} from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { z } from "zod";

/** A memory's scope as the tools take it: the whole project, one stage, or one component. */
const scope = z
  .discriminatedUnion("kind", [
    z.strictObject({ kind: z.literal("project") }),
    z.strictObject({
      kind: z.literal("stage"),
      step: z.string().describe("The stage's step, such as `implement`."),
    }),
    z.strictObject({
      kind: z.literal("component"),
      name: z.string().describe("The component's name, as the project's configuration names it."),
    }),
  ])
  .describe("The memory's scope: the whole project, one stage, or one component.");

/** A memory's scope as the tools take it. */
export type Scope = z.infer<typeof scope>;

/** The arguments of `save_memory`. */
export const saveMemoryArgs = z.strictObject({
  title: z.string().describe("The memory's title, one line."),
  applies_when: z.string().describe("When the memory applies, one line."),
  body: z.string().describe("The memory's body."),
  scope,
  paths: z.array(z.string()).optional().describe("The paths the memory is about, if any."),
  evidence: z.string().optional().describe("The evidence for the memory, if any."),
});

/** The arguments of `recall`. */
export const recallArgs = z.strictObject({
  query: z.string().describe("The text to search for."),
  scopes: z.array(scope).optional().describe("The scopes to search; no scopes means every scope."),
  limit: z.int().min(1).max(20).default(5).describe("The most matches to return, 1 to 20."),
});

/** The tools the job MCP serves, with their descriptions and argument schemas. */
export const TOOLS = {
  save_memory: {
    description:
      "Save a lesson as soon as you learn it, one lesson per call, for later stages to recall.",
    args: saveMemoryArgs,
  },
  recall: {
    description:
      "Search the saved memories before you act on something past jobs may have learned.",
    args: recallArgs,
  },
} as const;

/** The name of a tool the job MCP serves. */
export type ToolName = keyof typeof TOOLS;

/** Whether `name` names a tool the job MCP serves. */
export function isToolName(name: string): name is ToolName {
  return Object.hasOwn(TOOLS, name);
}

/** The JSON Schema of a tool's arguments, as `tools/list` advertises it. */
export function inputSchema(name: ToolName): { type: "object"; [key: string]: unknown } {
  const schema: Record<string, unknown> = z.toJSONSchema(TOOLS[name].args, { io: "input" });
  // The dialect is left out: the MCP tool schema carries none.
  delete schema["$schema"];
  return { ...schema, type: "object" };
}

/** A tool's scope as the service's `MemoryScope`. */
export function toMemoryScope(value: Scope): MessageInitShape<typeof MemoryScopeSchema> {
  switch (value.kind) {
    case "project":
      return { scope: { case: "project", value: {} } };
    case "stage":
      return { scope: { case: "stage", value: { step: value.step } } };
    case "component":
      return { scope: { case: "component", value: { name: value.name } } };
    default: {
      const unreachable: never = value;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}

/** The service's `MemoryScope` as a tool's scope, or null when it has none. */
export function fromMemoryScope(value: MemoryScope | undefined): Scope | null {
  if (value === undefined) {
    return null;
  }
  const scope = value.scope;
  switch (scope.case) {
    case "project":
      return { kind: "project" };
    case "stage":
      return { kind: "stage", step: scope.value.step };
    case "component":
      return { kind: "component", name: scope.value.name };
    case undefined:
      return null;
    default: {
      const unreachable: never = scope;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}

/** A recall match as `recall` answers it, with every field `Recall` returns. */
export function matchResult(match: RecallMatch): Record<string, unknown> {
  return {
    path: match.path,
    title: match.title,
    applies_when: match.appliesWhen,
    scope: fromMemoryScope(match.scope),
    text: match.text,
    sha256: match.sha256,
  };
}
