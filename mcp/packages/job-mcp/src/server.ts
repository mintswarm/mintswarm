import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
  type CallToolResult,
} from "@modelcontextprotocol/sdk/types.js";
import manifest from "../package.json" with { type: "json" };
import { callDaemon, type Binding } from "./daemon.js";
import { errorLine, type Failure } from "./errors.js";
import {
  inputSchema,
  isToolName,
  matchResult,
  recallArgs,
  saveMemoryArgs,
  toMemoryScope,
  TOOLS,
  type ToolName,
} from "./tools.js";

/** The daemon's socket a call goes to, with its binding, or null for an unbound call. */
export interface DaemonTarget {
  readonly binding: Binding | null;
  readonly socket: string;
}

/** The binding of a job MCP and the daemon's socket it calls. */
export interface ServerOptions extends DaemonTarget {
  readonly binding: Binding;
}

/** A successful result of one text block. */
export function textResult(text: string): CallToolResult {
  return { content: [{ type: "text", text }] };
}

/** A failed result: one `isError` line. */
export function failedResult(line: string): CallToolResult {
  return { content: [{ type: "text", text: line }], isError: true };
}

/** Runs `save_memory` against `target` with arguments not yet checked. */
export async function saveMemory(target: DaemonTarget, raw: unknown): Promise<CallToolResult> {
  const parsed = saveMemoryArgs.safeParse(raw);
  if (!parsed.success) {
    return failedResult(errorLine({ kind: "arguments", issues: parsed.error.issues }));
  }
  const args = parsed.data;
  const outcome = await callDaemon(target.binding, target.socket, (client) =>
    client.saveMemory({
      title: args.title,
      appliesWhen: args.applies_when,
      body: args.body,
      scope: toMemoryScope(args.scope),
      paths: args.paths ?? [],
      ...(args.evidence === undefined ? {} : { evidence: args.evidence }),
    }),
  );
  if (!outcome.ok) {
    return failedResult(outcome.line);
  }
  const answer = outcome.value.outcome;
  switch (answer.case) {
    case "accepted":
      return textResult(answer.value.path);
    case "refused":
      return failedResult(
        errorLine({ kind: "refused", reason: answer.value.reason, detail: answer.value.detail }),
      );
    case "dropped":
      // The wording is provisional until the assess step (#2730) settles it.
      return failedResult(`dropped: ${answer.value.path}`);
    case undefined:
      return failedResult(
        errorLine({
          kind: "thrown",
          error: new Error("the save has no outcome"),
          socketError: undefined,
        }),
      );
    default: {
      const unreachable: never = answer;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}

/** Runs `recall` against `target` with arguments not yet checked. */
export async function recall(target: DaemonTarget, raw: unknown): Promise<CallToolResult> {
  const parsed = recallArgs.safeParse(raw);
  if (!parsed.success) {
    return failedResult(errorLine({ kind: "arguments", issues: parsed.error.issues }));
  }
  const args = parsed.data;
  const outcome = await callDaemon(target.binding, target.socket, (client) =>
    client.recall({
      query: args.query,
      scopes: (args.scopes ?? []).map(toMemoryScope),
      limit: args.limit,
    }),
  );
  if (!outcome.ok) {
    return failedResult(outcome.line);
  }
  return textResult(JSON.stringify(outcome.value.matches.map(matchResult), null, 2));
}

/** Runs the tool `name`; every failure, a thrown one included, is one `isError` line. */
async function callTool(
  options: ServerOptions,
  name: string,
  raw: unknown,
): Promise<CallToolResult> {
  if (!isToolName(name)) {
    return failedResult(errorLine({ kind: "unknown-tool", name }));
  }
  try {
    return name === "save_memory" ? await saveMemory(options, raw) : await recall(options, raw);
  } catch (error) {
    const failure: Failure = { kind: "thrown", error, socketError: undefined };
    return failedResult(errorLine(failure));
  }
}

/**
 * The job MCP server, bound to one job and step. It serves `save_memory` and `recall` through its
 * own `tools/list` and `tools/call` handlers, so every argument failure is one line too.
 */
export function createServer(options: ServerOptions): McpServer {
  // No tools capability in the options and no registerTool: the SDK then installs no tool handlers.
  const mcp = new McpServer({ name: manifest.name, version: manifest.version });
  mcp.server.registerCapabilities({ tools: {} });
  mcp.server.setRequestHandler(ListToolsRequestSchema, () => ({
    tools: (Object.keys(TOOLS) as ToolName[]).map((name) => ({
      name,
      description: TOOLS[name].description,
      inputSchema: inputSchema(name),
    })),
  }));
  mcp.server.setRequestHandler(CallToolRequestSchema, (request) =>
    callTool(options, request.params.name, request.params.arguments ?? {}),
  );
  return mcp;
}
