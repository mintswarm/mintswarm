import type { JsonValue } from "@bufbuild/protobuf";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
  type CallToolResult,
} from "@modelcontextprotocol/sdk/types.js";
import manifest from "../package.json" with { type: "json" };
import { errorLine } from "./errors.js";
import { ArgumentsError, findTool, TOOLS, type ObserveClient } from "./tools.js";

/** A successful result of one text block. */
export function textResult(text: string): CallToolResult {
  return { content: [{ type: "text", text }] };
}

/** A failed result: one `isError` line. */
export function failedResult(line: string): CallToolResult {
  return { content: [{ type: "text", text: line }], isError: true };
}

/** Runs the tool `name` with `args`; every failure, a thrown one included, is one `isError` line. */
async function callTool(
  client: ObserveClient,
  name: string,
  args: Record<string, unknown>,
): Promise<CallToolResult> {
  const tool = findTool(name);
  if (tool === undefined) {
    return failedResult(errorLine({ kind: "unknown-tool", name }));
  }
  try {
    // The arguments came from JSON, so they are JSON.
    const answer = await tool.call(client, args as JsonValue);
    return textResult(JSON.stringify(answer, null, 2));
  } catch (error) {
    if (error instanceof ArgumentsError) {
      return failedResult(errorLine({ kind: "arguments", message: error.message }));
    }
    return failedResult(errorLine({ kind: "thrown", error }));
  }
}

/**
 * The console MCP server over `client`. It serves the observe tools through its own `tools/list`
 * and `tools/call` handlers, so an argument failure is one line too, as a Control API error is.
 */
export function createServer(client: ObserveClient): McpServer {
  // No tools capability in the options and no registerTool: the SDK then installs no tool handlers.
  const mcp = new McpServer({ name: manifest.name, version: manifest.version });
  mcp.server.registerCapabilities({ tools: {} });
  mcp.server.setRequestHandler(ListToolsRequestSchema, () => ({
    tools: Object.entries(TOOLS).map(([name, tool]) => ({
      name,
      description: tool.description,
      inputSchema: tool.inputSchema,
    })),
  }));
  mcp.server.setRequestHandler(CallToolRequestSchema, (request) =>
    callTool(client, request.params.name, request.params.arguments ?? {}),
  );
  return mcp;
}
