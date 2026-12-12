import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
  type CallToolResult,
} from "@modelcontextprotocol/sdk/types.js";
import { callDaemon, type DaemonOutcome } from "@mintswarm/job-mcp/daemon";
import { errorLine } from "@mintswarm/job-mcp/errors";
import { failedResult, recall, saveMemory, textResult } from "@mintswarm/job-mcp/server";
import manifest from "../package.json" with { type: "json" };
import type { ProcessIdentity } from "./marker.js";
import { RunnerProcess, type RunnerPaths, type RunnerTimeouts } from "./runner.js";
import { inputSchema, isToolName, noArgs, TOOLS, type ToolName } from "./tools.js";

/**
 * The paths and the timeouts a session MCP runs its daemon with, and the identity of the process
 * it runs under, which its restart record names; without one, no record is written or read.
 */
export type ServerOptions = RunnerPaths &
  RunnerTimeouts & { readonly identity?: ProcessIdentity | undefined };

/** A session MCP server and the daemon it owns. */
export interface SessionServer {
  readonly mcp: McpServer;
  readonly runner: RunnerProcess;
}

/** The result of a lifecycle or daemon call: its value as JSON or text, or its one line. */
function outcomeResult(outcome: DaemonOutcome<unknown>): CallToolResult {
  if (!outcome.ok) {
    return failedResult(outcome.line);
  }
  const value = outcome.value;
  return textResult(typeof value === "string" ? value : JSON.stringify(value, null, 2));
}

/** Runs `project_facts`: one unbound `ProjectFacts` call, as `ProjectFactsResponse` in JSON. */
async function projectFacts(socket: string): Promise<CallToolResult> {
  const outcome = await callDaemon(null, socket, (client) => client.projectFacts({}));
  if (!outcome.ok) {
    return failedResult(outcome.line);
  }
  return outcomeResult({
    ok: true,
    value: {
      repositories: outcome.value.repositories.map((repository) => ({
        repo_key: repository.repoKey,
        owner_name: repository.ownerName,
        work_branch: repository.workBranch,
      })),
    },
  });
}

/** Runs one of the tools that take no arguments. */
async function noArgsTool(
  options: ServerOptions,
  runner: RunnerProcess,
  name: Exclude<ToolName, "save_memory" | "recall">,
  raw: unknown,
): Promise<CallToolResult> {
  const parsed = noArgs.safeParse(raw);
  if (!parsed.success) {
    return failedResult(errorLine({ kind: "arguments", issues: parsed.error.issues }));
  }
  switch (name) {
    case "runner_start":
      return outcomeResult(await runner.start());
    case "runner_stop":
      return outcomeResult(await runner.stop());
    case "runner_restart":
      return outcomeResult(await runner.restart());
    case "runner_status":
      return outcomeResult(await runner.status());
    case "project_facts":
      return projectFacts(options.socket);
    default: {
      const unreachable: never = name;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}

/** Runs the tool `name`; every failure, a thrown one included, is one `isError` line. */
async function callTool(
  options: ServerOptions,
  runner: RunnerProcess,
  name: string,
  raw: unknown,
): Promise<CallToolResult> {
  if (!isToolName(name)) {
    return failedResult(errorLine({ kind: "unknown-tool", name }));
  }
  try {
    const target = { binding: null, socket: options.socket };
    switch (name) {
      case "save_memory":
        return await saveMemory(target, raw);
      case "recall":
        return await recall(target, raw);
      default:
        return await noArgsTool(options, runner, name, raw);
    }
  } catch (error) {
    return failedResult(errorLine({ kind: "thrown", error, socketError: undefined }));
  }
}

/**
 * An MCP server that lists the session MCP's tools and answers every call with `call`, through
 * its own `tools/list` and `tools/call` handlers, so every argument failure is one line too.
 */
function serve(call: (name: string, raw: unknown) => Promise<CallToolResult>): McpServer {
  // No tools capability in the options and no registerTool: the SDK then installs no tool handlers.
  const mcp = new McpServer({ name: manifest.name, version: manifest.version });
  mcp.server.registerCapabilities({ tools: {} });
  mcp.server.setRequestHandler(ListToolsRequestSchema, () => ({
    tools: (Object.keys(TOOLS) as ToolName[]).map((name) => ({
      name,
      description: TOOLS[name].description,
      inputSchema: inputSchema(name),
      ...(TOOLS[name].readOnly ? { annotations: { readOnlyHint: true } } : {}),
    })),
  }));
  mcp.server.setRequestHandler(CallToolRequestSchema, (request) =>
    call(request.params.name, request.params.arguments ?? {}),
  );
  return mcp;
}

/**
 * The session MCP server, which owns the daemon started from `options`: it starts, stops and
 * restarts it, reports its status, serves the project's facts, and makes unbound `save_memory`
 * and `recall` calls.
 */
export function createServer(options: ServerOptions): SessionServer {
  const runner = new RunnerProcess(options, options, options.identity);
  return { mcp: serve((name, raw) => callTool(options, runner, name, raw)), runner };
}

/** The server that cannot start the runner: it lists the tools, and every call answers `line`. */
export function createRefusingServer(line: string): McpServer {
  return serve(() => Promise.resolve(failedResult(line)));
}
